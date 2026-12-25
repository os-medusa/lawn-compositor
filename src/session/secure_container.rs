// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Original secure shield visual owner. It does not authenticate or authorize a
// session; presentation acknowledgement is SessionController's responsibility.
use crate::{
    core::preferences::preferences_file,
    render::{
        output_scheduler::monotonic_now,
        renderer::{Color, Renderer},
        texture::{PixelFormat, Texture, labelled},
    },
    scene::{
        node::{Content, Node, NodeRef, NodeView},
        node_behavior::NodeBehavior,
        wallpaper_picture::WallpaperPicture,
    },
    shell::wallpaper::wallpaper_cache::RequestHandle,
};
use lawn_toolkit::{
    base::{
        event_loop::EventLoop,
        file_watcher::FileWatch,
        geometry::{Rect, Size},
        settings::Settings,
        signal::Signal,
        thread_pool::{Job, ThreadPool},
        timer::Timer,
        url::to_local_file,
    },
    ui::{
        bitmap::{Bitmap, Format, Scaling},
        image_decoder::{ImageScaling, scaled_size},
    },
};
use std::{
    cell::{Cell, RefCell},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    time::Duration,
};

const LATE_START_MS: f64 = 250.;
const COVER_FADE_MS: f64 = 300.;
const PANEL_LIFT_FADE_MS: f64 = 200.;
const PANEL_RAISE_FROM: f64 = 0.92;
const PANEL_LIFT_TO: f64 = 1.06;
const WALLPAPER_FADE_MS: f64 = 300.;
const DEFAULT_WALLPAPER: &str = "/usr/share/backgrounds/cutefishos/default.jpg";
const DEFAULT_BACKGROUND_COLOR: &str = "#2B8ADA";
fn steady_now() -> f64 {
    monotonic_now() as f64 / 1_000_000.
}
fn ease_in_out(t: f64) -> f64 {
    let t = t.clamp(0., 1.);
    if t < 0.5 {
        2. * t * t
    } else {
        1. - 2. * (1. - t) * (1. - t)
    }
}
fn ease_out(t: f64) -> f64 {
    1. - (1. - t.clamp(0., 1.)).powi(2)
}
fn wallpaper_file(setting: &str) -> PathBuf {
    to_local_file(setting).unwrap_or_else(|| PathBuf::from(setting))
}
fn modified_ms(path: &Path) -> i64 {
    std::fs::metadata(path).map_or(-1, |info| {
        info.mtime()
            .saturating_mul(1000)
            .saturating_add(info.mtime_nsec() / 1_000_000)
    })
}
fn setting_color(text: &str) -> u32 {
    let Some(text) = text.strip_prefix('#') else {
        return 0xff000000;
    };
    if text.contains(['+', '-']) {
        return 0xff000000;
    }
    let Ok(value) = u64::from_str_radix(text, 16) else {
        return 0xff000000;
    };
    let (a, r, g, b) = match text.len() {
        3 => (
            255,
            (value >> 8 & 15) * 17,
            (value >> 4 & 15) * 17,
            (value & 15) * 17,
        ),
        6 => (255, value >> 16 & 255, value >> 8 & 255, value & 255),
        8 => (
            value >> 24 & 255,
            value >> 16 & 255,
            value >> 8 & 255,
            value & 255,
        ),
        9 => (255, value >> 28 & 255, value >> 16 & 255, value >> 4 & 255),
        12 => (255, value >> 40 & 255, value >> 24 & 255, value >> 8 & 255),
        _ => return 0xff000000,
    };
    let pm = |channel| (channel * a + 127) / 255;
    (a << 24 | pm(r) << 16 | pm(g) << 8 | pm(b)) as u32
}
#[derive(Clone, Debug, PartialEq)]
pub struct SecureOutput {
    pub name: String,
    pub bounds: Rect,
    pub scale: f64,
    pub primary: bool,
    pub pixel_size: Size,
}
impl Default for SecureOutput {
    fn default() -> Self {
        Self {
            name: String::new(),
            bounds: Rect::default(),
            scale: 1.,
            primary: false,
            pixel_size: Size::default(),
        }
    }
}
impl SecureOutput {
    pub fn device_pixels(&self) -> Size {
        if !self.pixel_size.is_empty() {
            self.pixel_size
        } else {
            Size::new(
                (f64::from(self.bounds.width()) * self.scale)
                    .round()
                    .max(1.) as i32,
                (f64::from(self.bounds.height()) * self.scale)
                    .round()
                    .max(1.) as i32,
            )
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CoverSample {
    pub backdrop: f32,
    pub panel_opacity: f32,
    pub panel_scale: f64,
}
impl Default for CoverSample {
    fn default() -> Self {
        Self {
            backdrop: 1.,
            panel_opacity: 1.,
            panel_scale: 1.,
        }
    }
}
fn load_wallpaper(settings_file: &Path, target: Size) -> Bitmap<'static> {
    let settings = Settings::new(settings_file.to_path_buf());
    let image = if settings.int_value("Appearance/BackgroundType", 0) == 0 {
        let path =
            wallpaper_file(&settings.string_value("Appearance/Wallpaper", DEFAULT_WALLPAPER));
        let mut image = Bitmap::decode_file(&path, target, Scaling::Cover, true);
        if image.is_null() {
            return image;
        }
        let covering = scaled_size(image.size(), target, ImageScaling::Cover);
        if image.size() != covering {
            image = image.scaled(covering.width, covering.height, true);
        }
        image.copy(Rect::new(
            (image.width() - target.width) / 2,
            (image.height() - target.height) / 2,
            target.width,
            target.height,
        ))
    } else {
        let mut image = Bitmap::new(target.width, target.height, Format::Argb32Premultiplied);
        image.fill(setting_color(&settings.string_value(
            "Appearance/BackgroundColor",
            DEFAULT_BACKGROUND_COLOR,
        )));
        image
    };
    image.converted(Format::Rgba8888Premultiplied)
}
pub type PictureDone = Box<dyn FnOnce(Option<Rc<WallpaperPicture>>)>;
pub type PictureLoader = Rc<dyn Fn(&Path, Size, Size, PictureDone) -> Option<RequestHandle>>;
struct LockWallpaper {
    owner: Weak<SecureContainer>,
    node: RefCell<Option<NodeRef>>,
    path: PathBuf,
    device_size: Size,
    fades_in: bool,
    loader: RefCell<Job>,
    request: RefCell<Option<RequestHandle>>,
    shared: RefCell<Option<Rc<WallpaperPicture>>>,
    image: RefCell<Bitmap<'static>>,
    loaded: Cell<bool>,
    fade_start: Cell<Option<f64>>,
    covered: Rc<Timer>,
    texture: RefCell<Option<Box<dyn Texture>>>,
}
impl LockWallpaper {
    fn create(
        container: &SecureContainer,
        output: &SecureOutput,
        fades_in: bool,
    ) -> (Node, Rc<Self>) {
        let behavior = Rc::new(Self {
            owner: container.this.clone(),
            node: RefCell::default(),
            path: container.picture(),
            device_size: output.device_pixels(),
            fades_in,
            loader: RefCell::default(),
            request: RefCell::default(),
            shared: RefCell::default(),
            image: RefCell::default(),
            loaded: Cell::new(false),
            fade_start: Cell::new(None),
            covered: Timer::new(&container.ev),
            texture: RefCell::default(),
        });
        let node = Node::with_behavior("lock-wallpaper", behavior.clone());
        node.set_geometry(Rect::new(
            0,
            0,
            output.bounds.width(),
            output.bounds.height(),
        ));
        behavior.node.replace(Some(node.reference()));
        (node, behavior)
    }
    fn start(self: &Rc<Self>, container: &SecureContainer, size: Size) {
        let weak = Rc::downgrade(self);
        if let Some(loader) = container.picture_loader()
            && !self.path.as_os_str().is_empty()
        {
            let request = loader(
                &self.path,
                size,
                self.device_size,
                Box::new(move |picture| {
                    if let Some(this) = weak.upgrade() {
                        this.shared.replace(picture);
                        this.loaded();
                    }
                }),
            );
            self.request.replace(request);
        } else {
            let settings = container.settings_file();
            let target = self.device_size;
            let job = ThreadPool::global().run(
                &container.ev,
                move || load_wallpaper(&settings, target),
                move |image| {
                    if let Some(this) = weak.upgrade() {
                        this.image.replace(image);
                        this.loaded();
                    }
                },
            );
            drop(self.loader.replace(job));
        }
    }
    fn notify(&self) {
        let node = self.node.borrow().clone();
        if let Some(node) = node {
            node.with(NodeView::notify_changed);
        }
        if let Some(owner) = self.owner.upgrade() {
            owner.wallpaper_loaded.emit(());
        }
    }
    fn loaded(self: &Rc<Self>) {
        self.loaded.set(true);
        if self.fades_in && self.has_picture() {
            self.fade_start.set(Some(steady_now()));
            let weak = Rc::downgrade(self);
            self.covered.set_single_shot(true);
            self.covered.on_timeout(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.remove_below();
                }
            });
            let _ = self
                .covered
                .start_with(Duration::from_millis(WALLPAPER_FADE_MS as u64));
        }
        self.notify();
    }
    fn has_picture(&self) -> bool {
        self.shared.borrow().is_some() || !self.image.borrow().is_null()
    }
    fn reload_shared(self: &Rc<Self>, path: &Path) {
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        let Some(loader) = owner.picture_loader() else {
            return;
        };
        if path != self.path {
            return;
        }
        self.loader.borrow_mut().cancel();
        let size = self
            .node
            .borrow()
            .as_ref()
            .and_then(|node| node.with(|n| n.geometry().size()))
            .unwrap_or_default();
        let weak = Rc::downgrade(self);
        self.request.borrow_mut().take();
        let request = loader(
            path,
            size,
            self.device_size,
            Box::new(move |picture| {
                if let Some(this) = weak.upgrade() {
                    let good = picture.is_some();
                    if good {
                        this.shared.replace(picture);
                        this.image.replace(Bitmap::default());
                        this.texture.borrow_mut().take();
                    }
                    if !this.loaded.get() {
                        this.loaded();
                    } else if good {
                        this.notify();
                    }
                }
            }),
        );
        self.request.replace(request);
    }
    fn fade(&self, time: f64) -> f64 {
        self.fade_start
            .get()
            .map_or(1., |start| ease_in_out((time - start) / WALLPAPER_FADE_MS))
    }
    fn remove_below(&self) {
        self.fade_start.set(None);
        let node = self.node.borrow().clone();
        if let Some(node) = node
            && let Some(parent) = node.with(NodeView::parent).flatten()
        {
            parent.with(|parent| {
                for child in parent.children() {
                    if child == node {
                        break;
                    }
                    parent.remove_child(&child);
                }
            });
        }
    }
}
impl NodeBehavior for LockWallpaper {
    fn content(&self) -> Content {
        Content::Translucent
    }
    fn release_render_resources(&self, _: &NodeView) {
        self.texture.borrow_mut().take();
        if let Some(shared) = self.shared.borrow().as_ref() {
            shared.release_texture();
        }
    }
    fn render(&self, node: &NodeView, renderer: &mut dyn Renderer) {
        if node.is_visible() {
            node.render_subtree(renderer);
            let time = if renderer.state().frame_time >= 0. {
                renderer.state().frame_time
            } else {
                steady_now()
            };
            if self.fade_start.get().is_some() && self.fade(time) < 1. {
                node.notify_changed();
            }
        }
    }
    fn paint(&self, _: &NodeView, renderer: &mut dyn Renderer, bounds: Rect) {
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        let time = if renderer.state().frame_time >= 0. {
            renderer.state().frame_time
        } else {
            steady_now()
        };
        let alpha = owner
            .sample(renderer.state().frame_time, renderer.state().frame_period)
            .backdrop
            * self.fade(time) as f32;
        if let Some(shared) = self.shared.borrow().clone() {
            if let Some(texture) = shared.texture(renderer) {
                renderer.draw_texture(&*texture, bounds, alpha);
            }
            return;
        }
        let image = self.image.borrow();
        if image.is_null() {
            return;
        }
        if self.texture.borrow().is_none() {
            self.texture.replace(labelled(
                renderer.create_owned_texture(
                    image.size(),
                    image.bits(),
                    image.stride() as i32,
                    PixelFormat::Rgba8888,
                ),
                "lock wallpaper",
            ));
        }
        if let Some(texture) = self.texture.borrow().as_ref() {
            renderer.draw_texture(&**texture, bounds, alpha);
        }
    }
}
struct ShieldNode {
    owner: Weak<SecureContainer>,
}
impl NodeBehavior for ShieldNode {
    fn content(&self) -> Content {
        Content::Opaque
    }
    fn paint(&self, node: &NodeView, renderer: &mut dyn Renderer, bounds: Rect) {
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        let backdrop = owner
            .sample(renderer.state().frame_time, renderer.state().frame_period)
            .backdrop;
        let wallpaper = node.children().iter().any(|child| {
            child
                .with(|n| {
                    n.behavior::<LockWallpaper>()
                        .is_some_and(|p| p.loaded.get())
                })
                .unwrap_or(false)
        });
        let alpha = if wallpaper {
            if backdrop >= 1. { 1. } else { 0. }
        } else {
            backdrop
        };
        if alpha > 0. && !bounds.is_empty() {
            renderer.fill_rect(
                bounds,
                Color {
                    r: 0.,
                    g: 0.,
                    b: 0.,
                    a: alpha,
                },
            );
        }
    }
    fn render(&self, node: &NodeView, renderer: &mut dyn Renderer) {
        if node.is_visible() {
            node.render_subtree(renderer);
            if let Some(owner) = self.owner.upgrade() {
                let time = if renderer.state().frame_time >= 0. {
                    renderer.state().frame_time
                } else {
                    steady_now()
                };
                if !owner.is_settled(time) {
                    owner.request_animation_frame();
                }
            }
        }
    }
}

pub struct SecureContainer {
    this: Weak<Self>,
    ev: Rc<EventLoop>,
    root: NodeRef,
    shield: NodeRef,
    auth: NodeRef,
    shields: RefCell<Vec<NodeRef>>,
    outputs: RefCell<Vec<SecureOutput>>,
    settings: RefCell<PathBuf>,
    watched_settings: RefCell<PathBuf>,
    watched_wallpaper: RefCell<PathBuf>,
    settings_watch: RefCell<FileWatch>,
    wallpaper_watch: RefCell<FileWatch>,
    wallpaper_key: RefCell<String>,
    picture: RefCell<PathBuf>,
    loader: RefCell<Option<PictureLoader>>,
    blocked: Cell<bool>,
    covered: Cell<bool>,
    animating: Cell<bool>,
    requested: Cell<f64>,
    start: Cell<Option<f64>>,
    pub wallpaper_loaded: Signal<()>,
}
impl SecureContainer {
    pub const COVER_DURATION_MS: f64 = 360.;
    pub const UNCOVER_DURATION_MS: f64 = 300.;
    pub fn new(root: NodeRef, ev: &Rc<EventLoop>) -> Rc<Self> {
        Self::with_settings(root, ev, preferences_file("services"))
    }
    pub fn with_settings(root: NodeRef, ev: &Rc<EventLoop>, settings: PathBuf) -> Rc<Self> {
        let shield = root
            .with(|n| n.add_child(Node::new("lock-shield")).ok())
            .flatten()
            .expect("live secure root");
        let auth = root
            .with(|n| n.add_child(Node::new("auth-ui")).ok())
            .flatten()
            .expect("live secure root");
        root.with(|n| n.set_visible(false));
        let owner = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            ev: ev.clone(),
            root,
            shield,
            auth,
            shields: RefCell::default(),
            outputs: RefCell::default(),
            settings: RefCell::new(settings),
            watched_settings: RefCell::default(),
            watched_wallpaper: RefCell::default(),
            settings_watch: RefCell::default(),
            wallpaper_watch: RefCell::default(),
            wallpaper_key: RefCell::default(),
            picture: RefCell::default(),
            loader: RefCell::default(),
            blocked: Cell::new(false),
            covered: Cell::new(true),
            animating: Cell::new(false),
            requested: Cell::new(0.),
            start: Cell::new(None),
            wallpaper_loaded: Signal::default(),
        });
        owner.refresh_wallpaper(false);
        owner
    }
    pub fn node(&self) -> NodeRef {
        self.root.clone()
    }
    pub fn auth_container(&self) -> NodeRef {
        self.auth.clone()
    }
    pub fn shield_container(&self) -> NodeRef {
        self.shield.clone()
    }
    pub fn set_blocked(&self, blocked: bool) {
        if self.blocked.replace(blocked) == blocked {
            return;
        }
        self.root.with(|n| n.set_visible(blocked));
        if !blocked {
            for wallpaper in self.wallpapers() {
                wallpaper.texture.borrow_mut().take();
            }
        }
        self.refresh_wallpaper(false);
    }
    pub fn set_covered(&self, covered: bool, animate: bool) {
        self.covered.set(covered);
        self.animating.set(animate);
        self.requested.set(steady_now());
        self.start.set(None);
        self.request_animation_frame();
    }
    pub fn finish_transition(&self) {
        if self.animating.replace(false) {
            self.request_animation_frame();
        }
    }
    fn transition_duration(&self) -> f64 {
        if self.covered.get() {
            Self::COVER_DURATION_MS
        } else {
            Self::UNCOVER_DURATION_MS
        }
    }
    pub fn sample(&self, frame_time: f64, frame_period: f64) -> CoverSample {
        let time = if frame_time >= 0. {
            frame_time
        } else {
            steady_now()
        };
        let duration = self.transition_duration();
        if self.animating.get() && self.start.get().is_none() {
            self.start
                .set(Some(if time - LATE_START_MS > self.requested.get() {
                    time - duration
                } else {
                    time - frame_period
                }));
        }
        if !self.animating.get() || self.start.get().is_some_and(|s| time >= s + duration) {
            return if self.covered.get() {
                CoverSample::default()
            } else {
                CoverSample {
                    backdrop: 0.,
                    panel_opacity: 0.,
                    panel_scale: 1.,
                }
            };
        }
        let elapsed = time - self.start.get().unwrap();
        if self.covered.get() {
            let fade = ease_in_out(elapsed / COVER_FADE_MS) as f32;
            CoverSample {
                backdrop: fade,
                panel_opacity: fade,
                panel_scale: PANEL_RAISE_FROM
                    + (1. - PANEL_RAISE_FROM) * ease_out(elapsed / Self::COVER_DURATION_MS),
            }
        } else {
            CoverSample {
                backdrop: (1. - ease_in_out(elapsed / Self::UNCOVER_DURATION_MS)) as f32,
                panel_opacity: (1. - ease_in_out(elapsed / PANEL_LIFT_FADE_MS)) as f32,
                panel_scale: 1.
                    + (PANEL_LIFT_TO - 1.) * ease_out(elapsed / Self::UNCOVER_DURATION_MS),
            }
        }
    }
    pub fn is_settled(&self, frame_time: f64) -> bool {
        !self.animating.get()
            || self
                .start
                .get()
                .is_some_and(|s| frame_time >= s + self.transition_duration())
    }
    pub fn request_animation_frame(&self) {
        let shields = self.shields.borrow().clone();
        for shield in shields {
            shield.with(NodeView::notify_changed);
        }
        for panel in self.auth.with(NodeView::children).unwrap_or_default() {
            panel.with(NodeView::notify_changed);
        }
    }
    fn wallpapers(&self) -> Vec<Rc<LockWallpaper>> {
        self.shields
            .borrow()
            .iter()
            .flat_map(|s| s.with(NodeView::children).unwrap_or_default())
            .filter_map(|n| n.with(|n| n.behavior::<LockWallpaper>()).flatten())
            .collect()
    }
    pub fn set_outputs(&self, outputs: Vec<SecureOutput>) {
        if *self.outputs.borrow() == outputs {
            return;
        }
        self.outputs.replace(outputs);
        self.rebuild_shield(false);
    }
    pub fn outputs(&self) -> Vec<SecureOutput> {
        self.outputs.borrow().clone()
    }
    pub fn is_wallpaper_ready(&self) -> bool {
        let count = self.outputs.borrow().len();
        count > 0
            && self.shields.borrow().len() == count
            && self.wallpapers().iter().all(|p| p.loaded.get())
    }
    fn latest_picture(&self, output: &str) -> Option<Rc<LockWallpaper>> {
        let i = self
            .outputs
            .borrow()
            .iter()
            .position(|o| o.name == output)?;
        self.shields
            .borrow()
            .get(i)?
            .with(NodeView::children)?
            .iter()
            .rev()
            .filter_map(|n| n.with(|n| n.behavior::<LockWallpaper>()).flatten())
            .find(|p| p.loaded.get() && p.has_picture())
    }
    pub fn wallpaper_picture(&self, output: &str) -> Option<Rc<WallpaperPicture>> {
        self.latest_picture(output)?.shared.borrow().clone()
    }
    pub fn wallpaper_image(&self, output: &str) -> Bitmap<'static> {
        self.latest_picture(output)
            .map_or_else(Bitmap::default, |p| p.image.borrow().clone())
    }
    pub fn set_picture_loader(&self, loader: Option<PictureLoader>) {
        self.loader.replace(loader);
    }
    pub fn picture_loader(&self) -> Option<PictureLoader> {
        self.loader.borrow().clone()
    }
    pub fn refresh_shared_picture(&self, selected: &Path) {
        if selected.as_os_str().is_empty() || selected != self.picture() {
            return;
        }
        for wallpaper in self.wallpapers() {
            wallpaper.reload_shared(selected);
        }
    }
    pub fn picture(&self) -> PathBuf {
        self.picture.borrow().clone()
    }
    pub fn settings_file(&self) -> PathBuf {
        self.settings.borrow().clone()
    }
    pub fn set_settings_file(&self, path: PathBuf, crossfade: bool) {
        if *self.settings.borrow() == path {
            return;
        }
        self.settings.replace(path);
        self.refresh_wallpaper(crossfade);
    }
    fn refresh_wallpaper(&self, crossfade: bool) {
        let settings = Settings::new(self.settings_file());
        let path = settings.string_value("Appearance/Wallpaper", DEFAULT_WALLPAPER);
        let file = wallpaper_file(&path);
        self.follow(settings.path(), false);
        self.follow(&file, true);
        self.picture
            .replace(if settings.int_value("Appearance/BackgroundType", 0) == 0 {
                file.clone()
            } else {
                PathBuf::new()
            });
        let key = format!(
            "{}|{}|{}|{}",
            path,
            settings.string_value("Appearance/BackgroundType", "0"),
            settings.string_value("Appearance/BackgroundColor", DEFAULT_BACKGROUND_COLOR),
            modified_ms(&file)
        );
        if *self.wallpaper_key.borrow() == key {
            return;
        }
        self.wallpaper_key.replace(key);
        self.rebuild_shield(crossfade);
    }
    fn follow(&self, path: &Path, picture: bool) {
        let (watched, watch) = if picture {
            (&self.watched_wallpaper, &self.wallpaper_watch)
        } else {
            (&self.watched_settings, &self.settings_watch)
        };
        if *watched.borrow() == path && watch.borrow().is_active() {
            return;
        }
        watched.replace(path.to_path_buf());
        let weak = self.this.clone();
        let next = FileWatch::file(&self.ev, path, move || {
            if let Some(owner) = weak.upgrade() {
                if owner.blocked.get() {
                    return;
                }
                if picture {
                    owner.wallpaper_key.borrow_mut().clear();
                }
                owner.refresh_wallpaper(false);
            }
        })
        .unwrap_or_default();
        drop(watch.replace(next));
    }
    fn rebuild_shield(&self, crossfade: bool) {
        let outputs = self.outputs();
        let shields = {
            let mut shields = self.shields.borrow_mut();
            while shields.len() > outputs.len() {
                let child = shields.pop().unwrap();
                self.shield.with(|n| n.remove_child(&child));
            }
            while shields.len() < outputs.len() {
                let node = Node::with_behavior(
                    "shield",
                    Rc::new(ShieldNode {
                        owner: self.this.clone(),
                    }),
                );
                let Some(reference) = self.shield.with(|n| n.add_child(node).ok()).flatten() else {
                    return;
                };
                shields.push(reference);
            }
            shields.clone()
        };
        for (shield, output) in shields.iter().zip(outputs.iter()) {
            let shown = shield
                .with(|n| {
                    n.set_geometry(output.bounds);
                    let mut shown = false;
                    for child in n.children() {
                        if crossfade
                            && child
                                .with(|n| {
                                    n.behavior::<LockWallpaper>()
                                        .is_some_and(|p| p.loaded.get())
                                })
                                .unwrap_or(false)
                        {
                            shown = true;
                        } else {
                            n.remove_child(&child);
                        }
                    }
                    shown
                })
                .unwrap_or(false);
            let (node, behavior) = LockWallpaper::create(self, output, shown);
            if shield.with(|n| n.add_child(node).is_ok()).unwrap_or(false) {
                behavior.start(self, output.bounds.size());
            }
        }
    }
}
