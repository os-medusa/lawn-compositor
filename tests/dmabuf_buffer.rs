// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Regression subsets from tests/dmabuf_test.cpp. Socket descriptors and a
// recording import device verify ownership only, not hardware GPU import.
use lawn_compositor::{
    compositor::{
        dmabuf_buffer::DmaBufBuffer,
        surface::{Surface, SurfaceBuffer, TextureUpdate},
    },
    render::{
        dmabuf::{DmaBufAttributes, DmaBufDevice, DmaBufFormats, DmaBufPlane, MAX_DMABUF_PLANES},
        dmabuf_color_formats::{has_named_rgb_samples, is_unconverted_sdr_scanout_format},
        sync_fence::SyncFence,
        texture::{PixelFormat, Texture, TextureMetadata},
    },
};
use lawn_toolkit::base::geometry::{Point, RectF, Size};
use smithay::backend::allocator::Fourcc;
use std::{
    cell::Cell,
    io::{ErrorKind, Read},
    os::unix::net::UnixStream,
    rc::Rc,
    time::Duration,
};

const MODIFIER: u64 = 0x0200_0000_0000_0123;
const UNKNOWN: u32 = 0xfedc_ba98;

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
struct Device {
    formats: DmaBufFormats,
    imports: usize,
    fail_imports: bool,
}
impl DmaBufDevice for Device {
    fn dma_buf_formats(&self) -> &DmaBufFormats {
        &self.formats
    }
    fn dma_buf_main_device(&self) -> libc::dev_t {
        0
    }
    fn import_dma_buf(&mut self, attrs: &DmaBufAttributes) -> Option<Box<dyn Texture>> {
        self.imports += 1;
        (!self.fail_imports).then(|| {
            Box::new(TestTexture(attrs.size(), TextureMetadata::default())) as Box<dyn Texture>
        })
    }
}

fn make_plane(offset: u32, stride: u32) -> (DmaBufPlane, UnixStream) {
    let (owned, peer) = UnixStream::pair().unwrap();
    peer.set_read_timeout(Some(Duration::from_millis(80)))
        .unwrap();
    (
        DmaBufPlane {
            fd: owned.into(),
            offset,
            stride,
        },
        peer,
    )
}

fn make_attributes(size: Size) -> (DmaBufAttributes, UnixStream) {
    let (plane, peer) = make_plane(0, size.width as u32 * 4);
    (
        DmaBufAttributes::new(size, Fourcc::Argb8888 as u32, MODIFIER, false, vec![plane]),
        peer,
    )
}

fn assert_open(peer: &mut UnixStream) {
    let error = peer.read(&mut [0]).unwrap_err();
    assert!(matches!(
        error.kind(),
        ErrorKind::WouldBlock | ErrorKind::TimedOut
    ));
}
fn assert_closed(peer: &mut UnixStream) {
    assert_eq!(peer.read(&mut [0]).unwrap(), 0);
}

#[test]
fn smithay_owns_known_plane_layout_and_modifier_without_duplicates() {
    let mut planes = Vec::new();
    let mut peers = Vec::new();
    for i in 0..MAX_DMABUF_PLANES {
        let (plane, peer) = make_plane(i as u32 * 128, 64 + i as u32);
        planes.push(plane);
        peers.push(peer);
    }
    let attrs = DmaBufAttributes::new(Size::new(8, 8), Fourcc::Nv12 as u32, MODIFIER, true, planes);
    let native = attrs.as_smithay().expect("actual Smithay storage");
    let weak = native.weak();
    assert_eq!(attrs.format(), Fourcc::Nv12 as u32);
    assert_eq!(attrs.size(), Size::new(8, 8));
    assert_eq!(attrs.modifier(), MODIFIER);
    assert!(attrs.y_inverted());
    assert_eq!(attrs.plane_count(), 4);
    let layout: Vec<_> = attrs.planes().map(|p| (p.offset, p.stride)).collect();
    assert_eq!(layout, vec![(0, 64), (128, 65), (256, 66), (384, 67)]);
    drop(attrs);
    assert!(weak.upgrade().is_none());
    for peer in &mut peers {
        assert_closed(peer);
    }
}

#[test]
fn unknown_driver_fourcc_preserves_original_raw_metadata_and_owned_fd() {
    let (plane, mut peer) = make_plane(16, 64);
    let attrs = DmaBufAttributes::new(Size::new(8, 8), UNKNOWN, MODIFIER, true, vec![plane]);
    assert!(attrs.as_smithay().is_none());
    assert_eq!(attrs.format(), UNKNOWN);
    assert_eq!(attrs.modifier(), MODIFIER);
    assert_eq!(attrs.size(), Size::new(8, 8));
    assert!(attrs.y_inverted());
    assert_eq!(
        attrs
            .planes()
            .map(|p| (p.offset, p.stride))
            .collect::<Vec<_>>(),
        vec![(16, 64)]
    );
    assert_open(&mut peer);
    drop(attrs);
    assert_closed(&mut peer);
}

#[test]
fn imported_texture_is_reused_and_no_cpu_pixel_access() {
    let mut device = Device::default();
    let (attrs, _peer) = make_attributes(Size::new(8, 8));
    let buffer = DmaBufBuffer::create(Some(&mut device), attrs).unwrap();
    assert_eq!(device.imports, 1);
    assert_eq!(
        buffer.with_pixel_access(&mut |_, _| panic!("no CPU access")),
        None
    );
    assert_eq!(buffer.stride(), 32);
    assert_eq!(buffer.format(), PixelFormat::Rgba8888);
    assert_eq!(buffer.texture().texture().size(), Size::new(8, 8));
    assert!(Rc::ptr_eq(&buffer.texture(), &buffer.texture()));
    assert_eq!(buffer.attributes().modifier(), MODIFIER);
    assert_eq!(buffer.attributes().plane_count(), 1);
    assert!(buffer.supports_explicit_sync());
    // The fixture is not a dma-buf. Its real export-sync-file ioctl fails;
    // original behavior skips only failed exports rather than inventing fences.
    assert!(buffer.implicit_fences().is_empty());
}

#[test]
fn release_waits_for_detach_and_scanout_completion() {
    let mut device = Device::default();
    let (attrs, _peer) = make_attributes(Size::new(8, 8));
    let buffer = DmaBufBuffer::create(Some(&mut device), attrs).unwrap();
    let releases = Rc::new(Cell::new(0));
    buffer.buffer().set_release_callback({
        let releases = releases.clone();
        move || releases.set(releases.get() + 1)
    });
    buffer.buffer().on_attach(false);
    assert!(!buffer.buffer().is_released());
    buffer.buffer().on_contents_consumed(SyncFence::default());
    assert_eq!(releases.get(), 0);
    buffer.on_scanout_acquired();
    buffer.buffer().on_detach(false);
    assert_eq!(releases.get(), 0);
    buffer.on_scanout_released(SyncFence::default());
    assert_eq!(releases.get(), 1);
    assert!(buffer.buffer().is_released());
}

#[test]
fn failed_import_or_no_device_drops_transferred_plane_fds() {
    let mut device = Device {
        fail_imports: true,
        ..Default::default()
    };
    let (attrs, mut peer) = make_attributes(Size::new(8, 8));
    assert_open(&mut peer);
    assert!(DmaBufBuffer::create(Some(&mut device), attrs).is_none());
    assert_eq!(device.imports, 1);
    assert_closed(&mut peer);
    let (attrs, mut peer) = make_attributes(Size::new(8, 8));
    assert!(DmaBufBuffer::create(None, attrs).is_none());
    assert_closed(&mut peer);
}

#[test]
fn imported_texture_handle_keeps_planes_until_last_texture_owner_drops() {
    let mut device = Device::default();
    let (attrs, mut peer) = make_attributes(Size::new(8, 8));
    let buffer = DmaBufBuffer::create(Some(&mut device), attrs).unwrap();
    let imported = buffer.texture();
    drop(buffer);
    assert_open(&mut peer);
    assert_eq!(imported.texture().size(), Size::new(8, 8));
    drop(imported);
    assert_closed(&mut peer);
}

#[test]
fn surface_viewport_only_commit_preserves_import_and_release_ownership() {
    let mut device = Device::default();
    let (attrs, _peer) = make_attributes(Size::new(32, 16));
    let buffer = Rc::new(DmaBufBuffer::create(Some(&mut device), attrs).unwrap());
    let texture = buffer.texture();
    let dyn_buffer: Rc<dyn SurfaceBuffer> = buffer.clone();
    let releases = Rc::new(Cell::new(0));
    buffer.buffer().set_release_callback({
        let releases = releases.clone();
        move || releases.set(releases.get() + 1)
    });
    let mut surface = Surface::default();
    surface.attach(Some(&dyn_buffer), Point::default());
    surface.commit();
    let TextureUpdate::Upload(upload) = surface.begin_texture_update() else {
        panic!("expected imported buffer");
    };
    assert!(Rc::ptr_eq(
        &upload.buffer().imported_texture().unwrap(),
        &texture
    ));
    assert_eq!(
        upload.buffer().scanout_attributes().unwrap().modifier(),
        MODIFIER
    );
    drop(upload);
    surface.set_crop(Some(RectF::new(4.0, 2.0, 16.0, 8.0)));
    surface.set_viewport(Some(Size::new(32, 16)));
    surface.commit();
    assert!(matches!(
        surface.begin_texture_update(),
        TextureUpdate::Unchanged
    ));
    assert!(Rc::ptr_eq(
        &surface.buffer().unwrap().imported_texture().unwrap(),
        &texture
    ));
    assert_eq!(device.imports, 1);
    assert_eq!(releases.get(), 0);
    surface.attach(None, Point::default());
    surface.commit();
    assert_eq!(releases.get(), 1);
}

#[test]
fn original_rgb_and_direct_scanout_format_policy() {
    for format in [
        Fourcc::Argb8888,
        Fourcc::Xrgb8888,
        Fourcc::Abgr8888,
        Fourcc::Xbgr8888,
    ] {
        assert!(has_named_rgb_samples(format as u32));
        assert!(is_unconverted_sdr_scanout_format(format as u32));
    }
    for format in [
        Fourcc::Rgb565,
        Fourcc::Rgb888,
        Fourcc::Argb2101010,
        Fourcc::Xrgb16161616f,
    ] {
        assert!(has_named_rgb_samples(format as u32));
        assert!(!is_unconverted_sdr_scanout_format(format as u32));
    }
    for layout in [*b"XR48", *b"AR48", *b"XB48", *b"AB48"] {
        let format = u32::from_le_bytes(layout);
        assert!(has_named_rgb_samples(format));
        assert!(!is_unconverted_sdr_scanout_format(format));
    }
    for format in [Fourcc::Nv12 as u32, Fourcc::Yuyv as u32, UNKNOWN] {
        assert!(!has_named_rgb_samples(format));
        assert!(!is_unconverted_sdr_scanout_format(format));
    }
}

#[test]
fn actual_scene_node_retains_smithay_imported_texture_storage() {
    use lawn_compositor::scene::surface_node::{SurfaceNode, SurfaceTexture};
    let mut device = Device::default();
    let (attrs, mut peer) = make_attributes(Size::new(8, 8));
    let buffer = DmaBufBuffer::create(Some(&mut device), attrs).unwrap();
    assert!(buffer.attributes().as_smithay().is_some());
    let scene_node = SurfaceNode::create("DMA-BUF");
    SurfaceNode::set_texture(
        &scene_node,
        Some(SurfaceTexture::Imported(buffer.texture())),
    );
    drop(buffer);
    assert_open(&mut peer);
    SurfaceNode::set_texture(&scene_node, None);
    assert_closed(&mut peer);
}

#[test]
fn actual_hierarchy_installs_imported_texture_without_cpu_upload() {
    use lawn_compositor::{
        compositor::sub_surface::SurfaceHierarchy,
        render::renderer::TextureUploader,
        scene::{scene::Scene, surface_node::SurfaceNode},
    };
    use lawn_toolkit::base::region::Region;
    struct RejectCpu;
    #[allow(unsafe_code)]
    impl TextureUploader for RejectCpu {
        unsafe fn create_texture(
            &mut self,
            _: Size,
            _: *const u8,
            _: usize,
            _: i32,
            _: PixelFormat,
        ) -> Option<Box<dyn Texture>> {
            panic!("DMA-BUF must not use CPU upload")
        }
        unsafe fn update_texture(
            &mut self,
            _: &dyn Texture,
            _: *const u8,
            _: usize,
            _: i32,
            _: PixelFormat,
            _: &Region,
        ) -> bool {
            panic!("DMA-BUF must not use CPU upload")
        }
    }
    let scene = Scene::default();
    let mut hierarchy = SurfaceHierarchy::with_surface_container(scene.root());
    let id = hierarchy.create_surface();
    let mut device = Device::default();
    let (attrs, mut peer) = make_attributes(Size::new(32, 16));
    let buffer = Rc::new(DmaBufBuffer::create(Some(&mut device), attrs).unwrap());
    let imported = buffer.texture();
    let dyn_buffer: Rc<dyn SurfaceBuffer> = buffer.clone();
    hierarchy
        .surface_mut(id)
        .unwrap()
        .attach(Some(&dyn_buffer), Point::default());
    hierarchy.commit(id);
    hierarchy.set_hidden(id, true);
    assert!(!hierarchy.can_defer_texture_upload(id));
    assert!(hierarchy.update_surface_texture(id, &mut RejectCpu));
    hierarchy.set_hidden(id, false);
    let node = hierarchy.surface_node(id).unwrap();
    let behavior = node
        .with(|node| node.behavior::<SurfaceNode>().unwrap())
        .unwrap();
    assert!(Rc::ptr_eq(&behavior.scanout_buffer().unwrap(), &dyn_buffer));
    assert!(std::ptr::eq(
        behavior.texture().unwrap().texture(),
        imported.texture()
    ));
    hierarchy
        .surface_mut(id)
        .unwrap()
        .set_crop(Some(RectF::new(4., 2., 16., 8.)));
    hierarchy
        .surface_mut(id)
        .unwrap()
        .set_viewport(Some(Size::new(32, 16)));
    hierarchy.commit(id);
    assert!(!hierarchy.update_surface_texture(id, &mut RejectCpu));
    assert_eq!(device.imports, 1);
    assert!(!buffer.buffer().is_released());
    hierarchy
        .surface_mut(id)
        .unwrap()
        .attach(None, Point::default());
    hierarchy.commit(id);
    assert!(buffer.buffer().is_released());
    assert!(!hierarchy.update_surface_texture(id, &mut RejectCpu));
    assert!(behavior.texture().is_none());
    assert!(behavior.scanout_buffer().is_none());
    drop(dyn_buffer);
    drop(buffer);
    drop(imported);
    assert_closed(&mut peer);
}
