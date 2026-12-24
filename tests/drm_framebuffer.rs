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
        drm_device_api::{FramebufferParams, NativePrimeDevice, PrimeFramebufferDevice},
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
}
#[derive(Default)]
struct FakeDevice {
    handles: RefCell<VecDeque<Option<u32>>>,
    framebuffers: Cell<u32>,
    fail_add: Cell<bool>,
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
