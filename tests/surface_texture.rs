// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
// Original surface texture upload regression contracts; actual memfd bytes
// and scoped SIGBUS guard with a recording upload fixture, not a GPU renderer.
use lawn_compositor::{
    compositor::{
        shm_pool::ShmPool,
        sub_surface::{SurfaceHierarchy, SurfaceId},
        surface::SurfaceBuffer,
    },
    render::{
        renderer::TextureUploader,
        texture::{PixelFormat, Texture, TextureMetadata},
    },
    scene::{scene::Scene, surface_node::SurfaceNode},
};
use lawn_toolkit::base::{
    geometry::{Point, Rect, Size},
    region::Region,
};
use std::{cell::Cell, fs::File, os::unix::fs::FileExt, rc::Rc};

#[allow(unsafe_code)]
fn buffer(size: Size, byte: u8) -> (Rc<dyn SurfaceBuffer>, File) {
    use std::os::fd::FromRawFd;
    let fd = unsafe { libc::memfd_create(c"surface-texture-test".as_ptr(), libc::MFD_CLOEXEC) };
    assert!(fd >= 0);
    let file = unsafe { File::from_raw_fd(fd) };
    let stride = size.width * 4;
    let bytes = stride * size.height;
    file.set_len(bytes as u64).unwrap();
    file.write_all_at(&vec![byte; bytes as usize], 0).unwrap();
    let pool = ShmPool::create(file.try_clone().unwrap().into(), bytes).unwrap();
    (
        Rc::new(
            pool.create_buffer(size, 0, stride, PixelFormat::Bgra8888)
                .unwrap(),
        ),
        file,
    )
}
struct TestTexture {
    size: Size,
    format: PixelFormat,
    metadata: TextureMetadata,
}
impl Texture for TestTexture {
    fn metadata(&self) -> &TextureMetadata {
        &self.metadata
    }
    fn size(&self) -> Size {
        self.size
    }
    fn format(&self) -> PixelFormat {
        self.format
    }
}
#[derive(Default)]
struct UploadRecorder {
    creates: Vec<(Size, i32, PixelFormat, u8, usize)>,
    updates: Vec<(Region, u8)>,
    fail_create: bool,
    fail_update: bool,
}
#[allow(unsafe_code)]
impl TextureUploader for UploadRecorder {
    unsafe fn create_texture(
        &mut self,
        size: Size,
        pixels: *const u8,
        len: usize,
        stride: i32,
        format: PixelFormat,
    ) -> Option<Box<dyn Texture>> {
        assert!(len > 0);
        // SAFETY: the sealed native upload path holds the memfd guard; test
        // reads only one byte and never retains the pointer.
        let byte = unsafe { pixels.read_volatile() };
        self.creates.push((size, stride, format, byte, len));
        (!self.fail_create).then(|| {
            Box::new(TestTexture {
                size,
                format,
                metadata: TextureMetadata::default(),
            }) as Box<dyn Texture>
        })
    }
    unsafe fn update_texture(
        &mut self,
        _: &dyn Texture,
        pixels: *const u8,
        len: usize,
        _: i32,
        _: PixelFormat,
        damage: &Region,
    ) -> bool {
        assert!(len > 0);
        let byte = unsafe { pixels.read_volatile() };
        self.updates.push((damage.clone(), byte));
        !self.fail_update
    }
}
fn attach(tree: &mut SurfaceHierarchy, id: SurfaceId, b: &Rc<dyn SurfaceBuffer>) {
    tree.surface_mut(id)
        .unwrap()
        .attach(Some(b), Point::default());
    tree.commit(id);
}
fn surface_node(tree: &SurfaceHierarchy, id: SurfaceId) -> Rc<SurfaceNode> {
    tree.surface_node(id)
        .unwrap()
        .with(|node| node.behavior::<SurfaceNode>().unwrap())
        .unwrap()
}

#[test]
fn native_shm_bytes_create_then_partial_update_and_release() {
    let scene = Scene::default();
    let mut tree = SurfaceHierarchy::with_surface_container(scene.root());
    let id = tree.create_surface();
    let (first, _) = buffer(Size::new(16, 16), 0x42);
    let released = Rc::new(Cell::new(0));
    first.buffer().set_release_callback({
        let released = released.clone();
        move || released.set(released.get() + 1)
    });
    let mut renderer = UploadRecorder::default();
    attach(&mut tree, id, &first);
    assert!(!first.buffer().is_released());
    assert!(tree.update_surface_texture(id, &mut renderer));
    assert_eq!(
        renderer.creates,
        [(Size::new(16, 16), 64, PixelFormat::Bgra8888, 0x42, 1024)]
    );
    assert_eq!(released.get(), 1);
    let existing = surface_node(&tree, id).texture().unwrap();
    assert_eq!(existing.texture().metadata().label.get(), Some("surface"));
    assert!(!tree.update_surface_texture(id, &mut renderer));
    let (second, _) = buffer(Size::new(16, 16), 0x77);
    let damage = Rect::new(2, 3, 4, 5);
    let s = tree.surface_mut(id).unwrap();
    s.attach(Some(&second), Point::default());
    s.damage_buffer(damage);
    tree.commit(id);
    assert!(tree.update_surface_texture(id, &mut renderer));
    assert_eq!(renderer.creates.len(), 1);
    assert_eq!(renderer.updates, [(Region::from(damage), 0x77)]);
    let after = surface_node(&tree, id).texture().unwrap();
    assert!(std::ptr::eq(existing.texture(), after.texture()));
    assert!(second.buffer().is_released());
}

#[test]
fn creation_failure_releases_then_recovers_and_update_failure_recreates() {
    let scene = Scene::default();
    let mut tree = SurfaceHierarchy::with_surface_container(scene.root());
    let id = tree.create_surface();
    let (a, _) = buffer(Size::new(8, 8), 1);
    let mut renderer = UploadRecorder {
        fail_create: true,
        ..Default::default()
    };
    attach(&mut tree, id, &a);
    assert!(!tree.update_surface_texture(id, &mut renderer));
    assert!(a.buffer().is_released());
    assert!(surface_node(&tree, id).texture().is_none());
    renderer.fail_create = false;
    let (b, _) = buffer(Size::new(8, 8), 2);
    attach(&mut tree, id, &b);
    assert!(tree.update_surface_texture(id, &mut renderer));
    let old = surface_node(&tree, id).texture().unwrap();
    renderer.fail_update = true;
    let (c, _) = buffer(Size::new(8, 8), 3);
    attach(&mut tree, id, &c);
    assert!(tree.update_surface_texture(id, &mut renderer));
    let new = surface_node(&tree, id).texture().unwrap();
    assert!(!std::ptr::eq(old.texture(), new.texture()));
    assert_eq!(renderer.creates.len(), 3);
    assert_eq!(renderer.updates.len(), 1);
    assert!(c.buffer().is_released());
}

#[test]
fn hidden_single_client_shm_is_deferred_and_extra_visibility_forces_upload() {
    let scene = Scene::default();
    let mut tree = SurfaceHierarchy::with_surface_container(scene.root());
    let id = tree.create_surface();
    let (a, _) = buffer(Size::new(16, 16), 1);
    tree.set_hidden(id, true);
    attach(&mut tree, id, &a);
    assert!(tree.can_defer_texture_upload(id));
    let mut renderer = UploadRecorder::default();
    tree.update_surface_textures(&mut renderer, None);
    assert!(renderer.creates.is_empty());
    assert!(!a.buffer().is_released());
    tree.set_hidden(id, false);
    tree.update_surface_textures(&mut renderer, None);
    assert_eq!(renderer.creates.len(), 1);
    assert!(a.buffer().is_released());
    tree.set_hidden(id, true);
    let (b, _) = buffer(Size::new(16, 16), 2);
    attach(&mut tree, id, &b);
    let selected = tree.surface_node(id).unwrap();
    tree.update_surface_textures(&mut renderer, Some(&|node| node == &selected));
    assert_eq!(renderer.updates.len(), 1);
    assert!(b.buffer().is_released());
}

#[test]
fn shared_shm_is_not_deferred_and_null_attachment_clears() {
    let scene = Scene::default();
    let mut tree = SurfaceHierarchy::with_surface_container(scene.root());
    let hidden = tree.create_surface();
    let visible = tree.create_surface();
    let (a, _) = buffer(Size::new(8, 8), 5);
    tree.set_hidden(hidden, true);
    attach(&mut tree, hidden, &a);
    attach(&mut tree, visible, &a);
    assert_eq!(a.buffer().attach_count(), 2);
    assert!(!tree.can_defer_texture_upload(hidden));
    let mut renderer = UploadRecorder::default();
    tree.update_surface_textures(&mut renderer, None);
    assert_eq!(renderer.creates.len(), 2);
    assert!(a.buffer().is_released());
    tree.surface_mut(hidden)
        .unwrap()
        .attach(None, Point::default());
    tree.commit(hidden);
    tree.update_surface_textures(&mut renderer, None);
    assert!(surface_node(&tree, hidden).texture().is_none());
}

#[test]
fn destroying_wl_buffer_before_upload_keeps_pending_copy_and_last_texture() {
    let scene = Scene::default();
    let mut tree = SurfaceHierarchy::with_surface_container(scene.root());
    let id = tree.create_surface();
    let (a, _) = buffer(Size::new(8, 8), 0x99);
    let weak = Rc::downgrade(&a);
    attach(&mut tree, id, &a);
    drop(a);
    assert!(weak.upgrade().is_some());
    let mut renderer = UploadRecorder::default();
    assert!(tree.update_surface_texture(id, &mut renderer));
    assert_eq!(renderer.creates[0].3, 0x99);
    assert!(weak.upgrade().is_none());
    assert!(tree.surface(id).unwrap().has_contents());
    assert!(surface_node(&tree, id).texture().is_some());
    tree.commit(id);
    assert!(!tree.update_surface_texture(id, &mut renderer));
    assert!(surface_node(&tree, id).texture().is_some());
    tree.surface_mut(id).unwrap().attach(None, Point::default());
    tree.commit(id);
    assert!(!tree.update_surface_texture(id, &mut renderer));
    assert!(surface_node(&tree, id).texture().is_none());
}

#[test]
fn truncation_mid_upload_reports_sigbus_fault_and_discards_texture() {
    let scene = Scene::default();
    let mut tree = SurfaceHierarchy::with_surface_container(scene.root());
    let id = tree.create_surface();
    let (a, file) = buffer(Size::new(16, 16), 0x55);
    let faults = Rc::new(Cell::new(0));
    a.buffer().set_fault_callback({
        let faults = faults.clone();
        move || faults.set(faults.get() + 1)
    });
    attach(&mut tree, id, &a);
    file.set_len(0).unwrap();
    let mut renderer = UploadRecorder::default();
    // Reading the real mapped page fires SIGBUS; the original guard remaps
    // it to zeros, reports failure, and discards the attempted texture.
    assert!(!tree.update_surface_texture(id, &mut renderer));
    assert_eq!(renderer.creates[0].3, 0);
    assert_eq!(faults.get(), 1);
    assert!(a.buffer().is_released());
    assert!(surface_node(&tree, id).texture().is_none());
}
