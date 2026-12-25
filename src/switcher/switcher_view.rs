// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source switcher_view.cpp. The WindowCycleController remains the actual
// switch policy. This is its scene/view adapter, not a second switcher.
use super::application_info::{ApplicationInfo, ApplicationInfoCache, FALLBACK_ICON};
use crate::{
    compositor::sub_surface::SurfaceHierarchy,
    decoration::{decoration_theme::Theme, shadow_node::ShadowNode},
    render::{
        glass::GlassParams, renderer::Renderer, rounded_shape::RoundedShape, texture::Texture,
    },
    scene::{
        node::{Content, Node, NodeRef, NodeView},
        node_behavior::NodeBehavior,
        window_visual_node::{WindowVisualState, paint_window_outline},
    },
    wm::{
        shadow_types::ShadowElevation,
        window::Window,
        window_cycle_controller::WindowCycleView,
        window_manager::{ManagerObserverId, WindowManager},
        window_manager_observer::WindowManagerObserver,
    },
};
use lawn_toolkit::{
    base::{
        event_loop::EventLoop,
        geometry::{PointF, Rect, RectF, Size, SizeF},
        settings::Settings,
        timer::Timer,
        transform::AffineTransform,
    },
    ui::{bitmap::Bitmap, embedded_window::EmbeddedWindow, path::Path},
};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    path::PathBuf,
    rc::{Rc, Weak},
    time::Duration,
};
pub const CELL_SIZE: f64 = 108.;
pub const ICON_RATIO: f64 = 96. / 108.;
pub const SELECTION_RATIO: f64 = 98. / 108.;
pub const PADDING: f64 = 16.;
pub const VERTICAL_PADDING: f64 = 18.;
pub const SCREEN_MARGIN: f64 = 40.;
pub const RADIUS: i32 = 36;
pub const SELECTION_RADIUS: f64 = 22.;
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Metrics {
    pub bounds: Rect,
    pub row_x: f64,
    pub cell_size: f64,
    pub count: usize,
    pub scale: f64,
}
fn gcd(mut a: i32, mut b: i32) -> i32 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a
}
pub fn pixel_step(scale: f64) -> i32 {
    let n = (scale * 120.).round() as i32;
    if n > 0 { 120 / gcd(n, 120) } else { 1 }
}
fn snap_up(v: f64, step: i32) -> i32 {
    (v / f64::from(step)).ceil() as i32 * step
}
fn snap_down(v: f64, step: i32) -> i32 {
    (v / f64::from(step)).floor() as i32 * step
}
impl Metrics {
    pub fn new(count: usize, area: Rect, scale: f64) -> Self {
        let step = pixel_step(scale);
        let available = f64::from(area.width()) - 2. * SCREEN_MARGIN - 2. * PADDING;
        // An empty/tiny output has no useful row; keep cell arithmetic defined.
        let cell_size = CELL_SIZE
            .min((available / count.max(1) as f64).floor())
            .max(0.);
        let row = count as f64 * cell_size;
        let size = Size::new(
            snap_up(row + 2. * PADDING, step),
            snap_up(cell_size + 2. * VERTICAL_PADDING, step),
        );
        let row_x = (f64::from(size.width) - row) / 2.;
        let bounds = Rect::new(
            snap_down(
                f64::from(area.x()) + (f64::from(area.width() - size.width)) / 2.,
                step,
            ),
            snap_down(
                f64::from(area.y()) + (f64::from(area.height() - size.height)) / 2.,
                step,
            ),
            size.width,
            size.height,
        );
        Self {
            bounds,
            row_x,
            cell_size,
            count,
            scale,
        }
    }
    pub fn row_y(self) -> f64 {
        (f64::from(self.bounds.height()) - self.cell_size) / 2.
    }
    pub fn icon_pixels(self) -> i32 {
        (CELL_SIZE * ICON_RATIO * self.scale).round() as i32
    }
    pub fn selection_radius(self) -> i32 {
        (SELECTION_RADIUS * self.cell_size / CELL_SIZE).round() as i32
    }
    pub fn icon_rect(self, i: usize) -> RectF {
        let size = self.cell_size * ICON_RATIO;
        RectF::new(
            self.row_x + i as f64 * self.cell_size + (self.cell_size - size) / 2.,
            self.row_y() + (self.cell_size - size) / 2.,
            size,
            size,
        )
    }
    pub fn name_rect(self, selected: i32, hint: SizeF) -> RectF {
        if selected < 0 || selected as usize >= self.count {
            return RectF::default();
        }
        let width = f64::from(self.bounds.width());
        let name_width = hint.width.min((width - 2. * PADDING).max(0.));
        let centre = self.row_x + (f64::from(selected) + 0.5) * self.cell_size;
        let x = PADDING.max((centre - name_width / 2.).min(width - PADDING - name_width));
        let y = self.row_y()
            + (self.cell_size + self.cell_size * ICON_RATIO) / 2.
            + self.cell_size * 10.5 / 108.
            - hint.height / 2.;
        RectF::new(x, y, name_width, hint.height)
    }
    pub fn selection_bounds(self, sel: i32) -> Rect {
        if sel < 0 || sel as usize >= self.count {
            return Rect::default();
        }
        let size = self.cell_size * SELECTION_RATIO;
        let inset = (self.cell_size - size) / 2.;
        RectF::new(
            f64::from(self.bounds.x()) + self.row_x + f64::from(sel) * self.cell_size + inset,
            f64::from(self.bounds.y()) + self.row_y() + inset,
            size,
            size,
        )
        .to_nearest_rect()
    }
    pub fn contains(self, p: PointF) -> bool {
        p.x >= f64::from(self.bounds.x())
            && p.x <= f64::from(self.bounds.right())
            && p.y >= f64::from(self.bounds.y())
            && p.y <= f64::from(self.bounds.bottom())
    }
    pub fn entry_at(self, p: PointF) -> i32 {
        if !self.contains(p) || self.cell_size <= 0. {
            return -1;
        }
        let x = p.x - f64::from(self.bounds.x()) - self.row_x;
        let y = p.y - f64::from(self.bounds.y()) - self.row_y();
        if x < 0. || y < 0. || y >= self.cell_size {
            return -1;
        }
        let i = (x / self.cell_size) as usize;
        if i < self.count { i as i32 } else { -1 }
    }
}
pub fn panel_glass(dark: bool) -> GlassParams {
    GlassParams {
        enabled: true,
        blur_sigma: 8.,
        displacement: 18.,
        chroma: 0.02,
        tint_red: if dark { 0.14 } else { 1. },
        tint_green: if dark { 0.14 } else { 1. },
        tint_blue: if dark { 0.16 } else { 1. },
        tint_alpha: if dark { 0.62 } else { 0.58 },
        ..Default::default()
    }
}
pub fn selection_glass(dark: bool) -> GlassParams {
    let tint = if dark { 1. } else { 0. };
    GlassParams {
        enabled: true,
        blur_sigma: 6.,
        displacement: 12.,
        chroma: 0.02,
        tint_red: tint,
        tint_green: tint,
        tint_blue: tint,
        tint_alpha: if dark { 0.14 } else { 0.12 },
        ..Default::default()
    }
}
/// Actual embedded Toolkit content/PanelTexture boundary. The stage248 headless
/// Toolkit can configure EmbeddedWindow but cannot build its GPUI children.
/// Implementations must supply genuine host frames; no replacement widget
/// painter or made-up pixels are generated here.
pub trait SwitcherContentHost {
    fn layout(
        &self,
        window: &mut EmbeddedWindow,
        entries: &[ApplicationInfo],
        selected: i32,
        metrics: Metrics,
        dark: bool,
        icon_theme: &str,
    );
    fn select(&self, selected: i32);
    fn texture(&self, renderer: &mut dyn Renderer, dirty: bool) -> Option<Rc<dyn Texture>>;
    fn render_image(&self) -> Bitmap<'static>;
    fn image(&self) -> Bitmap<'static>;
    fn release_render_resources(&self);
    fn preload_icon(&self, theme: &str, name: &str, pixels: i32) -> bool;
}
type BundleLookup = Rc<dyn Fn(u64) -> Option<ApplicationInfo>>;
struct Panel(Weak<SwitcherView>);
impl NodeBehavior for Panel {
    fn content(&self) -> Content {
        Content::Translucent
    }
    fn absolute_paint_bounds(&self, node: &NodeView) -> Rect {
        node.absolute_geometry().adjusted(-1, -1, 1, 1)
    }
    fn release_render_resources(&self, _: &NodeView) {
        if let Some(v) = self.0.upgrade() {
            v.release_render_resources();
        }
    }
    fn paint(&self, _: &NodeView, r: &mut dyn Renderer, bounds: Rect) {
        let Some(v) = self.0.upgrade() else {
            return;
        };
        let Some(texture) = v.panel_texture(r) else {
            return;
        };
        let dark = v.dark_mode();
        r.draw_background_blur(
            bounds,
            RADIUS,
            bounds,
            &panel_glass(dark),
            &Path::default(),
            0,
        );
        let selection = v.selection_bounds();
        if !selection.is_empty() {
            r.draw_background_blur(
                selection,
                v.selection_radius(),
                bounds,
                &selection_glass(dark),
                &Path::default(),
                0,
            );
        }
        r.draw_texture_mapped(&*texture, bounds, 1., &AffineTransform::default());
        if let Some(theme) = &v.theme {
            let style = theme.visual_style();
            let shape = RoundedShape {
                bounds: RectF::new(
                    f64::from(bounds.x()),
                    f64::from(bounds.y()),
                    f64::from(bounds.width()),
                    f64::from(bounds.height()),
                ),
                radius: f64::from(RADIUS),
                ..Default::default()
            };
            paint_window_outline(
                r,
                shape,
                &WindowVisualState {
                    shape,
                    draw_outline: true,
                    outline_width_px: style.outline_width_px,
                    outline_color: style.active_outline,
                    highlight_color: style.highlight,
                    ..Default::default()
                },
                1.0,
            );
        }
    }
}
pub struct SwitcherView {
    this: Weak<Self>,
    container: NodeRef,
    manager: Weak<WindowManager>,
    theme: Option<Rc<Theme>>,
    bundle: Option<BundleLookup>,
    apps: RefCell<ApplicationInfoCache>,
    icon_theme: RefCell<String>,
    prefs: PathBuf,
    warm_queue: RefCell<VecDeque<u64>>,
    warm_timer: Rc<Timer>,
    preload_timer: Rc<Timer>,
    observer: Cell<Option<ManagerObserverId>>,
    window: RefCell<Option<EmbeddedWindow>>,
    host: Option<Rc<dyn SwitcherContentHost>>,
    shadow: RefCell<Option<NodeRef>>,
    panel: RefCell<Option<NodeRef>>,
    metrics: Cell<Metrics>,
    entries: RefCell<Vec<ApplicationInfo>>,
    selected: Cell<i32>,
    shown: Cell<bool>,
    dirty: Cell<bool>,
}
impl SwitcherView {
    pub fn new(
        ev: &Rc<EventLoop>,
        container: NodeRef,
        manager: &Rc<WindowManager>,
        theme: Option<Rc<Theme>>,
        bundle: Option<BundleLookup>,
        apps: ApplicationInfoCache,
        prefs: PathBuf,
        host: Option<Rc<dyn SwitcherContentHost>>,
    ) -> Rc<Self> {
        let v = Rc::new_cyclic(|w| Self {
            this: w.clone(),
            container: container.clone(),
            manager: Rc::downgrade(manager),
            theme,
            bundle,
            apps: RefCell::new(apps),
            icon_theme: Default::default(),
            prefs,
            warm_queue: Default::default(),
            warm_timer: Timer::new(ev),
            preload_timer: Timer::new(ev),
            observer: Default::default(),
            window: Default::default(),
            host,
            shadow: Default::default(),
            panel: Default::default(),
            metrics: Cell::new(Metrics::new(0, Rect::default(), 1.)),
            entries: Default::default(),
            selected: Cell::new(-1),
            shown: Default::default(),
            dirty: Default::default(),
        });
        if let Some(theme) = &v.theme {
            let node = ShadowNode::create(theme);
            node.set_visible(false);
            *v.shadow.borrow_mut() = container.with(|p| p.add_child(node).unwrap());
        }
        let node = Node::with_behavior("switcher-panel", Rc::new(Panel(v.this.clone())));
        node.set_visible(false);
        *v.panel.borrow_mut() = container.with(|p| p.add_child(node).unwrap());
        v.warm_timer.set_single_shot(true);
        let w = v.this.clone();
        v.warm_timer.on_timeout(move |_| {
            if let Some(v) = w.upgrade() {
                v.warm_next();
            }
        });
        v.preload_timer.set_single_shot(true);
        let w = v.this.clone();
        v.preload_timer.on_timeout(move |_| {
            if let Some(v) = w.upgrade() {
                v.preload();
            }
        });
        v
    }
    fn ensure_window(&self) {
        if self.window.borrow().is_none() {
            self.window.replace(Some(EmbeddedWindow::new(
                self.panel
                    .borrow()
                    .as_ref()
                    .map_or(1, |p| p.damage_id().value()),
            )));
        }
    }
    pub fn mark_dirty(&self) {
        self.dirty.set(true);
        if self.shown.get() {
            self.notify_panel();
        }
    }
    fn notify_panel(&self) {
        if let Some(panel) = &*self.panel.borrow() {
            panel.with(|p| p.notify_changed());
        }
    }
    pub fn bounds(&self) -> Rect {
        self.metrics.get().bounds
    }
    pub fn metrics(&self) -> Metrics {
        self.metrics.get()
    }
    pub fn entries(&self) -> Vec<ApplicationInfo> {
        self.entries.borrow().clone()
    }
    pub fn selected_name(&self) -> String {
        usize::try_from(self.selected.get())
            .ok()
            .and_then(|i| self.entries.borrow().get(i).map(|e| e.name.clone()))
            .unwrap_or_default()
    }
    pub fn dark_mode(&self) -> bool {
        self.theme.as_ref().is_some_and(|t| t.dark_mode())
    }
    pub fn selection_bounds(&self) -> Rect {
        if self.shown.get() {
            self.metrics.get().selection_bounds(self.selected.get())
        } else {
            Rect::default()
        }
    }
    pub fn selection_radius(&self) -> i32 {
        self.metrics.get().selection_radius()
    }
    pub fn application_info(&self, window: &Window) -> ApplicationInfo {
        let mut info = self
            .bundle
            .as_ref()
            .and_then(|f| f(window.id()))
            .unwrap_or_else(|| {
                self.apps
                    .borrow_mut()
                    .lookup(&window.application_id(), &window.title())
            });
        if info.icon.is_empty() {
            info.icon = FALLBACK_ICON.into();
        }
        let icon = window.icon_file();
        if info.icon == FALLBACK_ICON && !icon.is_empty() {
            info.icon = icon;
        }
        info
    }
    fn output_for(&self, output: &str) -> (Rect, f64) {
        let Some(manager) = self.manager.upgrade() else {
            return (Rect::default(), 1.);
        };
        let area = manager.output_for_new_window();
        if let Some(displays) = manager.display_manager().and_then(|d| d.applied()) {
            for logical in displays.logical_displays {
                if logical.wayland_name == output || (output.is_empty() && logical.bounds == area) {
                    return (logical.bounds, logical.scale.value());
                }
            }
        }
        (area, 1.)
    }
    fn follow_icon_theme(&self) {
        let settings = Settings::new(self.prefs.clone());
        self.icon_theme
            .replace(settings.string_value("Appearance/IconTheme", "Cutefish"));
    }
    fn layout(&self, entries: Vec<ApplicationInfo>, selected: i32, area: Rect, scale: f64) {
        self.follow_icon_theme();
        let m = Metrics::new(entries.len(), area, scale);
        self.metrics.set(m);
        self.selected.set(selected);
        self.entries.replace(entries);
        if let Some(window) = self.window.borrow_mut().as_mut() {
            window.set_scale(scale);
            window.set_size(lawn_toolkit::ui::geometry::SizeF {
                width: f64::from(m.bounds.width()),
                height: f64::from(m.bounds.height()),
            });
            if let Some(host) = &self.host {
                host.layout(
                    window,
                    &self.entries.borrow(),
                    selected,
                    m,
                    self.dark_mode(),
                    &self.icon_theme.borrow(),
                );
            }
        }
        self.dirty.set(true);
    }
    pub fn preload_after(&self, delay: Duration) {
        let _ = self.preload_timer.start_with(delay);
    }
    pub fn preload(&self) {
        self.ensure_window();
        if !self.shown.get() {
            let (a, s) = self.output_for("");
            self.layout(
                vec![ApplicationInfo {
                    name: "Aa".into(),
                    icon: FALLBACK_ICON.into(),
                }],
                0,
                a,
                s,
            );
            if let Some(h) = &self.host {
                h.render_image();
            }
        }
        if let Some(manager) = self.manager.upgrade() {
            self.warm_queue
                .borrow_mut()
                .extend(manager.windows().iter().map(|w| w.id()));
            if self.observer.get().is_none()
                && let Some(v) = self.this.upgrade()
            {
                let o: Rc<dyn WindowManagerObserver> = v;
                self.observer.set(Some(manager.add_observer(&o)));
            }
        }
        if !self.warm_queue.borrow().is_empty() {
            let _ = self.warm_timer.start_with(Duration::ZERO);
        }
    }
    fn warm_next(&self) {
        let Some(id) = self.warm_queue.borrow_mut().pop_front() else {
            return;
        };
        if let Some(w) = self.manager.upgrade().and_then(|m| {
            m.window_by_id(id)
                .filter(|w| m.surface_dispatcher().read(|t| !w.skip_taskbar(t)))
        }) {
            self.apps.borrow_mut().refresh();
            let info = self.application_info(&w);
            let pixels = (CELL_SIZE * ICON_RATIO * self.output_for("").1).round() as i32;
            if let Some(h) = &self.host {
                let theme = self.icon_theme.borrow();
                if !h.preload_icon(&theme, &info.icon, pixels) {
                    h.preload_icon(&theme, FALLBACK_ICON, pixels);
                }
            }
        }
        if !self.warm_queue.borrow().is_empty() {
            let _ = self.warm_timer.start_with(Duration::ZERO);
        }
    }
    pub fn panel_texture(&self, r: &mut dyn Renderer) -> Option<Rc<dyn Texture>> {
        if !self.shown.get() || self.window.borrow().is_none() {
            return None;
        }
        let dirty = self.dirty.replace(false);
        self.host.as_ref()?.texture(r, dirty)
    }
    pub fn render_image(&self) -> Bitmap<'static> {
        if !self.shown.get() || self.window.borrow().is_none() {
            return Bitmap::default();
        }
        let Some(host) = &self.host else {
            return Bitmap::default();
        };
        if self.dirty.replace(false) || host.image().is_null() {
            host.render_image()
        } else {
            host.image()
        }
    }
    pub fn release_render_resources(&self) {
        if let Some(h) = &self.host {
            h.release_render_resources();
        }
    }
}
impl WindowCycleView for SwitcherView {
    fn show_window_cycle(&self, entries: &[Rc<Window>], selected: usize, output: &str) {
        self.ensure_window();
        self.apps.borrow_mut().refresh();
        let list = entries.iter().map(|w| self.application_info(w)).collect();
        let (a, s) = self.output_for(output);
        self.layout(list, selected as i32, a, s);
        self.shown.set(true);
        if let Some(p) = &*self.panel.borrow() {
            p.with(|panel| {
                panel.set_geometry(self.bounds());
                panel.set_visible(true);
            });
        }
        if let Some(s) = &*self.shadow.borrow() {
            s.with(|shadow| {
                ShadowNode::update(
                    shadow,
                    self.bounds(),
                    ShadowElevation::Active,
                    Default::default(),
                    RADIUS,
                    Path::default(),
                );
                shadow.set_visible(true);
            });
        }
        self.notify_panel();
    }
    fn select_window_cycle_entry(&self, i: usize) {
        if self.selected.replace(i as i32) != i as i32 {
            if let Some(h) = &self.host {
                h.select(i as i32);
            }
            self.mark_dirty();
        } else if self.shown.get() {
            self.notify_panel();
        }
    }
    fn hide_window_cycle(&self) {
        self.shown.set(false);
        for node in [self.panel.borrow().clone(), self.shadow.borrow().clone()]
            .into_iter()
            .flatten()
        {
            node.with(|n| n.set_visible(false));
        }
    }
    fn window_cycle_view_contains(&self, p: PointF) -> bool {
        self.shown.get() && self.metrics.get().contains(p)
    }
    fn window_cycle_entry_at(&self, p: PointF) -> i32 {
        if self.shown.get() {
            self.metrics.get().entry_at(p)
        } else {
            -1
        }
    }
}
impl WindowManagerObserver for SwitcherView {
    fn on_window_added(&self, _: &mut SurfaceHierarchy, w: &Window) {
        self.warm_queue.borrow_mut().push_back(w.id());
        if !self.warm_timer.is_active() {
            let _ = self.warm_timer.start_with(Duration::from_millis(200));
        }
    }
}
impl Drop for SwitcherView {
    fn drop(&mut self) {
        if let Some(m) = self.manager.upgrade()
            && let Some(id) = self.observer.take()
        {
            m.remove_observer(id);
        }
        for node in [self.panel.get_mut().take(), self.shadow.get_mut().take()]
            .into_iter()
            .flatten()
        {
            self.container.with(|p| p.remove_child(&node));
        }
        self.release_render_resources();
    }
}
