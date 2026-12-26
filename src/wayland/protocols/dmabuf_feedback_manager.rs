// Copyright 2019 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/wayland/wayland_dmabuf_feedback_manager.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
//! Source ordering, sealed format table, managed RGB tranche and candidate
//! scanout tranches. The host provides the same primary-plane formats; no
//! second allocator, importer or window-manager policy is introduced.
use crate::{
    compositor::{
        fence_watch::SurfaceDispatcher,
        sub_surface::{SurfaceHierarchy, SurfaceId},
        surface_observer::{ObserverId, SurfaceObserver},
    },
    render::{
        color_description::ColorDescription,
        dmabuf::{DmaBufDevice, DmaBufFormats},
        dmabuf_color_formats::{has_named_rgb_samples, is_unconverted_sdr_scanout_format},
    },
};
use rustix::fs::{MemfdFlags, SealFlags, fcntl_add_seals, memfd_create};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    fs::File,
    io::{self, Seek, SeekFrom, Write},
    os::fd::AsFd,
    rc::{Rc, Weak},
};
use wayland_protocols::wp::linux_dmabuf::zv1::server::{
    zwp_linux_dmabuf_feedback_v1 as feedback, zwp_linux_dmabuf_v1 as dmabuf,
};
use wayland_server::{Resource, Weak as WlWeak, backend::ObjectId};

pub const IMPLICIT_MODIFIER: u64 = (1u64 << 56) - 1;
type IndexedFormats = BTreeMap<u32, Vec<(usize, u64)>>;
type FormatProvider = Rc<dyn Fn() -> DmaBufFormats>;
fn blocked(format: u32, modifier: u64) -> bool {
    // Exact Linux drm_fourcc.h vendor encodings from the source block list.
    matches!(modifier,0x0100_0000_0000_0004..=0x0100_0000_0000_0008|0x0100_0000_0000_000a..=0x0100_0000_0000_000c)
        || (format == u32::from_le_bytes(*b"YV12") && modifier == 0x0500_0000_0000_0001)
}
fn indexed(formats: &DmaBufFormats, implicit: bool) -> (IndexedFormats, Vec<u8>) {
    let mut result = IndexedFormats::new();
    let mut table = Vec::new();
    for (&format, modifiers) in formats {
        let mut entries = Vec::new();
        for modifier in implicit.then_some(IMPLICIT_MODIFIER).into_iter().chain(
            modifiers
                .iter()
                .copied()
                .filter(|&m| m != IMPLICIT_MODIFIER && !blocked(format, m)),
        ) {
            if entries.iter().any(|&(_, existing)| existing == modifier) {
                continue;
            }
            entries.push((table.len() / 16, modifier));
            table.extend_from_slice(&format.to_ne_bytes());
            table.extend_from_slice(&0u32.to_ne_bytes());
            table.extend_from_slice(&modifier.to_ne_bytes());
        }
        // An explicit-only backend may have no remaining modifier after
        // applying the source block list. Do not advertise an empty format.
        if !entries.is_empty() {
            result.insert(format, entries);
        }
    }
    (result, table)
}
fn sealed_table(bytes: &[u8]) -> io::Result<File> {
    if bytes.is_empty() || bytes.len() / 16 > usize::from(u16::MAX) + 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "format table index overflow",
        ));
    }
    let fd = memfd_create(
        "cutefish-dmabuf-format-table",
        MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
    )?;
    let mut file = File::from(fd);
    file.write_all(bytes)?;
    file.seek(SeekFrom::Start(0))?;
    fcntl_add_seals(
        file.as_fd(),
        SealFlags::SEAL | SealFlags::SHRINK | SealFlags::GROW | SealFlags::WRITE,
    )?;
    Ok(file)
}
fn indices(formats: &IndexedFormats) -> Vec<u16> {
    formats
        .values()
        .flatten()
        .map(|(i, _)| u16::try_from(*i).expect("v4 table has bounded indices"))
        .collect()
}
fn scanout_indices(formats: &IndexedFormats, planes: &DmaBufFormats) -> Vec<u16> {
    let mut indices = Vec::new();
    for (&format, entries) in formats {
        if !is_unconverted_sdr_scanout_format(format) {
            continue;
        }
        let Some(plane) = planes.get(&format) else {
            continue;
        };
        if plane.is_empty() || entries.iter().all(|(_, m)| *m == IMPLICIT_MODIFIER) {
            // Preserve the original implicit fallback only if that exact
            // modifier is advertised. A sole explicit modifier is not a
            // substitute for a different/unknown primary-plane layout.
            if let Some((index, _)) = entries.iter().find(|(_, m)| *m == IMPLICIT_MODIFIER) {
                indices.push(*index as u16);
            }
        } else {
            indices.extend(
                entries
                    .iter()
                    .filter(|(_, m)| *m != IMPLICIT_MODIFIER && plane.contains(m))
                    .map(|(i, _)| *i as u16),
            );
        }
    }
    indices
}
pub struct DmaBufFeedbackManager {
    device: Rc<RefCell<dyn DmaBufDevice>>,
    dispatcher: SurfaceDispatcher,
    formats: IndexedFormats,
    implicit: bool,
    table: Option<(File, u32)>,
    main_device: libc::dev_t,
    scanout_device: libc::dev_t,
    managed: Option<Vec<u16>>,
    scanout_formats: RefCell<Option<FormatProvider>>,
    candidates: RefCell<BTreeMap<SurfaceId, ObserverId>>,
    surface_feedback: RefCell<BTreeMap<SurfaceId, Weak<SurfaceFeedback>>>,
}
impl DmaBufFeedbackManager {
    pub(super) fn new(
        device: Rc<RefCell<dyn DmaBufDevice>>,
        dispatcher: SurfaceDispatcher,
    ) -> Option<Rc<Self>> {
        let (formats, main_device, scanout_device, implicit) = {
            let dev = device.try_borrow().ok()?;
            (
                dev.dma_buf_formats().clone(),
                dev.dma_buf_main_device(),
                dev.dma_buf_scanout_device(),
                dev.supports_implicit_modifier(),
            )
        };
        let (formats, table_bytes) = indexed(&formats, implicit);
        if formats.is_empty() {
            return None;
        }
        let table = if main_device == 0 {
            None
        } else {
            sealed_table(&table_bytes)
                .ok()
                .map(|fd| (fd, table_bytes.len() as u32))
        };
        let managed = if table.is_some() {
            let rgb: IndexedFormats = formats
                .iter()
                .filter(|(f, _)| has_named_rgb_samples(**f))
                .map(|(&f, v)| (f, v.clone()))
                .collect();
            (rgb.len() != formats.len()).then(|| indices(&rgb))
        } else {
            None
        };
        Some(Rc::new(Self {
            device,
            dispatcher,
            formats,
            implicit,
            table,
            main_device,
            scanout_device: if scanout_device == 0 {
                main_device
            } else {
                scanout_device
            },
            managed,
            scanout_formats: RefCell::default(),
            candidates: RefCell::default(),
            surface_feedback: RefCell::default(),
        }))
    }
    pub fn version_supported_by_platform(&self) -> u32 {
        if self.table.is_some() { 4 } else { 3 }
    }
    pub fn is_format_supported(&self, format: u32) -> bool {
        self.formats.contains_key(&format)
    }
    pub(crate) fn is_format_modifier_supported(&self, format: u32, modifier: u64) -> bool {
        self.formats
            .get(&format)
            .is_some_and(|entries| entries.iter().any(|&(_, candidate)| candidate == modifier))
    }
    pub(crate) fn supports_implicit_modifier(&self) -> bool {
        self.implicit
    }
    pub(crate) fn device(&self) -> &Rc<RefCell<dyn DmaBufDevice>> {
        &self.device
    }
    pub(crate) fn send_formats_and_modifiers(&self, resource: &dmabuf::ZwpLinuxDmabufV1) {
        for (&format, entries) in &self.formats {
            // Versions 1/2 have no way to advertise an explicit layout;
            // emitting a legacy format would mislead such a client. Version
            // 3 receives the actual modifier events instead.
            if entries
                .iter()
                .any(|&(_, modifier)| modifier == IMPLICIT_MODIFIER)
            {
                resource.format(format);
            }
            if resource.version() >= 3 {
                for &(_, modifier) in entries {
                    resource.modifier(format, (modifier >> 32) as u32, modifier as u32);
                }
            }
        }
    }
    fn current_scanout(&self) -> Vec<u16> {
        if self.table.is_none() {
            return Vec::new();
        }
        let provider = self.scanout_formats.borrow().clone();
        provider
            .map(|p| scanout_indices(&self.formats, &p()))
            .unwrap_or_default()
    }
    fn send_tranche(
        &self,
        resource: &feedback::ZwpLinuxDmabufFeedbackV1,
        device: libc::dev_t,
        flags: feedback::TrancheFlags,
        formats: &[u16],
    ) {
        resource.tranche_target_device(device.to_ne_bytes().to_vec());
        resource.tranche_flags(flags);
        resource.tranche_formats(
            formats
                .iter()
                .flat_map(|index| index.to_ne_bytes())
                .collect(),
        );
        resource.tranche_done();
    }
    pub(crate) fn send_feedback(
        &self,
        resource: &feedback::ZwpLinuxDmabufFeedbackV1,
        managed: bool,
        scanout: &[u16],
    ) {
        let Some((file, size)) = &self.table else {
            return;
        };
        resource.main_device(self.main_device.to_ne_bytes().to_vec());
        resource.format_table(file.as_fd(), *size);
        if !managed && !scanout.is_empty() {
            self.send_tranche(
                resource,
                self.scanout_device,
                feedback::TrancheFlags::Scanout,
                scanout,
            );
        }
        let default = indices(&self.formats);
        self.send_tranche(
            resource,
            self.main_device,
            feedback::TrancheFlags::empty(),
            if managed {
                self.managed.as_deref().unwrap_or(&default)
            } else {
                &default
            },
        );
        resource.done();
    }
    pub fn set_scanout_formats(&self, provider: Option<FormatProvider>) {
        self.scanout_formats.replace(provider);
        self.refresh_scanout_tranches();
    }
    pub fn set_scanout_candidate(
        self: &Rc<Self>,
        tree: &mut SurfaceHierarchy,
        surface: SurfaceId,
        candidate: bool,
    ) {
        if candidate {
            if self.candidates.borrow().contains_key(&surface) {
                return;
            }
            let observer: Rc<dyn SurfaceObserver> = self.clone();
            let Some(id) = tree.add_surface_observer(surface, &observer) else {
                return;
            };
            self.candidates.borrow_mut().insert(surface, id);
        } else {
            let Some(id) = self.candidates.borrow_mut().remove(&surface) else {
                return;
            };
            tree.remove_surface_observer(surface, id);
        }
        let feedback = self
            .surface_feedback
            .borrow()
            .get(&surface)
            .and_then(Weak::upgrade);
        if let Some(feedback) = feedback {
            feedback.update_scanout(if candidate {
                self.current_scanout()
            } else {
                vec![]
            });
        }
    }
    pub fn is_scanout_candidate(&self, surface: SurfaceId) -> bool {
        self.candidates.borrow().contains_key(&surface)
    }
    pub fn refresh_scanout_tranches(&self) {
        let values: Vec<_> = self
            .surface_feedback
            .borrow()
            .iter()
            .filter(|(s, _)| self.is_scanout_candidate(**s))
            .filter_map(|(_, v)| v.upgrade())
            .collect();
        for feedback in values {
            feedback.update_scanout(self.current_scanout());
        }
    }
    pub fn surface_feedback_count(&self) -> usize {
        self.surface_feedback
            .borrow()
            .values()
            .filter(|r| r.strong_count() != 0)
            .count()
    }
    pub(super) fn surface(
        self: &Rc<Self>,
        tree: &mut SurfaceHierarchy,
        id: SurfaceId,
    ) -> Option<Rc<SurfaceFeedback>> {
        if let Some(feedback) = self
            .surface_feedback
            .borrow()
            .get(&id)
            .and_then(Weak::upgrade)
        {
            return Some(feedback);
        }
        let managed = tree.surface(id)?.color_description() != ColorDescription::default();
        let feedback = Rc::new(SurfaceFeedback {
            manager: Rc::downgrade(self),
            surface: Cell::new(Some(id)),
            observer: Cell::new(None),
            managed: Cell::new(managed),
            scanout: RefCell::new(if self.is_scanout_candidate(id) {
                self.current_scanout()
            } else {
                vec![]
            }),
            resources: RefCell::default(),
        });
        let observer: Rc<dyn SurfaceObserver> = feedback.clone();
        feedback
            .observer
            .set(Some(tree.add_surface_observer(id, &observer)?));
        self.surface_feedback
            .borrow_mut()
            .insert(id, Rc::downgrade(&feedback));
        Some(feedback)
    }
}
impl Drop for DmaBufFeedbackManager {
    fn drop(&mut self) {
        let candidates = std::mem::take(self.candidates.get_mut());
        let feedbacks: Vec<_> = std::mem::take(self.surface_feedback.get_mut())
            .into_values()
            .filter_map(|r| r.upgrade())
            .collect();
        if !candidates.is_empty() || !feedbacks.is_empty() {
            self.dispatcher.mutate_when_idle(move |tree| {
                for (surface, observer) in candidates {
                    tree.remove_surface_observer(surface, observer);
                }
                for feedback in feedbacks {
                    feedback.detach(tree);
                }
            });
        }
    }
}
impl SurfaceObserver for DmaBufFeedbackManager {
    fn on_surface_destroying(&self, tree: &mut SurfaceHierarchy, surface: SurfaceId) {
        if let Some(id) = self.candidates.borrow_mut().remove(&surface) {
            tree.remove_surface_observer(surface, id);
        }
    }
}
pub(super) struct SurfaceFeedback {
    manager: Weak<DmaBufFeedbackManager>,
    surface: Cell<Option<SurfaceId>>,
    observer: Cell<Option<ObserverId>>,
    managed: Cell<bool>,
    scanout: RefCell<Vec<u16>>,
    resources: RefCell<Vec<WlWeak<feedback::ZwpLinuxDmabufFeedbackV1>>>,
}
impl SurfaceFeedback {
    pub(crate) fn bind(&self, resource: &feedback::ZwpLinuxDmabufFeedbackV1) {
        self.resources.borrow_mut().push(resource.downgrade());
        if let Some(manager) = self.manager.upgrade() {
            manager.send_feedback(resource, self.managed.get(), &self.scanout.borrow());
        }
    }
    fn send(&self) {
        if self.surface.get().is_none() {
            return;
        }
        let Some(manager) = self.manager.upgrade() else {
            return;
        };
        let resources = self.resources.borrow().clone();
        for resource in resources {
            if let Ok(resource) = resource.upgrade() {
                manager.send_feedback(&resource, self.managed.get(), &self.scanout.borrow());
            }
        }
    }
    fn update_scanout(&self, new: Vec<u16>) {
        let changed = *self.scanout.borrow() != new;
        self.scanout.replace(new);
        if changed && !self.managed.get() {
            self.send();
        }
    }
    fn detach(&self, tree: &mut SurfaceHierarchy) {
        if let Some(surface) = self.surface.take() {
            if let Some(id) = self.observer.take() {
                tree.remove_surface_observer(surface, id);
            }
            if let Some(manager) = self.manager.upgrade() {
                manager.surface_feedback.borrow_mut().remove(&surface);
            }
        }
        self.resources.borrow_mut().clear();
    }
    pub(crate) fn release(&self, tree: &mut SurfaceHierarchy, resource: ObjectId) {
        self.resources
            .borrow_mut()
            .retain(|r| r.id() != resource && r.upgrade().is_ok());
        if self.resources.borrow().is_empty() {
            self.detach(tree);
        }
    }
}
impl SurfaceObserver for SurfaceFeedback {
    fn on_surface_color_description_changed(
        &self,
        tree: &mut SurfaceHierarchy,
        surface: SurfaceId,
    ) {
        let Some(model) = tree.surface(surface) else {
            return;
        };
        let managed = model.color_description() != ColorDescription::default();
        if self.managed.replace(managed) != managed
            && self
                .manager
                .upgrade()
                .is_some_and(|m| m.managed.is_some() || !self.scanout.borrow().is_empty())
        {
            self.send();
        }
    }
    fn on_surface_destroying(&self, tree: &mut SurfaceHierarchy, _: SurfaceId) {
        self.detach(tree);
    }
}

#[cfg(test)]
mod explicit_modifier_tests {
    use super::*;
    #[test]
    fn explicit_index_contains_only_actual_unblocked_pairs_without_duplicates() {
        let rgb = u32::from_le_bytes(*b"XR24");
        let yuv = u32::from_le_bytes(*b"YV12");
        let (formats, table) = indexed(
            &DmaBufFormats::from([
                (
                    rgb,
                    vec![17, 17, IMPLICIT_MODIFIER, 0x0100_0000_0000_0004, 18],
                ),
                (yuv, vec![0x0500_0000_0000_0001]),
            ]),
            false,
        );
        assert_eq!(
            formats,
            IndexedFormats::from([(rgb, vec![(0, 17), (1, 18)])])
        );
        assert_eq!(table.len(), 32);
        assert_eq!(u64::from_ne_bytes(table[8..16].try_into().unwrap()), 17);
        assert_eq!(u64::from_ne_bytes(table[24..32].try_into().unwrap()), 18);
    }
    #[test]
    fn sole_explicit_modifier_cannot_be_used_for_an_unknown_or_different_kms_layout() {
        let rgb = u32::from_le_bytes(*b"XR24");
        let (formats, table) = indexed(&DmaBufFormats::from([(rgb, vec![17])]), false);
        assert_eq!(table.len(), 16);
        assert!(scanout_indices(&formats, &DmaBufFormats::from([(rgb, vec![])])).is_empty());
        assert!(scanout_indices(&formats, &DmaBufFormats::from([(rgb, vec![18])])).is_empty());
        assert_eq!(
            scanout_indices(&formats, &DmaBufFormats::from([(rgb, vec![17])])),
            [0]
        );
        // The original GLES-only implicit fallback is retained.
        let (legacy, _) = indexed(&DmaBufFormats::from([(rgb, vec![])]), true);
        assert_eq!(
            scanout_indices(&legacy, &DmaBufFormats::from([(rgb, vec![])])),
            [0]
        );
    }
}
