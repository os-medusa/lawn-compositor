// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Native source Wallpaper owner: a new picture and its bar verdict are
// committed in the same loop turn. No invented renderer or GPUI window.
use super::{
    bar_backdrop::{
        BAR_HEIGHT, GRADIENT_HEIGHT, Sample, Style, sample_color, sample_strip, strip,
        style_for_sample,
    },
    wallpaper_cache::{RequestHandle, WallpaperCache},
};
use crate::{
    compositor::{output::Output, sub_surface::SurfaceHierarchy},
    render::renderer::{Color, opaque_backdrop},
    scene::{
        node::{Node, NodeRef},
        wallpaper_node::{Gradient, WallpaperNode},
        wallpaper_picture::WallpaperPicture,
    },
    wm::{
        window_manager::{ManagerObserverId, WindowManager},
        window_manager_observer::WindowManagerObserver,
    },
};
use lawn_toolkit::{
    base::{
        event_loop::EventLoop,
        geometry::{Rect, Size},
        signal::Signal,
        thread_pool::{Job, ThreadPool},
    },
    ui::geometry::Color as UiColor,
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    path::{Path, PathBuf},
    rc::{Rc, Weak},
};
const MAX_SAMPLES: usize = 8;
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Background {
    pub kind: i32,
    pub path: PathBuf,
    pub color: UiColor,
}
impl Default for Background {
    fn default() -> Self {
        Self {
            kind: 0,
            path: PathBuf::new(),
            color: UiColor::rgb(0x2b8ada),
        }
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct WallpaperOutput {
    pub name: String,
    pub bounds: Rect,
    pub scale: f64,
    pub primary: bool,
    pub pixel_size: Size,
}
impl WallpaperOutput {
    /// For an actual selected native output, retain its oriented mode pixels
    /// instead of multiplying the rounded logical size at fractional scale.
    pub fn from_output(output: &Output, primary: bool) -> Self {
        Self {
            name: output.name.clone(),
            bounds: output.logical_bounds(),
            scale: output.scale.value(),
            primary,
            pixel_size: output.oriented_pixel_size(),
        }
    }
}
fn opaque_color(color: UiColor) -> Color {
    let alpha = f32::from(color.a) / 255.;
    Color {
        r: f32::from(color.r) / 255. * alpha,
        g: f32::from(color.g) / 255. * alpha,
        b: f32::from(color.b) / 255. * alpha,
        a: 1.,
    }
}
pub fn bar_rows_for(size: Size, device_size: Size) -> i32 {
    (f64::from(BAR_HEIGHT) * f64::from(device_size.height) / f64::from(size.height.max(1))).round()
        as i32
}
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct SampleKey {
    path: PathBuf,
    width: i32,
    height: i32,
    rows: i32,
}
impl SampleKey {
    fn new(path: &Path, size: Size, rows: i32) -> Self {
        Self {
            path: path.to_path_buf(),
            width: size.width,
            height: size.height,
            rows,
        }
    }
}
struct Screen {
    output: WallpaperOutput,
    node: NodeRef,
    _owned_node: Option<Node>,
    bar_rows: i32,
    generation: u64,
    active: bool,
    pending_path: PathBuf,
    pending_size: Size,
    request: Option<RequestHandle>,
    restrip: Option<RequestHandle>,
    pending_done: bool,
    pending_picture: Option<Rc<WallpaperPicture>>,
    sampling: Job,
    shown_path: PathBuf,
    shown_size: Size,
    showing_image: bool,
    showing_color: bool,
}
impl Screen {
    fn new(output: WallpaperOutput, container: Option<&NodeRef>) -> Self {
        let mut owner = Some(WallpaperNode::create());
        let node = owner.as_ref().unwrap().reference();
        if let Some(container) = container {
            container.with(|parent| match parent.add_child(owner.take().unwrap()) {
                Ok(reference) => parent.lower(&reference),
                Err(detached) => owner = Some(detached),
            });
        }
        node.with(|node| WallpaperNode::set_color(node, Color::default()));
        let bar_rows = bar_rows_for(output.bounds.size(), output.pixel_size);
        Self {
            output,
            node,
            _owned_node: owner,
            bar_rows,
            generation: 0,
            active: true,
            pending_path: PathBuf::new(),
            pending_size: Size::default(),
            request: None,
            restrip: None,
            pending_done: false,
            pending_picture: None,
            sampling: Job::default(),
            shown_path: PathBuf::new(),
            shown_size: Size::default(),
            showing_image: false,
            showing_color: false,
        }
    }
    fn detach(&self) {
        if self._owned_node.is_some() {
            return;
        }
        if let Some(parent) = self.node.with(|n| n.parent()).flatten() {
            parent.with(|parent| parent.remove_child(&self.node));
        }
    }
    fn retire(&mut self) {
        self.active = false;
        self.generation = self.generation.wrapping_add(1);
        self.request.take();
        self.restrip.take();
        self.sampling.cancel();
        self.detach();
    }
    fn swap_pending(&self) -> bool {
        self.pending_path != self.shown_path || self.pending_size != self.shown_size
    }
}

pub struct Wallpaper {
    this: Weak<Self>,
    ev: Rc<EventLoop>,
    manager: Rc<WindowManager>,
    observer: Cell<Option<ManagerObserverId>>,
    // Actual source Shell::outputAreas fallback until the applied display owner is connected.
    explicit_outputs: Cell<bool>,
    cache: Rc<WallpaperCache>,
    background: RefCell<Option<Background>>,
    screens: RefCell<Vec<Rc<RefCell<Screen>>>>,
    samples: RefCell<BTreeMap<SampleKey, Sample>>,
    judged: Cell<bool>,
    style: Cell<Style>,
    gradient_suppressed: Cell<bool>,
    pub background_changed: Signal<()>,
    pub judgement_changed: Signal<()>,
}
impl Wallpaper {
    pub fn new(
        t: &mut SurfaceHierarchy,
        ev: &Rc<EventLoop>,
        manager: Rc<WindowManager>,
        cache_directory: PathBuf,
    ) -> Rc<Self> {
        let wallpaper = Rc::new_cyclic(|weak| Self {
            this: weak.clone(),
            ev: ev.clone(),
            manager,
            observer: Cell::new(None),
            explicit_outputs: Cell::new(false),
            cache: WallpaperCache::new(ev, cache_directory),
            background: RefCell::default(),
            screens: RefCell::default(),
            samples: RefCell::default(),
            judged: Cell::new(false),
            style: Cell::new(Style::default()),
            gradient_suppressed: Cell::new(false),
            background_changed: Signal::default(),
            judgement_changed: Signal::default(),
        });
        let observer: Rc<dyn WindowManagerObserver> = wallpaper.clone();
        wallpaper
            .observer
            .set(Some(wallpaper.manager.add_observer(&observer)));
        wallpaper.update_fallback_outputs(t);
        wallpaper
    }
    pub fn cache(&self) -> &Rc<WallpaperCache> {
        &self.cache
    }
    pub fn background(&self) -> Background {
        self.background.borrow().clone().unwrap_or_default()
    }
    pub fn is_judged(&self) -> bool {
        self.judged.get()
    }
    pub fn style(&self) -> Style {
        self.style.get()
    }
    pub fn node(&self, output: &str) -> Option<NodeRef> {
        self.screens.borrow().iter().find_map(|screen| {
            let screen = screen.borrow();
            (screen.output.name == output).then(|| screen.node.clone())
        })
    }
    pub fn nodes(&self) -> Vec<NodeRef> {
        self.screens
            .borrow()
            .iter()
            .map(|screen| screen.borrow().node.clone())
            .collect()
    }
    pub fn is_ready(&self) -> bool {
        let background = self.background.borrow();
        let Some(background) = background.as_ref() else {
            return false;
        };
        let screens = self.screens.borrow();
        if screens.is_empty() {
            return false;
        }
        if background.kind != 0 {
            return true;
        }
        screens.iter().all(|screen| {
            let s = screen.borrow();
            let committed = !s.swap_pending() && s.showing_image;
            let failed = s.pending_done && s.pending_picture.is_none();
            committed || failed || s.showing_color
        })
    }
    pub fn load_picture(
        &self,
        path: &Path,
        size: Size,
        device_size: Size,
        done: impl FnOnce(Option<Rc<WallpaperPicture>>) + 'static,
    ) -> Option<RequestHandle> {
        self.cache
            .load_picture(path, device_size, bar_rows_for(size, device_size), done)
    }
    pub fn set_background(&self, background: Background) {
        if self.background.borrow().as_ref() == Some(&background) {
            return;
        }
        self.background.replace(Some(background));
        let screens = self.screens.borrow().clone();
        for screen in screens {
            self.reload(&screen);
        }
        self.background_changed.emit(());
    }
    pub fn set_native_outputs(&self, t: &mut SurfaceHierarchy, outputs: &[(Output, bool)]) {
        if outputs.is_empty() {
            self.explicit_outputs.set(false);
            self.update_fallback_outputs(t);
            return;
        }
        let mut outputs: Vec<_> = outputs
            .iter()
            .map(|(output, primary)| WallpaperOutput::from_output(output, *primary))
            .filter(|output| !output.bounds.is_empty())
            .collect();
        if outputs.is_empty() {
            self.explicit_outputs.set(false);
            self.update_fallback_outputs(t);
            return;
        }
        self.explicit_outputs.set(true);
        // Stable primary-first order is source Shell::updateOutputs.
        outputs.sort_by_key(|output| !output.primary);
        self.update_outputs(t, outputs);
    }
    fn update_fallback_outputs(&self, t: &mut SurfaceHierarchy) {
        if self.explicit_outputs.get() {
            return;
        }
        let outputs = self
            .manager
            .output_areas()
            .into_iter()
            .enumerate()
            .map(|(index, area)| WallpaperOutput {
                name: String::new(),
                bounds: area.bounds,
                scale: area.scale,
                primary: index == 0,
                pixel_size: Size::new(
                    (f64::from(area.bounds.width()) * area.scale).round() as i32,
                    (f64::from(area.bounds.height()) * area.scale).round() as i32,
                ),
            })
            .collect();
        self.update_outputs(t, outputs);
    }
    fn update_outputs(&self, t: &mut SurfaceHierarchy, outputs: Vec<WallpaperOutput>) {
        let mut changed = vec![];
        {
            let mut screens = self.screens.borrow_mut();
            screens.retain(|screen| {
                let mut screen = screen.borrow_mut();
                if outputs.iter().any(|o| o.name == screen.output.name) {
                    true
                } else {
                    screen.retire();
                    false
                }
            });
            let container = t.surface_container();
            for output in outputs {
                let existing = screens
                    .iter()
                    .find(|screen| screen.borrow().output.name == output.name)
                    .cloned();
                let fresh = existing.is_none();
                let screen = existing.unwrap_or_else(|| {
                    let screen = Rc::new(RefCell::new(Screen::new(
                        output.clone(),
                        container.as_ref(),
                    )));
                    screens.push(screen.clone());
                    screen
                });
                let reload = {
                    let mut s = screen.borrow_mut();
                    let rows = bar_rows_for(output.bounds.size(), output.pixel_size);
                    let reload = fresh
                        || output.pixel_size != s.output.pixel_size
                        || rows != s.bar_rows
                        || output.primary != s.output.primary;
                    s.output = output;
                    s.bar_rows = rows;
                    s.node.with(|node| node.set_geometry(s.output.bounds));
                    reload
                };
                if reload {
                    changed.push(screen);
                }
            }
        }
        for screen in changed {
            self.reload(&screen);
        }
        self.update_gradient();
        self.update_shown_pictures();
    }
    fn reload(&self, screen: &Rc<RefCell<Screen>>) {
        let background = self.background.borrow().clone();
        let (generation, request) = {
            let mut s = screen.borrow_mut();
            if !s.active {
                return;
            }
            s.generation = s.generation.wrapping_add(1);
            s.request.take();
            s.restrip.take();
            s.sampling.cancel();
            s.pending_done = false;
            s.pending_picture.take();
            let Some(background) = background.as_ref() else {
                return;
            };
            if background.kind != 0 {
                s.pending_path.clear();
                s.pending_size = Size::default();
                s.shown_path.clear();
                s.shown_size = Size::default();
                s.showing_image = false;
                s.showing_color = true;
                s.node.with(|node| {
                    WallpaperNode::set_picture(node, None);
                    WallpaperNode::set_color(node, opaque_color(background.color));
                });
                (s.generation, None)
            } else {
                if s.output.pixel_size.is_empty() {
                    return;
                }
                s.pending_path = background.path.clone();
                s.pending_size = s.output.pixel_size;
                (
                    s.generation,
                    s.swap_pending()
                        .then(|| (s.pending_path.clone(), s.pending_size, s.bar_rows)),
                )
            }
        };
        let background = background.unwrap();
        if background.kind != 0 {
            if screen.borrow().output.primary {
                self.publish(true, style_for_sample(sample_color(background.color)));
            }
            self.update_gradient();
            self.update_shown_pictures();
            return;
        }
        if let Some((path, size, rows)) = request {
            self.update_shown_pictures();
            let weak = self.this.clone();
            let target = Rc::downgrade(screen);
            let request = self.cache.load_picture(&path, size, rows, move |picture| {
                if let (Some(wallpaper), Some(screen)) = (weak.upgrade(), target.upgrade()) {
                    if screen.borrow().generation != generation {
                        return;
                    }
                    {
                        let mut s = screen.borrow_mut();
                        s.pending_done = true;
                        s.pending_picture = picture;
                    }
                    wallpaper.try_commit(&screen);
                }
            });
            if screen.borrow().generation == generation {
                screen.borrow_mut().request = request;
            }
            return;
        }
        self.try_commit(screen);
    }
    fn try_commit(&self, screen: &Rc<RefCell<Screen>>) {
        let background = self.background.borrow().clone();
        let Some(background) = background.filter(|background| background.kind == 0) else {
            return;
        };
        let (swap, primary, key, picture, generation) = {
            let mut s = screen.borrow_mut();
            if !s.active {
                return;
            }
            let swap = s.swap_pending();
            if swap && !s.pending_done {
                return;
            }
            if swap && s.pending_picture.is_none() {
                if !s.showing_image {
                    s.showing_color = true;
                    s.node.with(|node| {
                        WallpaperNode::set_color(node, opaque_color(background.color))
                    });
                    drop(s);
                    self.update_gradient();
                }
                return;
            }
            let key = SampleKey::new(&s.pending_path, s.pending_size, s.bar_rows);
            let picture = if swap {
                s.pending_picture.clone()
            } else {
                s.node
                    .with(|node| {
                        node.behavior::<WallpaperNode>()
                            .and_then(|behavior| behavior.picture())
                    })
                    .flatten()
            };
            (swap, s.output.primary, key, picture, s.generation)
        };
        if primary && !self.samples.borrow().contains_key(&key) {
            {
                let s = screen.borrow();
                if s.sampling.is_pending() || s.restrip.is_some() {
                    return;
                }
                if picture
                    .as_ref()
                    .is_some_and(|picture| picture.bar_rows() != s.bar_rows)
                {
                    drop(s);
                    self.restrip(screen, picture.unwrap(), generation);
                    return;
                }
            }
            let bar_strip = picture
                .map(|picture| picture.bar_strip())
                .unwrap_or_default();
            let weak = self.this.clone();
            let target = Rc::downgrade(screen);
            let job = ThreadPool::global().run(
                &self.ev,
                move || sample_strip(&bar_strip),
                move |sample| {
                    if let (Some(wallpaper), Some(screen)) = (weak.upgrade(), target.upgrade()) {
                        if screen.borrow().generation != generation {
                            return;
                        }
                        {
                            let mut samples = wallpaper.samples.borrow_mut();
                            if samples.len() >= MAX_SAMPLES {
                                samples.clear();
                            }
                            samples.insert(key, sample);
                        }
                        wallpaper.try_commit(&screen);
                    }
                },
            );
            screen.borrow_mut().sampling = job;
            return;
        }
        let sample = {
            let mut s = screen.borrow_mut();
            if swap {
                let picture = s.pending_picture.take();
                s.node
                    .with(|node| WallpaperNode::set_picture(node, picture));
                s.shown_path = s.pending_path.clone();
                s.shown_size = s.pending_size;
            }
            s.showing_image = true;
            s.showing_color = false;
            if primary {
                self.samples
                    .borrow()
                    .get(&SampleKey::new(&s.shown_path, s.shown_size, s.bar_rows))
                    .copied()
            } else {
                None
            }
        };
        if let Some(sample) = sample {
            self.publish(sample.valid, style_for_sample(sample));
        }
        self.update_gradient();
        self.update_shown_pictures();
    }
    fn restrip(
        &self,
        screen: &Rc<RefCell<Screen>>,
        picture: Rc<WallpaperPicture>,
        generation: u64,
    ) {
        let (path, size, rows) = {
            let s = screen.borrow();
            (s.pending_path.clone(), s.pending_size, s.bar_rows)
        };
        let weak = self.this.clone();
        let target = Rc::downgrade(screen);
        let request = self.cache.load(&path, size, move |image| {
            if let (Some(wallpaper), Some(screen)) = (weak.upgrade(), target.upgrade()) {
                if screen.borrow().generation != generation {
                    return;
                }
                let weak = wallpaper.this.clone();
                let target = Rc::downgrade(&screen);
                let job = ThreadPool::global().run(
                    &wallpaper.ev,
                    move || strip(&image, rows),
                    move |bar_strip| {
                        if let (Some(wallpaper), Some(screen)) = (weak.upgrade(), target.upgrade())
                        {
                            if screen.borrow().generation != generation {
                                return;
                            }
                            screen.borrow_mut().restrip.take();
                            let bar_strip = if bar_strip.is_null() {
                                picture.bar_strip()
                            } else {
                                bar_strip
                            };
                            picture.set_bar_strip(bar_strip, rows);
                            wallpaper.try_commit(&screen);
                        }
                    },
                );
                screen.borrow_mut().sampling = job;
            }
        });
        if screen.borrow().generation == generation {
            screen.borrow_mut().restrip = request;
        }
    }
    fn update_shown_pictures(&self) {
        let mut pictures = vec![];
        for screen in self.screens.borrow().iter() {
            let s = screen.borrow();
            if s.showing_image {
                pictures.push((s.shown_path.clone(), s.shown_size));
            }
            if !s.pending_path.as_os_str().is_empty() {
                pictures.push((s.pending_path.clone(), s.pending_size));
            }
        }
        self.cache.set_shown(&pictures);
    }
    fn publish(&self, judged: bool, style: Style) {
        if judged == self.judged.get() && style == self.style.get() {
            return;
        }
        self.judged.set(judged);
        self.style.set(style);
        self.update_gradient();
        self.judgement_changed.emit(());
    }
    pub fn set_gradient_suppressed(&self, suppressed: bool) {
        if self.gradient_suppressed.replace(suppressed) != suppressed {
            self.update_gradient();
        }
    }
    pub fn theme_changed(&self) {
        self.update_gradient();
    }
    fn update_gradient(&self) {
        let style = self.style.get();
        for screen in self.screens.borrow().iter() {
            let s = screen.borrow();
            let shows = s.output.primary
                && self.judged.get()
                && style.gradient_visible
                && !self.gradient_suppressed.get()
                && opaque_backdrop().is_none()
                && (s.showing_image || s.showing_color);
            s.node.with(|node| {
                WallpaperNode::set_gradient(
                    node,
                    shows.then_some(Gradient {
                        color: style.gradient_color,
                        height: GRADIENT_HEIGHT,
                    }),
                )
            });
        }
    }
}
impl WindowManagerObserver for Wallpaper {
    fn on_outputs_changed(&self, t: &mut SurfaceHierarchy) {
        self.update_fallback_outputs(t);
    }
}
impl Drop for Wallpaper {
    fn drop(&mut self) {
        if let Some(observer) = self.observer.take() {
            self.manager.remove_observer(observer);
        }
        for screen in self.screens.borrow().iter() {
            screen.borrow_mut().retire();
        }
    }
}
