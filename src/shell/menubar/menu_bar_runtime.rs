// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
// Source MenuBarWindow non-rendering ownership: real shell Panel and status
// surfaces, output geometry/exclusive zone, source material/foreground, menu
// and service state. Embedded renderer/host supplies the actual panel texture
// and popup presentation; this module never manufactures a surrogate GUI.
use super::{
    app_menus_model::AppMenusModel,
    app_menus_view::AppMenusView,
    bar_item,
    battery::StatusFactory,
    device_usage::DeviceUsage,
    menu_bar::MenuBar,
    menu_bar_app_menus::{MenuBarAppMenus, MenuBarAppMenusHost},
    menu_bar_backdrop::MenuBarBackdrop,
    status_items_view::StatusItemsView,
    system_tray_view::{SystemTrayHost, SystemTrayView},
};
use crate::{
    compositor::{fence_watch::SurfaceDispatcher, sub_surface::SurfaceHierarchy},
    render::{glass::GlassParams, renderer::opaque_backdrop},
    shell::{
        common::task_manager::TaskManager,
        shell_window_surface::ShellWindowSurface,
        wallpaper::{
            bar_backdrop::{prefers_white, relative_luminance},
            wallpaper::Wallpaper,
        },
    },
    wm::{
        types::{FocusPolicy, ScreenEdge, WindowRole, WindowStateType},
        window::{Window, WindowObserverId},
        window_manager::{ManagerObserverId, OutputArea, WindowManager},
        window_manager_observer::WindowManagerObserver,
        window_observer::WindowObserver,
    },
};
use lawn_toolkit::{
    base::{
        dbus::Connection,
        event_loop::EventLoop,
        geometry::Rect,
        signal::{Signal, Subscription},
    },
    ui::{
        geometry::{Color, PointF, RectF},
        path::Path,
        theme::{Theme, accent},
    },
};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::PathBuf,
    rc::{Rc, Weak},
};
pub const HEIGHT: i32 = 32;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look {
    pub fill: Color,
    pub gradient: Option<Color>,
    pub light_contents: bool,
    pub maximized: bool,
}
impl Default for Look {
    fn default() -> Self {
        Self {
            fill: Color {
                r: 0,
                g: 0,
                b: 0,
                a: 0,
            },
            gradient: None,
            light_contents: false,
            maximized: false,
        }
    }
}
fn gradient_prefers_white(top: Color, wallpaper: Color) -> bool {
    let alpha = top.a as f64 / 255.;
    let lum = |a: f64, f: f64| {
        let blend = |x: u8, y: u8| (x as f64 + (y as f64 - x as f64) * a) * f;
        relative_luminance(
            blend(wallpaper.r, top.r),
            blend(wallpaper.g, top.g),
            blend(wallpaper.b, top.b),
        )
    };
    let dark_trans = (255. - 217.) / 255.;
    let contrast = |a: f64| (lum(a, 1.) + 0.05) / (lum(a, dark_trans) + 0.05);
    1.05 / (lum(alpha, 1.).max(lum(0., 1.)) + 0.05) >= contrast(alpha).min(contrast(0.))
}
pub struct MenuBarRuntime {
    this: Weak<Self>,
    ev: Rc<EventLoop>,
    manager: Rc<WindowManager>,
    dispatcher: SurfaceDispatcher,
    window: RefCell<Option<ShellWindowSurface>>,
    menu: Rc<MenuBar>,
    apps: Rc<AppMenusModel>,
    view: RefCell<Option<Rc<AppMenusView>>>,
    tray_view: RefCell<Option<Rc<SystemTrayView>>>,
    tray_view_changed: RefCell<Option<Subscription>>,
    device_usage: RefCell<Option<Rc<DeviceUsage>>>,
    device_usage_changed: RefCell<Option<Subscription>>,
    status: Rc<StatusItemsView>,
    backdrop: Rc<MenuBarBackdrop>,
    wallpaper: RefCell<Weak<Wallpaper>>,
    output: RefCell<Option<OutputArea>>,
    theme: RefCell<Theme>,
    look: Cell<Look>,
    interactive_plate: Cell<RectF>,
    blur_plate: Cell<RectF>,
    blur_radius: Cell<i32>,
    observer: Cell<Option<ManagerObserverId>>,
    windows: RefCell<HashMap<u64, (Weak<Window>, WindowObserverId)>>,
    subscriptions: RefCell<Vec<Subscription>>,
    refreshing: Cell<bool>,
    pub frame_requested: Signal<()>,
    pub appearance_changed: Signal<()>,
    pub geometry_changed: Signal<()>,
}
impl MenuBarRuntime {
    /// zone_token belongs to the existing shell owner. No session bus is
    /// opened here; a connected bus and lawn-framework status factory are passed
    /// by the caller. The source renderer can then submit its actual panel texture.
    pub fn new(
        t: &mut SurfaceHierarchy,
        ev: &Rc<EventLoop>,
        dispatcher: SurfaceDispatcher,
        manager: Rc<WindowManager>,
        tasks: Rc<TaskManager>,
        zone_token: u64,
        bus: Option<Connection>,
        settings_path: PathBuf,
        battery: Option<StatusFactory>,
        theme: Theme,
    ) -> Option<Rc<Self>> {
        let mut window = ShellWindowSurface::new(
            t,
            dispatcher.clone(),
            manager.clone(),
            zone_token,
            WindowRole::Panel,
        )?;
        window.set_focus_policy(t, FocusPolicy::NoFocus);
        let menu =
            MenuBar::new_with_tasks(ev, bus.clone(), settings_path, battery, Some(tasks.clone()));
        let apps = AppMenusModel::new(t, ev, dispatcher.clone(), manager.clone(), tasks);
        apps.application_menu()
            .set_session_bus(bus, menu.app_menu_registrar());
        apps.set_icon_theme(theme.icon_theme.clone());
        let status = StatusItemsView::new(t, manager.status_items().clone(), dispatcher.clone());
        let c = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            ev: ev.clone(),
            manager,
            dispatcher,
            window: RefCell::new(Some(window)),
            menu,
            apps,
            view: Default::default(),
            tray_view: Default::default(),
            tray_view_changed: Default::default(),
            device_usage: Default::default(),
            device_usage_changed: Default::default(),
            status,
            backdrop: Rc::new(MenuBarBackdrop::default()),
            wallpaper: Default::default(),
            output: Default::default(),
            theme: RefCell::new(theme),
            look: Default::default(),
            interactive_plate: Default::default(),
            blur_plate: Default::default(),
            blur_radius: Cell::new(0),
            observer: Default::default(),
            windows: Default::default(),
            subscriptions: Default::default(),
            refreshing: Cell::new(false),
            frame_requested: Default::default(),
            appearance_changed: Default::default(),
            geometry_changed: Default::default(),
        });
        let o: Rc<dyn WindowManagerObserver> = c.clone();
        c.observer.set(Some(c.manager.add_observer(&o)));
        for w in c.manager.windows() {
            c.observe(&w);
        }
        c.update_geometry(t);
        c.update_look(t);
        c.update_limits();
        c.update_look(t);
        let w = c.this.clone();
        let a = c.menu.background_changed.connect(move |_| {
            if let Some(c) = w.upgrade() {
                c.schedule_look();
            }
        });
        let w = c.this.clone();
        let b = c.backdrop.changed.connect(move |_| {
            if let Some(c) = w.upgrade() {
                c.schedule_look();
            }
        });
        let w = c.this.clone();
        let d = c.manager.status_items().committed.connect(move |_| {
            if let Some(c) = w.upgrade() {
                c.request_frame();
            }
        });
        let w = c.this.clone();
        let e = c.status.width_changed.connect(move |_| {
            if let Some(c) = w.upgrade() {
                c.request_frame();
            }
        });
        let w = c.this.clone();
        let f = c.menu.time_format_changed.connect(move |_| {
            if let Some(c) = w.upgrade() {
                c.request_frame();
            }
        });
        let w = c.this.clone();
        let g = c.menu.controls_changed.connect(move |_| {
            if let Some(c) = w.upgrade() {
                c.request_frame();
            }
        });
        let w = c.this.clone();
        let h = c.menu.battery().changed.connect(move |_| {
            if let Some(c) = w.upgrade() {
                c.request_frame();
            }
        });
        let w = c.this.clone();
        let i = c.menu.battery().show_percentage_changed.connect(move |_| {
            if let Some(c) = w.upgrade() {
                c.request_frame();
            }
        });
        let w = c.this.clone();
        let j = c.apps.rows_changed.connect(move |_| {
            if let Some(c) = w.upgrade() {
                c.request_frame();
            }
        });
        let w = c.this.clone();
        let k = c
            .menu
            .system_tray()
            .signals
            .rows_inserted
            .connect(move |_| {
                if let Some(c) = w.upgrade() {
                    c.request_frame();
                }
            });
        let w = c.this.clone();
        let l = c.menu.system_tray().signals.rows_removed.connect(move |_| {
            if let Some(c) = w.upgrade() {
                c.request_frame();
            }
        });
        let w = c.this.clone();
        let m = c.menu.system_tray().signals.row_moved.connect(move |_| {
            if let Some(c) = w.upgrade() {
                c.request_frame();
            }
        });
        let w = c.this.clone();
        let n = c.menu.system_tray().signals.data_changed.connect(move |_| {
            if let Some(c) = w.upgrade() {
                c.request_frame();
            }
        });
        c.subscriptions
            .replace(vec![a, b, d, e, f, g, h, i, j, k, l, m, n]);
        Some(c)
    }
    pub fn register_services(&self) -> bool {
        self.menu.register_services()
    }
    pub fn menu_bar(&self) -> &Rc<MenuBar> {
        &self.menu
    }
    pub fn app_menus(&self) -> &Rc<AppMenusModel> {
        &self.apps
    }
    pub fn status_items(&self) -> &Rc<StatusItemsView> {
        &self.status
    }
    pub fn backdrop(&self) -> &Rc<MenuBarBackdrop> {
        &self.backdrop
    }
    pub fn look(&self) -> Look {
        self.look.get()
    }
    pub fn geometry(&self) -> Rect {
        self.window
            .borrow()
            .as_ref()
            .map_or_else(Rect::default, ShellWindowSurface::geometry)
    }
    pub fn surface(&self) -> Option<crate::compositor::sub_surface::SurfaceId> {
        self.window
            .borrow()
            .as_ref()
            .map(ShellWindowSurface::surface)
    }
    pub fn with_window<R>(&self, read: impl FnOnce(&ShellWindowSurface) -> R) -> Option<R> {
        Some(read(self.window.borrow().as_ref()?))
    }
    /// Called by the actual shell renderer while holding the hierarchy, e.g.
    /// ShellWindowSurface::set_panel_texture. No generated/demo bitmap path.
    pub fn with_window_mut<R>(&self, edit: impl FnOnce(&mut ShellWindowSurface) -> R) -> Option<R> {
        Some(edit(self.window.borrow_mut().as_mut()?))
    }
    pub fn attach_app_menu_host(&self, host: Option<Rc<dyn MenuBarAppMenusHost>>) {
        if let Some(old) = self.view.take() {
            old.close();
        }
        self.view.replace(host.map(|h| {
            AppMenusView::new(
                self.apps.clone(),
                h,
                Some(self.menu.power_actions().clone()),
            )
        }));
    }
    /// Source MenuBarWindow::setDeviceUsage: the owner injects the privacy
    /// monitor, and the normal host layout/renderer consumes its accent color.
    pub fn set_device_usage(&self, usage: Option<Rc<DeviceUsage>>) {
        self.device_usage_changed.take();
        if let Some(usage) = &usage {
            let weak = self.this.clone();
            self.device_usage_changed
                .replace(Some(usage.uses_changed.connect(move |_| {
                    if let Some(runtime) = weak.upgrade() {
                        runtime.request_frame();
                    }
                })));
        }
        self.device_usage.replace(usage);
        self.request_frame();
    }
    pub fn device_usage(&self) -> Option<Rc<DeviceUsage>> {
        self.device_usage.borrow().clone()
    }
    pub fn privacy_indicator_color(&self) -> Option<Color> {
        let usage = self.device_usage.borrow();
        let usage = usage.as_ref()?;
        if usage.camera() {
            Some(accent::GREEN)
        } else if usage.microphone() {
            Some(accent::ORANGE)
        } else if usage.system_audio() {
            Some(accent::PURPLE)
        } else {
            None
        }
    }
    /// The actual embedded host owns native Toolkit menu/drag presentation.
    /// Runtime retains the source tray view state on the same SystemTrayModel.
    pub fn attach_system_tray_host(&self, host: Option<Rc<dyn SystemTrayHost>>) {
        self.tray_view_changed.take();
        if let Some(old) = self.tray_view.take() {
            old.close_menu();
        }
        if let Some(host) = host {
            let tray = SystemTrayView::new(&self.ev, self.menu.system_tray().clone(), host);
            let weak = self.this.clone();
            self.tray_view_changed
                .replace(Some(tray.changed.connect(move |_| {
                    if let Some(runtime) = weak.upgrade() {
                        runtime.request_frame();
                    }
                })));
            self.tray_view.replace(Some(tray));
        }
        self.request_frame();
    }
    pub fn system_tray_view(&self) -> Option<Rc<SystemTrayView>> {
        self.tray_view.borrow().clone()
    }
    pub fn app_menus_view(&self) -> Option<Rc<AppMenusView>> {
        self.view.borrow().clone()
    }
    pub fn set_theme(&self, t: &mut SurfaceHierarchy, theme: Theme) {
        self.apps.set_icon_theme(theme.icon_theme.clone());
        self.theme.replace(theme);
        self.update_look(t);
    }
    pub fn follow_wallpaper(&self, t: &mut SurfaceHierarchy, w: Option<&Rc<Wallpaper>>) {
        if let Some(old) = self.wallpaper.borrow().upgrade() {
            old.set_gradient_suppressed(false);
        }
        self.wallpaper
            .replace(w.map(Rc::downgrade).unwrap_or_default());
        self.backdrop.follow(w);
        self.update_look(t);
    }
    pub fn place_status_items(&self, t: &mut SurfaceHierarchy, origin: PointF, height: f64) {
        self.status.place_items(t, origin, height);
    }
    pub fn set_interactive_plate(&self, t: &mut SurfaceHierarchy, plate: RectF) {
        if self.interactive_plate.replace(plate) != plate {
            self.update_plate_blur(t);
        }
    }
    fn request_frame(&self) {
        self.frame_requested.emit(());
    }
    fn schedule_look(&self) {
        let w = self.this.clone();
        self.dispatcher.mutate_when_idle(move |t| {
            if let Some(c) = w.upgrade() {
                c.update_look(t);
            }
        });
    }
    fn update_limits(&self) {
        let geometry = self.geometry();
        let items = self.manager.status_items();
        items.set_bar_origin(geometry.top_left());
        items.set_limits(HEIGHT, HEIGHT.max(geometry.width() / 3));
    }
    fn update_geometry(&self, t: &mut SurfaceHierarchy) {
        if self.refreshing.replace(true) {
            return;
        }
        let output = self.manager.output_areas();
        let out = output
            .iter()
            .find(|o| o.primary)
            .or(output.first())
            .cloned();
        if let Some(o) = out {
            let g = Rect::new(o.bounds.x(), o.bounds.y(), o.bounds.width(), HEIGHT);
            let previous = self.output.borrow().clone();
            if previous
                .as_ref()
                .is_none_or(|p| p.name != o.name || p.bounds != o.bounds)
                || self.geometry() != g
            {
                self.output.replace(Some(o.clone()));
                let mut w = self.window.borrow_mut();
                if let Some(w) = w.as_mut() {
                    // Without a DisplayManager the single-output WM reserves
                    // global (empty-name) exclusive zones. Real outputs use
                    // their negotiated Wayland names.
                    let name = if self.manager.display_manager().is_some() {
                        o.name.clone()
                    } else {
                        String::new()
                    };
                    w.set_output(t, name);
                    w.set_geometry(t, g);
                    w.set_exclusive_zone(t, ScreenEdge::Top, HEIGHT, false);
                    w.show(t);
                    self.manager.status_items().set_bar(
                        t,
                        Some(w.surface()),
                        Some(w.shell_surface()),
                    );
                }
                drop(w);
                self.update_limits();
                self.geometry_changed.emit(());
                self.request_frame();
            } else {
                self.output.replace(Some(o));
            }
        } else if self.output.take().is_some() {
            self.manager.status_items().set_bar(t, None, None);
            if let Some(w) = self.window.borrow_mut().as_mut() {
                w.clear_exclusive_zone(t);
                w.hide(t);
                w.set_geometry(t, Rect::default());
            }
            self.manager.status_items().set_limits(0, 0);
            self.geometry_changed.emit(());
            self.request_frame();
        }
        self.refreshing.set(false);
    }
    fn maxed(&self) -> bool {
        self.output
            .borrow()
            .as_ref()
            .is_some_and(|o| self.manager.has_maximized_window(o.bounds))
    }
    fn update_look(&self, t: &mut SurfaceHierarchy) {
        if self.refreshing.replace(true) {
            return;
        }
        let dark = self.theme.borrow().dark_mode;
        let opaque = opaque_backdrop().is_some();
        let maxed = self.maxed();
        let mut look = Look {
            light_contents: if self.backdrop.is_valid() {
                self.backdrop.use_light_foreground()
            } else {
                dark
            },
            maximized: maxed,
            ..Default::default()
        };
        if maxed {
            look.fill = Color::rgb(0);
            look.light_contents = true;
        } else if opaque {
            look.fill = Color::rgb(if dark { 0x202020 } else { 0xdadada });
            look.light_contents = dark;
        } else if self.menu.is_background_shown() {
            let mean = if self.backdrop.is_valid() {
                self.backdrop.mean_color()
            } else {
                Color::rgb(if dark { 0x1e1e1e } else { 0xf6f6f6 })
            };
            let tone = self.menu.background_tone();
            let tint = Color::rgb(if tone == "dark" || (tone == "system" && dark) {
                0x1e1e1e
            } else {
                0xf6f6f6
            });
            let alpha = self.menu.background_opacity() as f64 / 100.;
            let fill = tint.with_alpha(alpha);
            if self.menu.background_gradient() {
                look.gradient = Some(fill);
                look.light_contents = gradient_prefers_white(fill, mean);
            } else {
                look.fill = fill;
                let blend = |a: u8, b: u8| a as f64 + (b as f64 - a as f64) * alpha;
                look.light_contents = prefers_white(relative_luminance(
                    blend(mean.r, tint.r),
                    blend(mean.g, tint.g),
                    blend(mean.b, tint.b),
                ));
            }
        }
        if let Some(w) = self.wallpaper.borrow().upgrade() {
            w.set_gradient_suppressed(maxed || self.menu.is_background_shown());
        }
        self.look.set(look);
        self.manager.status_items().set_appearance(
            look.light_contents,
            bar_item::text_color(look.light_contents).argb(),
        );
        self.status.bar_changed();
        if let Some(view) = self.view.borrow().as_ref() {
            view.bar_changed();
        }
        if let Some(tray) = self.tray_view.borrow().as_ref() {
            tray.bar_changed();
        }
        self.appearance_changed.emit(());
        self.refreshing.set(false);
        self.update_plate_blur(t);
        self.request_frame();
    }
    fn update_plate_blur(&self, t: &mut SurfaceHierarchy) {
        let look = self.look();
        let g = self.geometry();
        let (plate, radius) = if look.maximized {
            (RectF::default(), 0)
        } else if self.menu.is_background_shown()
            && (!self.menu.background_gradient() || opaque_backdrop().is_some())
        {
            (
                RectF {
                    x: 0.,
                    y: 0.,
                    width: g.width() as f64,
                    height: g.height() as f64,
                },
                0,
            )
        } else {
            let p = self.interactive_plate.get();
            if p.width > 0. && p.height > 0. {
                (p, self.theme.borrow().small_radius.round() as i32)
            } else {
                (RectF::default(), 0)
            }
        };
        if self.blur_plate.get() == plate && self.blur_radius.get() == radius {
            return;
        }
        self.blur_plate.set(plate);
        self.blur_radius.set(radius);
        let rect = if plate.width <= 0. || plate.height <= 0. {
            Rect::default()
        } else {
            Rect::from_edges(
                plate.x.floor() as i32,
                plate.y.floor() as i32,
                (plate.x + plate.width).ceil() as i32,
                (plate.y + plate.height).ceil() as i32,
            )
        };
        let mut path = Path::new();
        if radius > 0 {
            let r = self.theme.borrow().small_radius;
            path.add_rounded_rect(plate, r, r);
        }
        if let Some(w) = self.window.borrow().as_ref() {
            w.set_background_blur(t, rect, radius, GlassParams::default(), path);
        }
    }
    fn observe(&self, w: &Window) {
        if w.role() != WindowRole::Normal || w.is_popup() {
            return;
        }
        if let Some(c) = self.this.upgrade() {
            let o: Rc<dyn WindowObserver> = c;
            let id = w.add_observer(&o);
            self.windows
                .borrow_mut()
                .insert(w.id(), (w.reference(), id));
        }
    }
    fn unobserve(&self, w: &Window) {
        if let Some((_, id)) = self.windows.borrow_mut().remove(&w.id()) {
            w.remove_observer(id);
        }
    }
    fn refresh_maximized(&self, t: &mut SurfaceHierarchy) {
        if self.maxed() != self.look().maximized {
            self.update_look(t);
        }
    }
}
impl WindowManagerObserver for MenuBarRuntime {
    fn on_outputs_changed(&self, t: &mut SurfaceHierarchy) {
        if !self.refreshing.get() {
            self.update_geometry(t);
            self.refresh_maximized(t);
        }
    }
    fn on_window_added(&self, t: &mut SurfaceHierarchy, w: &Window) {
        self.observe(w);
        self.refresh_maximized(t);
    }
    fn on_window_removed(&self, t: &mut SurfaceHierarchy, w: &Window) {
        self.unobserve(w);
        self.refresh_maximized(t);
    }
}
impl WindowObserver for MenuBarRuntime {
    fn on_window_bounds_changed(&self, t: &mut SurfaceHierarchy, w: &Window, _: Rect) {
        if w.state().is_maximized() {
            self.refresh_maximized(t);
        }
    }
    fn on_window_state_type_changed(
        &self,
        t: &mut SurfaceHierarchy,
        _: &Window,
        _: WindowStateType,
    ) {
        self.refresh_maximized(t);
    }
    fn on_window_visibility_changed(&self, t: &mut SurfaceHierarchy, _: &Window, _: bool) {
        self.refresh_maximized(t);
    }
}
impl Drop for MenuBarRuntime {
    fn drop(&mut self) {
        self.subscriptions.get_mut().clear();
        self.tray_view_changed.get_mut().take();
        if let Some(tray) = self.tray_view.get_mut().take() {
            tray.close_menu();
        }
        if let Some(o) = self.observer.take() {
            self.manager.remove_observer(o);
        }
        for (_, (w, id)) in self.windows.get_mut().drain() {
            if let Some(w) = w.upgrade() {
                w.remove_observer(id);
            }
        }
        if let Some(v) = self.view.get_mut().take() {
            v.close();
        }
        if let Some(w) = self.wallpaper.get_mut().upgrade() {
            w.set_gradient_suppressed(false);
        }
        self.backdrop.follow(None);
        let registry = self.manager.status_items().clone();
        let window = self.window.get_mut().take();
        self.dispatcher.mutate_when_idle(move |t| {
            if let Some(w) = window {
                if registry.bar_surface() == Some(w.surface()) {
                    registry.set_bar(t, None, None);
                }
                w.clear_exclusive_zone(t);
                drop(w);
            }
        });
    }
}
