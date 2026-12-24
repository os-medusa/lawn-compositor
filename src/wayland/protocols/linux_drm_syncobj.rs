// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/buffer.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::ProtocolState;
use crate::{
    compositor::{
        buffer::{BufferRelease, TimelineId},
        sub_surface::{SurfaceHierarchy, SurfaceId},
        surface_observer::{ObserverId, SurfaceObserver},
    },
    render::{
        drm_syncobj::{SyncobjDevice, SyncobjTimeline},
        sync_fence::SyncFence,
    },
    wayland::server::Server,
};
use std::{
    cell::{Cell, RefCell},
    io,
    rc::Rc,
};
use wayland_protocols::wp::linux_drm_syncobj::v1::server::{
    wp_linux_drm_syncobj_manager_v1 as manager, wp_linux_drm_syncobj_surface_v1 as surface,
    wp_linux_drm_syncobj_timeline_v1 as timeline,
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak as WlWeak,
    backend::{ClientId, GlobalId},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct SyncobjDeviceId(u64);
#[derive(Clone, Copy, Debug, Default)]
pub struct SyncobjCommit {
    pub buffer: bool,
    pub explicit_sync_buffer: bool,
    pub acquire: bool,
    pub release: bool,
    pub conflicting: bool,
}
pub fn syncobj_commit_error(c: SyncobjCommit) -> Option<surface::Error> {
    use surface::Error::*;
    if !c.buffer {
        return (c.acquire || c.release).then_some(NoBuffer);
    }
    if !c.explicit_sync_buffer {
        return Some(UnsupportedBuffer);
    }
    if !c.acquire {
        return Some(NoAcquirePoint);
    }
    if !c.release {
        return Some(NoReleasePoint);
    }
    if c.conflicting {
        return Some(ConflictingPoints);
    }
    None
}
pub struct TimelineRelease {
    timeline: Rc<dyn SyncobjTimeline>,
    point: u64,
    signalled: Cell<bool>,
}
impl TimelineRelease {
    pub fn new(timeline: Rc<dyn SyncobjTimeline>, point: u64) -> Self {
        Self {
            timeline,
            point,
            signalled: Cell::new(false),
        }
    }
}
impl BufferRelease for TimelineRelease {
    fn signal(&self, fence: SyncFence) {
        if !self.signalled.replace(true) && !self.timeline.signal(self.point, &fence) {
            eprintln!("Failed to signal a DRM syncobj release point");
        }
    }
    fn timeline(&self) -> Option<TimelineId> {
        Some(self.timeline.id())
    }
    fn timeline_point(&self) -> u64 {
        self.point
    }
}
impl Drop for TimelineRelease {
    fn drop(&mut self) {
        self.signal(SyncFence::default());
    }
}

pub(super) struct SyncobjSurface {
    resource: WlWeak<surface::WpLinuxDrmSyncobjSurfaceV1>,
    surface: Cell<Option<SurfaceId>>,
    observer: Cell<Option<ObserverId>>,
    acquire: RefCell<Option<(TimelineId, u64)>>,
    release: RefCell<Option<(TimelineId, u64)>>,
}
impl SyncobjSurface {
    fn new(resource: &surface::WpLinuxDrmSyncobjSurfaceV1, id: SurfaceId) -> Rc<Self> {
        Rc::new(Self {
            resource: resource.downgrade(),
            surface: Cell::new(Some(id)),
            observer: Cell::new(None),
            acquire: RefCell::default(),
            release: RefCell::default(),
        })
    }
    fn attach(self: &Rc<Self>, tree: &mut SurfaceHierarchy) -> bool {
        let Some(id) = self.surface.get() else {
            return false;
        };
        let observer: Rc<dyn SurfaceObserver> = self.clone();
        let Some(observer) = tree.add_surface_observer(id, &observer) else {
            return false;
        };
        self.observer.set(Some(observer));
        true
    }
    fn detach(&self, tree: &mut SurfaceHierarchy) {
        if let (Some(id), Some(observer)) = (self.surface.take(), self.observer.take()) {
            tree.remove_surface_observer(id, observer);
        }
    }
}
impl SurfaceObserver for SyncobjSurface {
    fn on_surface_destroying(&self, tree: &mut SurfaceHierarchy, _: SurfaceId) {
        self.detach(tree);
    }
    fn on_surface_commit_requested(
        &self,
        tree: &mut SurfaceHierarchy,
        id: SurfaceId,
    ) -> Option<crate::compositor::surface_observer::InstallRoleState> {
        let Some(model) = tree.surface(id) else {
            return None;
        };
        let acquire = self.acquire.borrow_mut().take();
        let release = self.release.borrow_mut().take();
        let buffer = model.last_commit_attached_buffer();
        let commit = SyncobjCommit {
            buffer,
            explicit_sync_buffer: buffer && model.last_commit_buffer_supports_explicit_sync(),
            acquire: acquire.is_some(),
            release: release.is_some(),
            conflicting: acquire
                .zip(release)
                .is_some_and(|((at, ap), (rt, rp))| at == rt && ap >= rp),
        };
        if let (Some(error), Ok(resource)) = (syncobj_commit_error(commit), self.resource.upgrade())
        {
            let message = match error {
                surface::Error::NoBuffer => "a timeline point was set without a buffer",
                surface::Error::UnsupportedBuffer => "the buffer cannot be synchronized explicitly",
                surface::Error::NoAcquirePoint => "a buffer was committed without an acquire point",
                surface::Error::NoReleasePoint => "a buffer was committed without a release point",
                surface::Error::ConflictingPoints => {
                    "the release point does not follow the acquire point on the same timeline"
                }
                _ => "invalid syncobj commit",
            };
            resource.post_error(error, message);
        }
        None
    }
}
/// Same probe as the source: create alone is insufficient. Both the
/// signal eventfd for a not-yet-submitted point and signaling must work.
pub fn create_linux_drm_syncobj_global(
    server: &Rc<Server<ProtocolState>>,
    device: Rc<dyn SyncobjDevice>,
) -> io::Result<Option<GlobalId>> {
    if !device.supports_timeline_wait_signal() {
        return Ok(None);
    }
    let id = server.with_state_mut(|state| {
        state.next_syncobj_device = state
            .next_syncobj_device
            .checked_add(1)
            .expect("syncobj device identity exhaustion");
        let id = SyncobjDeviceId(state.next_syncobj_device);
        state.syncobj_devices.insert(id, device);
        id
    })?;
    Ok(Some(
        server
            .handle()
            .create_global::<ProtocolState, manager::WpLinuxDrmSyncobjManagerV1, _>(1, id),
    ))
}
impl GlobalDispatch<manager::WpLinuxDrmSyncobjManagerV1, SyncobjDeviceId> for ProtocolState {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        r: New<manager::WpLinuxDrmSyncobjManagerV1>,
        id: &SyncobjDeviceId,
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(r, *id);
    }
}
impl Dispatch<manager::WpLinuxDrmSyncobjManagerV1, SyncobjDeviceId> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        r: &manager::WpLinuxDrmSyncobjManagerV1,
        request: manager::Request,
        id: &SyncobjDeviceId,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            manager::Request::GetSurface { id, surface } => {
                let native = init.init(id, ());
                let Some(surface_id) = state
                    .surface_resources
                    .surface_from_resource(&surface)
                    .filter(|_| surface.client().is_some_and(|c| c.id() == client.id()))
                else {
                    return;
                };
                if state
                    .syncobj_surfaces
                    .values()
                    .any(|s| s.surface.get() == Some(surface_id))
                {
                    r.post_error(
                        manager::Error::SurfaceExists,
                        "the surface already has a synchronization object",
                    );
                    return;
                }
                let binding = SyncobjSurface::new(&native, surface_id);
                if state.mutate_surfaces(|tree| binding.attach(tree)) == Some(true) {
                    state.syncobj_surfaces.insert(native.id(), binding);
                }
            }
            manager::Request::ImportTimeline {
                id: timeline_id,
                fd,
            } => {
                let native = init.init(timeline_id, ());
                if let Some(timeline) = state
                    .syncobj_devices
                    .get(id)
                    .and_then(|d| d.import_timeline(fd))
                {
                    state.syncobj_timelines.insert(native.id(), timeline);
                } else {
                    r.post_error(
                        manager::Error::InvalidTimeline,
                        "the timeline could not be imported",
                    );
                }
            }
            _ => {}
        }
    }
}
impl Dispatch<surface::WpLinuxDrmSyncobjSurfaceV1, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        r: &surface::WpLinuxDrmSyncobjSurfaceV1,
        request: surface::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let (timeline, hi, lo, acquire) = match request {
            surface::Request::SetAcquirePoint {
                timeline,
                point_hi,
                point_lo,
            } => (timeline, point_hi, point_lo, true),
            surface::Request::SetReleasePoint {
                timeline,
                point_hi,
                point_lo,
            } => (timeline, point_hi, point_lo, false),
            _ => return,
        };
        let Some(binding) = state.syncobj_surfaces.get(&r.id()).cloned() else {
            return;
        };
        let Some(surface) = binding.surface.get() else {
            r.post_error(
                surface::Error::NoSurface,
                "the associated wl_surface was destroyed",
            );
            return;
        };
        let Some(timeline) = state
            .syncobj_timelines
            .get(&timeline.id())
            .filter(|_| timeline.client().is_some_and(|c| c.id() == client.id()))
            .cloned()
        else {
            return;
        };
        let point = (u64::from(hi) << 32) | u64::from(lo);
        state.mutate_surfaces(|tree| {
            if let Some(model) = tree.surface_mut(surface) {
                let entry = Some((timeline.id(), point));
                if acquire {
                    binding.acquire.replace(entry);
                    model.set_acquire_point(timeline, point);
                } else {
                    binding.release.replace(entry);
                    model.set_buffer_release(Some(Rc::new(TimelineRelease::new(timeline, point))));
                }
            }
        });
    }
    fn destroyed(state: &mut Self, _: ClientId, r: &surface::WpLinuxDrmSyncobjSurfaceV1, _: &()) {
        if let Some(binding) = state.syncobj_surfaces.remove(&r.id()) {
            state
                .surfaces
                .mutate_when_idle(move |tree| binding.detach(tree));
        }
    }
}
impl Dispatch<timeline::WpLinuxDrmSyncobjTimelineV1, ()> for ProtocolState {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &timeline::WpLinuxDrmSyncobjTimelineV1,
        _: timeline::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
    fn destroyed(state: &mut Self, _: ClientId, r: &timeline::WpLinuxDrmSyncobjTimelineV1, _: &()) {
        state.syncobj_timelines.remove(&r.id());
    }
}
