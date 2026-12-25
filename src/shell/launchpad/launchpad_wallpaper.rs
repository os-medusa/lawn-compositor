// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! Existing WallpaperCache backend and exact provider-side shrink/blur.
//! Does not sample real desktop content or create the panel itself.
use crate::shell::wallpaper::{
    wallpaper::{Background, Wallpaper},
    wallpaper_cache::{RequestHandle, WallpaperCache},
};
use lawn_toolkit::{
    base::{
        event_loop::EventLoop,
        geometry::{Rect, Size},
        signal::{Signal, Subscription},
        thread_pool::{Job, ThreadPool},
    },
    ui::{
        bitmap::{Bitmap, Format, Scaling, scaled_size},
        geometry::Color,
        image::Image,
    },
};
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::{Rc, Weak},
};
const QUALITY: f64 = 0.125;
const DIMMER: f64 = 0.4;
fn pass(input: &Bitmap<'_>, result: &mut Bitmap<'_>, horizontal: bool) {
    let (w, h) = (input.width(), input.height());
    let (lines, length) = if horizontal { (h, w) } else { (w, h) };
    for line in 0..lines {
        let pixel = |n: i32| {
            let n = n.clamp(0, length - 1);
            if horizontal {
                input.pixel(n, line)
            } else {
                input.pixel(line, n)
            }
        };
        let mut sum = [0i32; 4];
        let add = |sum: &mut [i32; 4], pixel: u32, sign: i32| {
            for (i, b) in pixel.to_be_bytes().into_iter().enumerate() {
                sum[i] += sign * i32::from(b);
            }
        };
        for offset in -3..=3 {
            add(&mut sum, pixel(offset), 1);
        }
        for position in 0..length {
            let c = u32::from_be_bytes(sum.map(|v| (v / 7) as u8));
            if horizontal {
                result.set_pixel(position, line, c);
            } else {
                result.set_pixel(line, position, c);
            }
            add(&mut sum, pixel(position - 3), -1);
            add(&mut sum, pixel(position + 4), 1);
        }
    }
}
pub fn blur(image: &mut Bitmap<'_>) {
    if image.is_null() || image.format() != Format::Argb32Premultiplied {
        return;
    }
    let mut scratch = Bitmap::new(image.width(), image.height(), Format::Argb32Premultiplied);
    if scratch.is_null() {
        return;
    }
    for _ in 0..3 {
        pass(image, &mut scratch, true);
        pass(&scratch, image, false);
    }
}
fn average_color(image: &Bitmap<'_>) -> Option<Color> {
    let mut sums = [0i64; 4];
    for y in 0..image.height() {
        for x in 0..image.width() {
            for (i, b) in image.pixel(x, y).to_be_bytes().into_iter().enumerate() {
                sums[i] += i64::from(b);
            }
        }
    }
    let [a, r, g, b] = sums;
    if a == 0 {
        return None;
    }
    Some(Color {
        r: (r * 255 / a) as u8,
        g: (g * 255 / a) as u8,
        b: (b * 255 / a) as u8,
        a: 255,
    })
}
#[derive(Default, Clone)]
pub struct Shrunk {
    pub image: Image,
    pub average: Option<Color>,
}
pub fn shrink(decode: &Bitmap<'_>, target: Size) -> Shrunk {
    if decode.is_null() || target.is_empty() {
        return Default::default();
    }
    let covering = scaled_size(decode.size(), target, Scaling::Cover);
    let image = decode.scaled(
        covering.width.max(target.width),
        covering.height.max(target.height),
        true,
    );
    let mut image = image
        .copy(Rect::new(
            (image.width() - target.width) / 2,
            (image.height() - target.height) / 2,
            target.width,
            target.height,
        ))
        .converted(Format::Argb32Premultiplied);
    blur(&mut image);
    Shrunk {
        average: average_color(&image),
        image: image.to_image(),
    }
}
#[derive(Clone, Debug, PartialEq)]
struct Key(PathBuf, Size);
pub struct LaunchpadWallpaper {
    ev: Rc<EventLoop>,
    wallpaper: Option<Rc<Wallpaper>>,
    cache: Option<Rc<WallpaperCache>>,
    this: Weak<Self>,
    background: RefCell<Option<Background>>,
    surface: Cell<Size>,
    loaded: Cell<bool>,
    picture: Cell<bool>,
    color: Cell<Color>,
    result: RefCell<Shrunk>,
    key: RefCell<Option<Key>>,
    pending: RefCell<Option<Key>>,
    request: RefCell<Option<RequestHandle>>,
    job: RefCell<Option<Job>>,
    subscription: RefCell<Option<Subscription>>,
    pub changed: Signal<()>,
}
impl LaunchpadWallpaper {
    pub fn new(ev: &Rc<EventLoop>, wallpaper: Option<Rc<Wallpaper>>) -> Rc<Self> {
        let cache = wallpaper.as_ref().map(|w| w.cache().clone());
        let a = Self::create(ev, wallpaper, cache);
        if let Some(w) = &a.wallpaper {
            let weak = Rc::downgrade(&a);
            a.subscription
                .replace(Some(w.background_changed.connect(move |_| {
                    if let Some(a) = weak.upgrade() {
                        a.refresh();
                    }
                })));
        }
        a
    }
    fn create(
        ev: &Rc<EventLoop>,
        wallpaper: Option<Rc<Wallpaper>>,
        cache: Option<Rc<WallpaperCache>>,
    ) -> Rc<Self> {
        Rc::new_cyclic(|w| Self {
            ev: ev.clone(),
            wallpaper,
            cache,
            this: w.clone(),
            background: Default::default(),
            surface: Default::default(),
            loaded: Default::default(),
            picture: true.into(),
            color: Color::rgb(0).into(),
            result: Default::default(),
            key: Default::default(),
            pending: Default::default(),
            request: Default::default(),
            job: Default::default(),
            subscription: Default::default(),
            changed: Default::default(),
        })
    }
    pub fn set_surface_size(&self, size: Size) {
        if self.surface.replace(size) != size {
            self.refresh();
        }
    }
    pub fn is_loaded(&self) -> bool {
        self.loaded.get()
    }
    pub fn is_picture(&self) -> bool {
        self.picture.get()
    }
    pub fn image(&self) -> Image {
        self.result.borrow().image.clone()
    }
    pub fn color(&self) -> Color {
        self.color.get()
    }
    pub fn backdrop_color(&self) -> Color {
        if !self.picture.get() {
            return self.color.get();
        }
        let base = self.result.borrow().average.unwrap_or(Color::rgb(0));
        let dim = |v: u8| (f64::from(v) * (1. - DIMMER)).round() as u8;
        Color {
            r: dim(base.r),
            g: dim(base.g),
            b: dim(base.b),
            a: 255,
        }
    }
    pub fn refresh(&self) {
        let size = self.surface.get();
        if size.is_empty() {
            return;
        }
        let bg = self
            .wallpaper
            .as_ref()
            .map(|w| w.background())
            .or_else(|| self.background.borrow().clone());
        let Some(bg) = bg else {
            self.loaded.set(true);
            self.picture.set(false);
            self.changed.emit(());
            return;
        };
        if bg.kind != 0 {
            self.request.take();
            if let Some(mut job) = self.job.take() {
                job.cancel();
            }
            self.pending.take();
            self.key.take();
            let same = self.loaded.get() && !self.picture.get() && self.color.get() == bg.color;
            self.loaded.set(true);
            self.picture.set(false);
            self.color.set(bg.color);
            self.result.replace(Default::default());
            if !same {
                self.changed.emit(());
            }
            return;
        }
        let key = Key(bg.path, size);
        if self.key.borrow().as_ref() == Some(&key) || self.pending.borrow().as_ref() == Some(&key)
        {
            return;
        }
        self.pending.replace(Some(key.clone()));
        self.request.take();
        if let Some(mut job) = self.job.take() {
            job.cancel();
        }
        let Some(cache) = &self.cache else {
            self.pending.take();
            return;
        };
        let weak = self.this.clone();
        let path = key.0.clone();
        let req = cache.load(&path, size, move |bitmap| {
            if let Some(a) = weak.upgrade() {
                a.decoded(key, bitmap);
            }
        });
        self.request.replace(req);
    }
    fn decoded(&self, key: Key, decode: Bitmap<'static>) {
        if self.pending.borrow().as_ref() != Some(&key) {
            return;
        }
        let size = self.surface.get();
        let target = Size::new(
            (size.width as f64 * QUALITY).round().max(1.) as i32,
            (size.height as f64 * QUALITY).round().max(1.) as i32,
        );
        let weak = self.this.clone();
        let job = ThreadPool::global().run(
            &self.ev,
            move || shrink(&decode, target),
            move |result| {
                let Some(a) = weak.upgrade() else {
                    return;
                };
                if a.pending.borrow().as_ref() != Some(&key) {
                    return;
                }
                a.pending.take();
                a.key.replace(Some(key));
                a.loaded.set(true);
                a.picture.set(true);
                a.result.replace(result);
                a.changed.emit(());
            },
        );
        self.job.replace(Some(job));
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        sync::atomic::{AtomicU32, Ordering},
        time::{Duration, Instant},
    };
    #[test]
    fn blur_is_symmetric_and_keeps_premultiplied_alpha() {
        let mut image = Bitmap::new(41, 1, Format::Argb32Premultiplied);
        image.fill(0xff000000);
        image.set_pixel(20, 0, 0xffffffff);
        blur(&mut image);
        assert_eq!(image.pixel(17, 0), image.pixel(23, 0));
        assert!((image.pixel(20, 0) & 255) > (image.pixel(17, 0) & 255));
        assert_eq!(image.pixel(10, 0), 0xff000000);
        assert_eq!(image.alpha(30, 0), 255);
    }
    #[test]
    fn provider_reuses_real_decode_cache_and_superseded_picture_does_not_replace_solid_color() {
        static SEQ: AtomicU32 = AtomicU32::new(0);
        struct Dir(PathBuf);
        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let dir = Dir(std::env::temp_dir().join(format!(
            "lawn-launchpad-wallpaper-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        )));
        fs::create_dir(&dir.0).unwrap();
        let image_path = dir.0.join("fixture.png");
        let mut image = Bitmap::new(32, 16, Format::Argb32Premultiplied);
        image.fill(0xffa06020);
        assert!(image.save_png(&image_path));
        let ev = EventLoop::new().unwrap();
        let cache = WallpaperCache::new(&ev, dir.0.join("cache"));
        let a = LaunchpadWallpaper::create(&ev, None, Some(cache));
        a.background.replace(Some(Background {
            kind: 0,
            path: image_path,
            color: Color::rgb(0),
        }));
        a.set_surface_size(Size::new(64, 48));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !a.is_loaded() {
            ev.dispatch().unwrap();
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(a.image().width(), 8);
        assert_eq!(a.image().height(), 6);
        assert_eq!(a.backdrop_color(), Color::rgb(0x603a13));
        a.set_surface_size(Size::new(96, 48));
        a.background.replace(Some(Background {
            kind: 1,
            path: PathBuf::new(),
            color: Color::rgb(0x112233),
        }));
        a.refresh();
        for _ in 0..10 {
            ev.dispatch().unwrap();
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(!a.is_picture());
        assert_eq!(a.backdrop_color(), Color::rgb(0x112233));
        assert!(a.pending.borrow().is_none());
    }
}
