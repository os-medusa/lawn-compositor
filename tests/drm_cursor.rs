// Copyright 2014 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/ozone/platform/drm/gpu/hardware_display_controller.cc
//           (SetCursor, MoveCursor, NextCursorBuffer)
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use lawn_compositor::{
    backend::drm::{
        drm_cursor::DrmCursor,
        drm_device_api::DrmCursorDevice,
        dumb_buffer::{DumbBufferInfo, DumbBufferStorage},
    },
    render::color_transform::ColorTransform,
};
use lawn_toolkit::base::geometry::{Point, Size};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::Rc,
};
const CRTC: u32 = 7;
type Bytes = Rc<RefCell<Vec<u8>>>;
type Buffers = Rc<RefCell<BTreeMap<u32, Bytes>>>;
struct Storage {
    info: DumbBufferInfo,
    bytes: Bytes,
    all: Buffers,
    map_success: bool,
}
impl DumbBufferStorage for Storage {
    fn info(&self) -> DumbBufferInfo {
        self.info
    }
    fn with_mapping(&mut self, write: &mut dyn FnMut(&mut [u8]) -> bool) -> bool {
        self.map_success && write(&mut self.bytes.borrow_mut())
    }
}
impl Drop for Storage {
    fn drop(&mut self) {
        self.all.borrow_mut().remove(&self.info.handle);
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
struct CursorSet {
    crtc: u32,
    handle: u32,
    size: Size,
    hotspot: Point,
}
struct Fake {
    max: Cell<Size>,
    waiting: Cell<bool>,
    fail_alloc_at: Cell<u32>,
    fail_map_at: Cell<u32>,
    allocs: Cell<u32>,
    reject: Cell<bool>,
    buffers: Buffers,
    sets: RefCell<Vec<CursorSet>>,
    moves: RefCell<Vec<(u32, Point)>>,
}
impl Default for Fake {
    fn default() -> Self {
        Self {
            max: Cell::new(Size::new(64, 64)),
            waiting: false.into(),
            fail_alloc_at: 0.into(),
            fail_map_at: 0.into(),
            allocs: 0.into(),
            reject: false.into(),
            buffers: Rc::default(),
            sets: RefCell::default(),
            moves: RefCell::default(),
        }
    }
}
impl DrmCursorDevice for Fake {
    fn max_cursor_size(&self) -> Size {
        self.max.get()
    }
    fn cursor_waits_for_flips(&self) -> bool {
        self.waiting.get()
    }
    fn create_cursor_buffer(&self, size: Size) -> Option<Box<dyn DumbBufferStorage>> {
        let handle = self.allocs.get() + 1;
        self.allocs.set(handle);
        if handle == self.fail_alloc_at.get() {
            return None;
        }
        // A deliberately padded native pitch and allocation.
        let stride = size.width as u32 * 4 + 16;
        let len = (stride * size.height as u32 + 32) as usize;
        let bytes = Rc::new(RefCell::new(vec![0xab; len]));
        self.buffers.borrow_mut().insert(handle, bytes.clone());
        Some(Box::new(Storage {
            info: DumbBufferInfo {
                handle,
                stride,
                size: len as u64,
            },
            bytes,
            all: self.buffers.clone(),
            map_success: handle != self.fail_map_at.get(),
        }))
    }
    fn set_cursor(&self, crtc: u32, handle: u32, size: Size, hotspot: Point) -> bool {
        self.sets.borrow_mut().push(CursorSet {
            crtc,
            handle,
            size,
            hotspot,
        });
        !self.reject.get()
    }
    fn move_cursor(&self, crtc: u32, position: Point) -> bool {
        self.moves.borrow_mut().push((crtc, position));
        true
    }
}
impl Fake {
    fn new() -> Rc<Self> {
        Rc::new(Self::default())
    }
    fn cursor(self: &Rc<Self>) -> DrmCursor {
        DrmCursor::create(self.clone(), CRTC).unwrap()
    }
    fn last(&self) -> CursorSet {
        *self.sets.borrow().last().unwrap()
    }
    fn last_move(&self) -> Point {
        let (crtc, pos) = *self.moves.borrow().last().unwrap();
        assert_eq!(crtc, CRTC);
        pos
    }
    fn shown(&self) -> Vec<u8> {
        self.buffers.borrow()[&self.last().handle].borrow().clone()
    }
}
fn image() -> Vec<u8> {
    vec![255; 24 * 24 * 4]
}
fn set(cursor: &mut DrmCursor, pixels: &[u8], hotspot: Point) -> bool {
    cursor.set_image(pixels, Size::new(24, 24), 96, hotspot)
}
#[test]
fn device_without_cursor_plane_or_crtc_refuses() {
    let f = Fake::new();
    assert!(DrmCursor::create(f.clone(), 0).is_none());
    f.max.set(Size::new(0, 0));
    assert!(DrmCursor::create(f.clone(), CRTC).is_none());
    assert_eq!(f.allocs.get(), 0);
}
#[test]
fn failed_allocations_or_maps_release_both_buffers() {
    for map in [false, true] {
        for n in [1, 2] {
            let f = Fake::new();
            if map {
                f.fail_map_at.set(n);
            } else {
                f.fail_alloc_at.set(n);
            }
            assert!(DrmCursor::create(f.clone(), CRTC).is_none());
            assert!(f.buffers.borrow().is_empty());
        }
    }
}
#[test]
fn both_buffers_release_and_hide_at_destruction() {
    let f = Fake::new();
    {
        let mut cursor = f.cursor();
        assert_eq!(f.buffers.borrow().len(), 2);
        assert!(
            f.buffers
                .borrow()
                .values()
                .all(|b| b.borrow().iter().all(|x| *x == 0))
        );
        assert!(set(&mut cursor, &image(), Point::default()));
    }
    assert!(f.buffers.borrow().is_empty());
    assert_eq!(f.last().handle, 0);
}
#[test]
fn image_uploads_with_plane_maximum_and_hotspot() {
    let f = Fake::new();
    let mut c = f.cursor();
    assert!(set(&mut c, &image(), Point::new(5, 3)));
    assert!(c.is_visible());
    let last = f.last();
    assert_eq!(last.crtc, CRTC);
    assert_ne!(last.handle, 0);
    assert_eq!(last.size, f.max.get());
    assert_eq!(last.hotspot, Point::new(5, 3));
}
#[test]
fn pointer_position_subtracts_hotspot() {
    let f = Fake::new();
    let mut c = f.cursor();
    assert!(set(&mut c, &image(), Point::new(5, 3)));
    c.move_to(Point::new(100, 90));
    assert_eq!(f.last_move(), Point::new(95, 87));
}
#[test]
fn image_change_repositions_for_new_hotspot() {
    let f = Fake::new();
    let mut c = f.cursor();
    let pixels = image();
    assert!(set(&mut c, &pixels, Point::new(5, 3)));
    c.move_to(Point::new(100, 90));
    assert!(set(&mut c, &pixels, Point::new(2, 1)));
    assert_eq!(f.last_move(), Point::new(98, 89));
}
#[test]
fn first_image_does_not_move_previous_masters_cursor() {
    let f = Fake::new();
    let mut c = f.cursor();
    assert!(set(&mut c, &image(), Point::default()));
    assert!(f.moves.borrow().is_empty());
    c.move_to(Point::new(20, 40));
    assert_eq!(f.last_move(), Point::new(20, 40));
}
#[test]
fn consecutive_images_alternate_without_overwriting_front() {
    let f = Fake::new();
    let mut c = f.cursor();
    let mut pixels = image();
    assert!(set(&mut c, &pixels, Point::default()));
    let first = f.last().handle;
    let old = f.shown();
    pixels[0] = 0;
    assert!(set(&mut c, &pixels, Point::default()));
    assert_ne!(f.last().handle, first);
    assert_eq!(*f.buffers.borrow()[&first].borrow(), old);
    pixels[0] = 1;
    assert!(set(&mut c, &pixels, Point::default()));
    assert_eq!(f.last().handle, first);
}
#[test]
fn identical_visible_image_does_not_reprogram_plane() {
    let f = Fake::new();
    let mut c = f.cursor();
    let pixels = image();
    assert!(set(&mut c, &pixels, Point::new(5, 3)));
    let calls = f.sets.borrow().len();
    assert!(set(&mut c, &pixels, Point::new(5, 3)));
    assert_eq!(f.sets.borrow().len(), calls);
    assert!(set(&mut c, &pixels, Point::new(4, 3)));
    assert_eq!(f.sets.borrow().len(), calls + 1);
    c.hide();
    assert!(set(&mut c, &pixels, Point::new(4, 3)));
    assert_eq!(f.sets.borrow().len(), calls + 3);
    assert!(c.is_visible());
}
#[test]
fn cursor_tint_scales_bgr_bytes_preserving_alpha() {
    let f = Fake::new();
    let mut c = f.cursor();
    let pixels = [200, 100, 40, 255];
    assert!(c.set_image(&pixels, Size::new(1, 1), 4, Point::default()));
    assert_eq!(&f.shown()[..4], &pixels);
    c.set_tint(ColorTransform {
        red: 1.,
        green: 0.5,
        blue: 0.25,
    });
    assert_eq!(f.sets.borrow().len(), 2);
    assert_eq!(&f.shown()[..4], &[50, 50, 40, 255]);
    c.hide();
    c.set_tint(ColorTransform::default());
    assert_eq!(f.sets.borrow().len(), 3);
    assert!(c.set_image(&pixels, Size::new(1, 1), 4, Point::default()));
    assert_eq!(&f.shown()[..4], &pixels);
}
#[test]
fn invalid_size_stride_and_short_slices_are_refused() {
    let f = Fake::new();
    let mut c = f.cursor();
    assert!(!c.set_image(
        &vec![0; 128 * 128 * 4],
        Size::new(128, 128),
        512,
        Point::default()
    ));
    for stride in [-1, 0, 3] {
        assert!(!c.set_image(&[0; 16], Size::new(1, 2), stride, Point::default()));
    }
    assert!(!c.set_image(&[0; 7], Size::new(1, 2), 4, Point::default()));
    assert!(!c.is_visible());
    assert!(f.sets.borrow().is_empty());
}
#[test]
fn driver_rejection_is_not_retried() {
    let f = Fake::new();
    let mut c = f.cursor();
    f.reject.set(true);
    assert!(!set(&mut c, &image(), Point::default()));
    assert!(!set(&mut c, &image(), Point::default()));
    assert_eq!(f.sets.borrow().len(), 1);
    assert!(!c.is_visible());
}
#[test]
fn hide_is_idempotent_and_clears_plane() {
    let f = Fake::new();
    let mut c = f.cursor();
    assert!(set(&mut c, &image(), Point::default()));
    c.hide();
    assert_eq!(f.last().handle, 0);
    assert_eq!(f.last().size, Size::new(-1, -1));
    c.hide();
    assert_eq!(f.sets.borrow().len(), 2);
}
#[test]
fn hidden_move_costs_nothing_but_initial_image_uses_it() {
    let f = Fake::new();
    let mut c = f.cursor();
    c.move_to(Point::new(10, 10));
    assert!(f.moves.borrow().is_empty());
    assert!(set(&mut c, &image(), Point::new(2, 3)));
    assert_eq!(f.last_move(), Point::new(8, 7));
}
#[test]
fn waiting_driver_coalesces_positions_until_flip() {
    let f = Fake::new();
    f.waiting.set(true);
    let mut c = f.cursor();
    assert!(set(&mut c, &image(), Point::new(5, 3)));
    c.set_flip_pending(true);
    c.move_to(Point::new(100, 90));
    c.move_to(Point::new(110, 95));
    assert!(f.moves.borrow().is_empty());
    c.set_flip_pending(false);
    assert_eq!(f.moves.borrow().len(), 1);
    assert_eq!(f.last_move(), Point::new(105, 92));
    c.set_flip_pending(true);
    c.set_flip_pending(false);
    assert_eq!(f.moves.borrow().len(), 1);
    c.move_to(Point::new(120, 100));
    assert_eq!(f.moves.borrow().len(), 2);
}
#[test]
fn waiting_driver_coalesces_images_and_position_until_flip() {
    let f = Fake::new();
    f.waiting.set(true);
    let mut c = f.cursor();
    let mut pixels = image();
    assert!(set(&mut c, &pixels, Point::default()));
    c.move_to(Point::new(100, 90));
    let calls = f.sets.borrow().len();
    let moves = f.moves.borrow().len();
    c.set_flip_pending(true);
    pixels[0] = 0;
    assert!(set(&mut c, &pixels, Point::new(2, 2)));
    assert!(set(&mut c, &pixels, Point::new(5, 3)));
    c.move_to(Point::new(110, 95));
    assert_eq!(f.sets.borrow().len(), calls);
    assert_eq!(f.moves.borrow().len(), moves);
    c.set_flip_pending(false);
    assert_eq!(f.sets.borrow().len(), calls + 1);
    assert_eq!(f.last().hotspot, Point::new(5, 3));
    assert_eq!(f.moves.borrow().len(), moves + 1);
    assert_eq!(f.last_move(), Point::new(105, 92));
}
#[test]
fn waiting_driver_shows_hidden_cursor_immediately() {
    let f = Fake::new();
    f.waiting.set(true);
    let mut c = f.cursor();
    c.set_flip_pending(true);
    assert!(set(&mut c, &image(), Point::default()));
    assert_eq!(f.sets.borrow().len(), 1);
    assert!(c.is_visible());
}
#[test]
fn other_drivers_move_during_flip() {
    let f = Fake::new();
    let mut c = f.cursor();
    assert!(set(&mut c, &image(), Point::default()));
    c.set_flip_pending(true);
    c.move_to(Point::new(100, 90));
    assert_eq!(f.last_move(), Point::new(100, 90));
    c.set_flip_pending(false);
    assert_eq!(f.moves.borrow().len(), 1);
}
#[test]
fn padded_input_and_output_rows_are_copied_exactly() {
    let f = Fake::new();
    let mut c = f.cursor();
    let bytes = [1, 2, 3, 4, 0xff, 0xff, 0xff, 0xff, 5, 6, 7, 8];
    assert!(c.set_image(&bytes, Size::new(1, 2), 8, Point::default()));
    let shown = f.shown();
    let stride = 64 * 4 + 16;
    assert_eq!(&shown[0..4], &bytes[0..4]);
    assert_eq!(&shown[stride..stride + 4], &bytes[8..12]);
    assert!(shown[4..stride].iter().all(|b| *b == 0));
    assert!(shown[stride + 4..].iter().all(|b| *b == 0));
}
