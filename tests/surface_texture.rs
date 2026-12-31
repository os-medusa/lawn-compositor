// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
// Original surface texture upload regression contracts; actual memfd bytes
// and scoped SIGBUS guard with a recording upload fixture, not a GPU renderer.
use glow::HasContext;
use lawn_compositor::{
    compositor::{
        shm_pool::ShmPool,
        sub_surface::{SurfaceHierarchy, SurfaceId},
        surface::SurfaceBuffer,
        visibility::VisibilityUse,
    },
    render::{
        renderer::TextureUploader,
        texture::{PixelFormat, Texture, TextureMetadata},
    },
    scene::{node::NodeRef, scene::Scene, surface_node::SurfaceNode},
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
fn empty_commits_do_not_republish_pending_upload_damage() {
    // A real SHM copy remains pending while commits continue. A fresh
    // scene mutation must not be derived from that cumulative upload debt.
    for synchronized in [false, true] {
        let scene = Scene::default();
        scene.set_size(Size::new(64, 64));
        let mut tree = SurfaceHierarchy::with_surface_container(scene.root());
        let parent = tree.create_surface();
        let id = if synchronized {
            let child = tree.create_surface();
            tree.create_subsurface(child, parent).unwrap();
            child
        } else {
            parent
        };
        let size = Size::new(32, 32);
        let (first, _) = buffer(size, 0x21);
        let (parent_buffer, _) = buffer(size, 0x10);
        let mut renderer = UploadRecorder::default();
        let commit = |tree: &mut SurfaceHierarchy| {
            tree.commit(id);
            if synchronized {
                tree.commit(parent);
            }
        };
        tree.surface_mut(id)
            .unwrap()
            .attach(Some(&first), Point::default());
        if synchronized {
            tree.surface_mut(parent)
                .unwrap()
                .attach(Some(&parent_buffer), Point::default());
        }
        commit(&mut tree);
        tree.update_surface_textures(&mut renderer, None);
        assert!(first.buffer().is_released());
        let creates = renderer.creates.len();
        let node = tree.surface_node(id).unwrap();
        let revision = node.with(|n| n.content_revision()).unwrap();
        let (second, _) = buffer(size, 0x42);
        let a = Rect::new(2, 3, 1, 1);
        let surface = tree.surface_mut(id).unwrap();
        surface.attach(Some(&second), Point::default());
        surface.damage_buffer(a);
        commit(&mut tree);
        assert_eq!(
            tree.surface(id).unwrap().current_commit_damage(),
            &Region::from(a)
        );
        assert_eq!(
            node.with(|n| n.damage_since(revision)).unwrap(),
            Region::from(a)
        );
        let after_a = node.with(|n| n.content_revision()).unwrap();
        assert_ne!(after_a, revision);
        assert!(!second.buffer().is_released());
        let pending = tree.texture_upload_work();
        assert_eq!(pending.pending, 1);
        assert!(renderer.updates.is_empty());

        // More than the retained 32-entry node history: old damage must
        // neither advance the revision nor fall back to the whole surface.
        for _ in 0..120 {
            commit(&mut tree);
            assert!(tree.surface(id).unwrap().current_commit_damage().is_empty());
            assert_eq!(node.with(|n| n.content_revision()), Some(after_a));
            assert_eq!(tree.texture_upload_work(), pending);
            assert!(!second.buffer().is_released());
        }
        assert_eq!(
            node.with(|n| n.damage_since(revision)).unwrap(),
            Region::from(a)
        );

        let (third, _) = buffer(size, 0x63);
        let b = Rect::new(17, 19, 3, 4);
        let surface = tree.surface_mut(id).unwrap();
        surface.attach(Some(&third), Point::default());
        surface.damage_buffer(b);
        commit(&mut tree);
        assert_eq!(
            tree.surface(id).unwrap().current_commit_damage(),
            &Region::from(b)
        );
        assert_eq!(
            node.with(|n| n.damage_since(after_a)).unwrap(),
            Region::from(b)
        );
        assert!(second.buffer().is_released());
        assert!(!third.buffer().is_released());
        assert_eq!(tree.texture_upload_work().pending, 1);
        tree.update_surface_textures(&mut renderer, None);
        assert_eq!(renderer.creates.len(), creates);
        assert_eq!(
            renderer.updates,
            [(Region::from(a).united(&Region::from(b)), 0x63)]
        );
        assert!(third.buffer().is_released());
        assert_eq!(tree.texture_upload_work().pending, 0);
        assert!(tree.surface(id).unwrap().damage_region().is_empty());
    }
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
fn only_deferrable_applied_shm_debt_queries_upload_visibility() {
    const CLEAN_COUNT: usize = 32;
    let scene = Scene::default();
    scene.set_size(Size::new(256, 16));
    let mut tree = SurfaceHierarchy::with_surface_container(scene.root());
    let size = Size::new(4, 4);
    let mut renderer = UploadRecorder::default();
    let mut surfaces = Vec::new();

    // Actual mapped SHM surfaces, each with its own guarded memfd and copy
    // lifetime. The first pass consumes all applied texture transactions.
    for i in 0..=CLEAN_COUNT {
        let id = tree.create_surface();
        tree.set_surface_position(id, Point::new((i * 4) as i32, 0));
        let (shm, _) = buffer(size, i as u8);
        attach(&mut tree, id, &shm);
        assert!(tree.is_mapped(id));
        assert!(tree.effectively_visible(id));
        assert!(!shm.buffer().is_released());
        surfaces.push((id, shm));
    }
    tree.update_surface_textures(&mut renderer, None);
    assert_eq!(renderer.creates.len(), CLEAN_COUNT + 1);
    assert!(renderer.updates.is_empty());
    assert!(surfaces.iter().all(|(_, shm)| shm.buffer().is_released()));

    let id = surfaces.last().unwrap().0;
    let selected = tree.surface_node(id).unwrap();
    let original = surface_node(&tree, id).texture().unwrap();
    let persistent = Rc::new(RefCell::new(Vec::new()));
    let force_selected = Rc::new(Cell::new(false));
    tree.set_extra_visibility(Some(Rc::new({
        let queries = persistent.clone();
        let force_selected = force_selected.clone();
        let selected = selected.clone();
        move |node: &NodeRef, purpose: VisibilityUse| {
            if purpose != VisibilityUse::TextureUpload {
                return false;
            }
            queries.borrow_mut().push(node.damage_id());
            force_selected.get() && node == &selected
        }
    })));
    let optional = RefCell::new(Vec::new());
    let not_forced = |node: &NodeRef| {
        optional.borrow_mut().push(node.damage_id());
        false
    };

    // 32 clean mapped surfaces and one genuinely dirty, visible copy.
    // Source canDeferTextureUpload is false for all 33 entries: even the
    // mandatory dirty upload needs neither extra-visibility predicate.
    let (changed, _) = buffer(size, 0xf1);
    let released = Rc::new(Cell::new(0));
    changed.buffer().set_release_callback({
        let released = released.clone();
        move || released.set(released.get() + 1)
    });
    let damage = Rect::new(1, 1, 2, 2);
    let surface = tree.surface_mut(id).unwrap();
    surface.attach(Some(&changed), Point::default());
    surface.damage_buffer(damage);
    tree.commit(id);
    assert!(!changed.buffer().is_released());
    persistent.borrow_mut().clear();
    tree.update_surface_textures(&mut renderer, Some(&not_forced));
    assert!(optional.borrow().is_empty());
    assert!(persistent.borrow().is_empty());
    assert_eq!(renderer.creates.len(), CLEAN_COUNT + 1);
    assert_eq!(renderer.updates, [(Region::from(damage), 0xf1)]);
    assert!(changed.buffer().is_released());
    assert_eq!(released.get(), 1);
    let current = surface_node(&tree, id).texture().unwrap();
    assert!(std::ptr::eq(original.texture(), current.texture()));

    // A completely clean pass needs neither visibility predicate nor a
    // new upload. Queries are not notifications or release authority.
    optional.borrow_mut().clear();
    persistent.borrow_mut().clear();
    tree.update_surface_textures(&mut renderer, Some(&not_forced));
    assert!(optional.borrow().is_empty());
    assert!(persistent.borrow().is_empty());
    assert_eq!(renderer.creates.len(), CLEAN_COUNT + 1);
    assert_eq!(renderer.updates.len(), 1);

    // A hidden deferred copy is still dirty. It must keep being considered
    // until actual extra visibility (for example a capture) forces it.
    tree.set_hidden(id, true);
    let (hidden, _) = buffer(size, 0xa7);
    attach(&mut tree, id, &hidden);
    assert!(tree.can_defer_texture_upload(id));
    persistent.borrow_mut().clear();
    tree.update_surface_textures(&mut renderer, Some(&not_forced));
    assert_eq!(optional.borrow().as_slice(), &[selected.damage_id()]);
    assert_eq!(persistent.borrow().as_slice(), &[selected.damage_id()]);
    assert_eq!(renderer.updates.len(), 1);
    assert!(!hidden.buffer().is_released());

    optional.borrow_mut().clear();
    persistent.borrow_mut().clear();
    tree.update_surface_textures(
        &mut renderer,
        Some(&|node| {
            optional.borrow_mut().push(node.damage_id());
            node == &selected
        }),
    );
    assert_eq!(optional.borrow().as_slice(), &[selected.damage_id()]);
    // Existing explicit-visibility short circuit is preserved.
    assert!(persistent.borrow().is_empty());
    assert_eq!(renderer.updates.len(), 2);
    assert_eq!(
        renderer.updates.last(),
        Some(&(Region::from(Rect::from(size)), 0xa7))
    );
    assert!(hidden.buffer().is_released());

    // The installed (persistent) visibility owner may also make a hidden
    // deferred transaction necessary at a later query, as capture does.
    let (persistent_hidden, _) = buffer(size, 0x3d);
    attach(&mut tree, id, &persistent_hidden);
    assert!(tree.can_defer_texture_upload(id));
    optional.borrow_mut().clear();
    persistent.borrow_mut().clear();
    tree.update_surface_textures(&mut renderer, Some(&not_forced));
    assert_eq!(optional.borrow().as_slice(), &[selected.damage_id()]);
    assert_eq!(persistent.borrow().as_slice(), &[selected.damage_id()]);
    assert_eq!(renderer.updates.len(), 2);
    assert!(!persistent_hidden.buffer().is_released());

    force_selected.set(true);
    optional.borrow_mut().clear();
    persistent.borrow_mut().clear();
    tree.update_surface_textures(&mut renderer, Some(&not_forced));
    assert_eq!(optional.borrow().as_slice(), &[selected.damage_id()]);
    assert_eq!(persistent.borrow().as_slice(), &[selected.damage_id()]);
    assert_eq!(renderer.updates.len(), 3);
    assert_eq!(
        renderer.updates.last(),
        Some(&(Region::from(Rect::from(size)), 0x3d))
    );
    assert!(persistent_hidden.buffer().is_released());

    // Even if the installed visibility owner would force this surface,
    // its now-clean texture has no applied upload left to query.
    optional.borrow_mut().clear();
    persistent.borrow_mut().clear();
    tree.update_surface_textures(&mut renderer, Some(&not_forced));
    assert!(optional.borrow().is_empty());
    assert!(persistent.borrow().is_empty());
    assert_eq!(renderer.updates.len(), 3);
    force_selected.set(false);

    // Null attachment is an actual dirty Clear but cannot be deferred;
    // it likewise needs neither extra-visibility predicate.
    tree.surface_mut(id).unwrap().attach(None, Point::default());
    tree.commit(id);
    optional.borrow_mut().clear();
    persistent.borrow_mut().clear();
    tree.update_surface_textures(&mut renderer, Some(&not_forced));
    assert!(optional.borrow().is_empty());
    assert!(persistent.borrow().is_empty());
    assert!(surface_node(&tree, id).texture().is_none());
    assert_eq!(renderer.creates.len(), CLEAN_COUNT + 1);
    assert_eq!(renderer.updates.len(), 3);
    for (id, _) in surfaces.iter().take(CLEAN_COUNT) {
        assert!(tree.is_mapped(*id));
        assert!(surface_node(&tree, *id).texture().is_some());
    }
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
    let persistent = Rc::new(Cell::new(0));
    let count = persistent.clone();
    tree.set_extra_visibility(Some(Rc::new(move |_, purpose| {
        if purpose == VisibilityUse::TextureUpload {
            count.set(count.get() + 1);
        }
        false
    })));
    let optional = Cell::new(0);
    let extra = |_: &NodeRef| {
        optional.set(optional.get() + 1);
        false
    };
    let mut renderer = UploadRecorder::default();
    tree.update_surface_textures(&mut renderer, Some(&extra));
    assert_eq!((optional.get(), persistent.get()), (0, 0));
    assert_eq!(renderer.creates.len(), 2);
    assert!(a.buffer().is_released());
    tree.surface_mut(hidden)
        .unwrap()
        .attach(None, Point::default());
    tree.commit(hidden);
    tree.update_surface_textures(&mut renderer, Some(&extra));
    assert_eq!((optional.get(), persistent.get()), (0, 0));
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

use lawn_compositor::render::{
    egl_context::EglContext,
    egl_render_target::EglRenderTarget,
    egl_renderer::EglRenderer,
    gl_texture::GlTexture,
    output_render_context::OutputRenderContext,
    renderer::{Color, Renderer},
};
use lawn_toolkit::ui::bitmap::{Bitmap, Format};
use std::cell::RefCell;

#[allow(unsafe_code)]
fn native_pixel_buffer(
    size: Size,
    stride: i32,
    offset: i32,
    pixels: &[u8],
) -> (Rc<dyn SurfaceBuffer>, File) {
    use std::os::fd::FromRawFd;
    let fd = unsafe { libc::memfd_create(c"native-render-shm".as_ptr(), libc::MFD_CLOEXEC) };
    assert!(fd >= 0);
    let file = unsafe { File::from_raw_fd(fd) };
    let len = offset + stride * size.height;
    file.set_len(len as u64).unwrap();
    file.write_all_at(pixels, offset as u64).unwrap();
    let pool = ShmPool::create(file.try_clone().unwrap().into(), len).unwrap();
    (
        Rc::new(
            pool.create_buffer(size, offset, stride, PixelFormat::Bgra8888)
                .unwrap(),
        ),
        file,
    )
}
fn native_renderer(size: Size) -> (Rc<EglContext>, Rc<RefCell<EglRenderTarget>>, EglRenderer) {
    let context = EglContext::create_surfaceless(8).unwrap();
    let target = Rc::new(RefCell::new(
        EglRenderTarget::create_pbuffer(&context, size).unwrap(),
    ));
    let mut renderer = EglRenderer::new(context.clone());
    renderer.set_output_context(OutputRenderContext {
        native_target_size: size,
        logical_viewport: Rect::from(size),
        output_id: "native-shm".into(),
        ..Default::default()
    });
    assert!(renderer.begin_frame(target.clone()));
    (context, target, renderer)
}
fn pixels_with_stride(size: Size, stride: i32, bgra: [u8; 4]) -> Vec<u8> {
    let mut bytes = vec![0x66; (stride * size.height) as usize];
    for y in 0..size.height as usize {
        for x in 0..size.width as usize {
            let offset = y * stride as usize + x * 4;
            bytes[offset..offset + 4].copy_from_slice(&bgra);
        }
    }
    bytes
}
#[test]
fn native_guarded_shm_create_partial_update_readback_and_release() {
    for stride in [16, 13] {
        // actual direct row-length and caller-thread repack
        let scene = Scene::default();
        scene.set_size(Size::new(8, 8));
        let mut tree = SurfaceHierarchy::with_surface_container(scene.root());
        let id = tree.create_surface();
        let (_context, _target, mut renderer) = native_renderer(Size::new(8, 8));
        let size = Size::new(3, 2);
        let (first, _) = native_pixel_buffer(
            size,
            stride,
            3,
            &pixels_with_stride(size, stride, [0, 0, 255, 255]),
        );
        let released = Rc::new(Cell::new(0));
        first.buffer().set_release_callback({
            let released = released.clone();
            move || released.set(released.get() + 1)
        });
        attach(&mut tree, id, &first);
        assert!(!first.buffer().is_released());
        assert!(tree.update_surface_texture(id, &mut renderer));
        assert_eq!(released.get(), 1);
        let existing = surface_node(&tree, id).texture().unwrap();
        let existing_gl = existing.texture().downcast_ref::<GlTexture>().unwrap();
        assert_eq!(existing_gl.metadata().label.get(), Some("surface"));
        let name = existing_gl.name();
        let image = renderer.capture_frame(|r| scene.render(r));
        for y in 0..size.height {
            for x in 0..size.width {
                assert_eq!(image.pixel(x, y), 0xffff0000);
            }
        }

        let (second, _) = native_pixel_buffer(
            size,
            stride,
            3,
            &pixels_with_stride(size, stride, [255, 0, 0, 255]),
        );
        let s = tree.surface_mut(id).unwrap();
        s.attach(Some(&second), Point::default());
        s.damage_buffer(Rect::new(1, 1, 1, 1));
        tree.commit(id);
        assert!(tree.update_surface_texture(id, &mut renderer));
        assert!(second.buffer().is_released());
        let updated = surface_node(&tree, id).texture().unwrap();
        assert_eq!(
            updated
                .texture()
                .downcast_ref::<GlTexture>()
                .unwrap()
                .name(),
            name
        );
        assert!(std::ptr::eq(updated.texture(), existing.texture()));
        let image = renderer.capture_frame(|r| scene.render(r));
        for y in 0..size.height {
            for x in 0..size.width {
                assert_eq!(
                    image.pixel(x, y),
                    if x == 1 && y == 1 {
                        0xff0000ff
                    } else {
                        0xffff0000
                    },
                    "stride={stride} at {x},{y}"
                );
            }
        }
        tree.surface_mut(id).unwrap().attach(None, Point::default());
        tree.commit(id);
        assert!(!tree.update_surface_texture(id, &mut renderer));
        assert!(surface_node(&tree, id).texture().is_none());
        assert_eq!(
            renderer.capture_frame(|r| scene.render(r)).pixel(0, 0),
            0xff000000
        );
    }
}

#[test]
fn native_guarded_truncation_discards_real_gles_texture_without_second_handler() {
    // Odd stride deliberately exercises the guarded native libc repack.
    // The aligned case additionally verifies real Mesa's synchronous native
    // client-memory upload on the same thread.
    for stride in [13, 16] {
        let scene = Scene::default();
        scene.set_size(Size::new(8, 8));
        let mut tree = SurfaceHierarchy::with_surface_container(scene.root());
        let id = tree.create_surface();
        let (_context, _target, mut renderer) = native_renderer(Size::new(8, 8));
        let size = Size::new(3, 2);
        let (buffer, file) = native_pixel_buffer(
            size,
            stride,
            0,
            &pixels_with_stride(size, stride, [0, 0, 255, 255]),
        );
        let faults = Rc::new(Cell::new(0));
        buffer.buffer().set_fault_callback({
            let faults = faults.clone();
            move || faults.set(faults.get() + 1)
        });
        attach(&mut tree, id, &buffer);
        file.set_len(0).unwrap();
        assert!(!tree.update_surface_texture(id, &mut renderer));
        assert_eq!(faults.get(), 1);
        assert!(buffer.buffer().is_released());
        assert!(surface_node(&tree, id).texture().is_none());
    }
}
#[allow(unsafe_code)]
fn native_output_bitmap(context: &EglContext, size: Size) -> Bitmap<'static> {
    let mut image = Bitmap::new(size.width, size.height, Format::Rgba8888Premultiplied);
    let gl = context.gl().unwrap();
    unsafe {
        gl.read_pixels(
            0,
            0,
            size.width,
            size.height,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelPackData::Slice(Some(image.bits_mut())),
        );
        assert_eq!(gl.get_error(), glow::NO_ERROR);
    }
    image
        .mirrored(false, true)
        .converted(Format::Argb32Premultiplied)
}
#[test]
fn native_shm_filtered_texture_damage_matches_full_capture_source_case() {
    use lawn_compositor::{render::damage::physical_damage, scene::damage_tracker::DamageTracker};
    let output_size = Size::new(100, 100);
    let (context, target, mut renderer) = native_renderer(output_size);
    for scale in [1.25, 1.5, 1.75, 2.] {
        let mut scene = Scene::default();
        scene.set_size(output_size);
        scene.set_background(Color {
            r: 0.,
            g: 0.,
            b: 0.,
            a: 1.,
        });
        let mut tree = SurfaceHierarchy::with_surface_container(scene.root());
        let id = tree.create_surface();
        let size = Size::new(32, 32);
        let stride = 128;
        let mut bytes = vec![255; size.area() as usize * 4];
        let (buffer, file) = native_pixel_buffer(size, stride, 0, &bytes);
        attach(&mut tree, id, &buffer);
        tree.surface_node(id)
            .unwrap()
            .with(|node| node.set_geometry(Rect::new(3, 5, 32, 32)))
            .unwrap();
        assert!(tree.update_surface_texture(id, &mut renderer));
        let output = OutputRenderContext {
            output_id: "filtered".into(),
            logical_viewport: Rect::from(output_size),
            native_target_size: output_size,
            scale,
            ..Default::default()
        };
        renderer.set_output_context(output.clone());
        assert!(renderer.begin_frame(target.clone()));
        let mut tracker = DamageTracker::default();
        for frame in 0..12 {
            let (x, y) = (5 + frame, 8);
            let offset = ((y * 32 + x) * 4) as usize;
            bytes[offset..offset + 2].fill(0);
            file.write_all_at(&bytes[offset..offset + 4], offset as u64)
                .unwrap();
            let s = tree.surface_mut(id).unwrap();
            s.attach(Some(&buffer), Point::default());
            s.damage_buffer(Rect::new(x, y, 1, 1));
            tree.commit(id);
            // Source geometry is at 3,5; attach commits may restore the
            // hierarchy's position, so set its scene geometry explicitly.
            tree.surface_node(id)
                .unwrap()
                .with(|node| node.set_geometry(Rect::new(3, 5, 32, 32)))
                .unwrap();
            assert!(tree.update_surface_texture(id, &mut renderer));
            let damage = tracker.update(scene.root(), output.logical_viewport, scale, 0, None);
            renderer.apply_repaint(physical_damage(&damage, &output, output_size));
            renderer.clear(scene.background());
            scene.root().render(&mut renderer);
            let partial = native_output_bitmap(&context, output_size);
            let complete = renderer.capture_frame(|r| scene.render(r));
            assert_eq!(
                partial.bits(),
                complete.bits(),
                "scale={scale} frame={frame}"
            );
        }
        renderer.cancel_frame();
    }
}

#[test]
#[allow(unsafe_code)]
fn source_shell_panel_texture_reuses_actual_gpu_texture_without_cpu_copy() {
    use lawn_compositor::{
        compositor::shell_buffer::ShellPanelBuffer, shell::shell_window_frame::PanelBuffer,
    };
    let scene = Scene::default();
    scene.set_size(Size::new(8, 8));
    let mut tree = SurfaceHierarchy::with_surface_container(scene.root());
    let surface = tree.create_surface();
    let (_context, _target, mut renderer) = native_renderer(Size::new(8, 8));
    let size = Size::new(4, 3);
    let panel = Rc::new(RefCell::new(PanelBuffer::<dyn Texture>::new(size)));
    let adapter: Rc<dyn SurfaceBuffer> = ShellPanelBuffer::new(panel.clone());
    attach(&mut tree, surface, &adapter);
    assert!(!tree.update_surface_texture(surface, &mut renderer));
    assert!(surface_node(&tree, surface).texture().is_none());
    let make = |renderer: &mut EglRenderer, pixel: [u8; 4]| -> Rc<GlTexture> {
        let bytes = pixel.repeat((size.width * size.height) as usize);
        // SAFETY: exact initialized tight RGBA pixels stay live through synchronous upload.
        let texture = unsafe {
            renderer.create_texture(
                size,
                bytes.as_ptr(),
                bytes.len(),
                size.width * 4,
                PixelFormat::Rgba8888,
            )
        }
        .unwrap();
        Rc::from(texture.downcast::<GlTexture>().ok().unwrap())
    };
    let red = make(&mut renderer, [255, 0, 0, 255]);
    panel.borrow_mut().set_texture(red.clone());
    attach(&mut tree, surface, &adapter);
    assert!(tree.update_surface_texture(surface, &mut renderer));
    let texture = surface_node(&tree, surface).texture().unwrap();
    let actual = texture.texture().downcast_ref::<GlTexture>().unwrap();
    assert!(std::ptr::eq(actual, red.as_ref()));
    assert_eq!(actual.name(), red.name());
    let image = renderer.capture_frame(|r| scene.render(r));
    assert_eq!(image.pixel(1, 1), 0xffff0000);
    let blue = make(&mut renderer, [0, 0, 255, 255]);
    panel.borrow_mut().set_texture(blue.clone());
    attach(&mut tree, surface, &adapter);
    assert!(tree.update_surface_texture(surface, &mut renderer));
    let texture = surface_node(&tree, surface).texture().unwrap();
    let actual = texture.texture().downcast_ref::<GlTexture>().unwrap();
    assert!(std::ptr::eq(actual, blue.as_ref()));
    assert_eq!(actual.name(), blue.name());
    assert!(!adapter.buffer().is_released());
    let image = renderer.capture_frame(|r| scene.render(r));
    assert_eq!(image.pixel(1, 1), 0xff0000ff);
    // Shared GPU texture adoption and producer-owned uploads are not
    // guarded surface copy transactions.
    assert_eq!(
        tree.texture_upload_work()
            .copied_storage_transactions_accepted,
        0
    );
    assert_eq!(tree.texture_upload_work().pending, 0);
}
#[test]
fn source_shell_bitmap_buffer_converts_to_owned_premultiplied_pixels() {
    use lawn_compositor::compositor::shell_buffer::ShellBitmapBuffer;
    let scene = Scene::default();
    scene.set_size(Size::new(8, 8));
    let mut tree = SurfaceHierarchy::with_surface_container(scene.root());
    let surface = tree.create_surface();
    let (_context, _target, mut renderer) = native_renderer(Size::new(8, 8));
    let mut bitmap = Bitmap::new(3, 2, Format::Rgba8888Premultiplied);
    for chunk in bitmap.bits_mut().chunks_exact_mut(4) {
        chunk.copy_from_slice(&[255, 0, 0, 255]);
    }
    let buffer: Rc<dyn SurfaceBuffer> = ShellBitmapBuffer::new(bitmap);
    assert_eq!(buffer.format(), PixelFormat::Bgra8888);
    attach(&mut tree, surface, &buffer);
    assert!(tree.update_surface_texture(surface, &mut renderer));
    let image = renderer.capture_frame(|r| scene.render(r));
    assert_eq!(image.pixel(1, 1), 0xffff0000);
}

#[test]
#[allow(unsafe_code)]
fn source_shell_window_native_placeholder_and_same_panel_texture_on_resize() {
    use lawn_compositor::{
        compositor::{fence_watch::SurfaceDispatcher, output_scale::OutputScale},
        core::main_loop::MainLoop,
        input::seat::Seat,
        shell::shell_window_surface::ShellWindowSurface,
        wm::{types::WindowRole, window_manager::WindowManager},
    };
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    scene.set_size(Size::new(16, 16));
    let dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let manager = WindowManager::new(
        dispatcher.clone(),
        main.event_loop().clone(),
        Some(Seat::new()),
    );
    let (_context, _target, mut renderer) = native_renderer(Size::new(16, 16));
    dispatcher
        .mutate(|t| {
            manager.set_output_bounds(t, Rect::new(0, 0, 16, 16));
            let mut shell =
                ShellWindowSurface::new(t, dispatcher.clone(), manager.clone(), 1, WindowRole::Osd)
                    .unwrap();
            shell.set_geometry(t, Rect::new(1, 1, 4, 3));
            shell.show(t);
            let id = shell.surface();
            assert!(shell.window().is_some());
            let first = t.surface(id).unwrap().buffer().unwrap();
            assert_eq!(first.size(), Size::new(4, 3));
            assert!(first.shared_texture().is_none());
            assert_eq!(
                first.with_pixel_access(&mut |_, _| panic!("panel owns no CPU pixels")),
                None
            );
            assert!(!t.update_surface_texture(id, &mut renderer));
            let make = |renderer: &mut EglRenderer, size: Size, pixel: [u8; 4]| -> Rc<GlTexture> {
                let bytes = pixel.repeat((size.width * size.height) as usize);
                // SAFETY: tightly packed initialized RGBA pixels stay live during synchronous upload.
                let texture = unsafe {
                    renderer.create_texture(
                        size,
                        bytes.as_ptr(),
                        bytes.len(),
                        size.width * 4,
                        PixelFormat::Rgba8888,
                    )
                }
                .unwrap();
                Rc::from(texture.downcast::<GlTexture>().ok().unwrap())
            };
            let red = make(&mut renderer, Size::new(4, 3), [255, 0, 0, 255]);
            shell.set_panel_texture(t, red.clone(), &Region::default());
            let attached = t.surface(id).unwrap().buffer().unwrap();
            assert!(Rc::ptr_eq(&first, &attached));
            assert!(t.update_surface_texture(id, &mut renderer));
            assert!(std::ptr::eq(
                surface_node(t, id)
                    .texture()
                    .unwrap()
                    .texture()
                    .downcast_ref::<GlTexture>()
                    .unwrap(),
                red.as_ref()
            ));
            let blue = make(&mut renderer, Size::new(4, 3), [0, 0, 255, 255]);
            shell.set_panel_texture(t, blue.clone(), &Region::from(Rect::new(1, 1, 2, 1)));
            assert!(Rc::ptr_eq(
                &first,
                &t.surface(id).unwrap().buffer().unwrap()
            ));
            assert!(t.update_surface_texture(id, &mut renderer));
            assert!(std::ptr::eq(
                surface_node(t, id)
                    .texture()
                    .unwrap()
                    .texture()
                    .downcast_ref::<GlTexture>()
                    .unwrap(),
                blue.as_ref()
            ));
            assert!(!first.buffer().is_released());
            manager.set_output_scale(t, OutputScale::from_numerator(180).unwrap());
            let scaled = t.surface(id).unwrap().buffer().unwrap();
            assert!(!Rc::ptr_eq(&first, &scaled));
            assert_eq!(scaled.size(), Size::new(6, 5));
            assert!(scaled.shared_texture().is_none());
            assert_eq!(shell.window().unwrap().bounds().size(), Size::new(4, 3));
            let scaled_tex = make(&mut renderer, Size::new(6, 5), [0, 255, 0, 255]);
            shell.set_panel_texture(t, scaled_tex.clone(), &Region::default());
            assert!(Rc::ptr_eq(
                &scaled,
                &t.surface(id).unwrap().buffer().unwrap()
            ));
            shell.set_size(t, Size::new(5, 4));
            let resized = t.surface(id).unwrap().buffer().unwrap();
            assert!(!Rc::ptr_eq(&scaled, &resized));
            assert_eq!(resized.size(), Size::new(8, 6));
            assert!(resized.shared_texture().is_none());
            assert_eq!(shell.window().unwrap().bounds().size(), Size::new(5, 4));
            shell.hide(t);
            shell.set_panel_texture(t, scaled_tex, &Region::default());
            assert!(t.surface(id).unwrap().buffer().is_none());
            shell.show(t);
            assert!(Rc::ptr_eq(
                &resized,
                &t.surface(id).unwrap().buffer().unwrap()
            ));
        })
        .unwrap();
}

#[test]
fn source_wallpaper_picture_shared_native_upload_retained_strip_and_release() {
    use lawn_compositor::render::renderer::Color;
    use lawn_compositor::scene::{
        wallpaper_node::WallpaperNode, wallpaper_picture::WallpaperPicture,
    };
    let scene = Scene::default();
    scene.set_size(Size::new(16, 16));
    let mut image = Bitmap::new(4, 4, Format::Argb32Premultiplied);
    image.fill(0xff102030);
    let strip = lawn_compositor::shell::wallpaper::bar_backdrop::strip(&image, 1);
    let picture = WallpaperPicture::new(image, strip, 1);
    let first = scene.root().add_child(WallpaperNode::create()).unwrap();
    let second = scene.root().add_child(WallpaperNode::create()).unwrap();
    first
        .with(|node| {
            node.set_geometry(Rect::new(0, 0, 8, 8));
            WallpaperNode::set_color(
                node,
                Color {
                    r: 0.,
                    g: 1.,
                    b: 0.,
                    a: 1.,
                },
            );
            WallpaperNode::set_picture(node, Some(picture.clone()));
        })
        .unwrap();
    second
        .with(|node| {
            node.set_geometry(Rect::new(8, 0, 8, 8));
            WallpaperNode::set_color(
                node,
                Color {
                    r: 0.,
                    g: 1.,
                    b: 0.,
                    a: 1.,
                },
            );
            WallpaperNode::set_picture(node, Some(picture.clone()));
        })
        .unwrap();
    let (context, _target, mut renderer) = native_renderer(Size::new(16, 16));
    assert!(!picture.image().is_null());
    let captured = renderer.capture_frame(|r| scene.render(r));
    assert_eq!(captured.pixel(2, 2), 0xff102030);
    assert_eq!(captured.pixel(12, 2), 0xff102030);
    assert!(picture.image().is_null());
    let a = picture.texture(&mut renderer).unwrap();
    let b = picture.texture(&mut renderer).unwrap();
    assert!(Rc::ptr_eq(&a, &b));
    assert_eq!(a.format(), PixelFormat::Bgrx8888);
    assert_eq!(a.metadata().label.get(), Some("wallpaper"));
    assert_eq!(picture.bar_strip().pixel(1, 0), 0xff102030);
    assert_eq!(picture.bar_rows(), 1);
    let mut other = EglRenderer::new(context.clone());
    assert!(picture.texture(&mut other).is_none());
    assert!(Rc::ptr_eq(&a, &picture.texture(&mut renderer).unwrap()));
    drop(other);
    drop(a);
    drop(b);
    first.with(|node| node.release_render_resources()).unwrap();
    assert!(picture.texture(&mut renderer).is_none());
    assert!(picture.image().is_null());
    assert_eq!(picture.bar_strip().pixel(1, 0), 0xff102030);
    let captured = renderer.capture_frame(|r| scene.render(r));
    assert_eq!(captured.pixel(2, 2), 0xff00ff00);
    assert_eq!(captured.pixel(12, 2), 0xff00ff00);
}

#[test]
fn source_wallpaper_gradient_native_pixels_and_mapped_height() {
    use lawn_compositor::render::renderer::Color;
    use lawn_compositor::scene::wallpaper_node::{Gradient, WallpaperNode};
    use lawn_toolkit::{base::geometry::RectF, ui::geometry::Color as UiColor};
    let scene = Scene::default();
    scene.set_size(Size::new(16, 16));
    let node = scene.root().add_child(WallpaperNode::create()).unwrap();
    node.with(|node| {
        node.set_geometry(Rect::new(0, 0, 8, 8));
        WallpaperNode::set_color(
            node,
            Color {
                r: 1.,
                g: 1.,
                b: 1.,
                a: 1.,
            },
        );
        WallpaperNode::set_gradient(
            node,
            Some(Gradient {
                color: UiColor {
                    r: 0,
                    g: 0,
                    b: 0,
                    a: 77,
                },
                height: 4,
            }),
        );
    })
    .unwrap();
    let (_context, _target, mut renderer) = native_renderer(Size::new(16, 16));
    let normal = renderer.capture_frame(|r| scene.render(r));
    let value = |bitmap: &Bitmap<'_>, x, y| (bitmap.pixel(x, y) >> 16) & 0xff;
    // Source linear interpolated six-stop gradient, premultiplied.
    assert!((i64::from(value(&normal, 2, 0)) - 183).abs() <= 2);
    assert!(value(&normal, 2, 0) < value(&normal, 2, 1));
    assert!(value(&normal, 2, 1) < value(&normal, 2, 2));
    assert!(value(&normal, 2, 2) < value(&normal, 2, 3));
    assert_eq!(normal.pixel(2, 4), 0xffffffff);
    let mapped = renderer.capture_frame(|r| {
        node.with(|node| WallpaperNode::render_mapped(node, r, RectF::new(0., 0., 16., 16.)))
            .unwrap();
    });
    assert!(value(&mapped, 2, 5) < 255);
    assert_eq!(mapped.pixel(2, 8), 0xffffffff);
    node.with(|node| {
        WallpaperNode::set_gradient(node, None);
    })
    .unwrap();
    let clear = renderer.capture_frame(|r| scene.render(r));
    assert_eq!(clear.pixel(2, 0), 0xffffffff);
}

#[test]
fn source_wallpaper_decode_after_native_upload_keeps_shared_picture_identity() {
    use lawn_compositor::shell::wallpaper::wallpaper_cache::WallpaperCache;
    use lawn_toolkit::base::{event_loop::EventLoop, uuid::Uuid};
    use std::{
        fs, thread,
        time::{Duration, Instant},
    };
    struct Temp(std::path::PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let temp =
        Temp(std::env::temp_dir().join(format!("lawn-wallpaper-gpu-cache-{}", Uuid::generate())));
    fs::create_dir(&temp.0).unwrap();
    let path = temp.0.join("wallpaper.png");
    let mut image = Bitmap::new(32, 24, Format::Argb32Premultiplied);
    image.fill(0xff203040);
    assert!(image.save_png(&path));
    let ev = EventLoop::new().unwrap();
    let cache = WallpaperCache::new(&ev, temp.0.join("cache"));
    let size = Size::new(16, 12);
    let until = |condition: &dyn Fn() -> bool| {
        let end = Instant::now() + Duration::from_secs(5);
        while !condition() {
            ev.dispatch().unwrap();
            assert!(Instant::now() < end);
            thread::sleep(Duration::from_millis(2));
        }
    };
    let fetched = Rc::new(RefCell::new(None));
    let _request = cache
        .load_picture(&path, size, 3, {
            let fetched = fetched.clone();
            move |p| {
                fetched.replace(p);
            }
        })
        .unwrap();
    until(&|| fetched.borrow().is_some());
    let picture = fetched.borrow().as_ref().unwrap().clone();
    assert_eq!(cache.memory(), (1, 16 * 12 * 4));
    let (_context, _target, mut renderer) = native_renderer(Size::new(16, 16));
    assert!(picture.texture(&mut renderer).is_some());
    assert!(picture.image().is_null());
    assert_eq!(cache.memory(), (0, 0));
    let decoded = Rc::new(RefCell::new(Bitmap::default()));
    let _request = cache
        .load(&path, size, {
            let decoded = decoded.clone();
            move |image| {
                decoded.replace(image);
            }
        })
        .unwrap();
    until(&|| !decoded.borrow().is_null());
    assert_eq!(decoded.borrow().pixel(3, 3), 0xff203040);
    assert!(Rc::ptr_eq(&picture, &cache.cached(&path, size).unwrap()));
    assert!(picture.image().is_null());
    assert_eq!(cache.memory(), (0, 0));
    assert_eq!(picture.bar_rows(), 3);
}

#[test]
fn source_desktop_capture_combines_actual_wallpaper_and_native_surface_and_retires() {
    use lawn_compositor::{
        compositor::{
            capture_source::CaptureKind, fence_watch::SurfaceDispatcher, output::OutputView,
            output_scale::OutputScale, shell_buffer::ShellBitmapBuffer,
        },
        core::main_loop::MainLoop,
        input::seat::Seat,
        shell::{
            shell_window_surface::ShellWindowSurface,
            wallpaper::wallpaper::{Background, Wallpaper},
        },
        wm::{types::WindowRole, window_manager::WindowManager},
    };
    use lawn_toolkit::{base::uuid::Uuid, ui::geometry::Color as UiColor};
    use std::fs;
    struct Temp(std::path::PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let temp =
        Temp(std::env::temp_dir().join(format!("lawn-wallpaper-capture-{}", Uuid::generate())));
    fs::create_dir(&temp.0).unwrap();
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    scene.set_size(Size::new(16, 16));
    let dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let manager = WindowManager::new(
        dispatcher.clone(),
        main.event_loop().clone(),
        Some(Seat::new()),
    );
    let (_context, _target, mut renderer) = native_renderer(Size::new(16, 16));
    let (wallpaper, desktop, capture) = dispatcher
        .mutate(|t| {
            manager.set_output_bounds(t, Rect::new(0, 0, 16, 16));
            t.set_output_views(vec![OutputView {
                id: "logical-1".into(),
                bounds: Rect::new(0, 0, 16, 16),
                scale: OutputScale::default(),
                wayland_name: "WL-1".into(),
            }]);
            let wallpaper =
                Wallpaper::new(t, main.event_loop(), manager.clone(), temp.0.join("cache"));
            wallpaper.set_background(Background {
                kind: 1,
                color: UiColor::rgb(0xff0000),
                ..Default::default()
            });
            let mut desktop = ShellWindowSurface::new(
                t,
                dispatcher.clone(),
                manager.clone(),
                12,
                WindowRole::Desktop,
            )
            .unwrap();
            desktop.set_geometry(t, Rect::new(0, 0, 16, 16));
            let mut image = Bitmap::new(16, 16, Format::Argb32Premultiplied);
            image.fill(0);
            for y in 4..8 {
                for x in 4..8 {
                    image.set_pixel(x, y, 0xff0000ff);
                }
            }
            let buffer: Rc<dyn SurfaceBuffer> = ShellBitmapBuffer::new(image);
            desktop.set_buffer(t, buffer, &Region::default());
            desktop.show(t);
            assert!(t.update_surface_texture(desktop.surface(), &mut renderer));
            let window = desktop.window().unwrap();
            // Capture a settled desktop, not a first-frame open animation.
            window
                .node()
                .unwrap()
                .with(lawn_compositor::scene::window_animation::WindowAnimation::finish);
            let capture = wallpaper
                .desktop_capture_source(t, Some(&window), "")
                .unwrap();
            assert_eq!(capture.kind, CaptureKind::Window);
            assert_eq!(capture.pixel_size(), Size::new(16, 16));
            assert_eq!(capture.rendered_on(), "WL-1");
            let image = renderer.capture_frame(|r| {
                capture
                    .node
                    .borrow()
                    .as_ref()
                    .unwrap()
                    .with(|node| node.render(r))
                    .unwrap();
            });
            assert_eq!(image.pixel(2, 2), 0xffff0000);
            assert_eq!(image.pixel(5, 5), 0xff0000ff);
            let same = wallpaper.desktop_capture_source(t, None, "").unwrap();
            assert!(Rc::ptr_eq(&capture, &same));
            let image = renderer.capture_frame(|r| {
                same.node
                    .borrow()
                    .as_ref()
                    .unwrap()
                    .with(|node| node.render(r))
                    .unwrap();
            });
            assert_eq!(image.pixel(5, 5), 0xffff0000);
            (wallpaper, desktop, capture)
        })
        .unwrap();
    let changed = Rc::new(Cell::new(false));
    let _sub = capture.changed.connect({
        let changed = changed.clone();
        let weak = Rc::downgrade(&capture);
        move |_| {
            let capture = weak.upgrade().unwrap();
            assert!(!capture.active.get() && capture.node.borrow().is_none());
            changed.set(true);
        }
    });
    dispatcher
        .mutate(|t| manager.set_output_bounds(t, Rect::default()))
        .unwrap();
    assert!(changed.get() && !capture.active.get());
    assert!(wallpaper.nodes().is_empty());
    drop(desktop);
}

#[test]
fn source_secure_shield_real_pixels_shared_texture_and_cover_transition() {
    use lawn_compositor::{
        core::main_loop::MainLoop,
        render::output_scheduler::monotonic_now,
        scene::{node::Node, wallpaper_node::WallpaperNode, wallpaper_picture::WallpaperPicture},
        session::secure_container::{SecureContainer, SecureOutput},
    };
    use lawn_toolkit::base::uuid::Uuid;
    use std::{
        fs, thread,
        time::{Duration, Instant},
    };
    struct Temp(std::path::PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let dir = Temp(std::env::temp_dir().join(format!("lawn-secure-shield-{}", Uuid::generate())));
    fs::create_dir(&dir.0).unwrap();
    let settings = dir.0.join("services.conf");
    fs::write(
        &settings,
        "[Appearance]\nBackgroundType=0\nWallpaper=/synthetic-shared.jpg\n",
    )
    .unwrap();
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    scene.set_size(Size::new(16, 16));
    let root = scene.root().add_child(Node::new("secure")).unwrap();
    let secure = SecureContainer::with_settings(root.clone(), main.event_loop(), settings);
    let mut image = Bitmap::new(16, 16, Format::Argb32Premultiplied);
    image.fill(0xff123456);
    let shared = WallpaperPicture::new(image, Bitmap::default(), 0);
    secure.set_picture_loader(Some(Rc::new({
        let shared = shared.clone();
        move |_, _, _, done| {
            done(Some(shared.clone()));
            None
        }
    })));
    secure.set_outputs(vec![SecureOutput {
        name: "panel".into(),
        bounds: Rect::new(0, 0, 16, 16),
        scale: 1.,
        primary: true,
        pixel_size: Size::new(16, 16),
    }]);
    assert!(secure.is_wallpaper_ready());
    assert!(Rc::ptr_eq(
        &secure.wallpaper_picture("panel").unwrap(),
        &shared
    ));
    let desktop = WallpaperNode::create();
    desktop.set_geometry(Rect::new(0, 0, 16, 16));
    WallpaperNode::set_picture(&desktop, Some(shared.clone()));
    let (_context, _target, mut renderer) = native_renderer(Size::new(16, 16));
    let actual = renderer.capture_frame(|r| desktop.render(r));
    assert_eq!(actual.pixel(8, 8), 0xff123456);
    let texture = shared.texture(&mut renderer).unwrap();
    secure.set_blocked(true);
    secure.set_covered(true, true);
    let now = monotonic_now() as f64 / 1_000_000.;
    let before = secure.sample(now, 16.);
    assert!(before.backdrop > 0. && before.backdrop < 0.1);
    assert!(!secure.is_settled(now));
    let after = secure.sample(now + 360., 16.);
    assert_eq!(after.backdrop, 1.);
    assert!(secure.is_settled(now + 360.));
    secure.finish_transition();
    secure.set_covered(false, true);
    let first = monotonic_now() as f64 / 1_000_000.;
    secure.sample(first, 16.);
    let lift = secure.sample(first + 100., 16.);
    assert!(lift.panel_scale > 1. && lift.panel_opacity < lift.backdrop);
    assert!(!secure.is_settled(first + 100.));
    assert_eq!(secure.sample(first + 300., 16.).backdrop, 0.);
    secure.set_covered(true, true);
    let late = monotonic_now() as f64 / 1_000_000. + 1000.;
    assert_eq!(secure.sample(late, 16.).backdrop, 1.);
    assert!(secure.is_settled(late));
    secure.finish_transition();
    let actual = renderer.capture_frame(|r| root.with(|n| n.render(r)).unwrap());
    assert_eq!(actual.pixel(8, 8), 0xff123456);
    assert!(Rc::ptr_eq(
        &texture,
        &shared.texture(&mut renderer).unwrap()
    ));
    secure.set_blocked(false);
    assert!(Rc::ptr_eq(
        &texture,
        &shared.texture(&mut renderer).unwrap()
    ));
    // Direct secure fallback uses the Toolkit bitmap decoder or premultiplied colour.
    let plain = dir.0.join("plain.conf");
    fs::write(
        &plain,
        "[Appearance]\nBackgroundType=1\nBackgroundColor=#80336699\n",
    )
    .unwrap();
    secure.set_picture_loader(None);
    secure.set_settings_file(plain, false);
    secure.set_blocked(true);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !secure.is_wallpaper_ready() {
        main.event_loop().dispatch().unwrap();
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(secure.wallpaper_image("panel").pixel(4, 4), 0x801a334d);
    assert!(secure.wallpaper_picture("panel").is_none());
}

#[test]
fn native_regional_draw_opaque_union_keeps_uploaded_shm_and_repairs_reveal() {
    use lawn_compositor::{
        render::{damage::physical_damage_region, egl_renderer::SceneRenderTarget},
        scene::surface_node::SurfaceTexture,
    };

    // Mesa pbuffer reports buffer-age zero. Like the existing sparse scissors
    // fixture, inject a retained-image age-one target while using the real
    // EGL drawing, texture upload, release, scissors and pixel readback path.
    struct RetainedTarget {
        inner: EglRenderTarget,
        damage: Option<Region>,
    }
    impl SceneRenderTarget for RetainedTarget {
        fn size(&self) -> Size {
            self.inner.size()
        }
        fn make_current_for_probe(&self, context: &EglContext) -> bool {
            context.make_current(Some(self.inner.surface())).is_ok()
        }
        fn begin_frame(&mut self, context: &EglContext) -> bool {
            self.damage = None;
            self.inner.begin_frame(context).is_ok()
        }
        fn damage_prepared(&self) -> bool {
            self.damage.is_some()
        }
        fn prepare_damage(&mut self, damage: &Region, _: &[Rect], _: &OutputRenderContext) -> Rect {
            self.damage = Some(damage.clone());
            Rect::from(self.inner.size())
        }
        fn prepare_damage_region(
            &mut self,
            damage: &Region,
            samples: &[Rect],
            context: &OutputRenderContext,
            sparse: bool,
        ) -> Region {
            assert!(sparse && samples.is_empty());
            self.damage = Some(damage.clone());
            physical_damage_region(damage, context, self.inner.size())
        }
        fn invalidate(&mut self) {
            self.inner.invalidate();
        }
    }

    let size = Size::new(32, 16);
    let scene = Scene::default();
    scene.set_size(size);
    let egl = EglContext::create_surfaceless(8).unwrap();
    let target = Rc::new(RefCell::new(RetainedTarget {
        inner: EglRenderTarget::create_pbuffer(&egl, size).unwrap(),
        damage: None,
    }));
    let mut renderer = EglRenderer::new(egl.clone());
    let output = OutputRenderContext {
        output_id: "regional-shm".into(),
        logical_viewport: Rect::from(size),
        native_target_size: size,
        ..Default::default()
    };
    renderer.set_output_context(output.clone());
    assert!(renderer.begin_frame(target.clone()));
    let mut tree = SurfaceHierarchy::with_surface_container(scene.root());
    let lower = tree.create_surface();
    let left = tree.create_surface();
    let right = tree.create_surface();
    let rgba = |size: Size, bgra: [u8; 4]| {
        native_pixel_buffer(
            size,
            size.width * 4,
            0,
            &pixels_with_stride(size, size.width * 4, bgra),
        )
        .0
    };
    // Two overlapping opaque siblings jointly cover the viewport; neither
    // alone can obscure the complete lower client. All three use native SHM.
    for (id, position, extent, pixel) in [
        (lower, Point::default(), size, [0, 0, 255, 255]),
        (left, Point::default(), Size::new(16, 16), [255, 0, 0, 255]),
        (right, Point::new(8, 0), Size::new(24, 16), [0, 255, 0, 255]),
    ] {
        tree.set_surface_position(id, position);
        tree.surface_mut(id)
            .unwrap()
            .set_opaque_region(&Region::from(Rect::from(extent)));
        let buffer = rgba(extent, pixel);
        attach(&mut tree, id, &buffer);
        assert!(tree.update_surface_texture(id, &mut renderer));
        assert!(buffer.buffer().is_released());
        assert!(surface_node(&tree, id).is_opaque());
        assert!(matches!(
            surface_node(&tree, id).texture(),
            Some(SurfaceTexture::Copied(_))
        ));
    }
    let check = |renderer: &mut EglRenderer, damage: Region, points: &[(i32, u32)]| {
        scene.render(renderer);
        assert!(!renderer.frame_failed());
        assert_eq!(target.borrow().damage.as_ref(), Some(&damage));
        let partial = native_output_bitmap(&egl, size);
        let complete = renderer.capture_frame(|r| scene.render(r));
        assert_eq!(
            partial.bits(),
            complete.bits(),
            "retained repair differs from full capture"
        );
        for &(x, pixel) in points {
            assert_eq!(partial.pixel(x, 8), pixel, "pixel at {x}");
        }
        renderer.cancel_frame();
    };
    check(
        &mut renderer,
        Region::from(Rect::from(size)),
        &[(2, 0xff0000ff), (12, 0xff00ff00), (31, 0xff00ff00)],
    );

    assert!(renderer.begin_frame(target.clone()));
    let yellow = rgba(size, [0, 255, 255, 255]);
    let release = Rc::new(Cell::new(0));
    yellow.buffer().set_release_callback({
        let release = release.clone();
        move || release.set(release.get() + 1)
    });
    let copied = surface_node(&tree, lower).texture().unwrap();
    let s = tree.surface_mut(lower).unwrap();
    s.attach(Some(&yellow), Point::default());
    s.damage_buffer(Rect::from(size));
    tree.commit(lower);
    // The scheduling query occurs before upload. It must remain conservative
    // and cannot make the newly attached wl_buffer wait behind two covers.
    assert!(scene.has_damage(&output));
    assert_eq!(release.get(), 0);
    assert!(tree.update_surface_texture(lower, &mut renderer));
    assert_eq!(release.get(), 1);
    assert!(std::ptr::eq(
        copied.texture(),
        surface_node(&tree, lower).texture().unwrap().texture()
    ));
    check(
        &mut renderer,
        Region::default(),
        &[(2, 0xff0000ff), (12, 0xff00ff00), (31, 0xff00ff00)],
    );

    // A real nonempty upper-client repaint must remain pixel-identical
    // even when the stable two-cover proof elides lower texture sampling.
    assert!(renderer.begin_frame(target.clone()));
    let right_size = Size::new(24, 16);
    let cyan = rgba(right_size, [255, 255, 0, 255]);
    let s = tree.surface_mut(right).unwrap();
    s.attach(Some(&cyan), Point::default());
    s.damage_buffer(Rect::from(right_size));
    tree.commit(right);
    assert!(scene.has_damage(&output));
    assert!(tree.update_surface_texture(right, &mut renderer));
    assert!(cyan.buffer().is_released());
    check(
        &mut renderer,
        Region::from(Rect::new(8, 0, 24, 16)),
        &[(2, 0xff0000ff), (12, 0xff00ffff), (31, 0xff00ffff)],
    );

    assert!(renderer.begin_frame(target.clone()));
    tree.set_surface_position(right, Point::new(24, 0));
    assert!(scene.has_damage(&output));
    // Old and new cover bounds remain damage, including areas still covered.
    check(
        &mut renderer,
        Region::from(Rect::new(8, 0, 24, 16)),
        &[(2, 0xff0000ff), (20, 0xffffff00), (31, 0xff00ffff)],
    );

    assert!(renderer.begin_frame(target.clone()));
    let magenta = rgba(size, [255, 0, 255, 255]);
    let s = tree.surface_mut(lower).unwrap();
    s.attach(Some(&magenta), Point::default());
    s.damage_buffer(Rect::from(size));
    tree.commit(lower);
    assert!(scene.has_damage(&output));
    assert!(tree.update_surface_texture(lower, &mut renderer));
    assert!(magenta.buffer().is_released());
    // No bounding-box shortcut: only the actual uncovered gap is repaired.
    check(
        &mut renderer,
        Region::from(Rect::new(16, 0, 8, 16)),
        &[(2, 0xff0000ff), (20, 0xffff00ff), (31, 0xff00ffff)],
    );
}

#[test]
fn visible_off_output_still_releases_copy_while_hidden_debt_waits_for_demand() {
    let scene = Scene::default();
    scene.set_size(Size::new(64, 64));
    let mut tree = SurfaceHierarchy::with_surface_container(scene.root());
    let visible = tree.create_surface();
    tree.set_surface_position(visible, Point::new(1024, 0));
    let hidden = tree.create_surface();
    tree.set_hidden(hidden, true);
    let (off_output, _) = buffer(Size::new(4, 4), 0x31);
    let (deferred, _) = buffer(Size::new(4, 4), 0x52);
    attach(&mut tree, visible, &off_output);
    attach(&mut tree, hidden, &deferred);
    assert!(tree.effectively_visible(visible));
    assert!(
        !tree
            .surface_node(visible)
            .unwrap()
            .with(|node| node.absolute_geometry().intersects(Rect::new(0, 0, 64, 64)))
            .unwrap()
    );
    assert!(!tree.can_defer_texture_upload(visible));
    assert!(tree.can_defer_texture_upload(hidden));

    // Outside the current output is NOT permission to retain an otherwise
    // visible client's storage. A later head may never render. Only the
    // original mapped-hidden, unshared copied attachment may wait.
    let mut renderer = UploadRecorder::default();
    tree.update_surface_textures(&mut renderer, None);
    assert_eq!(renderer.creates.len(), 1);
    assert_eq!(renderer.creates[0].3, 0x31);
    assert!(off_output.buffer().is_released());
    assert!(!deferred.buffer().is_released());

    // Another output render must not repeat the already-applied copy. A
    // real extra-visibility consumer can independently require hidden debt.
    let selected = tree.surface_node(hidden).unwrap();
    tree.update_surface_textures(&mut renderer, Some(&|node| node == &selected));
    assert_eq!(renderer.creates.len(), 2);
    assert_eq!(renderer.creates[1].3, 0x52);
    assert!(deferred.buffer().is_released());
    tree.update_surface_textures(&mut renderer, None);
    assert_eq!(renderer.creates.len(), 2);
    assert!(renderer.updates.is_empty());
}

#[test]
fn actual_upload_work_counts_transactions_not_backend_bytes() {
    use lawn_compositor::compositor::texture_upload::TextureUploadWork;

    let scene = Scene::default();
    let output = Size::new(16, 16);
    scene.set_size(output);
    let mut tree = SurfaceHierarchy::with_surface_container(scene.root());
    let (_context, _target, mut renderer) = native_renderer(output);
    let size = Size::new(4, 4);
    let check = |tree: &SurfaceHierarchy, examined, accepted, deferred, coalesced, pending| {
        assert_eq!(
            tree.texture_upload_work(),
            TextureUploadWork {
                indexed_examined: examined,
                copied_storage_transactions_accepted: accepted,
                deferral_decisions: deferred,
                coalesced_applied_updates: coalesced,
                pending,
            }
        );
    };
    // Empty and clean surface IDs are not examined by an upload pass.
    for _ in 0..64 {
        tree.create_surface();
    }
    tree.update_surface_textures(&mut renderer, None);
    check(&tree, 0, 0, 0, 0, 0);

    let visible = tree.create_surface();
    let (superseded, _) = buffer(size, 0x21);
    let (newest, _) = buffer(size, 0x43);
    attach(&mut tree, visible, &superseded);
    attach(&mut tree, visible, &newest);
    assert!(superseded.buffer().is_released());
    assert!(!newest.buffer().is_released());
    check(&tree, 0, 0, 0, 1, 1);
    tree.update_surface_textures(&mut renderer, None);
    assert!(newest.buffer().is_released());
    check(&tree, 1, 1, 0, 1, 0);

    let hidden = tree.create_surface();
    tree.set_hidden(hidden, true);
    let (superseded, _) = buffer(size, 0x12);
    let (newest, _) = buffer(size, 0x34);
    attach(&mut tree, hidden, &superseded);
    attach(&mut tree, hidden, &newest);
    assert!(superseded.buffer().is_released());
    check(&tree, 1, 1, 0, 2, 1);
    // Each real reconsideration is counted, not a pretend new transfer.
    tree.update_surface_textures(&mut renderer, None);
    tree.update_surface_textures(&mut renderer, None);
    assert!(!newest.buffer().is_released());
    check(&tree, 3, 1, 2, 2, 1);
    let selected = tree.surface_node(hidden).unwrap();
    tree.update_surface_textures(&mut renderer, Some(&|node| node == &selected));
    assert!(newest.buffer().is_released());
    check(&tree, 4, 2, 2, 2, 0);

    // Null clears consume a transaction but not a copied-storage update.
    tree.surface_mut(visible)
        .unwrap()
        .attach(None, Point::default());
    tree.commit(visible);
    check(&tree, 4, 2, 2, 2, 1);
    tree.update_surface_textures(&mut renderer, None);
    assert!(surface_node(&tree, visible).texture().is_none());
    check(&tree, 5, 2, 2, 2, 0);

    // An explicit source upload is accepted once, without an indexed visit.
    let red = native_pixel_buffer(
        size,
        size.width * 4,
        0,
        &pixels_with_stride(size, size.width * 4, [0, 0, 255, 255]),
    )
    .0;
    attach(&mut tree, visible, &red);
    assert!(tree.update_surface_texture(visible, &mut renderer));
    assert!(red.buffer().is_released());
    check(&tree, 5, 3, 2, 2, 0);

    // The new compatible attachment has no damage. Its accepted transaction
    // is NOT evidence of any GPU transfer; the actual GLES pixels stay red.
    let blue = native_pixel_buffer(
        size,
        size.width * 4,
        0,
        &pixels_with_stride(size, size.width * 4, [255, 0, 0, 255]),
    )
    .0;
    attach(&mut tree, visible, &blue);
    assert!(tree.surface(visible).unwrap().damage_region().is_empty());
    tree.update_surface_textures(&mut renderer, None);
    assert!(blue.buffer().is_released());
    check(&tree, 6, 4, 2, 2, 0);
    let retained = surface_node(&tree, visible).texture().unwrap();
    let pixels =
        renderer.capture_frame(|r| r.draw_texture(retained.texture(), Rect::from(size), 1.));
    assert_eq!(pixels.pixel(1, 1), 0xffff0000);

    // Actual guarded SHM failure does not get an acceptance credit.
    let faulted = tree.create_surface();
    let (bad, file) = buffer(size, 0x55);
    attach(&mut tree, faulted, &bad);
    file.set_len(0).unwrap();
    tree.update_surface_textures(&mut renderer, None);
    assert!(bad.buffer().is_released());
    assert!(surface_node(&tree, faulted).texture().is_none());
    check(&tree, 7, 4, 2, 2, 0);

    let (retiring, _) = buffer(size, 0x78);
    attach(&mut tree, hidden, &retiring);
    check(&tree, 7, 4, 2, 2, 1);
    tree.destroy_surface(hidden);
    assert!(retiring.buffer().is_released());
    tree.update_surface_textures(&mut renderer, None);
    check(&tree, 7, 4, 2, 2, 0);
    renderer.cancel_frame();
}
