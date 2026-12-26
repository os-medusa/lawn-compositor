// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use crate::clipboard::{
    selection::{DataSource, DataSourceDelegate, SelectionController},
    stored_source::StoredSource,
};
use lawn_toolkit::{
    base::{
        event_loop::EventLoop,
        thread_pool::{Job, ThreadPool},
    },
    ui::bitmap::Bitmap,
};
use std::{
    cell::{Cell, RefCell},
    os::fd::OwnedFd,
    rc::{Rc, Weak},
    sync::OnceLock,
};
pub const MIME: &[u8] = b"image/png";
struct PngSource {
    stored: StoredSource,
    ready: Cell<bool>,
    cancelled: Cell<bool>,
    waiting: RefCell<Vec<OwnedFd>>,
    allowed: Rc<dyn Fn() -> bool>,
    epoch: Rc<dyn Fn() -> u64>,
    initial_epoch: u64,
}
impl PngSource {
    fn permitted(&self) -> bool {
        (self.allowed)() && (self.epoch)() == self.initial_epoch
    }
    fn send_ready(&self, mime: &[u8], fd: OwnedFd) {
        let allowed = self.allowed.clone();
        let epoch = self.epoch.clone();
        let initial = self.initial_epoch;
        self.stored
            .send_guarded(mime, fd, Rc::new(move || allowed() && epoch() == initial));
    }
    fn finish(&self, png: Option<Vec<u8>>) {
        if self.cancelled.get() {
            return;
        }
        self.ready.set(true);
        if (self.allowed)()
            && (self.epoch)() == self.initial_epoch
            && let Some(png) = png.filter(|p| !p.is_empty())
        {
            self.stored
                .payloads
                .borrow_mut()
                .insert(MIME.to_vec(), Rc::from(png));
        }
        for fd in self.waiting.take() {
            if (self.allowed)() && (self.epoch)() == self.initial_epoch {
                self.send_ready(MIME, fd);
            }
        }
    }
}
impl DataSourceDelegate for PngSource {
    fn send(&self, mime: &[u8], fd: OwnedFd) {
        if self.cancelled.get() || !self.permitted() {
            return;
        }
        if self.ready.get() || mime != MIME {
            self.send_ready(mime, fd);
        } else {
            self.waiting.borrow_mut().push(fd);
        }
    }
    fn cancelled(&self) {
        self.cancelled.set(true);
        self.waiting.take();
        self.stored.payloads.borrow_mut().clear();
    }
}
/// Offers image/png immediately; encoding happens on the pinned Toolkit
/// worker. Existing selection owner, not this code, grants clipboard access.
pub struct CaptureClipboard {
    selection: Weak<SelectionController>,
    event_loop: Rc<EventLoop>,
    allowed: Rc<dyn Fn() -> bool>,
    epoch: Rc<dyn Fn() -> u64>,
    encode: RefCell<Option<Job>>,
}
impl CaptureClipboard {
    pub fn new(
        event_loop: &Rc<EventLoop>,
        selection: &Rc<SelectionController>,
        allowed: Rc<dyn Fn() -> bool>,
        epoch: Rc<dyn Fn() -> u64>,
    ) -> Self {
        Self {
            selection: Rc::downgrade(selection),
            event_loop: event_loop.clone(),
            allowed,
            epoch,
            encode: Default::default(),
        }
    }
    pub fn set_image(&self, image: Bitmap<'static>) -> bool {
        if image.is_null() || !(self.allowed)() {
            return false;
        }
        let Some(selection) = self.selection.upgrade() else {
            return false;
        };
        let png = Rc::new(PngSource {
            stored: StoredSource::new(),
            ready: Cell::new(false),
            cancelled: Cell::new(false),
            waiting: Default::default(),
            allowed: self.allowed.clone(),
            epoch: self.epoch.clone(),
            initial_epoch: (self.epoch)(),
        });
        let source = DataSource::new(png.clone());
        source.offer(MIME);
        if !selection.set_source(Some(source)) {
            return false;
        }
        let weak = Rc::downgrade(&png);
        static WORKERS: OnceLock<ThreadPool> = OnceLock::new();
        self.encode
            .replace(Some(WORKERS.get_or_init(|| ThreadPool::new(1)).run(
                &self.event_loop,
                move || image.encode_png(),
                move |data| {
                    if let Some(png) = weak.upgrade() {
                        png.finish(data);
                    }
                },
            )));
        true
    }
}
