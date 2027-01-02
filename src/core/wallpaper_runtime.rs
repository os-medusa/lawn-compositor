//! Own the existing native Wallpaper in the real session scene. One instance
//! follows the authoritative applied display configuration, appearance and
//! session epoch; no embedded UI/backend or external process is fabricated.
use crate::{
    compositor::{
        capture_source::CaptureSource, fence_watch::SurfaceDispatcher,
        sub_surface::SurfaceHierarchy,
    },
    decoration::decoration_theme::{Theme, ThemeObserver},
    display::display_manager::DisplayManager,
    render::renderer::opaque_backdrop,
    session::{
        session_controller::{SessionController, SessionObserverId},
        session_state::{SessionObserver, SessionState},
    },
    shell::{
        menubar::{menu_bar::BackgroundPreferences, panel_appearance::PanelAppearance},
        wallpaper::{
            bar_backdrop::{sample_color, style_for_sample},
            wallpaper::Wallpaper,
        },
    },
    wm::{
        types::{WindowRole, WindowStateType},
        window::{Window, WindowObserverId},
        window_manager::{ManagerObserverId, OutputArea, WindowManager},
        window_manager_observer::WindowManagerObserver,
        window_observer::WindowObserver,
    },
};
use lawn_toolkit::base::{
    dbus::Connection,
    event_loop::EventLoop,
    file_watcher::FileWatch,
    geometry::Rect,
    settings::Settings,
    signal::{Signal, Subscription},
};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    io,
    path::PathBuf,
    rc::{Rc, Weak},
};

pub struct WallpaperDependencies<'a> {
    pub event_loop: &'a Rc<EventLoop>,
    pub compositor: SurfaceDispatcher,
    pub windows: Rc<WindowManager>,
    pub display: Rc<DisplayManager>,
    pub session: Rc<SessionController>,
    pub theme: Rc<Theme>,
    pub appearance_bus: Option<Connection>,
    /// Empty paths use the existing source defaults.
    pub cache_directory: PathBuf,
    pub services_settings: PathBuf,
    pub shell_settings: PathBuf,
    pub managed_root: PathBuf,
    pub location_settings: PathBuf,
}

pub struct WallpaperRuntime {
    event_loop: Weak<EventLoop>,
    this: Weak<Self>,
    pub wallpaper: Rc<Wallpaper>,
    compositor: SurfaceDispatcher,
    windows: Weak<WindowManager>,
    display: Weak<DisplayManager>,
    session: Weak<SessionController>,
    theme: Weak<Theme>,
    display_subscription: RefCell<Option<Subscription>>,
    appearance_subscriptions: RefCell<Vec<Subscription>>,
    panel_settings: RefCell<Settings>,
    panel_watch: RefCell<Option<FileWatch>>,
    panel_state: RefCell<BTreeMap<String, PanelAppearance>>,
    panel_revision: Cell<u64>,
    panel_admission_epoch: Cell<Option<u64>>,
    pub panel_appearance_changed: Signal<()>,
    manager_observer: Cell<Option<ManagerObserverId>>,
    session_observer: Cell<Option<SessionObserverId>>,
    window_observers: RefCell<BTreeMap<u64, (Weak<Window>, WindowObserverId)>>,
    captured_outputs: RefCell<BTreeSet<String>>,
    refreshing: Cell<bool>,
    stopped: Cell<bool>,
}
struct Refresh<'a>(&'a Cell<bool>);
impl Drop for Refresh<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}
impl WallpaperRuntime {
    pub fn attach(d: WallpaperDependencies<'_>) -> io::Result<Rc<Self>> {
        let wallpaper = d.compositor.mutate(|tree| {
            Wallpaper::with_managed_settings(
                tree,
                d.event_loop,
                d.windows.clone(),
                d.cache_directory,
                d.services_settings,
                d.managed_root,
                d.location_settings,
            )
        })?;
        let this = Rc::new_cyclic(|weak| Self {
            event_loop: Rc::downgrade(d.event_loop),
            this: weak.clone(),
            wallpaper,
            compositor: d.compositor,
            windows: Rc::downgrade(&d.windows),
            display: Rc::downgrade(&d.display),
            session: Rc::downgrade(&d.session),
            theme: Rc::downgrade(&d.theme),
            display_subscription: RefCell::new(None),
            appearance_subscriptions: RefCell::default(),
            panel_settings: RefCell::new(Settings::new(d.shell_settings.clone())),
            panel_watch: RefCell::default(),
            panel_state: RefCell::default(),
            panel_revision: Cell::default(),
            panel_admission_epoch: Cell::new(None),
            panel_appearance_changed: Signal::default(),
            manager_observer: Cell::new(None),
            session_observer: Cell::new(None),
            window_observers: RefCell::default(),
            captured_outputs: RefCell::default(),
            refreshing: Cell::new(false),
            stopped: Cell::new(false),
        });
        let weak = Rc::downgrade(&this);
        this.panel_watch.replace(
            FileWatch::file(d.event_loop, &d.shell_settings, move || {
                if let Some(this) = weak.upgrade() {
                    this.panel_settings.borrow_mut().reload();
                    this.refresh_panel_appearance();
                }
            })
            .ok(),
        );
        let weak = Rc::downgrade(&this);
        let judgement = this.wallpaper.judgement_changed.connect(move |_| {
            if let Some(this) = weak.upgrade() {
                this.refresh_panel_appearance();
            }
        });
        let weak = Rc::downgrade(&this);
        let background = this.wallpaper.background_changed.connect(move |_| {
            if let Some(this) = weak.upgrade() {
                this.refresh_panel_appearance();
            }
        });
        this.appearance_subscriptions
            .replace(vec![judgement, background]);
        let wm: Rc<dyn WindowManagerObserver> = this.clone();
        this.manager_observer.set(Some(d.windows.add_observer(&wm)));
        for w in d.windows.windows() {
            this.observe_window(&w);
        }
        let theme: Rc<dyn ThemeObserver> = this.clone();
        d.theme.add_observer(&theme);
        this.on_theme_changed();
        this.wallpaper.follow_session(Some(&d.session));
        let session: Rc<dyn SessionObserver> = this.clone();
        this.session_observer
            .set(Some(d.session.add_observer(&session)));
        let weak = Rc::downgrade(&this);
        let dispatcher = this.compositor.clone();
        this.display_subscription
            .replace(Some(d.display.displays_changed.connect(move |_| {
                let weak = weak.clone();
                dispatcher.mutate_when_idle(move |tree| {
                    if let Some(this) = weak.upgrade() {
                        this.synchronize_outputs(tree);
                    }
                });
            })));
        // The callback reads current applied state at execution, not a stale
        // snapshot from an earlier pending hardware transaction.
        this.compositor
            .mutate(|tree| this.synchronize_outputs(tree))?;
        if let Some(bus) = d.appearance_bus {
            this.wallpaper.follow_appearance(Some(bus));
        } else {
            this.wallpaper.appearance_unavailable();
        }
        Ok(this)
    }
    fn observe_window(&self, window: &Window) {
        if self.window_observers.borrow().contains_key(&window.id()) {
            return;
        }
        let Some(this) = self.this.upgrade() else {
            return;
        };
        let observer: Rc<dyn WindowObserver> = this;
        let id = window.add_observer(&observer);
        self.window_observers
            .borrow_mut()
            .insert(window.id(), (window.reference(), id));
    }
    fn unobserve_window(&self, window: &Window) {
        if let Some((_, id)) = self.window_observers.borrow_mut().remove(&window.id()) {
            window.remove_observer(id);
        }
    }
    fn synchronize_outputs(&self, tree: &mut SurfaceHierarchy) {
        if self.stopped.get() {
            return;
        }
        let applied = self.display.upgrade().and_then(|d| d.applied());
        self.wallpaper
            .set_display_configuration(tree, applied.as_ref());
        self.refresh(tree);
    }
    fn capture_allowed(&self) -> bool {
        !self.stopped.get()
            && self
                .session
                .upgrade()
                .is_some_and(|s| s.allows_capture() && !s.is_sleeping() && s.seat_active())
    }
    /// Internal screenshot/desktop-preview source ONLY. Never exports the
    /// desktop via foreign-toplevel-list or grants clipboard/capture access
    /// to a layer-shell namespace. Existing ImageCaptureManager still checks
    /// the session capture epoch at job admission and completion.
    pub fn desktop_source(
        &self,
        tree: &SurfaceHierarchy,
        output_name: &str,
    ) -> Option<Rc<CaptureSource>> {
        if !self.capture_allowed() {
            return None;
        }
        let manager = self.windows.upgrade()?;
        let output = manager
            .output_areas()
            .into_iter()
            .find(|o| o.name == output_name)?;
        let desktop = manager.windows().into_iter().rev().find(|w| {
            w.role() == WindowRole::Desktop
                && w.is_visible()
                && !w.is_retired()
                && manager.output_bounds_for_window(Some(w)) == output.bounds
                && w.node().is_some_and(|node| {
                    node.with(|n| !n.is_excluded_from_capture())
                        .unwrap_or(false)
                })
        });
        let wallpaper_name = if self.wallpaper.node(output_name).is_some() {
            output_name
        } else if manager.display_manager().is_none() {
            ""
        } else {
            return None;
        };
        let source =
            self.wallpaper
                .desktop_capture_source(tree, desktop.as_deref(), wallpaper_name)?;
        self.captured_outputs
            .borrow_mut()
            .insert(output_name.to_owned());
        Some(source)
    }
    /// Read-only compositor-owned per-output state. Absence means the output
    /// or the active session is unavailable, not a guessed wallpaper sample.
    pub fn panel_appearance(&self, output: &str) -> Option<(u64, PanelAppearance)> {
        self.panel_state
            .borrow()
            .get(output)
            .copied()
            .map(|state| (self.panel_revision.get(), state))
    }
    pub fn panel_appearance_snapshot(&self) -> (u64, BTreeMap<String, PanelAppearance>) {
        (self.panel_revision.get(), self.panel_state.borrow().clone())
    }
    pub(crate) fn panel_event_loop(&self) -> Weak<EventLoop> {
        self.event_loop.clone()
    }

    /// Read the existing published appearance for one current output only.
    /// A retained publication or a newly reused output name must not lend
    /// an old projection to a new native Panel. Withhold the state until
    /// the source and the current applied WM appearance agree.
    pub(crate) fn scoped_panel_appearance(
        &self,
        session: &Rc<SessionController>,
        manager: &Rc<WindowManager>,
        output: Option<&str>,
    ) -> Option<Option<PanelAppearance>> {
        if self.stopped.get()
            || !session.allows_supervised_shell()
            || !Rc::ptr_eq(&self.windows.upgrade()?, manager)
            || !Rc::ptr_eq(&self.session.upgrade()?, session)
        {
            return None;
        }
        let state = output.and_then(|name| {
            if self.panel_admission_epoch.get()? < session.last_lifecycle_transition() {
                return None;
            }
            let cached = self.panel_state.borrow().get(name).copied()?;
            let theme = self.theme.upgrade()?;
            let mut areas = manager
                .output_areas()
                .into_iter()
                .filter(|area| area.name == name);
            let area = areas.next()?;
            if areas.next().is_some() {
                return None;
            }
            let prefs = BackgroundPreferences::read(&mut self.panel_settings.borrow_mut());
            let opaque = opaque_backdrop().is_some() || theme.reduce_transparency();
            (cached == self.appearance_for_area(manager, &area, prefs, theme.dark_mode(), opaque))
                .then_some(cached)
        });
        Some(state)
    }

    fn publish_panel_appearance(
        &self,
        states: BTreeMap<String, PanelAppearance>,
        admission: Option<u64>,
    ) {
        let session = self.session.upgrade();
        let epoch = session.as_ref().map(|session| session.transition_epoch());
        if admission.is_some_and(|expected| {
            epoch != Some(expected)
                || session
                    .as_ref()
                    .is_none_or(|session| !session.allows_supervised_shell())
        }) {
            return;
        }
        // Panel hosts are retired on an admission epoch change even when
        // the new layout has identical colors and the same output name.
        // Re-send the full current snapshot after a legitimate retirement,
        // not after a same-epoch rejected area or unauthorized request.
        let new_admission = !states.is_empty()
            && admission.is_some_and(|epoch| self.panel_admission_epoch.get() != Some(epoch));
        if *self.panel_state.borrow() == states && !new_admission {
            return;
        }
        self.panel_state.replace(states);
        self.panel_admission_epoch.set(epoch);
        self.panel_revision.set(
            self.panel_revision
                .get()
                .checked_add(1)
                .expect("panel appearance revision exhausted"),
        );
        self.panel_appearance_changed.emit(());
    }
    fn refresh_panel_appearance(&self) {
        self.refresh_panel_appearance_impl(None);
    }
    /// An external host may reacquire only after the source admission
    /// changes. The visual values can be identical; the revision cannot.
    pub(crate) fn refresh_panel_admission(&self, epoch: u64) {
        if !self.stopped.get()
            && self.session.upgrade().is_some_and(|session| {
                session.allows_supervised_shell() && session.transition_epoch() == epoch
            })
        {
            self.refresh_panel_appearance_impl(Some(epoch));
        }
    }
    fn refresh_panel_appearance_impl(&self, admission: Option<u64>) {
        if self.stopped.get()
            || !self
                .session
                .upgrade()
                .is_some_and(|s| s.allows_supervised_shell())
        {
            self.publish_panel_appearance(BTreeMap::new(), None);
            return;
        }
        let Some(manager) = self.windows.upgrade() else {
            return;
        };
        let Some(theme) = self.theme.upgrade() else {
            return;
        };
        let prefs = BackgroundPreferences::read(&mut self.panel_settings.borrow_mut());
        self.wallpaper.set_gradient_suppressed(prefs.shown);
        let opaque = opaque_backdrop().is_some() || theme.reduce_transparency();
        let mut states = BTreeMap::new();
        for area in manager.output_areas() {
            let state = self.appearance_for_area(&manager, &area, prefs, theme.dark_mode(), opaque);
            states.insert(area.name, state);
        }
        self.publish_panel_appearance(states, admission);
    }
    fn appearance_for_area(
        &self,
        manager: &WindowManager,
        area: &OutputArea,
        prefs: BackgroundPreferences,
        dark: bool,
        opaque: bool,
    ) -> PanelAppearance {
        let maxed = manager.has_maximized_window(area.bounds);
        let fullscreen = manager.windows().iter().any(|w| {
            w.role() == WindowRole::Normal
                && !w.is_popup()
                && w.is_visible()
                && w.state().is_fullscreen()
                && manager.output_bounds_for_window(Some(w)) == area.bounds
        });
        let backdrop = if (area.primary || self.wallpaper.background().kind != 0)
            && self.wallpaper.is_judged()
            && self.wallpaper.node(&area.name).is_some()
        {
            Some(if area.primary {
                self.wallpaper.style()
            } else {
                style_for_sample(sample_color(self.wallpaper.background().color))
            })
        } else {
            None
        };
        PanelAppearance::new(prefs, dark, opaque, maxed, fullscreen, backdrop)
    }
    fn refresh(&self, tree: &mut SurfaceHierarchy) {
        if self.stopped.get() || self.refreshing.replace(true) {
            return;
        }
        let _guard = Refresh(&self.refreshing);
        let Some(manager) = self.windows.upgrade() else {
            return;
        };
        let outputs = manager.output_areas();
        let maxed = outputs
            .iter()
            .find(|o| o.primary)
            .is_some_and(|o| manager.has_maximized_window(o.bounds));
        self.wallpaper.set_maximized_gradient_suppressed(maxed);
        self.refresh_panel_appearance();
        if !self.capture_allowed() {
            self.retire_sources();
            return;
        }
        let names: Vec<_> = self.captured_outputs.borrow().iter().cloned().collect();
        for name in names {
            if self.desktop_source(tree, &name).is_none() {
                self.captured_outputs.borrow_mut().remove(&name);
            }
        }
    }
    fn retire_sources(&self) {
        self.captured_outputs.borrow_mut().clear();
        self.wallpaper.invalidate_desktop_capture_sources();
    }
    /// Detach in session shutdown before destroying the Wayland/surface tree.
    /// Safe to call repeatedly; no callback can revive a stopped owner.
    pub fn shutdown(&self) {
        if self.stopped.replace(true) {
            return;
        }
        self.display_subscription.borrow_mut().take();
        self.appearance_subscriptions.borrow_mut().clear();
        self.panel_watch.borrow_mut().take();
        self.publish_panel_appearance(BTreeMap::new(), None);
        if let Some((manager, id)) = self.windows.upgrade().zip(self.manager_observer.take()) {
            manager.remove_observer(id);
        }
        for (_, (window, id)) in self.window_observers.take() {
            if let Some(window) = window.upgrade() {
                window.remove_observer(id);
            }
        }
        if let Some((session, id)) = self.session.upgrade().zip(self.session_observer.take()) {
            session.remove_observer(id);
        }
        if let Some((theme, this)) = self.theme.upgrade().zip(self.this.upgrade()) {
            let observer: Rc<dyn ThemeObserver> = this;
            theme.remove_observer(&observer);
        }
        self.retire_sources();
        self.wallpaper.shutdown();
    }
}
impl ThemeObserver for WallpaperRuntime {
    fn on_theme_changed(&self) {
        if !self.stopped.get() {
            if let Some(theme) = self.theme.upgrade() {
                self.wallpaper.set_dark_mode(theme.dark_mode());
                self.refresh_panel_appearance();
            }
        }
    }
}
impl SessionObserver for WallpaperRuntime {
    fn on_session_state_changed(&self, state: SessionState) {
        if state.is_blocked() {
            self.retire_sources();
        }
        self.refresh_panel_appearance();
    }
    fn on_session_seat_active_changed(&self, active: bool) {
        if !active {
            self.retire_sources();
        }
        self.refresh_panel_appearance();
    }
    fn on_session_sleeping_changed(&self, sleeping: bool) {
        if sleeping {
            self.retire_sources();
        }
        self.refresh_panel_appearance();
    }
}
impl WindowManagerObserver for WallpaperRuntime {
    fn on_window_added(&self, tree: &mut SurfaceHierarchy, w: &Window) {
        self.observe_window(w);
        self.refresh(tree);
    }
    fn on_window_removed(&self, tree: &mut SurfaceHierarchy, w: &Window) {
        self.unobserve_window(w);
        self.refresh(tree);
    }
    fn on_outputs_changed(&self, tree: &mut SurfaceHierarchy) {
        self.synchronize_outputs(tree);
    }
    fn on_active_window_changed(&self, tree: &mut SurfaceHierarchy, _: Option<&Window>) {
        self.refresh(tree);
    }
}
impl WindowObserver for WallpaperRuntime {
    fn on_window_state_type_changed(
        &self,
        tree: &mut SurfaceHierarchy,
        _: &Window,
        _: WindowStateType,
    ) {
        self.refresh(tree);
    }
    fn on_window_visibility_changed(&self, tree: &mut SurfaceHierarchy, _: &Window, _: bool) {
        self.refresh(tree);
    }
    fn on_window_bounds_changed(&self, tree: &mut SurfaceHierarchy, _: &Window, _: Rect) {
        self.refresh(tree);
    }
    fn on_window_desk_hidden_changed(&self, tree: &mut SurfaceHierarchy, _: &Window) {
        self.refresh(tree);
    }
    fn on_window_destroying(&self, tree: &mut SurfaceHierarchy, w: &Window) {
        self.unobserve_window(w);
        self.refresh(tree);
    }
}
impl Drop for WallpaperRuntime {
    fn drop(&mut self) {
        self.shutdown();
    }
}
