// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use crate::{
    compositor::capture_source::CaptureSource,
    wayland::protocols::image_capture::ImageCaptureManager,
};
use lawn_toolkit::{
    base::{
        event_loop::EventLoop,
        geometry::RectF,
        thread_pool::{Job, ThreadPool},
        timer::Timer,
        transform::AffineTransform,
    },
    ui::{
        bitmap::Bitmap,
        bitmap_painter::{BitmapPainter, CompositionMode},
    },
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::{Rc, Weak},
    sync::OnceLock,
    time::Duration,
};
pub const ATTEMPTS: u32 = 3;
pub const RETRY_DELAY: Duration = Duration::from_millis(50);
pub const TIMEOUT: Duration = Duration::from_millis(3000);
pub fn upright_image(image: Bitmap<'static>, transform: u32) -> Bitmap<'static> {
    if transform == 0 || image.is_null() {
        return image;
    }
    let mut matrix = AffineTransform::default();
    if transform & 4 != 0 {
        matrix.scale(-1., 1.);
    }
    matrix.rotate(f64::from(transform & 3) * 90.);
    let bounds = matrix.map_rect(image.rect());
    let matrix =
        matrix * AffineTransform::from_translate(-f64::from(bounds.x()), -f64::from(bounds.y()));
    let mut result = Bitmap::new(bounds.width(), bounds.height(), image.format());
    result.fill(0);
    let mut painter = BitmapPainter::new(&mut result);
    painter.set_composition_mode(CompositionMode::Source);
    painter.set_transform(kurbo::Affine::new([
        matrix.m11(),
        matrix.m12(),
        matrix.m21(),
        matrix.m22(),
        matrix.dx(),
        matrix.dy(),
    ]));
    painter.draw_bitmap(
        RectF::new(0., 0., f64::from(image.width()), f64::from(image.height())).into(),
        &image,
        false,
    );
    drop(painter);
    result
}
type Done = Box<dyn FnOnce(Vec<Bitmap<'static>>)>;
struct Slot {
    source: Option<Rc<CaptureSource>>,
    attempts: Cell<u32>,
    handle: RefCell<Option<Rc<()>>>,
    retry: Rc<Timer>,
    upright: RefCell<Option<Job>>,
    finished: Cell<bool>,
}
struct Request {
    manager: Weak<ScreenGrabber>,
    id: u64,
    epoch: u64,
    cursor: bool,
    slots: Vec<Slot>,
    images: RefCell<Vec<Bitmap<'static>>>,
    remaining: Cell<usize>,
    done: RefCell<Option<Done>>,
    timeout: Rc<Timer>,
}
pub struct ScreenGrabber {
    capture: Weak<ImageCaptureManager>,
    event_loop: Rc<EventLoop>,
    requests: RefCell<BTreeMap<u64, Rc<Request>>>,
    next: Cell<u64>,
    this: Weak<Self>,
}
impl ScreenGrabber {
    pub fn new(event_loop: &Rc<EventLoop>, capture: &Rc<ImageCaptureManager>) -> Rc<Self> {
        Rc::new_cyclic(|w| Self {
            capture: Rc::downgrade(capture),
            event_loop: event_loop.clone(),
            requests: Default::default(),
            next: Cell::new(1),
            this: w.clone(),
        })
    }
    pub fn grab_outputs(&self, outputs: &[String], cursor: bool, done: Done) {
        self.grab_sources(
            outputs
                .iter()
                .map(|name| Some(ImageCaptureManager::output_source(name)))
                .collect(),
            cursor,
            done,
        );
    }
    pub fn grab_sources(&self, sources: Vec<Option<Rc<CaptureSource>>>, cursor: bool, done: Done) {
        let id = self.next.get();
        self.next.set(id.wrapping_add(1));
        let count = sources.len();
        if count == 0 {
            done(vec![]);
            return;
        }
        let Some(capture) = self.capture.upgrade() else {
            done(vec![Bitmap::default(); count]);
            return;
        };
        let request = Rc::new(Request {
            manager: self.this.clone(),
            id,
            epoch: capture.capture_epoch(),
            cursor,
            slots: sources
                .into_iter()
                .map(|source| Slot {
                    source,
                    attempts: Cell::new(0),
                    handle: Default::default(),
                    retry: Timer::new(&self.event_loop),
                    upright: Default::default(),
                    finished: Cell::new(false),
                })
                .collect(),
            images: RefCell::new(vec![Bitmap::default(); count]),
            remaining: Cell::new(count),
            done: RefCell::new(Some(done)),
            timeout: Timer::new(&self.event_loop),
        });
        self.requests.borrow_mut().insert(id, request.clone());
        let weak = Rc::downgrade(&request);
        request.timeout.set_single_shot(true);
        request.timeout.on_timeout(move |_| {
            if let Some(r) = weak.upgrade() {
                for i in 0..r.slots.len() {
                    r.complete(i, Bitmap::default());
                }
            }
        });
        let _ = request.timeout.start_with(TIMEOUT);
        for i in 0..count {
            let weak = Rc::downgrade(&request);
            request.slots[i].retry.set_single_shot(true);
            request.slots[i].retry.on_timeout(move |_| {
                if let Some(r) = weak.upgrade() {
                    r.ask(i);
                }
            });
            request.ask(i);
        }
    }
}
impl Request {
    fn ask(self: &Rc<Self>, i: usize) {
        let slot = &self.slots[i];
        if slot.finished.get() {
            return;
        }
        let Some(owner) = self.manager.upgrade() else {
            return;
        };
        let Some(capture) = owner
            .capture
            .upgrade()
            .filter(|m| slot.source.is_some() && m.capture_epoch() == self.epoch)
        else {
            self.complete(i, Bitmap::default());
            return;
        };
        slot.attempts.set(slot.attempts.get() + 1);
        let weak = Rc::downgrade(self);
        slot.handle.replace(Some(capture.capture(
            slot.source.clone(),
            self.cursor,
            Box::new(move |image, transform| {
                if let Some(r) = weak.upgrade() {
                    r.received(i, image, transform);
                }
            }),
        )));
    }
    fn received(self: &Rc<Self>, i: usize, image: Bitmap<'static>, transform: u32) {
        let slot = &self.slots[i];
        slot.handle.take();
        if slot.finished.get() {
            return;
        }
        if image.is_null() {
            if slot.attempts.get() >= ATTEMPTS {
                self.complete(i, Bitmap::default());
            } else {
                let _ = slot.retry.start_with(RETRY_DELAY);
            }
            return;
        }
        if transform == 0 {
            self.complete(i, image);
            return;
        }
        let Some(owner) = self.manager.upgrade() else {
            return;
        };
        let weak = Rc::downgrade(self);
        static WORKERS: OnceLock<ThreadPool> = OnceLock::new();
        slot.upright
            .replace(Some(WORKERS.get_or_init(|| ThreadPool::new(1)).run(
                &owner.event_loop,
                move || upright_image(image, transform),
                move |image| {
                    if let Some(r) = weak.upgrade() {
                        r.complete(i, image);
                    }
                },
            )));
    }
    fn complete(self: &Rc<Self>, i: usize, image: Bitmap<'static>) {
        let slot = &self.slots[i];
        if slot.finished.replace(true) {
            return;
        }
        slot.handle.take();
        slot.retry.stop();
        slot.upright.take();
        self.images.borrow_mut()[i] = image;
        self.remaining.set(self.remaining.get() - 1);
        if self.remaining.get() != 0 {
            return;
        }
        self.timeout.stop();
        let Some(owner) = self.manager.upgrade() else {
            return;
        };
        let weak = Rc::downgrade(&owner);
        let id = self.id;
        owner.event_loop.post(move |_| {
            if let Some(s) = weak.upgrade() {
                let removed = s.requests.borrow_mut().remove(&id);
                if let Some(r) = removed
                    && let Some(done) = r.done.take()
                {
                    let images = r.images.take();
                    if s.capture
                        .upgrade()
                        .is_some_and(|m| m.allowed() && m.capture_epoch() == r.epoch)
                    {
                        done(images);
                    } else {
                        done(vec![Bitmap::default(); images.len()]);
                    }
                }
            }
        });
    }
}
