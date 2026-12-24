// Copyright 2018 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/ozone/platform/drm/gpu/drm_framebuffer.{h,cc}
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Source scanout-test subset: actual DMA-BUF description, buffer owner and
//! per-device GEM/FB lifetime with a recording DRM device. Native ioctl
//! failures exercise the real Linux adapter; no physical GPU available.
use lawn_compositor::{
    backend::drm::{
        drm_device_api::{
            AtomicProperty, AtomicTestRequest, FramebufferParams, NativePrimeDevice,
            PrimeFramebufferDevice,
        },
        drm_framebuffer::PrimeFramebufferImporter,
    },
    compositor::{dmabuf_buffer::DmaBufBuffer, surface::SurfaceBuffer},
    render::{
        dmabuf::{DmaBufAttributes, DmaBufDevice, DmaBufFormats, DmaBufPlane},
        texture::{Texture, TextureMetadata},
    },
};
use lawn_toolkit::base::geometry::Size;
use smithay::{
    backend::allocator::{Fourcc, Modifier},
    reexports::drm,
};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    os::fd::{AsFd, BorrowedFd},
    os::unix::net::UnixStream,
    rc::Rc,
};

const TILED: u64 = 0x0100_0000_0000_0001;
const SIZE: Size = Size::new(64, 48);
#[derive(Clone, Debug, PartialEq, Eq)]
enum Event {
    Prime,
    Add(FramebufferParams),
    Remove(u32),
    Close(u32),
    Test(Vec<AtomicProperty>),
}
#[derive(Default)]
struct FakeDevice {
    handles: RefCell<VecDeque<Option<u32>>>,
    framebuffers: Cell<u32>,
    fail_add: Cell<bool>,
    test_results: RefCell<VecDeque<bool>>,
    events: RefCell<Vec<Event>>,
}
impl FakeDevice {
    fn new(handles: Vec<Option<u32>>) -> Rc<Self> {
        Rc::new(Self {
            handles: RefCell::new(handles.into()),
            framebuffers: Cell::new(100),
            ..Default::default()
        })
    }
    fn events(&self) -> Vec<Event> {
        self.events.borrow().clone()
    }
}
impl PrimeFramebufferDevice for FakeDevice {
    fn prime_fd_to_handle(&self, _: BorrowedFd<'_>) -> Option<u32> {
        self.events.borrow_mut().push(Event::Prime);
        self.handles.borrow_mut().pop_front().flatten()
    }
    fn close_handle(&self, handle: u32) -> bool {
        self.events.borrow_mut().push(Event::Close(handle));
        true
    }
    fn add_framebuffer(&self, params: &FramebufferParams) -> Option<u32> {
        self.events.borrow_mut().push(Event::Add(params.clone()));
        if self.fail_add.get() {
            return None;
        }
        let id = self.framebuffers.get();
        self.framebuffers.set(id + 1);
        Some(id)
    }
    fn test_atomic(&self, request: AtomicTestRequest<'_>) -> bool {
        self.events
            .borrow_mut()
            .push(Event::Test(request.properties().to_vec()));
        self.test_results.borrow_mut().pop_front().unwrap_or(true)
    }
    fn remove_framebuffer(&self, id: u32) -> bool {
        self.events.borrow_mut().push(Event::Remove(id));
        true
    }
}
struct TestTexture(Size, TextureMetadata);
impl Texture for TestTexture {
    fn metadata(&self) -> &TextureMetadata {
        &self.1
    }
    fn size(&self) -> Size {
        self.0
    }
}
#[derive(Default)]
struct TextureDevice(DmaBufFormats);
impl DmaBufDevice for TextureDevice {
    fn dma_buf_formats(&self) -> &DmaBufFormats {
        &self.0
    }
    fn dma_buf_main_device(&self) -> libc::dev_t {
        0
    }
    fn import_dma_buf(&mut self, attrs: &DmaBufAttributes) -> Option<Box<dyn Texture>> {
        Some(Box::new(TestTexture(
            attrs.size(),
            TextureMetadata::default(),
        )))
    }
}
fn attrs(format: u32, modifier: u64, planes: usize) -> DmaBufAttributes {
    let planes = (0..planes)
        .map(|i| {
            let (fd, _peer) = UnixStream::pair().unwrap();
            DmaBufPlane {
                fd: fd.into(),
                offset: i as u32 * 128,
                stride: 256 + i as u32 * 64,
            }
        })
        .collect();
    DmaBufAttributes::new(SIZE, format, modifier, false, planes)
}
fn buffer(format: u32, modifier: u64, planes: usize) -> Rc<dyn SurfaceBuffer> {
    Rc::new(
        DmaBufBuffer::create(
            Some(&mut TextureDevice::default()),
            attrs(format, modifier, planes),
        )
        .unwrap(),
    )
}

#[test]
fn import_preserves_format_modifier_and_plane_layout() {
    let device = FakeDevice::new(vec![Some(7), Some(8)]);
    let importer = PrimeFramebufferImporter::new_unshared(device.clone());
    let buffer = buffer(Fourcc::Nv12 as u32, TILED, 2);
    let info = importer
        .framebuffer_for(buffer.scanout_buffer().unwrap())
        .unwrap();
    assert_eq!(info.id, 100);
    assert_eq!(info.format, Fourcc::Nv12 as u32);
    assert_eq!(info.modifier, TILED);
    assert_eq!(info.size, SIZE);
    assert_eq!(
        device.events(),
        vec![
            Event::Prime,
            Event::Prime,
            Event::Add(FramebufferParams {
                width: 64,
                height: 48,
                format: Fourcc::Nv12 as u32,
                modifier: TILED,
                plane_count: 2,
                handles: [7, 8, 0, 0],
                strides: [256, 320, 0, 0],
                offsets: [0, 128, 0, 0],
            })
        ]
    );
    drop(buffer);
    let events = device.events();
    assert_eq!(
        &events[3..],
        &[Event::Remove(100), Event::Close(7), Event::Close(8)]
    );
}
#[test]
fn repeated_frame_uses_same_import_and_failed_import_is_not_retried() {
    let device = FakeDevice::new(vec![Some(7), None]);
    let importer = PrimeFramebufferImporter::new_unshared(device.clone());
    let good = buffer(Fourcc::Xrgb8888 as u32, TILED, 1);
    let bad = buffer(Fourcc::Xrgb8888 as u32, TILED, 1);
    let first = importer
        .framebuffer_for(good.scanout_buffer().unwrap())
        .unwrap();
    for _ in 0..3 {
        assert_eq!(
            importer
                .clone()
                .framebuffer_for(good.scanout_buffer().unwrap()),
            Some(first)
        );
        assert!(
            importer
                .framebuffer_for(bad.scanout_buffer().unwrap())
                .is_none()
        );
    }
    assert_eq!(importer.import_failures(), 1);
    assert_eq!(
        device
            .events()
            .iter()
            .filter(|e| matches!(e, Event::Add(_)))
            .count(),
        1
    );
    assert_eq!(
        device
            .events()
            .iter()
            .filter(|e| **e == Event::Prime)
            .count(),
        2
    );
    drop(importer);
    assert!(!device.events().contains(&Event::Remove(100)));
    drop(good);
    assert!(
        device
            .events()
            .ends_with(&[Event::Remove(100), Event::Close(7)])
    );
}
#[test]
fn two_framebuffers_and_duplicate_planes_share_one_gem_handle() {
    let device = FakeDevice::new(vec![Some(7), Some(7), Some(7)]);
    let importer = PrimeFramebufferImporter::new_unshared(device.clone());
    let a = buffer(Fourcc::Nv12 as u32, TILED, 2);
    let b = buffer(Fourcc::Xrgb8888 as u32, TILED, 1);
    assert_eq!(
        importer
            .framebuffer_for(a.scanout_buffer().unwrap())
            .unwrap()
            .id,
        100
    );
    assert_eq!(
        importer
            .framebuffer_for(b.scanout_buffer().unwrap())
            .unwrap()
            .id,
        101
    );
    drop(a);
    assert!(device.events().ends_with(&[Event::Remove(100)]));
    assert!(!device.events().contains(&Event::Close(7)));
    drop(b);
    assert!(
        device
            .events()
            .ends_with(&[Event::Remove(101), Event::Close(7)])
    );
    assert_eq!(
        device
            .events()
            .iter()
            .filter(|e| **e == Event::Close(7))
            .count(),
        1
    );
}
#[test]
fn prime_partial_failure_and_add_failure_release_owned_handles_once() {
    let device = FakeDevice::new(vec![Some(7), None, Some(8), Some(8)]);
    let importer = PrimeFramebufferImporter::new_unshared(device.clone());
    let a = buffer(Fourcc::Nv12 as u32, TILED, 2);
    assert!(
        importer
            .framebuffer_for(a.scanout_buffer().unwrap())
            .is_none()
    );
    assert_eq!(
        device.events(),
        vec![Event::Prime, Event::Prime, Event::Close(7)]
    );
    device.fail_add.set(true);
    let b = buffer(Fourcc::Nv12 as u32, TILED, 2);
    assert!(
        importer
            .framebuffer_for(b.scanout_buffer().unwrap())
            .is_none()
    );
    assert_eq!(importer.import_failures(), 2);
    assert!(device.events().ends_with(&[Event::Close(8)]));
    assert_eq!(
        device
            .events()
            .iter()
            .filter(|e| **e == Event::Close(8))
            .count(),
        1
    );
    assert!(
        !device
            .events()
            .iter()
            .any(|e| matches!(e, Event::Remove(_)))
    );
}
#[test]
fn distinct_devices_do_not_share_failed_marker_or_gem_handle() {
    let a = FakeDevice::new(vec![None]);
    let b = FakeDevice::new(vec![Some(7)]);
    let importer_a = PrimeFramebufferImporter::new_unshared(a.clone());
    let importer_b = PrimeFramebufferImporter::new_unshared(b.clone());
    let buffer = buffer(Fourcc::Xrgb8888 as u32, TILED, 1);
    let scanout = buffer.scanout_buffer().unwrap();
    assert!(importer_a.framebuffer_for(scanout).is_none());
    assert!(importer_b.framebuffer_for(scanout).is_some());
    assert_ne!(importer_a.device_id(), importer_b.device_id());
    drop(buffer);
    assert_eq!(a.events(), vec![Event::Prime]);
    assert!(b.events().ends_with(&[Event::Remove(100), Event::Close(7)]));
}
#[test]
fn invalid_plane_count_or_dimensions_rejected_before_prime_import() {
    let device = FakeDevice::new(vec![]);
    let importer = PrimeFramebufferImporter::new_unshared(device.clone());
    for count in [0, 5] {
        assert!(
            importer
                .from_dma_buf(&attrs(Fourcc::Xrgb8888 as u32, TILED, count))
                .is_none()
        );
    }
    let (fd, _peer) = UnixStream::pair().unwrap();
    let invalid = DmaBufAttributes::new(
        Size::new(0, 0),
        Fourcc::Xrgb8888 as u32,
        TILED,
        false,
        vec![DmaBufPlane {
            fd: fd.into(),
            offset: 0,
            stride: 0,
        }],
    );
    assert!(importer.from_dma_buf(&invalid).is_none());
    assert!(device.events().is_empty());
}
#[test]
fn addfb2_modifier_argument_matches_source() {
    let mut params = FramebufferParams {
        modifier: TILED,
        plane_count: 2,
        ..Default::default()
    };
    assert_eq!(
        params.modifier_arguments(),
        ([TILED, TILED, 0, 0], drm_ffi::DRM_MODE_FB_MODIFIERS)
    );
    params.modifier = 0;
    assert_eq!(
        params.modifier_arguments(),
        ([0; 4], drm_ffi::DRM_MODE_FB_MODIFIERS)
    );
    params.modifier = u64::from(Modifier::Invalid);
    assert_eq!(params.modifier_arguments(), ([0; 4], 0));
}
#[test]
fn real_native_prime_addfb2_and_closefb_failure_on_non_drm_file() {
    struct TestDevice(UnixStream);
    impl AsFd for TestDevice {
        fn as_fd(&self) -> BorrowedFd<'_> {
            self.0.as_fd()
        }
    }
    impl drm::Device for TestDevice {}
    impl drm::control::Device for TestDevice {}
    let (socket, _peer) = UnixStream::pair().unwrap();
    let native = Rc::new(NativePrimeDevice::new_unshared(TestDevice(socket)));
    let importer = PrimeFramebufferImporter::new_unshared(native.clone());
    let buffer = buffer(Fourcc::Xrgb8888 as u32, TILED, 1);
    assert!(
        importer
            .framebuffer_for(buffer.scanout_buffer().unwrap())
            .is_none()
    );
    assert_eq!(importer.import_failures(), 1);
    assert!(
        native
            .add_framebuffer(&FramebufferParams {
                width: 64,
                height: 48,
                format: Fourcc::Xrgb8888 as u32,
                modifier: TILED,
                plane_count: 1,
                handles: [1, 0, 0, 0],
                strides: [256, 0, 0, 0],
                ..Default::default()
            })
            .is_none()
    );
    assert!(!native.remove_framebuffer(1));
    assert!(native.remove_framebuffer(0));
    assert!(!native.close_handle(1));
}

// Original scanout_test.cpp controller validation subset.
use lawn_compositor::{
    backend::drm::{
        drm_plane::DrmPlane,
        drm_properties::DrmPropertyMap,
        scanout_controller::{PlaneContent, ScanoutConfig, ScanoutController},
    },
    render::sync_fence::SyncFence,
    scene::{
        node::Node,
        overlay_candidate::{OverlayCandidate, OverlayPlan},
    },
};
use lawn_toolkit::base::geometry::Rect;
use std::collections::BTreeMap;
const PRIMARY: u32 = 10;
const OVERLAY: u32 = 20;
const SECOND: u32 = 30;
const CRTC: u32 = 6;
const XRGB: u32 = Fourcc::Xrgb8888 as u32;

fn plane_props(fence: bool) -> DrmPropertyMap {
    let mut props = DrmPropertyMap::default();
    for (i, name) in [
        "FB_ID", "CRTC_ID", "SRC_X", "SRC_Y", "SRC_W", "SRC_H", "CRTC_X", "CRTC_Y", "CRTC_W",
        "CRTC_H",
    ]
    .iter()
    .enumerate()
    {
        props.insert(*name, i as u32 + 1, 0);
    }
    if fence {
        props.insert("IN_FENCE_FD", 11, 0);
    }
    props
}
fn config(overlays: usize) -> ScanoutConfig {
    let mut planes = Vec::new();
    for (i, id) in [PRIMARY, OVERLAY, SECOND]
        .into_iter()
        .take(overlays + 1)
        .enumerate()
    {
        let mut props = plane_props(true);
        props.insert("zpos", 100, id as u64);
        props.insert("rotation", 101, 1);
        planes.push(DrmPlane {
            id,
            possible_crtcs: 1,
            plane_type: if i == 0 {
                drm_ffi::DRM_PLANE_TYPE_PRIMARY
            } else {
                drm_ffi::DRM_PLANE_TYPE_OVERLAY
            },
            properties: props,
            formats: BTreeMap::from([(XRGB, vec![0]), (Fourcc::Argb8888 as u32, vec![0])]),
        });
    }
    ScanoutConfig {
        crtc_index: 0,
        crtc_id: CRTC,
        connector_id: 7,
        mode_size: SIZE,
        planes,
        ..Default::default()
    }
}
fn composed(id: u32) -> PlaneContent {
    PlaneContent {
        plane_id: PRIMARY,
        framebuffer_id: id,
        format: XRGB,
        modifier: 0,
        display_rect: Rect::from(SIZE),
        source_rect: Rect::from(SIZE),
        ..Default::default()
    }
}
fn candidate(format: u32, modifier: u64, display: Rect, z: i32) -> OverlayCandidate {
    OverlayCandidate {
        buffer: buffer(format, modifier, 1),
        acquire_fence: SyncFence::default(),
        source_rect: Rect::from(SIZE),
        display_rect: display,
        opaque: true,
        z_order: z,
        node: Node::new("candidate").reference(),
    }
}
fn primary_candidate(format: u32, modifier: u64) -> OverlayPlan {
    OverlayPlan {
        primary: Some(candidate(format, modifier, Rect::from(SIZE), 0)),
        overlays: Vec::new(),
    }
}
fn overlay_candidate(z: i32) -> OverlayCandidate {
    candidate(
        XRGB,
        0,
        Rect::new(10 * z, 5 * z, SIZE.width, SIZE.height),
        z,
    )
}
fn tests(device: &FakeDevice) -> Vec<Vec<AtomicProperty>> {
    device
        .events()
        .into_iter()
        .filter_map(|e| {
            if let Event::Test(r) = e {
                Some(r)
            } else {
                None
            }
        })
        .collect()
}
fn prop(req: &[AtomicProperty], object: u32, id: u32) -> Option<u64> {
    req.iter()
        .find(|p| p.object_id == object && p.property_id == id)
        .map(|p| p.value)
}

#[test]
fn controller_plane_counts_and_fullscreen_candidate() {
    let device = FakeDevice::new(vec![Some(7)]);
    let importer = PrimeFramebufferImporter::new_unshared(device.clone());
    let mut ctl = ScanoutController::new(importer.clone(), config(2));
    assert!(ctl.has_primary_plane());
    assert_eq!(ctl.max_overlays(), 2);
    assert_eq!(
        ScanoutController::new(importer, config(0)).max_overlays(),
        0
    );
    let plan = primary_candidate(XRGB, 0);
    let planes = ctl.validate(&plan, &composed(55), 0);
    assert_eq!(planes.len(), 1);
    assert_eq!(planes[0].plane_id, PRIMARY);
    assert!(planes[0].is_direct_scanout());
    assert!(Rc::ptr_eq(
        planes[0].buffer.as_ref().unwrap(),
        &plan.primary.as_ref().unwrap().buffer
    ));
    assert_eq!(tests(&device).len(), 1);
}
#[test]
fn controller_unsupported_format_never_imports_and_unsupported_modifier_never_tests() {
    let device = FakeDevice::new(vec![Some(7)]);
    let mut ctl = ScanoutController::new(
        PrimeFramebufferImporter::new_unshared(device.clone()),
        config(2),
    );
    for format in [Fourcc::Nv12 as u32, Fourcc::Xrgb2101010 as u32] {
        let plan = primary_candidate(format, 0);
        let p = ctl.validate(&plan, &composed(55), 0);
        assert_eq!(p[0].framebuffer_id, 55);
        assert!(!p[0].is_direct_scanout());
    }
    assert!(device.events().is_empty());
    let p = ctl.validate(&primary_candidate(XRGB, TILED), &composed(55), 0);
    assert_eq!(p[0].framebuffer_id, 55);
    assert!(tests(&device).is_empty());
    assert!(device.events().iter().any(|e| matches!(e, Event::Add(_))));
}
#[test]
fn controller_failed_import_is_cached_and_other_controller_does_not_count_it_again() {
    let device = FakeDevice::new(vec![None]);
    let importer = PrimeFramebufferImporter::new_unshared(device.clone());
    let mut ctl = ScanoutController::new(importer.clone(), config(2));
    let plan = primary_candidate(XRGB, 0);
    for _ in 0..3 {
        assert_eq!(ctl.validate(&plan, &composed(55), 0)[0].framebuffer_id, 55);
    }
    let mut second = ScanoutController::new(importer, config(2));
    assert_eq!(
        second.validate(&plan, &composed(55), 0)[0].framebuffer_id,
        55
    );
    assert_eq!(ctl.import_failures(), 1);
    assert_eq!(second.import_failures(), 0);
    assert_eq!(device.events(), vec![Event::Prime]);
}
#[test]
fn controller_failed_atomic_falls_back_and_cached_import_survives() {
    let device = FakeDevice::new(vec![Some(7)]);
    device.test_results.borrow_mut().extend([false, true]);
    let mut ctl = ScanoutController::new(
        PrimeFramebufferImporter::new_unshared(device.clone()),
        config(2),
    );
    let plan = primary_candidate(XRGB, 0);
    assert_eq!(ctl.validate(&plan, &composed(55), 0)[0].framebuffer_id, 55);
    assert_eq!(ctl.test_failures(), 1);
    assert_eq!(ctl.validate(&plan, &composed(55), 0)[0].framebuffer_id, 100);
    assert_eq!(tests(&device).len(), 2);
    assert_eq!(
        device
            .events()
            .iter()
            .filter(|e| matches!(e, Event::Add(_)))
            .count(),
        1
    );
}
#[test]
fn controller_drops_topmost_overlay_until_atomic_test_passes() {
    let device = FakeDevice::new(vec![Some(7), Some(8)]);
    device.test_results.borrow_mut().extend([false, true]);
    let mut ctl = ScanoutController::new(
        PrimeFramebufferImporter::new_unshared(device.clone()),
        config(2),
    );
    let plan = OverlayPlan {
        primary: None,
        overlays: vec![overlay_candidate(1), overlay_candidate(2)],
    };
    let p = ctl.validate(&plan, &composed(55), 0);
    assert_eq!(
        p.iter().map(|c| c.plane_id).collect::<Vec<_>>(),
        vec![PRIMARY, OVERLAY]
    );
    assert!(Rc::ptr_eq(
        p[1].buffer.as_ref().unwrap(),
        &plan.overlays[0].buffer
    ));
    let attempts = tests(&device);
    assert_eq!(attempts.len(), 2);
    assert_eq!(prop(&attempts[0], SECOND, 1), Some(101));
    assert_eq!(prop(&attempts[1], SECOND, 1), None);
}
#[test]
fn controller_direct_scanout_survives_bad_overlay_and_no_composed_frame_blocks_overlays() {
    let device = FakeDevice::new(vec![Some(7), None]);
    let mut ctl = ScanoutController::new(
        PrimeFramebufferImporter::new_unshared(device.clone()),
        config(2),
    );
    let mut plan = primary_candidate(XRGB, 0);
    plan.overlays.push(overlay_candidate(1));
    let p = ctl.validate(&plan, &composed(55), 0);
    assert_eq!(p.len(), 1);
    assert!(p[0].is_direct_scanout());
    plan.primary = None;
    assert!(ctl.validate(&plan, &composed(0), 0).is_empty());
}
#[test]
fn controller_no_overlay_planes_and_missing_primary_fallback() {
    let device = FakeDevice::new(vec![Some(7)]);
    let importer = PrimeFramebufferImporter::new_unshared(device.clone());
    let mut ctl = ScanoutController::new(importer.clone(), config(0));
    let plan = OverlayPlan {
        primary: None,
        overlays: vec![overlay_candidate(1)],
    };
    assert_eq!(ctl.validate(&plan, &composed(55), 0)[0].framebuffer_id, 55);
    assert!(tests(&device).is_empty());
    let mut cfg = config(2);
    cfg.planes[0].possible_crtcs = 2;
    let mut ctl = ScanoutController::new(importer, cfg);
    assert!(!ctl.has_primary_plane());
    assert_eq!(
        ctl.validate(&primary_candidate(XRGB, 0), &composed(55), 0)[0].framebuffer_id,
        55
    );
}
#[test]
fn controller_programs_exact_geometry_and_optional_acquire_fence() {
    let device = FakeDevice::new(vec![Some(7)]);
    let mut ctl = ScanoutController::new(
        PrimeFramebufferImporter::new_unshared(device.clone()),
        config(2),
    );
    let mut plan = OverlayPlan {
        primary: None,
        overlays: vec![overlay_candidate(1)],
    };
    let (fd, _peer) = UnixStream::pair().unwrap();
    plan.overlays[0].acquire_fence = SyncFence::new(fd.into());
    let p = ctl.validate(&plan, &composed(55), 0);
    assert_eq!(p.len(), 2);
    let new_fd = p[1].acquire_fence_fd();
    assert!(new_fd >= 0);
    assert_ne!(new_fd, plan.overlays[0].acquire_fence.get());
    let req = &tests(&device)[0];
    for (id, value) in [
        (1, 100),
        (2, CRTC as u64),
        (3, 0),
        (4, 0),
        (5, 64 << 16),
        (6, 48 << 16),
        (7, 10),
        (8, 5),
        (9, 64),
        (10, 48),
        (11, new_fd as u64),
        (101, 1),
    ] {
        assert_eq!(prop(req, OVERLAY, id), Some(value), "{id}");
    }
    assert_eq!(prop(req, PRIMARY, 11), None);
}
#[test]
fn controller_explicit_fence_without_plane_property_stays_composited() {
    let device = FakeDevice::new(vec![Some(7)]);
    let mut cfg = config(0);
    cfg.planes[0].properties = plane_props(false);
    let mut ctl =
        ScanoutController::new(PrimeFramebufferImporter::new_unshared(device.clone()), cfg);
    let mut plan = primary_candidate(XRGB, 0);
    let (fd, _peer) = UnixStream::pair().unwrap();
    plan.primary.as_mut().unwrap().acquire_fence = SyncFence::new(fd.into());
    assert_eq!(ctl.validate(&plan, &composed(55), 0)[0].framebuffer_id, 55);
    assert_eq!(ctl.test_failures(), 1);
    assert!(tests(&device).is_empty());
}
#[test]
fn controller_zpos_and_plane_state_is_checked_before_native_test() {
    for (name, property, value) in [("rotation", 101, 2), ("alpha", 102, 0x8000)] {
        let device = FakeDevice::new(vec![Some(7)]);
        let mut cfg = config(0);
        cfg.planes[0].properties.insert(name, property, value);
        let mut ctl =
            ScanoutController::new(PrimeFramebufferImporter::new_unshared(device.clone()), cfg);
        assert_eq!(
            ctl.validate(&primary_candidate(XRGB, 0), &composed(55), 0)[0].framebuffer_id,
            55
        );
        assert!(tests(&device).is_empty());
    }
    for z in [0, PRIMARY as u64] {
        let device = FakeDevice::new(vec![Some(7)]);
        let mut cfg = config(1);
        cfg.planes[1].properties.insert("zpos", 100, z);
        let mut ctl =
            ScanoutController::new(PrimeFramebufferImporter::new_unshared(device.clone()), cfg);
        let plan = OverlayPlan {
            primary: None,
            overlays: vec![overlay_candidate(1)],
        };
        assert_eq!(ctl.validate(&plan, &composed(55), 0)[0].framebuffer_id, 55);
        assert!(tests(&device).is_empty());
    }
}
