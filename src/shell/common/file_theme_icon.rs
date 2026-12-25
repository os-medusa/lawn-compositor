// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source shell/common/file_theme_icon.cpp. The original absolute icon
// readiness is shared by name/theme/size/device pixels. Use the pinned
// Toolkit rasteriser and worker pool, not a second renderer.
use lawn_toolkit::{
    base::{
        event_loop::EventLoop,
        lru_cache::LruCache,
        thread_pool::{Job, ThreadPool},
    },
    ui::{
        bitmap::{Bitmap, Format},
        icon::{ThemeIcon, theme_icon_resolution},
        icon_loader::{fitted_drawing, rasterise},
        icon_theme_lookup::Resolved,
    },
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    sync::Arc,
};
const CACHE_ENTRIES: usize = 512; // the pinned Toolkit's native icon cache
type Done = Box<dyn FnOnce()>;
pub type Resolve = Arc<dyn Fn(&str, &str, i32, f64) -> Option<Resolved> + Send + Sync>;
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct Key {
    theme: String,
    name: String,
    size: i32,
    pixels: u32,
}
impl Key {
    fn new(theme: &str, name: &str, size: i32, scale: f64) -> Option<Self> {
        if size <= 0 || !scale.is_finite() || scale <= 0. {
            return None;
        }
        let pixels = (f64::from(size) * scale).round().max(1.);
        // Match the actual Toolkit rasteriser's accepted dimensions.
        if pixels > 4096. {
            return None;
        }
        Some(Self {
            theme: theme.into(),
            name: name.into(),
            size,
            pixels: pixels as u32,
        })
    }
}
struct Loading {
    waiting: Vec<Done>,
    job: Job,
}
/// Single compositor UI loop shares this cache between Dock and Launchpad.
/// A cached bitmap is the native Toolkit premultiplied raster; the real
/// embedded content host consumes it without a filesystem read in paint.
/// Named theme icons remain natively ready (source FileThemeIcon behavior).
pub struct FileIconCache {
    ev: Rc<EventLoop>,
    this: Weak<Self>,
    resolve: Resolve,
    ready: RefCell<LruCache<Key, Option<Bitmap<'static>>>>,
    loading: RefCell<BTreeMap<Key, Loading>>,
}
impl FileIconCache {
    pub fn new(ev: &Rc<EventLoop>) -> Rc<Self> {
        Self::with_resolver(ev, Arc::new(theme_icon_resolution))
    }
    /// An explicit resolver keeps tests and embedded hosts on their authorized
    /// icon roots; absolute icon names still use the original direct path.
    pub fn with_resolver(ev: &Rc<EventLoop>, resolve: Resolve) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            ev: ev.clone(),
            this: this.clone(),
            resolve,
            ready: RefCell::new(LruCache::new(CACHE_ENTRIES)),
            loading: RefCell::default(),
        })
    }
    /// Like source FileThemeIcon::isReady, themed names do not block paint.
    /// For a file name, the ready callback runs on the owning loop exactly
    /// once unless the cache is destroyed. A completed failed decode is ready
    /// but has no bitmap.
    pub fn is_ready(
        &self,
        theme: &str,
        name: &str,
        size: i32,
        scale: f64,
        done: Option<Done>,
    ) -> bool {
        !name.starts_with('/') || self.ensure(theme, name, size, scale, done)
    }
    fn ensure(&self, theme: &str, name: &str, size: i32, scale: f64, done: Option<Done>) -> bool {
        let Some(key) = Key::new(theme, name, size, scale) else {
            return true;
        };
        if self.ready.borrow_mut().find(&key).is_some() {
            return true;
        }
        if let Some(existing) = self.loading.borrow_mut().get_mut(&key) {
            if let Some(done) = done {
                existing.waiting.push(done);
            }
            return false;
        }
        // Start the shared load first, append waiters once; all filesystem
        // lookup, fitted icon selection and actual Rasterisation stay on pool.
        let worker_key = key.clone();
        let result_key = key.clone();
        let resolve = self.resolve.clone();
        let weak = self.this.clone();
        let job = ThreadPool::global().run(
            &self.ev,
            move || load_bitmap(&worker_key, scale, &resolve),
            move |bitmap| {
                if let Some(cache) = weak.upgrade() {
                    cache.complete(result_key, bitmap);
                }
            },
        );
        self.loading.borrow_mut().insert(
            key,
            Loading {
                waiting: done.into_iter().collect(),
                job,
            },
        );
        false
    }
    fn complete(&self, key: Key, bitmap: Option<Bitmap<'static>>) {
        // The real native Toolkit cache is bounded. Evicted images must warm
        // again on a worker rather than cause a blocking foreground read.
        self.ready.borrow_mut().insert(key.clone(), bitmap, 1);
        let loading = self.loading.borrow_mut().remove(&key);
        if let Some(Loading { waiting, job }) = loading {
            // Job guard outlives all callbacks in this completion turn.
            for done in waiting {
                done();
            }
            drop(job);
        }
    }
    /// Actual decoded raster for the content host/drag image after readiness.
    /// Does not resolve paths or read files; no fallback is invented.
    pub fn bitmap(
        &self,
        theme: &str,
        name: &str,
        size: i32,
        scale: f64,
    ) -> Option<Bitmap<'static>> {
        let key = Key::new(theme, name, size, scale)?;
        self.ready.borrow_mut().find(&key)?.clone()
    }
    /// Source FileThemeIcon::preload waits for both themed batch and every
    /// absolute icon. Duplicate/pending keys share one raster job; cached
    /// completions can call done synchronously.
    pub fn preload(
        &self,
        theme: &str,
        names: Vec<String>,
        size: i32,
        scale: f64,
        done: Option<Done>,
    ) {
        struct Batch {
            remaining: Cell<usize>,
            done: RefCell<Option<Done>>,
        }
        if names.is_empty() {
            if let Some(done) = done {
                done();
            }
            return;
        }
        let batch = Rc::new(Batch {
            remaining: Cell::new(names.len()),
            done: RefCell::new(done),
        });
        fn finished(b: &Batch) {
            let left = b.remaining.get() - 1;
            b.remaining.set(left);
            if left == 0 {
                let done = b.done.borrow_mut().take();
                if let Some(done) = done {
                    done();
                }
            }
        }
        for name in names {
            let b = batch.clone();
            if self.ensure(
                theme,
                &name,
                size,
                scale,
                Some(Box::new(move || finished(&b))),
            ) {
                finished(&batch);
            }
        }
    }
    /// Preloaded native raster entries and coalesced worker count for host
    /// diagnostics; reading these never touches disk.
    pub fn cached_count(&self) -> usize {
        self.ready.borrow().size()
    }
    pub fn pending_count(&self) -> usize {
        self.loading.borrow().len()
    }
}
fn load_bitmap(key: &Key, scale: f64, resolve: &Resolve) -> Option<Bitmap<'static>> {
    let resolved = if key.name.starts_with('/') {
        Resolved {
            path: PathBuf::from(&key.name),
            ..Default::default()
        }
    } else {
        resolve(&key.theme, &key.name, key.size, scale)?
    };
    // The Toolkit calendar rendering entry is private to its GPUI asset
    // loader. A named dated icon remains a ThemeIcon for that native host;
    // do not render an incorrect fixed date or substitute a renderer.
    if resolved.dated.is_some() {
        return None;
    }
    let chosen = fitted_drawing(Path::new(&resolved.path), key.pixels as i32);
    let image = rasterise(&chosen, key.pixels, None, resolved.plate.as_deref())?;
    Some(Bitmap::from_image(&image).converted(Format::Rgba8888Premultiplied))
}
/// Source FileThemeIcon extends a Toolkit ThemeIcon and gates repaint only
/// for absolute files. Weak lifetime suppresses a callback after the view
/// disappears, while the shared raster job can still warm other live cells.
pub struct FileThemeIcon {
    icon: ThemeIcon,
    alive: Rc<()>,
}
impl FileThemeIcon {
    pub fn new(name: impl Into<String>, size: f64) -> Self {
        Self {
            icon: ThemeIcon::new(name, size),
            alive: Rc::new(()),
        }
    }
    pub fn icon(&self) -> &ThemeIcon {
        &self.icon
    }
    pub fn icon_mut(&mut self) -> &mut ThemeIcon {
        &mut self.icon
    }
    pub fn ready(&self, cache: &FileIconCache, theme: &str, scale: f64, repaint: Done) -> bool {
        let alive = Rc::downgrade(&self.alive);
        cache.is_ready(
            theme,
            self.icon.icon_name(),
            self.icon.size_hint().width as i32,
            scale,
            Some(Box::new(move || {
                if alive.upgrade().is_some() {
                    repaint();
                }
            })),
        )
    }
    pub fn bitmap(
        &self,
        cache: &FileIconCache,
        theme: &str,
        scale: f64,
    ) -> Option<Bitmap<'static>> {
        cache.bitmap(
            theme,
            self.icon.icon_name(),
            self.icon.size_hint().width as i32,
            scale,
        )
    }
}
