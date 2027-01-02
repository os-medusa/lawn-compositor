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
            AtomicCommitReceipt, AtomicCommitRequest, AtomicProperty, AtomicTestRequest,
            DrmFramebufferDevice, FramebufferParams, NativeDrmDevice,
        },
        drm_framebuffer::DrmFramebufferImporter,
        dumb_buffer::{DumbBufferInfo, DumbBufferStorage},
        gbm_import::{SharedGbmBuffer, SharedGbmDevice},
        presentation_tracker::PresentationTimestamp,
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
    Test(Vec<AtomicProperty>, u32),
    Commit(Vec<AtomicProperty>, u32, u64, Option<(u32, u32)>),
    Blob(u32, Vec<u8>),
    DestroyBlob(u32),
    GbmImport(u32, u64, usize),
    GbmDrop,
    CreateDumb(i32, i32),
    MapDumb,
    UnmapDumb(Vec<u8>),
    DestroyDumb(u32),
}
#[derive(Default)]
struct FakeDevice {
    handles: RefCell<VecDeque<Option<u32>>>,
    framebuffers: Cell<u32>,
    fail_add: Cell<bool>,
    fail_explicit_add: Cell<bool>,
    test_results: RefCell<VecDeque<bool>>,
    test_hook: RefCell<Option<Box<dyn FnOnce()>>>,
    real_results: RefCell<VecDeque<bool>>,
    next_blob: Cell<u32>,
    fail_blob: Cell<bool>,
    events: Rc<RefCell<Vec<Event>>>,
    shared_gbm: Cell<bool>,
    fail_gbm: Cell<bool>,
    dumb_info: Cell<Option<DumbBufferInfo>>,
    fail_dumb_map: Cell<bool>,
}
impl FakeDevice {
    fn new(handles: Vec<Option<u32>>) -> Rc<Self> {
        Rc::new(Self {
            handles: RefCell::new(handles.into()),
            framebuffers: Cell::new(100),
            next_blob: Cell::new(1000),
            ..Default::default()
        })
    }
    fn events(&self) -> Vec<Event> {
        self.events.borrow().clone()
    }
}
struct FakeBo {
    handles: Vec<Option<u32>>,
    events: Rc<RefCell<Vec<Event>>>,
}
impl SharedGbmBuffer for FakeBo {
    fn plane_handle(&self, plane: usize) -> Option<u32> {
        self.handles
            .get(plane)
            .copied()
            .flatten()
            .filter(|v| *v > 0 && *v <= i32::MAX as u32)
    }
}
impl Drop for FakeBo {
    fn drop(&mut self) {
        self.events.borrow_mut().push(Event::GbmDrop);
    }
}
impl SharedGbmDevice for FakeDevice {
    fn import(&self, attrs: &DmaBufAttributes) -> Option<Box<dyn SharedGbmBuffer>> {
        self.events.borrow_mut().push(Event::GbmImport(
            attrs.format(),
            attrs.modifier(),
            attrs.plane_count(),
        ));
        if self.fail_gbm.get() {
            return None;
        }
        let handles = (0..attrs.plane_count())
            .map(|_| self.handles.borrow_mut().pop_front().flatten())
            .collect();
        Some(Box::new(FakeBo {
            handles,
            events: self.events.clone(),
        }))
    }
}
struct FakeDumb {
    info: DumbBufferInfo,
    bytes: Vec<u8>,
    fail: bool,
    events: Rc<RefCell<Vec<Event>>>,
}
impl DumbBufferStorage for FakeDumb {
    fn info(&self) -> DumbBufferInfo {
        self.info
    }
    fn with_mapping(&mut self, write: &mut dyn FnMut(&mut [u8]) -> bool) -> bool {
        self.events.borrow_mut().push(Event::MapDumb);
        if self.fail {
            return false;
        }
        let result = write(&mut self.bytes);
        self.events
            .borrow_mut()
            .push(Event::UnmapDumb(self.bytes.clone()));
        result
    }
}
impl Drop for FakeDumb {
    fn drop(&mut self) {
        self.events
            .borrow_mut()
            .push(Event::DestroyDumb(self.info.handle));
    }
}
impl DrmFramebufferDevice for FakeDevice {
    fn shared_gbm(&self) -> Option<&dyn SharedGbmDevice> {
        self.shared_gbm.get().then_some(self)
    }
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
        if self.fail_add.get()
            || (self.fail_explicit_add.get() && params.modifier_arguments().1 != 0)
        {
            return None;
        }
        let id = self.framebuffers.get();
        self.framebuffers.set(id + 1);
        Some(id)
    }
    fn test_atomic(&self, request: AtomicTestRequest<'_>) -> bool {
        self.events
            .borrow_mut()
            .push(Event::Test(request.properties().to_vec(), request.flags()));
        let accepted = self.test_results.borrow_mut().pop_front().unwrap_or(true);
        let hook = self.test_hook.borrow_mut().take();
        if let Some(hook) = hook {
            hook();
        }
        accepted
    }
    fn commit_atomic(&self, request: AtomicCommitRequest<'_>) -> Option<AtomicCommitReceipt> {
        let mut accepted = request
            .issue(|| {
                self.events.borrow_mut().push(Event::Commit(
                    request.properties().to_vec(),
                    request.flags(),
                    request.event_token(),
                    request.out_fence_property(),
                ));
                if !self.real_results.borrow_mut().pop_front().unwrap_or(true) {
                    return Err(());
                }
                Ok(())
            })
            .ok()?;
        accepted.fence = if request.out_fence_property().is_some() {
            // The controlled recording KMS device models a completed
            // out-fence. Dropping a socket peer would model POLLHUP/failure,
            // not successful completion, under strict fence validation.
            let fd = rustix::event::eventfd(
                1,
                rustix::event::EventfdFlags::CLOEXEC | rustix::event::EventfdFlags::NONBLOCK,
            )
            .unwrap();
            SyncFence::new(fd)
        } else {
            SyncFence::default()
        };
        Some(accepted)
    }
    fn create_property_blob(&self, data: &mut [u8]) -> Option<u32> {
        if self.fail_blob.get() {
            return None;
        }
        let id = self.next_blob.get();
        self.next_blob.set(id + 1);
        self.events
            .borrow_mut()
            .push(Event::Blob(id, data.to_vec()));
        Some(id)
    }
    fn destroy_property_blob(&self, id: u32) {
        self.events.borrow_mut().push(Event::DestroyBlob(id));
    }
    fn create_dumb_buffer(&self, size: Size) -> Option<Box<dyn DumbBufferStorage>> {
        self.events
            .borrow_mut()
            .push(Event::CreateDumb(size.width, size.height));
        let info = self.dumb_info.get()?;
        Some(Box::new(FakeDumb {
            info,
            bytes: vec![0xaa; info.size as usize],
            fail: self.fail_dumb_map.get(),
            events: self.events.clone(),
        }))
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
    let importer = DrmFramebufferImporter::new(device.clone());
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
fn rejected_explicit_client_layout_is_not_retried_implicitly() {
    for shared in [false, true] {
        let dev = FakeDevice::new(vec![Some(7)]);
        dev.shared_gbm.set(shared);
        dev.fail_explicit_add.set(true); // implicit ADDFB2 would succeed
        let importer = DrmFramebufferImporter::new(dev.clone());
        let client = buffer(Fourcc::Xrgb8888 as u32, TILED, 1);
        assert!(
            importer
                .framebuffer_for(client.scanout_buffer().unwrap())
                .is_none()
        );
        let events = dev.events();
        assert_eq!(
            events
                .iter()
                .filter_map(|event| match event {
                    Event::Add(params) => Some(params.modifier),
                    _ => None,
                })
                .collect::<Vec<_>>(),
            vec![TILED],
        );
        assert_eq!(
            events.last(),
            Some(&if shared {
                Event::GbmDrop
            } else {
                Event::Close(7)
            })
        );
        assert_eq!(importer.import_failures(), 1);
        assert!(
            importer
                .framebuffer_for(client.scanout_buffer().unwrap())
                .is_none()
        );
        assert_eq!(dev.events(), events);
    }
}

#[test]
fn explicitly_linear_client_layout_is_not_an_implicit_request() {
    let dev = FakeDevice::new(vec![Some(7)]);
    dev.fail_explicit_add.set(true);
    let importer = DrmFramebufferImporter::new(dev.clone());
    assert!(
        importer
            .from_dma_buf(&attrs(Fourcc::Xrgb8888 as u32, 0, 1))
            .is_none()
    );
    assert_eq!(
        dev.events()
            .iter()
            .filter_map(|event| match event {
                Event::Add(params) => Some(params.modifier_arguments().1),
                _ => None,
            })
            .collect::<Vec<_>>(),
        vec![drm_ffi::DRM_MODE_FB_MODIFIERS],
    );
    assert_eq!(dev.events().last(), Some(&Event::Close(7)));
}

#[test]
fn declared_implicit_client_layout_registers_without_modifier_flag() {
    for shared in [false, true] {
        let dev = FakeDevice::new(vec![Some(7)]);
        dev.shared_gbm.set(shared);
        dev.fail_explicit_add.set(true);
        let importer = DrmFramebufferImporter::new(dev.clone());
        let invalid = u64::from(Modifier::Invalid);
        let fb = importer
            .from_dma_buf(&attrs(Fourcc::Xrgb8888 as u32, invalid, 1))
            .unwrap();
        assert_eq!(fb.info().modifier, invalid);
        assert_eq!(
            dev.events()
                .iter()
                .filter_map(|event| match event {
                    Event::Add(params) => Some(params.modifier_arguments()),
                    _ => None,
                })
                .collect::<Vec<_>>(),
            vec![([0; 4], 0)],
        );
        drop(fb);
        assert!(dev.events().ends_with(&[
            Event::Remove(100),
            if shared {
                Event::GbmDrop
            } else {
                Event::Close(7)
            }
        ]));
    }
}

#[test]
fn dumb_registration_can_retry_implicitly_and_reports_effective_modifier() {
    let dev = FakeDevice::new(vec![]);
    dev.dumb_info.set(Some(DumbBufferInfo {
        handle: 7,
        stride: 8,
        size: 16,
    }));
    dev.fail_explicit_add.set(true);
    let importer = DrmFramebufferImporter::new(dev.clone());
    let fb = importer
        .from_pixels(Size::new(2, 2), &[0; 16], 8, Fourcc::Xrgb8888 as u32)
        .unwrap();
    assert_eq!(fb.info().modifier, u64::from(Modifier::Invalid));
    assert_eq!(
        dev.events()
            .iter()
            .filter_map(|event| match event {
                Event::Add(params) => Some(params.modifier_arguments().1),
                _ => None,
            })
            .collect::<Vec<_>>(),
        vec![drm_ffi::DRM_MODE_FB_MODIFIERS, 0],
    );
    assert!(dev.events().contains(&Event::MapDumb));
    drop(fb);
    assert!(
        dev.events()
            .ends_with(&[Event::Remove(100), Event::DestroyDumb(7)])
    );
}

#[test]
fn repeated_frame_uses_same_import_and_failed_import_is_not_retried() {
    let device = FakeDevice::new(vec![Some(7), None]);
    let importer = DrmFramebufferImporter::new(device.clone());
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
    let importer = DrmFramebufferImporter::new(device.clone());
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
    let importer = DrmFramebufferImporter::new(device.clone());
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
    let importer_a = DrmFramebufferImporter::new(a.clone());
    let importer_b = DrmFramebufferImporter::new(b.clone());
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
    let importer = DrmFramebufferImporter::new(device.clone());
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
    let native = Rc::new(NativeDrmDevice::new_unshared(TestDevice(socket)));
    let importer = DrmFramebufferImporter::new(native.clone());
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
            if let Event::Test(r, _) = e {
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
    let importer = DrmFramebufferImporter::new(device.clone());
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
fn validated_plane_reserves_storage_until_rejection_or_accepted_handoff() {
    let device = FakeDevice::new(vec![Some(7)]);
    let mut ctl = ScanoutController::new(DrmFramebufferImporter::new(device), config(0));
    let plan = primary_candidate(XRGB, 0);
    let buffer = &plan.primary.as_ref().unwrap().buffer;
    buffer.buffer().on_attach(false);
    let planes = ctl.validate(&plan, &composed(55), 0);
    assert!(planes[0].is_direct_scanout());
    buffer.buffer().on_detach(false); // e.g. deferred cleanup during callback latching
    assert!(!buffer.buffer().is_released());
    drop(planes); // no real commit, no GPU/KMS read to retire
    assert!(buffer.buffer().is_released());

    buffer.buffer().on_attach(false);
    let planes = ctl.validate(&plan, &composed(55), 0);
    buffer.buffer().on_detach(false);
    let frame = SubmittedFrame::accepted(1, planes, PresentationSubmission::default(), None, false);
    assert!(frame.planes()[0].reservation.is_none());
    assert!(!buffer.buffer().is_released());
    let mut frames = OutputFrames::default();
    frames.modeset_committed(frame, fixed_presentation());
    frames.release_scanout_buffers(); // explicit modeled teardown proof
    assert!(buffer.buffer().is_released());
}

#[test]
fn controller_rejects_failed_single_fd_at_validation_and_before_real_commit() {
    let device = FakeDevice::new(vec![Some(7)]);
    let mut ctl = ScanoutController::new(DrmFramebufferImporter::new(device.clone()), config(0));
    let mut plan = primary_candidate(XRGB, 0);
    let (reader, writer) = UnixStream::pair().unwrap();
    plan.primary.as_mut().unwrap().acquire_fence = SyncFence::new(reader.into());
    let planes = ctl.validate(&plan, &composed(55), 0);
    assert!(planes[0].is_direct_scanout());
    drop(writer); // valid fd, failed dependency -- not "no fence"
    assert!(!ctl.commit(&planes, false, Some(1), 0, None, false, None));
    assert!(commits(&device).is_empty());
    assert!(!ctl.validate(&plan, &composed(55), 0)[0].is_direct_scanout());
    assert_eq!(tests(&device).len(), 1);
}

#[test]
fn controller_impossible_primary_skips_all_imports() {
    for shared in [false, true] {
        let device = FakeDevice::new(vec![Some(7), Some(8)]);
        device.shared_gbm.set(shared);
        let mut cfg = config(1);
        // Matching an overlay or a primary on the other CRTC is not enough.
        cfg.planes[1].formats.insert(XRGB, vec![TILED]);
        let mut other = cfg.planes[0].clone();
        other.id = SECOND;
        other.possible_crtcs = 2;
        other.formats.insert(XRGB, vec![TILED]);
        cfg.planes.push(other);
        let mut ctl = ScanoutController::new(DrmFramebufferImporter::new(device.clone()), cfg);
        for (format, modifier) in [
            (Fourcc::Nv12 as u32, 0),
            (Fourcc::Xrgb2101010 as u32, 0),
            (XRGB, TILED),
        ] {
            let mut plan = primary_candidate(format, modifier);
            plan.overlays.push(overlay_candidate(1));
            let result = ctl.validate(&plan, &composed(55), 0);
            assert_eq!(result.len(), 1);
            assert_eq!(result[0].framebuffer_id, 55);
            assert!(!result[0].is_direct_scanout());
            assert!(device.events().is_empty());
        }
    }
}
#[test]
fn controller_primary_preflight_preserves_other_local_plane_and_implicit_test() {
    let device = FakeDevice::new(vec![Some(7), Some(8)]);
    let mut cfg = config(0);
    let mut second = cfg.planes[0].clone();
    second.id = SECOND;
    second.formats.insert(XRGB, vec![TILED]);
    cfg.planes.push(second);
    let mut ctl = ScanoutController::new(DrmFramebufferImporter::new(device.clone()), cfg);
    let result = ctl.validate(&primary_candidate(XRGB, TILED), &composed(55), 0);
    assert_eq!(result[0].plane_id, SECOND);
    assert!(result[0].is_direct_scanout());

    device.test_results.borrow_mut().push_back(false);
    let result = ctl.validate(
        &primary_candidate(XRGB, u64::from(Modifier::Invalid)),
        &composed(55),
        0,
    );
    assert_eq!(result[0].framebuffer_id, 55);
    assert_eq!(tests(&device).len(), 2);
}
#[test]
fn controller_failed_import_is_cached_and_other_controller_does_not_count_it_again() {
    let device = FakeDevice::new(vec![None]);
    let importer = DrmFramebufferImporter::new(device.clone());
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
    let mut ctl = ScanoutController::new(DrmFramebufferImporter::new(device.clone()), config(2));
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
    let mut ctl = ScanoutController::new(DrmFramebufferImporter::new(device.clone()), config(2));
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
    let mut ctl = ScanoutController::new(DrmFramebufferImporter::new(device.clone()), config(2));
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
    let importer = DrmFramebufferImporter::new(device.clone());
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
    let mut ctl = ScanoutController::new(DrmFramebufferImporter::new(device.clone()), config(2));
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
    let mut ctl = ScanoutController::new(DrmFramebufferImporter::new(device.clone()), cfg);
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
        let mut ctl = ScanoutController::new(DrmFramebufferImporter::new(device.clone()), cfg);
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
        let mut ctl = ScanoutController::new(DrmFramebufferImporter::new(device.clone()), cfg);
        let plan = OverlayPlan {
            primary: None,
            overlays: vec![overlay_candidate(1)],
        };
        assert_eq!(ctl.validate(&plan, &composed(55), 0)[0].framebuffer_id, 55);
        assert!(tests(&device).is_empty());
    }
}

const CURSOR: u32 = 40;
const MODE_ID: u32 = 200;
const ACTIVE: u32 = 201;
const CTM: u32 = 202;
const GAMMA: u32 = 203;
const DEGAMMA: u32 = 204;
const OUT_FENCE: u32 = 205;
const CONNECTOR_CRTC: u32 = 206;
const CONNECTOR: u32 = 7;
const ALLOW_MODESET: u32 = drm_ffi::DRM_MODE_ATOMIC_ALLOW_MODESET;
const NONBLOCK: u32 = drm_ffi::DRM_MODE_ATOMIC_NONBLOCK;
const FLIP_EVENT: u32 = drm_ffi::DRM_MODE_PAGE_FLIP_EVENT;
fn commit_config() -> ScanoutConfig {
    let mut cfg = config(2);
    for (name, id) in [
        ("MODE_ID", MODE_ID),
        ("ACTIVE", ACTIVE),
        ("CTM", CTM),
        ("GAMMA_LUT", GAMMA),
        ("DEGAMMA_LUT", DEGAMMA),
        ("OUT_FENCE_PTR", OUT_FENCE),
    ] {
        cfg.crtc_properties.insert(name, id, 0);
    }
    cfg.connector_properties
        .insert("CRTC_ID", CONNECTOR_CRTC, 0);
    let mut cursor = cfg.planes[0].clone();
    cursor.id = CURSOR;
    cursor.plane_type = drm_ffi::DRM_PLANE_TYPE_CURSOR;
    cfg.planes.push(cursor);
    cfg
}
fn overlay_content(id: u32, fb: u32) -> PlaneContent {
    PlaneContent {
        plane_id: id,
        framebuffer_id: fb,
        ..composed(fb)
    }
}
type CommitRecord = (Vec<AtomicProperty>, u32, u64, Option<(u32, u32)>);
fn commits(device: &FakeDevice) -> Vec<CommitRecord> {
    device
        .events()
        .into_iter()
        .filter_map(|e| {
            if let Event::Commit(req, flags, token, fence) = e {
                Some((req, flags, token, fence))
            } else {
                None
            }
        })
        .collect()
}
#[test]
fn controller_modeset_is_blocking_and_clears_previous_master_planes() {
    let device = FakeDevice::new(vec![]);
    let mut ctl =
        ScanoutController::new(DrmFramebufferImporter::new(device.clone()), commit_config());
    assert!(ctl.commit(&[composed(55)], true, None, 77, None, false, None));
    let attempts = commits(&device);
    assert_eq!(attempts.len(), 1);
    let (req, flags, token, fence) = &attempts[0];
    assert_eq!((*flags, *token, *fence), (ALLOW_MODESET, 0, None));
    assert_eq!(prop(req, CRTC, MODE_ID), Some(77));
    assert_eq!(prop(req, CRTC, ACTIVE), Some(1));
    assert_eq!(prop(req, CONNECTOR, CONNECTOR_CRTC), Some(CRTC as u64));
    for id in [OVERLAY, SECOND, CURSOR] {
        assert_eq!(prop(req, id, 1), Some(0));
        assert_eq!(prop(req, id, 2), Some(0));
    }
    for id in [CTM, GAMMA, DEGAMMA] {
        assert_eq!(prop(req, CRTC, id), Some(0));
    }
    assert_eq!(ctl.active_planes(), &[PRIMARY]);
}
#[test]
fn controller_blocking_initial_modeset_and_nonblocking_flip_carry_completion_token() {
    let device = FakeDevice::new(vec![]);
    let mut ctl =
        ScanoutController::new(DrmFramebufferImporter::new(device.clone()), commit_config());
    assert!(ctl.commit(&[composed(55)], true, Some(101), 77, None, false, None));
    assert!(ctl.commit(&[composed(56)], false, Some(102), 77, None, false, None));
    let c = commits(&device);
    assert_eq!((c[0].1, c[0].2), (ALLOW_MODESET | FLIP_EVENT, 101));
    assert_eq!((c[1].1, c[1].2), (NONBLOCK | FLIP_EVENT, 102));
    assert_eq!(prop(&c[1].0, CRTC, MODE_ID), None);
}
#[test]
fn controller_ordinary_commit_disables_only_previously_active_planes() {
    let device = FakeDevice::new(vec![]);
    let mut ctl =
        ScanoutController::new(DrmFramebufferImporter::new(device.clone()), commit_config());
    assert!(ctl.commit(
        &[composed(55), overlay_content(OVERLAY, 56)],
        false,
        Some(1),
        0,
        None,
        false,
        None
    ));
    assert!(ctl.commit(&[composed(57)], false, Some(2), 0, None, false, None));
    let c = commits(&device);
    assert_eq!(prop(&c[1].0, OVERLAY, 1), Some(0));
    assert_eq!(prop(&c[1].0, OVERLAY, 2), Some(0));
    assert_eq!(prop(&c[1].0, SECOND, 1), None);
    assert_eq!(prop(&c[1].0, CURSOR, 1), None);
    assert_eq!(ctl.active_planes(), &[PRIMARY]);
}
#[test]
fn controller_secure_commit_clears_unprogrammed_overlay_and_legacy_cursor_is_preserved() {
    let device = FakeDevice::new(vec![]);
    let mut ctl =
        ScanoutController::new(DrmFramebufferImporter::new(device.clone()), commit_config());
    ctl.set_hardware_cursor(true);
    assert!(ctl.commit(&[composed(55)], false, Some(1), 0, None, true, None));
    let c = commits(&device);
    for id in [OVERLAY, SECOND] {
        assert_eq!(prop(&c[0].0, id, 1), Some(0));
    }
    assert_eq!(prop(&c[0].0, CURSOR, 1), None);
    assert!(ctl.commit(&[composed(56)], true, None, 77, None, false, Some(12)));
    let c = commits(&device);
    assert_eq!(prop(&c[1].0, CURSOR, 1), Some(0));
}
#[test]
fn controller_requested_release_fence_and_failed_commit_keeps_active_planes_and_previous_fence() {
    let device = FakeDevice::new(vec![]);
    device.real_results.borrow_mut().extend([true, false, true]);
    let mut ctl =
        ScanoutController::new(DrmFramebufferImporter::new(device.clone()), commit_config());
    let mut fence = SyncFence::default();
    assert!(ctl.commit(
        &[composed(55), overlay_content(OVERLAY, 56)],
        false,
        Some(1),
        0,
        Some(&mut fence),
        false,
        None
    ));
    assert!(fence.is_valid());
    let fd = fence.get();
    assert!(!ctl.commit(
        &[composed(57)],
        false,
        Some(2),
        0,
        Some(&mut fence),
        false,
        None
    ));
    assert_eq!(fence.get(), fd);
    assert_eq!(ctl.active_planes(), &[PRIMARY, OVERLAY]);
    assert!(ctl.commit(&[composed(58)], false, Some(3), 0, None, false, None));
    let c = commits(&device);
    assert_eq!(c[0].3, Some((CRTC, OUT_FENCE)));
    assert_eq!(c[1].3, Some((CRTC, OUT_FENCE)));
    assert_eq!(c[2].3, None);
    assert_eq!(prop(&c[2].0, OVERLAY, 1), Some(0));
    assert_eq!(ctl.active_planes(), &[PRIMARY]);
}
#[test]
fn controller_validation_disables_previously_active_overlay_before_testing() {
    let device = FakeDevice::new(vec![Some(7)]);
    let mut ctl =
        ScanoutController::new(DrmFramebufferImporter::new(device.clone()), commit_config());
    assert!(ctl.commit(
        &[composed(55), overlay_content(OVERLAY, 56)],
        false,
        Some(1),
        0,
        None,
        false,
        None
    ));
    assert!(ctl.validate(&primary_candidate(XRGB, 0), &composed(55), 0)[0].is_direct_scanout());
    let t = tests(&device);
    assert_eq!(prop(&t[0], OVERLAY, 1), Some(0));
    assert_eq!(ctl.active_planes(), &[PRIMARY, OVERLAY]);
}
#[test]
fn controller_disable_turns_crtc_and_active_planes_off_only_on_success() {
    let device = FakeDevice::new(vec![]);
    device.real_results.borrow_mut().extend([true, false, true]);
    let mut ctl =
        ScanoutController::new(DrmFramebufferImporter::new(device.clone()), commit_config());
    assert!(ctl.commit(
        &[composed(55), overlay_content(OVERLAY, 56)],
        false,
        Some(1),
        0,
        None,
        false,
        None
    ));
    assert!(!ctl.disable(None));
    assert_eq!(ctl.active_planes(), &[PRIMARY, OVERLAY]);
    assert!(ctl.disable(None));
    assert!(ctl.active_planes().is_empty());
    let c = commits(&device);
    assert_eq!((c[2].1, c[2].2), (ALLOW_MODESET, 0));
    for id in [PRIMARY, OVERLAY] {
        assert_eq!(prop(&c[2].0, id, 1), Some(0));
    }
    assert_eq!(prop(&c[2].0, CRTC, MODE_ID), Some(0));
    assert_eq!(prop(&c[2].0, CRTC, ACTIVE), Some(0));
    assert_eq!(prop(&c[2].0, CONNECTOR, CONNECTOR_CRTC), Some(0));
}
#[test]
fn controller_hdr_revalidates_blocking_modeset_and_restores_sdr() {
    use lawn_compositor::backend::drm::drm_properties::Property;
    let device = FakeDevice::new(vec![]);
    device.test_results.borrow_mut().extend([false, true, true]);
    let mut cfg = commit_config();
    cfg.connector_properties.insert_property(
        "HDR_OUTPUT_METADATA",
        Property {
            id: 301,
            flags: drm_ffi::DRM_MODE_PROP_BLOB,
            ..Default::default()
        },
    );
    cfg.connector_properties.insert_property(
        "Colorspace",
        Property {
            id: 302,
            flags: drm_ffi::DRM_MODE_PROP_ENUM,
            enums: BTreeMap::from([("Default".into(), 3), ("BT2020_RGB".into(), 17)]),
            ..Default::default()
        },
    );
    cfg.connector_properties.insert_property(
        "max bpc",
        Property {
            id: 303,
            value: 8,
            flags: drm_ffi::DRM_MODE_PROP_RANGE,
            range: Some((6, 12)),
            ..Default::default()
        },
    );
    let mut ctl = ScanoutController::new(DrmFramebufferImporter::new(device.clone()), cfg);
    assert!(!ctl.commit(&[composed(55)], true, Some(1), 77, None, false, Some(90)));
    assert!(commits(&device).is_empty());
    assert!(ctl.commit(&[composed(55)], true, Some(1), 77, None, false, Some(90)));
    let c = commits(&device);
    for (id, value) in [(301, 90), (302, 17), (303, 10)] {
        assert_eq!(prop(&c[0].0, CONNECTOR, id), Some(value));
    }
    assert!(ctl.disable(Some(90)));
    let c = commits(&device);
    for (id, value) in [(301, 0), (302, 3), (303, 8)] {
        assert_eq!(prop(&c[1].0, CONNECTOR, id), Some(value));
    }
    assert!(
        device
            .events()
            .iter()
            .filter(|e| matches!(e, Event::Test(_, flags) if flags & ALLOW_MODESET != 0))
            .count()
            == 3
    );
}
#[test]
fn source_hdr_render_failure_uses_current_route_and_tested_sdr_transaction() {
    use lawn_compositor::{
        backend::drm::{
            composited_buffer::CompositedBuffer,
            drm_output_configuration::GroupedConfigurationResult,
            drm_output_discovery::NativeOutputConfig,
            drm_properties::Property,
            output_hdr_capability::NativeHdrCapability,
            scene_output_host::{CompositedTarget, PreparedCompositedTarget, SceneDrawSettings},
            submitted_frame::CompositedFrameStorage,
        },
        compositor::{fence_watch::SurfaceDispatcher, output::Output},
        core::native_session_runtime::{NativeSessionContext, NativeSessionRuntime},
        display::{
            display_manager::DisplayManager,
            display_types::{AppliedConfiguration, DisplayId},
            hdr_state::HdrStatus,
            native_configuration::{
                NativeConfigurationOptions, NativeModeChange, PreparedNativeMode,
                configure_output_targets,
            },
            native_exact_configuration::{
                NativeColorPowerPolicy, NativeOutputState, native_output_states,
            },
            native_hdr_runtime::NativeHdrBackend,
            native_initial_outputs::{NativeBoundHead, NativeInitialOutputs, NativeOutputDevice},
            native_scene_output::SceneOutputBinding,
            output_frame_binding::{FrameTokens, OutputFrameBinding},
        },
        input::{input_manager::InputManager, seat::Seat},
        render::egl_renderer::EglRenderer,
        scene::scene::Scene,
        session::{session_controller::SessionController, session_state::SessionState},
        wm::window_manager::WindowManager,
    };
    const RGB10: u32 = Fourcc::Xrgb2101010 as u32;
    struct Storage;
    impl CompositedFrameStorage for Storage {}
    struct Target;
    impl CompositedTarget for Target {
        fn begin(&mut self, _: &mut EglRenderer) -> bool {
            false
        }
        fn finish(&mut self, _: &mut EglRenderer) -> (bool, Option<CompositedBuffer>) {
            (false, None)
        }
    }
    struct Host(DrawHost, Box<dyn CompositedTarget>);
    impl OutputDrawHost for Host {
        fn render_attempt(
            &mut self,
            req: DrawRequest,
            prepared: &mut bool,
            controller: &mut ScanoutController,
        ) -> Option<PreparedFrame> {
            let hdr = req.hdr_active;
            let mut frame = self.0.render_attempt(req, prepared, controller)?;
            if hdr {
                frame.planes[0].format = RGB10;
            }
            frame.composited = Some(Box::new(Storage));
            Some(frame)
        }
        fn can_replace_composited_target(&self) -> bool {
            true
        }
        fn replace_composited_target(&mut self, target: Box<dyn CompositedTarget>) {
            self.1 = target;
        }
    }
    // Use the real grouped KMS test/commit/ownership code; only the
    // compositor target acquisition and kernel device are controlled.
    struct Backend(Rc<NativeInitialOutputs>);
    impl NativeHdrBackend for Backend {
        fn states(&self) -> Vec<NativeOutputState> {
            native_output_states(&self.0).unwrap()
        }
        fn applied(&self) -> Option<AppliedConfiguration> {
            Some(AppliedConfiguration::default())
        }
        fn configure(
            &self,
            change: NativeModeChange,
            options: NativeConfigurationOptions,
        ) -> GroupedConfigurationResult {
            configure_output_targets(
                &self.0,
                &[change],
                options,
                || true,
                |head, change, _, park, _| {
                    let runtime = &head.output.runtime;
                    let reservation = runtime
                        .inspect(|driver| {
                            driver.reserve_configuration(
                                change.mode,
                                change.enabled,
                                change.blanked,
                                change.reference_white,
                                change.hdr.then_some(1000),
                            )
                        })
                        .unwrap()
                        .unwrap();
                    let primary = PlaneContent {
                        format: if change.hdr { RGB10 } else { XRGB },
                        ..composed(if change.hdr { 80 } else { 81 })
                    };
                    let driver = runtime
                        .inspect(|d| {
                            d.complete_configuration(
                                reservation,
                                Some(CompositedBuffer {
                                    primary,
                                    storage: Box::new(Storage),
                                }),
                            )
                        })
                        .unwrap()
                        .unwrap();
                    Ok(PreparedNativeMode {
                        driver: Some(driver),
                        target: Some(PreparedCompositedTarget::egl(Box::new(Target))),
                        carried: None,
                        park,
                    })
                },
            )
        }
        fn set_tint(&self, id: &DisplayId, tint: ColorTransform) {
            let head = self
                .0
                .heads()
                .into_iter()
                .find(|h| h.output.binding.model().display_id == id.value())
                .unwrap();
            assert!(!head.output.runtime.inspect(|d| d.hdr_active()).unwrap());
            head.output.runtime.set_color_transform(tint);
        }
        fn set_secure(&self, _: bool) {}
        fn color_changed(&self) {}
        fn require_recovery(&self) {
            panic!("single-device TEST_ONLY rejection has known old route");
        }
    }
    for (reject_sdr, late_success, invalidate_before_third) in [
        (false, false, false),
        (true, false, false),
        (false, true, false),
        (false, false, true),
    ] {
        let mut cfg = commit_config();
        cfg.planes[0].formats.insert(RGB10, vec![0]);
        cfg.connector_properties.insert_property(
            "HDR_OUTPUT_METADATA",
            Property {
                id: 301,
                flags: drm_ffi::DRM_MODE_PROP_BLOB,
                ..Default::default()
            },
        );
        cfg.connector_properties.insert_property(
            "Colorspace",
            Property {
                id: 302,
                flags: drm_ffi::DRM_MODE_PROP_ENUM,
                enums: BTreeMap::from([("Default".into(), 3), ("BT2020_RGB".into(), 17)]),
                ..Default::default()
            },
        );
        cfg.connector_properties.insert_property(
            "max bpc",
            Property {
                id: 303,
                value: 8,
                flags: drm_ffi::DRM_MODE_PROP_RANGE,
                range: Some((6, 12)),
                ..Default::default()
            },
        );
        let (f, ()) = NativeRuntimeFixture::new_with(
            MainLoop::new().unwrap(),
            cfg.clone(),
            |driver, loop_| {
                (
                    DrmOutputRuntime::new(
                        driver,
                        Host(DrawHost::default(), Box::new(Target)),
                        loop_,
                    ),
                    (),
                )
            },
        );
        let scene = Rc::new(Scene::default());
        let compositor =
            SurfaceDispatcher::with_surface_container(f.main.event_loop().clone(), scene.root());
        let binding = OutputFrameBinding::new(
            compositor.clone(),
            &f.runtime,
            Output {
                name: "DP-1".into(),
                display_id: "hdr-head".into(),
                pixel_size: SIZE,
                ..Default::default()
            },
            Rc::new(FrameTokens::default()),
            false,
        )
        .unwrap();
        let head = NativeBoundHead {
            config: RefCell::new(NativeOutputConfig {
                scanout: cfg,
                primary_plane_id: PRIMARY,
                mode: native_test_mode(),
                modes: vec![native_test_mode()],
                name: "DP-1".into(),
                edid: vec![],
                port_path: "DP-1".into(),
                physical_size_mm: SIZE,
                subpixel: drm::control::connector::SubPixel::HorizontalRgb,
                plane_properties: plane_props(true),
                allow_hdr: true,
            }),
            carried_frame: RefCell::new(None),
            device: NativeOutputDevice {
                key: "card0".into(),
                path: "/dev/dri/card0".into(),
                driver: "test".into(),
                foreign_renderer: false,
                format: XRGB,
            },
            output: SceneOutputBinding {
                runtime: f.runtime.clone(),
                binding,
                settings: Rc::new(SceneDrawSettings::default()),
                native_hdr: Some(NativeHdrCapability {
                    formats: vec![RGB10],
                    supported: true,
                    peak_luminance: 1000.,
                }),
            },
            cursor_sink: Rc::new(f.runtime.clone()),
        };
        let outputs = Rc::new(NativeInitialOutputs::new(vec![head]));
        let head = outputs.heads().remove(0);
        let seat = Seat::new();
        let native_seat = Rc::new(ControlledNativeSeat::new());
        let runtime = NativeSessionRuntime::attach(
            outputs.clone(),
            NativeSessionContext {
                seat: native_seat.clone(),
                session: SessionController::new(None, None, SessionState::Active),
                manager: Rc::new(DisplayManager::default()),
                compositor: compositor.clone(),
                scene,
                window_manager: WindowManager::new(
                    compositor.clone(),
                    f.main.event_loop().clone(),
                    Some(seat.clone()),
                ),
                input: InputManager::new(seat, compositor, f.main.event_loop().clone()),
                input_backend: None,
                scene_sync: None,
            },
        );
        let backend = Backend(outputs);
        let display = DisplayId::new("hdr-head");
        assert!(
            backend
                .configure(
                    NativeModeChange {
                        display: display.clone(),
                        mode: native_test_mode(),
                        enabled: true,
                        blanked: false,
                        hdr: true,
                        reference_white: 203,
                    },
                    NativeConfigurationOptions::default()
                )
                .succeeded()
        );
        let first = commits(&f.device);
        assert_eq!(first.len(), 1);
        let metadata =
            prop(&first[0].0, CONNECTOR, 301).expect("actual HDR metadata property") as u32;
        assert_ne!(metadata, 0);
        assert_eq!(
            blob_bytes(&f.device, metadata),
            lawn_compositor::backend::drm::drm_properties::make_hdr10_metadata(1000)
        );
        assert_eq!(prop(&first[0].0, CONNECTOR, 302), Some(17));
        assert_eq!(prop(&first[0].0, CONNECTOR, 303), Some(10));

        let receipts = Rc::new(RefCell::new(Vec::new()));
        let source_failures = Rc::new(Cell::new(0));
        let _source_failure = f.runtime.events().connect({
            let failures = source_failures.clone();
            move |event| {
                if matches!(event, OutputFrameEvent::HdrRenderFailed) {
                    failures.set(failures.get() + 1);
                }
            }
        });
        let bound_epoch = runtime.topology_epoch();
        let _subscription = runtime.hdr_render_failed.connect({
            let receipts = receipts.clone();
            let runtime = Rc::downgrade(&runtime);
            move |(epoch, head)| {
                // Actual event is published without the driver borrow.
                assert!(
                    runtime
                        .upgrade()
                        .unwrap()
                        .hdr_failure_current(epoch, &head.upgrade().unwrap())
                        .unwrap()
                );
                receipts.borrow_mut().push((epoch, head));
            }
        });
        // Use the actual runtime timer and source retry backoff (50, 100,
        // then 200ms). The ordinary next-frame helper's ~100ms poll
        // cannot cover even the first two consecutive failures.
        let retry_dispatch_started = Cell::new(0);
        let drive_retry_commit = |target: usize| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while commits(&f.device).len() < target {
                let armed = f.runtime.wakeup_armed().expect("source retry is armed");
                assert!(
                    std::time::Instant::now() < deadline,
                    "native retry did not commit: target {target}, actual {}, armed {armed}, now {}",
                    commits(&f.device).len(),
                    monotonic_now()
                );
                let remaining = (armed - monotonic_now()).max(0) as u64;
                std::thread::sleep(std::time::Duration::from_nanos(remaining).clamp(
                    std::time::Duration::from_millis(1),
                    std::time::Duration::from_millis(20),
                ));
                let before = monotonic_now();
                f.main.event_loop().dispatch().unwrap();
                if commits(&f.device).len() == target {
                    retry_dispatch_started.set(before);
                }
            }
            assert_eq!(commits(&f.device).len(), target);
        };
        let prove_backoff = |failures: u64, expected_ms: i64| {
            let (stats, period, source_deadline) = f
                .runtime
                .inspect(|d| {
                    (
                        d.scheduler().stats().failures,
                        d.scheduler().period(),
                        d.scheduler().deadline(),
                    )
                })
                .unwrap();
            assert_eq!(stats, failures);
            let armed = f.runtime.wakeup_armed().expect("source retry is armed");
            assert_eq!(Some(armed), source_deadline);
            // Bracket the actual failed syscall dispatch, rather than
            // assuming a wall-clock host scheduling latency. After a
            // known vblank the source can add its next draw-point offset.
            assert!(
                armed >= retry_dispatch_started.get() + expected_ms * MILLISECOND
                    && armed <= monotonic_now() + expected_ms * MILLISECOND + period,
                "after {failures} failures expected {expected_ms}ms retry, observed {}ms from dispatch",
                (armed - retry_dispatch_started.get()) / MILLISECOND
            );
            eprintln!(
                "recording KMS failure {failures}: armed source retry {}ms from dispatch",
                (armed - retry_dispatch_started.get()) / MILLISECOND
            );
        };
        // Two failures followed by a successful real KMS commit clear the
        // streak. Only the next third consecutive failure may emit.
        f.device
            .real_results
            .borrow_mut()
            .extend([false, false, true]);
        drive_retry_commit(2);
        prove_backoff(1, 50);
        drive_retry_commit(3);
        prove_backoff(2, 100);
        drive_retry_commit(4);
        assert!(receipts.borrow().is_empty());
        let frame = f
            .runtime
            .inspect(|d| d.frames().pending_frame().unwrap())
            .unwrap();
        f.flip(frame, 1);
        f.device
            .real_results
            .borrow_mut()
            .extend([false, false, false]);
        f.runtime.schedule_frame(Reason::Scene, false);
        drive_retry_commit(5);
        prove_backoff(3, 50);
        drive_retry_commit(6);
        prove_backoff(4, 100);
        assert!(receipts.borrow().is_empty());
        if invalidate_before_third {
            // The monitor invalidates immediately; asynchronous reprobe
            // has not yet replaced or rebound this exact old native head.
            runtime.invalidate_outputs();
            assert_ne!(runtime.topology_epoch(), bound_epoch);
            assert!(Rc::ptr_eq(&runtime.outputs.heads()[0], &head));
        }
        drive_retry_commit(7);
        prove_backoff(5, 200);
        assert_eq!(
            source_failures.get(),
            1,
            "real third HDR failure was emitted"
        );
        if invalidate_before_third {
            // The old driver can still report its actual failure, but it
            // cannot mint a receipt for the new, unbound topology epoch.
            assert!(f.runtime.inspect(|driver| driver.hdr_active()).unwrap());
            assert!(receipts.borrow().is_empty());
            assert!(!runtime.hdr_failure_current(bound_epoch, &head).unwrap());
            assert!(
                !runtime
                    .hdr_failure_current(runtime.topology_epoch(), &head)
                    .unwrap()
            );
            assert_eq!(commits(&f.device).len(), 7, "no stale SDR modeset");
            continue;
        }
        assert_eq!(receipts.borrow().len(), 1);
        let (epoch, receipt) = receipts.borrow()[0].clone();
        assert!(Rc::ptr_eq(&head, &receipt.upgrade().unwrap()));
        assert!(runtime.hdr_failure_current(epoch, &head).unwrap());
        assert!(
            !runtime
                .hdr_failure_current(epoch.wrapping_add(1), &head)
                .unwrap()
        );
        // Identical connector/model/runtime identity is not the bound
        // NativeBoundHead owner after replacement; the pointer must match.
        let stale = Rc::new(NativeBoundHead {
            config: RefCell::new(head.config.borrow().clone()),
            carried_frame: RefCell::new(None),
            device: head.device.clone(),
            output: SceneOutputBinding {
                runtime: f.runtime.clone(),
                binding: head.output.binding.clone(),
                settings: head.output.settings.clone(),
                native_hdr: head.output.native_hdr.clone(),
            },
            cursor_sink: head.cursor_sink.clone(),
        });
        assert!(!runtime.hdr_failure_current(epoch, &stale).unwrap());
        let guard = f.runtime.configuration_guard().unwrap();
        assert_eq!(
            runtime
                .hdr_failure_current(epoch, &head)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::WouldBlock
        );
        drop(guard);
        if late_success {
            // The source posts recovery to its loop. An acknowledged HDR
            // commit before the posted handler runs cancels the receipt.
            drive_retry_commit(8);
            assert!(!runtime.hdr_failure_current(epoch, &head).unwrap());
            assert!(f.runtime.inspect(|d| d.hdr_active()).unwrap());
            assert_eq!(receipts.borrow().len(), 1);
            continue;
        }
        // Exactly the source fallback (not a fake HDR flag clear).
        if reject_sdr {
            f.device.test_results.borrow_mut().push_back(false);
        }
        let mut policy = NativeColorPowerPolicy {
            experimental_hdr_enabled: true,
            ..Default::default()
        };
        let result = policy.hdr_render_failed(&backend, &display);
        assert_eq!(result, Some(!reject_sdr));
        let state = policy.hdr_state(&backend, &display);
        if reject_sdr {
            assert!(state.active);
            assert_eq!(state.status, HdrStatus::Failed);
            assert_eq!(commits(&f.device).len(), 7);
            assert!(runtime.hdr_failure_current(epoch, &head).unwrap());
            // Native owner requests real topology recovery; a queued
            // notification cannot reapply after that invalidation.
            runtime.invalidate_outputs();
            assert!(!runtime.hdr_failure_current(epoch, &head).unwrap());
            native_seat.set_active(false);
            assert!(
                !runtime
                    .hdr_failure_current(runtime.topology_epoch(), &head)
                    .unwrap()
            );
        } else {
            assert!(!state.active);
            assert_eq!(state.status, HdrStatus::Reverted);
            let last = commits(&f.device);
            assert_eq!(last.len(), 8);
            assert_eq!(last[7].2, 0); // blocking, TEST_ONLY-validated KMS modeset
            for (p, v) in [(301, 0), (302, 3), (303, 8)] {
                assert_eq!(prop(&last[7].0, CONNECTOR, p), Some(v));
                assert_eq!(
                    prop(tests(&f.device).last().unwrap(), CONNECTOR, p),
                    Some(v)
                );
            }
            assert!(!runtime.hdr_failure_current(epoch, &head).unwrap());
        }
    }
}

#[test]
fn native_controller_real_token_and_tokenless_ioctl_failure_do_not_replace_release_fence() {
    struct TestDevice(UnixStream);
    impl AsFd for TestDevice {
        fn as_fd(&self) -> BorrowedFd<'_> {
            self.0.as_fd()
        }
    }
    impl drm::Device for TestDevice {}
    impl drm::control::Device for TestDevice {}
    let (socket, _peer) = UnixStream::pair().unwrap();
    let native = Rc::new(NativeDrmDevice::new_unshared(TestDevice(socket)));
    assert!(native.export_crtc_framebuffer(CRTC).is_none());
    let mut ctl = ScanoutController::new(DrmFramebufferImporter::new(native), commit_config());
    assert!(ctl.supports_color_transform());
    assert!(!ctl.set_color_transform(WARM)); // real CREATE_BLOB fails on the socket
    let (fd, _peer) = UnixStream::pair().unwrap();
    let mut fence = SyncFence::new(fd.into());
    let old = fence.get();
    for token in [None, Some(777)] {
        assert!(!ctl.commit(
            &[composed(55)],
            true,
            token,
            77,
            Some(&mut fence),
            false,
            None
        ));
        assert_eq!(fence.get(), old);
        assert!(ctl.active_planes().is_empty());
    }
}

use lawn_compositor::render::color_transform::ColorTransform;
const WARM: ColorTransform = ColorTransform {
    red: 1.,
    green: 0.75,
    blue: 0.5,
};
fn color_config(ctm: bool, gamma_size: u64) -> ScanoutConfig {
    let mut cfg = config(2);
    if ctm {
        cfg.crtc_properties.insert("CTM", CTM, 0);
    }
    if gamma_size > 0 {
        cfg.crtc_properties.insert("GAMMA_LUT", GAMMA, 0);
        cfg.crtc_properties
            .insert("GAMMA_LUT_SIZE", 210, gamma_size);
    }
    cfg.crtc_properties.insert("DEGAMMA_LUT", DEGAMMA, 0);
    cfg
}
fn blob_bytes(device: &FakeDevice, id: u32) -> Vec<u8> {
    device
        .events()
        .into_iter()
        .find_map(|e| {
            if let Event::Blob(b, data) = e {
                if b == id { Some(data) } else { None }
            } else {
                None
            }
        })
        .unwrap()
}
#[test]
fn color_tint_rides_next_page_flip_as_exact_ctm_and_not_repeated_until_changed() {
    let device = FakeDevice::new(vec![]);
    let mut ctl = ScanoutController::new(
        DrmFramebufferImporter::new(device.clone()),
        color_config(true, 4096),
    );
    assert!(ctl.supports_color_transform());
    assert!(ctl.set_color_transform(WARM));
    assert!(ctl.commit(&[composed(55)], false, None, 0, None, false, None));
    let c = commits(&device);
    let blob = prop(&c[0].0, CRTC, CTM).unwrap();
    assert_eq!(blob, 1000);
    assert_eq!(prop(&c[0].0, CRTC, GAMMA), Some(0));
    let values = blob_bytes(&device, blob as u32)
        .chunks_exact(8)
        .map(|b| u64::from_ne_bytes(b.try_into().unwrap()))
        .collect::<Vec<_>>();
    assert_eq!(values, vec![1 << 32, 0, 0, 0, 3 << 30, 0, 0, 0, 1 << 31]);
    assert!(ctl.commit(&[composed(56)], false, None, 0, None, false, None));
    assert_eq!(prop(&commits(&device)[1].0, CRTC, CTM), None);
    assert!(!ctl.set_color_transform(WARM));
    drop(ctl);
    assert!(device.events().contains(&Event::DestroyBlob(1000)));
}
#[test]
fn color_modeset_keeps_tint_and_hdr_clears_it_without_destroying_blob() {
    let device = FakeDevice::new(vec![]);
    let mut ctl = ScanoutController::new(
        DrmFramebufferImporter::new(device.clone()),
        color_config(true, 4096),
    );
    assert!(ctl.set_color_transform(WARM));
    for _ in 0..2 {
        assert!(ctl.commit(&[composed(55)], true, None, 42, None, false, None));
    }
    let c = commits(&device);
    assert_eq!(prop(&c[0].0, CRTC, CTM), Some(1000));
    assert_eq!(prop(&c[0].0, CRTC, DEGAMMA), Some(0));
    assert_eq!(prop(&c[1].0, CRTC, CTM), Some(1000));
    assert!(ctl.commit(&[composed(55)], true, None, 42, None, false, Some(9)));
    let c = commits(&device);
    assert_eq!(prop(&c[2].0, CRTC, CTM), Some(0));
    assert_eq!(prop(&c[2].0, CRTC, GAMMA), Some(0));
    assert!(!device.events().contains(&Event::DestroyBlob(1000)));
}
#[test]
fn color_gamma_lut_uses_exact_native_endian_original_values() {
    let device = FakeDevice::new(vec![]);
    let mut ctl = ScanoutController::new(
        DrmFramebufferImporter::new(device.clone()),
        color_config(false, 5),
    );
    assert!(ctl.supports_color_transform());
    assert!(ctl.set_color_transform(WARM));
    assert!(ctl.commit(&[composed(55)], false, None, 0, None, false, None));
    assert_eq!(prop(&commits(&device)[0].0, CRTC, GAMMA), Some(1000));
    let blob = blob_bytes(&device, 1000);
    assert_eq!(blob.len(), 5 * 8);
    for (i, row) in blob.chunks_exact(8).enumerate() {
        let values = row
            .chunks_exact(2)
            .map(|b| u16::from_ne_bytes(b.try_into().unwrap()))
            .collect::<Vec<_>>();
        let x = i as f64 / 4.;
        assert_eq!(
            values,
            vec![
                (x * 65535.).round() as u16,
                (x * 0.75 * 65535.).round() as u16,
                (x * 0.5 * 65535.).round() as u16,
                0
            ]
        );
    }
}
#[test]
fn color_missing_properties_and_size_one_do_not_offer_transform() {
    let device = FakeDevice::new(vec![]);
    for cfg in [config(0), color_config(false, 1)] {
        let mut ctl = ScanoutController::new(DrmFramebufferImporter::new(device.clone()), cfg);
        assert!(!ctl.supports_color_transform());
        assert!(!ctl.set_color_transform(WARM));
    }
    assert!(device.events().is_empty());
}
#[test]
fn color_identity_unsets_ctm_and_old_blob_is_freed() {
    let device = FakeDevice::new(vec![]);
    let mut ctl = ScanoutController::new(
        DrmFramebufferImporter::new(device.clone()),
        color_config(true, 0),
    );
    assert!(ctl.set_color_transform(WARM));
    assert!(ctl.commit(&[composed(55)], false, None, 0, None, false, None));
    assert!(ctl.set_color_transform(ColorTransform::default()));
    assert!(device.events().contains(&Event::DestroyBlob(1000)));
    assert!(ctl.commit(&[composed(55)], false, None, 0, None, false, None));
    assert_eq!(prop(&commits(&device)[1].0, CRTC, CTM), Some(0));
}
#[test]
fn color_plane_test_carries_pending_tint_without_consuming_it() {
    let device = FakeDevice::new(vec![Some(7)]);
    let mut ctl = ScanoutController::new(
        DrmFramebufferImporter::new(device.clone()),
        color_config(true, 0),
    );
    assert!(ctl.set_color_transform(WARM));
    assert!(ctl.validate(&primary_candidate(XRGB, 0), &composed(55), 0)[0].is_direct_scanout());
    assert_eq!(prop(&tests(&device)[0], CRTC, CTM), Some(1000));
    assert!(ctl.commit(&[composed(55)], false, None, 0, None, false, None));
    assert_eq!(prop(&commits(&device)[0].0, CRTC, CTM), Some(1000));
}
#[test]
fn color_rejected_tint_fallback_and_double_failure_retains_state() {
    let device = FakeDevice::new(vec![]);
    device
        .real_results
        .borrow_mut()
        .extend([false, false, true, false, true]);
    let mut ctl = ScanoutController::new(
        DrmFramebufferImporter::new(device.clone()),
        color_config(true, 0),
    );
    assert!(ctl.set_color_transform(WARM));
    assert!(!ctl.commit(&[composed(55)], false, None, 0, None, false, None));
    assert!(ctl.supports_color_transform());
    assert!(!device.events().contains(&Event::DestroyBlob(1000)));
    assert!(ctl.commit(&[composed(55)], false, None, 0, None, false, None));
    let c = commits(&device);
    assert_eq!(
        c.iter().map(|c| prop(&c.0, CRTC, CTM)).collect::<Vec<_>>(),
        vec![Some(1000), Some(0), Some(1000)]
    );
    assert!(ctl.set_color_transform(ColorTransform {
        red: 1.,
        green: 0.5,
        blue: 0.
    }));
    assert!(device.events().contains(&Event::DestroyBlob(1000)));
    assert!(ctl.commit(&[composed(55)], false, None, 0, None, false, None));
    let c = commits(&device);
    assert_eq!(prop(&c[3].0, CRTC, CTM), Some(1001));
    assert_eq!(prop(&c[4].0, CRTC, CTM), Some(0));
    assert!(!ctl.supports_color_transform());
    assert!(!ctl.set_color_transform(WARM));
    assert!(device.events().contains(&Event::DestroyBlob(1001)));
}
#[test]
fn color_blob_creation_failure_and_hdr_rejection_do_not_discard_current_tint() {
    let device = FakeDevice::new(vec![]);
    let mut ctl = ScanoutController::new(
        DrmFramebufferImporter::new(device.clone()),
        color_config(true, 0),
    );
    assert!(ctl.set_color_transform(WARM));
    device.fail_blob.set(true);
    assert!(!ctl.set_color_transform(ColorTransform {
        red: 0.5,
        green: 0.5,
        blue: 0.5
    }));
    assert!(!device.events().contains(&Event::DestroyBlob(1000)));
    device.real_results.borrow_mut().push_back(false);
    assert!(!ctl.commit(&[composed(55)], true, None, 42, None, false, Some(12)));
    assert_eq!(commits(&device).len(), 1);
    assert!(ctl.supports_color_transform());
    assert!(ctl.commit(&[composed(55)], false, None, 0, None, false, None));
    assert_eq!(prop(&commits(&device)[1].0, CRTC, CTM), Some(1000));
}

#[test]
fn actual_controller_submission_and_native_event_source_share_one_exact_token() {
    use lawn_compositor::{
        backend::drm::page_flip_events::DrmPageFlipSource, core::main_loop::MainLoop,
    };
    use std::os::unix::net::UnixDatagram;
    let device = FakeDevice::new(vec![]);
    device.real_results.borrow_mut().extend([false, true]);
    let mut ctl =
        ScanoutController::new(DrmFramebufferImporter::new(device.clone()), commit_config());
    let main = MainLoop::new().unwrap();
    let (reader, writer) = UnixDatagram::pair().unwrap();
    reader.set_nonblocking(true).unwrap();
    let source = DrmPageFlipSource::new(main.event_loop().clone(), Rc::new(reader)).unwrap();
    assert!(
        source
            .submit(
                CRTC,
                |_| panic!("failed commit"),
                |token| ctl.commit(&[composed(55)], true, Some(token), 77, None, false, None)
            )
            .is_none()
    );
    let seen = Rc::new(Cell::new(0));
    let token = source
        .submit(
            CRTC,
            {
                let seen = seen.clone();
                move |event| seen.set(event.token)
            },
            |token| ctl.commit(&[composed(56)], true, Some(token), 77, None, false, None),
        )
        .unwrap();
    let commits = commits(&device);
    assert_eq!(commits[1].2, token);
    for cookie in [commits[0].2, token, token] {
        let mut bytes = Vec::new();
        bytes.extend(drm_ffi::DRM_EVENT_FLIP_COMPLETE.to_ne_bytes());
        bytes.extend(32u32.to_ne_bytes());
        bytes.extend(cookie.to_ne_bytes());
        for value in [123u32, 456, 890, CRTC] {
            bytes.extend(value.to_ne_bytes());
        }
        writer.send(&bytes).unwrap();
        main.event_loop().dispatch().unwrap();
    }
    assert_eq!(seen.get(), token);
    assert_eq!(source.pending(), 0);
}

use lawn_compositor::{
    backend::drm::{
        presentation_tracker::PresentationCommitState,
        submitted_frame::{CompositedFrameStorage, OutputFrames, SubmittedFrame},
    },
    compositor::buffer::{BufferRelease, ReleaseDelivery},
    render::{
        presentation::{PresentationContent, PresentationResult, PresentationSubmission},
        refresh_mode::RefreshMode,
    },
};
use std::io::Write;
fn fixed_presentation() -> PresentationCommitState {
    PresentationCommitState::new(RefreshMode::Fixed, 60., None)
}
fn acquired_client() -> Rc<dyn SurfaceBuffer> {
    let buffer = buffer(XRGB, 0, 1);
    buffer.buffer().on_attach(false);
    buffer
}
fn client_plane(buffer: &Rc<dyn SurfaceBuffer>, id: u32) -> PlaneContent {
    PlaneContent {
        buffer: Some(buffer.clone()),
        plane_id: id,
        ..composed(100)
    }
}
fn submitted(id: u64, buffer: &Rc<dyn SurfaceBuffer>) -> SubmittedFrame {
    SubmittedFrame::accepted(
        id,
        vec![client_plane(buffer, PRIMARY)],
        PresentationSubmission::default(),
        None,
        false,
    )
}
fn complete(frames: &mut OutputFrames, id: u64) -> bool {
    let stamp = PresentationTimestamp::from_drm(123, 1000, 123_000_000_000, 123_001_000_000, None);
    frames.finish_flip(id, stamp, id as u32, false)
}
struct ReleaseRecord(Rc<RefCell<Vec<SyncFence>>>);
impl BufferRelease for ReleaseRecord {
    fn signal(&self, fence: SyncFence) -> ReleaseDelivery {
        self.0.borrow_mut().push(fence);
        ReleaseDelivery::Accepted
    }
}
#[test]
fn pending_and_scanout_buffers_retire_only_on_corresponding_flip_with_new_release_fence() {
    let a = acquired_client();
    let b = acquired_client();
    let releases = Rc::new(RefCell::new(Vec::new()));
    a.buffer()
        .add_release(Rc::new(ReleaseRecord(releases.clone())));
    let mut frames = OutputFrames::default();
    frames.modeset_committed(submitted(1, &a), fixed_presentation());
    a.buffer().on_detach(false);
    assert!(!a.buffer().is_released());
    assert!(complete(&mut frames, 1));
    let (fd, mut peer) = UnixStream::pair().unwrap();
    frames.committed(
        submitted(2, &b),
        SyncFence::new(fd.into()),
        fixed_presentation(),
    );
    b.buffer().on_detach(false);
    assert!(!a.buffer().is_released());
    assert!(!b.buffer().is_released());
    assert!(!complete(&mut frames, 99));
    assert_eq!(frames.scanout_frame(), Some(1));
    assert_eq!(frames.pending_frame(), Some(2));
    assert!(complete(&mut frames, 2));
    assert!(a.buffer().is_released());
    assert!(!b.buffer().is_released());
    assert_eq!(releases.borrow().len(), 1);
    assert!(releases.borrow()[0].is_valid());
    assert!(!releases.borrow()[0].is_signaled());
    peer.write_all(&[1]).unwrap();
    assert!(releases.borrow()[0].is_signaled());
    assert_eq!(frames.scanout_frame(), Some(2));
    assert!(!complete(&mut frames, 2));
    frames.release_scanout_buffers();
    assert!(b.buffer().is_released());
}
#[test]
fn queued_replacement_and_commit_keeps_single_scanout_claim() {
    let a = acquired_client();
    let b = acquired_client();
    let c = acquired_client();
    let mut frames = OutputFrames::default();
    frames.committed(submitted(1, &a), SyncFence::default(), fixed_presentation());
    a.buffer().on_detach(false);
    assert_eq!(frames.queue(submitted(2, &b)), None);
    b.buffer().on_detach(false);
    assert_eq!(frames.queue(submitted(3, &c)), Some(2));
    c.buffer().on_detach(false);
    assert!(b.buffer().is_released());
    assert!(!c.buffer().is_released());
    assert!(complete(&mut frames, 1));
    let queued = frames.take_queued().unwrap();
    assert_eq!(queued.frame, 3);
    frames.committed(queued, SyncFence::default(), fixed_presentation());
    assert!(complete(&mut frames, 3));
    assert!(a.buffer().is_released());
    assert!(!c.buffer().is_released());
    frames.release_scanout_buffers();
    assert!(c.buffer().is_released()); // no second acquire when moved
}
#[test]
fn suspend_discards_only_queued_and_modeset_retires_old_frames_even_with_reverse_events() {
    let a = acquired_client();
    let b = acquired_client();
    let c = acquired_client();
    let resumed = acquired_client();
    let mut frames = OutputFrames::default();
    frames.modeset_committed(submitted(1, &a), fixed_presentation());
    assert!(complete(&mut frames, 1));
    frames.committed(submitted(2, &b), SyncFence::default(), fixed_presentation());
    frames.queue(submitted(3, &c));
    for buffer in [&a, &b, &c] {
        buffer.buffer().on_detach(false);
    }
    assert_eq!(frames.discard_queued(), Some(3));
    assert!(c.buffer().is_released());
    assert!(!a.buffer().is_released());
    assert!(!b.buffer().is_released());
    // A compatible blocking resumed modeset already replaced both old refs.
    frames.modeset_committed(submitted(4, &resumed), fixed_presentation());
    resumed.buffer().on_detach(false);
    assert!(a.buffer().is_released());
    assert!(b.buffer().is_released());
    assert!(complete(&mut frames, 4));
    assert!(complete(&mut frames, 2)); // old token finishes feedback only
    assert_eq!(frames.scanout_frame(), Some(4));
    assert!(!resumed.buffer().is_released());
    assert!(!complete(&mut frames, 3)); // never committed
}
#[test]
fn same_client_on_two_planes_and_two_frames_releases_exactly_once_after_last_use() {
    let a = acquired_client();
    let mut frames = OutputFrames::default();
    let release_count = Rc::new(Cell::new(0));
    a.buffer().set_release_callback({
        let count = release_count.clone();
        move || count.set(count.get() + 1)
    });
    let content = vec![client_plane(&a, PRIMARY), client_plane(&a, OVERLAY)];
    frames.modeset_committed(
        SubmittedFrame::accepted(
            1,
            content.clone(),
            PresentationSubmission::default(),
            None,
            false,
        ),
        fixed_presentation(),
    );
    frames.committed(
        SubmittedFrame::accepted(2, content, PresentationSubmission::default(), None, false),
        SyncFence::default(),
        fixed_presentation(),
    );
    a.buffer().on_detach(false);
    assert!(complete(&mut frames, 2));
    assert_eq!(release_count.get(), 0);
    frames.release_scanout_buffers();
    assert_eq!(release_count.get(), 1);
}
#[test]
fn composited_storage_retires_after_client_release_and_not_before_flip() {
    struct Storage(Rc<RefCell<Vec<&'static str>>>);
    impl CompositedFrameStorage for Storage {}
    impl Drop for Storage {
        fn drop(&mut self) {
            self.0.borrow_mut().push("composited");
        }
    }
    let a = acquired_client();
    let sequence = Rc::new(RefCell::new(Vec::new()));
    a.buffer().set_release_callback({
        let seq = sequence.clone();
        move || seq.borrow_mut().push("client")
    });
    let mut frames = OutputFrames::default();
    frames.modeset_committed(
        SubmittedFrame::accepted(
            1,
            vec![client_plane(&a, OVERLAY)],
            PresentationSubmission::default(),
            Some(Box::new(Storage(sequence.clone()))),
            true,
        ),
        fixed_presentation(),
    );
    a.buffer().on_detach(false);
    assert!(frames.last_presented_secure());
    frames.committed(
        SubmittedFrame::accepted(
            2,
            vec![composed(55)],
            PresentationSubmission::default(),
            None,
            false,
        ),
        SyncFence::default(),
        fixed_presentation(),
    );
    assert!(sequence.borrow().is_empty());
    assert!(complete(&mut frames, 2));
    assert_eq!(&*sequence.borrow(), &["client", "composited"]);
    assert!(!frames.last_presented_secure());
}
#[test]
fn native_epoll_matching_token_releases_previous_frame_and_presents_only_committed_feedback() {
    use lawn_compositor::{
        backend::drm::page_flip_events::DrmPageFlipSource, core::main_loop::MainLoop,
    };
    use std::os::unix::net::UnixDatagram;
    let device = FakeDevice::new(vec![]);
    let mut ctl =
        ScanoutController::new(DrmFramebufferImporter::new(device.clone()), commit_config());
    let main = MainLoop::new().unwrap();
    let (reader, writer) = UnixDatagram::pair().unwrap();
    reader.set_nonblocking(true).unwrap();
    let source = DrmPageFlipSource::new(main.event_loop().clone(), Rc::new(reader)).unwrap();
    let a = acquired_client();
    let b = acquired_client();
    let frames = Rc::new(RefCell::new(OutputFrames::default()));
    frames
        .borrow_mut()
        .modeset_committed(submitted(1, &a), fixed_presentation());
    a.buffer().on_detach(false);
    let results = Rc::new(RefCell::new(Vec::<PresentationResult>::new()));
    let content = Rc::new(PresentationContent::default());
    content.add({
        let r = results.clone();
        move |result| r.borrow_mut().push(result.clone())
    });
    let mut presentation = PresentationSubmission::default();
    presentation.add(Some(&content), true);
    let planes = vec![client_plane(&b, PRIMARY)];
    let mut fence = SyncFence::default();
    let token = source
        .submit(
            CRTC,
            {
                let frames = frames.clone();
                move |event| {
                    let stamp = PresentationTimestamp::from_drm(
                        event.seconds,
                        event.microseconds,
                        0,
                        124_000_000_000,
                        None,
                    );
                    frames
                        .borrow_mut()
                        .finish_flip(2, stamp, event.sequence, false);
                }
            },
            |token| {
                ctl.commit(
                    &planes,
                    false,
                    Some(token),
                    0,
                    Some(&mut fence),
                    false,
                    None,
                )
            },
        )
        .unwrap();
    frames.borrow_mut().committed(
        SubmittedFrame::accepted(2, planes, presentation, None, false),
        fence,
        fixed_presentation(),
    );
    b.buffer().on_detach(false);
    for cookie in [token.wrapping_add(100), token] {
        let mut bytes = Vec::new();
        bytes.extend(drm_ffi::DRM_EVENT_FLIP_COMPLETE.to_ne_bytes());
        bytes.extend(32u32.to_ne_bytes());
        bytes.extend(cookie.to_ne_bytes());
        for value in [123u32, 456, 890, CRTC] {
            bytes.extend(value.to_ne_bytes());
        }
        writer.send(&bytes).unwrap();
        main.event_loop().dispatch().unwrap();
        if cookie != token {
            assert!(!a.buffer().is_released());
            assert!(results.borrow().is_empty());
        }
    }
    assert!(a.buffer().is_released());
    assert!(!b.buffer().is_released());
    assert_eq!(results.borrow().len(), 1);
    assert!(results.borrow()[0].valid());
}

#[test]
fn renderer_shared_file_gbm_import_never_primes_or_closes_mesahandles() {
    let device = FakeDevice::new(vec![Some(17), Some(18)]);
    device.shared_gbm.set(true);
    let importer = DrmFramebufferImporter::new(device.clone());
    let b = buffer(Fourcc::Nv12 as u32, TILED, 2);
    let first = importer
        .framebuffer_for(b.scanout_buffer().unwrap())
        .unwrap();
    assert_eq!(first.id, 100);
    assert_eq!(first.format, Fourcc::Nv12 as u32);
    assert_eq!(first.modifier, TILED);
    assert_eq!(
        importer
            .clone()
            .framebuffer_for(b.scanout_buffer().unwrap()),
        Some(first)
    );
    assert_eq!(
        device.events(),
        vec![
            Event::GbmImport(Fourcc::Nv12 as u32, TILED, 2),
            Event::Add(FramebufferParams {
                width: 64,
                height: 48,
                format: Fourcc::Nv12 as u32,
                modifier: TILED,
                plane_count: 2,
                handles: [17, 18, 0, 0],
                strides: [256, 320, 0, 0],
                offsets: [0, 128, 0, 0]
            }),
        ]
    );
    drop(b);
    assert!(
        device
            .events()
            .ends_with(&[Event::Remove(100), Event::GbmDrop])
    );
    assert!(
        !device
            .events()
            .iter()
            .any(|e| matches!(e, Event::Prime | Event::Close(_)))
    );
}
#[test]
fn shared_gbm_import_failure_does_not_retry_or_fallback_to_prime() {
    let device = FakeDevice::new(vec![Some(17)]);
    device.shared_gbm.set(true);
    device.fail_gbm.set(true);
    let importer = DrmFramebufferImporter::new(device.clone());
    let b = buffer(XRGB, 0, 1);
    for _ in 0..3 {
        assert!(
            importer
                .framebuffer_for(b.scanout_buffer().unwrap())
                .is_none()
        );
    }
    assert_eq!(importer.import_failures(), 1);
    assert_eq!(device.events(), vec![Event::GbmImport(XRGB, 0, 1)]);
}
#[test]
fn shared_gbm_invalid_handle_and_addfb2_failure_destroy_bo_without_closing_gem() {
    let device = FakeDevice::new(vec![Some(0), Some(17), Some(18)]);
    device.shared_gbm.set(true);
    let importer = DrmFramebufferImporter::new(device.clone());
    let a = buffer(XRGB, 0, 1);
    assert!(
        importer
            .framebuffer_for(a.scanout_buffer().unwrap())
            .is_none()
    );
    assert_eq!(
        device.events(),
        vec![Event::GbmImport(XRGB, 0, 1), Event::GbmDrop]
    );
    let b = buffer(Fourcc::Nv12 as u32, TILED, 2);
    device.fail_add.set(true);
    assert!(
        importer
            .framebuffer_for(b.scanout_buffer().unwrap())
            .is_none()
    );
    assert!(device.events().ends_with(&[Event::GbmDrop]));
    assert_eq!(importer.import_failures(), 2);
    assert!(
        !device
            .events()
            .iter()
            .any(|e| matches!(e, Event::Prime | Event::Close(_) | Event::Remove(_)))
    );
}
#[test]
fn shared_gbm_controller_reuses_original_scene_policy_on_same_importer() {
    let device = FakeDevice::new(vec![Some(44)]);
    device.shared_gbm.set(true);
    let mut controller =
        ScanoutController::new(DrmFramebufferImporter::new(device.clone()), config(2));
    let plan = primary_candidate(XRGB, 0);
    let selected = controller.validate(&plan, &composed(55), 0);
    assert!(selected[0].is_direct_scanout());
    assert_eq!(selected[0].framebuffer_id, 100);
    assert_eq!(tests(&device).len(), 1);
    assert_eq!(prop(&tests(&device)[0], PRIMARY, 1), Some(100));
    assert!(
        !device
            .events()
            .iter()
            .any(|e| matches!(e, Event::Prime | Event::Close(_)))
    );
}
#[test]
fn actual_gbm_library_rejects_non_drm_file_or_its_invalid_dmabuf_planes() {
    use smithay::reexports::gbm;
    #[derive(Clone)]
    struct TestDevice(Rc<UnixStream>);
    impl AsFd for TestDevice {
        fn as_fd(&self) -> BorrowedFd<'_> {
            self.0.as_fd()
        }
    }
    impl drm::Device for TestDevice {}
    impl drm::control::Device for TestDevice {}
    let (fd, _peer) = UnixStream::pair().unwrap();
    // Mesa can reject the file at device creation or select software GBM.
    // Either way a socket is not a valid DMA-BUF for scanout.
    if let Ok(gbm) = gbm::Device::new(TestDevice(Rc::new(fd))) {
        eprintln!("Native GBM backend: {}", gbm.backend_name());
        let native = Rc::new(NativeDrmDevice::new_shared_gbm(gbm));
        let importer = DrmFramebufferImporter::new(native.clone());
        for format in [XRGB, u32::from_le_bytes(*b"XR48")] {
            let attrs = attrs(format, u64::from(Modifier::Invalid), 1);
            assert!(importer.from_dma_buf(&attrs).is_none());
            assert!(
                native
                    .prime_fd_to_handle(attrs.planes().next().unwrap().fd)
                    .is_none()
            );
            assert!(!native.close_handle(1));
        }
    } else {
        eprintln!("Native GBM rejected the non-DRM file");
    }
}

#[test]
fn cpu_transfer_copies_rows_and_destroys_framebuffer_before_dumb_storage() {
    let dev = FakeDevice::new(vec![]);
    dev.dumb_info.set(Some(DumbBufferInfo {
        handle: 7,
        stride: 8,
        size: 16,
    }));
    let importer = DrmFramebufferImporter::new(dev.clone());
    let pixels = [
        1, 2, 3, 4, 5, 6, 7, 8, 99, 99, 99, 99, 9, 10, 11, 12, 13, 14, 15, 16, 99, 99, 99, 99,
    ];
    let fb = importer
        .from_pixels(Size::new(2, 2), &pixels, 12, XRGB)
        .unwrap();
    assert!(fb.is_dumb());
    assert_eq!(fb.info().format, XRGB);
    assert_eq!(fb.info().modifier, 0);
    assert_eq!(
        dev.events(),
        vec![
            Event::CreateDumb(2, 2),
            Event::Add(FramebufferParams {
                width: 2,
                height: 2,
                format: XRGB,
                modifier: 0,
                plane_count: 1,
                handles: [7, 0, 0, 0],
                strides: [8, 0, 0, 0],
                ..Default::default()
            }),
            Event::MapDumb,
            Event::UnmapDumb((1..=16).collect())
        ]
    );
    drop(fb);
    assert!(
        dev.events()
            .ends_with(&[Event::Remove(100), Event::DestroyDumb(7)])
    );
}
#[test]
fn cpu_transfer_refill_keeps_framebuffer_and_preserves_destination_padding_and_argb() {
    let dev = FakeDevice::new(vec![]);
    dev.dumb_info.set(Some(DumbBufferInfo {
        handle: 7,
        stride: 12,
        size: 24,
    }));
    let importer = DrmFramebufferImporter::new(dev.clone());
    let px = [1u8; 16];
    let mut fb = importer
        .from_pixels(Size::new(2, 2), &px, 8, Fourcc::Argb8888 as u32)
        .unwrap();
    assert_eq!(fb.info().format, Fourcc::Argb8888 as u32);
    let more = [9u8; 24];
    assert!(fb.fill(&more, 12));
    let expected = [
        9, 9, 9, 9, 9, 9, 9, 9, 0xaa, 0xaa, 0xaa, 0xaa, 9, 9, 9, 9, 9, 9, 9, 9, 0xaa, 0xaa, 0xaa,
        0xaa,
    ];
    assert_eq!(
        dev.events().last(),
        Some(&Event::UnmapDumb(expected.to_vec()))
    );
    assert_eq!(
        dev.events()
            .iter()
            .filter(|e| matches!(e, Event::Add(_)))
            .count(),
        1
    );
    assert!(!fb.fill(&[1; 15], 8));
    assert_eq!(
        dev.events().last(),
        Some(&Event::UnmapDumb(expected.to_vec()))
    );
}
#[test]
fn cpu_transfer_rejects_oversize_unsupported_format_and_short_rows_before_allocation() {
    let dev = FakeDevice::new(vec![]);
    let importer = DrmFramebufferImporter::new(dev.clone());
    for (size, stride, format) in [
        (Size::new(3841, 2160), 15364, XRGB),
        (Size::new(0, 2), 8, XRGB),
        (Size::new(2, 2), 7, XRGB),
        (Size::new(2, 2), 8, Fourcc::Nv12 as u32),
        (Size::new(2, 2), 8, Fourcc::Xrgb2101010 as u32),
    ] {
        assert!(
            importer
                .from_pixels(size, &[0; 16], stride, format)
                .is_none()
        );
    }
    assert!(
        importer
            .from_pixels(Size::new(2, 2), &[0; 15], 8, XRGB)
            .is_none()
    );
    assert!(dev.events().is_empty());
}
#[test]
fn cpu_transfer_rejects_invalid_driver_layout_before_registering_framebuffer() {
    let dev = FakeDevice::new(vec![]);
    let importer = DrmFramebufferImporter::new(dev.clone());
    for (stride, size) in [(7, 16), (8, 15)] {
        dev.dumb_info.set(Some(DumbBufferInfo {
            handle: 7,
            stride,
            size,
        }));
        assert!(
            importer
                .from_pixels(Size::new(2, 2), &[0; 16], 8, XRGB)
                .is_none()
        );
    }
    assert_eq!(
        dev.events(),
        vec![
            Event::CreateDumb(2, 2),
            Event::DestroyDumb(7),
            Event::CreateDumb(2, 2),
            Event::DestroyDumb(7)
        ]
    );
}
#[test]
fn cpu_transfer_failed_add_or_map_cleans_up_in_original_order() {
    let dev = FakeDevice::new(vec![]);
    dev.dumb_info.set(Some(DumbBufferInfo {
        handle: 7,
        stride: 8,
        size: 16,
    }));
    let importer = DrmFramebufferImporter::new(dev.clone());
    dev.fail_add.set(true);
    assert!(
        importer
            .from_pixels(Size::new(2, 2), &[0; 16], 8, XRGB)
            .is_none()
    );
    assert!(dev.events().ends_with(&[Event::DestroyDumb(7)]));
    assert!(!dev.events().contains(&Event::MapDumb));
    dev.fail_add.set(false);
    dev.fail_dumb_map.set(true);
    assert!(
        importer
            .from_pixels(Size::new(2, 2), &[0; 16], 8, XRGB)
            .is_none()
    );
    assert!(
        dev.events()
            .ends_with(&[Event::MapDumb, Event::Remove(100), Event::DestroyDumb(7)])
    );
}
#[test]
fn actual_native_dumb_create_rejects_non_drm_file() {
    struct TestDevice(UnixStream);
    impl AsFd for TestDevice {
        fn as_fd(&self) -> BorrowedFd<'_> {
            self.0.as_fd()
        }
    }
    impl drm::Device for TestDevice {}
    impl drm::control::Device for TestDevice {}
    let (fd, _peer) = UnixStream::pair().unwrap();
    let native = Rc::new(NativeDrmDevice::new_unshared(TestDevice(fd)));
    let importer = DrmFramebufferImporter::new(native);
    assert!(
        importer
            .from_pixels(Size::new(2, 2), &[1; 16], 8, XRGB)
            .is_none()
    );
}

use lawn_compositor::backend::drm::{
    drm_framebuffer::DrmFramebuffer,
    renderer_bo::{GbmAllocationLayout, RendererBo},
};
struct FakeRendererBo {
    size: Size,
    format: u32,
    modifier: u64,
    count: usize,
    slot: Option<DrmFramebuffer>,
    exports: Cell<u32>,
    export_fails: bool,
}
impl FakeRendererBo {
    fn new(size: Size, format: u32, count: usize) -> Self {
        Self {
            size,
            format,
            modifier: 0,
            count,
            slot: None,
            exports: Cell::new(0),
            export_fails: false,
        }
    }
}
impl RendererBo for FakeRendererBo {
    fn size(&self) -> Size {
        self.size
    }
    fn format(&self) -> u32 {
        self.format
    }
    fn native_params(&self) -> Option<FramebufferParams> {
        let mut p = FramebufferParams {
            width: self.size.width as u32,
            height: self.size.height as u32,
            format: self.format,
            modifier: self.modifier,
            plane_count: self.count,
            ..Default::default()
        };
        for i in 0..self.count {
            p.handles[i] = 10 + i as u32;
            p.strides[i] = self.size.width as u32 * 4 + i as u32 * 16;
            p.offsets[i] = i as u32 * 128;
        }
        Some(p)
    }
    fn export_dma_buf(&self) -> Option<DmaBufAttributes> {
        self.exports.set(self.exports.get() + 1);
        if self.export_fails {
            return None;
        }
        let params = self.native_params()?;
        let planes = (0..self.count)
            .map(|i| {
                let (fd, _peer) = UnixStream::pair().unwrap();
                DmaBufPlane {
                    fd: fd.into(),
                    offset: params.offsets[i],
                    stride: params.strides[i],
                }
            })
            .collect();
        Some(DmaBufAttributes::new(
            self.size,
            self.format,
            self.modifier,
            false,
            planes,
        ))
    }
    fn framebuffer(&self) -> Option<&DrmFramebuffer> {
        self.slot.as_ref()
    }
    fn framebuffer_mut(&mut self) -> Option<&mut DrmFramebuffer> {
        self.slot.as_mut()
    }
    fn keep(&mut self, fb: DrmFramebuffer) {
        drop(self.slot.take());
        self.slot = Some(fb);
    }
}
impl CompositedFrameStorage for FakeRendererBo {}

#[test]
fn renderer_native_bo_registers_once_uses_renderer_handles_and_retires_with_bo() {
    let dev = FakeDevice::new(vec![]);
    let importer = DrmFramebufferImporter::new(dev.clone());
    let mut bo = FakeRendererBo::new(Size::new(64, 48), Fourcc::Nv12 as u32, 2);
    bo.modifier = TILED;
    let first = importer
        .for_buffer(&mut bo, GbmAllocationLayout::Explicit)
        .unwrap();
    assert_eq!(
        importer.for_buffer(&mut bo, GbmAllocationLayout::Explicit),
        Some(first)
    );
    assert_eq!(bo.exports.get(), 0);
    assert_eq!(
        dev.events(),
        vec![Event::Add(FramebufferParams {
            width: 64,
            height: 48,
            format: Fourcc::Nv12 as u32,
            modifier: TILED,
            plane_count: 2,
            handles: [10, 11, 0, 0],
            strides: [256, 272, 0, 0],
            offsets: [0, 128, 0, 0],
        })]
    );
    drop(bo);
    assert!(dev.events().ends_with(&[Event::Remove(100)]));
    assert!(
        !dev.events()
            .iter()
            .any(|e| matches!(e, Event::Prime | Event::Close(_)))
    );
}
#[test]
fn native_registration_respects_the_successful_gbm_allocation_layout() {
    use GbmAllocationLayout::{Explicit, ExplicitOrImplicit, Implicit};
    let invalid = u64::from(Modifier::Invalid);
    for (allocation, queried, expected, attempts) in [
        (Implicit, TILED, Some(invalid), vec![TILED, invalid]),
        (Implicit, 0, Some(invalid), vec![0, invalid]),
        (Implicit, invalid, Some(invalid), vec![invalid]),
        (Explicit, TILED, None, vec![TILED]),
        (Explicit, invalid, None, vec![]),
        (ExplicitOrImplicit, TILED, None, vec![TILED]),
        (ExplicitOrImplicit, invalid, Some(invalid), vec![invalid]),
    ] {
        let dev = FakeDevice::new(vec![]);
        dev.fail_explicit_add.set(true);
        let importer = DrmFramebufferImporter::new(dev.clone());
        let mut bo = FakeRendererBo::new(SIZE, XRGB, 1);
        bo.modifier = queried;
        let result = importer.for_buffer(&mut bo, allocation);
        assert_eq!(
            result.map(|fb| fb.modifier),
            expected,
            "{allocation:?}, {queried}"
        );
        let events = dev.events();
        assert_eq!(
            events
                .iter()
                .filter_map(|event| match event {
                    Event::Add(params) => Some(params.modifier),
                    _ => None,
                })
                .collect::<Vec<_>>(),
            attempts,
        );
        if let Some(fb) = result {
            assert_eq!(importer.for_buffer(&mut bo, allocation), Some(fb));
            assert_eq!(dev.events(), events);
            drop(bo);
            assert_eq!(dev.events().last(), Some(&Event::Remove(fb.id)));
        } else {
            assert!(bo.framebuffer().is_none());
            drop(bo);
            assert_eq!(dev.events(), events);
        }
    }
}

#[test]
fn renderer_cross_device_import_reuses_same_target_and_replaces_old_per_bo_slot() {
    let a = FakeDevice::new(vec![Some(7)]);
    let b = FakeDevice::new(vec![Some(8)]);
    let ia = DrmFramebufferImporter::new(a.clone());
    let ib = DrmFramebufferImporter::new(b.clone());
    let mut bo = FakeRendererBo::new(Size::new(64, 48), XRGB, 1);
    let first = ia.import_for_buffer(&mut bo).unwrap();
    assert_eq!(ia.import_for_buffer(&mut bo), Some(first));
    assert_eq!(bo.exports.get(), 1);
    assert!(ib.import_for_buffer(&mut bo).is_some());
    assert_eq!(bo.exports.get(), 2);
    assert_eq!(bo.framebuffer().unwrap().device_id(), ib.device_id());
    assert!(a.events().ends_with(&[Event::Remove(100), Event::Close(7)]));
    assert!(!b.events().contains(&Event::Remove(100)));
    drop(bo);
    assert!(b.events().ends_with(&[Event::Remove(100), Event::Close(8)]));
}
#[test]
fn cross_device_explicit_rejection_closes_import_and_keeps_previous_slot() {
    let a = FakeDevice::new(vec![Some(7)]);
    let b = FakeDevice::new(vec![Some(8)]);
    b.fail_explicit_add.set(true);
    let ia = DrmFramebufferImporter::new(a.clone());
    let ib = DrmFramebufferImporter::new(b.clone());
    let mut bo = FakeRendererBo::new(SIZE, XRGB, 1);
    bo.modifier = TILED;
    let prior = ia.import_for_buffer(&mut bo).unwrap();
    assert_eq!(ib.import_for_buffer(&mut bo), None);
    assert_eq!(bo.framebuffer().unwrap().info(), prior);
    assert_eq!(bo.framebuffer().unwrap().device_id(), ia.device_id());
    assert_eq!(
        b.events()
            .iter()
            .filter_map(|event| match event {
                Event::Add(params) => Some(params.modifier),
                _ => None,
            })
            .collect::<Vec<_>>(),
        vec![TILED],
    );
    assert_eq!(b.events().last(), Some(&Event::Close(8)));
    assert!(!a.events().contains(&Event::Remove(100)));
}
#[test]
fn renderer_import_then_dumb_copy_replaces_slot_and_refills_without_reallocating() {
    let dev = FakeDevice::new(vec![Some(7)]);
    dev.dumb_info.set(Some(DumbBufferInfo {
        handle: 8,
        stride: 16,
        size: 64,
    }));
    let importer = DrmFramebufferImporter::new(dev.clone());
    let mut bo = FakeRendererBo::new(Size::new(4, 4), Fourcc::Argb8888 as u32, 1);
    let original = importer.import_for_buffer(&mut bo).unwrap();
    assert_eq!(original.id, 100);
    let copy = importer.copy_for_buffer(&mut bo, &[7; 64], 16).unwrap();
    assert_eq!(copy.id, 101);
    assert_eq!(copy.format, Fourcc::Argb8888 as u32);
    assert!(bo.framebuffer().unwrap().is_dumb());
    assert!(
        dev.events()
            .ends_with(&[Event::Remove(100), Event::Close(7)])
    );
    let refill = importer.copy_for_buffer(&mut bo, &[9; 64], 16).unwrap();
    assert_eq!(refill, copy);
    assert_eq!(
        dev.events()
            .iter()
            .filter(|e| matches!(e, Event::Add(_)))
            .count(),
        2
    );
    assert_eq!(dev.events().last(), Some(&Event::UnmapDumb(vec![9; 64])));
    drop(bo);
    assert!(
        dev.events()
            .ends_with(&[Event::Remove(101), Event::DestroyDumb(8)])
    );
}
#[test]
fn renderer_failed_reimport_or_copy_keeps_previous_cache_until_success() {
    let a = FakeDevice::new(vec![Some(7)]);
    let b = FakeDevice::new(vec![None, Some(8)]);
    let ia = DrmFramebufferImporter::new(a.clone());
    let ib = DrmFramebufferImporter::new(b.clone());
    let mut bo = FakeRendererBo::new(Size::new(2, 2), XRGB, 1);
    let original = ia.import_for_buffer(&mut bo).unwrap();
    assert!(ib.import_for_buffer(&mut bo).is_none());
    assert!(ib.copy_for_buffer(&mut bo, &[0; 16], 8).is_none());
    assert_eq!(bo.framebuffer().unwrap().info(), original);
    assert_eq!(bo.framebuffer().unwrap().device_id(), ia.device_id());
    assert!(!a.events().contains(&Event::Remove(100)));
    assert!(ib.import_for_buffer(&mut bo).is_some());
    assert!(a.events().ends_with(&[Event::Remove(100), Event::Close(7)]));
}
#[test]
fn renderer_cross_device_copy_same_device_only_and_failed_refill_keeps_dumb_slot() {
    let a = FakeDevice::new(vec![]);
    a.dumb_info.set(Some(DumbBufferInfo {
        handle: 7,
        stride: 8,
        size: 16,
    }));
    let b = FakeDevice::new(vec![]);
    b.dumb_info.set(Some(DumbBufferInfo {
        handle: 8,
        stride: 8,
        size: 16,
    }));
    let ia = DrmFramebufferImporter::new(a.clone());
    let ib = DrmFramebufferImporter::new(b.clone());
    let mut bo = FakeRendererBo::new(Size::new(2, 2), XRGB, 1);
    let original = ia.copy_for_buffer(&mut bo, &[0; 16], 8).unwrap();
    assert!(ia.copy_for_buffer(&mut bo, &[0; 15], 8).is_none());
    assert_eq!(bo.framebuffer().unwrap().info(), original);
    assert!(!a.events().contains(&Event::Remove(100)));
    assert!(ib.copy_for_buffer(&mut bo, &[1; 16], 8).is_some());
    assert_eq!(bo.framebuffer().unwrap().device_id(), ib.device_id());
    assert!(
        a.events()
            .ends_with(&[Event::Remove(100), Event::DestroyDumb(7)])
    );
}
#[test]
fn renderer_bo_owned_framebuffer_is_retired_by_submitted_frame_storage() {
    let dev = FakeDevice::new(vec![]);
    let importer = DrmFramebufferImporter::new(dev.clone());
    let mut bo = FakeRendererBo::new(Size::new(64, 48), XRGB, 1);
    let fb = importer
        .for_buffer(&mut bo, GbmAllocationLayout::Explicit)
        .unwrap();
    let mut frames = OutputFrames::default();
    frames.modeset_committed(
        SubmittedFrame::accepted(
            1,
            vec![composed(fb.id)],
            PresentationSubmission::default(),
            Some(Box::new(bo)),
            false,
        ),
        fixed_presentation(),
    );
    frames.committed(
        SubmittedFrame::accepted(
            2,
            vec![composed(101)],
            PresentationSubmission::default(),
            None,
            false,
        ),
        SyncFence::default(),
        fixed_presentation(),
    );
    assert!(!dev.events().contains(&Event::Remove(100)));
    assert!(complete(&mut frames, 2));
    assert!(dev.events().ends_with(&[Event::Remove(100)]));
}

use lawn_compositor::backend::drm::{
    drm_commit_coordinator::{DrmCommitCoordinator, DrmCommitStatus, drm_commit_message},
    drm_device_api::AtomicRequest,
};
fn atomic_value(object: u32, property: u32, value: u64) -> AtomicRequest {
    let mut req = AtomicRequest::default();
    req.add(object, property, value);
    req
}
#[test]
fn config_coordinator_only_publishes_after_test_and_real_commit() {
    let device = FakeDevice::new(vec![]);
    let mut coordinator =
        DrmCommitCoordinator::new(Some(DrmFramebufferImporter::new(device.clone())));
    let first = atomic_value(1, 2, 3);
    assert!(coordinator.test_and_commit(&first, ALLOW_MODESET, None));
    assert_eq!(coordinator.revision(), 1);
    assert_eq!(coordinator.applied_request(), Some(&first));
    device.test_results.borrow_mut().push_back(false);
    let rejected = atomic_value(4, 5, 6);
    assert!(!coordinator.test_and_commit(&rejected, ALLOW_MODESET, None));
    assert_eq!(coordinator.revision(), 1);
    assert_eq!(coordinator.applied_request(), Some(&first));
    assert_eq!(commits(&device).len(), 1);
    assert_eq!(tests(&device).len(), 2);
}
#[test]
fn config_coordinator_real_commit_failure_does_not_publish() {
    let device = FakeDevice::new(vec![]);
    device.real_results.borrow_mut().push_back(false);
    let mut c = DrmCommitCoordinator::new(Some(DrmFramebufferImporter::new(device.clone())));
    assert!(!c.test_and_commit(&atomic_value(1, 2, 3), 0, None));
    assert!(c.applied_request().is_none());
    assert_eq!(c.revision(), 0);
    assert_eq!(tests(&device).len(), 1);
    assert_eq!(commits(&device).len(), 1);
}
#[test]
fn config_coordinator_invalidation_after_test_retains_previous_commit() {
    let device = FakeDevice::new(vec![]);
    let mut c = DrmCommitCoordinator::new(Some(DrmFramebufferImporter::new(device.clone())));
    let first = atomic_value(1, 2, 3);
    assert!(c.test_and_commit(&first, 0, None));
    let calls = Cell::new(0);
    let result = c.execute(
        &atomic_value(1, 2, 4),
        false,
        0,
        None,
        Some(&mut || {
            calls.set(calls.get() + 1);
            calls.get() == 1
        }),
    );
    assert_eq!(result, DrmCommitStatus::Invalidated);
    assert_eq!(commits(&device).len(), 1);
    assert_eq!(c.revision(), 1);
    assert_eq!(c.applied_request(), Some(&first));
}
#[test]
fn config_coordinator_conflicting_properties_empty_and_illegal_flags_rejected_before_test() {
    let device = FakeDevice::new(vec![]);
    let mut c = DrmCommitCoordinator::new(Some(DrmFramebufferImporter::new(device.clone())));
    let mut conflict = atomic_value(1, 2, 3);
    conflict.add(1, 2, 4);
    assert_eq!(
        c.execute(&conflict, false, 0, None, None),
        DrmCommitStatus::InvalidRequest
    );
    assert_eq!(
        c.execute(&AtomicRequest::default(), false, 0, None, None),
        DrmCommitStatus::InvalidRequest
    );
    let req = atomic_value(1, 2, 3);
    for flags in [NONBLOCK, drm_ffi::DRM_MODE_ATOMIC_TEST_ONLY] {
        assert_eq!(
            c.execute(&req, false, flags, None, None),
            DrmCommitStatus::InvalidRequest
        );
    }
    let invalid = atomic_value(0, 2, 3);
    assert_eq!(
        c.execute(&invalid, false, 0, None, None),
        DrmCommitStatus::InvalidRequest
    );
    assert!(device.events().is_empty());
    let mut duplicate = req.clone();
    duplicate.add(1, 2, 3);
    assert!(c.test_and_commit(&duplicate, 0, None));
}
#[test]
fn config_coordinator_test_only_strips_event_flag_and_does_not_publish() {
    let device = FakeDevice::new(vec![]);
    let mut c = DrmCommitCoordinator::new(Some(DrmFramebufferImporter::new(device.clone())));
    let req = atomic_value(1, 2, 3);
    assert_eq!(
        c.execute(&req, true, FLIP_EVENT | ALLOW_MODESET, Some(42), None),
        DrmCommitStatus::Success
    );
    assert!(c.applied_request().is_none());
    assert_eq!(c.revision(), 0);
    assert_eq!(
        device.events(),
        vec![Event::Test(
            req.properties.clone(),
            ALLOW_MODESET | drm_ffi::DRM_MODE_ATOMIC_TEST_ONLY
        )]
    );
    assert!(c.test_and_commit(&req, FLIP_EVENT | ALLOW_MODESET, Some(42)));
    assert_eq!(commits(&device)[0].1, FLIP_EVENT | ALLOW_MODESET);
    assert_eq!(commits(&device)[0].2, 42);
}
#[test]
fn config_coordinator_native_test_failure_does_not_publish_state() {
    struct TestDevice(UnixStream);
    impl AsFd for TestDevice {
        fn as_fd(&self) -> BorrowedFd<'_> {
            self.0.as_fd()
        }
    }
    impl drm::Device for TestDevice {}
    impl drm::control::Device for TestDevice {}
    let (fd, _peer) = UnixStream::pair().unwrap();
    let native = Rc::new(NativeDrmDevice::new_unshared(TestDevice(fd)));
    let mut c = DrmCommitCoordinator::new(Some(DrmFramebufferImporter::new(native)));
    let status = c.execute(&atomic_value(1, 2, 3), false, ALLOW_MODESET, None, None);
    assert_eq!(status, DrmCommitStatus::TestFailed);
    assert_eq!(drm_commit_message(status), "Combined DRM TEST_ONLY failed");
    assert!(c.applied_request().is_none());
}

use lawn_compositor::{
    backend::drm::{
        drm_output_frames::{
            DrawRequest, DrmOutputFrames, OutputDrawHost, OutputFrameEvent, PreparedFrame,
        },
        page_flip_events::DrmPageFlipSource,
    },
    core::main_loop::MainLoop,
    render::output_scheduler::{MILLISECOND, Reason, SECOND as NS_SECOND},
};
use std::os::unix::net::UnixDatagram;
#[derive(Default)]
struct DrawHost {
    attempts: Vec<(u64, bool, bool, bool)>, // frame,promotion,retry,already prepared
    drawn: usize,
    skip: bool,
    callbacks_only: bool,
    callback_dispatches: usize,
    reject_callbacks: bool,
    reject_draw: bool,
    direct: Option<Rc<dyn SurfaceBuffer>>,
    next_presentation: Option<Rc<PresentationContent>>,
    submit_count: usize,
    color_requests: Vec<(ColorTransform, bool, bool)>, // blend, effective HDR, whole repaint
    simulate_swap: bool,
    swapped: bool,
    fail_acquire_once: bool,
    drawn_at: Option<i64>,
}
impl OutputDrawHost for DrawHost {
    fn begin_frame(&mut self, _: i64) -> bool {
        !self.skip
    }
    fn plan_frame(&mut self, _: i64) -> lawn_compositor::backend::drm::frame_plan::FramePlan {
        use lawn_compositor::backend::drm::frame_plan::FrameDemand;
        FrameDemand {
            callbacks: self.callbacks_only,
            scene_damage: !self.skip && !self.callbacks_only,
            ..Default::default()
        }
        .plan(false)
    }
    fn dispatch_callbacks_only(&mut self, _: i64) -> bool {
        self.callback_dispatches += 1;
        !self.reject_callbacks
    }
    fn render_attempt(
        &mut self,
        req: DrawRequest,
        prepared: &mut bool,
        controller: &mut ScanoutController,
    ) -> Option<PreparedFrame> {
        self.attempts
            .push((req.frame, req.allow_promotion, req.retry, *prepared));
        self.color_requests
            .push((req.software_tint, req.hdr_active, req.force_full_repaint));
        *prepared = true;
        if self.reject_draw {
            return None;
        }
        self.drawn += 1;
        let mut planes = vec![composed(55 + self.drawn as u32)];
        if req.allow_promotion {
            if let Some(buffer) = &self.direct {
                let plan = OverlayPlan {
                    primary: Some(OverlayCandidate {
                        buffer: buffer.clone(),
                        acquire_fence: SyncFence::default(),
                        display_rect: Rect::from(SIZE),
                        source_rect: Rect::from(SIZE),
                        opaque: true,
                        z_order: 0,
                        node: Node::new("direct").reference(),
                    }),
                    overlays: Vec::new(),
                };
                planes = controller.validate(&plan, &planes[0], req.mode_blob);
            }
        }
        self.swapped = self.simulate_swap && !planes[0].is_direct_scanout();
        if self.swapped && std::mem::take(&mut self.fail_acquire_once) {
            return None;
        }
        let mut presentation = PresentationSubmission::default();
        if let Some(content) = &self.next_presentation {
            presentation.add(Some(content), planes[0].is_direct_scanout());
        }
        Some(PreparedFrame {
            planes,
            presentation,
            composited: None,
            drawn_at: self.drawn_at,
            drawn_mark: Default::default(),
            drawn_fence: SyncFence::default(),
            secure_content: true,
        })
    }
    fn presentation_submitted(&mut self, _: &PresentationSubmission) {
        self.submit_count += 1;
    }
    fn take_composited_swap(&mut self) -> bool {
        std::mem::take(&mut self.swapped)
    }
}
struct OutputFixture {
    main: MainLoop,
    writer: UnixDatagram,
    driver: DrmOutputFrames,
    host: DrawHost,
    now: Rc<Cell<i64>>,
    device: Rc<FakeDevice>,
    session_active: Rc<Cell<bool>>,
}
impl OutputFixture {
    fn new(monotonic: bool, marks: bool) -> Self {
        Self::with_mode(monotonic, marks, None)
    }
    fn with_mode(monotonic: bool, marks: bool, mode: Option<drm::control::Mode>) -> Self {
        Self::with_config(monotonic, marks, mode, commit_config())
    }
    fn with_config(
        monotonic: bool,
        marks: bool,
        mode: Option<drm::control::Mode>,
        config: ScanoutConfig,
    ) -> Self {
        let device = FakeDevice::new(vec![Some(7), Some(8), Some(9)]);
        let controller =
            ScanoutController::new(DrmFramebufferImporter::new(device.clone()), config);
        let main = MainLoop::new().unwrap();
        let (reader, writer) = UnixDatagram::pair().unwrap();
        reader.set_nonblocking(true).unwrap();
        let source =
            Rc::new(DrmPageFlipSource::new(main.event_loop().clone(), Rc::new(reader)).unwrap());
        let now = Rc::new(Cell::new(0));
        let session_active = Rc::new(Cell::new(true));
        let time = {
            let now = now.clone();
            move || now.get()
        };
        let active = {
            let session_active = session_active.clone();
            move || session_active.get()
        };
        let driver = if let Some(mode) = mode {
            DrmOutputFrames::new_native(controller, source, mode, time, monotonic, marks, active)
        } else {
            DrmOutputFrames::new(controller, source, 77, 100., time, monotonic, marks, active)
        };
        Self {
            main,
            writer,
            driver,
            host: DrawHost::default(),
            now,
            device,
            session_active,
        }
    }
    fn enable(&mut self) {
        assert!(self.driver.enable(&mut self.host));
    }
    fn request(&mut self) {
        self.driver.schedule_frame(Reason::Scene, false);
    }
    fn draw_due(&mut self) {
        self.now.set(self.driver.scheduler().deadline().unwrap());
        self.driver.wakeup(&mut self.host);
    }
    fn send(&mut self, token: u64, sequence: u32) {
        self.send_with_stamp(token, sequence, self.now.get());
    }
    fn send_with_stamp(&mut self, token: u64, sequence: u32, stamp: i64) {
        let mut bytes = Vec::new();
        bytes.extend(drm_ffi::DRM_EVENT_FLIP_COMPLETE.to_ne_bytes());
        bytes.extend(32u32.to_ne_bytes());
        bytes.extend(token.to_ne_bytes());
        for value in [
            (stamp / NS_SECOND) as u32,
            ((stamp % NS_SECOND) / 1000) as u32,
            sequence,
            CRTC,
        ] {
            bytes.extend(value.to_ne_bytes());
        }
        self.writer.send(&bytes).unwrap();
        self.main.event_loop().dispatch().unwrap();
        self.driver.dispatch_events();
    }
    fn flip(&mut self, frame: u64, sequence: u32) {
        let token = self.driver.token_for_frame(frame).expect("submitted frame");
        self.send(token, sequence);
    }
    fn feedback(&mut self) -> Rc<RefCell<Vec<PresentationResult>>> {
        let result = Rc::new(RefCell::new(Vec::new()));
        let content = Rc::new(PresentationContent::default());
        content.add({
            let result = result.clone();
            move |r| result.borrow_mut().push(r.clone())
        });
        self.host.next_presentation = Some(content);
        result
    }
}
#[test]
fn adaptive_queue_native_measured_flips_keep_source_feedback_and_secure_bound() {
    use lawn_compositor::render::output_scheduler::K_ADAPTIVE_QUEUE_WINDOW;
    let mut unknown = OutputFixture::new(false, true);
    unknown.driver.set_adaptive_queue_depth(true);
    assert!(!unknown.driver.statistics().adaptive_queue_enabled);
    assert_eq!(unknown.driver.statistics().pending_limit, 2);

    let mut f = OutputFixture::new(true, true);
    // Same driver admission used by both actual native target constructors,
    // with the fixture's deterministic monotonic page-flip clock.
    assert!(!f.driver.statistics().adaptive_queue_enabled);
    f.driver.set_adaptive_queue_depth(true);
    assert!(f.driver.statistics().adaptive_queue_enabled);
    f.enable();
    f.now.set(10 * MILLISECOND);
    f.flip(1, 1);
    for index in 0..K_ADAPTIVE_QUEUE_WINDOW {
        f.request();
        let due = f.driver.scheduler().deadline().unwrap();
        f.host.drawn_at = Some(due + MILLISECOND);
        f.draw_due();
        let frame = index as u64 + 2;
        assert_eq!(f.driver.frames().pending_frame(), Some(frame));
        f.now
            .set(f.driver.scheduler().frame_time() + f.driver.scheduler().period());
        f.flip(frame, frame as u32);
    }
    let settled = f.driver.statistics();
    assert_eq!(
        settled.adaptive_healthy_samples,
        K_ADAPTIVE_QUEUE_WINDOW as u64
    );
    assert_eq!(settled.adaptive_downshifts, 1);
    assert_eq!(settled.pending_limit, 1);
    assert_eq!(settled.pending_current, 0);
    assert_eq!(
        settled.unique_completions,
        K_ADAPTIVE_QUEUE_WINDOW as u64 + 1
    );

    let result = f.feedback();
    f.request();
    f.host.drawn_at = Some(f.driver.scheduler().deadline().unwrap() + MILLISECOND);
    f.draw_due();
    let frame = K_ADAPTIVE_QUEUE_WINDOW as u64 + 2;
    f.request();
    assert_eq!(f.driver.scheduler().deadline(), None);
    assert!(result.borrow().is_empty());
    f.now
        .set(f.driver.scheduler().frame_time() + f.driver.scheduler().period());
    f.flip(frame, frame as u32);
    assert_eq!(result.borrow().len(), 1);
    assert!(result.borrow()[0].valid());
    assert!(
        f.driver.scheduler().deadline().is_some(),
        "request survived"
    );

    f.driver.set_secure_scanout(true);
    let locked = f.driver.statistics();
    assert!(!locked.adaptive_queue_enabled);
    assert_eq!(locked.pending_limit, 2);
    assert_eq!(locked.adaptive_upshifts, 1);
    assert_eq!(locked.pending_current, 0);
    f.driver.set_secure_scanout(false);
    assert!(f.driver.statistics().adaptive_queue_enabled);
    assert_eq!(
        f.driver.statistics().pending_limit,
        2,
        "fresh proof required"
    );

    // Reestablish a healthy window after secure withdrawal. An actual
    // matching cookie can carry a bad clock sample: retire feedback and
    // storage, return to the source queue bound, but keep the prior phase.
    for _ in 0..K_ADAPTIVE_QUEUE_WINDOW {
        f.request();
        let due = f.driver.scheduler().deadline().unwrap();
        f.host.drawn_at = Some(due + MILLISECOND);
        f.draw_due();
        let frame = f.driver.frames().pending_frame().unwrap();
        f.now
            .set(f.driver.scheduler().frame_time() + f.driver.scheduler().period());
        f.flip(frame, frame as u32);
    }
    assert_eq!(f.driver.statistics().pending_limit, 1);
    let anchor = f.now.get();
    let period = f.driver.scheduler().period();
    let before = f.driver.statistics();
    let result = f.feedback();
    f.request();
    f.host.drawn_at = Some(f.driver.scheduler().deadline().unwrap() + MILLISECOND);
    f.draw_due();
    let frame = f.driver.frames().pending_frame().unwrap();
    let token = f.driver.token_for_frame(frame).unwrap();
    f.request();
    assert!(f.driver.scheduler().deadline().is_none());
    let aimed = f.driver.scheduler().frame_time() + period;
    f.now.set(aimed);
    // A regressive timestamp cannot reach client feedback or capture. The
    // matching cookie still advances scanout and releases the scheduler.
    let backwards = anchor - 2 * MILLISECOND;
    f.send_with_stamp(token, frame as u32, backwards);
    let invalid = f.driver.statistics();
    assert_eq!(invalid.unique_completions, before.unique_completions + 1);
    assert_eq!(invalid.pending_current, 0);
    assert_eq!(invalid.pending_limit, 2);
    assert_eq!(invalid.adaptive_upshifts, before.adaptive_upshifts + 1);
    assert_eq!(
        invalid.adaptive_healthy_samples,
        before.adaptive_healthy_samples
    );
    assert_eq!(invalid.timed_draws, before.timed_draws + 1);
    assert_eq!(result.borrow().len(), 1);
    assert!(!result.borrow()[0].valid());
    assert_eq!(result.borrow()[0].flags, 0);
    assert_eq!(f.driver.frames().scanout_frame(), Some(frame));
    assert!(f.driver.events.contains(&OutputFrameEvent::ImagePresented {
        frame,
        monotonic_ns: None,
    }));
    assert_eq!(
        f.driver.scheduler().deadline(),
        Some(aimed + period - f.driver.scheduler().draw_budget())
    );

    // A valid newer flip restores phase evidence without another timer
    // or a fake completion. The next invalid zero stamp cannot qualify
    // as a healthy sample either.
    f.host.drawn_at = Some(f.driver.scheduler().deadline().unwrap() + MILLISECOND);
    f.draw_due();
    let frame = f.driver.frames().pending_frame().unwrap();
    let aimed = f.driver.scheduler().frame_time() + period;
    f.now.set(aimed);
    f.flip(frame, frame as u32);
    let valid = f.driver.statistics();
    assert_eq!(
        valid.adaptive_healthy_samples,
        invalid.adaptive_healthy_samples + 1
    );
    f.request();
    f.host.drawn_at = Some(f.driver.scheduler().deadline().unwrap() + MILLISECOND);
    f.draw_due();
    let frame = f.driver.frames().pending_frame().unwrap();
    let token = f.driver.token_for_frame(frame).unwrap();
    let aimed = f.driver.scheduler().frame_time() + period;
    f.now.set(aimed);
    f.send_with_stamp(token, frame as u32, 0);
    f.request();
    assert_eq!(
        f.driver.statistics().unique_completions,
        valid.unique_completions + 1
    );
    assert_eq!(
        f.driver.statistics().adaptive_healthy_samples,
        valid.adaptive_healthy_samples
    );
    assert_eq!(
        f.driver.scheduler().deadline(),
        Some(aimed + period - f.driver.scheduler().draw_budget())
    );

    // The driver's actual unsynchronised-clock detection resets the
    // scheduler before retiring this already accepted frame. Its draw
    // sample is from the old timing epoch and must not hydrate the new
    // budget (the ownership and client-feedback ledger still retire).
    let mut reset = OutputFixture::new(true, false);
    reset.driver.set_adaptive_queue_depth(true);
    reset.enable();
    reset.now.set(10 * MILLISECOND);
    reset.flip(1, 0);
    let old = reset.driver.statistics();
    let result = reset.feedback();
    reset.request();
    reset.host.drawn_at = Some(reset.driver.scheduler().deadline().unwrap() + 8 * MILLISECOND);
    reset.draw_due();
    let frame = reset.driver.frames().pending_frame().unwrap();
    reset
        .now
        .set(reset.driver.scheduler().frame_time() + reset.driver.scheduler().period());
    reset.flip(frame, 0);
    let switched = reset.driver.statistics();
    assert_eq!(reset.driver.pacing_rate(), 60.);
    assert_eq!(switched.unique_completions, old.unique_completions + 1);
    assert_eq!(switched.pending_current, 0);
    assert_eq!(switched.pending_limit, 2);
    assert!(!switched.adaptive_queue_enabled);
    assert_eq!(switched.timed_draws, old.timed_draws);
    assert_eq!(
        reset.driver.scheduler().draw_budget(),
        reset.driver.scheduler().period() / 3
    );
    assert_eq!(result.borrow().len(), 1);
}
#[test]
fn native_cost_shadow_observes_prepared_route() {
    use lawn_compositor::render::output_scheduler::{DrawTimeSource, ShadowCostClass};
    let mut f = OutputFixture::new(true, true);
    f.driver.set_cost_shadow(true);
    f.enable();
    f.now.set(10 * MILLISECOND);
    f.flip(1, 1);
    for _ in 0..13 {
        f.request();
        let due = f.driver.scheduler().deadline().unwrap();
        f.host.drawn_at = Some(due + MILLISECOND);
        f.draw_due();
        let frame = f.driver.frames().pending_frame().unwrap();
        f.now
            .set(f.driver.scheduler().frame_time() + f.driver.scheduler().period());
        f.flip(frame, frame as u32);
    }
    let scheduler = f.driver.scheduler();
    let sample = scheduler.cost_shadow_samples().last().unwrap();
    assert_eq!(sample.class, ShadowCostClass::Composited);
    assert_eq!(sample.source, DrawTimeSource::RendererTimestamp);
    assert_eq!(sample.conditional_budget, Some(10 * MILLISECOND / 3));
    assert_eq!(scheduler.cost_shadow_stats().unwrap().eligible, 13);
    assert_eq!(scheduler.cost_shadow_stats().unwrap().compared, 1);
    // A timestamp alone on a promoted client primary does not qualify as
    // a measured compositor draw, even with a real flip.
    f.host.direct = Some(buffer(XRGB, 0, 1));
    f.request();
    f.host.drawn_at = Some(f.driver.scheduler().deadline().unwrap() + MILLISECOND);
    f.draw_due();
    let frame = f.driver.frames().pending_frame().unwrap();
    f.now
        .set(f.driver.scheduler().frame_time() + f.driver.scheduler().period());
    f.flip(frame, frame as u32);
    assert_eq!(f.driver.statistics().direct_scanout_frames, 1);
    let stats = f.driver.scheduler().cost_shadow_stats().unwrap();
    assert_eq!(stats.eligible, 13);
    assert_eq!(stats.excluded, 1);
    let line = f.driver.stats_line("actual head");
    assert!(
        line.contains("shadow-enabled 1 shadow-eligible 13 shadow-excluded 1 shadow-compared 1")
    );
    assert!(line.contains(":Composited:RendererTimestamp:"));
}

#[test]
fn output_driver_initial_blocking_modeset_has_measured_completion_not_draw_time() {
    let mut f = OutputFixture::new(true, true);
    let results = f.feedback();
    f.enable();
    assert_eq!(f.host.drawn, 1);
    assert!(results.borrow().is_empty());
    assert_eq!(commits(&f.device)[0].1, ALLOW_MODESET | FLIP_EVENT);
    assert!(
        f.driver
            .events
            .contains(&OutputFrameEvent::Drawn { frame: 1 })
    );
    f.now.set(10 * MILLISECOND);
    f.flip(1, 42);
    assert_eq!(results.borrow().len(), 1);
    assert!(results.borrow()[0].valid());
    assert_eq!(results.borrow()[0].nanoseconds, 10_000_000);
    assert!(f.driver.events.contains(&OutputFrameEvent::ImagePresented {
        frame: 1,
        monotonic_ns: Some(10_000_000)
    }));
    assert_eq!(f.driver.scheduler().deadline(), None);
}
#[test]
fn output_driver_callback_only_has_no_draw_or_kms_presentation() {
    let mut f = OutputFixture::new(true, true);
    f.enable();
    f.flip(1, 1);
    // Startup is allowed its existing warm-up draw. The settled output
    // then services a callback without opening another display frame.
    f.request();
    f.draw_due();
    f.flip(2, 2);
    f.driver.take_events();
    let draw_count = f.host.drawn;
    let commit_count = commits(&f.device).len();
    f.host.callbacks_only = true;
    f.request();
    f.draw_due();
    assert_eq!(f.host.callback_dispatches, 1);
    assert_eq!(f.host.drawn, draw_count);
    assert_eq!(commits(&f.device).len(), commit_count);
    assert!(f.driver.take_events().is_empty());
    let stats = f.driver.statistics();
    assert_eq!(stats.frame_plans.callbacks_only, 1);
    assert_eq!(stats.frame_plans.idle, 0);
    f.host.callbacks_only = false;
    f.host.skip = true;
    f.request();
    f.draw_due();
    let idle = f.driver.statistics();
    assert_eq!(idle.frame_plans.idle, 1);
    assert_eq!(idle.frame_plans.present, stats.frame_plans.present);
    assert_eq!(idle.renders, stats.renders);
    assert_eq!(idle.kms_commits, stats.kms_commits);

    // A failed source callback dispatch is distinct from a successfully
    // serviced callback-only plan; the existing present fallback remains.
    f.host.callbacks_only = true;
    f.host.reject_callbacks = true;
    f.request();
    f.draw_due();
    let fallback = f.driver.statistics();
    assert_eq!(fallback.frame_plans.callback_fallback, 1);
    assert_eq!(fallback.frame_plans.callbacks_only, 1);
    assert_eq!(fallback.frame_plans.present, idle.frame_plans.present + 1);
    assert_eq!(fallback.kms_commits, idle.kms_commits + 1);
    f.flip(5, 3);
}

#[test]
fn output_driver_immediate_sdr_commit_failure_retains_unpresented_damage() {
    let mut f = OutputFixture::new(true, true);
    f.enable();
    f.flip(1, 1);
    // Reject both the primary candidate and composition fallback for frame 2.
    f.device
        .real_results
        .borrow_mut()
        .extend([false, false, true]);
    f.request();
    f.draw_due();
    assert!(f.driver.frames().pending_frame().is_none());
    // A renderer can now report no new damage; still retry the owed image.
    f.host.skip = true;
    f.draw_due();
    assert_eq!(f.driver.frames().pending_frame(), Some(3));
    assert!(f.host.color_requests.last().unwrap().2);
    assert_eq!(f.driver.statistics().frame_plans.forced_upgrade, 1);
}

#[test]
fn output_driver_timeout_with_failed_recovery_retains_owners_and_denies_secure_ack() {
    use lawn_compositor::backend::drm::drm_output_frames::RouteProof;
    let mut f = OutputFixture::new(true, true);
    f.enable();
    f.flip(1, 1);
    assert!(f.driver.configured_composited_output());
    f.driver.set_secure_scanout(true);
    f.draw_due();
    assert_eq!(f.driver.frames().pending_frame(), Some(2));
    let token = f.driver.token_for_frame(2).unwrap();
    f.driver.take_events();
    // The token is lost and the subsequent blocking recovery also fails.
    f.device.real_results.borrow_mut().extend([false, true]);
    f.now.set(f.driver.flip_timeout_deadline().unwrap());
    f.driver.on_flip_timeout();
    assert_eq!(f.driver.route_proof(), RouteProof::Unknown);
    assert!(f.driver.enabled());
    assert!(!f.driver.configured_composited_output());
    assert!(!f.driver.last_presented_secure());
    assert_eq!(f.driver.frames().scanout_frame(), Some(1));
    assert_eq!(f.driver.frames().pending_frame(), Some(2));
    assert_eq!(f.driver.token_for_frame(2), Some(token));
    assert!(!f.driver.take_events().iter().any(|e| matches!(
        e,
        OutputFrameEvent::Presented { .. } | OutputFrameEvent::ImagePresented { .. }
    )));
    // Confirmed blocking disable proves darkness, never reasserts old
    // desktop or falsely completes the lost secure presentation.
    f.now.set(f.driver.flip_timeout_deadline().unwrap());
    f.driver.on_flip_timeout();
    assert_eq!(f.driver.route_proof(), RouteProof::ConfirmedDark);
    assert!(!f.driver.configured_composited_output());
    assert_eq!(f.driver.frames().scanout_frame(), None);
    assert_eq!(f.driver.frames().pending_frame(), None);
    assert!(f.driver.token_for_frame(2).is_none());
    assert!(f.driver.last_presented_secure()); // positively dark, not presented
    let recovery = commits(&f.device).last().unwrap().clone();
    assert_eq!(recovery.2, 0); // blocking disable, not synthetic page flip
    assert_eq!(prop(&recovery.0, CRTC, ACTIVE), Some(0));
    assert_eq!(prop(&recovery.0, PRIMARY, 1), Some(0));
    assert!(!f.driver.take_events().iter().any(|e| matches!(
        e,
        OutputFrameEvent::Presented { .. } | OutputFrameEvent::ImagePresented { .. }
    )));
    f.send(token, 7); // unknown/retired cookie cannot manufacture presentation
    assert_eq!(f.driver.route_proof(), RouteProof::ConfirmedDark);
    f.draw_due();
    assert_eq!(f.driver.route_proof(), RouteProof::Configured);
    // A successful blocking modeset proves the secure image is active.
    // It must not fabricate a timed page-flip presentation notification.
    assert!(f.driver.last_presented_secure());
    assert!(!f.driver.take_events().iter().any(|e| matches!(
        e,
        OutputFrameEvent::Presented { .. } | OutputFrameEvent::ImagePresented { .. }
    )));
    let fresh = commits(&f.device).last().unwrap().clone();
    assert_eq!(fresh.1, ALLOW_MODESET | FLIP_EVENT);
    assert_eq!(prop(&fresh.0, CRTC, ACTIVE), Some(1));
    f.flip(3, 8);
    assert!(f.driver.last_presented_secure());
}

#[test]
fn output_driver_queues_second_flip_and_commits_it_before_reporting_previous() {
    let mut f = OutputFixture::new(false, true);
    f.enable();
    f.flip(1, 1);
    f.request();
    f.draw_due();
    assert_eq!(f.driver.frames().pending_frame(), Some(2));
    f.request();
    f.draw_due();
    assert_eq!(f.driver.frames().queued_frame(), Some(3));
    assert_eq!(commits(&f.device).len(), 2);
    f.flip(2, 2);
    assert_eq!(commits(&f.device).len(), 3);
    assert_eq!(f.driver.frames().pending_frame(), Some(3));
    assert_eq!(f.driver.frames().queued_frame(), None);
    assert!(
        f.driver
            .events
            .iter()
            .any(|e| matches!(e, OutputFrameEvent::Presented { frame: 2, .. }))
    );
    f.flip(3, 3);
    assert_eq!(f.driver.frames().scanout_frame(), Some(3));
}
#[test]
fn output_statistics_distinguish_accepted_queue_kms_and_unique_events() {
    // Without a monotonic vblank, the scheduler can accept a queued frame.
    let mut f = OutputFixture::new(false, true);
    f.enable();
    let initial = f.driver.statistics();
    assert_eq!(initial.kms_commits, 1);
    assert_eq!(initial.normal_commits, 0);
    assert_eq!(initial.unique_completions, 0);
    f.now.set(10 * MILLISECOND);
    f.flip(1, 1);
    // A rejected plane TEST_ONLY is counted, but the composited fallback
    // is the actual successful frame commit.
    f.host.direct = Some(buffer(XRGB, 0, 1));
    f.device.test_results.borrow_mut().push_back(false);
    f.request();
    f.draw_due();
    let pending = f.driver.statistics();
    assert_eq!(pending.plane_test_failures, 1);
    assert_eq!(pending.direct_scanout_frames, 0);
    assert_eq!(pending.kms_commits, 2);
    assert_eq!(pending.normal_commits, 1);
    let token2 = f.driver.token_for_frame(2).unwrap();
    // A direct plan accepted into the queue has not yet reached KMS.
    f.request();
    f.draw_due();
    assert_eq!(f.driver.frames().queued_frame(), Some(3));
    let queued = f.driver.statistics();
    assert_eq!(queued.direct_scanout_frames, 1);
    assert_eq!(queued.kms_commits, 2);
    assert_eq!(queued.normal_commits, 1);
    assert_eq!(queued.unique_completions, 1);
    assert_eq!(queued.queued_accepted, 1);
    assert_eq!(queued.pending_current, 2);
    assert_eq!(queued.pending_limit, 2);
    assert_eq!(queued.pending_high_water, 2);
    f.flip(2, 2);
    let submitted = f.driver.statistics();
    assert_eq!(submitted.kms_commits, 3);
    assert_eq!(submitted.normal_commits, 2);
    assert_eq!(submitted.unique_completions, 2);
    f.send(token2, 999); // duplicate/retired token, not a completion
    assert_eq!(f.driver.statistics().unique_completions, 2);
    f.flip(3, 3);
    let presented = f.driver.statistics();
    assert_eq!(presented.unique_completions, 3);
    assert_eq!(presented.last_kernel_sequence, 3);
    assert_eq!(
        presented.last_kernel_time_ms,
        (f.now.get() / MILLISECOND) as u32
    );
    // A fresh native import failure increments once, not merely because
    // unsupported or cached candidates existed.
    f.host.direct = Some(buffer(XRGB, 0, 1));
    f.device.handles.borrow_mut().push_front(None);
    f.request();
    f.draw_due();
    let failed_import = f.driver.statistics();
    assert_eq!(failed_import.scanout_import_failures, 1);
    assert_eq!(failed_import.direct_scanout_frames, 1);
    assert!(failed_import.process_cpu_ns >= 0);
    assert!(failed_import.duration_ns >= 10 * MILLISECOND);
    let line = f.driver.stats_line("actual head");
    println!("{line}");
    assert!(
        line.split_whitespace()
            .skip_while(|part| *part != "process-CPU-ms")
            .nth(1)
            .unwrap()
            .parse::<u64>()
            .is_ok()
    );
    assert!(line.starts_with(r#"Output scheduling "actual head" duration-ms "#));
    assert!(line.contains(
        "direct-scanout-frames 1 overlay-frames 0 plane-test-failures 1 scanout-import-failures 1"
    ));
    assert!(line.contains("last-kernel-sequence 3"));
    assert!(line.contains("queued-accepted 1"));
    assert!(line.contains("pending-limit 2 pending-high-water 2"));
    assert!(line.contains("plan-scene-damage "));
    assert!(line.ends_with(" damage-clips-accepted 0"));
}
#[test]
fn output_driver_refused_queued_commit_retries_without_new_scene_damage() {
    let mut f = OutputFixture::new(false, true);
    f.device
        .real_results
        .borrow_mut()
        .extend([true, true, false, true]);
    f.enable();
    f.flip(1, 1);
    f.request();
    f.draw_due();
    f.request();
    f.draw_due();
    assert_eq!(f.driver.frames().queued_frame(), Some(3));
    f.flip(2, 2);
    assert!(
        f.driver
            .events
            .contains(&OutputFrameEvent::Discarded { frame: 3 })
    );
    assert_eq!(f.driver.scheduler().stats().failures, 1);
    assert_eq!(f.driver.frames().queued_frame(), None);
    f.draw_due();
    assert_eq!(f.driver.frames().pending_frame(), Some(4));
    assert_eq!(f.host.attempts.last().unwrap().0, 4);
}
#[test]
fn output_driver_lost_event_timeout_abandons_feedback_and_releases_later_frames() {
    let mut f = OutputFixture::new(true, true);
    let results = f.feedback();
    f.enable();
    let stale = f.driver.token_for_frame(1).unwrap();
    f.request();
    // Time alone or a wrong event cannot present the committed content.
    f.now.set(100 * MILLISECOND);
    f.send(stale + 1000, 2);
    assert!(results.borrow().is_empty());
    f.driver.on_flip_timeout();
    assert!(results.borrow().is_empty());
    f.now.set(NS_SECOND);
    f.driver.on_flip_timeout();
    assert_eq!(results.borrow().len(), 1);
    assert!(!results.borrow()[0].valid());
    assert!(f.driver.token_for_frame(1).is_none());
    f.send(stale, 3);
    assert_eq!(results.borrow().len(), 1);
    assert!(f.driver.scheduler().deadline().is_some());
}
#[test]
fn output_driver_resume_retains_pending_and_old_token_independent() {
    let mut f = OutputFixture::new(false, true);
    f.enable();
    f.flip(1, 1);
    f.request();
    f.draw_due();
    let old = f.driver.token_for_frame(2).unwrap();
    assert_eq!(f.driver.frames().pending_frame(), Some(2));
    f.session_active.set(false);
    f.driver.disable(); // inactive session still owns both frames
    assert_eq!(f.driver.frames().pending_frame(), Some(2));
    let before = f.host.drawn;
    f.session_active.set(true);
    f.enable(); // no third buffer is required
    assert_eq!(f.host.drawn, before);
    let fresh = f.driver.token_for_frame(3).unwrap();
    assert_ne!(old, fresh);
    assert!(f.driver.token_for_frame(2).is_none());
    f.send(fresh, 3);
    f.send(old, 2);
    assert_eq!(f.driver.frames().scanout_frame(), Some(2)); // retained storage
    assert!(
        f.driver
            .events
            .iter()
            .any(|e| matches!(e, OutputFrameEvent::Presented { frame: 3, .. }))
    );
    assert!(
        !f.driver
            .events
            .iter()
            .any(|e| matches!(e, OutputFrameEvent::Presented { frame: 2, .. }))
    );
}
#[test]
fn output_driver_rejected_promotion_retries_once_without_repreparation_and_wire_flags() {
    let mut f = OutputFixture::new(true, true);
    f.device.real_results.borrow_mut().extend([false, true]);
    f.host.direct = Some(buffer(XRGB, 0, 1));
    let result = f.feedback();
    f.enable();
    assert_eq!(
        f.host.attempts,
        vec![(1, true, false, false), (1, false, true, true)]
    );
    assert_eq!(f.host.submit_count, 1);
    assert!(result.borrow().is_empty());
    f.now.set(10 * MILLISECOND);
    f.flip(1, 1);
    assert_eq!(result.borrow().len(), 1);
    assert_eq!(result.borrow()[0].flags & PresentationResult::ZERO_COPY, 0);
}
#[test]
fn output_driver_skip_and_compositor_change_only_report_drawn_frames() {
    let mut f = OutputFixture::new(false, true);
    f.enable();
    f.flip(1, 1);
    f.request();
    f.draw_due();
    f.flip(2, 2); // clears startup force flag
    f.host.skip = true;
    let before = f.host.drawn;
    f.driver.note_compositor_change();
    f.request();
    f.draw_due();
    assert_eq!(f.host.drawn, before);
    assert_eq!(f.driver.scheduler().stats().skips, 1);
    assert!(
        !f.driver
            .events
            .contains(&OutputFrameEvent::CompositorFrameDrawn)
    );
    f.host.skip = false;
    f.driver.note_compositor_change();
    f.request();
    f.draw_due();
    assert!(
        f.driver
            .events
            .contains(&OutputFrameEvent::CompositorFrameDrawn)
    );
}
#[test]
fn output_driver_no_vblank_switches_only_on_original_capability() {
    for marks in [false, true] {
        let mut f = OutputFixture::new(true, marks);
        let first = f.feedback();
        f.enable();
        f.now.set(10 * MILLISECOND);
        f.flip(1, 0);
        let result = first.borrow();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].valid(), marks);
        assert_eq!(
            result[0].flags,
            if marks {
                PresentationResult::HW_CLOCK
                    | PresentationResult::HW_COMPLETION
                    | PresentationResult::VSYNC
            } else {
                0
            }
        );
        assert_eq!(f.driver.frames().scanout_frame(), Some(1));
        assert!(f.driver.events.contains(&OutputFrameEvent::ImagePresented {
            frame: 1,
            monotonic_ns: marks.then_some(10_000_000),
        }));
        assert_eq!(f.driver.pacing_rate(), 100.);
        let second = f.feedback();
        f.request();
        f.draw_due();
        f.now
            .set(f.driver.scheduler().frame_time() + 10 * MILLISECOND);
        f.flip(2, 0);
        assert_eq!(second.borrow().len(), 1);
        assert_eq!(second.borrow()[0].valid(), marks);
        assert_eq!(f.driver.frames().scanout_frame(), Some(2));
        assert_eq!(f.driver.pacing_rate(), if marks { 100. } else { 60. });
    }
}

#[test]
fn output_driver_vblank_sequence_zero_requires_measured_wrap() {
    for (previous, future, wraps) in [
        (u32::MAX - 1, false, true),
        (u32::MAX - 1, true, false),
        (37, false, false),
    ] {
        let mut f = OutputFixture::new(true, false);
        let before = f.feedback();
        f.enable();
        f.now.set(10 * MILLISECOND);
        let token = f.driver.token_for_frame(1).unwrap();
        f.send_with_stamp(token, previous, (10 + i64::from(future)) * MILLISECOND);
        assert_eq!(before.borrow()[0].valid(), !future);
        let after = f.feedback();
        f.request();
        f.draw_due();
        f.now
            .set(f.driver.scheduler().frame_time() + 20 * MILLISECOND);
        f.flip(2, 0);
        let result = after.borrow();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].valid(), wraps);
        if wraps {
            assert_eq!(result[0].sequence, u64::from(u32::MAX) + 1);
        }
        assert_eq!(f.driver.frames().scanout_frame(), Some(2));
        assert!(f.driver.events.contains(&OutputFrameEvent::ImagePresented {
            frame: 2,
            monotonic_ns: wraps.then_some(f.now.get() as u64),
        }));
        assert_eq!(f.driver.pacing_rate(), 100.);
    }
}

#[test]
fn output_driver_disable_discards_queued_and_keeps_scanout_if_session_inactive() {
    let mut f = OutputFixture::new(false, true);
    f.enable();
    f.flip(1, 1);
    f.request();
    f.draw_due();
    f.request();
    f.draw_due();
    assert_eq!(f.driver.frames().queued_frame(), Some(3));
    f.session_active.set(false);
    f.driver.disable();
    assert_eq!(f.driver.frames().queued_frame(), None);
    assert_eq!(f.driver.frames().pending_frame(), Some(2));
    assert!(
        f.driver
            .events
            .contains(&OutputFrameEvent::Discarded { frame: 3 })
    );
    // Losing the session does not prove that the KMS route is dark.
    assert!(!f.driver.last_presented_secure());
}

use lawn_compositor::backend::drm::drm_output_runtime::{DrmOutputRuntime, WeakDrmOutputRuntime};
use lawn_compositor::render::output_scheduler::monotonic_now;
struct NativeRuntimeFixture {
    main: MainLoop,
    writer: UnixDatagram,
    runtime: DrmOutputRuntime,
    device: Rc<FakeDevice>,
    _source: Rc<DrmPageFlipSource>,
}
impl NativeRuntimeFixture {
    fn new(host: impl OutputDrawHost + 'static) -> Self {
        Self::new_with(
            MainLoop::new().unwrap(),
            commit_config(),
            move |driver, loop_| (DrmOutputRuntime::new(driver, host, loop_), ()),
        )
        .0
    }
    fn new_with<T>(
        main: MainLoop,
        config: ScanoutConfig,
        build: impl FnOnce(
            DrmOutputFrames,
            Rc<lawn_toolkit::base::event_loop::EventLoop>,
        ) -> (DrmOutputRuntime, T),
    ) -> (Self, T) {
        Self::new_with_monotonic(main, config, true, build)
    }
    fn new_with_monotonic<T>(
        main: MainLoop,
        config: ScanoutConfig,
        monotonic: bool,
        build: impl FnOnce(
            DrmOutputFrames,
            Rc<lawn_toolkit::base::event_loop::EventLoop>,
        ) -> (DrmOutputRuntime, T),
    ) -> (Self, T) {
        Self::new_with_clock_marks(main, config, monotonic, true, build)
    }
    fn new_with_clock_marks<T>(
        main: MainLoop,
        config: ScanoutConfig,
        monotonic: bool,
        marks: bool,
        build: impl FnOnce(
            DrmOutputFrames,
            Rc<lawn_toolkit::base::event_loop::EventLoop>,
        ) -> (DrmOutputRuntime, T),
    ) -> (Self, T) {
        let device = FakeDevice::new(vec![Some(7), Some(8), Some(9)]);
        let controller =
            ScanoutController::new(DrmFramebufferImporter::new(device.clone()), config);
        let (reader, writer) = UnixDatagram::pair().unwrap();
        reader.set_nonblocking(true).unwrap();
        let source =
            Rc::new(DrmPageFlipSource::new(main.event_loop().clone(), Rc::new(reader)).unwrap());
        let driver = DrmOutputFrames::new(
            controller,
            source.clone(),
            77,
            100.,
            monotonic_now,
            monotonic,
            marks,
            || true,
        );
        let (runtime, bound) = build(driver, main.event_loop().clone());
        (
            Self {
                main,
                writer,
                runtime,
                device,
                _source: source,
            },
            bound,
        )
    }
    fn flip_record(token: u64, sequence: u32) -> Vec<u8> {
        Self::flip_record_at(token, sequence, monotonic_now())
    }
    fn flip_record_at(token: u64, sequence: u32, now: i64) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend(drm_ffi::DRM_EVENT_FLIP_COMPLETE.to_ne_bytes());
        bytes.extend(32u32.to_ne_bytes());
        bytes.extend(token.to_ne_bytes());
        for value in [
            (now / NS_SECOND) as u32,
            ((now % NS_SECOND) / 1000) as u32,
            sequence,
            CRTC,
        ] {
            bytes.extend(value.to_ne_bytes());
        }
        bytes
    }
    fn queue_raw_flip(&self, token: u64, sequence: u32) {
        self.writer
            .send(&Self::flip_record(token, sequence))
            .unwrap();
    }
    fn raw_flip(&self, token: u64, sequence: u32) {
        self.queue_raw_flip(token, sequence);
        self.main.event_loop().dispatch().unwrap();
    }
    fn flip(&self, frame: u64, sequence: u32) {
        let token = self
            .runtime
            .inspect(|d| d.token_for_frame(frame).unwrap())
            .unwrap();
        self.raw_flip(token, sequence);
    }
    fn drive_to_commit(&self, target: usize) {
        for _ in 0..100 {
            if commits(&self.device).len() >= target {
                return;
            }
            if self.runtime.wakeup_armed().is_none() && self.runtime.timeout_armed().is_none() {
                // A source repaint hint can be waiting for its posted
                // viewport demand check, rather than already arming a
                // frame clock while the hierarchy was borrowed.
                self.main.event_loop().dispatch().unwrap();
                if commits(&self.device).len() >= target {
                    return;
                }
            }
            assert!(
                self.runtime.wakeup_armed().is_some() || self.runtime.timeout_armed().is_some()
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
            self.main.event_loop().dispatch().unwrap();
        }
        panic!("native wakeup did not commit");
    }
}
#[test]
fn native_vrr_opt_in_drains_old_cookies_and_keeps_fixed_sibling_on_rejection() {
    use lawn_compositor::{
        backend::drm::{drm_properties::Property, frame_plan::FramePlan},
        render::refresh_mode::RefreshMode,
    };
    const VRR: u32 = 333;
    struct WitnessHost {
        inner: DrawHost,
        next: Rc<RefCell<Option<Rc<PresentationContent>>>>,
        demand: Rc<Cell<bool>>,
    }
    impl OutputDrawHost for WitnessHost {
        fn plan_frame(&mut self, time: i64) -> FramePlan {
            if self.demand.get() {
                self.inner.plan_frame(time)
            } else {
                FramePlan::Idle
            }
        }
        fn render_attempt(
            &mut self,
            req: DrawRequest,
            prepared: &mut bool,
            controller: &mut ScanoutController,
        ) -> Option<PreparedFrame> {
            if !*prepared {
                self.inner.next_presentation = self.next.borrow_mut().take();
            }
            self.inner.render_attempt(req, prepared, controller)
        }
    }
    let new_head = |sequence| {
        let mut config = commit_config();
        config.crtc_properties.insert_property(
            "VRR_ENABLED",
            Property {
                id: VRR,
                value: 1,
                flags: drm_ffi::DRM_MODE_PROP_RANGE,
                range: Some((0, 1)),
                ..Default::default()
            },
        );
        config.connector_properties.insert_property(
            "vrr_capable",
            Property {
                id: 334,
                value: 1,
                flags: drm_ffi::DRM_MODE_PROP_RANGE | drm_ffi::DRM_MODE_PROP_IMMUTABLE,
                range: Some((0, 1)),
                ..Default::default()
            },
        );
        let next = Rc::new(RefCell::new(None));
        let demand = Rc::new(Cell::new(true));
        let host = WitnessHost {
            inner: DrawHost::default(),
            next: next.clone(),
            demand: demand.clone(),
        };
        let (f, ()) = NativeRuntimeFixture::new_with_clock_marks(
            MainLoop::new().unwrap(),
            config,
            true,
            false,
            |driver, loop_| (DrmOutputRuntime::new(driver, host, loop_), ()),
        );
        f.runtime.set_vrr_session_allowed(true);
        f.runtime.set_vrr_topology_allowed(true);
        f.runtime.set_vrr_mapping_allowed(true);
        assert!(f.runtime.enable().unwrap());
        assert_eq!(prop(&commits(&f.device)[0].0, CRTC, VRR), Some(0));
        f.raw_flip(commits(&f.device)[0].2, sequence);
        (f, next, demand)
    };
    let track = |slot: &Rc<RefCell<Option<Rc<PresentationContent>>>>| {
        let result = Rc::new(RefCell::new(Vec::<PresentationResult>::new()));
        let content = Rc::new(PresentationContent::default());
        content.add({
            let result = result.clone();
            move |value| result.borrow_mut().push(value.clone())
        });
        *slot.borrow_mut() = Some(content);
        result
    };
    let mode = |fixture: &NativeRuntimeFixture| {
        fixture
            .runtime
            .inspect(|d| d.accepted_refresh_mode())
            .unwrap()
    };
    let (variable, next, _) = new_head(1);
    let (fixed, _, fixed_demand) = new_head(1);
    let (unknown, _, _) = new_head(0);
    unknown.runtime.set_vrr_requested(true);
    unknown.main.event_loop().dispatch().unwrap();
    assert_eq!(mode(&unknown), Some(RefreshMode::Fixed));
    assert_eq!(commits(&unknown.device).len(), 1);
    // Its earlier invalid zero-sequence cookie cannot become new clock
    // evidence if a later stale duplicate has a positive number.
    unknown.raw_flip(commits(&unknown.device)[0].2, 99);
    assert_eq!(commits(&unknown.device).len(), 1);
    assert!(
        tests(&unknown.device)
            .iter()
            .all(|t| prop(t, CRTC, VRR) != Some(1))
    );
    assert_eq!(mode(&variable), Some(RefreshMode::Fixed));
    assert_eq!(mode(&fixed), Some(RefreshMode::Fixed));

    let old_feedback = track(&next);
    variable.runtime.schedule_frame(Reason::Scene, false);
    variable.drive_to_commit(2);
    let old = commits(&variable.device)[1].2;
    assert_eq!(prop(&commits(&variable.device)[1].0, CRTC, VRR), None);
    // Selecting an output while an actual old fixed cookie is outstanding
    // must drain that frame, not discard it or retime its Wayland feedback.
    variable.runtime.set_vrr_requested(true);
    variable.main.event_loop().dispatch().unwrap();
    assert_eq!(commits(&variable.device).len(), 2);
    assert_eq!(mode(&variable), Some(RefreshMode::Fixed));
    assert_eq!(
        variable
            .runtime
            .inspect(|d| d.scheduler().max_pending_frames())
            .unwrap(),
        1
    );
    let variable_feedback = track(&next);
    variable.raw_flip(old, 2);
    assert_eq!(old_feedback.borrow().len(), 1);
    assert_eq!(old_feedback.borrow()[0].refresh, 10_000_000);
    variable.drive_to_commit(3);
    let active = commits(&variable.device)[2].clone();
    assert_eq!(
        prop(&tests(&variable.device).last().unwrap(), CRTC, VRR),
        Some(1)
    );
    assert_eq!(prop(&active.0, CRTC, VRR), Some(1));
    assert_eq!(active.1, ALLOW_MODESET | FLIP_EVENT);
    assert_ne!(active.2, 0);
    assert_eq!(mode(&variable), Some(RefreshMode::Variable));
    assert_eq!(mode(&fixed), Some(RefreshMode::Fixed));
    assert_eq!(commits(&fixed.device).len(), 1);
    assert_eq!(
        variable
            .runtime
            .inspect(|d| d.scheduler().max_pending_frames())
            .unwrap(),
        1
    );
    assert!(variable_feedback.borrow().is_empty());

    // Reassign the established topology with a still-outstanding accepted
    // variable cookie. Session/secure withdrawal must close issue now,
    // but the old token can still retire its storage without lending a
    // timestamp to the new topology.
    variable.runtime.set_vrr_topology_allowed(false);
    assert_eq!(mode(&variable), None);
    assert_eq!(commits(&variable.device).len(), 3);
    variable.runtime.set_vrr_session_allowed(false);
    variable.runtime.set_vrr_topology_allowed(true);
    variable.runtime.set_secure_scanout(true);
    let secure_feedback = track(&next);
    assert_eq!(commits(&variable.device).len(), 3);
    variable.raw_flip(active.2, 3);
    assert_eq!(variable_feedback.borrow().len(), 1);
    assert!(!variable_feedback.borrow()[0].valid());
    variable.drive_to_commit(4);
    let secure = commits(&variable.device)[3].clone();
    assert_eq!(prop(&secure.0, CRTC, VRR), Some(0));
    assert_eq!(secure.1, ALLOW_MODESET | FLIP_EVENT);
    assert_eq!(mode(&variable), Some(RefreshMode::Fixed));
    variable.raw_flip(secure.2, 4);
    assert_eq!(secure_feedback.borrow().len(), 1);
    assert_eq!(secure_feedback.borrow()[0].refresh, 10_000_000);
    assert!(variable.runtime.last_presented_secure());

    // A different exact route can reject the optional TEST_ONLY or actual
    // commit without disrupting fixed display or retrying every frame.
    fixed.device.test_results.borrow_mut().push_back(false);
    fixed.runtime.set_vrr_requested(true);
    fixed.drive_to_commit(2);
    assert_eq!(
        prop(&tests(&fixed.device).last().unwrap(), CRTC, VRR),
        Some(1)
    );
    assert_eq!(prop(&commits(&fixed.device)[1].0, CRTC, VRR), Some(0));
    assert_eq!(mode(&fixed), Some(RefreshMode::Fixed));
    fixed.raw_flip(commits(&fixed.device)[1].2, 2);
    let tested = tests(&fixed.device).len();
    fixed.runtime.schedule_frame(Reason::Scene, false);
    fixed.drive_to_commit(3);
    assert_eq!(tests(&fixed.device).len(), tested);
    assert_eq!(prop(&commits(&fixed.device)[2].0, CRTC, VRR), None);
    fixed.raw_flip(commits(&fixed.device)[2].2, 3);
    // A fresh explicit request is allowed to try again. Successful TEST_ONLY
    // followed by a real rejected property1 must use the same prepared
    // source cookie for the actual fixed modeset; no fabricated completion.
    fixed.runtime.set_vrr_requested(false);
    fixed.device.real_results.borrow_mut().push_back(false);
    fixed.runtime.set_vrr_requested(true);
    fixed.drive_to_commit(5);
    let records = commits(&fixed.device);
    assert_eq!(prop(&records[3].0, CRTC, VRR), Some(1));
    assert_eq!(prop(&records[4].0, CRTC, VRR), Some(0));
    assert_eq!(records[3].2, records[4].2);
    assert_eq!(mode(&fixed), Some(RefreshMode::Fixed));
    fixed.raw_flip(records[4].2, 4);
    assert_eq!(mode(&variable), Some(RefreshMode::Fixed));
    assert_eq!(commits(&variable.device).len(), 4);

    // Withdraw the exact topology inside a successful variable TEST_ONLY.
    // This is pure optional demand on an otherwise idle output: neither
    // the tested property1 nor a same-prepared property0 fallback is valid
    // on the revoked route, and there must be no retry-forced frame.
    fixed_demand.set(false);
    let tested = tests(&fixed.device).len();
    let runtime = fixed.runtime.clone();
    *fixed.device.test_hook.borrow_mut() = Some(Box::new(move || {
        runtime.set_vrr_topology_allowed(false);
    }));
    fixed.runtime.set_vrr_requested(false);
    fixed.runtime.set_vrr_requested(true);
    readiness_until(&fixed, || tests(&fixed.device).len() > tested);
    assert_eq!(tests(&fixed.device).len(), tested + 1);
    assert_eq!(
        prop(&tests(&fixed.device).last().unwrap(), CRTC, VRR),
        Some(1)
    );
    assert_eq!(mode(&fixed), None);
    assert_eq!(commits(&fixed.device).len(), 5);
    assert_eq!(fixed.runtime.wakeup_armed(), None);
    assert_eq!(fixed.runtime.timeout_armed(), None);
}

#[test]
fn native_variable_callback_only_demand_is_paced_without_extra_gpu_or_kms_work() {
    use lawn_compositor::{
        backend::drm::{
            drm_properties::Property,
            frame_plan::{FrameDemand, FramePlan},
        },
        render::refresh_mode::RefreshMode,
    };
    struct CallbackHost {
        inner: DrawHost,
        demand: Rc<Cell<FrameDemand>>,
        plans: Rc<Cell<usize>>,
        callbacks: Rc<RefCell<Vec<i64>>>,
    }
    impl OutputDrawHost for CallbackHost {
        fn plan_frame(&mut self, _: i64) -> FramePlan {
            self.plans.set(self.plans.get() + 1);
            self.demand.get().plan(false)
        }
        fn pending_frame_demand(&self) -> Option<FrameDemand> {
            Some(self.demand.get())
        }
        fn dispatch_callbacks_only(&mut self, _: i64) -> bool {
            self.callbacks.borrow_mut().push(monotonic_now());
            true
        }
        fn render_attempt(
            &mut self,
            request: DrawRequest,
            prepared: &mut bool,
            controller: &mut ScanoutController,
        ) -> Option<PreparedFrame> {
            self.inner.render_attempt(request, prepared, controller)
        }
    }
    let mut config = commit_config();
    config.crtc_properties.insert_property(
        "VRR_ENABLED",
        Property {
            id: 333,
            value: 0,
            flags: drm_ffi::DRM_MODE_PROP_RANGE,
            range: Some((0, 1)),
            ..Default::default()
        },
    );
    config.connector_properties.insert_property(
        "vrr_capable",
        Property {
            id: 334,
            value: 1,
            flags: drm_ffi::DRM_MODE_PROP_RANGE | drm_ffi::DRM_MODE_PROP_IMMUTABLE,
            range: Some((0, 1)),
            ..Default::default()
        },
    );
    let demand = Rc::new(Cell::new(FrameDemand {
        scene_damage: true,
        ..Default::default()
    }));
    let plans = Rc::new(Cell::new(0));
    let callbacks = Rc::new(RefCell::new(Vec::new()));
    let host = CallbackHost {
        inner: DrawHost::default(),
        demand: demand.clone(),
        plans: plans.clone(),
        callbacks: callbacks.clone(),
    };
    let (f, ()) = NativeRuntimeFixture::new_with_clock_marks(
        MainLoop::new().unwrap(),
        config,
        true,
        false,
        |driver, loop_| (DrmOutputRuntime::new(driver, host, loop_), ()),
    );
    f.runtime.set_vrr_session_allowed(true);
    f.runtime.set_vrr_topology_allowed(true);
    f.runtime.set_vrr_mapping_allowed(true);
    assert!(f.runtime.enable().unwrap());
    f.raw_flip(commits(&f.device)[0].2, 1);
    f.runtime.set_vrr_requested(true);
    f.drive_to_commit(2);
    assert_eq!(
        f.runtime.inspect(|d| d.accepted_refresh_mode()).unwrap(),
        Some(RefreshMode::Variable)
    );
    f.raw_flip(commits(&f.device)[1].2, 2);
    let period = f.runtime.inspect(|d| d.scheduler().period()).unwrap();
    let before = f.runtime.inspect(|d| d.statistics()).unwrap();
    let planned = plans.get();
    let committed = commits(&f.device).len();
    demand.set(FrameDemand {
        callbacks: true,
        ..Default::default()
    });
    for delivered in 1..=4 {
        f.runtime.schedule_demand_check(Reason::Surface, false);
        readiness_until(&f, || callbacks.borrow().len() == delivered);
    }
    let timestamps = callbacks.borrow();
    assert!(
        timestamps
            .windows(2)
            .all(|pair| pair[1] - pair[0] >= period)
    );
    // The known callback-only hint can wait without an extra early frame
    // tick, and no KMS page flip has been presented in the meantime.
    assert_eq!(plans.get(), planned + 4);
    let after = f.runtime.inspect(|d| d.statistics()).unwrap();
    assert_eq!(
        after.frame_plans.callbacks_only,
        before.frame_plans.callbacks_only + 4
    );
    assert_eq!(after.renders, before.renders);
    assert_eq!(after.kms_commits, before.kms_commits);
    assert_eq!(after.unique_completions, before.unique_completions);
    assert_eq!(commits(&f.device).len(), committed);
    assert_eq!(f.runtime.wakeup_armed(), None);
    assert_eq!(f.runtime.timeout_armed(), None);
}

#[test]
fn native_pacing_requires_current_refresh_authority_at_exact_flip_retirement() {
    use lawn_compositor::{
        backend::drm::drm_properties::Property, render::refresh_mode::RefreshMode,
    };
    const VRR: u32 = 333;
    let mut config = commit_config();
    let control = Property {
        id: VRR,
        value: 1,
        flags: drm_ffi::DRM_MODE_PROP_RANGE,
        range: Some((0, 1)),
        ..Default::default()
    };
    config
        .crtc_properties
        .insert_property("VRR_ENABLED", control.clone());

    // A fixed, still-owned route establishes actual positive timing.
    let mut f = OutputFixture::with_config(true, true, None, config.clone());
    f.driver.set_adaptive_queue_depth(true);
    f.enable();
    f.now.set(3 * MILLISECOND);
    f.flip(1, 1);
    let period = f.driver.scheduler().period();
    f.request();
    let due = f.driver.scheduler().deadline().unwrap();
    assert_eq!(
        due,
        3 * MILLISECOND + 2 * period - f.driver.scheduler().draw_budget()
    );
    let before = f.driver.statistics();
    let raw_feedback = f.feedback();
    let weak = Rc::new(RefCell::new(None::<WeakDrmOutputRuntime>));
    f.host.next_presentation.as_ref().unwrap().add({
        let weak = weak.clone();
        move |result| {
            // Invalidate the exact binding synchronously in real client
            // feedback, after the initial native clock proof check.
            if result.presented
                && let Some(runtime) = weak
                    .borrow()
                    .as_ref()
                    .and_then(WeakDrmOutputRuntime::upgrade)
            {
                runtime.set_vrr_topology_allowed(false);
            }
        }
    });
    f.driver.note_compositor_change();
    f.host.drawn_at = Some(due + 8 * MILLISECOND);
    f.draw_due();
    let frame = f.driver.frames().pending_frame().unwrap();
    let cookie = f.driver.token_for_frame(frame).unwrap();
    let stamp = f.driver.scheduler().aimed_presentation_time().unwrap() + 6 * MILLISECOND;
    let stamp = stamp - stamp.rem_euclid(1000);
    let OutputFixture {
        main,
        writer,
        driver,
        host,
        now,
        device,
        ..
    } = f;
    let runtime = DrmOutputRuntime::new(driver, host, main.event_loop().clone());
    runtime.set_vrr_topology_allowed(true);
    *weak.borrow_mut() = Some(runtime.downgrade());
    assert_eq!(
        runtime.inspect(|d| d.accepted_refresh_mode()).unwrap(),
        Some(RefreshMode::Fixed)
    );

    let events = Rc::new(RefCell::new(Vec::new()));
    let _sub = runtime.events().connect({
        let events = events.clone();
        move |event| events.borrow_mut().push(event)
    });
    now.set(stamp);
    writer
        .send(&NativeRuntimeFixture::flip_record_at(cookie, 2, stamp))
        .unwrap();
    main.event_loop().dispatch().unwrap();
    // The already accepted fixture cookie captured no runtime-ready
    // callback before its owner moved into DrmOutputRuntime. Service
    // the real queued wire event before inspecting the completed state.
    runtime.update(|_| {}).unwrap();
    let after = runtime
        .inspect(|d| {
            assert_eq!(d.accepted_refresh_mode(), None);
            assert_eq!(d.scheduler().aimed_presentation_time(), None);
            assert_eq!(d.scheduler().draw_budget(), period / 3);
            assert_eq!(d.scheduler().slowest_draw_time(), 0);
            d.statistics()
        })
        .unwrap();
    assert_eq!(after.unique_completions, before.unique_completions + 1);
    assert_eq!(after.pending_current, 0);
    assert_eq!(after.pending_limit, 2);
    assert_eq!(after.timed_draws, before.timed_draws);
    assert_eq!(
        after.adaptive_healthy_samples,
        before.adaptive_healthy_samples
    );
    assert_eq!(commits(&device).len(), 2);
    assert_eq!(raw_feedback.borrow().len(), 1);
    assert_eq!(raw_feedback.borrow()[0].refresh, period as u32);
    assert_eq!(
        raw_feedback.borrow()[0].nanoseconds,
        (stamp % NS_SECOND) as u32
    );
    assert!(events.borrow().contains(&OutputFrameEvent::ImagePresented {
        frame,
        monotonic_ns: None,
    }));

    // An initially malformed control has no known accepted refresh
    // mode even with an otherwise valid positive page-flip event.
    config.crtc_properties.insert_property(
        "VRR_ENABLED",
        Property {
            flags: control.flags | drm_ffi::DRM_MODE_PROP_IMMUTABLE,
            ..control
        },
    );
    let mut unknown = OutputFixture::with_config(true, true, None, config);
    unknown.driver.set_adaptive_queue_depth(true);
    let first = unknown.feedback();
    unknown.enable();
    unknown.now.set(3 * MILLISECOND);
    unknown.flip(1, 1);
    assert_eq!(unknown.driver.accepted_refresh_mode(), None);
    assert_eq!(first.borrow().len(), 1);
    assert_eq!(first.borrow()[0].refresh, 0);
    assert_eq!(first.borrow()[0].nanoseconds, 3_000_000);
    unknown.request();
    // No vblank-derived draw point may come from this unknown route.
    assert_eq!(unknown.driver.scheduler().deadline(), Some(period));
    unknown.host.drawn_at = Some(period + 8 * MILLISECOND);
    unknown.draw_due();
    let frame = unknown.driver.frames().pending_frame().unwrap();
    unknown.now.set(2 * period);
    unknown.flip(frame, 2);
    // Actual renderer cost is independent of refresh authority, and
    // repeated service while already unknown must not clear it.
    assert_eq!(
        unknown.driver.scheduler().slowest_draw_time(),
        8 * MILLISECOND
    );
    assert_eq!(unknown.driver.statistics().adaptive_healthy_samples, 0);
    unknown.request();
    unknown.host.drawn_at = None;
    unknown.draw_due();
    assert_eq!(
        unknown.driver.scheduler().slowest_draw_time(),
        8 * MILLISECOND
    );
    let frame = unknown.driver.frames().pending_frame().unwrap();
    unknown.now.set(3 * period);
    unknown.flip(frame, 3);
    assert_eq!(unknown.driver.statistics().unique_completions, 3);
    assert_eq!(unknown.driver.statistics().pending_current, 0);
}

#[test]
fn common_local_demand_hints_do_not_arm_unaffected_mock_output() {
    use lawn_compositor::backend::drm::frame_plan::{FrameDemand, FramePlan};
    struct DemandHost {
        inner: DrawHost,
        demand: Rc<Cell<Option<FrameDemand>>>,
    }
    impl OutputDrawHost for DemandHost {
        fn pending_frame_demand(&self) -> Option<FrameDemand> {
            self.demand.get()
        }
        fn plan_frame(&mut self, _: i64) -> FramePlan {
            self.demand.get().unwrap_or_default().plan(false)
        }
        fn dispatch_callbacks_only(&mut self, time: i64) -> bool {
            self.inner.dispatch_callbacks_only(time)
        }
        fn render_attempt(
            &mut self,
            request: DrawRequest,
            prepared: &mut bool,
            controller: &mut ScanoutController,
        ) -> Option<PreparedFrame> {
            self.inner.render_attempt(request, prepared, controller)
        }
    }
    let new_head = || {
        let demand = Rc::new(Cell::new(Some(FrameDemand::default())));
        let fixture = NativeRuntimeFixture::new(DemandHost {
            inner: DrawHost::default(),
            demand: demand.clone(),
        });
        assert!(fixture.runtime.enable().unwrap());
        fixture.flip(1, 1);
        // The source driver retains its initial forced-repaint debt even
        // after the blocking modeset. Settle it on both heads before
        // comparing steady-state callback-only and unrelated demand.
        fixture.runtime.schedule_frame(Reason::Scene, false);
        fixture.drive_to_commit(2);
        fixture.flip(2, 2);
        assert!(fixture.runtime.wakeup_armed().is_none());
        (fixture, demand)
    };
    let (left, left_demand) = new_head();
    let (right, right_demand) = new_head();
    let before = right
        .runtime
        .inspect(|d| (d.statistics(), d.scheduler().stats().requests))
        .unwrap();
    left_demand.set(Some(FrameDemand {
        scene_damage: true,
        producer: true,
        ..Default::default()
    }));
    for _ in 0..8 {
        left.runtime.schedule_demand_check(Reason::Surface, false);
        right.runtime.schedule_demand_check(Reason::Surface, false);
    }
    assert!(right.runtime.wakeup_armed().is_none());
    // Deferred viewport check is not a frame-clock wake.
    right.main.event_loop().dispatch().unwrap();
    left.main.event_loop().dispatch().unwrap();
    assert!(right.runtime.wakeup_armed().is_none());
    assert!(right.runtime.timeout_armed().is_none());
    let unaffected = right
        .runtime
        .inspect(|d| (d.statistics(), d.scheduler().stats().requests))
        .unwrap();
    assert_eq!(
        unaffected.1, before.1,
        "no scheduler request on unrelated head"
    );
    assert_eq!(unaffected.0.demand_probes, before.0.demand_probes + 1);
    assert_eq!(
        unaffected.0.demand_suppressed,
        before.0.demand_suppressed + 1
    );
    assert_eq!(unaffected.0.frame_plans, before.0.frame_plans);
    assert_eq!(unaffected.0.renders, before.0.renders);
    assert_eq!(unaffected.0.kms_commits, before.0.kms_commits);
    left.drive_to_commit(3);
    let affected = left.runtime.inspect(|d| d.statistics()).unwrap();
    assert_eq!(affected.demand_suppressed, 0);
    assert_eq!(affected.frame_plans.scene_damage, 1);
    assert_eq!(affected.frame_plans.producer, 1);
    left.flip(3, 3);

    // A real callback-only demand on the other head still gets its own
    // clock turn; only the actual presentation/renderer remains absent.
    right_demand.set(Some(FrameDemand {
        callbacks: true,
        ..Default::default()
    }));
    right.runtime.schedule_demand_check(Reason::Surface, false);
    for _ in 0..100 {
        right.main.event_loop().dispatch().unwrap();
        if right
            .runtime
            .inspect(|d| d.statistics().frame_plans.callbacks_only)
            .unwrap()
            == 1
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let callback = right.runtime.inspect(|d| d.statistics()).unwrap();
    assert_eq!(callback.frame_plans.callbacks_only, 1);
    assert_eq!(callback.kms_commits, before.0.kms_commits);
    assert!(right.runtime.wakeup_armed().is_none());
    // Unknown/busy host must preserve legacy scheduling rather than
    // falsely certify the output idle.
    right_demand.set(None);
    right.runtime.schedule_demand_check(Reason::Scene, true);
    right.main.event_loop().dispatch().unwrap();
    let conservative = right.runtime.inspect(|d| d.statistics()).unwrap();
    assert_eq!(
        conservative.demand_conservative,
        before.0.demand_conservative + 1
    );
    assert!(
        right.runtime.wakeup_armed().is_some()
            || conservative.frame_plans.idle > callback.frame_plans.idle
    );
}

#[test]
fn runtime_native_epoll_wakeup_event_completion_and_idle_have_no_manual_dispatch() {
    let f = NativeRuntimeFixture::new(DrawHost::default());
    let seen = Rc::new(RefCell::new(Vec::new()));
    let _sub = f.runtime.events().connect({
        let seen = seen.clone();
        move |event| seen.borrow_mut().push(event)
    });
    assert!(f.runtime.enable().unwrap());
    assert!(f.runtime.timeout_armed().is_some());
    f.flip(1, 1);
    assert!(
        seen.borrow()
            .iter()
            .any(|e| matches!(e, OutputFrameEvent::Presented { frame: 1, .. }))
    );
    assert_eq!(f.runtime.timeout_armed(), None);
    assert_eq!(f.runtime.wakeup_armed(), None);
    f.runtime.schedule_frame(Reason::Scene, false);
    let armed = f.runtime.wakeup_armed().unwrap();
    for _ in 0..10 {
        f.runtime.schedule_frame(Reason::Scene, false);
        assert_eq!(f.runtime.wakeup_armed(), Some(armed));
    }
    f.drive_to_commit(2);
    f.flip(2, 2);
    assert_eq!(commits(&f.device).len(), 2);
    assert_eq!(f.runtime.wakeup_armed(), None);
    assert!(f.runtime.take_error().is_none());
}
// Actual Toolkit fd/timer loop and the existing recording KMS device.
// These controlled host dependencies exercise the native retry/watch seam,
// not a Vulkan or physical KMS completion proof.
#[derive(Default)]
struct NativeReadinessState {
    source: Option<Rc<SyncFence>>,
    pending_source: Option<SyncFence>,
    gpu_proof: Option<Rc<SyncFence>>,
    next_frame_acquire: Option<Rc<SyncFence>>,
    next_presentation: Option<Rc<PresentationContent>>,
    gpu_reaped: usize,
    // Represents a shared native renderer fault observed outside this head.
    fatal: Option<String>,
    attempts: Vec<(u64, bool)>,
    readiness_queries: usize,
    runtime: Option<WeakDrmOutputRuntime>,
    defer_secure: bool,
    kms_until_recovery: Option<Rc<FakeDevice>>,
    blocked_kms: bool,
}
impl NativeReadinessState {
    fn kms_blocked(&self) -> bool {
        self.kms_until_recovery.as_ref().is_some_and(|device| {
            !commits(device).iter().any(|(_, flags, token, _)| {
                flags & drm_ffi::DRM_MODE_ATOMIC_ALLOW_MODESET != 0 && *token == 0
            })
        })
    }
}
struct NativeReadinessHost {
    state: Rc<RefCell<NativeReadinessState>>,
    draw: DrawHost,
    retry: bool,
}
impl OutputDrawHost for NativeReadinessHost {
    fn fatal_error(&self) -> Option<String> {
        self.state.borrow().fatal.clone()
    }
    fn requires_native_readiness(&self) -> bool {
        true
    }
    fn retry_waiting(&self) -> bool {
        self.retry
    }
    fn take_readiness(
        &mut self,
    ) -> lawn_compositor::backend::drm::scene_output_host::FrameReadiness {
        use lawn_compositor::{
            backend::drm::scene_output_host::FrameReadiness, render::sync_fence::FenceStatus,
        };
        let mut state = self.state.borrow_mut();
        state.readiness_queries += 1;
        let mut fences: Vec<_> = state.pending_source.take().into_iter().collect();
        if let Some(proof) = state.gpu_proof.as_ref() {
            if proof.status() == FenceStatus::Signaled {
                // The actual private readiness object completed; retire
                // this fixture obligation once (no fabricated VkFence).
                state.gpu_proof.take();
                state.gpu_reaped += 1;
            } else {
                fences.push(proof.duplicate());
            }
        }
        FrameReadiness {
            fences,
            needs_recheck: false,
            blocked_on_kms: state.blocked_kms && state.kms_blocked(),
        }
    }
    fn render_attempt(
        &mut self,
        req: DrawRequest,
        prepared: &mut bool,
        controller: &mut ScanoutController,
    ) -> Option<PreparedFrame> {
        let (blocked, secure) = {
            let mut state = self.state.borrow_mut();
            state.attempts.push((req.frame, req.secure_scanout));
            state.blocked_kms = state.kms_blocked();
            let source = if req.secure_scanout {
                None // old desktop source is not part of the secure scene
            } else {
                state
                    .source
                    .as_ref()
                    .filter(|source| !source.is_signaled())
                    .map(|source| source.duplicate())
            };
            state.pending_source = source;
            let blocked = state.pending_source.is_some() || state.blocked_kms;
            let secure = if blocked && std::mem::take(&mut state.defer_secure) {
                state.runtime.clone()
            } else {
                None
            };
            (blocked, secure)
        };
        if let Some(runtime) = secure.and_then(|weak| weak.upgrade()) {
            // Arrives while the outer driver/host is rendering. The actual
            // runtime queues it and drains after this failed attempt.
            runtime.set_secure_scanout(true);
        }
        self.retry = blocked;
        if blocked {
            *prepared = true;
            return None;
        }
        self.draw.next_presentation = self.state.borrow_mut().next_presentation.take();
        let mut frame = self.draw.render_attempt(req, prepared, controller)?;
        if let Some(proof) = self.state.borrow_mut().next_frame_acquire.take() {
            frame.planes[0].acquire_fence = Some(proof);
        }
        Some(frame)
    }
}
fn readiness_fixture() -> (NativeRuntimeFixture, Rc<RefCell<NativeReadinessState>>) {
    readiness_fixture_with_monotonic(true)
}
fn readiness_fixture_with_monotonic(
    monotonic: bool,
) -> (NativeRuntimeFixture, Rc<RefCell<NativeReadinessState>>) {
    let state = Rc::new(RefCell::new(NativeReadinessState::default()));
    let host = NativeReadinessHost {
        state: state.clone(),
        draw: DrawHost::default(),
        retry: false,
    };
    let (fixture, ()) = NativeRuntimeFixture::new_with_monotonic(
        MainLoop::new().unwrap(),
        commit_config(),
        monotonic,
        move |driver, loop_| (DrmOutputRuntime::new(driver, host, loop_), ()),
    );
    state.borrow_mut().runtime = Some(fixture.runtime.downgrade());
    (fixture, state)
}
fn readiness_eventfd() -> (Rc<SyncFence>, std::os::fd::OwnedFd) {
    let fd = rustix::event::eventfd(
        0,
        rustix::event::EventfdFlags::CLOEXEC | rustix::event::EventfdFlags::NONBLOCK,
    )
    .unwrap();
    let proof = Rc::new(SyncFence::new(fd.as_fd().try_clone_to_owned().unwrap()));
    (proof, fd)
}
fn readiness_signal(fd: &std::os::fd::OwnedFd) {
    assert_eq!(rustix::io::write(fd, &1u64.to_ne_bytes()).unwrap(), 8);
}
fn readiness_until(f: &NativeRuntimeFixture, mut done: impl FnMut() -> bool) {
    let end = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while !done() {
        assert!(std::time::Instant::now() < end, "native readiness deadline");
        f.main.event_loop().dispatch().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}
fn readiness_flip_current(f: &NativeRuntimeFixture, sequence: u32) {
    let frame = f
        .runtime
        .inspect(|driver| driver.frames().pending_frame().unwrap())
        .unwrap();
    f.flip(frame, sequence);
}
fn readiness_assert_no_clock(f: &NativeRuntimeFixture) {
    assert_eq!(f.runtime.wakeup_armed(), None);
    assert_eq!(f.runtime.timeout_armed(), None);
}
#[test]
fn runtime_native_readiness_real_fence_wakes_retry_once_and_idle_gpu_proof_reaps() {
    let (f, state) = readiness_fixture();
    assert!(f.runtime.enable().unwrap());
    f.flip(1, 1);
    readiness_assert_no_clock(&f);

    let (source, writer) = readiness_eventfd();
    state.borrow_mut().source = Some(source);
    f.runtime.schedule_frame(Reason::Scene, false);
    readiness_until(&f, || state.borrow().attempts.len() == 2);
    assert_eq!(commits(&f.device).len(), 1);
    readiness_assert_no_clock(&f);
    for _ in 0..8 {
        f.main.event_loop().dispatch().unwrap();
    }
    assert_eq!(state.borrow().attempts.len(), 2);

    // No polling or forced draw: the actual eventfd source wakes the blocked
    // transaction. Its failed local generation is never reused as a frame.
    readiness_signal(&writer);
    readiness_until(&f, || commits(&f.device).len() == 2);
    readiness_flip_current(&f, 2);
    assert_eq!(state.borrow().attempts.len(), 3);
    readiness_assert_no_clock(&f);

    // A successful asynchronous frame still registers an actual proof watch,
    // independent of retry or the display clock. When it becomes idle, a
    // real readiness callback must retire the controlled GPU obligation.
    let (gpu, writer) = readiness_eventfd();
    state.borrow_mut().gpu_proof = Some(gpu);
    f.runtime.schedule_frame(Reason::Scene, false);
    readiness_until(&f, || commits(&f.device).len() == 3);
    readiness_flip_current(&f, 3);
    assert_eq!(state.borrow().gpu_reaped, 0);
    readiness_assert_no_clock(&f);
    readiness_signal(&writer);
    readiness_until(&f, || state.borrow().gpu_reaped == 1);
    let queries = state.borrow().readiness_queries;
    let attempts = state.borrow().attempts.len();
    for _ in 0..8 {
        f.main.event_loop().dispatch().unwrap();
    }
    assert_eq!(state.borrow().readiness_queries, queries);
    assert_eq!(state.borrow().attempts.len(), attempts);
    assert_eq!(commits(&f.device).len(), 3);
    readiness_assert_no_clock(&f);
    assert!(f.runtime.take_error().is_none());
}

#[test]
fn runtime_native_readiness_new_scene_supersedes_never_signaled_source() {
    let (f, state) = readiness_fixture();
    assert!(f.runtime.enable().unwrap());
    f.flip(1, 1);
    let (old, old_writer) = readiness_eventfd();
    state.borrow_mut().source = Some(old.clone());
    f.runtime.schedule_frame(Reason::Surface, false);
    readiness_until(&f, || state.borrow().attempts.len() == 2);
    readiness_assert_no_clock(&f);

    // The next current scene no longer samples that client buffer. It must
    // not wait for its abandoned dependency forever.
    state.borrow_mut().source = None;
    f.runtime.schedule_frame(Reason::Surface, false);
    readiness_until(&f, || commits(&f.device).len() == 2);
    assert!(!old.is_signaled());
    readiness_flip_current(&f, 2);
    readiness_assert_no_clock(&f);
    let queries = state.borrow().readiness_queries;
    let attempts = state.borrow().attempts.len();

    // Late readiness of the obsolete source cannot revive a stale frame.
    readiness_signal(&old_writer);
    for _ in 0..8 {
        f.main.event_loop().dispatch().unwrap();
    }
    assert_eq!(state.borrow().readiness_queries, queries);
    assert_eq!(state.borrow().attempts.len(), attempts);
    assert_eq!(commits(&f.device).len(), 2);
    readiness_assert_no_clock(&f);
    assert!(f.runtime.take_error().is_none());
}

#[test]
fn runtime_native_readiness_deferred_secure_change_withdraws_obsolete_desktop_wait() {
    let (f, state) = readiness_fixture();
    assert!(f.runtime.enable().unwrap());
    f.flip(1, 1);
    let (old, _never_signal) = readiness_eventfd();
    {
        let mut state = state.borrow_mut();
        state.source = Some(old.clone());
        state.defer_secure = true;
    }
    f.runtime.schedule_frame(Reason::Surface, false);
    // No external scene request after deferred secure edge. The output
    // driver must itself invalidate the obsolete active-source retry.
    readiness_until(&f, || commits(&f.device).len() == 2);
    assert!(!old.is_signaled());
    assert!(state.borrow().attempts.last().unwrap().1);
    assert!(!f.runtime.last_presented_visible_secure());
    readiness_flip_current(&f, 2);
    assert!(f.runtime.last_presented_visible_secure());
    readiness_assert_no_clock(&f);
    assert!(f.runtime.take_error().is_none());
}

#[test]
fn runtime_native_readiness_kms_only_block_rechecks_after_real_timeout_reassertion() {
    let (f, state) = readiness_fixture();
    f.runtime
        .update(|driver| driver.set_flip_timeout(500 * MILLISECOND))
        .unwrap();
    assert!(f.runtime.enable().unwrap());
    let first = f
        .runtime
        .inspect(|driver| driver.token_for_frame(1).unwrap())
        .unwrap();
    // Initial modeset remains without its event. The fixture's KMS-only
    // condition clears only when the existing timeout recovery actually
    // issues a successful tokenless blocking reassertion.
    state.borrow_mut().kms_until_recovery = Some(f.device.clone());
    f.runtime.schedule_frame(Reason::Surface, false);
    readiness_until(&f, || state.borrow().attempts.len() == 2);
    assert_eq!(commits(&f.device).len(), 1);
    assert_eq!(f.runtime.wakeup_armed(), None);
    assert!(f.runtime.timeout_armed().is_some());
    readiness_until(&f, || commits(&f.device).len() >= 3);
    assert!(commits(&f.device).iter().any(|(_, flags, token, _)| {
        flags & drm_ffi::DRM_MODE_ATOMIC_ALLOW_MODESET != 0 && *token == 0
    }));
    assert!(
        f.runtime
            .inspect(|driver| driver.token_for_frame(1).is_none())
            .unwrap()
    );
    // Recovery generated a real fresh commit, not a fake completion
    // credited to the missing event. Its old cookie cannot retire it.
    let pending = f
        .runtime
        .inspect(|driver| driver.frames().pending_frame())
        .unwrap();
    f.raw_flip(first, 2);
    assert_eq!(
        f.runtime
            .inspect(|driver| driver.frames().pending_frame())
            .unwrap(),
        pending
    );
    readiness_flip_current(&f, 3);
    readiness_assert_no_clock(&f);
    assert!(f.runtime.take_error().is_none());
}

#[test]
fn runtime_native_readiness_configuration_release_and_disable_keep_idle_gpu_watch() {
    for disable in [false, true] {
        let (f, state) = readiness_fixture();
        assert!(f.runtime.enable().unwrap());
        f.flip(1, 1);
        let (gpu, writer) = readiness_eventfd();
        state.borrow_mut().gpu_proof = Some(gpu);
        f.runtime.schedule_frame(Reason::Scene, false);
        readiness_until(&f, || commits(&f.device).len() == 2);
        readiness_flip_current(&f, 2);
        readiness_assert_no_clock(&f);
        assert_eq!(state.borrow().gpu_reaped, 0);

        if disable {
            f.runtime.disable();
            assert!(!f.runtime.inspect(|driver| driver.enabled()).unwrap());
        } else {
            // Even a discarded grouped-configuration reservation invokes
            // the actual release hook; it must not lose an idle proof watch.
            let guard = f.runtime.configuration_guard().unwrap();
            drop(guard);
        }
        readiness_assert_no_clock(&f);
        let before = commits(&f.device).len();
        readiness_signal(&writer);
        readiness_until(&f, || state.borrow().gpu_reaped == 1);
        assert_eq!(commits(&f.device).len(), before);
        readiness_assert_no_clock(&f);
        assert!(f.runtime.take_error().is_none());
    }
}

fn readiness_queue_behind_pending(f: &NativeRuntimeFixture) -> (u64, u64, u64) {
    assert!(
        f.runtime
            .inspect(|d| d.frames().pending_frame().is_some())
            .unwrap()
    );
    f.runtime.schedule_frame(Reason::Scene, false);
    readiness_until(f, || {
        f.runtime
            .inspect(|d| d.frames().queued_frame().is_some())
            .unwrap()
    });
    f.runtime
        .inspect(|driver| {
            let pending = driver.frames().pending_frame().unwrap();
            (
                pending,
                driver.frames().queued_frame().unwrap(),
                driver.token_for_frame(pending).unwrap(),
            )
        })
        .unwrap()
}
fn accepted_kms_commits(f: &NativeRuntimeFixture) -> usize {
    commits(&f.device)
        .iter()
        .filter(|(_, _, token, _)| *token != 0)
        .count()
}

#[test]
fn runtime_native_shared_fault_precedes_ready_sibling_flip_and_queued_commit() {
    let (f, state) = readiness_fixture_with_monotonic(false);
    assert!(f.runtime.enable().unwrap());
    f.flip(1, 1);
    // Have one real mock KMS request pending and another accepted scene
    // frame queued behind it. The pending flip would normally commit queued.
    f.runtime.schedule_frame(Reason::Scene, false);
    readiness_until(&f, || accepted_kms_commits(&f) == 2);
    let (pending, queued, token) = readiness_queue_behind_pending(&f);
    let before = accepted_kms_commits(&f);
    assert_eq!(before, 2);
    let seen = Rc::new(RefCell::new(Vec::new()));
    let _events = f.runtime.events().connect({
        let seen = seen.clone();
        move |event| seen.borrow_mut().push(event)
    });
    // Two real wire records in *one* epoll read: the first callback models
    // another output/import discovering the shared device fault, the next
    // is this output's matching KMS event. No prepare hook or posted stop
    // runs between them. Old code committed queued before noticing fault.
    let sibling = f
        ._source
        .submit(
            CRTC,
            move |_| {
                state.borrow_mut().fatal = Some("shared native device failed".into());
            },
            |_| true,
        )
        .unwrap();
    let mut batch = NativeRuntimeFixture::flip_record(sibling, 2);
    batch.extend(NativeRuntimeFixture::flip_record(token, 3));
    f.writer.send(&batch).unwrap();
    f.main.event_loop().dispatch().unwrap();
    assert_native_terminal_discard(&f, &seen, pending, queued, before);
    assert!(
        f.runtime
            .take_error()
            .unwrap()
            .to_string()
            .contains("shared native device failed")
    );
}

fn assert_native_terminal_discard(
    f: &NativeRuntimeFixture,
    seen: &RefCell<Vec<OutputFrameEvent>>,
    pending: u64,
    queued: u64,
    before: usize,
) {
    assert_eq!(
        accepted_kms_commits(f),
        before,
        "terminal renderer cannot commit the queued frame"
    );
    assert!(
        seen.borrow()
            .contains(&OutputFrameEvent::Discarded { frame: pending })
    );
    assert!(
        seen.borrow()
            .contains(&OutputFrameEvent::Discarded { frame: queued })
    );
    assert!(
        !seen.borrow().iter().any(|event| matches!(
            event,
            OutputFrameEvent::ImagePresented { .. } | OutputFrameEvent::Presented { .. }
        )),
        "no presentation credit after terminal withdrawal"
    );
    assert!(!f.runtime.inspect(|driver| driver.enabled()).unwrap());
    readiness_assert_no_clock(f);
    assert!(f.runtime.enable().is_err());
}

#[test]
fn runtime_native_flip_validates_exact_committed_acquire_before_other_ready_watches() {
    for failed in [false, true] {
        let (f, state) = readiness_fixture_with_monotonic(false);
        assert!(f.runtime.enable().unwrap());
        f.flip(1, 1);
        let (read, peer) = UnixStream::pair().unwrap();
        let mut live_peer = Some(peer);
        let fence = Rc::new(SyncFence::new(read.into()));
        {
            let mut state = state.borrow_mut();
            // The actual KMS transaction retains this exact plane proof.
            // Its independent GPU proof watch observes the same object.
            state.next_frame_acquire = Some(fence.clone());
            state.gpu_proof = Some(fence.clone());
        }
        f.runtime.schedule_frame(Reason::Scene, false);
        readiness_until(&f, || accepted_kms_commits(&f) == 2);
        let (pending, queued, token) = readiness_queue_behind_pending(&f);
        let seen = Rc::new(RefCell::new(Vec::new()));
        let _events = f.runtime.events().connect({
            let seen = seen.clone();
            move |event| seen.borrow_mut().push(event)
        });
        if failed {
            // Same native wire batch: only the first callback closes the
            // peer (real HUP), so the fence watcher cannot run before the
            // next matching flip callback sees the now-failed input proof.
            let peer = live_peer.take().unwrap();
            let sibling = f
                ._source
                .submit(CRTC, move |_| drop(peer), |_| true)
                .unwrap();
            let mut batch = NativeRuntimeFixture::flip_record(sibling, 2);
            batch.extend(NativeRuntimeFixture::flip_record(token, 3));
            f.writer.send(&batch).unwrap();
            f.main.event_loop().dispatch().unwrap();
        } else {
            // A synthetic early KMS cookie while its exact input is still
            // pending is also not a completion. No timeout fabrication.
            f.raw_flip(token, 3);
        }
        assert_native_terminal_discard(&f, &seen, pending, queued, 2);
        assert!(
            f.runtime
                .take_error()
                .unwrap()
                .to_string()
                .contains("acquire completion unproved")
        );
        assert!(!fence.is_signaled());
        drop(live_peer);
    }
}

#[test]
fn runtime_native_permanent_issue_withdrawal_never_reasserts_or_credits_queued_frame() {
    use lawn_compositor::backend::drm::drm_output_frames::RouteProof;
    for dark in [true, false] {
        let (f, _) = readiness_fixture_with_monotonic(false);
        assert!(f.runtime.enable().unwrap());
        f.flip(1, 1);
        f.runtime.schedule_frame(Reason::Scene, false);
        readiness_until(&f, || accepted_kms_commits(&f) == 2);
        let (pending, queued, token) = readiness_queue_behind_pending(&f);
        let seen = Rc::new(RefCell::new(Vec::new()));
        let _events = f.runtime.events().connect({
            let seen = seen.clone();
            move |event| seen.borrow_mut().push(event)
        });
        // This synchronous marker is used before session observers during a
        // normal permanent Vulkan stop; physical seat in this fixture remains
        // active for the independent actual mock KMS disable transaction.
        f.device.real_results.borrow_mut().push_back(dark);
        f.runtime.withdraw_native_issue();
        f.raw_flip(token, 2);
        assert_native_terminal_discard(&f, &seen, pending, queued, 2);
        assert!(
            f.runtime.take_error().is_none(),
            "intentional stop is not a device fault"
        );
        f.runtime
            .inspect(|d| {
                assert_eq!(
                    d.route_proof(),
                    if dark {
                        RouteProof::ConfirmedDark
                    } else {
                        RouteProof::Unknown
                    }
                );
                assert_eq!(
                    d.frames().pending_frame(),
                    if dark { None } else { Some(pending) }
                );
                assert!(!d.last_presented_secure());
            })
            .unwrap();
    }
}

#[test]
fn runtime_native_reentrant_flip_arrival_still_checks_exact_acquire() {
    let (f, state) = readiness_fixture();
    let first_feedback = Rc::new(PresentationContent::default());
    let observed = Rc::new(Cell::new(false));
    let nested = Rc::new(RefCell::new(None::<(UnixDatagram, u64, UnixStream)>));
    first_feedback.add({
        let loop_ = f.main.event_loop().clone();
        let observed = observed.clone();
        let nested = nested.clone();
        move |result| {
            assert!(result.valid());
            observed.set(true);
            let (writer, token, peer) = nested.borrow_mut().take().unwrap();
            drop(peer); // actual failed proof before its own ready callback
            writer
                .send(&NativeRuntimeFixture::flip_record(token, 2))
                .unwrap();
            // The outer driver still holds its borrow. The nested KMS event
            // must be queued, and that newly arrived exact cookie checked
            // before the outer dispatch loop consumes it.
            loop_.dispatch().unwrap();
        }
    });
    state.borrow_mut().next_presentation = Some(first_feedback);
    assert!(f.runtime.enable().unwrap());
    let (read, peer) = UnixStream::pair().unwrap();
    let proof = Rc::new(SyncFence::new(read.into()));
    {
        let mut state = state.borrow_mut();
        state.next_frame_acquire = Some(proof.clone());
        state.gpu_proof = Some(proof);
    }
    // Initial modeset does not yet have its matching wire record. The next
    // accepted nonblocking frame has an independent pending acquire.
    f.runtime.schedule_frame(Reason::Scene, false);
    readiness_until(&f, || accepted_kms_commits(&f) == 2);
    let (pending, token) = f
        .runtime
        .inspect(|d| {
            let pending = d.frames().pending_frame().unwrap();
            (pending, d.token_for_frame(pending).unwrap())
        })
        .unwrap();
    nested.replace(Some((f.writer.try_clone().unwrap(), token, peer)));
    let seen = Rc::new(RefCell::new(Vec::new()));
    let _events = f.runtime.events().connect({
        let seen = seen.clone();
        move |event| seen.borrow_mut().push(event)
    });
    f.flip(1, 1);
    assert!(observed.get());
    assert!(
        seen.borrow()
            .contains(&OutputFrameEvent::Discarded { frame: pending })
    );
    assert!(!seen.borrow().iter().any(|event| matches!(event,
        OutputFrameEvent::Presented { frame, .. } | OutputFrameEvent::ImagePresented { frame, .. }
            if *frame == pending)));
    assert_eq!(accepted_kms_commits(&f), 2);
    assert!(!f.runtime.inspect(|driver| driver.enabled()).unwrap());
    assert!(
        f.runtime
            .take_error()
            .unwrap()
            .to_string()
            .contains("acquire completion unproved")
    );
    readiness_assert_no_clock(&f);
}

#[test]
fn runtime_native_reentrant_valid_flip_retirement_never_uploads_deferred_cursor() {
    use lawn_compositor::{
        backend::drm::drm_cursor::DrmCursor,
        render::cursor_sink::{CursorImage, CursorSink},
    };
    use lawn_toolkit::base::geometry::{Point, PointF};
    let (f, state) = readiness_fixture();
    let cursor = Rc::new(RecordingNativeCursor::default());
    f.runtime
        .update(|driver| driver.install_cursor(DrmCursor::create(cursor.clone(), CRTC)))
        .unwrap();
    let feedback = Rc::new(PresentationContent::default());
    let observed = Rc::new(Cell::new(false));
    feedback.add({
        let weak = f.runtime.downgrade();
        let observed = observed.clone();
        move |result| {
            assert!(result.valid()); // actual prior matching timestamp proof
            observed.set(true);
            weak.upgrade().unwrap().withdraw_native_issue();
        }
    });
    state.borrow_mut().next_presentation = Some(feedback);
    assert!(f.runtime.enable().unwrap());
    let first = [255; 16];
    let second = [100; 16];
    let image = |pixels| CursorImage {
        pixels,
        size: Size::new(2, 2),
        stride: 8,
        hotspot: Point::new(1, 1),
    };
    assert!(f.runtime.set_cursor_image(image(&first)));
    f.runtime.move_cursor(PointF::new(12., 14.));
    assert!(f.runtime.set_cursor_image(image(&second)));
    assert_eq!(cursor.sets.borrow().len(), 1);
    assert!(cursor.moves.borrow().is_empty());
    f.flip(1, 1);
    assert!(observed.get());
    // Only the original visible cursor and its terminal hide, never the
    // deferred replacement or move after the synchronous feedback callback.
    assert_eq!(
        cursor
            .sets
            .borrow()
            .iter()
            .filter(|(handle, _)| *handle != 0)
            .count(),
        1
    );
    assert_eq!(cursor.sets.borrow().last().unwrap().0, 0);
    assert!(cursor.moves.borrow().is_empty());
    assert!(!f.runtime.inspect(|driver| driver.enabled()).unwrap());
    readiness_assert_no_clock(&f);
    assert_eq!(accepted_kms_commits(&f), 1);
    assert!(f.runtime.take_error().is_none());
}

#[test]
fn runtime_native_failed_draw_dependency_never_emits_stale_drawn_callback() {
    let (f, state) = readiness_fixture();
    assert!(f.runtime.enable().unwrap());
    f.flip(1, 1);
    let seen = Rc::new(RefCell::new(Vec::new()));
    let _events = f.runtime.events().connect({
        let seen = seen.clone();
        move |event| seen.borrow_mut().push(event)
    });
    // The new draw exposes an already-failed real descriptor. The frame
    // was accepted by the mock KMS host, but the same service turn must
    // discard its callback/presentation rather than emit Drawn first.
    let (read, peer) = UnixStream::pair().unwrap();
    drop(peer);
    state.borrow_mut().gpu_proof = Some(Rc::new(SyncFence::new(read.into())));
    f.runtime.schedule_frame(Reason::Scene, false);
    readiness_until(&f, || {
        !f.runtime.inspect(|driver| driver.enabled()).unwrap()
    });
    assert!(
        seen.borrow()
            .iter()
            .any(|event| matches!(event, OutputFrameEvent::Discarded { frame: 2 }))
    );
    assert!(!seen.borrow().iter().any(|event| matches!(
        event,
        OutputFrameEvent::Drawn { .. }
            | OutputFrameEvent::CompositorFrameDrawn
            | OutputFrameEvent::ImagePresented { .. }
            | OutputFrameEvent::Presented { .. }
    )));
    assert!(
        f.runtime
            .take_error()
            .unwrap()
            .to_string()
            .contains("native render dependency failed")
    );
    readiness_assert_no_clock(&f);
}

#[test]
fn runtime_native_readiness_failed_real_descriptor_stops_and_disables_route() {
    let (f, state) = readiness_fixture();
    assert!(f.runtime.enable().unwrap());
    f.flip(1, 1);
    let (read, peer) = UnixStream::pair().unwrap();
    state.borrow_mut().gpu_proof = Some(Rc::new(SyncFence::new(read.into())));
    f.runtime.schedule_frame(Reason::Scene, false);
    readiness_until(&f, || commits(&f.device).len() == 2);
    let withdrawn = Rc::new(Cell::new(0));
    let _withdrawal = f.runtime.fatal_renderer_withdrawn().connect({
        let withdrawn = withdrawn.clone();
        let weak = f.runtime.downgrade();
        move |_| {
            let runtime = weak.upgrade().unwrap();
            // The terminal edge runs before queued frame events, with the
            // driver/host free for the session's synchronous stop.
            assert_eq!(withdrawn.get(), 0);
            assert!(!runtime.inspect(|driver| driver.enabled()).unwrap());
            withdrawn.set(1);
            runtime.disable();
        }
    });
    let discarded = Rc::new(Cell::new(0));
    let _events = f.runtime.events().connect({
        let withdrawn = withdrawn.clone();
        let discarded = discarded.clone();
        move |event| {
            if matches!(event, OutputFrameEvent::Discarded { .. }) {
                assert_eq!(withdrawn.get(), 1, "withdraw authority before frame events");
                discarded.set(discarded.get() + 1);
            }
        }
    });
    // Real HUP/failed fence, not a successful readiness signal.
    drop(peer);
    readiness_until(&f, || {
        f.runtime.inspect(|driver| !driver.enabled()).unwrap()
    });
    assert_eq!(withdrawn.get(), 1);
    assert!(discarded.get() > 0);
    let error = f.runtime.take_error().expect("native render failure");
    assert!(
        error
            .to_string()
            .contains("native render dependency failed")
    );
    assert_eq!(state.borrow().gpu_reaped, 0);
    assert_eq!(
        f.runtime.inspect(|driver| driver.route_proof()).unwrap(),
        lawn_compositor::backend::drm::drm_output_frames::RouteProof::ConfirmedDark
    );
    readiness_assert_no_clock(&f);
    let committed = commits(&f.device).len();
    f.runtime.schedule_frame(Reason::Scene, false);
    f.main.event_loop().dispatch().unwrap();
    assert_eq!(commits(&f.device).len(), committed);
    assert!(f.runtime.enable().is_err());
    assert_eq!(withdrawn.get(), 1, "terminal withdrawal is one-shot");
}

#[test]
fn runtime_actual_native_timeout_abandons_presentation_and_removes_cookie() {
    let mut host = DrawHost::default();
    let content = Rc::new(PresentationContent::default());
    let results = Rc::new(RefCell::new(Vec::<PresentationResult>::new()));
    content.add({
        let results = results.clone();
        move |result| results.borrow_mut().push(result.clone())
    });
    host.next_presentation = Some(content);
    let f = NativeRuntimeFixture::new(host);
    f.runtime
        .update(|d| d.set_flip_timeout(5 * MILLISECOND))
        .unwrap();
    assert!(f.runtime.enable().unwrap());
    let token = f
        .runtime
        .inspect(|d| d.token_for_frame(1).unwrap())
        .unwrap();
    for _ in 0..100 {
        if !results.borrow().is_empty() {
            break;
        }
        assert!(f.runtime.timeout_armed().is_some());
        std::thread::sleep(std::time::Duration::from_millis(1));
        f.main.event_loop().dispatch().unwrap();
    }
    assert_eq!(results.borrow().len(), 1);
    assert!(!results.borrow()[0].valid());
    // Recovery may arm a new frame in the same dispatch. The timed-out
    // frame must never retain its cookie or be presented by the late flip.
    assert!(
        f.runtime
            .inspect(|d| d.token_for_frame(1))
            .unwrap()
            .is_none()
    );
    f.raw_flip(token, 2);
    assert_eq!(results.borrow().len(), 1);
}
#[test]
fn runtime_reentrant_host_request_survives_scheduler_snapshot_and_signal_requests_safe() {
    struct Reentrant {
        weak: Rc<RefCell<Option<WeakDrmOutputRuntime>>>,
        host: DrawHost,
        requested: bool,
    }
    impl OutputDrawHost for Reentrant {
        fn render_attempt(
            &mut self,
            req: DrawRequest,
            prepared: &mut bool,
            ctl: &mut ScanoutController,
        ) -> Option<PreparedFrame> {
            if !self.requested {
                self.requested = true;
                let runtime = self.weak.borrow().as_ref().unwrap().upgrade().unwrap();
                runtime.schedule_frame(Reason::Scene, false);
            }
            self.host.render_attempt(req, prepared, ctl)
        }
    }
    let weak = Rc::new(RefCell::new(None));
    let f = NativeRuntimeFixture::new(Reentrant {
        weak: weak.clone(),
        host: DrawHost::default(),
        requested: false,
    });
    *weak.borrow_mut() = Some(f.runtime.downgrade());
    let separate = Rc::new(Cell::new(None));
    let presented = Rc::new(RefCell::new(Vec::new()));
    let _sub = f.runtime.events().connect({
        let weak = f.runtime.downgrade();
        let separate = separate.clone();
        let presented = presented.clone();
        move |event| {
            if let OutputFrameEvent::Presented { frame, .. } = event {
                presented.borrow_mut().push(frame);
                if frame == 1 {
                    let runtime = weak.upgrade().unwrap();
                    // At delivery, frame two may already have been rendered
                    // into the queue and committed by the preceding flip.
                    separate.set(Some(
                        runtime.inspect(|d| d.token_for_frame(2).is_some()).unwrap(),
                    ));
                    runtime.schedule_frame(Reason::Surface, false);
                }
            }
        }
    });
    assert!(f.runtime.enable().unwrap());
    assert!(f.runtime.wakeup_armed().is_some());
    assert_eq!(commits(&f.device).len(), 1);
    assert_eq!(
        f.runtime
            .inspect(|d| d.scheduler().stats().reasons[Reason::Scene as usize])
            .unwrap(),
        1,
        "the request arriving inside the frame-one host survived its snapshot"
    );
    f.flip(1, 1);
    // Toolkit dispatch may run an already-due timer before the flip fd, or
    // run the newly due timer after the flip callback within the same turn.
    // An absent timer is legal only if frame two actually has a KMS token.
    assert!(
        f.runtime.wakeup_armed().is_some()
            || f.runtime
                .inspect(|d| d.token_for_frame(2).is_some())
                .unwrap()
    );
    let separate = separate.get().expect("exact frame-one presentation event");
    let stats = f
        .runtime
        .inspect(|d| d.scheduler().stats().clone())
        .unwrap();
    assert_eq!(stats.requests, 3);
    assert_eq!(stats.reasons[Reason::Startup as usize], 1);
    assert_eq!(stats.reasons[Reason::Scene as usize], 1);
    assert_eq!(stats.reasons[Reason::Surface as usize], 1);
    assert_eq!(stats.coalesced, u64::from(!separate));
    let expected = if separate { 3 } else { 2 };
    for frame in 2..=expected {
        f.drive_to_commit(frame);
        let token = f
            .runtime
            .inspect(|d| d.token_for_frame(frame as u64).unwrap())
            .unwrap();
        assert_eq!(commits(&f.device)[frame - 1].2, token);
        f.raw_flip(token, frame as u32);
        assert!(
            f.runtime
                .inspect(|d| d.token_for_frame(frame as u64))
                .unwrap()
                .is_none()
        );
    }
    assert_eq!(commits(&f.device).len(), expected);
    assert_eq!(
        *presented.borrow(),
        (1..=expected as u64).collect::<Vec<_>>()
    );
    assert_eq!(
        f.runtime.inspect(|d| d.scheduler().state()).unwrap(),
        lawn_compositor::render::output_scheduler::State::Idle
    );
    assert_eq!(
        f.runtime
            .inspect(|d| d.scheduler().pending_frames())
            .unwrap(),
        0
    );
    assert_eq!(f.runtime.wakeup_armed(), None);
    assert_eq!(f.runtime.timeout_armed(), None);
    assert!(f.runtime.take_error().is_none());
}
#[test]
fn runtime_disable_cancels_timers_and_drop_ignores_late_kernel_cookie() {
    let f = NativeRuntimeFixture::new(DrawHost::default());
    let count = Rc::new(Cell::new(0));
    let _sub = f.runtime.events().connect({
        let count = count.clone();
        move |_| count.set(count.get() + 1)
    });
    assert!(f.runtime.enable().unwrap());
    let token = f
        .runtime
        .inspect(|d| d.token_for_frame(1).unwrap())
        .unwrap();
    f.runtime.schedule_frame(Reason::Scene, false);
    f.runtime.disable();
    assert_eq!(f.runtime.wakeup_armed(), None);
    assert_eq!(f.runtime.timeout_armed(), None);
    let NativeRuntimeFixture {
        main,
        writer,
        runtime,
        device: _,
        _source,
    } = f;
    let weak = runtime.downgrade();
    drop(runtime);
    assert!(weak.upgrade().is_none());
    let before = count.get();
    let mut bytes = Vec::new();
    bytes.extend(drm_ffi::DRM_EVENT_FLIP_COMPLETE.to_ne_bytes());
    bytes.extend(32u32.to_ne_bytes());
    bytes.extend(token.to_ne_bytes());
    for v in [123u32, 456, 7, CRTC] {
        bytes.extend(v.to_ne_bytes());
    }
    writer.send(&bytes).unwrap();
    main.event_loop().dispatch().unwrap();
    assert_eq!(count.get(), before);
}

fn native_test_mode() -> drm::control::Mode {
    let mut raw = drm_ffi::drm_mode_modeinfo {
        clock: 420,
        hdisplay: 64,
        hsync_start: 70,
        hsync_end: 72,
        htotal: 84,
        hskew: 3,
        vdisplay: 48,
        vsync_start: 49,
        vsync_end: 50,
        vtotal: 50,
        vscan: 1,
        vrefresh: 100,
        flags: 0x80000000,
        type_: 0x40000000,
        ..Default::default()
    };
    for (dst, c) in raw.name.iter_mut().zip(b"64x48\0") {
        *dst = *c as _;
    }
    raw.name[31] = 0xffu8 as _;
    raw.into()
}
#[test]
fn native_mode_blob_exact_abi_lifetime_and_resume() {
    let mut f = OutputFixture::with_mode(true, true, Some(native_test_mode()));
    f.enable();
    let mut expected = Vec::new();
    expected.extend(420u32.to_ne_bytes());
    for n in [64u16, 70, 72, 84, 3, 48, 49, 50, 50, 1] {
        expected.extend(n.to_ne_bytes());
    }
    for n in [100u32, 0x80000000, 0x40000000] {
        expected.extend(n.to_ne_bytes());
    }
    let mut name = [0u8; 32];
    name[..5].copy_from_slice(b"64x48");
    name[31] = 255;
    expected.extend(name);
    assert_eq!(expected.len(), 68);
    assert!(
        f.device
            .events()
            .contains(&Event::Blob(1000, expected.clone()))
    );
    assert_eq!(prop(&commits(&f.device)[0].0, CRTC, MODE_ID), Some(1000));
    f.enable(); // already enabled: no extra blob
    f.session_active.set(false);
    f.driver.disable(); // buffer retained, but userspace mode blob released
    assert!(f.device.events().contains(&Event::DestroyBlob(1000)));
    f.session_active.set(true);
    let drawn = f.host.drawn;
    f.enable();
    assert_eq!(f.host.drawn, drawn);
    assert_eq!(prop(&commits(&f.device)[1].0, CRTC, MODE_ID), Some(1001));
    assert!(f.device.events().contains(&Event::Blob(1001, expected)));
    let device = f.device.clone();
    drop(f);
    for id in [1000, 1001] {
        assert_eq!(
            device
                .events()
                .iter()
                .filter(|e| **e == Event::DestroyBlob(id))
                .count(),
            1
        );
    }
}
#[test]
fn native_mode_blob_failure_prevents_draw_and_retry_destroys_previous() {
    let mut f = OutputFixture::with_mode(true, true, Some(native_test_mode()));
    f.device.fail_blob.set(true);
    assert!(!f.driver.enable(&mut f.host));
    assert_eq!(f.host.drawn, 0);
    assert!(commits(&f.device).is_empty());
    f.device.fail_blob.set(false);
    f.host.reject_draw = true;
    assert!(!f.driver.enable(&mut f.host));
    assert!(!f.device.events().contains(&Event::DestroyBlob(1000)));
    f.host.reject_draw = false;
    f.enable();
    let events = f.device.events();
    let destroyed = events
        .iter()
        .position(|e| *e == Event::DestroyBlob(1000))
        .unwrap();
    let created = events
        .iter()
        .position(|e| matches!(e, Event::Blob(1001, _)))
        .unwrap();
    assert!(destroyed < created);
    assert_eq!(prop(&commits(&f.device)[0].0, CRTC, MODE_ID), Some(1001));
}

use lawn_compositor::backend::drm::{
    composited_buffer::{CompositedBufferOrigin, CompositedTransferState},
    drm_multi_device_planner::CrossGpuTransfer,
};

#[test]
fn composited_acquire_uses_direct_registration_without_foreign_fallback() {
    let dev = FakeDevice::new(vec![]);
    let importer = DrmFramebufferImporter::new(dev.clone());
    let mut transfer = CompositedTransferState::default();
    let mut bo = FakeRendererBo::new(Size::new(64, 48), XRGB, 1);
    let primary = transfer
        .transfer(
            &mut bo,
            &importer,
            PRIMARY,
            CompositedBufferOrigin::Local(GbmAllocationLayout::Implicit),
            |_, _| panic!("direct registration must not copy"),
        )
        .unwrap();
    assert_eq!(primary.plane_id, PRIMARY);
    assert_eq!(primary.framebuffer_id, 100);
    assert_eq!(primary.format, XRGB);
    assert_eq!(primary.display_rect, Rect::from(SIZE));
    assert_eq!(primary.source_rect, Rect::from(SIZE));
    assert!(!primary.is_direct_scanout()); // compositor-owned storage
    assert_eq!(transfer.last_route(), Some(CrossGpuTransfer::Direct));
    assert!(!transfer.transfer_unavailable());
    assert_eq!(bo.exports.get(), 0);
    dev.fail_add.set(true);
    let mut failed = FakeRendererBo::new(SIZE, XRGB, 1);
    assert!(
        transfer
            .transfer(
                &mut failed,
                &importer,
                PRIMARY,
                CompositedBufferOrigin::Local(GbmAllocationLayout::Implicit),
                |_, _| { panic!("local addFB failure does not try DMA-BUF or CPU") }
            )
            .is_none()
    );
    assert!(!transfer.transfer_unavailable());
    assert_eq!(transfer.last_route(), Some(CrossGpuTransfer::Direct));
}

#[test]
fn composited_acquire_foreign_import_then_bounded_cpu_copy_and_reuse() {
    let dev = FakeDevice::new(vec![Some(7), None, None]);
    dev.dumb_info.set(Some(DumbBufferInfo {
        handle: 8,
        stride: 16,
        size: 64,
    }));
    let importer = DrmFramebufferImporter::new(dev.clone());
    let mut transfer = CompositedTransferState::default();
    let mut imported = FakeRendererBo::new(SIZE, XRGB, 1);
    let primary = transfer
        .transfer(
            &mut imported,
            &importer,
            PRIMARY,
            CompositedBufferOrigin::Foreign,
            |_, _| panic!("successful import must not finish or copy"),
        )
        .unwrap();
    assert_eq!(primary.framebuffer_id, 100);
    assert_eq!(transfer.last_route(), Some(CrossGpuTransfer::DmaBufImport));
    let mut bo = FakeRendererBo::new(Size::new(4, 4), Fourcc::Argb8888 as u32, 1);
    for pixel in [7, 9] {
        let primary = transfer
            .transfer(
                &mut bo,
                &importer,
                PRIMARY,
                CompositedBufferOrigin::Foreign,
                |bo, importer| {
                    assert_eq!(dev.events().last(), Some(&Event::Prime));
                    // This closure is the native finish + map boundary.
                    importer.copy_for_buffer(bo, &[pixel; 64], 16)
                },
            )
            .unwrap();
        assert_eq!(primary.framebuffer_id, 101);
        assert_eq!(primary.format, Fourcc::Argb8888 as u32);
        assert_eq!(primary.display_rect, Rect::from(Size::new(4, 4)));
        assert_eq!(transfer.last_route(), Some(CrossGpuTransfer::CpuCopy));
        assert!(!transfer.transfer_unavailable());
        assert_eq!(
            dev.events().last(),
            Some(&Event::UnmapDumb(vec![pixel; 64]))
        );
    }
    assert_eq!(
        dev.events()
            .iter()
            .filter(|e| matches!(e, Event::CreateDumb(..)))
            .count(),
        1
    );
}

#[test]
fn composited_acquire_rejects_unsupported_or_oversized_cpu_copy_and_resets_failure() {
    let dev = FakeDevice::new(vec![None, None, None, Some(7)]);
    let importer = DrmFramebufferImporter::new(dev.clone());
    let mut transfer = CompositedTransferState::default();
    for (size, format) in [(SIZE, Fourcc::Nv12 as u32), (Size::new(3841, 2160), XRGB)] {
        let mut bo = FakeRendererBo::new(size, format, 1);
        assert!(
            transfer
                .transfer(
                    &mut bo,
                    &importer,
                    PRIMARY,
                    CompositedBufferOrigin::Foreign,
                    |_, _| { panic!("unsupported format or >4K copy") }
                )
                .is_none()
        );
        assert!(transfer.transfer_unavailable());
        assert_eq!(transfer.last_route(), None);
    }
    let mut bo = FakeRendererBo::new(SIZE, XRGB, 1);
    let mut copied = false;
    assert!(
        transfer
            .transfer(
                &mut bo,
                &importer,
                PRIMARY,
                CompositedBufferOrigin::Foreign,
                |_, _| {
                    copied = true;
                    None
                }
            )
            .is_none()
    );
    assert!(copied);
    assert!(transfer.transfer_unavailable());
    assert!(
        transfer
            .transfer(
                &mut bo,
                &importer,
                PRIMARY,
                CompositedBufferOrigin::Foreign,
                |_, _| { panic!("recovered import") }
            )
            .is_some()
    );
    assert!(!transfer.transfer_unavailable());
    assert_eq!(transfer.last_route(), Some(CrossGpuTransfer::DmaBufImport));
}

#[test]
fn source_secure_withdrawal_invalidates_scanout_pending_and_queued_frames() {
    let frame = |id| {
        SubmittedFrame::accepted(
            id,
            vec![composed(55)],
            PresentationSubmission::default(),
            None,
            true,
        )
    };
    let mut frames = OutputFrames::default();
    frames.modeset_committed(frame(1), fixed_presentation());
    frames.committed(frame(2), SyncFence::default(), fixed_presentation());
    frames.queue(frame(3));
    assert!(frames.last_presented_secure());
    frames.withdraw_secure();
    assert!(!frames.last_presented_secure());
    // Previous-policy pending and queued buffers still retire normally but
    // neither is permitted to acknowledge a new secure presentation.
    assert!(frames.advance_scanout(2));
    assert!(!frames.last_presented_secure());
    let queued = frames.take_queued().unwrap();
    assert!(!queued.secure);
    frames.committed(queued, SyncFence::default(), fixed_presentation());
    assert!(frames.advance_scanout(3));
    assert!(!frames.last_presented_secure());
    frames.committed(frame(4), SyncFence::default(), fixed_presentation());
    assert!(frames.advance_scanout(4));
    assert!(frames.last_presented_secure());
}

#[test]
fn source_secure_transition_forces_redraw_and_rejects_stale_flip_without_scene_damage() {
    let mut f = OutputFixture::new(true, true);
    f.enable();
    f.flip(1, 1);
    f.request();
    f.draw_due();
    f.flip(2, 2);
    f.host.skip = true;
    assert_eq!(f.host.drawn, 2);
    // Locking disables promotion and forces a frame even if the scene
    // reports no pixel damage.
    f.driver.set_secure_scanout(true);
    assert!(!f.driver.last_presented_secure());
    f.draw_due();
    assert_eq!(f.host.drawn, 3);
    assert!(!f.host.attempts.last().unwrap().1);
    // Unlocking is also secure, but the earlier lock frame cannot satisfy
    // its presentation barrier. Source explicit withdrawal forces redraw.
    f.driver.withdraw_secure_presentation();
    f.flip(3, 3);
    assert!(!f.driver.last_presented_secure());
    f.draw_due();
    assert_eq!(f.host.drawn, 4);
    f.flip(4, 4);
    assert!(f.driver.last_presented_secure());
    // Redundant same-value policy update is a no-op, unlike withdrawal.
    f.driver.set_secure_scanout(true);
    assert!(f.driver.last_presented_secure());
    assert!(f.driver.scheduler().deadline().is_none());
    f.driver.set_secure_scanout(false);
    assert!(!f.driver.last_presented_secure());
    f.draw_due();
    f.flip(5, 5);
    assert!(!f.driver.last_presented_secure());
}

#[test]
fn native_runtime_reentrant_secure_withdrawal_precedes_stale_page_flip() {
    struct SecureReentrant {
        weak: Rc<RefCell<Option<WeakDrmOutputRuntime>>>,
        withdraw: Rc<Cell<bool>>,
        observed: Rc<Cell<bool>>,
        host: DrawHost,
    }
    impl OutputDrawHost for SecureReentrant {
        fn render_attempt(
            &mut self,
            req: DrawRequest,
            prepared: &mut bool,
            controller: &mut ScanoutController,
        ) -> Option<PreparedFrame> {
            if self.withdraw.replace(false) {
                let runtime = self
                    .weak
                    .borrow()
                    .as_ref()
                    .and_then(WeakDrmOutputRuntime::upgrade)
                    .unwrap();
                // Render callback runs while the driver is mutably borrowed.
                // The actual source phase invalidation must not be lost.
                runtime.withdraw_secure_presentation();
                self.observed.set(!runtime.last_presented_secure());
            }
            self.host.render_attempt(req, prepared, controller)
        }
    }
    let weak = Rc::new(RefCell::new(None));
    let withdraw = Rc::new(Cell::new(false));
    let observed = Rc::new(Cell::new(false));
    let f = NativeRuntimeFixture::new(SecureReentrant {
        weak: weak.clone(),
        withdraw: withdraw.clone(),
        observed: observed.clone(),
        host: DrawHost::default(),
    });
    weak.replace(Some(f.runtime.downgrade()));
    assert!(f.runtime.enable().unwrap());
    f.flip(1, 1);
    f.runtime.set_secure_scanout(true);
    f.drive_to_commit(2);
    f.flip(2, 2);
    assert!(f.runtime.last_presented_secure());
    withdraw.set(true);
    f.runtime.schedule_frame(Reason::Scene, false);
    f.drive_to_commit(3);
    assert!(observed.get());
    f.flip(3, 3);
    assert!(!f.runtime.last_presented_secure());
    f.drive_to_commit(4);
    f.flip(4, 4);
    assert!(f.runtime.last_presented_secure());
    f.runtime.set_secure_scanout(true);
    assert!(f.runtime.last_presented_secure());
    assert!(f.runtime.take_error().is_none());
}

#[test]
fn source_secure_scanout_session_observer_requires_new_unlock_presentation() {
    use lawn_compositor::{
        core::session_policies::{SecurePresentationRuntime, SecureScanoutPolicy},
        session::{session_controller::SessionController, session_state::SessionState},
    };
    // The actual SDR output frame core is used here; the source full
    // DisplayRuntime's HDR suspension will be the production adapter.
    struct SdrOutput(DrmOutputRuntime);
    impl SecurePresentationRuntime for SdrOutput {
        fn set_secure_scanout(&self, secure: bool) {
            self.0.set_secure_scanout(secure);
        }
        fn withdraw_secure_presentation(&self) {
            self.0.withdraw_secure_presentation();
        }
    }
    let f = NativeRuntimeFixture::new(DrawHost::default());
    let session = SessionController::new(None, None, SessionState::Active);
    let target: Rc<dyn SecurePresentationRuntime> = Rc::new(SdrOutput(f.runtime.clone()));
    let policy = SecureScanoutPolicy::new(&session);
    policy.set_runtime(Some(&target));
    let weak = f.runtime.downgrade();
    let owner = Rc::downgrade(&session);
    let _presented = f.runtime.events().connect(move |event| {
        if matches!(event, OutputFrameEvent::Presented { .. }) {
            if let (Some(output), Some(session)) = (weak.upgrade(), owner.upgrade()) {
                if output.last_presented_secure() {
                    session.notify_output_presented("test-output");
                }
            }
        }
    });
    assert!(f.runtime.enable().unwrap());
    f.flip(1, 1);
    assert!(session.request_lock());
    f.drive_to_commit(2);
    f.flip(2, 2);
    assert_eq!(session.state(), SessionState::Locked);
    // Queue a secure frame from the Locking/Locked phase.
    f.runtime.schedule_frame(Reason::Scene, false);
    f.drive_to_commit(3);
    assert!(session.request_unlock());
    assert_eq!(session.state(), SessionState::Unlocking);
    f.flip(3, 3);
    assert_eq!(session.state(), SessionState::Unlocking);
    f.drive_to_commit(4);
    f.flip(4, 4);
    assert_eq!(session.state(), SessionState::Active);
    assert!(!f.runtime.last_presented_secure());
}

struct BoundSecureHeadFixture {
    native: NativeRuntimeFixture,
    session: Rc<lawn_compositor::session::session_controller::SessionController>,
    owner: Rc<lawn_compositor::core::native_session_runtime::NativeSessionRuntime>,
    compositor: lawn_compositor::compositor::fence_watch::SurfaceDispatcher,
    native_seat: Rc<ControlledNativeSeat>,
    native_receipts: Rc<Cell<u32>>,
    _receipts: lawn_toolkit::base::signal::Subscription,
}

fn bound_secure_head_fixture(with_peer: bool) -> BoundSecureHeadFixture {
    use lawn_compositor::{
        backend::drm::{
            composited_buffer::CompositedBuffer,
            drm_output_discovery::NativeOutputConfig,
            drm_properties::Property,
            scene_output_host::{CompositedTarget, SceneDrawCallbacks, SceneDrawSettings},
            submitted_frame::CompositedFrameStorage,
        },
        compositor::{fence_watch::SurfaceDispatcher, output::Output},
        core::native_session_runtime::{NativeSessionContext, NativeSessionRuntime},
        display::{
            display_manager::DisplayManager,
            native_initial_outputs::{NativeBoundHead, NativeInitialOutputs, NativeOutputDevice},
            native_scene_output::{SceneOutputBinding, SceneOutputContext},
            output_frame_binding::FrameTokens,
        },
        input::{input_manager::InputManager, seat::Seat},
        render::{
            egl_context::EglContext, egl_render_target::EglRenderTarget, egl_renderer::EglRenderer,
        },
        scene::scene::Scene,
        session::{session_controller::SessionController, session_state::SessionState},
        wm::window_manager::WindowManager,
    };
    struct Storage;
    impl CompositedFrameStorage for Storage {}
    struct Target(Rc<RefCell<EglRenderTarget>>);
    impl CompositedTarget for Target {
        fn begin(&mut self, renderer: &mut EglRenderer) -> bool {
            renderer.begin_frame(self.0.clone())
        }
        fn finish(&mut self, renderer: &mut EglRenderer) -> (bool, Option<CompositedBuffer>) {
            let swapped = renderer.end_frame(&self.0);
            (
                swapped,
                swapped.then(|| CompositedBuffer {
                    primary: composed(55),
                    storage: Box::new(Storage),
                }),
            )
        }
    }
    // Real native frame binding, Mesa pbuffer and fd-driven mock page flips.
    // The fixture session has no credential service, host input or screen.
    let main = MainLoop::new().unwrap();
    let scene = Rc::new(Scene::default());
    scene.set_size(SIZE);
    let compositor =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let manager = Rc::new(DisplayManager::default());
    let egl = EglContext::create_surfaceless(8).unwrap();
    let target = Target(Rc::new(RefCell::new(
        EglRenderTarget::create_pbuffer(&egl, SIZE).unwrap(),
    )));
    let renderer = Rc::new(RefCell::new(EglRenderer::new(egl)));
    // A capable route with an inherited variable property must still
    // start fixed: admission bits are not a request or accepted KMS mode.
    const VRR_ENABLED: u32 = 333;
    let mut config = commit_config();
    config.crtc_properties.insert_property(
        "VRR_ENABLED",
        Property {
            id: VRR_ENABLED,
            value: 1,
            flags: drm_ffi::DRM_MODE_PROP_RANGE,
            range: Some((0, 1)),
            ..Default::default()
        },
    );
    config.connector_properties.insert_property(
        "vrr_capable",
        Property {
            id: 334,
            value: 1,
            flags: drm_ffi::DRM_MODE_PROP_RANGE | drm_ffi::DRM_MODE_PROP_IMMUTABLE,
            range: Some((0, 1)),
            ..Default::default()
        },
    );
    let (f, bound) = NativeRuntimeFixture::new_with(main, config.clone(), |driver, event_loop| {
        let bound = SceneOutputBinding::new(
            driver,
            target,
            &SceneOutputContext {
                renderer,
                scene: scene.clone(),
                manager: manager.clone(),
                compositor: compositor.clone(),
                tokens: Rc::new(FrameTokens::default()),
                event_loop,
            },
            Output {
                name: "DP-1".into(),
                display_id: "secure-head".into(),
                pixel_size: SIZE,
                logical_extent: SIZE,
                ..Default::default()
            },
            Rc::new(SceneDrawSettings::default()),
            SceneDrawCallbacks::default(),
            false,
        )
        .unwrap();
        (bound.runtime.clone(), bound)
    });
    let native_receipts = Rc::new(Cell::new(0));
    let _receipts = bound.binding.securely_presented.connect({
        let count = native_receipts.clone();
        move |_| count.set(count.get() + 1)
    });
    let outputs = Rc::new(NativeInitialOutputs::new(vec![NativeBoundHead {
        config: RefCell::new(NativeOutputConfig {
            scanout: config,
            primary_plane_id: PRIMARY,
            mode: native_test_mode(),
            modes: vec![native_test_mode()],
            name: "DP-1".into(),
            edid: vec![],
            port_path: "DP-1".into(),
            physical_size_mm: SIZE,
            subpixel: drm::control::connector::SubPixel::HorizontalRgb,
            plane_properties: plane_props(true),
            allow_hdr: false,
        }),
        carried_frame: RefCell::new(None),
        device: NativeOutputDevice {
            key: "card0".into(),
            path: "/dev/dri/card0".into(),
            driver: "fixture".into(),
            foreign_renderer: false,
            format: XRGB,
        },
        cursor_sink: Rc::new(f.runtime.clone()),
        output: bound,
    }]));
    let seat = Seat::new();
    let native_seat = Rc::new(ControlledNativeSeat::new());
    let secure = with_peer.then(|| {
        use lawn_compositor::{scene::node::Node, session::secure_container::SecureContainer};
        let root = scene
            .root()
            .add_child(Node::new("test-privacy-barrier"))
            .unwrap();
        SecureContainer::with_settings(root, f.main.event_loop(), "/dev/null".into())
    });
    let session = SessionController::new(secure, None, SessionState::Active);
    if with_peer {
        use lawn_compositor::session::secure_container::SecureOutput;
        use lawn_toolkit::base::geometry::Rect;
        // The reader-less head follows the native output path; the healthy
        // head's per-phase presentation receipt is supplied at the session
        // boundary so the dark signal alone cannot complete two-head privacy.
        session.set_outputs(
            ["secure-head", "healthy-head"]
                .into_iter()
                .enumerate()
                .map(|(index, id)| SecureOutput {
                    name: id.into(),
                    bounds: Rect::new(index as i32 * 64, 0, 64, 48),
                    scale: 1.0,
                    primary: index == 0,
                    pixel_size: SIZE,
                })
                .collect(),
        );
    }
    // The real observer registration seeds only SessionState. The native
    // policy must also read the already-current sleep flag on attach.
    session.set_sleeping(true);
    let owner = NativeSessionRuntime::attach(
        outputs,
        NativeSessionContext {
            seat: native_seat.clone(),
            session: session.clone(),
            manager,
            compositor: compositor.clone(),
            scene,
            window_manager: WindowManager::new(
                compositor.clone(),
                f.main.event_loop().clone(),
                Some(seat.clone()),
            ),
            input: InputManager::new(seat, compositor.clone(), f.main.event_loop().clone()),
            input_backend: None,
            scene_sync: None,
        },
    );
    BoundSecureHeadFixture {
        native: f,
        session,
        owner,
        compositor,
        native_seat,
        native_receipts,
        _receipts,
    }
}

#[test]
fn reader_loss_proven_dark_notifies_only_its_current_privacy_barrier() {
    use lawn_compositor::{
        backend::drm::drm_output_frames::RouteProof, session::session_state::SessionState,
    };
    // Each case has an independent head, compositor and real event loop.
    #[derive(Clone, Copy)]
    enum AfterDetach {
        Unchanged,
        TopologyInvalidated,
        RouteRetired,
        EpochRevoked,
    }
    use AfterDetach::*;
    for next in [Unchanged, TopologyInvalidated, RouteRetired, EpochRevoked] {
        let fixture = bound_secure_head_fixture(true);
        let f = &fixture.native;
        let session = &fixture.session;
        session.set_sleeping(false);
        assert!(f.runtime.enable().unwrap());
        f.flip(1, 1);
        f.writer.send(&[1, 2, 3]).unwrap();
        f.main.event_loop().dispatch().unwrap();

        // None of the explicit lock/withdraw attempts may report privacy
        // while native disable refuses every transaction.
        f.device.real_results.borrow_mut().extend([false; 8]);
        let acknowledge_peer = |epoch| {
            fixture
                .compositor
                .mutate(|tree| {
                    session.notify_output_presented_for_epoch_in_tree(tree, "healthy-head", epoch);
                })
                .unwrap()
        };
        assert!(session.request_lock());
        let locking_epoch = session.transition_epoch();
        acknowledge_peer(locking_epoch);
        f.main.event_loop().dispatch().unwrap();
        assert_eq!(session.state(), SessionState::Locking);
        assert!(!f.runtime.last_presented_secure());

        f.device.real_results.borrow_mut().clear();
        f.runtime.withdraw_secure_presentation();
        assert_eq!(
            f.runtime.inspect(|d| d.route_proof()).unwrap(),
            RouteProof::ConfirmedDark
        );
        assert!(f.runtime.last_presented_secure());
        assert!(!f.runtime.last_presented_visible_secure());
        assert_eq!(
            session.state(),
            SessionState::Locking,
            "do not reenter a session observer synchronously"
        );
        match next {
            Unchanged => {}
            TopologyInvalidated => fixture.owner.invalidate_outputs(),
            RouteRetired => f.runtime.retire_removed_device().unwrap(),
            EpochRevoked => session.withdraw_route_presentations(),
        }
        acknowledge_peer(session.transition_epoch());
        f.main.event_loop().dispatch().unwrap();
        assert_eq!(
            session.state(),
            if matches!(next, Unchanged) {
                SessionState::Locked
            } else {
                SessionState::Locking
            }
        );
        if matches!(next, Unchanged) {
            let commits_before = commits(&f.device).len();
            assert!(session.request_unlock());
            let unlocking_epoch = session.transition_epoch();
            acknowledge_peer(locking_epoch); // the prior phase is not proof
            assert_eq!(session.state(), SessionState::Unlocking);
            f.main.event_loop().dispatch().unwrap();
            assert_eq!(
                session.state(),
                SessionState::Unlocking,
                "dark cannot credit the healthy peer"
            );
            acknowledge_peer(unlocking_epoch);
            assert_eq!(
                session.state(),
                SessionState::Active,
                "fresh phase reused a current observation of darkness"
            );
            assert_eq!(
                commits(&f.device).len(),
                commits_before,
                "re-observing darkness is KMS-free"
            );
        }
        assert!(!session.auth_ui_presented());
        assert_eq!(
            fixture.native_receipts.get(),
            0,
            "dark is not a page-flip receipt"
        );
    }
}

#[test]
fn native_secure_presentation_rejects_unbound_topology_and_revoked_deferred_dark_route() {
    use lawn_compositor::{
        render::refresh_mode::RefreshMode, session::session_state::SessionState,
    };
    const VRR_ENABLED: u32 = 333;
    let fixture = bound_secure_head_fixture(false);
    let BoundSecureHeadFixture {
        native: f,
        session,
        owner,
        compositor,
        native_seat,
        native_receipts,
        _receipts,
    } = fixture;
    let gate = || {
        f.runtime
            .inspect(|driver| (driver.vrr_session_allowed(), driver.vrr_topology_allowed()))
            .unwrap()
    };
    let accepted = || {
        f.runtime
            .inspect(|driver| driver.accepted_refresh_mode())
            .unwrap()
    };
    assert!(
        f.runtime
            .inspect(|driver| driver.supports_vrr_route())
            .unwrap()
    );
    assert!(!f.runtime.inspect(|driver| driver.vrr_requested()).unwrap());
    assert_eq!(gate(), (false, true));
    assert_eq!(accepted(), None);
    session.set_sleeping(false);
    assert_eq!(gate(), (true, true));
    assert!(f.runtime.enable().unwrap());
    f.flip(1, 1);
    assert_eq!(prop(&commits(&f.device)[0].0, CRTC, VRR_ENABLED), Some(0));
    assert_eq!(accepted(), Some(RefreshMode::Fixed));

    // Monitor-only suspend has no lock/service dependency. It withdraws
    // admission without inventing a property change or needless fixed draw.
    let fixed_commits = commits(&f.device).len();
    let before_sleep = owner.configuration_authority();
    assert!(before_sleep());
    session.set_sleeping(true);
    assert!(!before_sleep());
    // A request issued in this *current* sleeping phase can park a head.
    assert!(owner.configuration_authority()());
    assert_eq!(gate(), (false, true));
    assert_eq!(accepted(), Some(RefreshMode::Fixed));
    session.set_sleeping(false);
    assert!(
        !before_sleep(),
        "awake -> sleep -> awake is not the same authority"
    );
    assert_eq!(gate(), (true, true));
    assert_eq!(commits(&f.device).len(), fixed_commits);
    assert!(session.request_lock());
    assert_eq!(gate(), (false, true));
    f.drive_to_commit(2);
    assert!(!f.runtime.last_presented_secure());
    // Monitor invalidation precedes coalesced reprobe: the actual old-route
    // secure page flip must not inherit the new session/topology epoch.
    let before_rebind = owner.configuration_authority();
    assert!(before_rebind());
    owner.invalidate_outputs();
    assert!(!before_rebind());
    assert!(
        !owner.configuration_authority()(),
        "invalidated but not rebound"
    );
    assert_eq!(gate(), (false, false));
    assert_eq!(accepted(), None);
    readiness_flip_current(&f, 2);
    assert_eq!(accepted(), None);
    assert_eq!(native_receipts.get(), 1);
    assert!(f.runtime.last_presented_visible_secure());
    assert_eq!(session.state(), SessionState::Locking);
    owner.acknowledge_secure_dark_outputs();
    assert_eq!(session.state(), SessionState::Locking);

    // The new binding of the same retained native head withdraws the old
    // frame proof and requests a fresh secure frame; locking still completes.
    owner.rebind_head_subscriptions();
    assert!(!before_rebind());
    assert!(
        owner.configuration_authority()(),
        "fresh bound secure phase"
    );
    assert_eq!(gate(), (false, true));
    assert_eq!(accepted(), None);
    assert!(!f.runtime.last_presented_secure());
    f.drive_to_commit(3);
    let reset = commits(&f.device)[2].clone();
    assert_eq!(prop(&reset.0, CRTC, VRR_ENABLED), Some(0));
    assert_eq!(reset.1, ALLOW_MODESET | FLIP_EVENT);
    // Actual blocking reset already owns scanout; its matching event
    // proves the new secure binding, never a nonexistent pending FB.
    f.raw_flip(reset.2, 3);
    assert_eq!(native_receipts.get(), 2);
    assert_eq!(session.state(), SessionState::Locked);
    assert_eq!(gate(), (false, true));
    assert_eq!(accepted(), Some(RefreshMode::Fixed));

    // A genuinely dark output cannot flip. The fresh source binding may
    // acknowledge confirmed KMS darkness, but never the invalidated one.
    assert!(session.request_unlock());
    f.runtime.disable();
    assert!(f.runtime.last_presented_secure());
    owner.invalidate_outputs();
    owner.acknowledge_secure_dark_outputs();
    assert_eq!(session.state(), SessionState::Unlocking);
    owner.rebind_head_subscriptions();
    assert_eq!(session.state(), SessionState::Active);
    assert!(!session.auth_ui_presented());
    assert_eq!(gate(), (true, true));

    // Test the real native-seat callback on the already-confirmed-dark
    // fixture route, without a host VT switch or an extra native ioctl.
    let dark_commits = commits(&f.device).len();
    native_seat.set_active(false);
    assert_eq!(gate(), (false, false));
    assert_eq!(accepted(), None);
    native_seat.set_active(true);
    assert_eq!(gate(), (true, false));
    assert_eq!(accepted(), None);
    assert_eq!(commits(&f.device).len(), dark_commits);
    owner.rebind_head_subscriptions();
    assert_eq!(gate(), (true, true));

    // A deferred acknowledgment of that dark route is no longer valid if
    // the actual output owner retires before the dispatcher can drain it.
    assert!(session.request_lock());
    assert!(f.runtime.last_presented_secure());
    let epoch = session.transition_epoch();
    compositor
        .mutate(|_| {
            owner.acknowledge_secure_dark_outputs();
            assert_eq!(session.state(), SessionState::Locking);
            f.runtime.retire_removed_device().unwrap();
            assert!(!f.runtime.last_presented_secure());
            assert_eq!(session.transition_epoch(), epoch);
        })
        .unwrap();
    assert_eq!(session.state(), SessionState::Locking);
    assert!(!session.auth_ui_presented());
    assert_eq!(accepted(), None);
    assert!(
        commits(&f.device)
            .iter()
            .all(|(req, _, _, _)| prop(req, CRTC, VRR_ENABLED) != Some(1))
    );
}

#[test]
fn native_promotion_policy_change_demotes_idle_display_and_retires_actual_client() {
    let mut f = OutputFixture::new(true, true);
    f.enable();
    f.flip(1, 1);
    let client = acquired_client();
    f.host.direct = Some(client.clone());
    f.request();
    f.draw_due();
    f.flip(2, 2);
    assert!(f.driver.frames().shows_client_buffer());
    assert!(f.driver.frames().retained_planes().unwrap()[0].is_direct_scanout());
    client.buffer().on_detach(false);
    assert!(!client.buffer().is_released());
    assert_eq!(f.driver.scheduler().deadline(), None);
    f.host.skip = true; // no new scene damage or another producer
    let before = f.driver.statistics();
    let direct_id = prop(&commits(&f.device)[1].0, PRIMARY, 1).unwrap();

    // The actual publisher policy setter must generate the only frame
    // request. Do not manually request scene damage after disabling.
    f.driver.set_direct_scanout(false);
    assert!(!f.driver.plane_promotion_enabled());
    assert!(f.driver.scheduler().deadline().is_some());
    f.draw_due();
    assert_eq!(f.host.attempts.last().unwrap().1, false);
    assert_eq!(
        f.driver.statistics().frame_plans.forced_upgrade,
        before.frame_plans.forced_upgrade + 1
    );
    assert_eq!(f.driver.frames().scanout_frame(), Some(2));
    assert_eq!(f.driver.frames().pending_frame(), Some(3));
    assert!(!client.buffer().is_released()); // accepted commit is not retirement
    assert_ne!(prop(&commits(&f.device)[2].0, PRIMARY, 1), Some(direct_id));
    f.flip(3, 3);
    assert_eq!(f.driver.frames().scanout_frame(), Some(3));
    assert!(!f.driver.frames().shows_client_buffer());
    assert!(client.buffer().is_released());
    assert_eq!(f.driver.scheduler().deadline(), None);
    f.driver.set_direct_scanout(false);
    assert_eq!(f.driver.scheduler().deadline(), None);

    // Native Vulkan's actual permanent factory restriction masks topology
    // policy changes. It must not schedule meaningless idle renders.
    let mut unsupported = OutputFixture::new(true, true);
    unsupported.driver = unsupported.driver.without_plane_promotion();
    unsupported.enable();
    unsupported.flip(1, 1);
    unsupported.request();
    unsupported.draw_due();
    unsupported.flip(2, 2);
    unsupported.host.skip = true;
    let commits_before = commits(&unsupported.device).len();
    assert_eq!(unsupported.driver.scheduler().deadline(), None);
    unsupported.driver.set_direct_scanout(false);
    unsupported.driver.set_direct_scanout(true);
    assert!(!unsupported.driver.plane_promotion_enabled());
    assert_eq!(unsupported.driver.scheduler().deadline(), None);
    assert_eq!(commits(&unsupported.device).len(), commits_before);
}

#[test]
fn output_frame_binding_preserves_prepared_backend_plane_promotion_policy() {
    use lawn_compositor::{
        compositor::{fence_watch::SurfaceDispatcher, output::Output},
        display::output_frame_binding::{FrameTokens, OutputFrameBinding},
        scene::scene::Scene,
    };

    struct PromotionHost {
        inner: DrawHost,
        client: Rc<dyn SurfaceBuffer>,
        requests: Rc<RefCell<Vec<bool>>>,
    }
    impl OutputDrawHost for PromotionHost {
        fn render_attempt(
            &mut self,
            req: DrawRequest,
            prepared: &mut bool,
            controller: &mut ScanoutController,
        ) -> Option<PreparedFrame> {
            // The ordinary frame has an actually importable mock-KMS client
            // plane; the initial modeset still uses compositor-owned storage.
            self.inner.direct = (!req.modeset).then(|| self.client.clone());
            if !req.modeset {
                self.requests.borrow_mut().push(req.allow_promotion);
            }
            self.inner.render_attempt(req, prepared, controller)
        }
    }

    for allowed in [false, true] {
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        scene.set_size(SIZE);
        let compositor =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let model = Output {
            name: "promotion-policy".into(),
            pixel_size: SIZE,
            ..Default::default()
        };
        let requests = Rc::new(RefCell::new(Vec::new()));
        let (f, _binding) = NativeRuntimeFixture::new_with(main, config(0), |mut driver, loop_| {
            // Same permanent capability restriction as the actual Vulkan
            // factory. The legacy GLES constructor defaults to supported.
            if !allowed {
                driver = driver.without_plane_promotion();
            }
            let runtime = DrmOutputRuntime::new(
                driver,
                PromotionHost {
                    inner: DrawHost::default(),
                    client: buffer(XRGB, 0, 1),
                    requests: requests.clone(),
                },
                loop_,
            );
            let binding = OutputFrameBinding::new(
                compositor,
                &runtime,
                model,
                Rc::new(FrameTokens::default()),
                false,
            )
            .unwrap();
            (runtime, binding)
        });
        assert_eq!(
            f.runtime.inspect(|d| d.plane_promotion_enabled()).unwrap(),
            allowed
        );
        assert!(f.runtime.enable().unwrap());
        f.flip(1, 1);
        assert!(requests.borrow().is_empty());
        // NativeOutputPublisher sets this same topology policy at publish/
        // hotplug. An initially unsupported backend must stay unsupported
        // after a sole-primary topology flips the requested policy true.
        f.runtime.update(|d| d.set_direct_scanout(false)).unwrap();
        assert!(!f.runtime.inspect(|d| d.plane_promotion_enabled()).unwrap());
        f.runtime.update(|d| d.set_direct_scanout(true)).unwrap();
        assert_eq!(
            f.runtime.inspect(|d| d.plane_promotion_enabled()).unwrap(),
            allowed
        );
        f.runtime.schedule_frame(Reason::Scene, false);
        f.drive_to_commit(2);
        assert_eq!(*requests.borrow(), [allowed]);
        // The recording DRM controller actually TEST_ONLY/imports/commits
        // the eligible plane only when the prepared backend permits it.
        assert_eq!(
            f.runtime
                .inspect(|d| d.statistics().direct_scanout_frames)
                .unwrap(),
            u64::from(allowed)
        );
        assert_eq!(
            f.runtime
                .inspect(|d| d.frames().retained_planes().unwrap()[0].is_direct_scanout())
                .unwrap(),
            allowed
        );
        assert_eq!(
            f.device
                .events()
                .iter()
                .any(|event| matches!(event, Event::Prime)),
            allowed
        );
        assert_eq!(commits(&f.device).len(), 2);
        let fb = prop(&commits(&f.device)[1].0, PRIMARY, 1).unwrap();
        if allowed {
            assert_ne!(
                fb, 57,
                "actual mock client framebuffer replaces composition"
            );
        } else {
            assert_eq!(
                fb, 57,
                "no unqualified client plane can replace composition"
            );
        }
        f.flip(2, 2);
    }
}

#[test]
fn source_bound_outputs_route_local_generations_to_distinct_surface_callbacks() {
    use lawn_compositor::{
        compositor::{
            fence_watch::SurfaceDispatcher,
            output::{Output, OutputView},
            shm_pool::ShmPool,
        },
        display::output_frame_binding::{FrameTokens, OutputFrameBinding},
        render::texture::PixelFormat,
        scene::scene::Scene,
    };
    use lawn_toolkit::base::geometry::Point;
    use std::rc::Weak;

    struct BoundHost {
        binding: Rc<RefCell<Option<Weak<OutputFrameBinding>>>>,
        host: DrawHost,
    }
    impl OutputDrawHost for BoundHost {
        fn render_attempt(
            &mut self,
            req: DrawRequest,
            prepared: &mut bool,
            controller: &mut ScanoutController,
        ) -> Option<PreparedFrame> {
            if !*prepared {
                self.binding
                    .borrow()
                    .as_ref()
                    .and_then(Weak::upgrade)
                    .expect("bound output")
                    .submit_prepared_frame(req.frame)
                    .unwrap();
            }
            self.host.render_attempt(req, prepared, controller)
        }
    }
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    scene.set_size(Size::new(200, 100));
    let compositor =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let fd = rustix::fs::memfd_create("lawn-output-frame-tokens", rustix::fs::MemfdFlags::CLOEXEC)
        .unwrap();
    rustix::fs::ftruncate(&fd, 256).unwrap();
    let pool = ShmPool::create(fd, 256).unwrap();
    let buffer: Rc<dyn SurfaceBuffer> = Rc::new(
        pool.create_buffer(Size::new(8, 8), 0, 32, PixelFormat::Bgra8888)
            .unwrap(),
    );
    let mut models = [Output::default(), Output::default()];
    for (index, model) in models.iter_mut().enumerate() {
        model.pixel_size = Size::new(100, 100);
        model.position = Point::new(index as i32 * 100, 0);
        model.name = format!("output-{index}");
        model.display_id = format!("native-{index}");
    }
    let callbacks = [Rc::new(Cell::new(0)), Rc::new(Cell::new(0))];
    let ids = compositor
        .mutate(|tree| {
            tree.set_output_views(
                models
                    .iter()
                    .map(|model| OutputView {
                        id: model.display_id.clone(),
                        bounds: model.logical_bounds(),
                        scale: model.scale,
                        wayland_name: model.name.clone(),
                    })
                    .collect(),
            );
            [0, 1].map(|index| {
                let id = tree.create_surface();
                tree.set_surface_position(id, Point::new(index as i32 * 100, 5));
                let s = tree.surface_mut(id).unwrap();
                s.attach(Some(&buffer), Point::default());
                let count = callbacks[index].clone();
                s.request_frame_callback(move |when| {
                    if when.is_some() {
                        count.set(count.get() + 1);
                    }
                });
                tree.commit(id);
                id
            })
        })
        .unwrap();
    let allocator = Rc::new(FrameTokens::default());
    let slots = [Rc::new(RefCell::new(None)), Rc::new(RefCell::new(None))];
    let fixtures = slots.each_ref().map(|slot| {
        NativeRuntimeFixture::new(BoundHost {
            binding: slot.clone(),
            host: DrawHost::default(),
        })
    });
    let bindings = [0, 1].map(|index| {
        let binding = OutputFrameBinding::new(
            compositor.clone(),
            &fixtures[index].runtime,
            models[index].clone(),
            allocator.clone(),
            false,
        )
        .unwrap();
        slots[index].replace(Some(Rc::downgrade(&binding)));
        binding
    });
    let drawn = Rc::new(RefCell::new(Vec::new()));
    let presented = Rc::new(RefCell::new(Vec::new()));
    let discarded = Rc::new(RefCell::new(Vec::new()));
    let _draw = bindings.each_ref().map(|binding| {
        let drawn = drawn.clone();
        binding
            .output_drawn
            .connect(move |token| drawn.borrow_mut().push(token))
    });
    let _present = bindings.each_ref().map(|binding| {
        let presented = presented.clone();
        binding
            .output_presented
            .connect(move |(token, _)| presented.borrow_mut().push(token))
    });
    let _discard = bindings.each_ref().map(|binding| {
        let discarded = discarded.clone();
        binding
            .output_discarded
            .connect(move |token| discarded.borrow_mut().push(token))
    });

    // Both outputs use local frame 1, but the source global generation
    // distinguishes their surfaces. Callback done is at Drawn, before flip.
    assert!(fixtures[0].runtime.enable().unwrap());
    assert_eq!(callbacks[0].get(), 1);
    assert_eq!(callbacks[1].get(), 0);
    assert!(fixtures[1].runtime.enable().unwrap());
    assert_eq!(callbacks[1].get(), 1);
    assert_eq!(*drawn.borrow(), [1, 2]);
    assert!(presented.borrow().is_empty());
    fixtures[1].flip(1, 1);
    fixtures[0].flip(1, 1);
    assert_eq!(*presented.borrow(), [2, 1]);

    // Failed submission must restore committed callbacks without completing
    // them; the next real frame can then deliver once.
    compositor
        .mutate(|tree| {
            let count = callbacks[0].clone();
            tree.surface_mut(ids[0])
                .unwrap()
                .request_frame_callback(move |when| {
                    if when.is_some() {
                        count.set(count.get() + 1);
                    }
                });
            tree.commit(ids[0]);
        })
        .unwrap();
    fixtures[0]
        .device
        .real_results
        .borrow_mut()
        .extend([false, false]);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    while discarded.borrow().is_empty() {
        assert!(std::time::Instant::now() < deadline);
        fixtures[0].main.event_loop().dispatch().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert_eq!(*discarded.borrow(), [3]);
    assert_eq!(callbacks[0].get(), 1);
    fixtures[0].runtime.schedule_frame(Reason::Surface, false);
    while callbacks[0].get() != 2 {
        assert!(std::time::Instant::now() < deadline);
        fixtures[0].main.event_loop().dispatch().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    assert_eq!(*drawn.borrow(), [1, 2, 4]);
    assert_eq!(callbacks[1].get(), 1);
}

#[test]
fn native_frame_callback_survives_nested_discard_and_terminal_output_binding() {
    use lawn_compositor::{
        compositor::{
            fence_watch::SurfaceDispatcher,
            output::{Output, OutputView},
        },
        display::output_frame_binding::{FrameTokens, OutputFrameBinding},
        scene::scene::Scene,
        wayland::protocols::{
            ProtocolState, wl_compositor::create_compositor_global, wl_shm::create_shm_global,
        },
    };
    use lawn_toolkit::base::geometry::Point;
    use std::{
        rc::Weak,
        sync::mpsc,
        thread,
        time::{Duration, Instant},
    };
    use wayland_client::{
        Connection, Dispatch, QueueHandle,
        globals::{GlobalListContents, registry_queue_init},
        protocol::{
            wl_buffer, wl_callback, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_surface,
        },
    };

    #[derive(Default)]
    struct ClientState(Vec<u32>);
    impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for ClientState {
        fn event(
            _: &mut Self,
            _: &wl_registry::WlRegistry,
            _: wl_registry::Event,
            _: &GlobalListContents,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    macro_rules! ignore_events {
        ($module:ident, $resource:ident) => {
            impl Dispatch<$module::$resource, ()> for ClientState {
                fn event(
                    _: &mut Self,
                    _: &$module::$resource,
                    _: $module::Event,
                    _: &(),
                    _: &Connection,
                    _: &QueueHandle<Self>,
                ) {
                }
            }
        };
    }
    ignore_events!(wl_compositor, WlCompositor);
    ignore_events!(wl_surface, WlSurface);
    ignore_events!(wl_shm, WlShm);
    ignore_events!(wl_shm_pool, WlShmPool);
    ignore_events!(wl_buffer, WlBuffer);
    impl Dispatch<wl_callback::WlCallback, ()> for ClientState {
        fn event(
            state: &mut Self,
            _: &wl_callback::WlCallback,
            event: wl_callback::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let wl_callback::Event::Done { callback_data } = event {
                state.0.push(callback_data);
            }
        }
    }

    struct BoundHost {
        binding: Rc<RefCell<Option<Weak<OutputFrameBinding>>>>,
        host: DrawHost,
    }
    impl OutputDrawHost for BoundHost {
        fn render_attempt(
            &mut self,
            req: DrawRequest,
            prepared: &mut bool,
            controller: &mut ScanoutController,
        ) -> Option<PreparedFrame> {
            if !*prepared {
                self.binding
                    .borrow()
                    .as_ref()
                    .and_then(Weak::upgrade)
                    .unwrap()
                    .submit_prepared_frame(req.frame)
                    .unwrap();
            }
            self.host.render_attempt(req, prepared, controller)
        }
    }

    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    scene.set_size(Size::new(SIZE.width * 2, SIZE.height));
    let compositor =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let models = [0, 1].map(|i| Output {
        name: format!("callback-head-{i}"),
        display_id: format!("callback-head-{i}"),
        pixel_size: SIZE,
        position: Point::new(i * SIZE.width, 0),
        ..Default::default()
    });
    compositor
        .mutate(|tree| {
            tree.set_output_views(
                models
                    .iter()
                    .map(|model| OutputView {
                        id: model.display_id.clone(),
                        wayland_name: model.name.clone(),
                        scale: model.scale,
                        bounds: model.logical_bounds(),
                    })
                    .collect(),
            );
        })
        .unwrap();
    let server = ProtocolState::create_server(compositor.clone(), false).unwrap();
    create_compositor_global(&server.handle());
    create_shm_global(&server.handle());
    let (server_socket, client_socket) = UnixStream::pair().unwrap();
    server.insert_client(server_socket).unwrap();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let connection = Connection::from_socket(client_socket).unwrap();
        let (globals, mut queue) = registry_queue_init::<ClientState>(&connection).unwrap();
        let qh = queue.handle();
        let comp: wl_compositor::WlCompositor = globals.bind(&qh, 4..=4, ()).unwrap();
        let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ()).unwrap();
        let fd =
            rustix::fs::memfd_create("lawn-output-callback-loss", rustix::fs::MemfdFlags::CLOEXEC)
                .unwrap();
        rustix::fs::ftruncate(&fd, 256).unwrap();
        let pool = shm.create_pool(fd.as_fd(), 256, &qh, ());
        let buffer = pool.create_buffer(0, 8, 8, 32, wl_shm::Format::Argb8888, &qh, ());
        let surface = comp.create_surface(&qh, ());
        surface.attach(Some(&buffer), 0, 0);
        let _callback = surface.frame(&qh, ());
        surface.commit();
        let mut state = ClientState::default();
        for _ in 0..4 {
            queue.roundtrip(&mut state).unwrap();
            tx.send(state.0.clone()).unwrap();
            permit.recv().unwrap();
        }
    });
    let receive = || {
        let end = Instant::now() + Duration::from_secs(3);
        loop {
            match rx.try_recv() {
                Ok(value) => return value,
                Err(mpsc::TryRecvError::Disconnected) => {
                    panic!("isolated Wayland frame client disconnected")
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
            assert!(Instant::now() < end, "native frame callback wire deadline");
            server.dispatch(Duration::ZERO).unwrap();
            server.flush().unwrap();
            thread::yield_now();
        }
    };
    assert!(receive().is_empty());
    let id = server
        .with_state(|s| s.surface_resources.surfaces()[0])
        .unwrap();
    // The actual client surface straddles both heads, so either output can
    // service its commit, but only its exact current global token may do so.
    compositor
        .mutate(|tree| {
            tree.reparent_surface_node(id, Some(&scene.root().reference()));
            tree.set_surface_position(id, Point::new(SIZE.width - 4, 5));
        })
        .unwrap();
    let callback_counts = || {
        compositor.read(|tree| {
            let surface = tree.surface(id).unwrap();
            (
                surface.committed_frame_callback_count(),
                surface.in_flight_frame_callback_count(),
            )
        })
    };
    assert_eq!(callback_counts(), (1, 0));

    let allocator = Rc::new(FrameTokens::default());
    let first = NativeRuntimeFixture::new(DrawHost::default());
    let old = OutputFrameBinding::new(
        compositor.clone(),
        &first.runtime,
        models[0].clone(),
        allocator.clone(),
        false,
    )
    .unwrap();
    let slot = Rc::new(RefCell::new(None));
    let surviving = NativeRuntimeFixture::new(BoundHost {
        binding: slot.clone(),
        host: DrawHost::default(),
    });
    let remaining = OutputFrameBinding::new(
        compositor.clone(),
        &surviving.runtime,
        models[1].clone(),
        allocator,
        false,
    )
    .unwrap();
    slot.replace(Some(Rc::downgrade(&remaining)));
    let discarded = Rc::new(RefCell::new(Vec::new()));
    let _discard = old.output_discarded.connect({
        let discarded = discarded.clone();
        move |token| discarded.borrow_mut().push(token)
    });
    let repaint = Rc::new(Cell::new(0));
    let _repaint = compositor.read(|tree| {
        tree.repaint_needed.connect({
            let repaint = repaint.clone();
            move |_| repaint.set(repaint.get() + 1)
        })
    });

    // Prepare the exact source callback before the first native modeset.
    // Reject both actual recording-KMS commits while the tree is borrowed;
    // ordinary Discarded must defer rather than lose its generation.
    let failed_token = old.submit_prepared_frame(1).unwrap();
    assert_eq!(callback_counts(), (0, 1));
    first
        .device
        .real_results
        .borrow_mut()
        .extend([false, false]);
    compositor
        .mutate(|tree| {
            assert!(!first.runtime.enable().unwrap());
            assert_eq!(
                tree.surface(id).unwrap().in_flight_frame_callback_count(),
                1
            );
        })
        .unwrap();
    assert_eq!(
        first
            .runtime
            .inspect(|d| d.statistics().kms_commits)
            .unwrap(),
        0
    );
    assert_eq!(*discarded.borrow(), [failed_token]);
    assert_eq!(
        callback_counts(),
        (1, 0),
        "nested discard restores actual pending callback"
    );
    assert_eq!(repaint.get(), 1);

    // A subsequent prepared frame never reaches its output's event loop
    // before the binding owner dies. No Done is manufactured by Drop.
    let retired_token = old.submit_prepared_frame(2).unwrap();
    assert_ne!(retired_token, failed_token);
    assert_eq!(callback_counts(), (0, 1));
    let retired = Rc::downgrade(&old);
    compositor
        .mutate(move |tree| {
            drop(first);
            drop(old);
            assert!(retired.upgrade().is_none());
            assert_eq!(
                tree.surface(id).unwrap().in_flight_frame_callback_count(),
                1
            );
        })
        .unwrap();
    assert_eq!(*discarded.borrow(), [failed_token, retired_token]);
    assert_eq!(
        callback_counts(),
        (1, 0),
        "retired output restores its exact frame callback"
    );
    assert_eq!(repaint.get(), 2);
    go.send(()).unwrap();
    assert!(receive().is_empty());

    // Only the surviving output's actual accepted recording-KMS Drawn
    // event may complete the source callback on the real Wayland peer.
    assert!(surviving.runtime.enable().unwrap());
    assert_eq!(
        surviving
            .runtime
            .inspect(|d| d.statistics().kms_commits)
            .unwrap(),
        1
    );
    go.send(()).unwrap();
    assert_eq!(receive().len(), 1);
    surviving.flip(1, 1);
    drop(remaining);
    go.send(()).unwrap();
    assert_eq!(receive().len(), 1);
    assert_eq!(callback_counts(), (0, 0));
    go.send(()).unwrap();
    client.join().unwrap();
}

#[test]
#[allow(unsafe_code)]
fn source_output_prepare_renders_real_shm_pixels_and_native_frame_feedback() {
    use glow::HasContext;
    use lawn_compositor::{
        compositor::{
            fence_watch::SurfaceDispatcher,
            output::{Output, OutputView},
            shm_pool::ShmPool,
        },
        display::output_frame_binding::{
            FrameTokens, OutputFrameBinding, OutputRenderColor, render_context,
        },
        render::{
            egl_context::EglContext, egl_render_target::EglRenderTarget, egl_renderer::EglRenderer,
            renderer::Renderer, texture::PixelFormat,
        },
        scene::scene::Scene,
    };
    use lawn_toolkit::base::geometry::Point;
    use std::{io::Write, rc::Weak};
    struct GlHost {
        binding: Rc<RefCell<Option<Weak<OutputFrameBinding>>>>,
        scene: Rc<Scene>,
        model: Output,
        context: Rc<EglContext>,
        renderer: EglRenderer,
        target: Rc<RefCell<EglRenderTarget>>,
        captured: Rc<RefCell<Vec<[u8; 4]>>>,
        prepared_presentation: PresentationSubmission,
        host: DrawHost,
    }
    impl OutputDrawHost for GlHost {
        fn begin_frame(&mut self, sample_time: i64) -> bool {
            self.binding
                .borrow()
                .as_ref()
                .and_then(Weak::upgrade)
                .unwrap()
                .begin_frame(&self.scene, sample_time, false, false)
        }
        fn render_attempt(
            &mut self,
            req: DrawRequest,
            prepared: &mut bool,
            controller: &mut ScanoutController,
        ) -> Option<PreparedFrame> {
            if !*prepared {
                self.renderer
                    .set_output_context(render_context(&self.model, 0));
                assert!(self.renderer.begin_frame(self.target.clone()));
                self.renderer.state_mut().presentation_submission =
                    Some(PresentationSubmission::default());
                let binding = self
                    .binding
                    .borrow()
                    .as_ref()
                    .and_then(Weak::upgrade)
                    .unwrap();
                let token = binding
                    .prepare_renderer(
                        req.frame,
                        req.sample_time,
                        &self.scene,
                        &mut self.renderer,
                        OutputRenderColor::default(),
                    )
                    .unwrap();
                assert_eq!(
                    self.renderer.state().output_context(),
                    &render_context(&self.model, token)
                );
                binding.render_scene(&self.scene, &mut self.renderer);
                // SAFETY: Mesa pbuffer is current in this actual renderer
                // frame, and the four-byte pixel destination is owned.
                let mut pixel = [0; 4];
                let gl = self.context.gl().unwrap();
                unsafe {
                    gl.read_pixels(
                        6,
                        SIZE.height - 5 - 1,
                        1,
                        1,
                        glow::RGBA,
                        glow::UNSIGNED_BYTE,
                        glow::PixelPackData::Slice(Some(&mut pixel)),
                    );
                    assert_eq!(gl.get_error(), glow::NO_ERROR);
                }
                self.captured.borrow_mut().push(pixel);
                self.prepared_presentation = self
                    .renderer
                    .state_mut()
                    .presentation_submission
                    .take()
                    .unwrap();
                assert!(self.renderer.end_frame(&self.target));
            }
            let mut frame = self.host.render_attempt(req, prepared, controller)?;
            frame.presentation = self.prepared_presentation.clone();
            Some(frame)
        }
        fn presentation_submitted(&mut self, submission: &PresentationSubmission) {
            self.binding
                .borrow()
                .as_ref()
                .and_then(Weak::upgrade)
                .unwrap()
                .presentation_submitted(submission)
                .unwrap();
        }
    }
    let main = MainLoop::new().unwrap();
    let scene = Rc::new(Scene::default());
    scene.set_size(Size::new(SIZE.width * 2, SIZE.height));
    let compositor =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let model = Output {
        name: "real-egl-output".into(),
        display_id: "egl-output".into(),
        pixel_size: SIZE,
        position: Point::new(SIZE.width, 0),
        ..Default::default()
    };
    let mut file = std::fs::File::from(
        rustix::fs::memfd_create("lawn-output-pixel", rustix::fs::MemfdFlags::CLOEXEC).unwrap(),
    );
    let pixels = [0u8, 0, 255, 255].repeat(8 * 8);
    file.write_all(&pixels).unwrap();
    let pool = ShmPool::create(file.into(), pixels.len() as i32).unwrap();
    let buffer: Rc<dyn SurfaceBuffer> = Rc::new(
        pool.create_buffer(Size::new(8, 8), 0, 32, PixelFormat::Bgra8888)
            .unwrap(),
    );
    let done = Rc::new(Cell::new(0));
    let feedback = Rc::new(RefCell::new(Vec::new()));
    let id = compositor
        .mutate(|tree| {
            tree.set_output_views(vec![OutputView {
                id: model.display_id.clone(),
                wayland_name: model.name.clone(),
                scale: model.scale,
                bounds: model.logical_bounds(),
            }]);
            let id = tree.create_surface();
            tree.set_surface_position(id, Point::new(SIZE.width + 6, 5));
            let surface = tree.surface_mut(id).unwrap();
            surface.attach(Some(&buffer), Point::default());
            let done = done.clone();
            surface.request_frame_callback(move |time| {
                if time.is_some() {
                    done.set(done.get() + 1);
                }
            });
            let feedback = feedback.clone();
            surface.request_presentation_callback(move |result| {
                feedback.borrow_mut().push(result.valid())
            });
            tree.commit(id);
            id
        })
        .unwrap();
    let context = EglContext::create_surfaceless(8).unwrap();
    let target = Rc::new(RefCell::new(
        EglRenderTarget::create_pbuffer(&context, SIZE).unwrap(),
    ));
    let renderer = EglRenderer::new(context.clone());
    let slot = Rc::new(RefCell::new(None));
    let captured = Rc::new(RefCell::new(Vec::new()));
    let f = NativeRuntimeFixture::new(GlHost {
        binding: slot.clone(),
        scene: scene.clone(),
        model: model.clone(),
        context,
        renderer,
        target,
        captured: captured.clone(),
        prepared_presentation: PresentationSubmission::default(),
        host: DrawHost::default(),
    });
    let binding = OutputFrameBinding::new(
        compositor.clone(),
        &f.runtime,
        model,
        Rc::new(FrameTokens::default()),
        false,
    )
    .unwrap();
    slot.replace(Some(Rc::downgrade(&binding)));
    let timestamps = Rc::new(RefCell::new(Vec::new()));
    let copy = timestamps.clone();
    let _started = compositor
        .frame_started()
        .connect(move |time| copy.borrow_mut().push(time));
    assert!(f.runtime.enable().unwrap());
    assert_eq!(*captured.borrow(), [[255, 0, 0, 255]]);
    assert_eq!(done.get(), 1);
    assert!(feedback.borrow().is_empty());
    f.flip(1, 1);
    assert_eq!(*feedback.borrow(), [true]);
    assert!(!binding.begin_frame(&scene, 123_500_000, false, false));
    assert_eq!(*timestamps.borrow(), [123.5]);
    assert!(binding.begin_frame(&scene, 124_000_000, true, false));
    assert!(binding.begin_frame(&scene, 124_500_000, false, true));
    compositor
        .mutate(|tree| {
            let done = done.clone();
            tree.surface_mut(id)
                .unwrap()
                .request_frame_callback(move |time| {
                    if time.is_some() {
                        done.set(done.get() + 1);
                    }
                });
            tree.commit(id);
        })
        .unwrap();
    f.drive_to_commit(2);
    assert_eq!(done.get(), 2);
    assert_eq!(*captured.borrow(), [[255, 0, 0, 255], [255, 0, 0, 255]]);
    f.flip(2, 2);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SceneDrawFixtureMode {
    Precommitted,
    Producer,
    EmptyCommits,
    RejectedColorBlob,
}

#[test]
fn source_scene_draw_host_renders_native_frame_and_presented_feedback() {
    source_scene_draw_host_fixture(SceneDrawFixtureMode::Precommitted);
}

#[test]
fn source_scene_draw_host_produces_content_before_upload_and_submit() {
    source_scene_draw_host_fixture(SceneDrawFixtureMode::Producer);
}

#[test]
fn source_scene_draw_host_empty_commits_do_not_schedule_output_work() {
    source_scene_draw_host_fixture(SceneDrawFixtureMode::EmptyCommits);
}

#[test]
fn source_output_color_cursor_waits_for_observed_neutral_crtc_after_refused_clear() {
    source_scene_draw_host_fixture(SceneDrawFixtureMode::RejectedColorBlob);
}

#[allow(unsafe_code)]
fn source_scene_draw_host_fixture(mode: SceneDrawFixtureMode) {
    use glow::HasContext;
    use lawn_compositor::{
        backend::drm::{
            composited_buffer::CompositedBuffer,
            drm_cursor::DrmCursor,
            scene_output_host::{CompositedTarget, SceneDrawCallbacks, SceneDrawSettings},
            submitted_frame::CompositedFrameStorage,
        },
        compositor::{
            fence_watch::SurfaceDispatcher,
            output::{Output, OutputView},
            shm_pool::ShmPool,
        },
        display::{
            display_manager::DisplayManager,
            native_scene_output::{SceneOutputBinding, SceneOutputContext},
            output_frame_binding::FrameTokens,
        },
        render::{
            cursor_sink::{CursorImage, CursorSink},
            egl_context::EglContext,
            egl_render_target::EglRenderTarget,
            egl_renderer::EglRenderer,
            renderer::Renderer,
            texture::PixelFormat,
        },
        scene::scene::Scene,
    };
    use lawn_toolkit::base::geometry::Point;
    use std::io::Write;
    let produce_first = mode == SceneDrawFixtureMode::Producer;
    struct Storage;
    impl CompositedFrameStorage for Storage {}
    struct PbufferTarget {
        context: Rc<EglContext>,
        target: Rc<RefCell<EglRenderTarget>>,
        captured: Rc<RefCell<Vec<[u8; 4]>>>,
    }
    impl CompositedTarget for PbufferTarget {
        fn begin(&mut self, renderer: &mut EglRenderer) -> bool {
            renderer.begin_frame(self.target.clone())
        }
        fn finish(&mut self, renderer: &mut EglRenderer) -> (bool, Option<CompositedBuffer>) {
            // SAFETY: EGL pbuffer current, destination one owned RGBA pixel.
            let mut pixel = [0; 4];
            let gl = self.context.gl().unwrap();
            unsafe {
                gl.read_pixels(
                    6,
                    SIZE.height - 5 - 1,
                    1,
                    1,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelPackData::Slice(Some(&mut pixel)),
                );
                assert_eq!(gl.get_error(), glow::NO_ERROR);
            }
            self.captured.borrow_mut().push(pixel);
            if !renderer.end_frame(&self.target) {
                return (false, None);
            }
            (
                true,
                Some(CompositedBuffer {
                    primary: composed(55),
                    storage: Box::new(Storage),
                }),
            )
        }
    }
    let main = MainLoop::new().unwrap();
    let scene = Rc::new(Scene::default());
    scene.set_size(Size::new(SIZE.width * 2, SIZE.height));
    let compositor =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let model = Output {
        name: "real-egl-output".into(),
        display_id: "egl-output".into(),
        pixel_size: SIZE,
        position: Point::new(SIZE.width, 0),
        ..Default::default()
    };
    let mut file = std::fs::File::from(
        rustix::fs::memfd_create("lawn-output-pixel", rustix::fs::MemfdFlags::CLOEXEC).unwrap(),
    );
    let pixels = [0u8, 0, 255, 255].repeat(8 * 8);
    file.write_all(&pixels).unwrap();
    let pool = ShmPool::create(file.into(), pixels.len() as i32).unwrap();
    let buffer: Rc<dyn SurfaceBuffer> = Rc::new(
        pool.create_buffer(Size::new(8, 8), 0, 32, PixelFormat::Bgra8888)
            .unwrap(),
    );
    let done = Rc::new(Cell::new(0));
    let feedback = Rc::new(RefCell::new(Vec::new()));
    let id = compositor
        .mutate(|tree| {
            tree.set_output_views(vec![OutputView {
                id: model.display_id.clone(),
                wayland_name: model.name.clone(),
                scale: model.scale,
                bounds: model.logical_bounds(),
            }]);
            let id = tree.create_surface();
            tree.set_surface_position(id, Point::new(SIZE.width + 6, 5));
            if !produce_first {
                let surface = tree.surface_mut(id).unwrap();
                surface.attach(Some(&buffer), Point::default());
                let done = done.clone();
                surface.request_frame_callback(move |time| {
                    if time.is_some() {
                        done.set(done.get() + 1);
                    }
                });
                let feedback = feedback.clone();
                surface.request_presentation_callback(move |result| {
                    feedback.borrow_mut().push(result.valid())
                });
                tree.commit(id);
            }
            id
        })
        .unwrap();
    let context = EglContext::create_surfaceless(8).unwrap();
    let target = Rc::new(RefCell::new(
        EglRenderTarget::create_pbuffer(&context, SIZE).unwrap(),
    ));
    let renderer = Rc::new(RefCell::new(EglRenderer::new(context.clone())));
    let captured = Rc::new(RefCell::new(Vec::new()));
    let untinted = Rc::new(RefCell::<Vec<[u8; 4]>>::new(Vec::new()));
    let cursor_tints = Rc::new(RefCell::new(Vec::new()));
    let native_cursor = Rc::new(RecordingNativeCursor::default());
    let produced = Rc::new(Cell::new(0));
    let pending = Rc::new(Cell::new(produce_first));
    let native_color_config = if mode == SceneDrawFixtureMode::RejectedColorBlob {
        native_cursor.immediate.set(true);
        commit_config()
    } else {
        no_color_config()
    };
    let (f, bound) =
        NativeRuntimeFixture::new_with(main, native_color_config, |mut driver, event_loop| {
            driver.install_cursor(DrmCursor::create(native_cursor.clone(), CRTC));
            let bound = SceneOutputBinding::new(
                driver,
                PbufferTarget {
                    context,
                    target,
                    captured: captured.clone(),
                },
                &SceneOutputContext {
                    renderer: renderer.clone(),
                    scene: scene.clone(),
                    manager: Rc::new(DisplayManager::default()),
                    compositor: compositor.clone(),
                    tokens: Rc::new(FrameTokens::default()),
                    event_loop,
                },
                model,
                Rc::new(SceneDrawSettings::default()),
                SceneDrawCallbacks {
                    producer_pending: Some(Rc::new({
                        let pending = pending.clone();
                        move |_| pending.get()
                    })),
                    produce_content: Some(Rc::new({
                        let pending = pending.clone();
                        let produced = produced.clone();
                        let buffer = buffer.clone();
                        let done = done.clone();
                        let feedback = feedback.clone();
                        move |tree, renderer| {
                            assert!(renderer.in_frame());
                            produced.set(produced.get() + 1);
                            if pending.replace(false) {
                                let surface = tree.surface_mut(id).unwrap();
                                surface.attach(Some(&buffer), Point::default());
                                let done = done.clone();
                                surface.request_frame_callback(move |time| {
                                    if time.is_some() {
                                        done.set(done.get() + 1);
                                    }
                                });
                                let feedback = feedback.clone();
                                surface.request_presentation_callback(move |result| {
                                    feedback.borrow_mut().push(result.valid())
                                });
                                tree.commit(id);
                            }
                        }
                    })),
                    output_rendered: Some(Rc::new({
                        let untinted = untinted.clone();
                        move |renderer| {
                            // SAFETY: source capture callback runs on the current
                            // EGL output before applying the software color tint.
                            let mut pixel = [0; 4];
                            let gl = renderer.context().gl().unwrap();
                            unsafe {
                                gl.read_pixels(
                                    6,
                                    SIZE.height - 5 - 1,
                                    1,
                                    1,
                                    glow::RGBA,
                                    glow::UNSIGNED_BYTE,
                                    glow::PixelPackData::Slice(Some(&mut pixel)),
                                );
                                assert_eq!(gl.get_error(), glow::NO_ERROR);
                            }
                            untinted.borrow_mut().push(pixel);
                        }
                    })),
                    cursor_tint: Some(Rc::new({
                        let cursor_tints = cursor_tints.clone();
                        move |color| cursor_tints.borrow_mut().push(color)
                    })),
                    ..Default::default()
                },
                false,
            )
            .unwrap();
            (bound.runtime.clone(), bound)
        });
    let binding = bound.binding.clone();
    let timestamps = Rc::new(RefCell::new(Vec::new()));
    let copy = timestamps.clone();
    let _started = compositor
        .frame_started()
        .connect(move |time| copy.borrow_mut().push(time));
    assert!(captured.borrow().is_empty());
    assert!(f.runtime.enable().unwrap());
    assert_eq!(*captured.borrow(), [[255, 0, 0, 255]]);
    assert_eq!(produced.get(), 1);
    assert!(!pending.get());
    assert_eq!(done.get(), 1);
    assert!(feedback.borrow().is_empty());
    f.flip(1, 1);
    assert!(f.runtime.set_cursor_image(CursorImage {
        pixels: &[255; 16],
        size: Size::new(2, 2),
        stride: 8,
        hotspot: Point::default(),
    }));
    assert_eq!(native_cursor.last_pixel(), [255; 4]);
    assert_eq!(*feedback.borrow(), [true]);
    if mode == SceneDrawFixtureMode::RejectedColorBlob {
        // This device permits immediate cursor ioctls even with a pending
        // flip. Keep a visible, untinted hardware cursor under the old CTM.
        f.runtime.set_color_transform(WARM);
        f.drive_to_commit(2);
        f.flip(2, 2);
        let front = native_cursor.accepted_handle.get();
        assert_ne!(front, 0);
        assert!(prop(&commits(&f.device)[1].0, CRTC, CTM).unwrap() > 0);
        f.device.fail_blob.set(true);
        f.device
            .real_results
            .borrow_mut()
            .extend([false, false, true]);
        let dim = ColorTransform {
            red: 0.5,
            ..Default::default()
        };
        f.runtime.set_color_transform(dim);
        f.drive_to_commit(4);
        assert_eq!(native_cursor.accepted_handle.get(), front);
        assert_eq!(native_cursor.last_pixel(), [255; 4]);
        f.drive_to_commit(5);
        let clear = commits(&f.device)[4].clone();
        assert_eq!(prop(&clear.0, CRTC, CTM), Some(0));
        assert_eq!(prop(&clear.0, CRTC, GAMMA), Some(0));
        assert!((127..=128).contains(&captured.borrow().last().unwrap()[0]));
        assert_eq!(untinted.borrow().last(), Some(&[255, 0, 0, 255]));
        assert_eq!(native_cursor.accepted_handle.get(), front);
        f.raw_flip(clear.2 + 1000, 5);
        assert_eq!(native_cursor.accepted_handle.get(), front);
        f.raw_flip(clear.2, 6);
        assert_ne!(native_cursor.accepted_handle.get(), front);
        assert_eq!(native_cursor.last_pixel(), [255, 255, 128, 255]);
        return;
    }
    // The content producer's commit legitimately requests another repaint.
    // Its first prepared frame already proved native upload and presentation.
    // The independent precommitted case below checks unchanged-frame tinting.
    if mode == SceneDrawFixtureMode::EmptyCommits {
        // Establish actual client damage and retire its exact native
        // frame. No manual scheduler request: the source binding should
        // become idle after the real 1×1 commit and its flip receipt.
        let first = Rect::new(1, 1, 1, 1);
        compositor
            .mutate(|tree| {
                let s = tree.surface_mut(id).unwrap();
                s.attach(Some(&buffer), Point::default());
                s.damage_buffer(first);
                tree.commit(id);
            })
            .unwrap();
        f.drive_to_commit(2);
        f.raw_flip(commits(&f.device)[1].2, 2);
        f.main.event_loop().dispatch().unwrap();
        assert!(f.runtime.wakeup_armed().is_none());
        assert!(f.runtime.timeout_armed().is_none());
        let read = || {
            f.runtime
                .inspect(|d| (d.statistics(), d.scheduler().stats().requests))
                .unwrap()
        };
        let before = read();
        let frames = captured.borrow().len();
        let rendered = produced.get();
        let started = timestamps.borrow().len();
        let committed = commits(&f.device).len();
        let repaints = Rc::new(Cell::new(0));
        let _repaint = compositor.read(|tree| {
            let repaints = repaints.clone();
            tree.repaint_needed
                .connect(move |_| repaints.set(repaints.get() + 1))
        });
        let revision = compositor.read(|tree| {
            assert!(tree.effectively_visible(id));
            assert_eq!(
                tree.surface(id).unwrap().current_commit_damage(),
                &lawn_toolkit::base::region::Region::from(first)
            );
            assert!(buffer.buffer().is_released());
            tree.surface_node(id)
                .unwrap()
                .with(|n| n.content_revision())
                .unwrap()
        });
        // Every empty CU gets its own real event-loop turn, so batching
        // cannot disguise 120 redundant demand probes.
        for _ in 0..120 {
            compositor
                .mutate(|tree| {
                    tree.commit(id);
                    assert!(tree.surface(id).unwrap().current_commit_damage().is_empty());
                    assert_eq!(
                        tree.surface_node(id)
                            .unwrap()
                            .with(|n| n.content_revision()),
                        Some(revision)
                    );
                })
                .unwrap();
            f.main.event_loop().dispatch().unwrap();
            assert!(f.runtime.wakeup_armed().is_none());
            assert!(f.runtime.timeout_armed().is_none());
        }
        let after = read();
        let empty_repaints = repaints.get();
        assert_eq!(after.0.frame_plans, before.0.frame_plans);
        assert_eq!(after.0.renders, before.0.renders);
        assert_eq!(after.0.kms_commits, before.0.kms_commits);
        assert_eq!(after.0.unique_completions, before.0.unique_completions);
        assert_eq!(after.1, before.1);
        assert_eq!(captured.borrow().len(), frames);
        assert_eq!(produced.get(), rendered);
        assert_eq!(timestamps.borrow().len(), started);
        assert_eq!(commits(&f.device).len(), committed);

        // A nonempty commit must remain a true positive on this same
        // binding: no manual scheduler request after client damage.
        let next = Rect::new(2, 2, 3, 3);
        compositor
            .mutate(|tree| {
                let s = tree.surface_mut(id).unwrap();
                s.attach(Some(&buffer), Point::default());
                s.damage_buffer(next);
                tree.commit(id);
            })
            .unwrap();
        f.drive_to_commit(committed + 1);
        f.raw_flip(commits(&f.device)[committed].2, (committed + 1) as u32);
        assert_eq!(captured.borrow().len(), frames + 1);
        assert_eq!(commits(&f.device).len(), committed + 1);
        assert!(buffer.buffer().is_released());
        assert!(read().0.demand_probes > after.0.demand_probes);

        // Repaint hints can also feed scene/role synchronization. They
        // are not frame-clock requests. Observe that raw CPU work without
        // prescribing its count; every output demand probe during this
        // interval must be suppressed, with the hard no-render/no-flip
        // invariants above. Fewer or zero hints are also valid.
        let probes = after.0.demand_probes - before.0.demand_probes;
        let suppressed = after.0.demand_suppressed - before.0.demand_suppressed;
        eprintln!(
            "empty commits: repaint_hints={empty_repaints} demand_probes={probes} suppressed_probes={suppressed}"
        );
        assert_eq!(probes, suppressed);
        return;
    }
    if produce_first {
        return;
    }
    assert!(!binding.begin_frame(&scene, 123_500_000, false, false));
    assert_eq!(*timestamps.borrow(), [123.5]);
    assert!(binding.begin_frame(&scene, 124_000_000, true, false));
    assert!(binding.begin_frame(&scene, 124_500_000, false, true));
    // The source KMS lacks CTM/GAMMA_LUT: tint only the framebuffer
    // and cursor after capture, and force the otherwise unchanged scene.
    let dim = ColorTransform {
        red: 0.5,
        ..Default::default()
    };
    f.runtime.set_color_transform(dim);
    compositor
        .mutate(|tree| {
            let done = done.clone();
            tree.surface_mut(id)
                .unwrap()
                .request_frame_callback(move |time| {
                    if time.is_some() {
                        done.set(done.get() + 1);
                    }
                });
            tree.commit(id);
        })
        .unwrap();
    f.drive_to_commit(2);
    assert_eq!(done.get(), 2);
    assert_eq!(captured.borrow().len(), 2);
    let pixel = captured.borrow()[1];
    assert!((127..=128).contains(&pixel[0]), "{pixel:?}");
    assert_eq!(pixel[1..], [0, 0, 255]);
    assert_eq!(*untinted.borrow(), [[255, 0, 0, 255], [255, 0, 0, 255]]);
    assert_eq!(*cursor_tints.borrow(), [ColorTransform::default(), dim]);
    assert_eq!(native_cursor.last_pixel(), [255, 255, 128, 255]);
    f.flip(2, 2);
    f.runtime.set_color_transform(ColorTransform::default());
    f.drive_to_commit(3);
    assert_eq!(captured.borrow()[2], [255, 0, 0, 255]);
    assert_eq!(cursor_tints.borrow()[2], ColorTransform::default());
    assert_eq!(native_cursor.last_pixel(), [255; 4]);
    f.flip(3, 3);
    assert_eq!(produced.get(), 3);
    assert_eq!(renderer.borrow().state().frame_time, -1.);
    assert_eq!(renderer.borrow().state().frame_period, 0.);
}

#[test]
fn source_output_full_repaint_query_is_used_for_external_and_internal_requests() {
    let f = NativeRuntimeFixture::new(DrawHost::default());
    let calls = Rc::new(Cell::new(0));
    f.runtime
        .update(|driver| {
            let calls = calls.clone();
            driver.set_full_repaint_query(Some(Rc::new(move || {
                calls.set(calls.get() + 1);
                true
            })));
        })
        .unwrap();
    assert!(f.runtime.enable().unwrap());
    let baseline = calls.get();
    f.runtime.schedule_frame(Reason::Scene, false);
    assert_eq!(calls.get(), baseline + 1);
    f.runtime.withdraw_secure_presentation();
    assert_eq!(calls.get(), baseline + 2);
    f.runtime
        .inspect(|_| {
            // Input may deliver another intent during a borrowed output turn.
            // Neither intent is lost to an attempted nested mutable borrow,
            // and both warm the same upcoming frame.
            f.runtime.warm_up();
            f.runtime.warm_up();
            assert_eq!(calls.get(), baseline + 2);
        })
        .unwrap();
    assert_eq!(calls.get(), baseline + 3);
}

fn no_color_config() -> ScanoutConfig {
    let mut config = commit_config();
    config.crtc_properties.insert("CTM", 0, 0);
    config.crtc_properties.insert("GAMMA_LUT", 0, 0);
    config
}

#[test]
fn source_output_color_transform_selects_kms_then_software_after_driver_rejection() {
    let mut f = OutputFixture::new(true, true);
    f.driver.set_color_transform(WARM);
    assert!(f.driver.supports_color_transform());
    assert!(!f.driver.blends_color_transform());
    f.enable();
    assert_eq!(
        f.host.color_requests[0],
        (ColorTransform::default(), false, false)
    );
    assert_ne!(prop(&commits(&f.device)[0].0, CRTC, CTM), Some(0));
    f.flip(1, 1);

    // The driver rejects advertised CTM; its identity retry succeeds.
    let changed = ColorTransform { red: 0.8, ..WARM };
    f.device.real_results.borrow_mut().extend([false, true]);
    f.driver.set_color_transform(changed);
    f.draw_due();
    assert_eq!(
        f.host.color_requests.last().unwrap().0,
        ColorTransform::default()
    );
    assert!(!f.driver.supports_color_transform());
    assert!(f.driver.blends_color_transform());
    f.flip(2, 2);

    // No unrelated client damage or explicit test request is needed.
    f.host.skip = true;
    f.draw_due();
    assert_eq!(f.host.color_requests.last().unwrap().0, changed);
    f.flip(3, 3);
    assert_eq!(f.driver.scheduler().deadline(), None);
}

#[test]
fn source_output_color_blob_failure_clears_old_tint_on_replacement_not_stale_queue() {
    for ctm in [true, false] {
        let mut f = OutputFixture::with_config(false, true, None, color_config(ctm, 5));
        f.driver.set_color_transform(WARM);
        f.enable();
        f.flip(1, 1);
        f.request();
        f.draw_due(); // accepted frame 2 remains KMS-owned
        f.request();
        f.draw_due(); // frame 3 is only reserved, not issued
        assert_eq!(f.driver.frames().queued_frame(), Some(3));
        let issued = commits(&f.device).len();
        f.device.fail_blob.set(true);
        let changed = ColorTransform { green: 0.5, ..WARM };
        f.driver.set_color_transform(changed);
        assert!(f.driver.blends_color_transform());
        assert_eq!(f.driver.frames().pending_frame(), Some(2));
        assert_eq!(f.driver.frames().queued_frame(), None);
        assert!(
            f.driver
                .events
                .contains(&OutputFrameEvent::Discarded { frame: 3 })
        );
        f.flip(2, 2);
        assert_eq!(commits(&f.device).len(), issued);
        f.host.skip = true;
        f.draw_due();
        assert_eq!(f.host.color_requests.last().unwrap().0, changed);
        let replacement = commits(&f.device).pop().unwrap();
        assert_eq!(prop(&replacement.0, CRTC, GAMMA), Some(0));
        assert_eq!(prop(&replacement.0, CRTC, CTM), ctm.then_some(0));
        assert!(f.driver.token_for_frame(4).is_some());
        f.flip(4, 4);
        assert_eq!(f.driver.scheduler().deadline(), None);
    }
}

#[test]
fn source_output_software_tint_removal_repaints_four_successful_swaps_including_failed_acquire() {
    let mut f = OutputFixture::with_config(true, true, None, no_color_config());
    f.host.simulate_swap = true;
    f.driver.set_color_transform(WARM);
    assert!(f.driver.blends_color_transform());
    f.enable();
    assert_eq!(f.host.color_requests[0].0, WARM);
    f.flip(1, 1);

    f.driver.set_color_transform(ColorTransform::default());
    f.host.fail_acquire_once = true;
    let before = f.host.color_requests.len();
    f.draw_due(); // source retry: both attempts swapped, first acquire failed.
    assert_eq!(f.host.color_requests.len(), before + 2);
    for request in &f.host.color_requests[before..] {
        assert_eq!(*request, (ColorTransform::default(), false, true));
    }
    f.flip(2, 2);

    for frame in 3..=5 {
        f.request();
        f.draw_due();
        assert_eq!(f.host.color_requests.last().unwrap().2, frame < 5);
        f.flip(frame, frame as u32);
    }
}

type ReaderTestFile = (Rc<DrmPageFlipSource>, UnixDatagram);
fn reader_test_file(ev: &Rc<lawn_toolkit::base::event_loop::EventLoop>) -> ReaderTestFile {
    let (reader, writer) = UnixDatagram::pair().unwrap();
    reader.set_nonblocking(true).unwrap();
    (
        Rc::new(DrmPageFlipSource::new(ev.clone(), Rc::new(reader)).unwrap()),
        writer,
    )
}

fn prepare_reader_test_head(
    ev: &Rc<lawn_toolkit::base::event_loop::EventLoop>,
    (source, writer): &ReaderTestFile,
    crtc: u32,
    queue: bool,
) -> (DrmOutputFrames, DrawHost, Rc<FakeDevice>) {
    let device = FakeDevice::new(vec![Some(7), Some(8), Some(9)]);
    let mut config = commit_config();
    config.crtc_id = crtc;
    let clock = Rc::new(Cell::new(0));
    let mut driver = DrmOutputFrames::new(
        ScanoutController::new(DrmFramebufferImporter::new(device.clone()), config),
        source.clone(),
        77,
        100.,
        {
            let clock = clock.clone();
            move || clock.get()
        },
        true,
        true,
        || true,
    );
    let mut host = DrawHost::default();
    assert!(driver.enable(&mut host));
    let cookie = driver.token_for_frame(1).unwrap();
    let mut good = NativeRuntimeFixture::flip_record_at(cookie, 1, 0);
    good[28..32].copy_from_slice(&crtc.to_ne_bytes());
    writer.send(&good).unwrap();
    ev.dispatch().unwrap();
    driver.dispatch_events();
    assert_eq!(driver.frames().scanout_frame(), Some(1));
    if queue {
        for _ in 0..2 {
            driver.schedule_frame(Reason::Scene, false);
            clock.set(driver.scheduler().deadline().unwrap());
            driver.wakeup(&mut host);
        }
        assert_eq!(driver.frames().queued_frame(), Some(3));
    }
    driver.take_events();
    (driver, host, device)
}

#[test]
fn runtime_bound_after_reader_loss_reconciles_committed_queue_but_not_idle_or_removed() {
    use lawn_compositor::backend::drm::drm_output_frames::RouteProof;
    for (queue, removed) in [(true, false), (false, false), (true, true)] {
        let main = MainLoop::new().unwrap();
        let ev = main.event_loop();
        let file = reader_test_file(ev);
        let (driver, host, device) = prepare_reader_test_head(ev, &file, CRTC, queue);
        let cookie = driver.token_for_frame(2);
        let deadline = driver.flip_timeout_deadline();
        let proof = driver.route_proof();
        let operations = commits(&device).len();
        if removed {
            file.0.stop_removed_device();
        } else {
            file.1.send(&[1, 2, 3]).unwrap();
            ev.dispatch().unwrap();
            assert!(file.0.take_error().is_some()); // not the durable state
        }
        let runtime = DrmOutputRuntime::new(driver, host, ev.clone());
        // Binding setup services the runtime before it installs its event
        // subscriber. A pending snapshot must not be consumed by that update.
        use lawn_compositor::{
            compositor::{fence_watch::SurfaceDispatcher, output::Output},
            display::output_frame_binding::{FrameTokens, OutputFrameBinding},
        };
        let binding = OutputFrameBinding::new(
            SurfaceDispatcher::new(ev.clone()),
            &runtime,
            Output {
                name: "late-binding".into(),
                pixel_size: SIZE,
                ..Default::default()
            },
            Rc::new(FrameTokens::default()),
            false,
        )
        .unwrap();
        let binding_token = queue.then(|| binding.submit_prepared_frame(3).unwrap());
        let discarded = Rc::new(RefCell::new(Vec::new()));
        let _binding_sub = binding.output_discarded.connect({
            let discarded = discarded.clone();
            move |token| discarded.borrow_mut().push(token)
        });
        let seen = Rc::new(RefCell::new(Vec::new()));
        let _sub = runtime.events().connect({
            let seen = seen.clone();
            move |e| seen.borrow_mut().push(e)
        });
        ev.dispatch().unwrap();
        ev.dispatch().unwrap();
        runtime
            .inspect(|d| {
                assert_eq!(d.token_for_frame(2), cookie);
                assert_eq!(d.flip_timeout_deadline(), deadline);
                assert_eq!(d.frames().scanout_frame(), Some(1));
                assert_eq!(d.frames().pending_frame(), queue.then_some(2));
                if queue && !removed {
                    assert_eq!(d.frames().queued_frame(), None);
                    assert_eq!(d.route_proof(), RouteProof::Unknown);
                    assert_eq!(
                        seen.borrow()
                            .iter()
                            .filter(|e| **e == OutputFrameEvent::Discarded { frame: 3 })
                            .count(),
                        1
                    );
                } else {
                    assert_eq!(d.frames().queued_frame(), queue.then_some(3));
                    assert_eq!(d.route_proof(), proof);
                    assert!(seen.borrow().is_empty());
                }
            })
            .unwrap();
        if queue && !removed {
            assert_eq!(&*discarded.borrow(), &[binding_token.unwrap()]);
        } else {
            assert!(discarded.borrow().is_empty());
        }
        assert_eq!(commits(&device).len(), operations);
    }
}

#[test]
fn reader_loss_alone_preserves_a_confirmed_blocking_modeset_with_only_timestamp_outstanding() {
    use lawn_compositor::backend::drm::drm_output_frames::RouteProof;
    let mut f = OutputFixture::new(true, true);
    f.enable();
    f.driver.take_events();
    let cookie = f.driver.token_for_frame(1).unwrap();
    let deadline = f.driver.flip_timeout_deadline().unwrap();
    let count = commits(&f.device).len();
    let runtime = DrmOutputRuntime::new(f.driver, f.host, f.main.event_loop().clone());
    let seen = Rc::new(RefCell::new(Vec::new()));
    let _sub = runtime.events().connect({
        let seen = seen.clone();
        move |e| seen.borrow_mut().push(e)
    });
    f.writer.send(&[1, 2, 3]).unwrap();
    f.main.event_loop().dispatch().unwrap();
    runtime
        .inspect(|d| {
            assert_eq!(d.route_proof(), RouteProof::Configured);
            assert_eq!(d.frames().scanout_frame(), Some(1));
            assert_eq!(d.frames().pending_frame(), None);
            assert_eq!(d.token_for_frame(1), Some(cookie));
            assert_eq!(d.flip_timeout_deadline(), Some(deadline));
        })
        .unwrap();
    assert_eq!(commits(&f.device).len(), count);
    assert!(!seen.borrow().iter().any(|e| matches!(
        e,
        OutputFrameEvent::Discarded { frame: 1 }
            | OutputFrameEvent::ImagePresented { .. }
            | OutputFrameEvent::Presented { .. }
    )));
}

#[test]
fn reader_loss_during_configuration_waits_for_guard_without_spinning_or_touching_kms() {
    use lawn_compositor::backend::drm::drm_output_frames::RouteProof;
    for subsequently_removed in [false, true] {
        let main = MainLoop::new().unwrap();
        let ev = main.event_loop();
        let file = reader_test_file(ev);
        let (driver, host, device) = prepare_reader_test_head(ev, &file, CRTC, true);
        let cookie = driver.token_for_frame(2).unwrap();
        let deadline = driver.flip_timeout_deadline().unwrap();
        let before = commits(&device).len();
        let runtime = DrmOutputRuntime::new(driver, host, ev.clone());
        let guard = runtime.configuration_guard().unwrap();
        file.1.send(&[1, 2, 3]).unwrap();
        ev.dispatch().unwrap();
        runtime.update(|_| ()).unwrap();
        runtime
            .inspect(|d| {
                assert_eq!(d.frames().queued_frame(), Some(3));
                assert_ne!(d.route_proof(), RouteProof::Unknown);
            })
            .unwrap();
        if subsequently_removed {
            file.0.stop_removed_device();
        }
        drop(guard);
        runtime
            .inspect(|d| {
                assert_eq!(d.frames().scanout_frame(), Some(1));
                assert_eq!(d.frames().pending_frame(), Some(2));
                assert_eq!(d.token_for_frame(2), Some(cookie));
                assert_eq!(d.flip_timeout_deadline(), Some(deadline));
                assert_eq!(d.frames().queued_frame(), subsequently_removed.then_some(3));
                assert_eq!(
                    d.route_proof() == RouteProof::Unknown,
                    !subsequently_removed
                );
            })
            .unwrap();
        assert_eq!(commits(&device).len(), before);
    }
}

#[test]
fn runtime_terminal_reader_quarantines_only_unobservable_queues_on_its_file() {
    use lawn_compositor::backend::drm::drm_output_frames::RouteProof;
    let main = MainLoop::new().unwrap();
    let ev = main.event_loop();
    let failed = reader_test_file(ev);
    let healthy = reader_test_file(ev);
    let head = |file: &ReaderTestFile, crtc, queue: bool| {
        let (driver, host, device) = prepare_reader_test_head(ev, file, crtc, queue);
        let runtime = DrmOutputRuntime::new(driver, host, ev.clone());
        if queue {
            runtime.schedule_frame(Reason::Scene, false);
        }
        (runtime, device)
    };
    let first = head(&failed, CRTC, true);
    let second = head(&failed, CRTC + 1, true);
    let idle = head(&failed, CRTC + 2, false);
    // A different file using the same numeric CRTC is not this incarnation.
    let peer = head(&healthy, CRTC, true);
    let retired = head(&failed, CRTC + 3, true);
    retired.1.real_results.borrow_mut().push_back(false);
    assert!(!retired.0.retire_for_reprobe(true, false).unwrap());
    let guarded = head(&failed, CRTC + 4, true);
    guarded.0.set_secure_scanout(true);
    let views = [&first, &second, &idle, &peer, &retired, &guarded];
    let still_owned = failed.0.pending();
    let view = |head: &(DrmOutputRuntime, Rc<FakeDevice>)| {
        head.0
            .inspect(|d| {
                (
                    d.route_proof(),
                    d.frames().scanout_frame(),
                    d.frames().pending_frame(),
                    d.frames().queued_frame(),
                    d.token_for_frame(2),
                    d.flip_timeout_deadline(),
                    commits(&head.1).len(),
                )
            })
            .unwrap()
    };
    let before = views.map(view);
    let events: Vec<_> = views
        .iter()
        .map(|head| {
            let seen = Rc::new(RefCell::new(Vec::new()));
            let sub = head.0.events().connect({
                let seen = seen.clone();
                move |event| seen.borrow_mut().push(event)
            });
            (seen, sub)
        })
        .collect();
    failed.1.send(&[1, 2, 3]).unwrap();
    ev.dispatch().unwrap();
    for (i, head) in views.iter().enumerate() {
        let mut expected = before[i];
        if i < 2 {
            assert!(expected.4.is_some() && expected.5.is_some());
            expected.0 = RouteProof::Unknown;
            expected.3 = None;
            assert_eq!(head.0.timeout_armed(), expected.5);
            let seen = events[i].0.borrow();
            assert_eq!(
                seen.iter()
                    .filter(|e| **e == OutputFrameEvent::Discarded { frame: 3 })
                    .count(),
                1
            );
            assert!(!seen.iter().any(|e| matches!(
                e,
                OutputFrameEvent::Presented { .. } | OutputFrameEvent::ImagePresented { .. }
            )));
        } else {
            assert!(events[i].0.borrow().is_empty());
        }
        assert_eq!(view(head), expected);
    }
    assert!(still_owned >= 3);
    assert_eq!(failed.0.pending(), still_owned);
    assert!(!failed.0.is_removed());
    assert_eq!(healthy.0.pending(), 1);
}

#[test]
fn reader_loss_blocks_visual_retries_not_eventless_frame_callbacks() {
    let mut f = OutputFixture::new(true, true);
    f.enable();
    f.flip(1, 1);
    f.request();
    f.draw_due();
    f.flip(2, 2);

    f.writer.send(&[1, 2, 3]).unwrap();
    f.main.event_loop().dispatch().unwrap();
    let before = (commits(&f.device).len(), f.host.drawn);
    f.request();
    f.draw_due();
    assert_eq!((commits(&f.device).len(), f.host.drawn), before);
    assert_eq!(
        f.driver.scheduler().deadline(),
        None,
        "terminal loss is not a transient render retry"
    );

    f.host.callbacks_only = true;
    f.request();
    f.draw_due();
    assert_eq!(f.host.callback_dispatches, 1);
    assert_eq!(f.driver.scheduler().deadline(), None);
}

#[test]
fn reader_loss_quarantines_frames_until_blocking_detach_succeeds() {
    use lawn_compositor::backend::drm::drm_output_frames::RouteProof;
    let mut f = OutputFixture::new(true, true);
    f.enable();
    f.flip(1, 1);
    f.driver.set_secure_scanout(true);
    f.draw_due();
    let token = f.driver.token_for_frame(2).unwrap();
    f.writer.send(&[1, 2, 3]).unwrap();
    f.main.event_loop().dispatch().unwrap();
    f.driver.take_events();

    f.device.real_results.borrow_mut().extend([false, true]);
    f.now.set(f.driver.flip_timeout_deadline().unwrap());
    f.driver.on_flip_timeout();
    assert_eq!(f.driver.route_proof(), RouteProof::Unknown);
    assert_eq!(f.driver.frames().scanout_frame(), Some(1));
    assert_eq!(f.driver.frames().pending_frame(), Some(2));
    assert_eq!(f.driver.token_for_frame(2), Some(token));

    f.now.set(f.driver.flip_timeout_deadline().unwrap());
    f.driver.on_flip_timeout();
    assert_eq!(f.driver.route_proof(), RouteProof::ConfirmedDark);
    assert_eq!(f.driver.frames().scanout_frame(), None);
    assert_eq!(f.driver.frames().pending_frame(), None);
    assert!(f.driver.token_for_frame(2).is_none());
    assert_eq!(
        f.driver.scheduler().deadline(),
        None,
        "detach does not restore the lost reader"
    );
    let (_, flags, cookie, _) = commits(&f.device).last().unwrap().clone();
    assert_eq!((flags & FLIP_EVENT, cookie), (0, 0));
    assert!(!f.driver.take_events().iter().any(|e| matches!(
        e,
        OutputFrameEvent::Presented { .. } | OutputFrameEvent::ImagePresented { .. }
    )));
}

#[test]
fn reader_loss_then_lock_preserves_an_existing_recovery_timer_on_detach_refusal() {
    use lawn_compositor::backend::drm::drm_output_frames::RouteProof;
    let mut f = OutputFixture::new(true, true);
    f.enable();
    f.flip(1, 1);
    f.request();
    f.draw_due();
    let token = f.driver.token_for_frame(2).unwrap();
    let deadline = f.driver.flip_timeout_deadline().unwrap();
    f.writer.send(&[1, 2, 3]).unwrap();
    f.main.event_loop().dispatch().unwrap();
    f.device.real_results.borrow_mut().push_back(false);
    f.driver.set_secure_scanout(true);
    assert_eq!(f.driver.route_proof(), RouteProof::Unknown);
    assert!(!f.driver.last_presented_secure());
    assert_eq!(f.driver.frames().scanout_frame(), Some(1));
    assert_eq!(f.driver.frames().pending_frame(), Some(2));
    assert_eq!(f.driver.token_for_frame(2), Some(token));
    assert_eq!(f.driver.flip_timeout_deadline(), Some(deadline));

    f.now.set(deadline);
    f.driver.on_flip_timeout();
    assert_eq!(f.driver.route_proof(), RouteProof::ConfirmedDark);
    assert_eq!(f.driver.frames().pending_frame(), None);
    assert_eq!(f.driver.frames().scanout_frame(), None);
    assert_eq!(f.driver.flip_timeout_deadline(), None);
    assert_eq!(f.driver.scheduler().deadline(), None);
}

#[test]
fn idle_reader_loss_then_lock_uses_blocking_detach_without_a_pending_cookie() {
    use lawn_compositor::backend::drm::drm_output_frames::RouteProof;
    let mut f = OutputFixture::new(true, true);
    f.enable();
    f.flip(1, 1);
    assert_eq!(f.driver.flip_timeout_deadline(), None);
    f.writer.send(&[1, 2, 3]).unwrap();
    f.main.event_loop().dispatch().unwrap();
    f.driver.take_events();
    let before = commits(&f.device).len();
    f.device.real_results.borrow_mut().push_back(false);
    f.driver.set_secure_scanout(true);

    let requests = commits(&f.device);
    assert_eq!(requests.len(), before + 1);
    assert_eq!(requests.last().unwrap().1, ALLOW_MODESET);
    assert_eq!(requests.last().unwrap().2, 0);
    assert_eq!(prop(&requests.last().unwrap().0, CRTC, ACTIVE), Some(0));
    assert_eq!(f.driver.route_proof(), RouteProof::Unknown);
    assert!(!f.driver.last_presented_secure());
    assert_eq!(f.driver.frames().scanout_frame(), Some(1));
    assert_eq!(f.driver.scheduler().deadline(), None);
    assert_eq!(f.driver.flip_timeout_deadline(), None);
    f.driver.wakeup(&mut f.host);
    f.driver.on_flip_timeout();
    assert_eq!(commits(&f.device).len(), before + 1);

    // A new explicit secure reconciliation may retry, not an ordinary tick.
    f.driver.withdraw_secure_presentation();
    assert_eq!(commits(&f.device).len(), before + 2);
    assert_eq!(f.driver.route_proof(), RouteProof::ConfirmedDark);
    assert!(f.driver.last_presented_secure()); // Darkness, not a visible auth UI.
    assert_eq!(f.driver.frames().scanout_frame(), None);
    assert_eq!(f.driver.scheduler().deadline(), None);
    assert!(!f.driver.take_events().iter().any(|e| matches!(
        e,
        OutputFrameEvent::Presented { .. } | OutputFrameEvent::ImagePresented { .. }
    )));
}

#[test]
fn flip_time_before_the_real_modeset_cannot_certify_presentation() {
    for (stamp, valid) in [(2 * MILLISECOND, false), (4 * MILLISECOND, true)] {
        let mut f = OutputFixture::new(true, true);
        f.driver.set_hdr_metadata(Some(77));
        f.now.set(MILLISECOND);
        let now = f.now.clone();
        *f.device.test_hook.borrow_mut() = Some(Box::new(move || now.set(3 * MILLISECOND)));
        let feedback = f.feedback();
        f.enable();
        assert_eq!(f.now.get(), 3 * MILLISECOND, "TEST_ONLY must have run");
        let token = f.driver.token_for_frame(1).unwrap();
        f.now.set(5 * MILLISECOND);
        f.send_with_stamp(token, 1, stamp);
        assert_eq!(feedback.borrow().len(), 1);
        assert_eq!(feedback.borrow()[0].valid(), valid);
        assert_eq!(f.driver.frames().scanout_frame(), Some(1));
        assert!(f.driver.events.contains(&OutputFrameEvent::ImagePresented {
            frame: 1,
            monotonic_ns: valid.then_some(stamp as u64),
        }));
    }
}

#[test]
fn reader_lost_during_modeset_test_does_not_issue_the_event_commit() {
    use lawn_compositor::backend::drm::drm_output_frames::RouteProof;
    for secure in [false, true] {
        let mut f = OutputFixture::new(true, true);
        f.driver.set_secure_scanout(secure);
        f.driver.set_hdr_metadata(Some(77)); // This modeset exercises TEST_ONLY.
        let writer = f.writer.try_clone().unwrap();
        let event_loop = f.main.event_loop().clone();
        *f.device.test_hook.borrow_mut() = Some(Box::new(move || {
            writer.send(&[1, 2, 3]).unwrap(); // terminal InvalidData from the real reader
            event_loop.dispatch().unwrap();
        }));
        let enabled = f.driver.enable(&mut f.host);
        assert!(!tests(&f.device).is_empty());
        let requests = commits(&f.device);
        assert!(
            requests
                .iter()
                .all(|(_, flags, _, _)| flags & FLIP_EVENT == 0),
            "event-dependent commit reached KMS after reader loss during TEST_ONLY"
        );
        assert_eq!(requests.len(), usize::from(secure));
        if secure {
            assert_eq!(requests[0].2, 0);
            assert_eq!(prop(&requests[0].0, CRTC, ACTIVE), Some(0));
            assert_eq!(f.driver.route_proof(), RouteProof::ConfirmedDark);
        }
        assert!(!enabled);
    }
}

#[test]
fn reader_loss_secure_detach_rechecks_authority_after_hdr_test() {
    use lawn_compositor::backend::drm::drm_output_frames::RouteProof;
    let mut f = OutputFixture::new(true, true);
    f.driver.set_hdr_metadata(Some(77));
    f.enable();
    f.flip(1, 1);
    f.writer.send(&[1, 2, 3]).unwrap();
    f.main.event_loop().dispatch().unwrap();
    let before = commits(&f.device).len();
    let seat = f.session_active.clone();
    *f.device.test_hook.borrow_mut() = Some(Box::new(move || seat.set(false)));
    f.driver.set_secure_scanout(true);
    assert!(!f.session_active.get());
    assert_eq!(commits(&f.device).len(), before);
    assert_eq!(f.driver.route_proof(), RouteProof::Unknown);
    assert!(!f.driver.last_presented_secure());
    assert_eq!(f.driver.frames().scanout_frame(), Some(1));
}

#[test]
fn source_output_hdr_uses_native_effective_mode_and_retains_requested_sdr_tint() {
    let mut f = OutputFixture::new(true, true);
    f.driver.set_hdr_metadata(Some(77));
    f.driver.set_color_transform(WARM);
    assert!(!f.driver.blends_color_transform());
    f.enable();
    assert_eq!(
        f.host.color_requests[0],
        (ColorTransform::default(), true, false)
    );
    assert!(!f.host.attempts[0].1);
    f.flip(1, 1);
    f.driver.set_hdr_metadata(Some(0));
    f.request();
    f.draw_due();
    assert_eq!(
        f.host.color_requests.last().unwrap().0,
        ColorTransform::default()
    );
    assert!(!f.host.color_requests.last().unwrap().1);
    assert_ne!(
        prop(&commits(&f.device).last().unwrap().0, CRTC, CTM),
        Some(0)
    );
    f.flip(2, 2);
}

#[derive(Default)]
struct RecordingNativeCursor {
    immediate: Cell<bool>,
    next: Cell<u32>,
    sets: RefCell<Vec<(u32, lawn_toolkit::base::geometry::Point)>>,
    moves: RefCell<Vec<lawn_toolkit::base::geometry::Point>>,
    storage_events: Rc<RefCell<Vec<Event>>>,
    reject_image: Cell<bool>,
    reject_hide: Cell<bool>,
    accepted_handle: Cell<u32>,
}
impl RecordingNativeCursor {
    fn last_pixel(&self) -> [u8; 4] {
        self.storage_events
            .borrow()
            .iter()
            .rev()
            .find_map(|event| {
                if let Event::UnmapDumb(bytes) = event {
                    Some(bytes[..4].try_into().unwrap())
                } else {
                    None
                }
            })
            .unwrap()
    }
}
impl lawn_compositor::backend::drm::drm_device_api::DrmCursorDevice for RecordingNativeCursor {
    fn max_cursor_size(&self) -> Size {
        Size::new(8, 8)
    }
    fn cursor_waits_for_flips(&self) -> bool {
        !self.immediate.get()
    }
    fn create_cursor_buffer(&self, size: Size) -> Option<Box<dyn DumbBufferStorage>> {
        let handle = self.next.get() + 1;
        self.next.set(handle);
        let stride = size.width as u32 * 4;
        let bytes = (stride * size.height as u32) as usize;
        Some(Box::new(FakeDumb {
            info: DumbBufferInfo {
                handle,
                stride,
                size: bytes as u64,
            },
            bytes: vec![0; bytes],
            fail: false,
            events: self.storage_events.clone(),
        }))
    }
    fn set_cursor(
        &self,
        crtc: u32,
        handle: u32,
        _: Size,
        hotspot: lawn_toolkit::base::geometry::Point,
    ) -> bool {
        assert_eq!(crtc, CRTC);
        self.sets.borrow_mut().push((handle, hotspot));
        if (handle == 0 && self.reject_hide.get()) || (handle != 0 && self.reject_image.get()) {
            return false;
        }
        self.accepted_handle.set(handle);
        true
    }
    fn move_cursor(&self, crtc: u32, position: lawn_toolkit::base::geometry::Point) -> bool {
        assert_eq!(crtc, CRTC);
        self.moves.borrow_mut().push(position);
        true
    }
}

#[test]
fn native_cursor_deferred_replacement_failure_requires_proved_legacy_hide_or_dark_route() {
    use lawn_compositor::{
        backend::drm::drm_cursor::DrmCursor,
        cursor::output_cursor_router::{OutputCursorRouter, Target},
        display::mirror_transform::MirrorTransform,
        render::cursor_sink::{CursorImage, CursorSink},
    };
    use lawn_toolkit::base::geometry::{Point, PointF, Rect};
    // Actual source DrmCursor, runtime, native flip event and router;
    // recording legacy KMS calls, not a claim of physical scanout.
    for recovery in 0..3 {
        let f = NativeRuntimeFixture::new(DrawHost::default());
        let native = Rc::new(RecordingNativeCursor::default());
        f.runtime
            .update(|driver| driver.install_cursor(DrmCursor::create(native.clone(), CRTC)))
            .unwrap();
        let event_states = Rc::new(RefCell::new(Vec::new()));
        let _events = f.runtime.events().connect({
            let states = event_states.clone();
            let runtime = f.runtime.clone();
            move |event| {
                if event == OutputFrameEvent::CursorFallbackReady {
                    // Runtime publishes only after releasing driver borrow.
                    states.borrow_mut().push(runtime.hardware_cursor_active());
                }
            }
        });
        let router = OutputCursorRouter::default();
        let sink: Rc<dyn CursorSink> = Rc::new(f.runtime.clone());
        router.set_targets(vec![Target::new(
            Rect::new(0, 0, 64, 48),
            Some(&sink),
            MirrorTransform::default(),
        )]);
        assert!(f.runtime.enable().unwrap());
        let first = [255; 16];
        let second = [100; 16];
        let image = |pixels| CursorImage {
            pixels,
            size: Size::new(2, 2),
            stride: 8,
            hotspot: Point::new(1, 1),
        };
        assert!(router.set_cursor_image(image(&first)));
        let front = native.accepted_handle.get();
        assert_ne!(front, 0);
        assert_eq!(native.sets.borrow().len(), 1);
        assert!(router.set_cursor_image(image(&second)));
        router.move_cursor(PointF::new(10., 11.));
        assert_eq!(
            native.sets.borrow().len(),
            1,
            "replacement waits on actual flip"
        );
        assert!(native.moves.borrow().is_empty());
        native.reject_image.set(true);
        native.reject_hide.set(recovery != 0);
        f.flip(1, 1);
        assert_eq!(native.sets.borrow().len(), 3);
        assert_ne!(native.sets.borrow()[1].0, front);
        assert_eq!(
            native.sets.borrow()[2].0,
            0,
            "failed replacement attempts legacy hide"
        );
        assert!(
            native.moves.borrow().is_empty(),
            "deferred native moves canceled"
        );
        if recovery == 0 {
            assert_eq!(native.accepted_handle.get(), 0);
            assert_eq!(&*event_states.borrow(), &[Some(false)]);
            assert_eq!(router.hardware_cursor_active(), Some(false));
        } else {
            assert_eq!(native.accepted_handle.get(), front);
            assert_eq!(sink.hardware_cursor_active(), Some(true));
            assert_eq!(
                router.hardware_cursor_active(),
                Some(true),
                "must not duplicate possibly live plane"
            );
            assert!(
                event_states.borrow().is_empty(),
                "no fallback acknowledgement without proof"
            );
            let attempts = native.sets.borrow().len();
            assert!(
                router.set_cursor_image(image(&first)),
                "suppression, not new hardware acceptance"
            );
            router.move_cursor(PointF::new(20., 21.));
            assert_eq!(
                native.sets.borrow().len(),
                attempts,
                "terminal native upload stays stopped"
            );
            assert!(native.moves.borrow().is_empty());
            assert_eq!(
                commits(&f.device).len(),
                1,
                "no polling or synthetic primary redraw"
            );
            if recovery == 1 {
                native.reject_hide.set(false);
                sink.hide_cursor();
                assert_eq!(native.accepted_handle.get(), 0);
            } else {
                // A real acknowledged route disable proves invisibility,
                // even when the mock legacy hide still fails.
                f.runtime.disable();
                assert_ne!(native.accepted_handle.get(), 0);
                assert_eq!(
                    f.runtime.inspect(|d| d.route_proof()).unwrap(),
                    lawn_compositor::backend::drm::drm_output_frames::RouteProof::ConfirmedDark
                );
            }
            assert_eq!(&*event_states.borrow(), &[Some(false)]);
            assert_eq!(router.hardware_cursor_active(), Some(false));
        }
        router.move_cursor(PointF::new(30., 31.));
        assert_eq!(router.active_target(), -1);
        if recovery != 2 {
            assert!(
                !router.set_cursor_image(image(&first)),
                "software fallback after proof"
            );
        }
        assert_eq!(&*event_states.borrow(), &[Some(false)], "edge exactly once");
    }
}

#[test]
fn source_native_cursor_uses_same_commit_completion_and_timeout() {
    use lawn_compositor::{
        backend::drm::drm_cursor::DrmCursor,
        render::cursor_sink::{CursorImage, CursorSink},
    };
    use lawn_toolkit::base::geometry::{Point, PointF};
    let f = NativeRuntimeFixture::new(DrawHost::default());
    let cursor = Rc::new(RecordingNativeCursor::default());
    f.runtime
        .update(|driver| {
            driver.install_cursor(DrmCursor::create(cursor.clone(), CRTC));
        })
        .unwrap();
    let first = [255; 16];
    let second = [100; 16];
    let image = |pixels| CursorImage {
        pixels,
        size: Size::new(2, 2),
        stride: 8,
        hotspot: Point::new(1, 1),
    };
    assert!(f.runtime.set_cursor_image(image(&first)));
    assert!(cursor.sets.borrow().is_empty()); // source disabled head
    assert!(f.runtime.enable().unwrap());
    assert_eq!(prop(&commits(&f.device)[0].0, CURSOR, 1), None);
    assert!(f.runtime.set_cursor_image(image(&first)));
    assert_eq!(cursor.sets.borrow().len(), 1);
    f.runtime.move_cursor(PointF::new(12.2, 14.2));
    assert!(f.runtime.set_cursor_image(image(&second)));
    assert_eq!(cursor.sets.borrow().len(), 1);
    assert!(cursor.moves.borrow().is_empty());
    f.flip(1, 1);
    assert_eq!(cursor.sets.borrow().len(), 2);
    assert_eq!(*cursor.moves.borrow(), [Point::new(11, 13)]);

    f.runtime
        .update(|driver| driver.set_flip_timeout(5 * MILLISECOND))
        .unwrap();
    f.runtime.schedule_frame(Reason::Scene, false);
    f.drive_to_commit(2);
    f.runtime.move_cursor(PointF::new(30., 31.));
    assert_eq!(cursor.moves.borrow().len(), 1);
    for _ in 0..100 {
        if cursor.moves.borrow().len() == 2 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
        f.main.event_loop().dispatch().unwrap();
    }
    assert_eq!(
        *cursor.moves.borrow(),
        [Point::new(11, 13), Point::new(29, 30)]
    );
    assert!(
        f.runtime
            .inspect(|d| d.token_for_frame(2))
            .unwrap()
            .is_none()
    );

    f.runtime
        .update(|driver| driver.set_hdr_metadata(Some(9)))
        .unwrap();
    assert!(!f.runtime.set_cursor_image(image(&first)));
    assert_eq!(cursor.sets.borrow().last().unwrap().0, 0);
    f.runtime.disable();
    assert!(f.runtime.set_cursor_image(image(&first)));
    assert_eq!(cursor.sets.borrow().last().unwrap().0, 0);
}

#[test]
fn source_effective_hdr_modeset_clears_cursor_plane_even_when_cursor_owned() {
    use lawn_compositor::{
        backend::drm::drm_cursor::DrmCursor,
        render::cursor_sink::{CursorImage, CursorSink},
    };
    let f = NativeRuntimeFixture::new(DrawHost::default());
    let cursor = Rc::new(RecordingNativeCursor::default());
    f.runtime
        .update(|driver| {
            driver.install_cursor(DrmCursor::create(cursor.clone(), CRTC));
            driver.set_hdr_metadata(Some(9));
        })
        .unwrap();
    assert!(f.runtime.enable().unwrap());
    assert_eq!(prop(&commits(&f.device)[0].0, CURSOR, 1), Some(0));
    assert!(!f.runtime.set_cursor_image(CursorImage {
        pixels: &[255; 16],
        size: Size::new(2, 2),
        stride: 8,
        hotspot: Default::default(),
    }));
    assert!(cursor.sets.borrow().is_empty());
    f.flip(1, 1);
}

#[test]
fn source_inherited_hdr_signaling_is_cleared_on_first_sdr_modeset_without_claiming_hdr() {
    use lawn_compositor::backend::drm::drm_properties::Property;
    let mut config = commit_config();
    config.connector_properties.insert_property(
        "HDR_OUTPUT_METADATA",
        Property {
            id: 300,
            value: 101,
            flags: drm_ffi::DRM_MODE_PROP_BLOB,
            ..Default::default()
        },
    );
    config.connector_properties.insert_property(
        "Colorspace",
        Property {
            id: 301,
            value: 9,
            flags: drm_ffi::DRM_MODE_PROP_ENUM,
            enums: BTreeMap::from([("Default".into(), 2), ("BT2020_RGB".into(), 9)]),
            ..Default::default()
        },
    );
    let mut f = OutputFixture::with_config(true, true, None, config);
    f.enable();
    assert!(!f.host.color_requests[0].1);
    let first = &commits(&f.device)[0].0;
    assert_eq!(prop(first, CONNECTOR, 300), Some(0));
    assert_eq!(prop(first, CONNECTOR, 301), Some(2));
    f.flip(1, 1);
    f.request();
    f.draw_due();
    let next = commits(&f.device);
    assert_eq!(prop(&next[1].0, CONNECTOR, 300), None);
    assert_eq!(prop(&next[1].0, CONNECTOR, 301), None);
    f.flip(2, 2);
}

#[test]
fn native_vrr_property_fixed_default_requires_actual_atomic_acknowledgement() {
    use lawn_compositor::{
        backend::drm::drm_properties::Property, render::refresh_mode::RefreshMode,
    };
    const VRR_ENABLED: u32 = 333;
    const VRR_CAPABLE: u32 = 334;
    let mut config = commit_config();
    let control = Property {
        id: VRR_ENABLED,
        value: 1, // inherited from a previous DRM master
        flags: drm_ffi::DRM_MODE_PROP_RANGE,
        range: Some((0, 1)),
        ..Default::default()
    };
    config
        .crtc_properties
        .insert_property("VRR_ENABLED", control.clone());
    config.connector_properties.insert_property(
        "vrr_capable",
        Property {
            id: VRR_CAPABLE,
            value: 1,
            flags: drm_ffi::DRM_MODE_PROP_RANGE | drm_ffi::DRM_MODE_PROP_IMMUTABLE,
            range: Some((0, 1)),
            ..Default::default()
        },
    );
    let mut f = OutputFixture::with_config(true, true, None, config.clone());
    assert!(f.driver.supports_vrr_route());
    assert_eq!(f.driver.accepted_refresh_mode(), None);
    let request = || {
        f.driver
            .configuration_requests("card0".into(), Some(&composed(55)), 77, 0, true, true)
    };
    let pending = request();
    for atomic in [&pending.candidate, &pending.previous] {
        assert_eq!(prop(&atomic.properties, CRTC, VRR_ENABLED), Some(0));
        // Capability is not writable configuration, and no second CRTC
        // assignment may override the authoritative value.
        assert_eq!(prop(&atomic.properties, CONNECTOR, VRR_CAPABLE), None);
        assert_eq!(
            atomic
                .properties
                .iter()
                .filter(|p| p.object_id == CRTC && p.property_id == VRR_ENABLED)
                .count(),
            1
        );
    }
    assert!(execute_configuration(vec![request()], true, || true).succeeded());
    assert_eq!(prop(&tests(&f.device)[0], CRTC, VRR_ENABLED), Some(0));
    assert!(commits(&f.device).is_empty());
    assert_eq!(f.driver.accepted_refresh_mode(), None);
    // Disable optional plane promotion so the deliberately rejected
    // blocking commit is not retried through the ordinary plane fallback.
    f.driver.set_direct_scanout(false);
    f.device.real_results.borrow_mut().push_back(false);
    assert!(!f.driver.enable(&mut f.host));
    assert_eq!(prop(&commits(&f.device)[0].0, CRTC, VRR_ENABLED), Some(0));
    assert_eq!(f.driver.accepted_refresh_mode(), None);
    f.enable();
    assert_eq!(f.driver.accepted_refresh_mode(), Some(RefreshMode::Fixed));
    assert_eq!(prop(&commits(&f.device)[1].0, CRTC, VRR_ENABLED), Some(0));
    // Blocking modeset already owns scanout storage; dispatch its exact
    // accepted event cookie rather than waiting for a nonblocking pending
    // framebuffer that must not exist.
    let modeset_cookie = commits(&f.device)[1].2;
    assert_ne!(modeset_cookie, 0);
    f.now.set(3 * MILLISECOND);
    f.send(modeset_cookie, 1);
    let fixed_feedback = f.feedback();
    f.request();
    f.draw_due();
    assert_eq!(prop(&commits(&f.device)[2].0, CRTC, VRR_ENABLED), None);
    let frame = f.driver.frames().pending_frame().unwrap();
    f.flip(frame, 2);
    assert_eq!(fixed_feedback.borrow().len(), 1);
    assert_eq!(fixed_feedback.borrow()[0].refresh, 10_000_000);
    f.driver.disable();
    assert_eq!(prop(&commits(&f.device)[3].0, CRTC, VRR_ENABLED), Some(0));
    assert_eq!(f.driver.accepted_refresh_mode(), Some(RefreshMode::Fixed));

    // A connector that cannot use VRR still needs the inherited CRTC
    // property reset. An unreadable/unwritable advertised control is
    // different: don't assert a value that KMS hasn't acknowledged.
    let mut not_capable = config.clone();
    not_capable
        .connector_properties
        .insert("vrr_capable", VRR_CAPABLE, 0);
    let mut fixed = OutputFixture::with_config(true, true, None, not_capable);
    assert!(!fixed.driver.supports_vrr_route());
    fixed.enable();
    assert_eq!(
        prop(&commits(&fixed.device)[0].0, CRTC, VRR_ENABLED),
        Some(0)
    );
    assert_eq!(
        fixed.driver.accepted_refresh_mode(),
        Some(RefreshMode::Fixed)
    );
    config.crtc_properties.insert_property(
        "VRR_ENABLED",
        Property {
            flags: control.flags | drm_ffi::DRM_MODE_PROP_IMMUTABLE,
            ..control
        },
    );
    let mut malformed = OutputFixture::with_config(true, true, None, config);
    assert!(!malformed.driver.supports_vrr_route());
    let unknown_feedback = malformed.feedback();
    malformed.enable();
    assert_eq!(
        prop(&commits(&malformed.device)[0].0, CRTC, VRR_ENABLED),
        None
    );
    assert_eq!(malformed.driver.accepted_refresh_mode(), None);
    malformed.now.set(3 * MILLISECOND);
    malformed.send(commits(&malformed.device)[0].2, 1);
    assert_eq!(unknown_feedback.borrow().len(), 1);
    assert!(unknown_feedback.borrow()[0].valid());
    assert_eq!(unknown_feedback.borrow()[0].refresh, 0);

    let mut legacy = OutputFixture::new(true, true);
    assert!(!legacy.driver.supports_vrr_route());
    legacy.enable();
    assert_eq!(
        legacy.driver.accepted_refresh_mode(),
        Some(RefreshMode::Fixed)
    );
}

#[test]
fn source_native_initial_outputs_bind_shared_renderer_models_and_cursor_router_before_modeset() {
    use lawn_compositor::{
        backend::drm::{
            composited_buffer::CompositedBuffer,
            drm_cursor::DrmCursor,
            drm_output_discovery::NativeOutputConfig,
            modeset_buffer::{ModesetBufferOptions, fill_black_modeset_buffer},
            output_hdr_capability::NativeHdrCapability,
            scene_output_host::{CompositedTarget, SceneDrawCallbacks},
            submitted_frame::CompositedFrameStorage,
        },
        compositor::{
            fence_watch::SurfaceDispatcher, output::OutputTransform, output_scale::OutputScale,
        },
        core::{
            capture_runtime::{CaptureDependencies, CaptureRuntime},
            native_session_runtime::{NativeSessionContext, NativeSessionRuntime},
            native_wayland_globals::native_scanout_formats,
            shell_desks_runtime::ShellDesksRuntime,
            shell_layers::ShellLayers,
        },
        cursor::cursor::Cursor,
        decoration::decoration_theme::Theme,
        display::{
            display_manager::DisplayManager,
            display_types::{DisplayId, DisplayRotation},
            native_configuration::{
                NativeConfigurationOptions, NativeModeChange, PreparedNativeMode,
                configure_output_targets,
            },
            native_exact_configuration::NativeColorPowerPolicy,
            native_initial_outputs::{
                NativeInitialDependencies, NativeOutputDevice, PreparedNativeHead,
                bind_initial_native_outputs,
            },
            native_output_publisher::{NativeOutputPublisher, NativePublisherContext},
            native_scene_output::{PreparedNativeSceneOutput, SceneOutputContext},
            output_frame_binding::FrameTokens,
        },
        input::{
            input_manager::InputManager, input_method_settings::InputMethodSettings, seat::Seat,
        },
        render::{
            cursor_sink::{CursorImage, CursorSink},
            egl_context::EglContext,
            egl_render_target::EglRenderTarget,
            egl_renderer::EglRenderer,
            output_render_context::OutputRenderContext,
            renderer::{Color, Renderer},
        },
        scene::{
            node_behavior::ColorNode, scene::Scene, screen_transition_node::ScreenTransitionNode,
        },
        session::{
            session_controller::SessionController, session_state::SessionState,
            session_teardown::SessionTeardown,
        },
        wayland::{
            protocol_globals::register_core_globals,
            protocols::ProtocolState,
            restricted_globals::{RestrictedDependencies, RestrictedGlobals},
            security_delegate::ExecutableSecurityDelegate,
        },
        wm::window_manager::WindowManager,
    };
    use lawn_toolkit::base::geometry::{Point, PointF};
    struct Storage;
    impl CompositedFrameStorage for Storage {}
    struct Target(
        Rc<RefCell<EglRenderTarget>>,
        Rc<RefCell<Vec<OutputRenderContext>>>,
    );
    impl CompositedTarget for Target {
        fn capture_transition(
            &mut self,
            renderer: &mut EglRenderer,
            output: OutputRenderContext,
            paint: &mut dyn FnMut(&mut EglRenderer),
        ) -> Option<Box<dyn Texture>> {
            self.1.borrow_mut().push(output.clone());
            renderer
                .capture_transition_texture(self.0.clone(), output, paint)
                .map(|texture| texture as Box<dyn Texture>)
        }
        fn begin(&mut self, renderer: &mut EglRenderer) -> bool {
            renderer.begin_frame(self.0.clone())
        }
        fn finish(&mut self, renderer: &mut EglRenderer) -> (bool, Option<CompositedBuffer>) {
            let swapped = renderer.end_frame(&self.0);
            (
                swapped,
                swapped.then(|| CompositedBuffer {
                    primary: composed(55),
                    storage: Box::new(Storage),
                }),
            )
        }
    }
    let main = MainLoop::new().unwrap();
    let native_seat = Rc::new(ControlledNativeSeat::new());
    let scene = Rc::new(Scene::default());
    let layers = ShellLayers::new(&scene).unwrap();
    let compositor = layers
        .surfaces
        .with(|node| SurfaceDispatcher::with_surface_container(main.event_loop().clone(), node))
        .unwrap();
    let seat = Seat::new();
    let input = InputManager::new(seat.clone(), compositor.clone(), main.event_loop().clone());
    let windows = WindowManager::new(
        compositor.clone(),
        main.event_loop().clone(),
        Some(seat.clone()),
    );
    let cursor = layers
        .cursor
        .with(|node| Cursor::new(&seat, node, main.event_loop(), 24))
        .unwrap();
    let manager = Rc::new(DisplayManager::default());
    let scale = OutputScale::from_numerator(180).unwrap();
    compositor
        .mutate(|tree| tree.set_output_scale(scale))
        .unwrap();
    let egl = EglContext::create_surfaceless(8).unwrap();
    let renderer = Rc::new(RefCell::new(EglRenderer::new(egl.clone())));
    let transition_captures = Rc::new(RefCell::new(Vec::new()));
    let context = SceneOutputContext {
        renderer: renderer.clone(),
        scene: scene.clone(),
        manager: manager.clone(),
        compositor: compositor.clone(),
        tokens: Rc::new(FrameTokens::default()),
        event_loop: main.event_loop().clone(),
    };
    let mut heads = Vec::new();
    let mut devices = Vec::new();
    let mut writers = Vec::new();
    let mut cursors = Vec::new();
    for (index, name) in ["DP-1", "HDMI-A-1"].into_iter().enumerate() {
        let config = NativeOutputConfig {
            scanout: commit_config(),
            primary_plane_id: PRIMARY,
            mode: native_test_mode(),
            modes: vec![native_test_mode()],
            name: name.into(),
            edid: Vec::new(),
            port_path: name.into(),
            physical_size_mm: Size::new(600, 340),
            subpixel: drm::control::connector::SubPixel::HorizontalRgb,
            plane_properties: plane_props(true),
            allow_hdr: false,
        };
        let device = FakeDevice::new(vec![]);
        let (reader, writer) = UnixDatagram::pair().unwrap();
        reader.set_nonblocking(true).unwrap();
        let source =
            Rc::new(DrmPageFlipSource::new(main.event_loop().clone(), Rc::new(reader)).unwrap());
        let mut driver = DrmOutputFrames::new_native(
            ScanoutController::new(
                DrmFramebufferImporter::new(device.clone()),
                config.scanout.clone(),
            ),
            source,
            config.mode,
            monotonic_now,
            true,
            true,
            {
                let native_seat = native_seat.clone();
                move || native_seat.active.get()
            },
        );
        let hardware_cursor = Rc::new(RecordingNativeCursor::default());
        driver.install_cursor(DrmCursor::create(hardware_cursor.clone(), CRTC));
        let target = Target(
            Rc::new(RefCell::new(
                EglRenderTarget::create_pbuffer(&egl, SIZE).unwrap(),
            )),
            transition_captures.clone(),
        );
        heads.push(PreparedNativeHead {
            output: PreparedNativeSceneOutput::from_target(
                driver,
                target,
                config,
                NativeHdrCapability::default(),
                renderer.clone(),
            ),
            device: NativeOutputDevice {
                key: format!("/sys/devices/gpu{index}"),
                path: format!("/dev/dri/card{index}"),
                // Controlled native physical connector identity for selection;
                // renderer and KMS still use isolated software/recording owners.
                driver: if index == 0 {
                    "fixture-native"
                } else {
                    "virtio_gpu"
                }
                .into(),
                foreign_renderer: index == 1,
                format: XRGB,
            },
        });
        devices.push(device);
        cursors.push(hardware_cursor);
        writers.push(writer);
    }
    let bound = Rc::new(
        bind_initial_native_outputs(
            heads,
            NativeInitialDependencies {
                context: &context,
                input: &input,
                window_manager: &windows,
                cursor: &cursor,
            },
            "native-initial",
            &[],
            false,
            false,
            ColorTransform::default(),
            |_| SceneDrawCallbacks::default(),
        )
        .unwrap(),
    );
    let models = bound.models();
    assert_eq!(
        [models[0].name.as_str(), models[1].name.as_str()],
        ["DP-1", "card1-HDMI-A-1"]
    );
    let extent = scale.logical_size(SIZE);
    assert_eq!(models[0].logical_bounds(), Rect::from(extent));
    assert_eq!(
        models[1].logical_bounds(),
        Rect::from_origin_size(Point::new(extent.width, 0), extent)
    );
    assert_eq!(scene.size(), Size::new(extent.width * 2, extent.height));
    assert_eq!(windows.output_bounds(), Rect::from(scene.size()));
    assert_eq!(
        input.topology(),
        models
            .iter()
            .map(|model| model.logical_bounds())
            .collect::<Vec<_>>()
    );
    assert_eq!(renderer.borrow().state().raster_scale(), 1.5);
    assert_ne!(models[0].display_id, models[1].display_id);
    let applied = manager.applied().unwrap();
    assert_eq!(applied.logical_displays.len(), 2);
    assert_eq!(applied.logical_displays[0].wayland_name, "DP-1");
    assert_eq!(applied.logical_displays[1].wayland_name, "card1-HDMI-A-1");
    assert!(bound.update_cursor_targets(&manager, &cursor));
    assert!(native_scanout_formats(&manager, &bound).is_empty());

    // No modeset was performed by discovery, native model binding or router.
    for (head, device) in bound.heads().iter().zip(&devices) {
        assert!(commits(device).is_empty());
        assert!(
            !head
                .output
                .runtime
                .inspect(|driver| driver.enabled())
                .unwrap()
        );
    }
    let session = SessionController::new(None, None, SessionState::Active);
    let native_runtime = NativeSessionRuntime::attach(
        bound.clone(),
        NativeSessionContext {
            seat: native_seat.clone(),
            session: session.clone(),
            manager: manager.clone(),
            compositor: compositor.clone(),
            scene: scene.clone(),
            window_manager: windows.clone(),
            input: input.clone(),
            input_backend: None,
            scene_sync: None,
        },
    );
    let invalidated = Rc::new(Cell::new(0));
    let _invalidated = native_runtime.outputs_invalidated.connect({
        let invalidated = invalidated.clone();
        move |_| invalidated.set(invalidated.get() + 1)
    });
    // Source grouped configuration creates real black modeset targets
    // on the one shared renderer. TEST_ONLY must not publish/enable either
    // head; actual grouped commit then adopts both tokenless scanouts.
    let changes: Vec<_> = bound
        .heads()
        .iter()
        .map(|head| NativeModeChange {
            display: DisplayId::new(head.output.binding.model().display_id),
            mode: head.config.borrow().mode,
            enabled: true,
            blanked: false,
            hdr: false,
            reference_white: 203,
        })
        .collect();
    // An otherwise identical EglRenderer (same actual context and Rust type)
    // is not the exact renderer owner already attached to these heads. Reject
    // before either mock device receives even an atomic TEST_ONLY request.
    for (test_only, foreign_owner) in [(true, true), (true, false), (false, false)] {
        let target_renderer = if foreign_owner {
            Rc::new(RefCell::new(EglRenderer::new(egl.clone())))
        } else {
            renderer.clone()
        };
        let before_atomic: Vec<_> = devices
            .iter()
            .map(|device| {
                device
                    .events()
                    .iter()
                    .filter(|event| matches!(event, Event::Test(..) | Event::Commit(..)))
                    .count()
            })
            .collect();
        let result = configure_output_targets(
            &bound,
            &changes,
            NativeConfigurationOptions {
                test_only,
                ..Default::default()
            },
            || native_seat.active.get(),
            |head, change, _, park, _| {
                use lawn_compositor::backend::drm::drm_commit_coordinator::DrmCommitStatus::PreparationFailed;
                let reservation = head
                    .output
                    .runtime
                    .inspect(|driver| {
                        driver.reserve_configuration(
                            change.mode,
                            change.enabled,
                            change.blanked,
                            change.reference_white,
                            None,
                        )
                    })
                    .ok()
                    .flatten()
                    .ok_or(PreparationFailed)?;
                let mut target = Target(
                    Rc::new(RefCell::new(
                        EglRenderTarget::create_pbuffer(&egl, SIZE)
                            .map_err(|_| PreparationFailed)?,
                    )),
                    transition_captures.clone(),
                );
                let filled = fill_black_modeset_buffer(
                    &mut target_renderer.borrow_mut(),
                    &mut target,
                    ModesetBufferOptions {
                        output_id: &head.config.borrow().name,
                        size: SIZE,
                        copy_scanout: false,
                        secure_scanout: false,
                        carry_over_while_secure: false,
                        keep_carried_frame: false,
                        hdr: None,
                    },
                )
                .ok_or(PreparationFailed)?;
                let driver = head
                    .output
                    .runtime
                    .inspect(|driver| {
                        driver.complete_configuration(reservation, Some(filled.buffer))
                    })
                    .ok()
                    .flatten()
                    .ok_or(PreparationFailed)?;
                Ok(PreparedNativeMode {
                    driver: Some(driver),
                    target: Some(lawn_compositor::backend::drm::scene_output_host::PreparedCompositedTarget::typed(&target_renderer, Box::new(target))),
                    carried: None,
                    park,
                })
            },
        );
        if foreign_owner {
            use lawn_compositor::backend::drm::drm_commit_coordinator::DrmCommitStatus::PreparationFailed;
            assert_eq!(result.status, PreparationFailed);
            assert_eq!(result.detail, "target replacement unavailable");
            for (index, device) in devices.iter().enumerate() {
                assert_eq!(
                    device
                        .events()
                        .iter()
                        .filter(|event| matches!(event, Event::Test(..) | Event::Commit(..)))
                        .count(),
                    before_atomic[index]
                );
            }
            assert!(
                bound.heads().iter().all(|head| !head
                    .output
                    .runtime
                    .inspect(|d| d.enabled())
                    .unwrap())
            );
            continue;
        }
        assert!(result.succeeded());
        for (head, device) in bound.heads().iter().zip(&devices) {
            assert_eq!(commits(device).len(), usize::from(!test_only));
            assert_eq!(
                head.output.runtime.inspect(|d| d.enabled()).unwrap(),
                !test_only
            );
            if !test_only {
                assert_eq!(
                    head.output
                        .runtime
                        .inspect(|d| d.frames().scanout_frame())
                        .unwrap(),
                    Some(0)
                );
                assert_eq!(commits(device)[0].2, 0); // blocking tokenless group
            }
        }
    }
    // Source wl_output publication is a separate phase after native
    // configuration. Actual registry entries survive unchanged output IDs.
    let server = ProtocolState::create_server(compositor.clone(), false).unwrap();
    let _globals = register_core_globals(&server, &seat, &input, &windows).unwrap();
    let desks =
        ShellDesksRuntime::attach(&windows, &layers.surfaces, &Rc::new(Theme::default())).unwrap();
    let fixture_dir = std::env::temp_dir().join(format!(
        "lawn-native-rotation-owner-{}",
        lawn_toolkit::base::uuid::Uuid::generate()
    ));
    std::fs::create_dir(&fixture_dir).unwrap();
    let restricted = RestrictedGlobals::register(RestrictedDependencies {
        server: &server,
        seat: &seat,
        manager: &windows,
        security: std::sync::Arc::new(ExecutableSecurityDelegate::new(
            &[],
            &[],
            &[],
            false,
            &[],
            &[],
        )),
        input_method_popup_layer: layers.input_method.clone(),
        placement_area: None,
        input_method_settings: Rc::new(InputMethodSettings::new(
            Some(fixture_dir.join("config")),
            vec![fixture_dir.clone()],
        )),
        launch_input_method: false,
        input_method_override: String::new(),
    })
    .unwrap();
    let teardown = SessionTeardown::new(compositor.clone(), &seat, &windows, Some(&input));
    let capture = CaptureRuntime::register(CaptureDependencies {
        server: &server,
        restricted: &restricted,
        event_loop: main.event_loop(),
        compositor: compositor.clone(),
        scene: scene.clone(),
        layers: &layers,
        session: session.clone(),
        teardown,
        seat: seat.clone(),
        windows: windows.clone(),
        cursor: Some(cursor.clone()),
        control_grants: None,
        shadow_bounds: None,
        effects_visible: Some(desks.effects_visible_predicate()),
    })
    .unwrap();
    // Match the source's excluded internal effect layers. The actual desk
    // screenshotter is independently bound by NativeShell.
    for effect in [&desks.switch, &desks.move_window] {
        effect.with(|node| node.set_excluded_from_capture(true));
    }
    capture.observe_display_changes(Some(&manager));
    let sync = lawn_compositor::core::scene_sync::SceneSync::new(
        compositor.clone(),
        &server,
        main.event_loop(),
    );
    let policy = Rc::new(RefCell::new(NativeColorPowerPolicy::default()));
    let publisher = NativeOutputPublisher::new(NativePublisherContext {
        outputs: bound.clone(),
        manager: manager.clone(),
        policy: policy.clone(),
        compositor: compositor.clone(),
        scene: scene.clone(),
        input: input.clone(),
        windows: windows.clone(),
        cursor: cursor.clone(),
        scene_sync: sync,
        event_loop: main.event_loop().clone(),
        server: server.clone(),
    });
    publisher
        .attach_rotation_transition(&capture, &session, &desks, Rc::new(|| false))
        .unwrap();
    assert_eq!(publisher.globals(), [None, None]);
    publisher.publish().unwrap();
    assert!(transition_captures.borrow().is_empty());
    // The CLI selection's exact persistent physical identity is actually
    // consumed by the native publisher, not just parsed. Independent
    // heads on distinct importers may share numeric CRTC IDs.
    let hardware = manager.hardware().unwrap();
    let first_key = hardware
        .displays
        .iter()
        .find(|d| d.session_id.value() == models[0].display_id)
        .unwrap()
        .persistent_key
        .clone();
    let virtual_key = hardware
        .displays
        .iter()
        .find(|d| d.session_id.value() == models[1].display_id)
        .unwrap()
        .persistent_key
        .clone();
    use lawn_compositor::display::vrr_output_selection::VrrOutputSelection;
    assert!(VrrOutputSelection::from_keys(&[virtual_key]).is_err());
    publisher.set_vrr_selection(VrrOutputSelection::from_keys(&[first_key]).unwrap());
    publisher.publish().unwrap();
    let vrr_gate = |index: usize| {
        bound.heads()[index]
            .output
            .runtime
            .inspect(|d| (d.vrr_requested(), d.vrr_mapping_allowed()))
            .unwrap()
    };
    assert_eq!(vrr_gate(0), (true, true));
    assert_eq!(vrr_gate(1), (false, false));
    // The production publisher must capture only changed heads using the
    // old model, after its native route exists, before new model publication.
    let red = layers
        .surfaces
        .with(|node| {
            node.add_child(ColorNode::create(
                Color {
                    r: 1.,
                    g: 0.,
                    b: 0.,
                    a: 1.,
                },
                "rotation outgoing fixture",
            ))
            .unwrap()
        })
        .unwrap();
    red.with(|node| node.set_geometry(Rect::from(extent)));
    let mut rotated = applied.clone();
    rotated.revision += 1;
    rotated.logical_displays[0].rotation = DisplayRotation::Rotate180;
    assert!(manager.install_applied(rotated.clone(), None));
    assert_eq!(bound.models()[0].transform, OutputTransform::Rotate180);
    assert_eq!(transition_captures.borrow().len(), 1);
    assert_eq!(transition_captures.borrow()[0].output_id, models[0].name);
    assert_eq!(transition_captures.borrow()[0].transform, 0);
    assert_eq!(
        transition_captures.borrow()[0].logical_viewport,
        models[0].logical_bounds()
    );
    let held = layers
        .screen_transition
        .with(|node| node.behavior::<ScreenTransitionNode>().unwrap())
        .unwrap();
    assert!(held.has_frame_for(&models[0].name));
    assert!(!held.has_frame_for(&models[1].name));
    assert!(!held.is_animating());
    assert_eq!(
        layers
            .screen_transition
            .with(|node| node.geometry())
            .unwrap(),
        rotated.logical_displays[0].bounds
    );
    // Revocation retires the actual owned outgoing image synchronously.
    // The new layout still publishes while capture permission is revoked.
    session.set_sleeping(true);
    assert!(!held.is_active());
    let mut restored = applied;
    restored.revision = rotated.revision + 1;
    assert!(manager.install_applied(restored, None));
    assert_eq!(bound.models()[0].transform, OutputTransform::Normal);
    assert_eq!(transition_captures.borrow().len(), 1);
    session.set_sleeping(false);
    let applied = manager.applied().unwrap();
    let original_globals = publisher.globals();
    assert!(original_globals.iter().all(Option::is_some));
    let registry = server.with_state(|s| s.outputs.clone()).unwrap();
    assert_eq!(
        registry
            .metrics(original_globals[0].unwrap())
            .unwrap()
            .display_id,
        models[0].display_id
    );
    assert_eq!(publisher.output_global(), original_globals[0]);
    struct RegistryState;
    impl
        wayland_client::Dispatch<
            wayland_client::protocol::wl_registry::WlRegistry,
            wayland_client::globals::GlobalListContents,
        > for RegistryState
    {
        fn event(
            _: &mut Self,
            _: &wayland_client::protocol::wl_registry::WlRegistry,
            _: wayland_client::protocol::wl_registry::Event,
            _: &wayland_client::globals::GlobalListContents,
            _: &wayland_client::Connection,
            _: &wayland_client::QueueHandle<Self>,
        ) {
        }
    }
    let (s, c) = UnixStream::pair().unwrap();
    server.insert_client(s).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let peer = std::thread::spawn(move || {
        let connection = wayland_client::Connection::from_socket(c).unwrap();
        let (globals, _) =
            wayland_client::globals::registry_queue_init::<RegistryState>(&connection).unwrap();
        tx.send(
            globals
                .contents()
                .clone_list()
                .iter()
                .filter(|global| global.interface == "wl_output")
                .count(),
        )
        .unwrap();
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
    let advertised = loop {
        if let Ok(count) = rx.try_recv() {
            break count;
        }
        assert!(std::time::Instant::now() < deadline);
        server.dispatch(std::time::Duration::ZERO).unwrap();
        server.flush().unwrap();
        std::thread::yield_now();
    };
    peer.join().unwrap();
    assert_eq!(advertised, 2);
    assert!(native_scanout_formats(&manager, &bound).is_empty());
    let mut single = applied.clone();
    single.revision += 1;
    single.logical_displays.truncate(1);
    single.placements.clear();
    assert!(manager.install_applied(single.clone(), None));
    assert_eq!(publisher.globals(), [original_globals[0], None]);
    assert_eq!(
        native_scanout_formats(&manager, &bound),
        bound.heads()[0].config.borrow().scanout.planes[0].formats
    );
    assert_eq!(vrr_gate(0), (true, true));
    // Exact source clone mapping never enables VRR, even with selected
    // persistent identity and independent physical CRTC owners.
    let mut cloned = single.clone();
    cloned.revision += 1;
    cloned.logical_displays[0]
        .destinations
        .push(DisplayId::new(&models[1].display_id));
    assert!(manager.install_applied(cloned.clone(), None));
    assert_eq!(vrr_gate(0), (true, false));
    assert_eq!(vrr_gate(1), (false, false));
    // The mirror has one advertised wl_output for the first destination.
    // Its logical identity does not depend on the physical heads' order.
    // The SurfaceHierarchy logical view must name the same actual output as
    // the applied layout and registry, even when a different physical head
    // is iterated first. The remaining mirror destination is not advertised.
    let mirror_global = publisher.globals()[0].unwrap();
    assert_eq!(publisher.globals()[1], None);
    let logical = &cloned.logical_displays[0];
    let assert_mirror_view = || {
        let metrics = registry.metrics(mirror_global).unwrap();
        assert_eq!(metrics.name, logical.wayland_name);
        assert_eq!(metrics.display_id, logical.destinations[0].value());
        compositor.read(|tree| {
            let views = tree.output_views();
            assert_eq!(views.len(), 1);
            assert_eq!(views[0].id, logical.id.value());
            assert_eq!(views[0].bounds, logical.bounds);
            assert_eq!(views[0].scale, logical.scale);
            assert_eq!(views[0].wayland_name, logical.wayland_name);
        });
    };
    assert_mirror_view();
    let mut reversed = bound.heads();
    reversed.reverse();
    let original_heads = publisher.replace_outputs(reversed).unwrap();
    native_runtime.rebind_head_subscriptions();
    publisher.publish().unwrap();
    assert_eq!(publisher.globals(), [None, Some(mirror_global)]);
    assert_mirror_view();
    publisher.replace_outputs(original_heads).unwrap();
    native_runtime.rebind_head_subscriptions();
    publisher.publish().unwrap();
    assert_eq!(publisher.globals(), [Some(mirror_global), None]);
    assert_mirror_view();
    single.revision = cloned.revision + 1;
    assert!(manager.install_applied(single.clone(), None));
    assert_eq!(vrr_gate(0), (true, true));
    bound.heads()[0]
        .output
        .runtime
        .update(|d| d.set_hdr_metadata(Some(9)))
        .unwrap();
    assert!(native_scanout_formats(&manager, &bound).is_empty());
    let single_globals = publisher.globals();
    publisher.refresh_power_color().unwrap();
    assert_eq!(publisher.globals(), single_globals);
    assert_eq!(publisher.output_global(), original_globals[0]);
    assert_eq!(
        bound.models()[0].color_description.transfer,
        lawn_compositor::render::color_description::ColorTransfer::Pq
    );
    bound.heads()[0]
        .output
        .runtime
        .update(|d| d.set_hdr_metadata(None))
        .unwrap();
    let mut applied = applied;
    applied.revision = single.revision + 1;
    compositor
        .mutate(|tree| {
            assert!(manager.install_applied(applied.clone(), None));
            // The real publisher cannot enter the already borrowed tree.
            // DisplayManager has accepted the new logical layout, but both
            // the live registry and installed surface views are still old.
            assert_eq!(manager.applied().unwrap().logical_displays.len(), 2);
            assert_eq!(tree.output_views().len(), 1);
            assert_eq!(publisher.globals(), single_globals);
        })
        .unwrap();
    assert_eq!(
        publisher.take_error().unwrap().kind(),
        std::io::ErrorKind::WouldBlock
    );
    // Invoke the same publication path once the tree is idle, rather than
    // dispatching unrelated frame timers in this recording-KMS fixture.
    // This proves convergence of the actual owner, not scheduling latency.
    publisher.publish().unwrap();
    compositor.read(|tree| assert_eq!(tree.output_views().len(), 2));
    let restored_globals = publisher.globals();
    assert_eq!(restored_globals[0], original_globals[0]);
    assert_ne!(restored_globals[1], original_globals[1]);
    // Source replaceOutputs preserves actual globals across connector order.
    let mut reversed = bound.heads();
    reversed.reverse();
    let old = publisher.replace_outputs(reversed).unwrap();
    native_runtime.rebind_head_subscriptions();
    assert_eq!(
        publisher.globals(),
        [restored_globals[1], restored_globals[0]]
    );
    assert_eq!(publisher.output_global(), None);
    let assert_independent_views = || {
        compositor.read(|tree| {
            let views = tree.output_views();
            assert_eq!(views.len(), applied.logical_displays.len());
            for logical in &applied.logical_displays {
                let view = views
                    .iter()
                    .find(|view| view.id == logical.id.value())
                    .unwrap();
                assert_eq!(view.wayland_name, logical.wayland_name);
                assert_eq!(view.bounds, logical.bounds);
                assert_eq!(view.scale, logical.scale);
            }
        });
    };
    publisher.publish().unwrap();
    assert_independent_views();
    publisher.replace_outputs(old).unwrap();
    native_runtime.rebind_head_subscriptions();
    publisher.publish().unwrap();
    assert_eq!(publisher.globals(), restored_globals);
    assert_independent_views();
    assert_eq!(
        bound.models()[0].color_description.transfer,
        lawn_compositor::render::color_description::ColorTransfer::Srgb
    );
    // Source router maps the second head's logical position to native pixels,
    // and the first head is hidden while the second receives the image.
    bound
        .cursor_router
        .move_cursor(PointF::new(f64::from(extent.width + 10), 10.));
    assert!(bound.cursor_router.set_cursor_image(CursorImage {
        pixels: &[255; 16],
        size: Size::new(2, 2),
        stride: 8,
        hotspot: Point::default(),
    }));
    assert_eq!(bound.cursor_router.active_target(), 1);
    assert!(!cursors[1].sets.borrow().is_empty());
    // Mixed scale forces source software cursor routing.
    let mut mixed = applied;
    mixed.revision += 1;
    mixed.logical_displays[1].scale = OutputScale::default();
    assert!(manager.install_applied(mixed, None));
    assert!(!bound.update_cursor_targets(&manager, &cursor));
    assert!(!cursor.is_hardware());
    let mut baseline = manager.applied().unwrap();
    baseline.revision += 1;
    baseline.logical_displays.clear();
    baseline.placements.clear();
    assert!(manager.install_applied(baseline, None));
    assert_eq!(publisher.globals(), restored_globals);
    manager.clear_applied(manager.hardware().unwrap().topology_generation);
    assert_eq!(publisher.globals(), restored_globals);
    assert_eq!(publisher.output_global(), None);
    assert!(input.topology().is_empty());
    assert_eq!(scene.size(), Size::default());
    assert!(publisher.take_error().is_none());
    // Ordinary scene changes are posted viewport hints, not immediate
    // all-output scheduler requests. An explicit source animation clock
    // still wakes every bound output; seat disable stops them before the
    // provider acknowledgement.
    let requests = bound
        .heads()
        .iter()
        .map(|h| {
            h.output
                .runtime
                .inspect(|d| d.scheduler().stats().requests)
                .unwrap()
        })
        .collect::<Vec<_>>();
    scene.root().notify_changed();
    for (head, previous) in bound.heads().iter().zip(&requests) {
        assert_eq!(
            head.output
                .runtime
                .inspect(|d| d.scheduler().stats().requests)
                .unwrap(),
            *previous,
            "ordinary mutation must not synchronously arm output clocks"
        );
    }
    scene.root().request_frame();
    for (head, previous) in bound.heads().iter().zip(requests) {
        assert!(
            head.output
                .runtime
                .inspect(|d| d.scheduler().stats().requests)
                .unwrap()
                > previous
        );
    }
    native_seat.set_active(false);
    for (head, device) in bound.heads().iter().zip(&devices) {
        assert!(!head.output.runtime.inspect(|d| d.enabled()).unwrap());
        assert_eq!(commits(device).len(), 1); // no KMS after seat lost.
    }
    native_seat.set_active(true);
    assert_eq!(invalidated.get(), 1);
    assert!(
        bound
            .heads()
            .iter()
            .all(|head| !head.output.runtime.inspect(|d| d.enabled()).unwrap())
    );
    // A disappeared connector is withdrawn; only the surviving head
    // keeps its global and receives subsequent scene callbacks.
    let mut remaining = bound.heads();
    let removed = remaining.pop().unwrap();
    let removed_requests = removed
        .output
        .runtime
        .inspect(|d| d.scheduler().stats().requests)
        .unwrap();
    let remaining_requests = remaining[0]
        .output
        .runtime
        .inspect(|d| d.scheduler().stats().requests)
        .unwrap();
    let retired = publisher.replace_outputs(remaining).unwrap();
    native_runtime.rebind_head_subscriptions();
    assert_eq!(retired.len(), 2);
    assert_eq!(publisher.globals(), vec![restored_globals[0]]);
    assert!(registry.metrics(restored_globals[1].unwrap()).is_none());
    assert_eq!(publisher.output_global(), None);
    scene.root().notify_changed();
    assert_eq!(
        bound.heads()[0]
            .output
            .runtime
            .inspect(|d| d.scheduler().stats().requests)
            .unwrap(),
        remaining_requests
    );
    scene.root().request_frame();
    assert_eq!(
        removed
            .output
            .runtime
            .inspect(|d| d.scheduler().stats().requests)
            .unwrap(),
        removed_requests
    );
    assert!(
        bound.heads()[0]
            .output
            .runtime
            .inspect(|d| d.scheduler().stats().requests)
            .unwrap()
            > remaining_requests
    );
    // Prepare a genuinely new target for the surviving connector with
    // the existing renderer and identity, without touching applied state.
    let old_hardware = manager.hardware().unwrap();
    let old_id = bound.models()[0].display_id.clone();
    let config = bound.heads()[0].config.borrow().clone();
    let device_info = bound.heads()[0].device.clone();
    let new_device = FakeDevice::new(vec![]);
    let (reader, _writer) = UnixDatagram::pair().unwrap();
    reader.set_nonblocking(true).unwrap();
    let source =
        Rc::new(DrmPageFlipSource::new(main.event_loop().clone(), Rc::new(reader)).unwrap());
    let driver = DrmOutputFrames::new_native(
        ScanoutController::new(
            DrmFramebufferImporter::new(new_device.clone()),
            config.scanout.clone(),
        ),
        source,
        config.mode,
        monotonic_now,
        true,
        true,
        {
            let native_seat = native_seat.clone();
            move || native_seat.active.get()
        },
    );
    let prepared = PreparedNativeHead {
        output: PreparedNativeSceneOutput::from_target(
            driver,
            Target(
                Rc::new(RefCell::new(
                    EglRenderTarget::create_pbuffer(&egl, SIZE).unwrap(),
                )),
                transition_captures.clone(),
            ),
            config,
            NativeHdrCapability::default(),
            renderer.clone(),
        ),
        device: device_info,
    };
    let mut identity = lawn_compositor::display::display_identity::DisplayIdentity::default();
    identity.seed(&old_hardware.displays);
    let (replacement, hardware) =
        lawn_compositor::display::native_initial_outputs::bind_reprobe_native_outputs(
            vec![prepared],
            &context,
            &mut identity,
            &old_hardware.compositor_instance_id,
            old_hardware.topology_generation + 1,
            false,
            false,
            ColorTransform::default(),
            |_| SceneDrawCallbacks::default(),
        )
        .unwrap();
    assert_eq!(replacement[0].output.binding.model().display_id, old_id);
    assert!(!Rc::ptr_eq(&replacement[0], &bound.heads()[0]));
    assert!(
        new_device
            .events()
            .iter()
            .all(|e| !matches!(e, Event::Commit(..)))
    );
    assert_eq!(manager.hardware().unwrap(), old_hardware);
    let old = publisher.replace_outputs(replacement).unwrap();
    assert_eq!(old.len(), 1);
    native_runtime.rebind_head_subscriptions();
    assert!(manager.install_hardware(hardware, None));
    assert_eq!(publisher.globals(), vec![restored_globals[0]]);
    assert!(registry.metrics(restored_globals[0].unwrap()).is_some());
    capture.shutdown();
    let _ = restricted.shutdown();
    let _ = std::fs::remove_dir_all(fixture_dir);
    drop(writers);
}

struct ControlledNativeSeat {
    active: Cell<bool>,
    changes: lawn_toolkit::base::signal::Signal<bool>,
}
impl ControlledNativeSeat {
    fn new() -> Self {
        Self {
            active: Cell::new(true),
            changes: Default::default(),
        }
    }
    fn set_active(&self, active: bool) {
        self.active.set(active);
        self.changes.emit(active);
    }
}
impl lawn_compositor::backend::session::session::Session for ControlledNativeSeat {
    fn seat_name(&self) -> String {
        "seat0".into()
    }
    fn is_active(&self) -> bool {
        self.active.get()
    }
    fn open_device(
        &self,
        _: &std::path::Path,
    ) -> Option<lawn_compositor::backend::session::session::OpenedDevice> {
        None
    }
    fn close_device(&self, _: lawn_compositor::backend::session::session::DeviceId) {}
    fn open_device_owned(
        &self,
        _: &std::path::Path,
    ) -> Result<
        (
            lawn_compositor::backend::session::session::DeviceId,
            std::os::fd::OwnedFd,
        ),
        i32,
    > {
        Err(libc::ENODEV)
    }
    fn close_device_owned(
        &self,
        _: lawn_compositor::backend::session::session::DeviceId,
        _: std::os::fd::OwnedFd,
    ) {
    }
    fn with_device_fd(
        &self,
        _: lawn_compositor::backend::session::session::DeviceId,
        _: &mut dyn FnMut(BorrowedFd<'_>),
    ) -> bool {
        false
    }
    fn switch_session(&self, _: i32) {}
    fn active_changed(&self) -> &lawn_toolkit::base::signal::Signal<bool> {
        &self.changes
    }
}

#[test]
fn source_native_seat_lost_inside_draw_refuses_kms_after_provider_disable() {
    struct LoseSeat {
        active: Rc<Cell<bool>>,
        host: DrawHost,
    }
    impl OutputDrawHost for LoseSeat {
        fn render_attempt(
            &mut self,
            req: DrawRequest,
            prepared: &mut bool,
            controller: &mut ScanoutController,
        ) -> Option<PreparedFrame> {
            self.active.set(false); // provider disabled during nested draw
            self.host.render_attempt(req, prepared, controller)
        }
    }
    let f = OutputFixture::new(true, true);
    let mut driver = f.driver;
    let mut host = LoseSeat {
        active: f.session_active.clone(),
        host: DrawHost::default(),
    };
    assert!(!driver.enable(&mut host));
    assert!(commits(&f.device).is_empty());
    assert!(!driver.enabled());
}

use lawn_compositor::backend::drm::drm_output_configuration::{
    ConfigurationChange, execute_configuration, validate_configuration,
};
fn config_change(driver: &DrmOutputFrames, enabled: bool) -> ConfigurationChange {
    ConfigurationChange {
        route: driver.configuration_route(),
        enabled,
        blanked: false,
        hdr: false,
        supports_hdr: false,
        reference_white: 203,
    }
}

#[test]
fn source_grouped_configuration_preflight_rejects_conflicts_stale_secure_and_inherited_hdr() {
    let first = OutputFixture::new(true, true);
    let second = OutputFixture::new(true, true);
    let a = config_change(&first.driver, true);
    let mut b = config_change(&second.driver, true);
    assert_eq!(
        validate_configuration(&[]).unwrap_err().status,
        DrmCommitStatus::InvalidRequest
    );
    assert_eq!(
        validate_configuration(&[a, a]).unwrap_err().status,
        DrmCommitStatus::InvalidRequest
    );
    b.route.session_active = false;
    assert_eq!(
        validate_configuration(&[a, b]).unwrap_err().status,
        DrmCommitStatus::Invalidated
    );
    b.route.session_active = true;
    b.route.uncertified_secure = true;
    assert_eq!(
        validate_configuration(&[a, b]).unwrap_err().status,
        DrmCommitStatus::Invalidated
    );
    let mut dark_a = a;
    dark_a.enabled = false;
    b.blanked = true;
    assert_eq!(validate_configuration(&[dark_a, b]).unwrap(), [false, true]);
    b.route.uncertified_secure = false;
    b.route.inherited_hdr = true;
    let mut hdr = a;
    hdr.hdr = true;
    hdr.supports_hdr = true;
    assert_eq!(
        validate_configuration(&[hdr, b]).unwrap_err().status,
        DrmCommitStatus::InvalidRequest
    );
    assert_eq!(validate_configuration(&[hdr]).unwrap(), [false]);
    hdr.reference_white = 401;
    assert_eq!(
        validate_configuration(&[hdr]).unwrap_err().status,
        DrmCommitStatus::InvalidRequest
    );
    hdr.reference_white = 80;
    hdr.blanked = true;
    assert_eq!(
        validate_configuration(&[hdr]).unwrap_err().status,
        DrmCommitStatus::InvalidRequest
    );
}

#[test]
fn source_grouped_configuration_combines_two_outputs_on_one_actual_device_commit() {
    let loop_ = MainLoop::new().unwrap();
    let (reader, _writer) = UnixDatagram::pair().unwrap();
    let source =
        Rc::new(DrmPageFlipSource::new(loop_.event_loop().clone(), Rc::new(reader)).unwrap());
    let device = FakeDevice::new(vec![]);
    let importer = DrmFramebufferImporter::new(device.clone());
    let first = DrmOutputFrames::new(
        ScanoutController::new(importer.clone(), commit_config()),
        source.clone(),
        77,
        100.,
        monotonic_now,
        true,
        true,
        || true,
    );
    let mut second_config = commit_config();
    second_config.crtc_id += 100;
    second_config.connector_id += 100;
    for plane in &mut second_config.planes {
        plane.id += 100;
    }
    let second = DrmOutputFrames::new(
        ScanoutController::new(importer, second_config),
        source,
        88,
        100.,
        monotonic_now,
        true,
        true,
        || true,
    );
    assert_eq!(
        validate_configuration(&[config_change(&first, true), config_change(&second, true)])
            .unwrap(),
        [false, false]
    );
    let requests = || {
        vec![
            first.configuration_requests("card0".into(), Some(&composed(55)), 100, 0, true, false),
            second.configuration_requests(
                "card0".into(),
                Some(&PlaneContent {
                    plane_id: PRIMARY + 100,
                    ..composed(56)
                }),
                200,
                0,
                true,
                false,
            ),
        ]
    };
    assert!(execute_configuration(requests(), true, || true).succeeded());
    assert_eq!(tests(&device).len(), 1);
    assert!(commits(&device).is_empty());
    let result = execute_configuration(requests(), false, || true);
    assert!(result.succeeded());
    assert_eq!(result.batches.len(), 1);
    assert!(result.batches[0].committed);
    assert_eq!(tests(&device).len(), 2);
    let commits = commits(&device);
    assert_eq!(commits.len(), 1);
    assert_eq!((commits[0].1, commits[0].2), (ALLOW_MODESET, 0));
    let props = &commits[0].0;
    assert_eq!(prop(props, CRTC, MODE_ID), Some(100));
    assert_eq!(prop(props, CRTC + 100, MODE_ID), Some(200));
    assert_eq!(prop(props, PRIMARY, 1), Some(55));
    assert_eq!(prop(props, PRIMARY + 100, 1), Some(56));
    // No driver/frame mutation before source adoption of the grouped result.
    assert!(!first.enabled() && !second.enabled());
}

#[test]
fn source_grouped_configuration_compensates_prior_device_and_parks_uncertified_route() {
    let mut first = OutputFixture::new(true, true);
    let second = OutputFixture::new(true, true);
    first.enable();
    first.driver.set_secure_scanout(true);
    assert!(first.driver.configuration_route().uncertified_secure);
    let parks = validate_configuration(&[
        config_change(&first.driver, false),
        config_change(&second.driver, false),
    ])
    .unwrap();
    assert_eq!(parks, [true, false]);
    second.device.real_results.borrow_mut().push_back(false);
    let result = execute_configuration(
        vec![
            first
                .driver
                .configuration_requests("card0".into(), None, 0, 0, false, parks[0]),
            second
                .driver
                .configuration_requests("card1".into(), None, 0, 0, false, parks[1]),
        ],
        false,
        || true,
    );
    assert_eq!(result.status, DrmCommitStatus::RollbackFailed);
    assert_eq!(result.failed_device.as_deref(), Some("card1"));
    assert!(
        result.batches[0].committed
            && result.batches[0].restored
            && result.batches[0].parks_uncertified_route
    );
    assert!(!result.batches[1].committed);
    let commits = commits(&first.device);
    assert_eq!(commits.len(), 3);
    // Both candidate and compensation keep the uncertified route dark;
    // never replay a framebuffer from the earlier secure phase.
    assert_eq!(prop(&commits[1].0, CRTC, ACTIVE), Some(0));
    assert_eq!(prop(&commits[2].0, CRTC, ACTIVE), Some(0));
    assert_eq!(prop(&commits[2].0, PRIMARY, 1), Some(0));
    assert!(first.driver.enabled()); // ownership adoption not executed here
}

#[test]
fn source_grouped_configuration_ordinary_rollback_and_invalidation_never_publish_attempted_modes() {
    let first = OutputFixture::new(true, true);
    let second = OutputFixture::new(true, true);
    let requests = || {
        vec![
            first.driver.configuration_requests(
                "card0".into(),
                Some(&composed(55)),
                101,
                0,
                true,
                false,
            ),
            second.driver.configuration_requests(
                "card1".into(),
                Some(&composed(56)),
                102,
                0,
                true,
                false,
            ),
        ]
    };
    second.device.real_results.borrow_mut().push_back(false);
    let result = execute_configuration(requests(), false, || true);
    assert_eq!(result.status, DrmCommitStatus::CommitFailed);
    assert!(result.batches[0].restored);
    assert_eq!(prop(&commits(&first.device)[1].0, CRTC, ACTIVE), Some(0));
    let first_count = commits(&first.device).len();
    let second_count = commits(&second.device).len();
    let baseline = tests(&first.device).len();
    let stale = execute_configuration(requests(), false, || tests(&first.device).len() == baseline);
    assert_eq!(stale.status, DrmCommitStatus::Invalidated);
    assert_eq!(commits(&first.device).len(), first_count);
    assert_eq!(commits(&second.device).len(), second_count);

    // The first blocking commit succeeded just as its issuing session lost
    // authority. Preserve its positive receipt, but do not issue another
    // modeset against the previous framebuffer or touch the second device.
    let partial = execute_configuration(requests(), false, || {
        commits(&first.device).len() == first_count
    });
    assert_eq!(commits(&first.device).len(), first_count + 1);
    assert_eq!(commits(&second.device).len(), second_count);
    assert_eq!(partial.status, DrmCommitStatus::RollbackFailed);
    assert!(partial.batches[0].committed && !partial.batches[0].restored);
    assert!(!partial.batches[1].committed && !partial.batches[1].restored);
}

#[test]
fn source_grouped_configuration_adopts_confirmed_dark_without_stale_cursor_ioctl() {
    use lawn_compositor::{backend::drm::drm_cursor::DrmCursor, render::cursor_sink::CursorImage};
    for revoked in [true, false] {
        let mut f = OutputFixture::new(true, true);
        let cursor = Rc::new(RecordingNativeCursor::default());
        f.driver
            .install_cursor(DrmCursor::create(cursor.clone(), CRTC));
        f.enable();
        assert!(f.driver.set_cursor_image(CursorImage {
            pixels: &[255; 16],
            size: Size::new(2, 2),
            stride: 8,
            hotspot: Default::default(),
        }));
        assert_eq!(cursor.sets.borrow().len(), 1);
        assert!(f.driver.begin_configuration());
        let reservation = f
            .driver
            .reserve_configuration(native_test_mode(), false, false, 203, None)
            .unwrap();
        let candidate = f.driver.complete_configuration(reservation, None).unwrap();
        let previous = commits(&f.device).len();
        let valid = || !revoked || commits(&f.device).len() == previous;
        let result = execute_configuration(
            vec![
                f.driver
                    .prepared_configuration_requests("card0".into(), &candidate, false),
            ],
            false,
            valid,
        );
        assert!(result.batches[0].committed && !result.batches[0].restored);
        assert_eq!(result.succeeded(), !revoked);
        f.driver
            .adopt_configuration(candidate, result.succeeded(), false, &valid);
        assert!(!f.driver.enabled());
        assert_eq!(cursor.sets.borrow().len(), if revoked { 1 } else { 2 });
        assert_eq!(commits(&f.device).len(), previous + 1);
        f.driver.finish_configuration();
    }
}

#[path = "drm_framebuffer/grouped_reader_admission.rs"]
mod grouped_reader_admission;

#[test]
fn source_grouped_configuration_adopts_all_output_owners_before_frame_discard_notifications() {
    use grouped_reader_admission::{Host, Storage, Target};
    use lawn_compositor::backend::drm::{
        composited_buffer::CompositedBuffer, scene_output_host::CompositedTarget,
    };
    let logs = [
        Rc::new(RefCell::new(Vec::new())),
        Rc::new(RefCell::new(Vec::new())),
    ];
    let fixtures = logs.each_ref().map(|log| {
        NativeRuntimeFixture::new(Host {
            inner: DrawHost::default(),
            target: Box::new(Target(log.clone(), "drop old target")),
            log: log.clone(),
        })
    });
    for f in &fixtures {
        assert!(f.runtime.enable().unwrap());
    }
    let guards = fixtures
        .each_ref()
        .map(|f| f.runtime.configuration_guard().unwrap());
    assert!(fixtures[0].runtime.configuration_guard().is_err());
    let mut prepared = [None, None];
    let mut targets: [Option<Box<dyn CompositedTarget>>; 2] = [None, None];
    for index in 0..2 {
        let f = &fixtures[index];
        let mode = native_test_mode();
        let reservation = f
            .runtime
            .inspect(|d| d.reserve_configuration(mode, true, false, 250 + index as i32 * 10, None))
            .unwrap()
            .unwrap();
        prepared[index] = f
            .runtime
            .inspect(|d| {
                d.complete_configuration(
                    reservation,
                    Some(CompositedBuffer {
                        primary: composed(70 + index as u32),
                        storage: Box::new(Storage(logs[index].clone(), "drop new buffer")),
                    }),
                )
            })
            .unwrap();
        targets[index] = Some(Box::new(Target(logs[index].clone(), "drop new target")));
    }
    let requests = fixtures
        .iter()
        .zip(&prepared)
        .enumerate()
        .map(|(i, (f, p))| {
            f.runtime
                .inspect(|d| {
                    d.prepared_configuration_requests(
                        format!("card{i}"),
                        p.as_ref().unwrap(),
                        false,
                    )
                })
                .unwrap()
        })
        .collect();
    let result = execute_configuration(requests, false, || true);
    assert!(result.succeeded());

    let notifications = Rc::new(Cell::new(0));
    let _subscriptions = fixtures.each_ref().map(|f| {
        let runtimes = fixtures.each_ref().map(|f| f.runtime.clone());
        let notifications = notifications.clone();
        f.runtime.events().connect(move |event| {
            if matches!(event, OutputFrameEvent::Discarded { frame: 1 }) {
                for (i, runtime) in runtimes.iter().enumerate() {
                    assert_eq!(
                        runtime.inspect(|d| d.requested_reference_white()).unwrap(),
                        250 + i as i32 * 10
                    );
                    assert_eq!(
                        runtime.inspect(|d| d.frames().scanout_frame()).unwrap(),
                        Some(0)
                    );
                }
                notifications.set(notifications.get() + 1);
            }
        })
    });
    // No events are dispatched between adoption of the two native outputs.
    for index in 0..2 {
        fixtures[index]
            .runtime
            .adopt_configuration(
                &mut prepared[index],
                &mut targets[index],
                true,
                false,
                &|| true,
            )
            .unwrap();
        assert!(prepared[index].is_none() && targets[index].is_none());
        assert_eq!(notifications.get(), 0);
        assert_eq!(
            *logs[index].borrow(),
            ["drop old buffer", "replace target", "drop old target"]
        );
    }
    for f in &fixtures {
        f.runtime.publish_configuration_events();
    }
    assert_eq!(notifications.get(), 2);
    drop(guards);
    for f in &fixtures {
        assert!(
            !f.runtime
                .inspect(|d| d.configuration_route().configuring)
                .unwrap()
        );
    }
}

#[test]
fn source_failed_test_only_retains_old_output_and_releases_candidate_mode_blob() {
    let f = NativeRuntimeFixture::new(DrawHost::default());
    assert!(f.runtime.enable().unwrap());
    let guard = f.runtime.configuration_guard().unwrap();
    let reservation = f
        .runtime
        .inspect(|d| d.reserve_configuration(native_test_mode(), true, false, 203, None))
        .unwrap()
        .unwrap();
    struct BufferStorage(Rc<Cell<bool>>);
    impl lawn_compositor::backend::drm::submitted_frame::CompositedFrameStorage for BufferStorage {}
    impl Drop for BufferStorage {
        fn drop(&mut self) {
            self.0.set(true);
        }
    }
    let released = Rc::new(Cell::new(false));
    let prepared = f
        .runtime
        .inspect(|d| {
            d.complete_configuration(
                reservation,
                Some(
                    lawn_compositor::backend::drm::composited_buffer::CompositedBuffer {
                        primary: composed(70),
                        storage: Box::new(BufferStorage(released.clone())),
                    },
                ),
            )
        })
        .unwrap()
        .unwrap();
    let blob = prepared.mode_blob_id();
    let request = f
        .runtime
        .inspect(|d| d.prepared_configuration_requests("card0".into(), &prepared, false))
        .unwrap();
    f.device.test_results.borrow_mut().push_back(false);
    let result = execute_configuration(vec![request], true, || true);
    assert_eq!(result.status, DrmCommitStatus::TestFailed);
    assert!(!released.get());
    assert_eq!(
        f.runtime.inspect(|d| d.frames().scanout_frame()).unwrap(),
        Some(1)
    );
    drop(prepared);
    assert!(released.get());
    assert!(f.device.events().contains(&Event::DestroyBlob(blob)));
    drop(guard);
    assert!(
        !f.runtime
            .inspect(|d| d.configuration_route().configuring)
            .unwrap()
    );
    assert_eq!(commits(&f.device).len(), 1);
}

#[test]
fn source_reprobe_retains_composited_storage_until_confirmed_disable_and_rejects_late_flip() {
    let mut f = OutputFixture::new(true, true);
    f.enable();
    f.flip(1, 1);
    f.request();
    f.draw_due();
    assert_eq!(f.driver.frames().pending_frame(), Some(2));
    let old_token = commits(&f.device).last().unwrap().2;
    let before = commits(&f.device).len();
    // The unchanged route still reads the local composited frame. A
    // failed disable cannot release its owner, even on a keep-route plan.
    f.device.real_results.borrow_mut().push_back(false);
    assert!(!f.driver.retire_for_reprobe(true, true));
    assert_eq!(f.driver.frames().pending_frame(), Some(2));
    assert!(f.driver.retire_for_reprobe(true, true));
    assert_eq!(commits(&f.device).len(), before + 2);
    assert!(!f.driver.enabled());
    assert!(f.driver.frames().scanout_frame().is_none());
    assert!(f.driver.frames().pending_frame().is_none());
    let events = f.driver.events.len();
    f.send(old_token, 2);
    assert_eq!(f.driver.events.len(), events);
    assert!(f.driver.frames().scanout_frame().is_none());
    assert!(!f.driver.enable(&mut f.host));
    f.request();
    assert!(f.driver.scheduler().deadline().is_none());
}
#[test]
fn native_reprobe_retirement_reports_atomic_rejection_but_not_borrow_or_seat_loss() {
    use std::io::ErrorKind;

    // Actual native-readiness output runtime, real source owner and
    // recording KMS device. A borrowed route is not a terminal fault.
    let (f, _) = readiness_fixture();
    assert!(f.runtime.enable().unwrap());
    f.flip(1, 1);
    let before = commits(&f.device).len();
    let guard = f.runtime.configuration_guard().unwrap();
    let busy = f.runtime.retire_for_reprobe(true, true).unwrap_err();
    assert_eq!(busy.kind(), ErrorKind::WouldBlock);
    assert_eq!(commits(&f.device).len(), before);
    assert!(
        !f.runtime
            .inspect(|d| d.configuration_route().retiring)
            .unwrap()
    );
    drop(guard);

    // A real failed atomic retirement is different. The old scanout owner
    // remains retained, but the topology owner must terminate a current
    // Vulkan session, rather than classify this as another borrow retry.
    f.device.real_results.borrow_mut().push_back(false);
    let rejected = f.runtime.retire_for_reprobe(true, true).unwrap_err();
    assert_eq!(rejected.kind(), ErrorKind::Other);
    assert!(
        rejected
            .to_string()
            .contains("atomic KMS route retirement rejected")
    );
    assert_eq!(commits(&f.device).len(), before + 1);
    assert!(
        f.runtime
            .inspect(|d| d.configuration_route().retiring)
            .unwrap()
    );
    assert_eq!(
        f.runtime.inspect(|d| d.frames().scanout_frame()).unwrap(),
        Some(1)
    );
    assert!(
        f.runtime
            .inspect(|d| d.scheduler().deadline())
            .unwrap()
            .is_none()
    );

    // Seat removal does not prove a dark route and cannot issue a KMS
    // retirement ioctl on the unavailable device. It is not an atomic rejection.
    let lost = OutputFixture::new(true, true);
    let state = Rc::new(RefCell::new(NativeReadinessState::default()));
    let host = NativeReadinessHost {
        state,
        draw: DrawHost::default(),
        retry: false,
    };
    let event_loop = lost.main.event_loop().clone();
    let runtime = DrmOutputRuntime::new(lost.driver, host, event_loop);
    assert!(runtime.enable().unwrap());
    let before = commits(&lost.device).len();
    let old_storage = runtime
        .inspect(|d| (d.frames().scanout_frame(), d.frames().pending_frame()))
        .unwrap();
    assert!(old_storage.0.is_some() || old_storage.1.is_some());
    lost.session_active.set(false);
    let seat = runtime.retire_for_reprobe(true, true).unwrap_err();
    assert_eq!(seat.kind(), ErrorKind::NotConnected);
    assert_eq!(commits(&lost.device).len(), before);
    assert_eq!(
        runtime
            .inspect(|d| (d.frames().scanout_frame(), d.frames().pending_frame()))
            .unwrap(),
        old_storage
    );
}

#[test]
fn source_egl_reprobe_runtime_preserves_retry_after_rejected_atomic_retirement() {
    let f = NativeRuntimeFixture::new(DrawHost::default());
    assert!(f.runtime.enable().unwrap());
    f.flip(1, 1);
    let before = commits(&f.device).len();
    let guard = f.runtime.configuration_guard().unwrap();
    assert!(!f.runtime.retire_for_reprobe(true, true).unwrap());
    assert_eq!(commits(&f.device).len(), before);
    drop(guard);

    f.device.real_results.borrow_mut().push_back(false);
    assert!(!f.runtime.retire_for_reprobe(true, true).unwrap());
    assert_eq!(
        f.runtime.inspect(|d| d.frames().scanout_frame()).unwrap(),
        Some(1)
    );
    assert!(f.runtime.retire_for_reprobe(true, true).unwrap());
    assert!(
        f.runtime
            .inspect(|d| d.frames().scanout_frame())
            .unwrap()
            .is_none()
    );
    assert!(!f.runtime.inspect(|d| d.enabled()).unwrap());
}

#[test]
fn source_reprobe_removed_connector_omits_connector_and_failed_retire_holds_scanout() {
    let mut f = OutputFixture::new(true, true);
    f.enable();
    f.flip(1, 1);
    assert_eq!(f.driver.frames().scanout_frame(), Some(1));
    f.device.real_results.borrow_mut().push_back(false);
    assert!(!f.driver.retire_for_reprobe(false, false));
    assert_eq!(f.driver.frames().scanout_frame(), Some(1));
    assert!(f.driver.enabled());
    assert!(f.driver.scheduler().deadline().is_none());
    assert!(f.driver.retire_for_reprobe(false, false));
    let last = commits(&f.device).pop().unwrap();
    assert!(
        last.0
            .iter()
            .all(|property| property.object_id != CONNECTOR)
    );
    assert_eq!(last.1, drm_ffi::DRM_MODE_ATOMIC_ALLOW_MODESET);
    assert_eq!(last.2, 0);
    assert!(!f.driver.enabled());
    assert!(f.driver.frames().scanout_frame().is_none());
}

#[test]
fn source_reprobe_kept_route_must_disable_when_a_client_buffer_is_scanned_out() {
    let mut f = OutputFixture::new(true, true);
    f.host.direct = Some(buffer(XRGB, 0, 1));
    f.enable();
    f.flip(1, 1);
    assert!(f.driver.frames().shows_client_buffer());
    let before = commits(&f.device).len();
    assert!(f.driver.retire_for_reprobe(true, true));
    let all = commits(&f.device);
    assert_eq!(all.len(), before + 1);
    assert!(
        all.last()
            .unwrap()
            .0
            .iter()
            .any(|property| property.object_id == CONNECTOR
                && property.property_id == CONNECTOR_CRTC
                && property.value == 0)
    );
    assert!(!f.driver.frames().shows_client_buffer());
}

#[test]
fn source_physical_device_removal_does_not_submit_another_kms_request() {
    let mut f = OutputFixture::new(true, true);
    f.enable();
    f.flip(1, 1);
    f.request();
    f.draw_due();
    let old_token = commits(&f.device).last().unwrap().2;
    let before = commits(&f.device).len();
    f.driver.retire_removed_device();
    assert_eq!(commits(&f.device).len(), before);
    assert!(f.driver.frames().scanout_frame().is_none());
    assert!(f.driver.frames().pending_frame().is_none());
    assert!(!f.driver.enabled());
    let events = f.driver.events.len();
    f.send(old_token, 2);
    assert_eq!(f.driver.events.len(), events);
    assert!(!f.driver.enable(&mut f.host));
    f.request();
    assert!(f.driver.scheduler().deadline().is_none());
}

#[test]
fn source_reprobe_reappeared_path_reopens_after_retired_owner_survives_failed_publication() {
    use lawn_compositor::backend::drm::native_backend_startup::{
        SecondaryPathPlan, plan_secondary_paths,
    };
    use std::path::{Path, PathBuf};

    let primary = Path::new("/dev/dri/card0");
    let returning = PathBuf::from("/dev/dri/card1");
    let retained = PathBuf::from("/dev/dri/card2");
    let current = [returning.clone(), retained.clone()];
    let absent = [primary.to_owned(), retained.clone()];
    let initial = plan_secondary_paths(true, primary, &current, &absent, &[]);
    assert_eq!(initial.removed, [returning.clone()]);
    assert!(initial.added.is_empty());

    // Actual old source reader and recording KMS route. A failed subsequent
    // target preparation/publication leaves this owner in the old list.
    let old = NativeRuntimeFixture::new(DrawHost::default());
    assert!(old.runtime.enable().unwrap());
    old.flip(1, 1);
    old.runtime.schedule_frame(Reason::Scene, false);
    old.drive_to_commit(2);
    let cookie = old
        .runtime
        .inspect(|driver| driver.token_for_frame(2).unwrap())
        .unwrap();
    let before = commits(&old.device).len();
    old._source.stop_removed_device();
    old.runtime.retire_removed_device().unwrap();
    assert!(old._source.is_removed());
    assert_eq!(
        commits(&old.device).len(),
        before,
        "no KMS request on vanished device"
    );
    assert_eq!(old._source.pending(), 0);
    assert!(
        old._source
            .submit(
                CRTC,
                |_| panic!("removed callback"),
                |_| panic!("removed KMS commit")
            )
            .is_none()
    );
    assert!(!old.runtime.inspect(|driver| driver.enabled()).unwrap());

    // The same pathname reappears while the prior failed publication
    // still retains the old native owner. Use its actual stopped reader
    // as the irreversible retirement proof, not pathname presence alone.
    let retired = current
        .iter()
        .filter(|path| **path == returning && old._source.is_removed())
        .cloned()
        .collect::<Vec<_>>();
    let discovered = [primary.to_owned(), returning.clone(), retained];
    assert_eq!(
        plan_secondary_paths(true, primary, &current, &discovered, &retired),
        SecondaryPathPlan {
            removed: vec![returning.clone()],
            added: vec![returning],
        }
    );

    // Positive replacement proof uses a new file/reader and new KMS
    // cookie. A delayed event from the old card cannot advance it, even
    // though the recording fixture intentionally reuses the same CRTC ID.
    let replacement = NativeRuntimeFixture::new(DrawHost::default());
    assert!(!replacement._source.is_removed());
    assert!(replacement.runtime.enable().unwrap());
    let fresh = replacement
        .runtime
        .inspect(|driver| driver.token_for_frame(1).unwrap())
        .unwrap();
    assert_ne!(fresh, cookie);
    old.raw_flip(cookie, 2);
    replacement.raw_flip(cookie, 2);
    assert_eq!(
        old.runtime
            .inspect(|driver| driver.statistics().unique_completions)
            .unwrap(),
        1
    );
    assert_eq!(
        replacement
            .runtime
            .inspect(|driver| driver.statistics().unique_completions)
            .unwrap(),
        0
    );
    assert_eq!(replacement._source.pending(), 1);
    replacement.flip(1, 1);
    assert_eq!(
        replacement
            .runtime
            .inspect(|driver| driver.statistics().unique_completions)
            .unwrap(),
        1
    );
    assert_eq!(replacement._source.pending(), 0);
}

#[test]
fn source_capture_owner_uses_native_binding_tokens_excludes_overlay_and_announces_screenshot() {
    use lawn_compositor::{
        accelerators::actions::Action,
        backend::drm::{
            composited_buffer::CompositedBuffer,
            scene_output_host::{CompositedTarget, SceneDrawCallbacks, SceneDrawSettings},
            submitted_frame::CompositedFrameStorage,
        },
        clipboard::selection::create_selection_pipe,
        compositor::{fence_watch::SurfaceDispatcher, output::Output},
        core::{
            capture_runtime::{CaptureDependencies, CaptureRuntime},
            shell_layers::ShellLayers,
        },
        display::{
            display_manager::DisplayManager,
            display_types::{
                AppliedConfiguration, DisplayId, DisplayMode, DisplaySnapshot, HardwareSnapshot,
                LogicalDisplay,
            },
            native_scene_output::{SceneOutputBinding, SceneOutputContext},
            output_frame_binding::FrameTokens,
        },
        input::{
            input_manager::InputManager, input_method_settings::InputMethodSettings, seat::Seat,
        },
        render::{
            egl_context::EglContext, egl_render_target::EglRenderTarget, egl_renderer::EglRenderer,
            renderer::Color,
        },
        scene::{node_behavior::ColorNode, scene::Scene},
        session::{
            session_controller::SessionController, session_state::SessionState,
            session_teardown::SessionTeardown,
        },
        shell::screenshot::{
            capture_clipboard::MIME,
            capture_notifier::CaptureNotifier,
            native_runtime::{NativeScreenshotDependencies, NativeScreenshotRuntime},
            screen_capture::Output as CaptureOutput,
            screenshot_owner::{ScreenshotOwner, ScreenshotShellHost, display_outputs},
            screenshot_service::ScreenshotBackend,
        },
        wayland::{
            protocol_globals::register_core_globals,
            protocols::ProtocolState,
            restricted_globals::{RestrictedDependencies, RestrictedGlobals},
            security_delegate::ExecutableSecurityDelegate,
        },
        wm::window_manager::WindowManager,
    };
    use lawn_toolkit::{
        base::{settings::Settings, uuid::Uuid},
        ui::bitmap::Bitmap,
    };
    use std::{
        sync::Arc,
        time::{Duration, Instant},
    };
    struct Storage;
    impl CompositedFrameStorage for Storage {}
    struct Pbuffer {
        target: Rc<RefCell<EglRenderTarget>>,
    }
    impl CompositedTarget for Pbuffer {
        fn begin(&mut self, r: &mut EglRenderer) -> bool {
            r.begin_frame(self.target.clone())
        }
        fn finish(&mut self, r: &mut EglRenderer) -> (bool, Option<CompositedBuffer>) {
            if !r.end_frame(&self.target) {
                return (false, None);
            }
            (
                true,
                Some(CompositedBuffer {
                    primary: composed(55),
                    storage: Box::new(Storage),
                }),
            )
        }
    }
    #[derive(Default)]
    struct Notice {
        images: RefCell<Vec<u32>>,
        memory: Cell<u32>,
    }
    impl ScreenshotShellHost for Notice {
        fn recording(&self) -> bool {
            false
        }
        fn take_screenshot(&self, _: bool) {
            panic!("UI not invoked in owner test");
        }
        fn take_partial_screenshot(&self, _: bool) {
            panic!("UI not invoked in owner test");
        }
        fn start_capture_mode(&self) {
            panic!("UI not invoked in owner test");
        }
        fn stop_recording(&self) {
            panic!("Recording not invoked in owner test");
        }
        fn announce_taken(&self, image: &Bitmap<'_>) -> bool {
            self.images.borrow_mut().push(image.pixel(2, 2));
            true
        }
        fn release_freed_memory_soon(&self) {
            self.memory.set(self.memory.get() + 1);
        }
    }
    let main = MainLoop::new().unwrap();
    let event_loop = main.event_loop().clone();
    let scene = Rc::new(Scene::default());
    scene.set_size(SIZE);
    let layers = ShellLayers::new(&scene).unwrap();
    let compositor = layers
        .surfaces
        .with(|node| SurfaceDispatcher::with_surface_container(event_loop.clone(), node))
        .unwrap();
    let server = ProtocolState::create_server(compositor.clone(), false).unwrap();
    let seat = Seat::new();
    let windows = WindowManager::new(compositor.clone(), event_loop.clone(), Some(seat.clone()));
    let input = InputManager::new(seat.clone(), compositor.clone(), event_loop.clone());
    let _core = register_core_globals(&server, &seat, &input, &windows).unwrap();
    let temp = std::env::temp_dir().join(format!("lawn-native-capture-owner-{}", Uuid::generate()));
    std::fs::create_dir(&temp).unwrap();
    let security = Arc::new(ExecutableSecurityDelegate::new(
        &[],
        &[],
        &[],
        false,
        &[],
        &[],
    ));
    let restricted = RestrictedGlobals::register(RestrictedDependencies {
        server: &server,
        seat: &seat,
        manager: &windows,
        security,
        input_method_popup_layer: layers.input_method.clone(),
        placement_area: None,
        input_method_settings: Rc::new(InputMethodSettings::new(
            Some(temp.join("config")),
            vec![temp.clone()],
        )),
        launch_input_method: false,
        input_method_override: String::new(),
    })
    .unwrap();
    let teardown = SessionTeardown::new(compositor.clone(), &seat, &windows, Some(&input));
    let session = SessionController::new(None, Some(teardown.clone()), SessionState::Active);
    seat.set_session_gate(Some(session.clone()));
    windows.set_session_gate(Some(session.clone()));
    let selection = seat.selection().clone();
    let owner = CaptureRuntime::register(CaptureDependencies {
        server: &server,
        restricted: &restricted,
        event_loop: &event_loop,
        compositor: compositor.clone(),
        scene: scene.clone(),
        layers: &layers,
        session: session.clone(),
        teardown,
        seat,
        windows,
        cursor: None,
        control_grants: None,
        shadow_bounds: None,
        effects_visible: None,
    })
    .unwrap();
    // Synthetic background and excluded screenshot UI. Never read a host screen.
    let red = layers
        .surfaces
        .with(|n| {
            n.add_child(ColorNode::create(
                Color {
                    r: 1.,
                    g: 0.,
                    b: 0.,
                    a: 1.,
                },
                "test red",
            ))
            .unwrap()
        })
        .unwrap();
    red.with(|n| n.set_geometry(Rect::from(SIZE)));
    let green = layers
        .surfaces
        .with(|n| {
            n.add_child(ColorNode::create(
                Color {
                    r: 0.,
                    g: 1.,
                    b: 0.,
                    a: 0.5,
                },
                "excluded test overlay",
            ))
            .unwrap()
        })
        .unwrap();
    green.with(|n| {
        n.set_geometry(Rect::from(SIZE));
        n.set_excluded_from_capture(true);
    });
    let context = EglContext::create_surfaceless(8).unwrap();
    let target = Rc::new(RefCell::new(
        EglRenderTarget::create_pbuffer(&context, SIZE).unwrap(),
    ));
    let renderer = Rc::new(RefCell::new(EglRenderer::new(context)));
    let model = Output {
        name: "synthetic-native".into(),
        display_id: "mock".into(),
        pixel_size: SIZE,
        logical_extent: SIZE,
        ..Default::default()
    };
    let display = Rc::new(DisplayManager::default());
    let id = DisplayId::new("mock");
    let hardware = HardwareSnapshot {
        compositor_instance_id: "fixture".into(),
        seat_id: "fixture-seat".into(),
        topology_generation: 1,
        displays: vec![DisplaySnapshot {
            session_id: id.clone(),
            persistent_key: "fixture-edid".into(),
            port_key: "fixture-port".into(),
            connector_name: "synthetic-native".into(),
            device_path: "fixture-device".into(),
            physical_size_mm: Size::new(100, 100),
            modes: vec![DisplayMode {
                pixel_size: SIZE,
                refresh_millihz: 60000,
                horizontal_total: SIZE.width,
                vertical_total: SIZE.height,
                ..Default::default()
            }],
            ..Default::default()
        }],
    };
    let applied = AppliedConfiguration {
        compositor_instance_id: hardware.compositor_instance_id.clone(),
        topology_generation: hardware.topology_generation,
        revision: 1,
        logical_displays: vec![LogicalDisplay {
            id: id.clone(),
            destinations: vec![id],
            wayland_name: "synthetic-native".into(),
            bounds: Rect::from(SIZE),
            work_area: Rect::from(SIZE),
            primary: true,
            ..Default::default()
        }],
        ..Default::default()
    };
    assert!(display.install_hardware(hardware.clone(), None));
    assert!(display.install_applied(applied.clone(), None));
    owner.observe_display_changes(Some(&display));
    let (f, bound) =
        NativeRuntimeFixture::new_with(main, no_color_config(), |driver, event_loop| {
            let bound = SceneOutputBinding::new(
                driver,
                Pbuffer { target },
                &SceneOutputContext {
                    renderer: renderer.clone(),
                    scene: scene.clone(),
                    manager: display.clone(),
                    compositor: compositor.clone(),
                    tokens: Rc::new(FrameTokens::default()),
                    event_loop,
                },
                model,
                Rc::new(SceneDrawSettings::default()),
                owner.draw_callbacks(SceneDrawCallbacks::default()),
                false,
            )
            .unwrap();
            (bound.runtime.clone(), bound)
        });
    owner.set_renderer(Some(&renderer.borrow()));
    owner.bind_output_frames([bound.binding.clone()]);
    // NativeSessionRuntime::attach_capture_owner installs this actual
    // capture-to-output repaint callback. Without it the early tests happen
    // to ride startup frames, but an idle output correctly never wakes.
    let runtime = f.runtime.downgrade();
    owner.set_output_repaint(Some(Rc::new(move || {
        if let Some(runtime) = runtime.upgrade() {
            runtime.schedule_demand_check(Reason::Scene, true);
        }
    })));
    let result = Rc::new(RefCell::new(None));
    let r = result.clone();
    let _handle = owner.manager.capture(
        Some(
            lawn_compositor::wayland::protocols::image_capture::ImageCaptureManager::output_source(
                "synthetic-native",
            ),
        ),
        false,
        Box::new(move |image, _| {
            r.replace(Some(image));
        }),
    );
    assert!(f.runtime.enable().unwrap());
    assert!(result.borrow().is_none());
    f.flip(1, 1);
    f.main.event_loop().dispatch().unwrap();
    let image = result
        .take()
        .expect("capture from actual output presentation");
    assert_eq!(image.pixel(2, 2), 0xffff0000);
    // Exercise the race deterministically: commit another actual frame,
    // but leave its real KMS completion pending. An already serviced
    // capture is no longer a reason to wake an otherwise idle output.
    if commits(&f.device).len() < 2 {
        f.runtime.warm_up();
    }
    f.drive_to_commit(2);
    let notices = Rc::new(Notice::default());
    let screenshots = ScreenshotOwner::new(
        owner.clone(),
        &event_loop,
        Rc::new(|| {
            vec![CaptureOutput {
                name: "synthetic-native".into(),
                bounds: Rect::from(SIZE),
            }]
        }),
        notices.clone(),
    );
    let result = Rc::new(RefCell::new(None));
    let r = result.clone();
    screenshots.capture_output(
        "synthetic-native".into(),
        false,
        Box::new(move |png| {
            r.replace(Some(png));
        }),
    );
    // Delivery of the first capture may schedule a startup repaint before
    // the screenshot request. Complete every actually committed KMS frame,
    // as the native event source would; frame 2 need not be the screenshot.
    let end = Instant::now() + Duration::from_secs(6);
    let mut sequence = 1;
    while result.borrow().is_none() {
        f.main.event_loop().dispatch().unwrap();
        if let Some(frame) = f
            .runtime
            .inspect(|driver| driver.frames().pending_frame())
            .unwrap()
        {
            sequence += 1;
            f.flip(frame, sequence);
        }
        std::thread::sleep(Duration::from_millis(2));
        assert!(Instant::now() < end);
    }
    let png = result.take().unwrap().unwrap();
    assert!(commits(&f.device).len() >= 2);
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    assert_eq!(notices.images.borrow().as_slice(), [0xffff0000]);
    assert_eq!(notices.memory.get(), 1);
    // Exercise the real shell shortcut owner, not a synthetic screenshot
    // backend. The fixture has only a software-EGL output and private files.
    let folder = temp.join("screenshots");
    let settings_path = temp.join("shell.conf");
    let mut settings = Settings::new(settings_path.clone());
    settings.set_value("Screenshot/ImageDestination", "custom");
    settings.set_value("Screenshot/CustomImageFolder", &folder.to_string_lossy());
    settings.sync().unwrap();
    let native = NativeScreenshotRuntime::new(NativeScreenshotDependencies {
        capture: owner.clone(),
        event_loop: event_loop.clone(),
        outputs: Rc::new({
            let display = display.clone();
            move || display_outputs(&display)
        }),
        selection: selection.clone(),
        settings_path,
        // No ambient session bus, audio player, or user's notification owner.
        notifier: CaptureNotifier::with_launcher(&event_loop, None, Rc::new(|_, _| {})),
    });
    assert!(native.start(None));
    let end = Instant::now() + Duration::from_secs(6);
    while !native.settings_ready() {
        f.main.event_loop().dispatch().unwrap();
        std::thread::sleep(Duration::from_millis(1));
        assert!(Instant::now() < end);
    }
    let drive_native = |sequence: &mut u32| {
        let end = Instant::now() + Duration::from_secs(6);
        while native.busy() {
            f.main.event_loop().dispatch().unwrap();
            if let Some(frame) = f
                .runtime
                .inspect(|driver| driver.frames().pending_frame())
                .unwrap()
            {
                *sequence += 1;
                f.flip(frame, *sequence);
            }
            std::thread::sleep(Duration::from_millis(2));
            assert!(Instant::now() < end);
        }
    };
    // Complete any existing source work before the real shortcut. This
    // capture must wake an otherwise settled output through its actual
    // named capture demand, rather than ride an unrelated startup frame.
    let end = Instant::now() + Duration::from_secs(6);
    let mut quiet = 0;
    while quiet < 3 {
        f.main.event_loop().dispatch().unwrap();
        if let Some(frame) = f
            .runtime
            .inspect(|driver| driver.frames().pending_frame())
            .unwrap()
        {
            sequence += 1;
            f.flip(frame, sequence);
            quiet = 0;
        } else if f.runtime.wakeup_armed().is_none() && f.runtime.timeout_armed().is_none() {
            quiet += 1;
        } else {
            quiet = 0;
        }
        std::thread::sleep(Duration::from_millis(2));
        assert!(Instant::now() < end);
    }
    let before_idle_capture = f.runtime.inspect(|driver| driver.statistics()).unwrap();
    native.shortcut(Action::TakeScreenshot);
    assert!(native.busy());
    native.shortcut(Action::TakeScreenshot); // coalesce while one native action is in flight
    drive_native(&mut sequence);
    let after_idle_capture = f.runtime.inspect(|driver| driver.statistics()).unwrap();
    assert!(after_idle_capture.demand_probes > before_idle_capture.demand_probes);
    assert!(after_idle_capture.frame_plans.capture > before_idle_capture.frame_plans.capture);
    assert!(after_idle_capture.kms_commits > before_idle_capture.kms_commits);
    let files = std::fs::read_dir(&folder)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect::<Vec<_>>();
    assert_eq!(files.len(), 1);
    let file = &files[0];
    assert!(
        file.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("Screenshot ")
    );
    let actual = std::fs::read(file).unwrap();
    assert_eq!(Bitmap::decode(&actual).pixel(2, 2), 0xffff0000);

    // Clipboard shortcut uses the same real frame owner and PNG encoder.
    native.shortcut(Action::TakeScreenshotToClipboard);
    drive_native(&mut sequence);
    let selected = selection.source().expect("real selection source");
    assert!(selected.supports(MIME));
    let (reader, writer) = create_selection_pipe().unwrap();
    selected.send(MIME, writer);
    let mut clipboard = Vec::new();
    let end = Instant::now() + Duration::from_secs(6);
    loop {
        f.main.event_loop().dispatch().unwrap();
        let mut buffer = [0u8; 4096];
        match rustix::io::read(&reader, &mut buffer) {
            Ok(0) => break,
            Ok(size) => clipboard.extend_from_slice(&buffer[..size]),
            Err(rustix::io::Errno::AGAIN) => {}
            Err(error) => panic!("{error}"),
        }
        assert!(Instant::now() < end);
    }
    assert_eq!(Bitmap::decode(&clipboard).pixel(2, 2), 0xffff0000);
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
    // Optional test evidence is synthetic red/green output only.
    if let Some(path) =
        std::env::var_os("LAWN_SCREENSHOT_EVIDENCE_DIR").map(std::path::PathBuf::from)
    {
        assert!(path.is_absolute());
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("native-keyboard-screenshot.png"), &actual).unwrap();
        std::fs::write(path.join("native-clipboard-screenshot.png"), &clipboard).unwrap();
    }
    // Start a capture, then withdraw permission before the deferred owner turn.
    // Nothing may be published by the stale intent (even after wake).
    native.shortcut(Action::TakeScreenshot);
    assert!(native.busy());
    let before = owner.manager.capture_epoch();
    session.set_sleeping(true);
    assert!(!owner.allowed());
    session.set_sleeping(false);
    assert!(owner.allowed());
    assert_ne!(owner.manager.capture_epoch(), before);
    drive_native(&mut sequence);
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
    native.shortcut(Action::TakeScreenshot);
    assert!(native.busy());
    let before = owner.manager.capture_epoch();
    session.set_seat_active(false);
    assert!(!owner.allowed());
    session.set_seat_active(true);
    assert!(owner.allowed());
    assert_ne!(owner.manager.capture_epoch(), before);
    drive_native(&mut sequence);
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
    let (reader, writer) = create_selection_pipe().unwrap();
    selected.send(MIME, writer);
    assert_eq!(rustix::io::read(&reader, &mut [0u8; 8]), Ok(0));
    // Hold a real output completion across a same-bounds applied revision.
    // The flip can post its private bitmap, but the owner loop has not yet
    // run the callback which could publish it.
    eprintln!("topology fixture: request real capture on settled output");
    let commits_before = commits(&f.device).len();
    native.shortcut(Action::TakeScreenshot);
    let end = Instant::now() + Duration::from_secs(6);
    let mut observed_pending = false;
    loop {
        f.main.event_loop().dispatch().unwrap();
        assert!(
            native.busy(),
            "capture must not publish before revision edge"
        );
        observed_pending |= owner.manager.has_pending("synthetic-native");
        if let Some(frame) = f
            .runtime
            .inspect(|driver| driver.frames().pending_frame())
            .unwrap()
        {
            let token = f
                .runtime
                .inspect(|driver| driver.token_for_frame(frame).unwrap())
                .unwrap();
            sequence += 1;
            f.queue_raw_flip(token, sequence);
            // Drain the actual DRM event but do not run the newly posted
            // capture completion. EventLoop::dispatch_received differs from
            // dispatch precisely at this owner-loop delivery boundary.
            f.main.event_loop().dispatch_received().unwrap();
            if observed_pending && !owner.manager.has_pending("synthetic-native") {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(1));
        assert!(
            Instant::now() < end,
            "actual pending capture never reached a matching output flip"
        );
    }
    assert!(native.busy());
    assert!(commits(&f.device).len() > commits_before);
    eprintln!(
        "topology fixture: actual capture completed; pixel callback held before same-bounds revision"
    );
    // Same logical name and bounds: only generation identity distinguishes it.
    let before = owner.manager.capture_epoch();
    let outputs_before = display_outputs(&display);
    let mut revised = applied.clone();
    revised.revision += 1;
    assert!(display.install_applied(revised.clone(), None));
    assert_eq!(display_outputs(&display), outputs_before);
    assert_ne!(owner.manager.capture_epoch(), before);
    drive_native(&mut sequence);
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);

    eprintln!("topology fixture: require a fresh real screenshot after revision");
    native.shortcut(Action::TakeScreenshot);
    drive_native(&mut sequence);
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 2);
    // A hardware reprobe that restores identical logical geometry must also
    // invalidate the old epoch immediately, before the applied state returns.
    native.shortcut(Action::TakeScreenshot);
    assert!(native.busy());
    let before = owner.manager.capture_epoch();
    let mut replugged = hardware.clone();
    replugged.topology_generation += 1;
    assert!(display.install_hardware(replugged.clone(), None));
    revised.topology_generation = replugged.topology_generation;
    revised.revision += 1;
    assert!(display.install_applied(revised, None));
    assert_eq!(display_outputs(&display), outputs_before);
    assert_ne!(owner.manager.capture_epoch(), before);
    drive_native(&mut sequence);
    assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 2);
    // A protected descendant is not a source-level direct overlay. Fail
    // closed rather than let the regular subtree renderer reveal its pixels.
    let nested = red
        .with(|n| {
            n.add_child(ColorNode::create(
                Color {
                    r: 0.,
                    g: 0.,
                    b: 1.,
                    a: 1.,
                },
                "nested protected pixels",
            ))
            .unwrap()
        })
        .unwrap();
    nested.with(|n| {
        n.set_geometry(Rect::from(SIZE));
        n.set_excluded_from_capture(true);
    });
    let denied = Rc::new(RefCell::new(None));
    let r = denied.clone();
    screenshots.capture_output(
        "synthetic-native".into(),
        false,
        Box::new(move |png| {
            r.replace(Some(png));
        }),
    );
    // The privacy failure resolves at paint, before presentation. It may
    // suppress an unnecessary third DRM commit, so do not require a flip.
    f.runtime.schedule_scene_change(true);
    let end = Instant::now() + Duration::from_secs(6);
    while denied.borrow().is_none() {
        f.main.event_loop().dispatch().unwrap();
        std::thread::sleep(Duration::from_millis(2));
        assert!(Instant::now() < end);
    }
    assert!(denied.take().unwrap().is_err());
    assert_eq!(notices.images.borrow().as_slice(), [0xffff0000]);
    // Source session lock is purely a synthetic state transition here. No
    // OS power, lock, capture, or input action is issued.
    assert!(session.request_lock());
    assert!(!owner.allowed());
    let denied = Rc::new(RefCell::new(None));
    let r = denied.clone();
    screenshots.capture_output(
        "synthetic-native".into(),
        false,
        Box::new(move |png| {
            r.replace(Some(png));
        }),
    );
    assert!(denied.take().unwrap().is_err());
    assert_eq!(notices.images.borrow().as_slice(), [0xffff0000]);
    native.shutdown();
    owner.shutdown();
    restricted.shutdown().unwrap();
    let _ = std::fs::remove_dir_all(temp);
}

#[test]
fn output_double_drop_never_signals_client_read_after_unconfirmed_retirement() {
    let buffer = acquired_client();
    let releases = Rc::new(RefCell::new(Vec::new()));
    buffer
        .buffer()
        .add_release(Rc::new(ReleaseRecord(releases.clone())));
    let legacy = Rc::new(Cell::new(0));
    buffer.buffer().set_release_callback({
        let legacy = legacy.clone();
        move || legacy.set(legacy.get() + 1)
    });
    {
        let mut frames = OutputFrames::default();
        frames.modeset_committed(submitted(1, &buffer), fixed_presentation());
        buffer.buffer().on_detach(false);
        assert!(!buffer.buffer().is_released());
    }
    assert!(releases.borrow().is_empty());
    assert_eq!(legacy.get(), 0);
    assert!(!buffer.buffer().is_released());
}

#[test]
fn output_confirmed_disable_retires_old_token_and_new_route_has_no_stale_timeout() {
    let mut f = OutputFixture::new(true, true);
    f.enable();
    let old = f.driver.token_for_frame(1).unwrap();
    f.driver.take_events();
    f.driver.disable();
    assert!(f.driver.token_for_frame(1).is_none());
    assert!(f.driver.flip_timeout_deadline().is_none());
    f.enable();
    let new = f.driver.token_for_frame(2).unwrap();
    assert_ne!(old, new);
    f.send(new, 4);
    assert!(f.driver.flip_timeout_deadline().is_none());
    f.driver.take_events();
    f.send(old, 5);
    assert!(f.driver.take_events().is_empty());
    assert!(f.driver.flip_timeout_deadline().is_none());
}

#[test]
fn output_blocked_resume_draws_fresh_instead_of_reasserting_old_client_scanout() {
    let mut f = OutputFixture::new(true, true);
    f.host.direct = Some(buffer(XRGB, 0, 1));
    f.enable();
    f.flip(1, 1);
    assert!(f.driver.frames().shows_client_buffer());
    f.driver.set_secure_scanout(true);
    f.session_active.set(false);
    f.driver.disable();
    let drawn = f.host.drawn;
    assert!(f.driver.frames().shows_client_buffer());
    f.session_active.set(true);
    f.enable();
    assert!(f.host.drawn > drawn);
    assert!(!f.driver.frames().shows_client_buffer());
}

#[test]
fn scene_host_transition_resolves_live_hdr_then_sdr_without_native_frame() {
    use lawn_compositor::{
        backend::drm::{
            composited_buffer::CompositedBuffer,
            drm_output_discovery::NativeOutputConfig,
            drm_properties::Property,
            output_hdr_capability::NativeHdrCapability,
            scene_output_host::{
                CompositedTarget, PreparedCompositedTarget, SceneDrawCallbacks, SceneDrawSettings,
            },
            submitted_frame::CompositedFrameStorage,
        },
        compositor::{fence_watch::SurfaceDispatcher, output::Output},
        display::{
            display_manager::DisplayManager,
            display_types::DisplayId,
            native_configuration::{
                NativeConfigurationOptions, NativeModeChange, PreparedNativeMode,
                configure_output_targets,
            },
            native_initial_outputs::{NativeBoundHead, NativeInitialOutputs, NativeOutputDevice},
            native_scene_output::{SceneOutputBinding, SceneOutputContext},
            output_frame_binding::FrameTokens,
        },
        render::{
            color_description::OutputColorMode,
            egl_context::EglContext,
            egl_render_target::EglRenderTarget,
            egl_renderer::EglRenderer,
            output_render_context::OutputRenderContext,
            renderer::{Color, Renderer},
        },
        scene::scene::Scene,
    };
    struct Storage;
    impl CompositedFrameStorage for Storage {}
    struct Target(Rc<RefCell<EglRenderTarget>>);
    impl CompositedTarget for Target {
        fn capture_transition(
            &mut self,
            renderer: &mut EglRenderer,
            output: OutputRenderContext,
            paint: &mut dyn FnMut(&mut EglRenderer),
        ) -> Option<Box<dyn Texture>> {
            renderer
                .capture_transition_texture(self.0.clone(), output, paint)
                .map(|t| t as Box<dyn Texture>)
        }
        fn begin(&mut self, renderer: &mut EglRenderer) -> bool {
            renderer.begin_frame(self.0.clone())
        }
        fn finish(&mut self, renderer: &mut EglRenderer) -> (bool, Option<CompositedBuffer>) {
            let ok = renderer.end_frame(&self.0);
            (
                ok,
                ok.then(|| CompositedBuffer {
                    primary: composed(55),
                    storage: Box::new(Storage),
                }),
            )
        }
    }

    // Real software EGL/FP16 working shaders. The native device and
    // framebuffer storage are recording KMS fixtures; the 8-bit pbuffer is
    // only a geometry anchor for the SDR destination, never an HDR link.
    let egl = EglContext::create_surfaceless(8).unwrap();
    let renderer = Rc::new(RefCell::new(EglRenderer::new(egl.clone())));
    if !renderer.borrow_mut().supports_managed_color() {
        eprintln!("managed transition test requires a real FP16 working target");
        return;
    }
    eprintln!("actual managed-color EGL renderer available for native transition");
    let target = || {
        Target(Rc::new(RefCell::new(
            EglRenderTarget::create_pbuffer(&egl, SIZE).unwrap(),
        )))
    };
    let main = MainLoop::new().unwrap();
    let scene = Rc::new(Scene::default());
    scene.set_size(SIZE);
    assert!(!scene.has_color_managed_content(Rect::from(SIZE)));
    let compositor =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let settings = Rc::new(SceneDrawSettings::default());
    let mut color = settings.color.get();
    color.experimental_hdr_enabled = true;
    color.peak_luminance = 1000.;
    settings.color.set(color);
    let rgb10 = Fourcc::Xrgb2101010 as u32;
    let mut cfg = commit_config();
    cfg.planes[0].formats.insert(rgb10, vec![0]);
    cfg.connector_properties.insert_property(
        "HDR_OUTPUT_METADATA",
        Property {
            id: 301,
            flags: drm_ffi::DRM_MODE_PROP_BLOB,
            ..Default::default()
        },
    );
    cfg.connector_properties.insert_property(
        "Colorspace",
        Property {
            id: 302,
            flags: drm_ffi::DRM_MODE_PROP_ENUM,
            enums: BTreeMap::from([("Default".into(), 3), ("BT2020_RGB".into(), 17)]),
            ..Default::default()
        },
    );
    cfg.connector_properties.insert_property(
        "max bpc",
        Property {
            id: 303,
            value: 8,
            flags: drm_ffi::DRM_MODE_PROP_RANGE,
            range: Some((6, 12)),
            ..Default::default()
        },
    );
    let (f, mut binding) = NativeRuntimeFixture::new_with(main, cfg.clone(), |driver, loop_| {
        let context = SceneOutputContext {
            renderer: renderer.clone(),
            scene: scene.clone(),
            manager: Rc::new(DisplayManager::default()),
            compositor,
            tokens: Rc::new(FrameTokens::default()),
            event_loop: loop_,
        };
        let binding = SceneOutputBinding::new(
            driver,
            target(),
            &context,
            Output {
                name: "DP-1".into(),
                display_id: "transition".into(),
                pixel_size: SIZE,
                ..Default::default()
            },
            settings.clone(),
            SceneDrawCallbacks::default(),
            false,
        )
        .unwrap();
        (binding.runtime.clone(), binding)
    });
    binding.native_hdr = Some(NativeHdrCapability {
        formats: vec![rgb10],
        supported: true,
        peak_luminance: 1000.,
    });
    let outputs = NativeInitialOutputs::new(vec![NativeBoundHead {
        config: RefCell::new(NativeOutputConfig {
            scanout: cfg,
            primary_plane_id: PRIMARY,
            mode: native_test_mode(),
            modes: vec![native_test_mode()],
            name: "DP-1".into(),
            edid: vec![],
            port_path: "DP-1".into(),
            physical_size_mm: SIZE,
            subpixel: drm::control::connector::SubPixel::HorizontalRgb,
            plane_properties: plane_props(true),
            allow_hdr: true,
        }),
        carried_frame: RefCell::new(None),
        device: NativeOutputDevice {
            key: "card0".into(),
            path: "/dev/dri/card0".into(),
            driver: "mock".into(),
            foreign_renderer: false,
            format: XRGB,
        },
        output: binding,
        cursor_sink: Rc::new(f.runtime.clone()),
    }]);
    for active in [true, false] {
        // Actual grouped TEST_ONLY and blocking KMS commit update the
        // driver's transport and own the candidate buffer before capture.
        let result = configure_output_targets(
            &outputs,
            &[NativeModeChange {
                display: DisplayId::new("transition"),
                mode: native_test_mode(),
                enabled: true,
                blanked: false,
                hdr: active,
                reference_white: 203,
            }],
            NativeConfigurationOptions::default(),
            || true,
            |head, change, _, park, _| {
                let reservation = head
                    .output
                    .runtime
                    .inspect(|driver| {
                        driver.reserve_configuration(
                            change.mode,
                            change.enabled,
                            change.blanked,
                            change.reference_white,
                            change.hdr.then_some(1000),
                        )
                    })
                    .unwrap()
                    .unwrap();
                let primary = PlaneContent {
                    format: if active { rgb10 } else { XRGB },
                    ..composed(80 + u32::from(active))
                };
                let prepared = head
                    .output
                    .runtime
                    .inspect(|driver| {
                        driver.complete_configuration(
                            reservation,
                            Some(CompositedBuffer {
                                primary,
                                storage: Box::new(Storage),
                            }),
                        )
                    })
                    .unwrap()
                    .unwrap();
                Ok(PreparedNativeMode {
                    driver: Some(prepared),
                    target: Some(PreparedCompositedTarget::typed(
                        &renderer,
                        Box::new(target()),
                    )),
                    carried: None,
                    park,
                })
            },
        );
        assert!(result.succeeded(), "{result:?}");
        assert_eq!(f.runtime.inspect(|d| d.hdr_active()).unwrap(), active);
        assert!(
            !settings.color.get().hdr_active,
            "settings are not the native transport authority"
        );
        let commits_before = commits(&f.device);
        let connector = &commits_before.last().unwrap().0;
        assert_eq!(
            prop(connector, CONNECTOR, 302),
            Some(if active { 17 } else { 3 })
        );
        assert_eq!(
            prop(connector, CONNECTOR, 303),
            Some(if active { 10 } else { 8 })
        );
        let before = f.runtime.inspect(|d| d.statistics()).unwrap();
        let snapshot = f
            .runtime
            .capture_transition(&mut |r| {
                assert!(r.state().capturing);
                assert_eq!(
                    r.state().color_managed(),
                    active,
                    "live driver controls managed resolve"
                );
                assert_eq!(r.state().output_context().color_mode, OutputColorMode::Sdr);
                r.clear(Color {
                    r: 0.,
                    g: 1.,
                    b: 0.,
                    a: 1.,
                });
            })
            .unwrap()
            .unwrap();
        assert_eq!(snapshot.size(), SIZE);
        // Read actual returned texture through ordinary GLES SDR path.
        let mut r = renderer.borrow_mut();
        r.set_output_context(OutputRenderContext {
            logical_viewport: Rect::from(SIZE),
            native_target_size: SIZE,
            ..Default::default()
        });
        assert!(r.begin_frame(target().0));
        let image = r.capture_frame(|r| r.draw_texture(snapshot.as_ref(), Rect::from(SIZE), 1.));
        let pixel = image.pixel(SIZE.width / 2, SIZE.height / 2);
        assert_eq!(pixel >> 24, 255);
        assert!(
            ((pixel >> 16) & 255) <= 1 && ((pixel >> 8) & 255) >= 254 && (pixel & 255) <= 1,
            "actual resolved color was {pixel:#010x}"
        );
        r.cancel_frame();
        drop(r);
        let after = f.runtime.inspect(|d| d.statistics()).unwrap();
        assert_eq!(after.renders, before.renders);
        assert_eq!(after.kms_commits, before.kms_commits);
        assert_eq!(after.unique_completions, before.unique_completions);
        assert_eq!(commits(&f.device).len(), commits_before.len());
        eprintln!("actual EGL transition pixels correct with driver HDR active={active}");
    }
}

#[test]
fn scene_host_fullscreen_direct_scanout_does_not_acquire_egl_target() {
    use lawn_compositor::{
        backend::drm::{
            composited_buffer::CompositedBuffer,
            scene_output_host::{
                CompositedTarget, SceneDrawCallbacks, SceneDrawSettings, SceneOutputDrawHost,
            },
            submitted_frame::CompositedFrameStorage,
        },
        compositor::{
            fence_watch::SurfaceDispatcher,
            output::{Output, OutputView},
            shm_pool::ShmPool,
        },
        display::output_frame_binding::{FrameTokens, OutputFrameBinding},
        render::{
            egl_context::EglContext, egl_render_target::EglRenderTarget, egl_renderer::EglRenderer,
            texture::PixelFormat,
        },
        scene::{overlay_candidate::propose_overlays, scene::Scene, surface_node::SurfaceNode},
    };
    use lawn_toolkit::base::geometry::{Point, Rect};
    use std::io::Write;
    struct Storage;
    impl CompositedFrameStorage for Storage {}
    struct CountingTarget {
        target: Rc<RefCell<EglRenderTarget>>,
        begins: Rc<Cell<usize>>,
        finishes: Rc<Cell<usize>>,
    }
    impl CompositedTarget for CountingTarget {
        fn capture_transition(
            &mut self,
            renderer: &mut EglRenderer,
            context: lawn_compositor::render::output_render_context::OutputRenderContext,
            paint: &mut dyn FnMut(&mut EglRenderer),
        ) -> Option<Box<dyn lawn_compositor::render::texture::Texture>> {
            renderer
                .capture_transition_texture(self.target.clone(), context, paint)
                .map(|texture| texture as Box<dyn lawn_compositor::render::texture::Texture>)
        }
        fn begin(&mut self, r: &mut EglRenderer) -> bool {
            self.begins.set(self.begins.get() + 1);
            r.begin_frame(self.target.clone())
        }
        fn finish(&mut self, r: &mut EglRenderer) -> (bool, Option<CompositedBuffer>) {
            let ok = r.end_frame(&self.target);
            if ok {
                self.finishes.set(self.finishes.get() + 1);
            }
            (
                ok,
                ok.then(|| CompositedBuffer {
                    primary: composed(55),
                    storage: Box::new(Storage),
                }),
            )
        }
    }

    // Real software EGL target for ordinary composition. Plane TEST_ONLY and
    // submission use the same recording atomic device as the native fixtures.
    let main = MainLoop::new().unwrap();
    let scene = Rc::new(Scene::default());
    scene.set_size(SIZE);
    let tree = SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let model = Output {
        name: "direct-test".into(),
        display_id: "direct-test".into(),
        pixel_size: SIZE,
        ..Default::default()
    };
    let (under, hidden, id) = tree
        .mutate(|tree| {
            tree.set_output_views(vec![OutputView {
                id: model.display_id.clone(),
                wayland_name: model.name.clone(),
                scale: model.scale,
                bounds: model.logical_bounds(),
            }]);
            let under = tree.create_surface();
            let hidden = tree.create_surface();
            tree.set_hidden(hidden, true);
            let fullscreen = tree.create_surface();
            // New un-managed surfaces get staggered source positions.
            tree.set_surface_position(fullscreen, Point::default());
            (under, hidden, fullscreen)
        })
        .unwrap();
    let egl = EglContext::create_surfaceless(8).unwrap();
    let renderer = Rc::new(RefCell::new(EglRenderer::new(egl.clone())));
    let target = Rc::new(RefCell::new(
        EglRenderTarget::create_pbuffer(&egl, SIZE).unwrap(),
    ));
    let begins = Rc::new(Cell::new(0));
    let finishes = Rc::new(Cell::new(0));
    let slot = Rc::new(RefCell::new(None));
    let (f, binding) = NativeRuntimeFixture::new_with(main, config(0), |driver, loop_| {
        let host = SceneOutputDrawHost::new(
            renderer,
            CountingTarget {
                target,
                begins: begins.clone(),
                finishes: finishes.clone(),
            },
            scene.clone(),
            slot.clone(),
            Rc::new(SceneDrawSettings::default()),
            SceneDrawCallbacks {
                scanout_planner: Some(Rc::new({
                    let scene = scene.clone();
                    move |size, max, _| propose_overlays(scene.root(), size, max, 1.)
                })),
                ..Default::default()
            },
        );
        let runtime = DrmOutputRuntime::new(driver, host, loop_);
        let binding = OutputFrameBinding::new(
            tree.clone(),
            &runtime,
            model,
            Rc::new(FrameTokens::default()),
            false,
        )
        .unwrap();
        slot.replace(Some(binding.clone()));
        (runtime, binding)
    });
    assert!(f.runtime.enable().unwrap());
    f.flip(1, 1);
    assert_eq!(begins.get(), 1);
    assert_eq!(f.runtime.inspect(|d| d.statistics().renders).unwrap(), 1);
    // Internal desk snapshot uses this established native host's actual
    // EGL target only as a geometry anchor. No swap, token or callback.
    let before = f.runtime.inspect(|d| d.statistics()).unwrap();
    let texture = f
        .runtime
        .capture_transition(&mut |r| {
            assert!(r.state().capturing);
            r.clear(lawn_compositor::render::renderer::Color {
                r: 0.,
                g: 1.,
                b: 0.,
                a: 1.,
            });
        })
        .unwrap()
        .unwrap();
    assert_eq!(texture.size(), SIZE);
    let after = f.runtime.inspect(|d| d.statistics()).unwrap();
    assert_eq!(after.renders, before.renders);
    assert_eq!(after.kms_commits, before.kms_commits);
    assert_eq!(after.unique_completions, before.unique_completions);
    assert_eq!(begins.get(), 1);
    drop(texture);
    // The client buffer is committed before any EGL upload. Direct scanout
    // must use the committed plane, not consume a composited EGL swap first.
    let client = buffer(XRGB, 0, 1);
    let feedback = Rc::new(RefCell::new(Vec::new()));
    tree.mutate(|tree| {
        let surface = tree.surface_mut(id).unwrap();
        surface.attach(Some(&client), Point::default());
        // TextureDevice's synthetic Texture uses the conservative RGBA
        // default even for XRGB DMA-BUF attributes. Supply the client
        // opaque-region commitment required for fullscreen promotion.
        surface.set_opaque_region(&lawn_toolkit::base::region::Region::from(Rect::from(SIZE)));
        surface.request_presentation_callback({
            let feedback = feedback.clone();
            move |result| feedback.borrow_mut().push(result.clone())
        });
        tree.commit(id);
    })
    .unwrap();
    assert!(
        propose_overlays(scene.root(), SIZE, 0, 1.).has_direct_scanout(),
        "the committed fullscreen surface must be eligible before EGL upload"
    );
    f.drive_to_commit(2);
    assert_eq!(begins.get(), 1);
    let stats = f.runtime.inspect(|d| d.statistics()).unwrap();
    assert_eq!(stats.renders, 1);
    assert_eq!(stats.direct_scanout_frames, 1);
    assert_eq!(stats.kms_commits, 2);
    assert_eq!(stats.normal_commits, 1);
    assert!(
        f.runtime
            .inspect(|d| d.frames().retained_planes().unwrap()[0].is_direct_scanout())
            .unwrap()
    );
    f.flip(2, 2);
    assert_eq!(feedback.borrow().len(), 1);
    assert!(feedback.borrow()[0].valid());
    assert_ne!(
        feedback.borrow()[0].flags & PresentationResult::ZERO_COPY,
        0
    );
    assert!(!binding.begin_frame(&scene, monotonic_now(), false, false));

    // Independently committed, covered SHM still has a real source upload
    // and wl_buffer release claim. The source prepares it even on a frame
    // whose fullscreen hardware primary stays direct. A genuinely hidden
    // mapped copy may remain deferred, including on later pure scanout.
    let make_shm = || -> Rc<dyn SurfaceBuffer> {
        let mut file = std::fs::File::from(
            rustix::fs::memfd_create("direct-copy-debt", rustix::fs::MemfdFlags::CLOEXEC).unwrap(),
        );
        let pixels = [0, 0, 255, 255].repeat(8 * 8);
        file.write_all(&pixels).unwrap();
        let pool = ShmPool::create(file.into(), pixels.len() as i32).unwrap();
        Rc::new(
            pool.create_buffer(Size::new(8, 8), 0, 32, PixelFormat::Bgra8888)
                .unwrap(),
        )
    };
    let visible_copy = make_shm();
    let hidden_copy = make_shm();
    tree.mutate(|tree| {
        for (surface, buffer) in [(under, &visible_copy), (hidden, &hidden_copy)] {
            let s = tree.surface_mut(surface).unwrap();
            s.attach(Some(buffer), Point::default());
            s.damage_buffer(Rect::new(0, 0, 8, 8));
            tree.commit(surface);
        }
        assert!(tree.effectively_visible(under));
        assert!(tree.can_defer_texture_upload(hidden));
        tree.surface_mut(id)
            .unwrap()
            .request_presentation_callback(|_| {});
        tree.commit(id);
    })
    .unwrap();
    assert!(!visible_copy.buffer().is_released());
    assert!(!hidden_copy.buffer().is_released());
    assert!(propose_overlays(scene.root(), SIZE, 0, 1.).has_direct_scanout());
    f.drive_to_commit(3);
    assert_eq!(
        begins.get(),
        2,
        "required source copy prepares the existing target"
    );
    assert_eq!(
        finishes.get(),
        1,
        "late direct validation cancels without a swap"
    );
    assert!(visible_copy.buffer().is_released());
    assert!(!hidden_copy.buffer().is_released());
    assert!(tree.read(|tree| {
        tree.surface_node(under)
            .unwrap()
            .with(|n| n.behavior::<SurfaceNode>().unwrap().texture().is_some())
            .unwrap()
    }));
    assert_eq!(
        f.runtime
            .inspect(|d| d.statistics().direct_scanout_frames)
            .unwrap(),
        2
    );
    f.flip(3, 3);
    tree.mutate(|tree| {
        tree.surface_mut(id)
            .unwrap()
            .request_presentation_callback(|_| {});
        tree.commit(id);
    })
    .unwrap();
    f.drive_to_commit(4);
    assert_eq!(
        begins.get(),
        2,
        "hidden copied debt alone must not acquire EGL"
    );
    assert_eq!(finishes.get(), 1);
    assert!(!hidden_copy.buffer().is_released());
    assert_eq!(
        f.runtime
            .inspect(|d| d.statistics().direct_scanout_frames)
            .unwrap(),
        3
    );
    f.flip(4, 4);

    // Leaving direct scanout cannot reuse the older EGL contents as if they
    // had just been displayed. The first composed frame reacquires target.
    tree.mutate(|tree| {
        tree.surface_mut(id).unwrap().attach(None, Point::default());
        tree.commit(id);
    })
    .unwrap();
    f.drive_to_commit(5);
    assert_eq!(begins.get(), 3);
    assert_eq!(finishes.get(), 2);
    assert_eq!(f.runtime.inspect(|d| d.statistics().renders).unwrap(), 3);
    f.flip(5, 5);
}

/// An actual Vulkan local target and the shared native FramePlan/Scene host,
/// using the existing *recording* KMS device/event source. This fixture never
/// constructs NativeInterop, exports or imports a DMA-BUF, manufactures a
/// SYNC_FD, allocates a native pool, or claims real KMS scanout. Its purpose is
/// to prove the backend-neutral frame/presentation and storage owner wiring.
#[cfg(feature = "vulkan")]
#[test]
#[ignore = "requires an actual Vulkan ICD; KMS side is deliberately a recording mock"]
fn actual_vulkan_shared_native_scene_host_with_mock_kms_present_ledger() {
    use lawn_compositor::{
        backend::drm::{
            composited_buffer::CompositedBuffer,
            scene_output_host::{
                CompositedTarget, DrawCompletion, FrameFinish, PreparedCompositedTarget,
                SceneDrawCallbacks, SceneDrawSettings,
            },
            submitted_frame::CompositedFrameStorage,
        },
        compositor::{
            fence_watch::SurfaceDispatcher,
            output::{Output, OutputView},
            shm_pool::ShmPool,
        },
        display::{
            display_manager::DisplayManager,
            native_scene_output::{SceneOutputBinding, SceneOutputContext},
            output_frame_binding::FrameTokens,
        },
        render::{
            texture::PixelFormat, vulkan_device::VulkanDevice, vulkan_image::VulkanTarget,
            vulkan_renderer::VulkanRenderer,
        },
        scene::scene::Scene,
    };
    use lawn_toolkit::base::geometry::Point;
    use std::{io::Write, rc::Weak};

    struct Completed {
        mock_fb: u32,
        pixel: u32,
        target: Weak<VulkanTarget>,
    }
    // Retain each exact actual local GPU image in a mock display storage
    // owner. The mock FB number is intentionally not a DRM registration.
    struct MockDisplayStorage {
        mock_fb: u32,
        _gpu_target: Rc<VulkanTarget>,
        dropped: Rc<RefCell<Vec<u32>>>,
    }
    impl CompositedFrameStorage for MockDisplayStorage {}
    impl Drop for MockDisplayStorage {
        fn drop(&mut self) {
            self.dropped.borrow_mut().push(self.mock_fb);
        }
    }
    struct LocalVulkanMockTarget {
        device: Rc<VulkanDevice>,
        recording: Option<Rc<VulkanTarget>>,
        completed: Rc<RefCell<Vec<Completed>>>,
        dropped: Rc<RefCell<Vec<u32>>>,
    }
    impl LocalVulkanMockTarget {
        fn complete(&mut self, renderer: &mut VulkanRenderer) -> FrameFinish {
            let target = self.recording.take().expect("real local recording target");
            // Actual GPU submission, exact Vk fence wait and host readback.
            // A mere submission/failed fence cannot enter the mock KMS ledger.
            let bitmap = renderer
                .finish_frame_readback()
                .expect("actual Vulkan GPU completion");
            assert!(!renderer.in_frame());
            assert!(!renderer.frame_failed());
            assert!(
                !target.busy(),
                "issuing Vulkan GPU work has actually completed"
            );
            let mock_fb = 55 + u32::try_from(self.completed.borrow().len()).unwrap();
            self.completed.borrow_mut().push(Completed {
                mock_fb,
                pixel: bitmap.pixel(6, 5),
                target: Rc::downgrade(&target),
            });
            FrameFinish {
                swapped: true,
                buffer: Some(CompositedBuffer {
                    primary: composed(mock_fb),
                    storage: Box::new(MockDisplayStorage {
                        mock_fb,
                        _gpu_target: target,
                        dropped: self.dropped.clone(),
                    }),
                }),
                completion: DrawCompletion {
                    drawn_at: Some(monotonic_now()),
                    // No invented native fence: local GPU work is already proved.
                    ..Default::default()
                },
            }
        }
    }
    impl CompositedTarget<VulkanRenderer> for LocalVulkanMockTarget {
        fn begin(&mut self, renderer: &mut VulkanRenderer) -> bool {
            assert!(Rc::ptr_eq(renderer.device(), &self.device));
            self.recording.take(); // previous canceled local recording, if any
            let target = VulkanTarget::new(&self.device, SIZE).expect("actual Vk target");
            assert!(renderer.begin_frame(target.clone()));
            self.recording = Some(target);
            true
        }
        fn finish(&mut self, renderer: &mut VulkanRenderer) -> (bool, Option<CompositedBuffer>) {
            let result = self.complete(renderer);
            (result.swapped, result.buffer)
        }
        fn finish_with_completion(&mut self, renderer: &mut VulkanRenderer) -> FrameFinish {
            self.complete(renderer)
        }
    }
    fn shm_color(bgra: [u8; 4]) -> Rc<dyn SurfaceBuffer> {
        let mut file = std::fs::File::from(
            rustix::fs::memfd_create("lawn-vk-mock-kms-shm", rustix::fs::MemfdFlags::CLOEXEC)
                .unwrap(),
        );
        let pixels = bgra.repeat(8 * 8);
        file.write_all(&pixels).unwrap();
        let pool = ShmPool::create(file.into(), pixels.len() as i32).unwrap();
        Rc::new(
            pool.create_buffer(Size::new(8, 8), 0, 32, PixelFormat::Bgra8888)
                .unwrap(),
        )
    }

    let main = MainLoop::new().unwrap();
    let scene = Rc::new(Scene::default());
    scene.set_size(SIZE);
    let compositor =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let model = Output {
        name: "real-vulkan-mock-kms".into(),
        display_id: "real-vulkan-mock-kms".into(),
        pixel_size: SIZE,
        ..Default::default()
    };
    let id = compositor
        .mutate(|tree| {
            tree.set_output_views(vec![OutputView {
                id: model.display_id.clone(),
                wayland_name: model.name.clone(),
                scale: model.scale,
                bounds: model.logical_bounds(),
            }]);
            let id = tree.create_surface();
            tree.set_surface_position(id, Point::new(6, 5));
            id
        })
        .unwrap();
    let done = Rc::new(Cell::new(0));
    let feedback = Rc::new(RefCell::new(Vec::new()));
    let commit_color = |buffer: &Rc<dyn SurfaceBuffer>| {
        compositor
            .mutate(|tree| {
                let surface = tree.surface_mut(id).unwrap();
                surface.attach(Some(buffer), Point::default());
                // A same-sized new SHM attachment does not imply full damage.
                // This real producer changed every pixel: request it explicitly.
                surface.damage_buffer(Rect::from(Size::new(8, 8)));
                let done = done.clone();
                surface.request_frame_callback(move |time| {
                    if time.is_some() {
                        done.set(done.get() + 1);
                    }
                });
                let feedback = feedback.clone();
                surface.request_presentation_callback(move |result| {
                    feedback.borrow_mut().push(result.valid());
                });
                tree.commit(id);
                assert!(!tree.surface(id).unwrap().current_commit_damage().is_empty());
            })
            .unwrap();
    };
    let red = shm_color([0, 0, 255, 255]);
    let green = shm_color([0, 255, 0, 255]);
    let blue = shm_color([255, 0, 0, 255]);
    commit_color(&red);
    let device = VulkanDevice::open_offscreen().expect("actual Vulkan software device");
    let renderer = Rc::new(RefCell::new(VulkanRenderer::new(device.clone()).unwrap()));
    let completed = Rc::new(RefCell::new(Vec::<Completed>::new()));
    let dropped = Rc::new(RefCell::new(Vec::<u32>::new()));
    let target = || LocalVulkanMockTarget {
        device: device.clone(),
        recording: None,
        completed: completed.clone(),
        dropped: dropped.clone(),
    };
    // Same VkDevice + same Rust renderer type is not the same renderer owner.
    let other_owner = Rc::new(RefCell::new(VulkanRenderer::new(device.clone()).unwrap()));
    let wrong_owner = PreparedCompositedTarget::typed(&other_owner, Box::new(target()));
    assert!(wrong_owner.belongs_to(&other_owner));
    assert!(!wrong_owner.belongs_to(&renderer));
    drop(wrong_owner);
    drop(other_owner);
    let (f, _bound) =
        NativeRuntimeFixture::new_with(main, no_color_config(), |mut driver, event_loop| {
            // Match the native Vulkan prepared-head policy before the typed
            // scene/frame binding. Software Vulkan does not prove KMS readers.
            driver = driver.without_plane_promotion();
            let bound = SceneOutputBinding::new(
                driver,
                target(),
                &SceneOutputContext {
                    renderer: renderer.clone(),
                    scene: scene.clone(),
                    manager: Rc::new(DisplayManager::default()),
                    compositor: compositor.clone(),
                    tokens: Rc::new(FrameTokens::default()),
                    event_loop,
                },
                model,
                Rc::new(SceneDrawSettings::default()),
                SceneDrawCallbacks::default(),
                false,
            )
            .expect("shared typed native scene/frame binding");
            bound
                .runtime
                .update(|d| d.set_direct_scanout(true))
                .unwrap();
            assert!(
                !bound
                    .runtime
                    .inspect(|d| d.plane_promotion_enabled())
                    .unwrap(),
                "typed Vulkan output binding/topology cannot grant disabled backend promotion"
            );
            (bound.runtime.clone(), bound)
        });
    assert!(completed.borrow().is_empty());
    assert!(f.runtime.enable().unwrap());
    assert_eq!(completed.borrow().len(), 1);
    assert_eq!(completed.borrow()[0].pixel, 0xffff0000);
    assert_eq!(commits(&f.device).len(), 1);
    assert_eq!(prop(&commits(&f.device)[0].0, PRIMARY, 1), Some(55));
    assert!(completed.borrow()[0].target.upgrade().is_some());
    assert!(dropped.borrow().is_empty());
    // Original wl_surface frame callback is a scheduling hint, not display
    // proof. wp_presentation must remain pending until the matching flip.
    assert_eq!(done.get(), 1);
    assert!(feedback.borrow().is_empty());
    let first_token = f
        .runtime
        .inspect(|d| d.token_for_frame(1))
        .unwrap()
        .unwrap();
    f.flip(1, 1);
    assert_eq!(*feedback.borrow(), [true]);
    assert!(
        completed.borrow()[0].target.upgrade().is_some(),
        "mock display still owns frame one"
    );

    commit_color(&green);
    f.runtime.schedule_frame(Reason::Scene, false);
    f.drive_to_commit(2);
    assert_eq!(completed.borrow().len(), 2);
    assert_eq!(completed.borrow()[1].pixel, 0xff00ff00);
    assert_eq!(completed.borrow()[1].mock_fb, 56);
    assert_eq!(prop(&commits(&f.device)[1].0, PRIMARY, 1), Some(56));
    assert!(completed.borrow()[0].target.upgrade().is_some());
    assert!(completed.borrow()[1].target.upgrade().is_some());
    assert_eq!(*feedback.borrow(), [true]);
    // A duplicate stale source cookie must not publish frame two or free frame one.
    f.raw_flip(first_token, 99);
    assert_eq!(*feedback.borrow(), [true]);
    assert!(completed.borrow()[0].target.upgrade().is_some());
    assert!(
        f.runtime
            .inspect(|d| d.token_for_frame(2))
            .unwrap()
            .is_some()
    );
    f.flip(2, 2);
    assert_eq!(*feedback.borrow(), [true, true]);
    assert_eq!(*dropped.borrow(), [55]);
    assert!(
        completed.borrow()[0].target.upgrade().is_none(),
        "retired only after matched replacement"
    );
    assert!(completed.borrow()[1].target.upgrade().is_some());

    // Third genuine GPU frame plus deliberately absent recording-KMS flip:
    // successful Vulkan readback must not promote an unknown KMS presentation.
    f.runtime
        .update(|d| d.set_flip_timeout(5 * MILLISECOND))
        .unwrap();
    commit_color(&blue);
    f.runtime.schedule_frame(Reason::Scene, false);
    f.drive_to_commit(3);
    assert_eq!(completed.borrow()[2].pixel, 0xff0000ff);
    assert_eq!(prop(&commits(&f.device)[2].0, PRIMARY, 1), Some(57));
    let timed_out = f
        .runtime
        .inspect(|d| d.token_for_frame(3))
        .unwrap()
        .unwrap();
    assert_eq!(*feedback.borrow(), [true, true]);
    for _ in 0..100 {
        if feedback.borrow().len() == 3 {
            break;
        }
        assert!(f.runtime.timeout_armed().is_some());
        std::thread::sleep(std::time::Duration::from_millis(1));
        f.main.event_loop().dispatch().unwrap();
    }
    assert_eq!(*feedback.borrow(), [true, true, false]);
    assert!(
        f.runtime
            .inspect(|d| d.token_for_frame(3))
            .unwrap()
            .is_none()
    );
    f.raw_flip(timed_out, 4);
    assert_eq!(*feedback.borrow(), [true, true, false]);
    assert!(
        !f.device
            .events()
            .iter()
            .any(|event| matches!(event, Event::Prime | Event::Add(_) | Event::GbmImport(..)))
    );
    eprintln!(
        "actual Vulkan local Scene/SHM pixels and mock KMS ledger/timeout retirement PASS; no real DMA_BUF/FB/SyncFD/KMS claimed"
    );
}

#[path = "fixtures/stage2_frame_plan.rs"]
mod stage2_frame_plan;

#[test]
fn lifecycle_bound_operation_survives_real_rebind_and_repeated_test() {
    use lawn_compositor::display::{
        callback_native_display_delegate::CallbackNativeDisplayDelegate,
        display_types::{ConfigurationResult, DisplayConfiguration, HardwareSnapshot},
        native_display_delegate::{ConfigureMode, NativeDisplayDelegate},
    };
    let f = bound_secure_head_fixture(false);
    let session = &f.session;
    session.set_sleeping(false);
    let first_authority = f.owner.configuration_authority();
    assert!(first_authority());
    let original_epoch = session.transition_epoch();
    let calls = Rc::new(RefCell::new(vec![]));
    let native = CallbackNativeDisplayDelegate::new(
        f.native.main.event_loop(),
        HardwareSnapshot::default(),
        Some(session),
        Some(Rc::new({
            let calls = calls.clone();
            let owner = f.owner.clone();
            move |_, mode, _| {
                assert!(owner.configuration_authority()());
                if calls.borrow().is_empty() {
                    owner.rebind_head_subscriptions();
                }
                calls.borrow_mut().push(mode);
                ConfigurationResult {
                    succeeded: true,
                    ..Default::default()
                }
            }
        })),
        None,
    );
    let op = native.begin_configuration();
    for mode in [
        ConfigureMode::TestOnly,
        ConfigureMode::TestOnly,
        ConfigureMode::Commit,
    ] {
        let done = Rc::new(Cell::new(false));
        native.configure(
            &DisplayConfiguration::default(),
            mode,
            op.clone(),
            Box::new({
                let done = done.clone();
                move |receipt| {
                    assert!(receipt.succeeded);
                    done.set(true);
                }
            }),
        );
        for _ in 0..8 {
            if done.get() {
                break;
            }
            f.native.main.event_loop().dispatch().unwrap();
        }
        assert!(done.get());
    }
    assert_eq!(
        calls.borrow().as_slice(),
        &[
            ConfigureMode::TestOnly,
            ConfigureMode::TestOnly,
            ConfigureMode::Commit
        ]
    );
    assert!(original_epoch < session.transition_epoch() && !first_authority());
}
