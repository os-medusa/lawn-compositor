// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! Nonvisual image data plane from clipboard_picker_view.cpp: source
//! decodePicture, thumbnail, modelChanged pruning, updatePreview. Reuses Bitmap
//! and ThreadPool, not new codecs, drawing code or a different preview cache.
use super::clipboard_store::{ClipboardEntry, ClipboardStore, Kind, read_body};
use lawn_toolkit::{
    base::{
        event_loop::EventLoop,
        geometry::Size,
        signal::Signal,
        thread_pool::{Job, ThreadPool},
    },
    ui::{
        bitmap::{Bitmap, Scaling, scaled_size},
        geometry::SizeF,
    },
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    path::Path,
    rc::{Rc, Weak},
};
const THUMBNAIL_PIXELS: i32 = 48;
pub const PADDING: f64 = 12.;
pub const HEADER_HEIGHT: f64 = 40.;
/// The right-hand pane allocated by the source layout.
pub fn preview_pane(width: f64, height: f64) -> SizeF {
    let body_width = width - 2. * PADDING;
    let body_y = PADDING + HEADER_HEIGHT + 1. + PADDING;
    let list_width = ((body_width - 1.) / 2.).floor() - PADDING;
    let preview_x = list_width + PADDING + 1. + PADDING;
    SizeF {
        width: body_width - preview_x,
        height: height - body_y - PADDING,
    }
}
pub fn fitted(size: SizeF, area: SizeF) -> SizeF {
    if size.width <= 0. || size.height <= 0. {
        return SizeF::default();
    }
    let ratio = (area.width / size.width).min(area.height / size.height);
    SizeF {
        width: size.width * ratio,
        height: size.height * ratio,
    }
}
fn decode_picture(path: &Path, box_size: Size) -> Bitmap<'static> {
    let bytes = read_body(path)
        .into_iter()
        .find(|(t, _)| t.starts_with(b"image/"))
        .map(|(_, d)| d)
        .unwrap_or_default();
    let bitmap = Bitmap::decode(&bytes);
    if bitmap.is_null()
        || box_size.is_empty()
        || (bitmap.width() <= box_size.width && bitmap.height() <= box_size.height)
    {
        return bitmap;
    }
    let fit = scaled_size(bitmap.size(), box_size, Scaling::Fit);
    bitmap.scaled(fit.width, fit.height, true)
}
pub struct PickerImages {
    this: Weak<Self>,
    ev: Rc<EventLoop>,
    store: Rc<ClipboardStore>,
    thumbnails: RefCell<BTreeMap<String, Bitmap<'static>>>,
    thumbnail_jobs: RefCell<BTreeMap<String, Job>>,
    preview_key: RefCell<String>,
    preview_scale: Cell<f64>,
    preview: RefCell<Option<Bitmap<'static>>>,
    preview_job: RefCell<Job>,
    /// Ask the host's list to reload or preview pane to lay out, respectively.
    pub thumbnail_ready: Signal<()>,
    pub preview_changed: Signal<()>,
}
impl PickerImages {
    pub(super) fn new(ev: &Rc<EventLoop>, store: &Rc<ClipboardStore>) -> Rc<Self> {
        Rc::new_cyclic(|w| Self {
            this: w.clone(),
            ev: ev.clone(),
            store: store.clone(),
            thumbnails: Default::default(),
            thumbnail_jobs: Default::default(),
            preview_key: Default::default(),
            preview_scale: Default::default(),
            preview: Default::default(),
            preview_job: Default::default(),
            thumbnail_ready: Default::default(),
            preview_changed: Default::default(),
        })
    }
    pub fn thumbnail(&self, key: &str) -> Option<Bitmap<'static>> {
        if let Some(bitmap) = self.thumbnails.borrow().get(key) {
            return (!bitmap.is_null()).then(|| bitmap.clone());
        }
        if self.thumbnail_jobs.borrow().contains_key(key) || self.store.index_of(key).is_none() {
            return None;
        }
        let path = self.store.body_path(key);
        let weak = self.this.clone();
        let k = key.to_owned();
        let job = ThreadPool::global().run(
            &self.ev,
            move || decode_picture(&path, Size::new(THUMBNAIL_PIXELS, THUMBNAIL_PIXELS)),
            move |bitmap| {
                if let Some(images) = weak.upgrade() {
                    images.thumbnail_jobs.borrow_mut().remove(&k);
                    images.thumbnails.borrow_mut().insert(k, bitmap);
                    images.thumbnail_ready.emit(());
                }
            },
        );
        self.thumbnail_jobs.borrow_mut().insert(key.into(), job);
        None
    }
    pub(super) fn model_changed(&self) {
        self.thumbnails
            .borrow_mut()
            .retain(|k, _| self.store.index_of(k).is_some());
        self.thumbnail_jobs
            .borrow_mut()
            .retain(|k, _| self.store.index_of(k).is_some());
    }
    pub(super) fn reset_scale(&self) {
        self.preview_scale.set(0.);
    }
    pub fn preview(&self) -> Option<Bitmap<'static>> {
        self.preview.borrow().clone()
    }
    pub(super) fn update(&self, entry: Option<&ClipboardEntry>, scale: f64, pane: SizeF) {
        let Some(entry) = entry.filter(|e| e.kind == Kind::Image) else {
            self.preview_job.borrow_mut().cancel();
            self.preview_key.borrow_mut().clear();
            let changed = self.preview.take().is_some();
            if changed {
                self.preview_changed.emit(());
            }
            return;
        };
        if entry.key == *self.preview_key.borrow() && scale == self.preview_scale.get() {
            return;
        }
        self.preview_key.replace(entry.key.clone());
        self.preview_scale.set(scale);
        let had = self.preview.take().is_some();
        let box_size = Size::new(
            (pane.width * scale).round() as i32,
            (pane.height * scale).round() as i32,
        );
        let path = self.store.body_path(&entry.key);
        let weak = self.this.clone();
        *self.preview_job.borrow_mut() = ThreadPool::global().run(
            &self.ev,
            move || decode_picture(&path, box_size),
            move |bitmap| {
                if let Some(s) = weak.upgrade()
                    && !bitmap.is_null()
                {
                    s.preview.replace(Some(bitmap));
                    s.preview_changed.emit(());
                }
            },
        );
        if had {
            self.preview_changed.emit(());
        }
    }
}
