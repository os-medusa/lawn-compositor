// SPDX-License-Identifier: BSD-3-Clause

//! Optional FB_DAMAGE_CLIPS hint for an exactly staged native EGL primary.
//! The complete framebuffer must still be rendered and valid for scanout.
use super::scanout_controller::PlaneContent;
use crate::{
    render::{damage::physical_damage_region, output_render_context::OutputRenderContext},
    scene::scene::StagedDisplayDamage,
};
use lawn_toolkit::base::{
    geometry::{Rect, Size},
    region::Region,
};
use std::rc::Rc;

const MAX_CLIPS: usize = 64;
const _: () = assert!(std::mem::size_of::<drm_ffi::drm_mode_rect>() == 16);

#[derive(Clone)]
pub struct PrimaryDamage {
    domain: Rc<()>,
    framebuffer: u32,
    context: OutputRenderContext,
    pixels: Region,
    base: Option<(u64, u64)>, // exact scene tracker scope and presented token
}
impl PrimaryDamage {
    /// Native-only origin: the changed pixel region of this successful EGL
    /// swap, NOT the historical back-buffer repair region.
    pub(crate) fn from_swap(
        domain: Rc<()>,
        framebuffer: u32,
        context: OutputRenderContext,
        pixels: &Region,
    ) -> Self {
        Self {
            domain,
            framebuffer,
            context,
            pixels: if pixels.rect_count() > MAX_CLIPS {
                Region::from(pixels.bounding_rect())
            } else {
                pixels.clone()
            },
            base: None,
        }
    }
    pub(crate) fn certify(
        mut self,
        proof: StagedDisplayDamage,
        context: &OutputRenderContext,
    ) -> Option<Self> {
        let size = context.native_target_size;
        if self.framebuffer == 0
            || self.context != *context
            || proof.token != context.frame
            || context.frame == 0
            || context.scale != 1.0
            || context.transform != 0
            || context.logical_viewport.x() == i32::MIN
            || context.logical_viewport.y() == i32::MIN
            || context.logical_viewport.size() != size
            || (!context.native_content_rect.is_empty()
                && context.native_content_rect != Rect::from(size))
            || context.color_mode != crate::render::color_description::OutputColorMode::Sdr
            || context.has_hdr_content
            || size.is_empty()
        {
            return None;
        }
        let debt = physical_damage_region(&proof.damage, context, size);
        if !debt.subtracted(&self.pixels).is_empty() {
            return None;
        }
        self.base = Some((proof.scope, proof.presented));
        Some(self)
    }
}

/// Cannot be manufactured from a framebuffer ID or EGL buffer-age alone.
pub(super) struct QualifiedPrimaryDamage {
    pub(super) plane: u32,
    pub(super) bytes: Vec<u8>,
}
impl QualifiedPrimaryDamage {
    pub(super) fn qualify(
        previous: &[PlaneContent],
        current: &[PlaneContent],
        size: Size,
    ) -> Option<Self> {
        let [previous] = previous else { return None };
        let [current] = current else { return None };
        let full = Rect::from(size);
        if previous.is_direct_scanout()
            || current.is_direct_scanout()
            || previous.framebuffer_id == 0
            || current.framebuffer_id == 0
            || previous.plane_id != current.plane_id
            || current.plane_id == 0
            || previous.format != current.format
            || previous.modifier != current.modifier
            || previous.source_rect != full
            || current.source_rect != full
            || previous.display_rect != full
            || current.display_rect != full
        {
            return None;
        }
        let old = previous.primary_damage.as_ref()?;
        let new = current.primary_damage.as_ref()?;
        let (old_scope, _) = old.base?;
        let (scope, base) = new.base?;
        if old.framebuffer != previous.framebuffer_id
            || new.framebuffer != current.framebuffer_id
            || old_scope != scope
            || base != old.context.frame
            || new.context.frame <= base
            || !Rc::ptr_eq(&old.domain, &new.domain)
            || old.context.output_id != new.context.output_id
            || old.context.logical_viewport != new.context.logical_viewport
            || old.context.native_target_size != size
            || new.context.native_target_size != size
            || old.context.reference_white != new.context.reference_white
            || old.context.peak_luminance != new.context.peak_luminance
        {
            return None;
        }
        let bytes = encode_clips(&new.pixels, full)?;
        Some(Self {
            plane: current.plane_id,
            bytes,
        })
    }
}
fn encode_clips(pixels: &Region, full: Rect) -> Option<Vec<u8>> {
    if pixels.is_empty()
        || pixels.contains_rect(full)
        || !full.contains_rect(pixels.bounding_rect())
    {
        return None; // no useful partial proof; blob 0 is full damage
    }
    let bounds = pixels.bounding_rect();
    let rects = if pixels.rect_count() > MAX_CLIPS {
        std::slice::from_ref(&bounds)
    } else {
        pixels.rects()
    };
    let mut bytes = Vec::with_capacity(rects.len() * 16);
    for rect in rects {
        // drm_mode_rect is four signed native-endian i32 coordinates.
        // Upper edges are exclusive, and coordinates are top-left pixels.
        for value in [rect.left(), rect.top(), rect.right(), rect.bottom()] {
            bytes.extend(value.to_ne_bytes());
        }
    }
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::drm::{
        drm_device_api::{
            AtomicCommitReceipt, AtomicCommitRequest, AtomicProperty, AtomicTestRequest,
            DrmFramebufferDevice, FramebufferParams,
        },
        drm_framebuffer::DrmFramebufferImporter,
        drm_plane::DrmPlane,
        drm_properties::DrmPropertyMap,
        scanout_controller::{ScanoutConfig, ScanoutController},
    };
    use crate::render::output_scheduler::monotonic_now;
    use std::{
        cell::{Cell, RefCell},
        collections::BTreeMap,
        os::fd::BorrowedFd,
    };

    const SIZE: Size = Size::new(100, 80);
    const FORMAT: u32 = smithay::backend::allocator::Fourcc::Xrgb8888 as u32;
    const PRIMARY: u32 = 10;
    const DAMAGE_PROP: u32 = 99;
    fn context(frame: u64) -> OutputRenderContext {
        OutputRenderContext {
            output_id: "test-eDP".into(),
            frame,
            logical_viewport: Rect::new(-130, 25, SIZE.width, SIZE.height),
            native_target_size: SIZE,
            ..Default::default()
        }
    }
    fn frame(
        domain: &Rc<()>,
        token: u64,
        presented: u64,
        scope: u64,
        fb: u32,
        pixels: Rect,
    ) -> PlaneContent {
        let context = context(token);
        let proof = StagedDisplayDamage {
            token,
            presented,
            scope,
            damage: Region::from(
                pixels.translated(context.logical_viewport.x(), context.logical_viewport.y()),
            ),
        };
        let damage =
            PrimaryDamage::from_swap(domain.clone(), fb, context.clone(), &Region::from(pixels))
                .certify(proof, &context)
                .unwrap();
        PlaneContent {
            primary_damage: Some(damage),
            plane_id: PRIMARY,
            framebuffer_id: fb,
            format: FORMAT,
            modifier: 0,
            source_rect: Rect::from(SIZE),
            display_rect: Rect::from(SIZE),
            ..Default::default()
        }
    }
    fn qualify(old: &PlaneContent, new: &PlaneContent) -> Option<QualifiedPrimaryDamage> {
        QualifiedPrimaryDamage::qualify(std::slice::from_ref(old), std::slice::from_ref(new), SIZE)
    }
    fn rect_bytes(rect: Rect) -> Vec<u8> {
        [rect.left(), rect.top(), rect.right(), rect.bottom()]
            .into_iter()
            .flat_map(i32::to_ne_bytes)
            .collect()
    }
    #[test]
    fn clips_match_exact_displayed_token_not_fb_identity_or_queue_age() {
        let domain = Rc::new(());
        let old = frame(&domain, 20, 19, 7, 55, Rect::from(SIZE));
        let dirty = Rect::new(2, 3, 11, 9);
        let new = frame(&domain, 21, 20, 7, 71, dirty);
        let hint = qualify(&old, &new).unwrap();
        assert_eq!(hint.plane, PRIMARY);
        assert_eq!(hint.bytes, rect_bytes(dirty));
        // A different FB is normal for a GPU back-buffer flip. The queued
        // candidate prepared against frame 19 is not a proof against 20,
        // even if its FB ID happens to equal an older displayed FB.
        let stale = frame(&domain, 22, 19, 7, 55, dirty);
        assert!(qualify(&old, &stale).is_none());
        assert!(qualify(&old, &frame(&domain, 22, 20, 8, 55, dirty)).is_none());
        assert!(qualify(&old, &frame(&Rc::new(()), 22, 20, 7, 55, dirty)).is_none());
        let mut moved = new.clone();
        moved.framebuffer_id += 1;
        assert!(qualify(&old, &moved).is_none());
        moved = new.clone();
        moved.source_rect = moved.source_rect.translated(1, 0);
        assert!(qualify(&old, &moved).is_none());
        moved = new.clone();
        moved.modifier = 2;
        assert!(qualify(&old, &moved).is_none());
        assert!(
            QualifiedPrimaryDamage::qualify(&[old.clone(), new.clone()], &[new.clone()], SIZE)
                .is_none()
        );
        assert!(qualify(&old, &frame(&domain, 22, 20, 7, 72, Rect::from(SIZE))).is_none());
    }
    #[test]
    fn only_exact_normal_projection_and_complete_display_debt_can_be_certified() {
        let context = context(21);
        let domain = Rc::new(());
        let pixels = Region::from(Rect::new(2, 3, 11, 9));
        let proof = |damage| StagedDisplayDamage {
            token: 21,
            presented: 20,
            scope: 7,
            damage: Region::from(damage),
        };
        assert!(
            PrimaryDamage::from_swap(domain.clone(), 71, context.clone(), &pixels)
                .certify(proof(Rect::new(-128, 28, 12, 9)), &context)
                .is_none(),
            "one missing dirty pixel defeats proof"
        );
        for (transform, scale) in [(1, 1.), (2, 1.), (0, 1.25), (0, 2.)] {
            let mut altered = context.clone();
            altered.transform = transform;
            altered.scale = scale;
            assert!(
                PrimaryDamage::from_swap(domain.clone(), 71, altered.clone(), &pixels)
                    .certify(proof(Rect::new(-128, 28, 11, 9)), &altered)
                    .is_none()
            );
        }
        let mut alternate = context.clone();
        alternate.native_content_rect = Rect::new(0, 2, 100, 78);
        assert!(
            PrimaryDamage::from_swap(domain, 71, alternate.clone(), &pixels)
                .certify(proof(Rect::new(-128, 28, 11, 9)), &alternate)
                .is_none()
        );
        assert!(encode_clips(&Region::from(Rect::new(-1, 0, 2, 2)), Rect::from(SIZE)).is_none());
        assert!(encode_clips(&Region::default(), Rect::from(SIZE)).is_none());
        let scattered = Region::from_rects(&[Rect::new(2, 3, 11, 9), Rect::new(60, 40, 3, 2)]);
        assert_eq!(
            encode_clips(&scattered, Rect::from(SIZE)).unwrap(),
            scattered
                .rects()
                .iter()
                .flat_map(|rect| rect_bytes(*rect))
                .collect::<Vec<_>>()
        );
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    enum Event {
        Blob(Vec<u8>),
        Commit(Vec<AtomicProperty>, u64, Option<(u32, u32)>),
        Destroy,
    }
    #[derive(Default)]
    struct Device {
        events: RefCell<Vec<Event>>,
        live_blob: Cell<bool>,
        blob_attempts: Cell<u32>,
        refuse_hint: Cell<bool>,
        fail_blob: Cell<bool>,
        fail_all: Cell<bool>,
    }
    impl DrmFramebufferDevice for Device {
        fn prime_fd_to_handle(&self, _: BorrowedFd<'_>) -> Option<u32> {
            None
        }
        fn close_handle(&self, _: u32) -> bool {
            true
        }
        fn add_framebuffer(&self, _: &FramebufferParams) -> Option<u32> {
            None
        }
        fn remove_framebuffer(&self, _: u32) -> bool {
            true
        }
        fn test_atomic(&self, _: AtomicTestRequest<'_>) -> bool {
            true
        }
        fn create_property_blob(&self, bytes: &mut [u8]) -> Option<u32> {
            self.blob_attempts.set(self.blob_attempts.get() + 1);
            if self.fail_blob.get() {
                return None;
            }
            assert!(!self.live_blob.replace(true));
            self.events.borrow_mut().push(Event::Blob(bytes.to_vec()));
            Some(707)
        }
        fn destroy_property_blob(&self, id: u32) {
            assert_eq!(id, 707);
            assert!(self.live_blob.replace(false));
            self.events.borrow_mut().push(Event::Destroy);
        }
        fn commit_atomic(&self, request: AtomicCommitRequest<'_>) -> Option<AtomicCommitReceipt> {
            let hint = request
                .properties()
                .iter()
                .find(|p| p.property_id == DAMAGE_PROP)
                .map(|p| p.value);
            if hint == Some(707) {
                assert!(self.live_blob.get());
            }
            self.events.borrow_mut().push(Event::Commit(
                request.properties().to_vec(),
                request.event_token(),
                request.out_fence_property(),
            ));
            request
                .issue(|| {
                    (!self.fail_all.get() && !(self.refuse_hint.get() && hint == Some(707)))
                        .then_some(())
                        .ok_or(())
                })
                .ok()
        }
    }
    fn controller(device: Rc<Device>, property: bool) -> ScanoutController {
        let mut props = DrmPropertyMap::default();
        for (i, name) in [
            "FB_ID", "CRTC_ID", "SRC_X", "SRC_Y", "SRC_W", "SRC_H", "CRTC_X", "CRTC_Y", "CRTC_W",
            "CRTC_H",
        ]
        .into_iter()
        .enumerate()
        {
            props.insert(name, i as u32 + 1, 0);
        }
        if property {
            props.insert("FB_DAMAGE_CLIPS", DAMAGE_PROP, 0);
        }
        let mut crtc = DrmPropertyMap::default();
        crtc.insert("OUT_FENCE_PTR", 100, 0);
        ScanoutController::new(
            DrmFramebufferImporter::new(device),
            ScanoutConfig {
                crtc_id: 5,
                crtc_index: 0,
                connector_id: 6,
                mode_size: SIZE,
                crtc_properties: crtc,
                planes: vec![DrmPlane {
                    id: PRIMARY,
                    possible_crtcs: 1,
                    plane_type: drm_ffi::DRM_PLANE_TYPE_PRIMARY,
                    properties: props,
                    formats: BTreeMap::from([(FORMAT, vec![0])]),
                }],
                ..Default::default()
            },
        )
    }
    fn commit(
        controller: &mut ScanoutController,
        plane: &PlaneContent,
        hint: Option<&QualifiedPrimaryDamage>,
        modeset: bool,
    ) -> bool {
        let mut fence = crate::render::sync_fence::SyncFence::default();
        controller
            .commit_for_refresh(
                std::slice::from_ref(plane),
                modeset,
                Some(41),
                20,
                Some(&mut fence),
                false,
                None,
                None,
                hint,
                &monotonic_now,
                || true,
            )
            .is_some()
    }
    fn clip_values(events: &[Event]) -> Vec<Option<u64>> {
        events
            .iter()
            .filter_map(|event| match event {
                Event::Commit(props, _, _) => Some(
                    props
                        .iter()
                        .find(|p| p.property_id == DAMAGE_PROP)
                        .map(|p| p.value),
                ),
                _ => None,
            })
            .collect()
    }
    #[test]
    fn property_blob_lifetime_and_optional_full_retry_preserve_same_planes() {
        let domain = Rc::new(());
        let old = frame(&domain, 20, 19, 7, 55, Rect::from(SIZE));
        let new = frame(&domain, 21, 20, 7, 71, Rect::new(4, 5, 8, 6));
        let hint = qualify(&old, &new).unwrap();
        let device = Rc::new(Device::default());
        let mut ctrl = controller(device.clone(), true);
        assert!(commit(&mut ctrl, &old, None, false));
        assert!(commit(&mut ctrl, &new, Some(&hint), false));
        assert_eq!(ctrl.damage_clips_accepted(), 1);
        assert_eq!(
            clip_values(&device.events.borrow()),
            vec![Some(0), Some(707)]
        );
        assert!(!device.live_blob.get());
        assert_eq!(device.events.borrow()[1], Event::Blob(hint.bytes.clone()));
        assert_eq!(device.events.borrow().last(), Some(&Event::Destroy));
        // A normal zero-hint or modeset must clear last plane damage.
        assert!(commit(&mut ctrl, &new, Some(&hint), true));
        assert_eq!(clip_values(&device.events.borrow()).last(), Some(&Some(0)));
        device.refuse_hint.set(true);
        let offset = device.events.borrow().len();
        assert!(commit(&mut ctrl, &new, Some(&hint), false));
        {
            let records = device.events.borrow();
            let events = &records[offset..];
            assert_eq!(clip_values(events), vec![Some(707), Some(0)]);
            assert_eq!(events.len(), 4);
            let (
                Event::Commit(first, first_token, first_fence),
                Event::Commit(second, second_token, second_fence),
            ) = (&events[1], &events[2])
            else {
                panic!("same prepared atomic retries")
            };
            assert_eq!(first_token, second_token);
            assert_eq!(first_fence, second_fence);
            assert_eq!(
                first
                    .iter()
                    .filter(|p| p.property_id != DAMAGE_PROP)
                    .collect::<Vec<_>>(),
                second
                    .iter()
                    .filter(|p| p.property_id != DAMAGE_PROP)
                    .collect::<Vec<_>>()
            );
            assert_eq!(events[3], Event::Destroy);
        }
        assert!(!device.live_blob.get());
        assert_eq!(ctrl.damage_clips_accepted(), 1);
        let offset = device.events.borrow().len();
        assert!(commit(&mut ctrl, &new, Some(&hint), false));
        assert_eq!(
            clip_values(&device.events.borrow()[offset..]),
            vec![Some(0)]
        );
        assert_eq!(device.events.borrow().len() - offset, 1);
    }
    #[test]
    fn absent_property_or_unavailable_blob_uses_one_full_update() {
        let domain = Rc::new(());
        let old = frame(&domain, 20, 19, 7, 55, Rect::from(SIZE));
        let new = frame(&domain, 21, 20, 7, 71, Rect::new(4, 5, 8, 6));
        let hint = qualify(&old, &new).unwrap();
        for property in [false, true] {
            let device = Rc::new(Device::default());
            let mut ctrl = controller(device.clone(), property);
            assert!(commit(&mut ctrl, &old, None, false));
            device.fail_blob.set(true);
            assert!(commit(&mut ctrl, &new, Some(&hint), false));
            assert_eq!(
                clip_values(&device.events.borrow()),
                vec![property.then_some(0); 2]
            );
            assert_eq!(device.events.borrow().len(), 2);
            assert_eq!(ctrl.damage_clips_accepted(), 0);
            assert_eq!(device.blob_attempts.get(), u32::from(property));
        }
    }
    #[test]
    fn two_rejected_commits_do_not_blacklist_hint_without_accepted_fallback() {
        let domain = Rc::new(());
        let old = frame(&domain, 20, 19, 7, 55, Rect::from(SIZE));
        let new = frame(&domain, 21, 20, 7, 71, Rect::new(4, 5, 8, 6));
        let hint = qualify(&old, &new).unwrap();
        let device = Rc::new(Device::default());
        let mut ctrl = controller(device.clone(), true);
        assert!(commit(&mut ctrl, &old, None, false));
        device.fail_all.set(true);
        assert!(!commit(&mut ctrl, &new, Some(&hint), false));
        assert!(!device.live_blob.get());
        assert_eq!(ctrl.damage_clips_accepted(), 0);
        device.fail_all.set(false);
        assert!(commit(&mut ctrl, &new, Some(&hint), false));
        assert_eq!(ctrl.damage_clips_accepted(), 1);
        assert_eq!(
            clip_values(&device.events.borrow()),
            vec![Some(0), Some(707), Some(0), Some(707)]
        );
    }

    #[derive(Clone, Copy)]
    enum AfterCertificate {
        NoMutation,
        IndependentOwner,
        SameOwner,
    }

    #[test]
    fn software_egl_scene_drives_recording_kms_hints_and_same_frame_full_retry() {
        recording_kms(None);
        recording_kms(Some(AfterCertificate::NoMutation));
    }

    #[test]
    fn independent_scene_mutation_preserves_the_kms_damage_hint() {
        recording_kms(Some(AfterCertificate::IndependentOwner));
    }

    #[test]
    fn local_scene_mutation_forgets_only_the_current_hint_not_next_damage() {
        recording_kms(Some(AfterCertificate::SameOwner));
    }

    fn recording_kms(change: Option<AfterCertificate>) {
        use crate::{
            backend::drm::{
                composited_buffer::CompositedBuffer,
                drm_output_frames::DrmOutputFrames,
                drm_output_runtime::DrmOutputRuntime,
                page_flip_events::DrmPageFlipSource,
                scene_output_host::{
                    CompositedTarget, SceneDrawCallbacks, SceneDrawSettings, SceneOutputDrawHost,
                },
                submitted_frame::CompositedFrameStorage,
            },
            compositor::{fence_watch::SurfaceDispatcher, output::Output},
            core::main_loop::MainLoop,
            display::output_frame_binding::{FrameTokens, OutputFrameBinding},
            render::{
                egl_context::EglContext,
                egl_render_target::EglRenderTarget,
                egl_renderer::EglRenderer,
                output_scheduler::{Reason, SECOND},
                renderer::Color,
            },
            scene::{node_behavior::ColorNode, scene::Scene},
        };
        use std::{os::unix::net::UnixDatagram, time::Duration};

        struct RecordingStorage;
        impl CompositedFrameStorage for RecordingStorage {}
        type FinishHook = Rc<Cell<Option<Box<dyn FnOnce()>>>>;
        struct Target {
            after_certificate: FinishHook,
            pbuffer: Rc<RefCell<EglRenderTarget>>,
            recording_certificate: bool,
            fb: u32,
        }
        impl CompositedTarget for Target {
            fn begin(&mut self, renderer: &mut EglRenderer) -> bool {
                renderer.begin_frame(self.pbuffer.clone())
            }
            fn finish(&mut self, renderer: &mut EglRenderer) -> (bool, Option<CompositedBuffer>) {
                if !renderer.end_frame(&self.pbuffer) {
                    return (false, None);
                }
                self.fb += 1;
                // Real EGL changed-pixel export, synthetic KMS FB/owner.
                // This test target makes no actual GBM scanout claim.
                let damage = self
                    .recording_certificate
                    .then(|| self.pbuffer.borrow().recording_present_damage(self.fb))
                    .flatten();
                // Only armed on the measured frame: renderer work and the
                // real swap certificate exist, but the host hasn't bound
                // that certificate to the scene ledger yet.
                if let Some(hook) = self.after_certificate.take() {
                    assert!(damage.is_some());
                    hook();
                }
                (
                    true,
                    Some(CompositedBuffer {
                        primary: PlaneContent {
                            plane_id: PRIMARY,
                            framebuffer_id: self.fb,
                            format: FORMAT,
                            source_rect: Rect::from(SIZE),
                            display_rect: Rect::from(SIZE),
                            primary_damage: damage,
                            ..Default::default()
                        },
                        storage: Box::new(RecordingStorage),
                    }),
                )
            }
        }
        let certificate = change.is_some();
        let after_certificate = FinishHook::default();
        {
            let main = MainLoop::new().unwrap();
            let device = Rc::new(Device::default());
            let ctrl = controller(device.clone(), true);
            let (reader, writer) = UnixDatagram::pair().unwrap();
            reader.set_nonblocking(true).unwrap();
            let source = Rc::new(
                DrmPageFlipSource::new(main.event_loop().clone(), Rc::new(reader)).unwrap(),
            );
            let driver =
                DrmOutputFrames::new(ctrl, source, 20, 100., monotonic_now, true, true, || true);
            let scene = Rc::new(Scene::default());
            scene.set_size(SIZE);
            let region = Rect::new(3, 7, 11, 13);
            let node = ColorNode::create(
                Color {
                    r: 1.,
                    g: 0.,
                    b: 0.,
                    a: 1.,
                },
                "changing ordinary UI",
            );
            node.set_geometry(region);
            let node = scene.root().add_child(node).unwrap();
            let egl = EglContext::create_surfaceless(8).unwrap();
            let renderer = Rc::new(RefCell::new(EglRenderer::new(egl.clone())));
            let compositor =
                SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
            let slot = Rc::new(RefCell::new(None));
            let host = SceneOutputDrawHost::new(
                renderer,
                Target {
                    after_certificate: after_certificate.clone(),
                    pbuffer: Rc::new(RefCell::new(
                        EglRenderTarget::create_pbuffer(&egl, SIZE).unwrap(),
                    )),
                    recording_certificate: certificate,
                    fb: 50,
                },
                scene.clone(),
                slot.clone(),
                Rc::new(SceneDrawSettings::default()),
                SceneDrawCallbacks::default(),
            );
            let runtime = DrmOutputRuntime::new(driver, host, main.event_loop().clone());
            let binding = OutputFrameBinding::new(
                compositor,
                &runtime,
                Output {
                    name: "kms-clip-test".into(),
                    display_id: "kms-clip-test".into(),
                    pixel_size: SIZE,
                    ..Default::default()
                },
                Rc::new(FrameTokens::default()),
                false,
            )
            .unwrap();
            slot.replace(Some(binding));
            let mut sequence = 0u32;
            let mut flip = |frame: u64| {
                sequence += 1;
                let token = runtime
                    .inspect(|driver| driver.token_for_frame(frame).unwrap())
                    .unwrap();
                let now = monotonic_now();
                let mut bytes = Vec::new();
                bytes.extend(drm_ffi::DRM_EVENT_FLIP_COMPLETE.to_ne_bytes());
                bytes.extend(32u32.to_ne_bytes());
                bytes.extend(token.to_ne_bytes());
                for value in [
                    (now / SECOND) as u32,
                    ((now % SECOND) / 1000) as u32,
                    sequence,
                    5,
                ] {
                    bytes.extend(value.to_ne_bytes());
                }
                writer.send(&bytes).unwrap();
                main.event_loop().dispatch().unwrap();
                assert!(runtime.take_error().is_none());
            };
            assert!(runtime.enable().unwrap());
            flip(1); // initial blocking modeset has its own exact cookie
            // Let any automatic startup/full-repair wake settle *before*
            // comparing ordinary change frames and their new damage debt.
            for _ in 0..100 {
                main.event_loop().dispatch().unwrap();
                if let Some(frame) = runtime
                    .inspect(|driver| driver.frames().pending_frame())
                    .unwrap()
                {
                    flip(frame);
                }
                if runtime.wakeup_armed().is_none() && runtime.timeout_armed().is_none() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(runtime.wakeup_armed().is_none() && runtime.timeout_armed().is_none());
            let scheduled_frame = || {
                runtime.schedule_frame(Reason::Scene, false);
                for _ in 0..200 {
                    main.event_loop().dispatch().unwrap();
                    if let Some(frame) = runtime
                        .inspect(|driver| driver.frames().pending_frame())
                        .unwrap()
                    {
                        return frame;
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
                panic!("ordinary native render did not commit");
            };
            let next_frame = |color: Color| {
                node.with(|node| ColorNode::set_color(node, color)).unwrap();
                scheduled_frame()
            };
            // Establish a normal observed certificate. Warm-up or a first
            // target swap cannot pretend that initial modeset was its base.
            flip(next_frame(Color {
                r: 0.,
                g: 1.,
                b: 0.,
                a: 1.,
            }));
            flip(next_frame(Color {
                r: 0.,
                g: 0.,
                b: 1.,
                a: 1.,
            }));
            let before = runtime.inspect(|driver| driver.statistics()).unwrap();
            let start = device.events.borrow().len();
            flip(next_frame(Color {
                r: 1.,
                g: 0.,
                b: 0.,
                a: 1.,
            }));
            let after = runtime.inspect(|driver| driver.statistics()).unwrap();
            assert_eq!(after.renders - before.renders, 1);
            assert_eq!(after.normal_commits - before.normal_commits, 1);
            assert_eq!(
                after.damage_clips_accepted - before.damage_clips_accepted,
                u64::from(certificate)
            );
            {
                let events = device.events.borrow();
                assert_eq!(
                    clip_values(&events[start..]),
                    vec![Some(if certificate { 707 } else { 0 })]
                );
                if certificate {
                    assert_eq!(events[start], Event::Blob(rect_bytes(region)));
                }
            }
            if let Some(change) = change {
                let local = node.clone();
                after_certificate.set(Some(Box::new(move || match change {
                    AfterCertificate::NoMutation => std::thread::spawn(|| ()).join().unwrap(),
                    AfterCertificate::IndependentOwner => std::thread::spawn(|| {
                        crate::scene::node::Node::default().notify_changed();
                    })
                    .join()
                    .unwrap(),
                    AfterCertificate::SameOwner => assert!(
                        local
                            .with(|n| {
                                ColorNode::set_color(
                                    n,
                                    Color {
                                        r: 1.,
                                        g: 0.,
                                        b: 1.,
                                        a: 1.,
                                    },
                                )
                            })
                            .unwrap()
                    ),
                })));
                device.refuse_hint.set(true);
                let start = device.events.borrow().len();
                let pending = next_frame(Color {
                    r: 1.,
                    g: 1.,
                    b: 0.,
                    a: 1.,
                });
                let stats = runtime.inspect(|driver| driver.statistics()).unwrap();
                assert_eq!(stats.renders - after.renders, 1);
                assert_eq!(stats.normal_commits - after.normal_commits, 1);
                assert_eq!(stats.damage_clips_accepted, after.damage_clips_accepted);
                if matches!(change, AfterCertificate::SameOwner) {
                    // No hint (and no retry): the complete yellow buffer is
                    // valid, but does not include the later magenta mutation.
                    assert_eq!(clip_values(&device.events.borrow()[start..]), vec![Some(0)]);
                    flip(pending);
                    let start = device.events.borrow().len();
                    // Request the next frame without any new mutation. Its
                    // shown predecessor lacks a certificate for qualification.
                    flip(scheduled_frame());
                    assert_eq!(clip_values(&device.events.borrow()[start..]), vec![Some(0)]);
                } else {
                    let events = device.events.borrow();
                    let retries = &events[start..];
                    assert_eq!(clip_values(retries), vec![Some(707), Some(0)]);
                    let (Event::Commit(a, t1, f1), Event::Commit(b, t2, f2)) =
                        (&retries[1], &retries[2])
                    else {
                        panic!("real same-frame recording commits")
                    };
                    assert_eq!(t1, t2);
                    assert_eq!(f1, f2);
                    assert_eq!(
                        a.iter()
                            .filter(|p| p.property_id != DAMAGE_PROP)
                            .collect::<Vec<_>>(),
                        b.iter()
                            .filter(|p| p.property_id != DAMAGE_PROP)
                            .collect::<Vec<_>>()
                    );
                    drop(events);
                    flip(pending);
                }
            }
        }
    }
}
