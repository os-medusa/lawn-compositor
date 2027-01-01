// Source WallpaperCache: one decode per observed source revision and extent, weak requests,
// native shared wallpaper pictures, MRU and expiry of unshown pictures.
use super::{
    bar_backdrop::strip, wallpaper_cache_files::cached_or_decode_key,
    wallpaper_revision::PictureKey,
};
use crate::scene::wallpaper_picture::WallpaperPicture;
use lawn_toolkit::{
    base::{
        event_loop::EventLoop,
        geometry::Size,
        thread_pool::{Job, ThreadPool},
        timer::Timer,
    },
    ui::bitmap::Bitmap,
};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, VecDeque},
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    time::Duration,
};

pub const MAX_CACHED_IMAGES: usize = 2;
pub const EXPIRY: Duration = Duration::from_secs(60);
type Done = Box<dyn FnOnce(Bitmap<'static>)>;
type PictureDone = Box<dyn FnOnce(Option<Rc<WallpaperPicture>>)>;
enum RequestCallback {
    Image(Done),
    Picture(PictureDone),
}
struct Request {
    callback: RefCell<Option<RequestCallback>>,
}
/// Retaining the handle keeps the original callback alive; dropping it never
/// cancels the shared decode/cache insertion for the other requests.
#[must_use = "drop cancels the callback, not the shared wallpaper decode"]
#[derive(Clone)]
pub struct RequestHandle {
    _owner: Rc<dyn std::any::Any>,
}
impl RequestHandle {
    pub(crate) fn retain<T: 'static>(owner: Rc<T>) -> Self {
        Self { _owner: owner }
    }
}
struct Decoded {
    image: Bitmap<'static>,
    bar_strip: Bitmap<'static>,
}
struct InFlight {
    job: Job,
    requests: Vec<Weak<Request>>,
    job_rows: i32,
    bar_rows: i32,
}

pub struct WallpaperCache {
    this: Weak<Self>,
    ev: Rc<EventLoop>,
    directory: PathBuf,
    in_flight: RefCell<BTreeMap<PictureKey, InFlight>>,
    pictures: RefCell<VecDeque<(PictureKey, Rc<WallpaperPicture>)>>,
    shown: RefCell<Vec<PictureKey>>,
    expiry: Rc<Timer>,
    expiry_delay: Cell<Duration>,
    stopped: Cell<bool>,
}
impl WallpaperCache {
    pub fn new(ev: &Rc<EventLoop>, directory: PathBuf) -> Rc<Self> {
        let directory = if directory.as_os_str().is_empty() {
            super::wallpaper_cache_files::default_directory()
        } else {
            directory
        };
        let cache = Rc::new_cyclic(|weak| Self {
            this: weak.clone(),
            ev: ev.clone(),
            directory,
            in_flight: RefCell::default(),
            pictures: RefCell::default(),
            shown: RefCell::default(),
            expiry: Timer::new(ev),
            expiry_delay: Cell::new(EXPIRY),
            stopped: Cell::new(false),
        });
        cache.expiry.set_single_shot(true);
        let weak = cache.this.clone();
        cache.expiry.on_timeout(move |_| {
            if let Some(cache) = weak.upgrade() {
                let shown = cache.shown.borrow();
                cache
                    .pictures
                    .borrow_mut()
                    .retain(|(key, _)| shown.contains(key));
            }
        });
        cache
    }
    fn cached_key(&self, key: &PictureKey) -> Option<Rc<WallpaperPicture>> {
        self.pictures
            .borrow()
            .iter()
            .find(|(entry, _)| entry == key)
            .map(|(_, picture)| picture.clone())
    }
    pub fn cached(&self, path: &Path, size: Size) -> Option<Rc<WallpaperPicture>> {
        if self.stopped.get() {
            return None;
        }
        self.cached_key(&PictureKey::observe(path, size)?)
    }
    pub fn load_picture(
        &self,
        path: &Path,
        size: Size,
        bar_rows: i32,
        done: impl FnOnce(Option<Rc<WallpaperPicture>>) + 'static,
    ) -> Option<RequestHandle> {
        if self.stopped.get() {
            done(None);
            return None;
        }
        let Some(key) = PictureKey::observe(path, size) else {
            done(None);
            return None;
        };
        let selected = path.to_path_buf();
        let expected = key.clone();
        self.load_picture_key(key, bar_rows, move |picture| {
            done(if expected.matches_selection(&selected, size) {
                picture
            } else {
                None
            });
        })
    }
    pub(super) fn load_picture_key(
        &self,
        key: PictureKey,
        bar_rows: i32,
        done: impl FnOnce(Option<Rc<WallpaperPicture>>) + 'static,
    ) -> Option<RequestHandle> {
        if self.stopped.get() || !key.is_current() {
            done(None);
            return None;
        }
        let cached = {
            let mut pictures = self.pictures.borrow_mut();
            pictures
                .iter()
                .position(|(entry, _)| entry == &key)
                .map(|index| {
                    let (key, mut picture) = pictures.remove(index).unwrap();
                    // Decode-only cache hit: source replaces this picture with one
                    // holding its strip, unless its decode was already uploaded.
                    let image = picture.image();
                    if picture.bar_strip().is_null() && !image.is_null() {
                        let bar_strip = strip(&image, bar_rows);
                        picture = WallpaperPicture::new(image, bar_strip, bar_rows);
                    }
                    pictures.push_front((key, picture.clone()));
                    picture
                })
        };
        if let Some(picture) = cached {
            self.schedule_expiry(true);
            done(Some(picture));
            return None;
        }
        Some(self.request(key, bar_rows, RequestCallback::Picture(Box::new(done))))
    }
    pub fn load(
        &self,
        path: &Path,
        size: Size,
        done: impl FnOnce(Bitmap<'static>) + 'static,
    ) -> Option<RequestHandle> {
        if self.stopped.get() {
            done(Bitmap::default());
            return None;
        }
        let Some(key) = PictureKey::observe(path, size) else {
            done(Bitmap::default());
            return None;
        };
        let selected = path.to_path_buf();
        let expected = key.clone();
        self.load_key(key, move |image| {
            done(if expected.matches_selection(&selected, size) {
                image
            } else {
                Bitmap::default()
            });
        })
    }
    pub(in crate::shell) fn load_key(
        &self,
        key: PictureKey,
        done: impl FnOnce(Bitmap<'static>) + 'static,
    ) -> Option<RequestHandle> {
        if self.stopped.get() || !key.is_current() {
            done(Bitmap::default());
            return None;
        }
        let cached = {
            let mut pictures = self.pictures.borrow_mut();
            pictures
                .iter()
                .position(|(entry, picture)| entry == &key && !picture.image().is_null())
                .map(|index| {
                    let (key, picture) = pictures.remove(index).unwrap();
                    let image = picture.image();
                    pictures.push_front((key, picture));
                    image
                })
        };
        if let Some(image) = cached {
            self.schedule_expiry(true);
            done(image);
            return None;
        }
        Some(self.request(key, 0, RequestCallback::Image(Box::new(done))))
    }
    fn request(&self, key: PictureKey, bar_rows: i32, callback: RequestCallback) -> RequestHandle {
        let request = Rc::new(Request {
            callback: RefCell::new(Some(callback)),
        });
        let mut in_flight = self.in_flight.borrow_mut();
        let work = in_flight.entry(key.clone()).or_insert_with(|| {
            let worker_key = key.clone();
            let directory = self.directory.clone();
            let weak = self.this.clone();
            let job = ThreadPool::global().run(
                &self.ev,
                move || {
                    let image = cached_or_decode_key(&worker_key, &directory);
                    let bar_strip = if bar_rows > 0 {
                        strip(&image, bar_rows)
                    } else {
                        Bitmap::default()
                    };
                    Decoded { image, bar_strip }
                },
                move |decoded| {
                    if let Some(cache) = weak.upgrade() {
                        cache.finish(&key, decoded);
                    }
                },
            );
            InFlight {
                job,
                requests: vec![],
                job_rows: bar_rows,
                bar_rows: 0,
            }
        });
        if bar_rows > 0 {
            work.bar_rows = bar_rows;
        }
        work.requests.push(Rc::downgrade(&request));
        RequestHandle::retain(request)
    }
    fn finish(&self, key: &PictureKey, decoded: Decoded) {
        let Some(mut work) = self.in_flight.borrow_mut().remove(key) else {
            return;
        };
        let bar_strip = if work.bar_rows > 0 && work.bar_rows != work.job_rows {
            strip(&decoded.image, work.bar_rows)
        } else {
            decoded.bar_strip
        };
        work.job.detach();
        // A decode after GPU upload leaves the original picture in memory.
        let picture = if key.is_current() {
            self.cached_key(key).or_else(|| {
                if decoded.image.is_null() {
                    return None;
                }
                let picture =
                    WallpaperPicture::new(decoded.image.clone(), bar_strip, work.bar_rows);
                self.pictures
                    .borrow_mut()
                    .push_front((key.clone(), picture.clone()));
                self.trim_pictures();
                self.schedule_expiry(true);
                Some(picture)
            })
        } else {
            None
        };
        // Source callbacks run after removing the in-flight job, so even
        // synchronous reentrant requests see the resulting cached picture.
        for weak in work.requests {
            let Some(request) = weak.upgrade() else {
                continue;
            };
            let callback = request.callback.borrow_mut().take();
            // A previous callback may synchronously trigger a new source
            // observation. Never hand an obsolete revision to a later one.
            match callback {
                Some(RequestCallback::Picture(done)) => done(if key.is_current() {
                    picture.clone()
                } else {
                    None
                }),
                Some(RequestCallback::Image(done)) => done(if key.is_current() {
                    decoded.image.clone()
                } else {
                    Bitmap::default()
                }),
                None => {}
            }
        }
    }
    pub fn memory(&self) -> (usize, usize) {
        self.pictures
            .borrow()
            .iter()
            .fold((0usize, 0usize), |(count, bytes), (_, picture)| {
                let image = picture.image();
                if image.is_null() {
                    (count, bytes)
                } else {
                    (
                        count + 1,
                        bytes
                            .saturating_add(image.stride().saturating_mul(image.height() as usize)),
                    )
                }
            })
    }
    pub fn set_shown(&self, pictures: &[(PathBuf, Size)]) {
        if self.stopped.get() {
            return;
        }
        let keys = pictures
            .iter()
            .filter_map(|(path, size)| PictureKey::observe(path, *size))
            .collect();
        self.set_shown_keys(keys);
    }
    pub(super) fn set_shown_keys(&self, pictures: Vec<PictureKey>) {
        if self.stopped.get() {
            return;
        }
        self.shown.replace(pictures);
        self.trim_pictures();
        self.schedule_expiry(false);
    }
    /// Stop timers and queued decode completions when the native session
    /// owner retires, including while another holder retains this cache.
    pub fn shutdown(&self) {
        if self.stopped.replace(true) {
            return;
        }
        self.expiry.stop();
        for (_, mut work) in self.in_flight.take() {
            work.job.cancel();
            for request in work.requests.into_iter().filter_map(|r| r.upgrade()) {
                request.callback.borrow_mut().take();
            }
        }
        self.shown.borrow_mut().clear();
        self.pictures.borrow_mut().clear();
    }
    fn trim_pictures(&self) {
        let shown = self.shown.borrow();
        let mut remaining = if shown.is_empty() {
            MAX_CACHED_IMAGES
        } else {
            1
        };
        self.pictures.borrow_mut().retain(|(entry, _)| {
            if shown.contains(entry) {
                true
            } else if remaining > 0 {
                remaining -= 1;
                true
            } else {
                false
            }
        });
    }
    fn schedule_expiry(&self, restart: bool) {
        let shown = self.shown.borrow();
        let unshown = self
            .pictures
            .borrow()
            .iter()
            .any(|(entry, _)| !shown.contains(entry));
        if !unshown {
            self.expiry.stop();
            return;
        }
        if restart || !self.expiry.is_active() {
            let _ = self.expiry.start_with(self.expiry_delay.get());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lawn_toolkit::ui::bitmap::Format;
    use std::{fs, thread, time::Instant};
    struct Fixture {
        directory: PathBuf,
        ev: Rc<EventLoop>,
    }
    impl Fixture {
        fn new() -> Self {
            let directory = std::env::temp_dir().join(format!(
                "lawn-wallpaper-memory-{}",
                lawn_toolkit::base::uuid::Uuid::generate()
            ));
            fs::create_dir(&directory).unwrap();
            Self {
                directory,
                ev: EventLoop::new().unwrap(),
            }
        }
        fn picture(&self, name: &str, color: u32) -> PathBuf {
            let path = self.directory.join(name);
            let mut image = Bitmap::new(64, 48, Format::Argb32Premultiplied);
            image.fill(color);
            assert!(image.save_png(&path));
            path
        }
        fn until(&self, condition: impl Fn() -> bool) {
            let end = Instant::now() + Duration::from_secs(5);
            while !condition() {
                self.ev.dispatch().unwrap();
                assert!(Instant::now() < end);
                thread::sleep(Duration::from_millis(2));
            }
        }
        fn cache(&self) -> Rc<WallpaperCache> {
            WallpaperCache::new(&self.ev, self.directory.join("cache"))
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.directory);
        }
    }
    #[test]
    fn source_wallpaper_one_decode_weak_requests_and_strip_of_last_picture() {
        let f = Fixture::new();
        let cache = f.cache();
        let path = f.picture("grey.png", 0xff808080);
        let size = Size::new(32, 24);
        let first = Rc::new(RefCell::new(Bitmap::default()));
        let second = Rc::new(RefCell::new(Bitmap::default()));
        let _a = cache
            .load(&path, size, {
                let first = first.clone();
                move |image| {
                    first.replace(image);
                }
            })
            .unwrap();
        let _b = cache
            .load(&path, size, {
                let second = second.clone();
                move |image| {
                    second.replace(image);
                }
            })
            .unwrap();
        f.until(|| !first.borrow().is_null() && !second.borrow().is_null());
        assert_eq!(
            first.borrow().bits().as_ptr(),
            second.borrow().bits().as_ptr()
        );
        let immediate = Rc::new(Cell::new(false));
        assert!(
            cache
                .load(&path, size, {
                    let immediate = immediate.clone();
                    let first = first.clone();
                    move |image| {
                        assert_eq!(image.bits().as_ptr(), first.borrow().bits().as_ptr());
                        immediate.set(true);
                    }
                })
                .is_none()
        );
        assert!(immediate.get());
        let old = cache.cached(&path, size).unwrap();
        assert!(old.bar_strip().is_null());
        assert!(
            cache
                .load_picture(&path, size, 4, |picture| {
                    assert_eq!(picture.unwrap().bar_rows(), 4);
                })
                .is_none()
        );
        let replacement = cache.cached(&path, size).unwrap();
        assert!(!Rc::ptr_eq(&old, &replacement));
        assert_eq!(
            replacement.image().bits().as_ptr(),
            first.borrow().bits().as_ptr()
        );

        let small = Size::new(24, 18);
        let heard = Rc::new(Cell::new(false));
        let dropped = cache
            .load(&path, small, {
                let heard = heard.clone();
                move |_| heard.set(true)
            })
            .unwrap();
        drop(dropped);
        let a = Rc::new(RefCell::new(None));
        let b = Rc::new(RefCell::new(None));
        let _a = cache
            .load_picture(&path, small, 2, {
                let a = a.clone();
                move |picture| {
                    a.replace(picture);
                }
            })
            .unwrap();
        let _b = cache
            .load_picture(&path, small, 6, {
                let b = b.clone();
                move |picture| {
                    b.replace(picture);
                }
            })
            .unwrap();
        f.until(|| a.borrow().is_some() && b.borrow().is_some());
        assert!(!heard.get());
        assert!(Rc::ptr_eq(
            a.borrow().as_ref().unwrap(),
            b.borrow().as_ref().unwrap()
        ));
        assert_eq!(a.borrow().as_ref().unwrap().bar_rows(), 6);
        assert_eq!(a.borrow().as_ref().unwrap().bar_strip().height(), 6);
        assert_eq!(cache.memory(), (2, 32 * 24 * 4 + 24 * 18 * 4));
    }
    #[test]
    fn ordinary_obsolete_worker_result_never_populates_or_adopts_new_revision() {
        let f = Fixture::new();
        let cache = f.cache();
        let selected = f.picture("A.png", 0xff204060);
        let replacement = f.picture("B.png", 0xff805020);
        let size = Size::new(32, 24);
        let old_key = PictureKey::observe(&selected, size).unwrap();
        let result = Rc::new(RefCell::new(None));
        let _old = cache
            .load_picture_key(old_key.clone(), 4, {
                let result = result.clone();
                move |picture| {
                    result.replace(Some(picture));
                }
            })
            .unwrap();
        // No owner event dispatch before replacement. Whether the worker
        // already decoded or has not begun, its old-key completion cannot
        // be adopted or inserted under a new identity.
        fs::rename(replacement, &selected).unwrap();
        f.until(|| result.borrow().is_some());
        assert!(result.borrow().as_ref().unwrap().is_none());
        assert!(cache.cached_key(&old_key).is_none());
        let new_key = PictureKey::observe(&selected, size).unwrap();
        assert_ne!(new_key, old_key);
        let new = Rc::new(RefCell::new(None));
        let _current = cache
            .load_picture_key(new_key.clone(), 4, {
                let new = new.clone();
                move |picture| {
                    new.replace(picture);
                }
            })
            .unwrap();
        f.until(|| new.borrow().is_some());
        let picture = new.borrow().clone().unwrap();
        assert_eq!(picture.image().pixel(8, 8), 0xff805020);
        assert!(Rc::ptr_eq(&picture, &cache.cached_key(&new_key).unwrap()));
        assert!(cache.cached_key(&old_key).is_none());
        let heard = Cell::new(false);
        let heard = Rc::new(heard);
        assert!(
            cache
                .load_picture(&selected, size, 4, {
                    let heard = heard.clone();
                    move |_| heard.set(true)
                })
                .is_none()
        );
        assert!(heard.get(), "equal observation uses the same memory key");
    }
    #[test]
    fn source_wallpaper_mru_shown_pins_and_single_shot_expiry() {
        let f = Fixture::new();
        let cache = f.cache();
        let size = Size::new(16, 12);
        let a = f.picture("a.png", 0xff202020);
        let b = f.picture("b.png", 0xff808080);
        let c = f.picture("c.png", 0xff909090);
        for path in [&a, &b, &c] {
            let _request = cache.load_picture(path, size, 2, |_| {}).unwrap();
            f.until(|| cache.cached(path, size).is_some());
        }
        assert!(cache.cached(&a, size).is_none());
        assert!(cache.cached(&b, size).is_some() && cache.cached(&c, size).is_some());
        cache.set_shown(&[(b.clone(), size)]);
        cache.expiry_delay.set(Duration::from_millis(30));
        assert!(cache.load_picture(&c, size, 2, |_| {}).is_none());
        f.until(|| cache.cached(&c, size).is_none());
        assert!(cache.cached(&b, size).is_some());
        assert_eq!(cache.memory(), (1, 16 * 12 * 4));
    }
}
