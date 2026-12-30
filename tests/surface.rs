// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Adapted from chromium/src/components/exo/surface_unittest.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

use lawn_compositor::{
    compositor::{
        buffer::{BufferRelease, ReleaseDelivery},
        shm_pool::ShmPool,
        surface::{Surface, SurfaceBuffer, TextureUpdate, UploadBuffer},
        surface_mapping::{NO_SIZE, Transform},
    },
    render::{sync_fence::SyncFence, texture::PixelFormat},
};
use lawn_toolkit::base::{
    geometry::{Point, Rect, RectF, Size},
    region::Region,
};
use std::{
    cell::{Cell, RefCell},
    fs::File,
    io::Write,
    os::unix::net::UnixStream,
    rc::Rc,
};

#[allow(unsafe_code)]
fn make_buffer(size: Size, format: PixelFormat) -> (Rc<dyn SurfaceBuffer>, File) {
    use std::os::fd::FromRawFd;
    let fd = unsafe { libc::memfd_create(c"surface-test".as_ptr(), libc::MFD_CLOEXEC) };
    assert!(fd >= 0);
    let file = unsafe { File::from_raw_fd(fd) };
    let bytes = size.width * size.height * 4;
    file.set_len(bytes as u64).unwrap();
    let pool = ShmPool::create(file.try_clone().unwrap().into(), bytes).unwrap();
    (
        Rc::new(pool.create_buffer(size, 0, size.width * 4, format).unwrap()),
        file,
    )
}

fn buffer(w: i32, h: i32) -> Rc<dyn SurfaceBuffer> {
    make_buffer(Size::new(w, h), PixelFormat::Bgra8888).0
}
fn attach(surface: &mut Surface, b: &Rc<dyn SurfaceBuffer>) {
    surface.attach(Some(b), Point::default());
}
fn upload(surface: &mut Surface) -> UploadBuffer {
    match surface.begin_texture_update() {
        TextureUpdate::Upload(u) => u,
        _ => panic!("expected new attachment upload"),
    }
}

#[allow(unsafe_code)]
fn consume(upload: UploadBuffer) -> u8 {
    let mut value = 0;
    assert_eq!(
        upload.buffer().with_pixel_access(&mut |ptr, len| {
            assert!(len > 0);
            // SAFETY: ShmBuffer's scoped access owns the mapping; test initializes the file.
            value = unsafe { ptr.read() };
        }),
        Some(true)
    );
    upload
        .buffer()
        .buffer()
        .on_contents_consumed(SyncFence::default());
    value
}

#[test]
fn attach_is_pending_until_commit_and_offset_takes_effect() {
    let mut surface = Surface::default();
    let b = buffer(64, 32);
    surface.attach(Some(&b), Point::new(4, -8));
    assert!(surface.has_pending_attached_buffer());
    assert!(surface.buffer().is_none());
    assert_eq!(surface.offset(), Point::default());
    assert!(!surface.has_contents());
    assert_eq!(b.buffer().attach_count(), 0);
    surface.commit();
    assert!(!surface.has_pending_attached_buffer());
    assert!(Rc::ptr_eq(&b, &surface.buffer().unwrap()));
    assert_eq!(surface.buffer_size(), Size::new(64, 32));
    assert_eq!(surface.offset(), Point::new(4, -8));
    assert_eq!(b.buffer().attach_count(), 1);
    surface.commit();
    assert_eq!(surface.offset(), Point::new(4, -8));
    assert_eq!(b.buffer().attach_count(), 1);
}

#[test]
fn damage_is_pending_until_commit() {
    let mut surface = Surface::default();
    let a = Rect::new(0, 0, 10, 10);
    let b = Rect::new(20, 20, 10, 10);
    surface.damage(a);
    assert_eq!(*surface.pending_damage(), Region::from(a));
    assert!(surface.damage_region().is_empty());
    surface.damage(b);
    assert_eq!(surface.pending_damage().rect_count(), 2);
    surface.commit();
    assert!(surface.pending_damage().is_empty());
    assert_eq!(surface.damage_region(), Region::from(a) + Region::from(b));
}

#[test]
fn buffer_damage_and_mapping_are_pending_until_commit() {
    let mut surface = Surface::default();
    let b = buffer(64, 64);
    attach(&mut surface, &b);
    surface.set_buffer_scale(2);
    surface.damage_buffer(Rect::new(8, 16, 16, 32));
    assert_eq!(surface.mapping().buffer_scale, 1);
    surface.commit();
    assert_eq!(surface.content_size(), Size::new(32, 32));
    assert_eq!(
        surface.damage_region(),
        Region::from(Rect::new(4, 8, 8, 16))
    );
    consume(upload(&mut surface));
    assert!(surface.damage_region().is_empty());
    surface.set_buffer_transform(Transform::Rotate270);
    assert_eq!(surface.mapping().buffer_transform, Transform::Normal);
    surface.commit();
    assert_eq!(surface.mapping().buffer_transform, Transform::Rotate270);
}

#[test]
fn buffer_replacement_without_attach_and_null_attach() {
    let mut surface = Surface::default();
    let first = buffer(16, 16);
    let second = buffer(32, 8);
    attach(&mut surface, &first);
    surface.commit();
    attach(&mut surface, &second);
    assert!(Rc::ptr_eq(&surface.buffer().unwrap(), &first));
    surface.commit();
    assert!(Rc::ptr_eq(&surface.buffer().unwrap(), &second));
    assert_eq!(surface.content_size(), Size::new(32, 8));
    assert_eq!(first.buffer().attach_count(), 0);
    assert!(first.buffer().is_released());
    surface.commit();
    assert!(Rc::ptr_eq(&surface.buffer().unwrap(), &second));
    consume(upload(&mut surface));
    assert!(second.buffer().is_released());
    surface.attach(None, Point::default());
    assert!(surface.has_contents());
    surface.commit();
    assert_eq!(surface.buffer_size(), NO_SIZE);
    assert!(surface.buffer().is_none());
    assert_eq!(second.buffer().attach_count(), 0);
    assert!(matches!(
        surface.begin_texture_update(),
        TextureUpdate::Clear
    ));
}

#[test]
fn regions_are_copied_and_pending_until_commit() {
    let mut surface = Surface::default();
    let mut opaque = Region::from(Rect::new(0, 0, 10, 10));
    let input = Region::from(Rect::new(2, 2, 4, 4));
    surface.set_opaque_region(&opaque);
    surface.set_input_region(&input);
    assert!(surface.opaque_region().is_empty());
    assert!(surface.input_region().is_none());
    opaque += Region::from(Rect::new(100, 100, 10, 10));
    surface.commit();
    assert_eq!(
        *surface.opaque_region(),
        Region::from(Rect::new(0, 0, 10, 10))
    );
    assert_eq!(surface.input_region(), Some(&input));
}

#[test]
fn fully_opaque_needs_whole_content_and_alpha_free_is_opaque() {
    let mut surface = Surface::default();
    let b = buffer(64, 32);
    attach(&mut surface, &b);
    surface.commit();
    assert!(!surface.is_fully_opaque());
    surface.set_opaque_region(&Region::from(Rect::new(0, 0, 10, 10)));
    surface.commit();
    assert!(!surface.is_fully_opaque());
    let full = Region::from(Rect::new(0, 0, 64, 16)) + Region::from(Rect::new(0, 16, 64, 16));
    surface.set_opaque_region(&full);
    surface.commit();
    assert!(surface.is_fully_opaque());
    surface.set_opaque_region(&(full - Region::from(Rect::new(30, 14, 4, 4))));
    surface.commit();
    assert!(!surface.is_fully_opaque());
    surface.set_opaque_region(&Region::from(Rect::new(-10, -10, 200, 200)));
    surface.commit();
    assert!(surface.is_fully_opaque());
    surface.set_opaque_region(&Region::default());
    let bgrx = make_buffer(Size::new(16, 16), PixelFormat::Bgrx8888).0;
    attach(&mut surface, &bgrx);
    surface.commit();
    assert!(surface.is_fully_opaque());
}

#[test]
fn empty_input_region_is_distinct_from_none_and_external_region_clips() {
    let mut surface = Surface::default();
    let b = buffer(16, 16);
    attach(&mut surface, &b);
    surface.commit();
    assert!(surface.hit_test(Point::new(15, 15)));
    assert!(!surface.hit_test(Point::new(16, 15)));
    surface.set_input_region(&Region::default());
    surface.commit();
    assert!(surface.input_region().unwrap().is_empty());
    assert!(!surface.hit_test(Point::new(1, 1)));
    surface.reset_input_region();
    surface.commit();
    assert!(surface.input_region().is_none());
    surface.set_external_input_region(Some(Region::from(Rect::new(4, 4, 4, 4))));
    assert!(surface.hit_test(Point::new(4, 4)));
    assert!(!surface.hit_test(Point::new(8, 8)));
}

#[test]
fn frame_callbacks_belong_to_next_commit_and_fire_only_on_presentation() {
    let mut surface = Surface::default();
    let fired = Rc::new(RefCell::new(Vec::new()));
    let record = fired.clone();
    surface.request_frame_callback(move |time| record.borrow_mut().push(time));
    assert_eq!(surface.pending_frame_callback_count(), 1);
    assert_eq!(surface.committed_frame_callback_count(), 0);
    surface.commit();
    assert_eq!(surface.pending_frame_callback_count(), 0);
    assert_eq!(surface.committed_frame_callback_count(), 1);
    surface.frame_drawn(1, 0);
    assert!(fired.borrow().is_empty()); // never submitted
    surface.frame_submitted(0, false);
    assert_eq!(surface.in_flight_frame_callback_count(), 1);
    assert!(fired.borrow().is_empty());
    surface.frame_drawn(4242, 0);
    assert_eq!(*fired.borrow(), vec![Some(4242)]);
    surface.frame_drawn(5000, 0);
    assert_eq!(fired.borrow().len(), 1);
}

#[test]
fn destroyed_surface_cancels_pending_cached_committed_and_in_flight_callbacks() {
    let fired = Rc::new(RefCell::new(Vec::new()));
    {
        let mut surface = Surface::default();
        let record = || {
            let fired = fired.clone();
            move |time| fired.borrow_mut().push(time)
        };
        surface.request_frame_callback(record());
        surface.commit();
        surface.frame_submitted(0, false);
        surface.request_frame_callback(record());
        surface.commit();
        surface.request_frame_callback(record());
        surface.cache_commit();
        surface.request_frame_callback(record());
    }
    assert_eq!(*fired.borrow(), vec![None; 4]);
}

#[test]
fn discarded_frame_requeues_ahead_of_next_commit() {
    let mut surface = Surface::default();
    let b = buffer(16, 16);
    attach(&mut surface, &b);
    let fired = Rc::new(RefCell::new(Vec::new()));
    for n in [1, 2] {
        let f = fired.clone();
        surface.request_frame_callback(move |time| f.borrow_mut().push((n, time)));
        surface.commit();
        if n == 1 {
            surface.frame_submitted(1, true);
        }
    }
    surface.frame_discarded(2);
    assert_eq!(surface.in_flight_frame_callback_count(), 1);
    surface.frame_discarded(1);
    assert_eq!(surface.in_flight_frame_callback_count(), 0);
    surface.frame_submitted(2, false);
    assert_eq!(surface.committed_frame_callback_count(), 2);
    surface.frame_submitted(2, true);
    surface.frame_drawn(10, 1);
    assert!(fired.borrow().is_empty());
    surface.frame_drawn(11, 2);
    assert_eq!(*fired.borrow(), vec![(1, Some(11)), (2, Some(11))]);
}

#[test]
fn cached_attachment_keeps_storage_and_newest_state_until_apply() {
    let mut surface = Surface::default();
    let b = buffer(128, 64);
    surface.attach(Some(&b), Point::new(4, 12));
    surface.set_crop(Some(RectF::new(4., 12., 52., 4.)));
    surface.cache_commit();
    assert!(!surface.has_contents());
    assert_eq!(surface.cached_content_size(), Size::new(52, 4));
    surface.set_viewport(Some(Size::new(104, 8)));
    surface.cache_commit();
    assert_eq!(surface.cached_content_size(), Size::new(104, 8));
    assert_eq!(b.buffer().attach_count(), 1);
    surface.apply_cached_state();
    assert_eq!(surface.content_size(), Size::new(104, 8));
    assert_eq!(surface.offset(), Point::new(4, 12));
    assert_eq!(b.buffer().attach_count(), 1);
}

#[test]
fn released_shm_is_not_read_again_without_attachment_and_damage_is_partial() {
    let mut surface = Surface::default();
    let (b, mut file) = make_buffer(Size::new(16, 16), PixelFormat::Bgra8888);
    file.write_all(&[23]).unwrap();
    attach(&mut surface, &b);
    surface.damage(Rect::new(0, 0, 16, 16));
    surface.commit();
    let u = upload(&mut surface);
    assert_eq!(u.damage, Region::from(Rect::new(0, 0, 16, 16)));
    assert_eq!(consume(u), 23);
    assert!(surface.damage_region().is_empty());
    assert!(b.buffer().is_released());
    surface.damage_buffer(Rect::new(4, 5, 2, 3));
    surface.commit();
    assert!(matches!(
        surface.begin_texture_update(),
        TextureUpdate::Unchanged
    ));
    attach(&mut surface, &b);
    surface.commit();
    let u = upload(&mut surface);
    assert_eq!(u.damage, Region::from(Rect::new(4, 5, 2, 3)));
    consume(u);
}

#[test]
fn two_surfaces_pin_shared_buffer_independently() {
    let mut a = Surface::default();
    let mut b = Surface::default();
    let buffer = buffer(16, 16);
    attach(&mut a, &buffer);
    a.commit();
    attach(&mut b, &buffer);
    b.cache_commit();
    consume(upload(&mut a));
    assert!(!buffer.buffer().is_released());
    b.apply_cached_state();
    consume(upload(&mut b));
    assert!(buffer.buffer().is_released());
}

#[test]
fn destroyed_wl_buffer_keeps_pending_upload_then_preserves_content_size() {
    let mut surface = Surface::default();
    let (b, mut file) = make_buffer(Size::new(16, 16), PixelFormat::Bgra8888);
    file.write_all(&[192]).unwrap();
    attach(&mut surface, &b);
    surface.commit();
    drop(b);
    assert_eq!(consume(upload(&mut surface)), 192);
    assert!(surface.buffer().is_none());
    assert!(surface.has_contents());
    assert_eq!(surface.content_size(), Size::new(16, 16));
    surface.commit();
    assert!(matches!(
        surface.begin_texture_update(),
        TextureUpdate::Unchanged
    ));
}

#[test]
fn hidden_upload_deferral_keeps_newest_attachment_and_requires_full_copy() {
    let mut surface = Surface::default();
    let a = buffer(16, 16);
    let b = buffer(32, 16);
    attach(&mut surface, &a);
    surface.commit();
    surface.defer_texture_upload();
    attach(&mut surface, &b);
    surface.damage_buffer(Rect::new(1, 1, 1, 1));
    surface.commit();
    surface.defer_texture_upload();
    assert!(a.buffer().is_released());
    assert!(!b.buffer().is_released());
    let u = upload(&mut surface);
    assert!(Rc::ptr_eq(u.buffer(), &b));
    assert_eq!(u.damage, Region::from(Rect::new(0, 0, 32, 16)));
    consume(u);
    assert!(b.buffer().is_released());
}

#[test]
fn held_commit_preserves_request_snapshot_and_fifo() {
    let mut surface = Surface::default();
    let b = buffer(64, 32);
    let (reader, mut writer) = UnixStream::pair().unwrap();
    attach(&mut surface, &b);
    surface.set_acquire_fence(SyncFence::new(reader.into()));
    surface.set_buffer_scale(2);
    surface.commit();
    assert_eq!(surface.held_commit_count(), 1);
    assert!(!surface.has_contents());
    surface.set_buffer_scale(4);
    surface.commit();
    assert_eq!(surface.held_commit_count(), 2);
    surface.set_buffer_scale(8); // not yet committed
    writer.write_all(&[1]).unwrap();
    surface.apply_ready_commits();
    assert_eq!(surface.held_commit_count(), 0);
    assert_eq!(surface.content_size(), Size::new(16, 8));
    surface.commit();
    assert_eq!(surface.content_size(), Size::new(8, 4));
}

struct Release(Rc<Cell<u32>>);
impl BufferRelease for Release {
    fn signal(&self, _: SyncFence) -> ReleaseDelivery {
        self.0.set(self.0.get() + 1);
        ReleaseDelivery::Accepted
    }
}

#[test]
fn replaced_releases_and_cancelled_held_commit_complete_exactly_once() {
    let first = Rc::new(Cell::new(0));
    let held = Rc::new(Cell::new(0));
    let b = buffer(16, 16);
    {
        let mut surface = Surface::default();
        surface.set_buffer_release(Some(Rc::new(Release(first.clone()))));
        surface.set_buffer_release(Some(Rc::new(Release(held.clone()))));
        assert_eq!(first.get(), 1);
        let (reader, _writer) = UnixStream::pair().unwrap();
        attach(&mut surface, &b);
        surface.set_acquire_fence(SyncFence::new(reader.into()));
        surface.commit();
        assert_eq!(surface.held_commit_count(), 1);
        assert_eq!(held.get(), 0);
        assert_eq!(b.buffer().attach_count(), 1);
    }
    assert_eq!(first.get(), 1);
    assert_eq!(held.get(), 1);
    assert_eq!(b.buffer().attach_count(), 0);
}
