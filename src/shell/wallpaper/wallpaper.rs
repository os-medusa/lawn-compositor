// Native source Wallpaper owner: a new picture and its bar verdict are
// committed in the same loop turn. No invented renderer or GPUI window.
use super::{
    appearance_transport::AppearanceTransport,
    bar_backdrop::{
        BAR_HEIGHT, GRADIENT_HEIGHT, Sample, Style, sample_color, sample_strip, strip,
        style_for_sample,
    },
    managed_heic_asset::Asset,
    wallpaper_cache::{RequestHandle, WallpaperCache},
    wallpaper_revision::{PictureKey, SourceRevision},
};
use crate::{
    compositor::{
        capture_source::{CaptureKind, CaptureSource},
        output::Output,
        sub_surface::SurfaceHierarchy,
    },
    core::preferences::preferences_file,
    display::display_types::AppliedConfiguration,
    render::renderer::{Color, Renderer, opaque_backdrop},
    scene::{
        node::{Node, NodeRef, NodeView},
        node_behavior::NodeBehavior,
        wallpaper_node::{Gradient, WallpaperNode},
        wallpaper_picture::WallpaperPicture,
    },
    session::{
        session_controller::{SessionController, SessionObserverId},
        session_state::{SessionObserver, SessionState},
    },
    wm::{
        types::WindowRole,
        window::Window,
        window_manager::{ManagerObserverId, WindowManager},
        window_manager_observer::WindowManagerObserver,
    },
};
use lawn_toolkit::{
    base::{
        dbus::Connection,
        event_loop::EventLoop,
        file_watcher::FileWatch,
        geometry::{PointF, Rect, Size},
        paths::data_home,
        settings::Settings,
        signal::Signal,
        thread_pool::{Job, ThreadPool},
        timer::Timer,
        url::to_local_file,
    },
    ui::{geometry::Color as UiColor, theme::Theme},
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    time::{Duration, SystemTime, UNIX_EPOCH},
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
// Source Appearance properties and settings file use the same parse rules.
fn parse_color(text: &str) -> Option<UiColor> {
    let text = text.strip_prefix('#')?;
    if text.contains(['+', '-']) {
        return None;
    }
    let value = u64::from_str_radix(text, 16).ok()?;
    match text.len() {
        3 => Some(UiColor {
            r: (((value >> 8) & 15) * 17) as u8,
            g: (((value >> 4) & 15) * 17) as u8,
            b: ((value & 15) * 17) as u8,
            a: 255,
        }),
        6 => Some(UiColor::rgb(value as u32)),
        8 => Some(UiColor::from_argb(value as u32)),
        _ => None,
    }
}
fn local_file(setting: &str) -> PathBuf {
    to_local_file(setting).unwrap_or_else(|| PathBuf::from(setting))
}
fn background_properties(kind: i32, path: &str, color: &str) -> Background {
    Background {
        kind,
        path: local_file(path),
        color: parse_color(color).unwrap_or_else(|| UiColor::rgb(0)),
    }
}
fn read_background(path: PathBuf) -> Background {
    let settings = Settings::new(path);
    background_properties(
        settings.int_value("Appearance/BackgroundType", 0) as i32,
        &settings.string_value(
            "Appearance/Wallpaper",
            "/usr/share/backgrounds/cutefishos/default.jpg",
        ),
        &settings.string_value("Appearance/BackgroundColor", "#2B8ADA"),
    )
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
    picture: PictureKey,
    rows: i32,
}
impl SampleKey {
    fn new(picture: PictureKey, rows: i32) -> Self {
        Self { picture, rows }
    }
}
// Source CaptureNode renders only this output's wallpaper and named native desktop.
struct DesktopCaptureNode {
    wallpaper: NodeRef,
    manager: Weak<WindowManager>,
    desktop: Cell<u64>,
}
impl DesktopCaptureNode {
    fn create(wallpaper: NodeRef, manager: &Rc<WindowManager>) -> Node {
        Node::with_behavior(
            "desktop-capture",
            Rc::new(Self {
                wallpaper,
                manager: Rc::downgrade(manager),
                desktop: Cell::new(0),
            }),
        )
    }
}
fn desktop_capturable(node: &NodeView) -> bool {
    !node.is_excluded_from_capture()
        && node
            .children()
            .iter()
            .all(|child| child.with(desktop_capturable).unwrap_or(false))
}
impl NodeBehavior for DesktopCaptureNode {
    fn render(&self, _: &NodeView, renderer: &mut dyn Renderer) {
        self.wallpaper.with(|node| node.render(renderer));
        if let Some(node) = self
            .manager
            .upgrade()
            .and_then(|manager| manager.window_by_id(self.desktop.get()))
            .filter(|window| {
                window.role() == WindowRole::Desktop && !window.is_retired() && window.is_visible()
            })
            .and_then(|window| window.node())
            .filter(|node| node.with(desktop_capturable).unwrap_or(false))
        {
            node.with(|node| node.render(renderer));
        }
    }
    fn accepts_input(&self, _: PointF) -> bool {
        false
    }
}
struct Screen {
    output: WallpaperOutput,
    node: NodeRef,
    _owned_node: Option<Node>,
    capture_node: Node,
    capture_source: Option<Rc<CaptureSource>>,
    bar_rows: i32,
    generation: u64,
    active: bool,
    pending_key: Option<PictureKey>,
    request: Option<RequestHandle>,
    restrip: Option<RequestHandle>,
    pending_done: bool,
    pending_picture: Option<Rc<WallpaperPicture>>,
    sampling: Job,
    shown_key: Option<PictureKey>,
    showing_image: bool,
    showing_color: bool,
}
impl Screen {
    fn new(
        output: WallpaperOutput,
        container: Option<&NodeRef>,
        manager: &Rc<WindowManager>,
    ) -> Self {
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
        let capture_node = DesktopCaptureNode::create(node.clone(), manager);
        Self {
            output,
            node,
            _owned_node: owner,
            capture_node,
            capture_source: None,
            bar_rows,
            generation: 0,
            active: true,
            pending_key: None,
            request: None,
            restrip: None,
            pending_done: false,
            pending_picture: None,
            sampling: Job::default(),
            shown_key: None,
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
    fn retire(&mut self) -> Option<Rc<CaptureSource>> {
        self.active = false;
        self.generation = self.generation.wrapping_add(1);
        self.request.take();
        self.restrip.take();
        self.sampling.cancel();
        let capture = self.capture_source.take();
        if let Some(source) = &capture {
            source.node.replace(None);
            source.active.set(false);
        }
        self.detach();
        capture
    }
    fn swap_pending(&self) -> bool {
        self.pending_key != self.shown_key
    }
}

// Source session-owned phases retain the original registered cover separately.
struct Phases {
    asset: Asset,
    current: PathBuf,
    clock: Option<Rc<Timer>>,
    _location: Option<FileWatch>,
    _files: Option<FileWatch>,
}
#[derive(Default)]
struct PhaseLoad {
    variant: RefCell<Option<RequestHandle>>,
    cover: RefCell<Option<RequestHandle>>,
}
#[allow(unsafe_code)]
fn wall_clock() -> i64 {
    unsafe extern "C" {
        fn tzset();
    }
    // SAFETY: tzset takes no pointer and refreshes libc's timezone data.
    unsafe { tzset() };
    SystemTime::now().duration_since(UNIX_EPOCH).map_or_else(
        |error| -(error.duration().as_secs() as i64),
        |duration| duration.as_secs() as i64,
    )
}
pub struct Wallpaper {
    this: Weak<Self>,
    ev: Rc<EventLoop>,
    manager: Rc<WindowManager>,
    observer: Cell<Option<ManagerObserverId>>,
    // Actual source Shell::outputAreas fallback until the applied display owner is connected.
    explicit_outputs: Cell<bool>,
    cache: Rc<WallpaperCache>,
    services_settings: PathBuf,
    settings_job: RefCell<Job>,
    appearance: RefCell<Option<Rc<AppearanceTransport>>>,
    selection: RefCell<Option<Background>>,
    background: RefCell<Option<Background>>,
    background_revision: RefCell<Option<SourceRevision>>,
    ordinary_watch: RefCell<Option<FileWatch>>,
    ordinary_refresh_queued: Cell<bool>,
    managed_root: PathBuf,
    location_settings: PathBuf,
    phases: RefCell<Option<Phases>>,
    session: RefCell<Option<(Weak<SessionController>, SessionObserverId)>>,
    sleeping: Cell<bool>,
    dark: Cell<bool>,
    screens: RefCell<Vec<Rc<RefCell<Screen>>>>,
    samples: RefCell<BTreeMap<SampleKey, Sample>>,
    judged: Cell<bool>,
    style: Cell<Style>,
    gradient_suppressed: Cell<bool>,
    maximized_gradient_suppressed: Cell<bool>,
    stopped: Cell<bool>,
    pub background_changed: Signal<()>,
    pub shared_picture_changed: Signal<PathBuf>,
    pub judgement_changed: Signal<()>,
}
impl Wallpaper {
    pub fn new(
        t: &mut SurfaceHierarchy,
        ev: &Rc<EventLoop>,
        manager: Rc<WindowManager>,
        cache_directory: PathBuf,
    ) -> Rc<Self> {
        Self::with_settings(t, ev, manager, cache_directory, PathBuf::new())
    }
    pub fn with_settings(
        t: &mut SurfaceHierarchy,
        ev: &Rc<EventLoop>,
        manager: Rc<WindowManager>,
        cache_directory: PathBuf,
        services_settings: PathBuf,
    ) -> Rc<Self> {
        Self::with_managed_settings(
            t,
            ev,
            manager,
            cache_directory,
            services_settings,
            PathBuf::new(),
            PathBuf::new(),
        )
    }
    pub fn with_managed_settings(
        t: &mut SurfaceHierarchy,
        ev: &Rc<EventLoop>,
        manager: Rc<WindowManager>,
        cache_directory: PathBuf,
        services_settings: PathBuf,
        managed_root: PathBuf,
        location_settings: PathBuf,
    ) -> Rc<Self> {
        let services_settings = if services_settings.as_os_str().is_empty() {
            preferences_file("services")
        } else {
            services_settings
        };
        let wallpaper = Rc::new_cyclic(|weak| Self {
            this: weak.clone(),
            ev: ev.clone(),
            manager,
            observer: Cell::new(None),
            explicit_outputs: Cell::new(false),
            cache: WallpaperCache::new(ev, cache_directory),
            services_settings,
            settings_job: RefCell::default(),
            appearance: RefCell::default(),
            selection: RefCell::default(),
            background: RefCell::default(),
            background_revision: RefCell::default(),
            ordinary_watch: RefCell::default(),
            ordinary_refresh_queued: Cell::new(false),
            managed_root: if managed_root.as_os_str().is_empty() {
                data_home().join("backgrounds/cutefish/user/medusa-heic")
            } else {
                managed_root
            },
            location_settings: if location_settings.as_os_str().is_empty() {
                preferences_file("wallpaper")
            } else {
                location_settings
            },
            phases: RefCell::default(),
            session: RefCell::default(),
            sleeping: Cell::new(false),
            dark: Cell::new(false),
            screens: RefCell::default(),
            samples: RefCell::default(),
            judged: Cell::new(false),
            style: Cell::new(Style::default()),
            gradient_suppressed: Cell::new(false),
            maximized_gradient_suppressed: Cell::new(false),
            stopped: Cell::new(false),
            background_changed: Signal::default(),
            shared_picture_changed: Signal::default(),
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
    /// Existing visual consumers use the effective source observation
    /// captured by this owner, not their own path-only cache identity.
    pub(in crate::shell) fn picture_key(&self, extent: Size) -> Option<PictureKey> {
        let background = self.background.borrow();
        self.background_revision
            .borrow()
            .clone()
            .and_then(|revision| PictureKey::new(revision, &background.as_ref()?.path, extent))
    }
    /// Persistent registered cover, never the time-dependent displayed still.
    pub fn selection(&self) -> Background {
        self.selection.borrow().clone().unwrap_or_default()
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
        let rows = bar_rows_for(size, device_size);
        let background = self.background();
        if self.phases.borrow().is_none()
            || path != self.selection().path
            || path == background.path
        {
            return self.cache.load_picture(path, device_size, rows, done);
        }
        // Cache hits may call done synchronously; no request slot is borrowed
        // while invoking either load. Drop of the composite cancels both callbacks.
        let request = Rc::new(PhaseLoad::default());
        let active = Rc::downgrade(&request);
        let weak = self.this.clone();
        let cover = path.to_path_buf();
        let variant =
            self.cache
                .load_picture(&background.path, device_size, rows, move |picture| {
                    if let Some(active) = active.upgrade() {
                        if picture.is_some() {
                            done(picture);
                        } else if let Some(wallpaper) = weak.upgrade() {
                            let handle =
                                wallpaper
                                    .cache
                                    .load_picture(&cover, device_size, rows, done);
                            active.cover.replace(handle);
                        }
                    }
                });
        request.variant.replace(variant);
        Some(RequestHandle::retain(request))
    }
    /// The shell supplies its existing Appearance session connection.
    /// Null detaches the owner without reading an ambient session or setting.
    pub fn follow_appearance(&self, bus: Option<Connection>) {
        self.appearance.borrow_mut().take();
        if self.stopped.get() {
            return;
        }
        if let Some(bus) = bus {
            self.appearance.replace(Some(AppearanceTransport::new(
                self.this.clone(),
                &self.ev,
                bus,
            )));
        }
    }
    /// Source appearance unavailable: before any background, use its settings file.
    /// A later service outage never replaces what is showing.
    pub fn appearance_unavailable(&self) {
        if self.stopped.get()
            || self.background.borrow().is_some()
            || self.settings_job.borrow().is_pending()
        {
            return;
        }
        let weak = self.this.clone();
        let path = self.services_settings.clone();
        let job = ThreadPool::global().run(
            &self.ev,
            move || read_background(path),
            move |background| {
                if let Some(wallpaper) = weak.upgrade() {
                    if wallpaper.background.borrow().is_none() {
                        wallpaper.set_background(background);
                    }
                }
            },
        );
        drop(self.settings_job.replace(job));
    }
    /// Values accepted from the original Appearance client, or supplied by
    /// the host already owning that client.
    pub fn apply_appearance_properties(&self, kind: i32, path: &str, color: &str) {
        self.settings_job.borrow_mut().cancel();
        self.set_background(background_properties(kind, path, color));
    }
    pub fn desktop_capture_source(
        &self,
        t: &SurfaceHierarchy,
        desktop: Option<&Window>,
        output: &str,
    ) -> Option<Rc<CaptureSource>> {
        if self.stopped.get() {
            return None;
        }
        let screen = self
            .screens
            .borrow()
            .iter()
            .find(|s| s.borrow().output.name == output)
            .cloned()?;
        let mut screen = screen.borrow_mut();
        let desktop = desktop
            .filter(|w| w.role() == WindowRole::Desktop && !w.is_retired() && w.is_visible());
        let desktop_changed = screen
            .capture_node
            .behavior::<DesktopCaptureNode>()
            .is_some_and(|node| {
                node.desktop.replace(desktop.map_or(0, Window::id)) != desktop.map_or(0, Window::id)
            });
        let reference = screen.capture_node.reference();
        let source = screen
            .capture_source
            .get_or_insert_with(|| {
                Rc::new(CaptureSource {
                    kind: CaptureKind::Window,
                    node: RefCell::new(Some(reference)),
                    ..Default::default()
                })
            })
            .clone();
        let changed = source.bounds.replace(screen.output.bounds) != screen.output.bounds;
        let scale_changed = source.scale.replace(screen.output.scale) != screen.output.scale;
        let name = t
            .output_views()
            .iter()
            .find(|view| {
                view.wayland_name == screen.output.name
                    || view.id == screen.output.name
                    || (screen.output.name.is_empty() && view.bounds == screen.output.bounds)
            })
            .map(|view| {
                if view.wayland_name.is_empty() {
                    view.id.clone()
                } else {
                    view.wayland_name.clone()
                }
            })
            .unwrap_or_else(|| screen.output.name.clone());
        let name_changed = *source.output_name.borrow() != name;
        source.output_name.replace(name);
        drop(screen);
        if changed || scale_changed || name_changed || desktop_changed {
            source.changed.emit(());
        }
        Some(source)
    }
    /// Invalidate previously granted internal desktop sources on lock,
    /// sleep, or runtime shutdown; a future request receives a fresh source.
    pub fn invalidate_desktop_capture_sources(&self) {
        let sources: Vec<_> = self
            .screens
            .borrow()
            .iter()
            .filter_map(|screen| screen.borrow_mut().capture_source.take())
            .collect();
        for source in sources {
            source.node.replace(None);
            source.active.set(false);
            source.changed.emit(());
        }
    }
    pub fn set_background(&self, background: Background) {
        if self.stopped.get() {
            return;
        }
        if self.selection.borrow().as_ref() == Some(&background) {
            self.refresh_ordinary_picture();
            return;
        }
        self.selection.replace(Some(background.clone()));
        self.ordinary_watch.borrow_mut().take();
        self.phases.borrow_mut().take();
        if background.kind == 0
            && let Some(asset) = Asset::load(&background.path, &self.managed_root)
        {
            let clock = asset.needs_clock().then(|| {
                let clock = Timer::new(&self.ev);
                let weak = self.this.clone();
                clock.on_timeout(move |_| {
                    if let Some(wallpaper) = weak.upgrade() {
                        wallpaper.refresh_phase(false);
                    }
                });
                clock
            });
            let location = if asset.solar.is_empty() {
                None
            } else {
                let weak = self.this.clone();
                FileWatch::file(&self.ev, &self.location_settings, move || {
                    if let Some(wallpaper) = weak.upgrade() {
                        wallpaper.refresh_phase(false);
                    }
                })
                .ok()
            };
            let weak = self.this.clone();
            let files = FileWatch::directory(
                &self.ev,
                background.path.parent().unwrap(),
                move |name| {
                    if let Some(wallpaper) = weak.upgrade() {
                        if !wallpaper.sleeping.get()
                            && wallpaper.background().path == wallpaper.selection().path
                            && let Some(phases) = wallpaper.phases.borrow_mut().as_mut()
                            && phases.current.file_name() == Some(name)
                        {
                            phases.current.clear();
                        }
                        wallpaper.refresh_phase(false);
                    }
                },
                None,
            )
            .ok();
            self.phases.replace(Some(Phases {
                asset,
                current: PathBuf::new(),
                clock,
                _location: location,
                _files: files,
            }));
            self.refresh_phase(true);
            return;
        }
        if background.kind == 0 && !background.path.as_os_str().is_empty() {
            let weak = self.this.clone();
            let selected = background.path.clone();
            let watch = FileWatch::file(&self.ev, &background.path, move || {
                if let Some(wallpaper) = weak.upgrade() {
                    if wallpaper.selection().path == selected {
                        wallpaper.refresh_ordinary_picture();
                    }
                }
            })
            .ok();
            self.ordinary_watch.replace(watch);
        }
        self.apply_phase(background, true);
    }
    /// Observe an ordinary selected name only at an owner event/request
    /// boundary. Equal observations coalesce; replacement or unavailability
    /// enters the existing generation-scoped visual reload path.
    fn refresh_ordinary_picture(&self) {
        if self.stopped.get() || self.sleeping.get() || self.phases.borrow().is_some() {
            return;
        }
        let selected = self.selection.borrow().clone();
        if let Some(background) = selected.filter(|background| background.kind == 0) {
            self.apply_phase(background, false);
        }
    }
    /// A stale synchronous cache callback must not re-enter reload. One
    /// coalesced owner turn observes the latest selection. Keep the flag set
    /// through that observation so another synchronous rejection cannot
    /// create a self-sustaining queue; later watcher/demand events still work.
    fn queue_ordinary_refresh(&self) {
        if self.stopped.get()
            || self.sleeping.get()
            || self.phases.borrow().is_some()
            || self.ordinary_refresh_queued.replace(true)
        {
            return;
        }
        let weak = self.this.clone();
        self.ev.post(move |_| {
            if let Some(wallpaper) = weak.upgrade() {
                wallpaper.refresh_ordinary_picture();
                wallpaper.ordinary_refresh_queued.set(false);
            }
        });
    }
    fn refresh_phase(&self, force: bool) {
        if self.stopped.get() || (self.sleeping.get() && !force) {
            return;
        }
        let phase = {
            let mut phases = self.phases.borrow_mut();
            let Some(phases) = phases.as_mut() else {
                return;
            };
            let coords = if phases.asset.solar.is_empty() {
                None
            } else {
                let settings = Settings::new(self.location_settings.clone());
                let lat = settings.double_value("WallpaperSolar/Latitude", 999.);
                let lon = settings.double_value("WallpaperSolar/Longitude", 999.);
                (lat.abs() <= 90. && lon.abs() <= 180.).then_some((lat, lon))
            };
            let phase = phases.asset.select(wall_clock(), self.dark.get(), coords);
            if let Some(clock) = &phases.clock
                && !self.sleeping.get()
                && !clock.is_active()
            {
                let _ = clock.start_with(Duration::from_secs(60));
            }
            if !force && phases.current == phase {
                return;
            }
            phases.current = phase.clone();
            phase
        };
        let mut next = self.selection();
        next.path = phase;
        self.apply_phase(next, force);
    }
    /// Source followSession: register the exact shared desktop loader and
    /// observe sleep/resume without changing the selected cover.
    pub fn follow_session(&self, session: Option<&Rc<SessionController>>) {
        let previous = self
            .session
            .borrow()
            .as_ref()
            .and_then(|(weak, _)| weak.upgrade());
        if previous
            .as_ref()
            .zip(session)
            .is_some_and(|(a, b)| Rc::ptr_eq(a, b))
        {
            return;
        }
        if let Some((weak, id)) = self.session.borrow_mut().take()
            && let Some(old) = weak.upgrade()
        {
            old.remove_observer(id);
            if let Some(secure) = old.secure_container() {
                secure.set_picture_loader(None);
            }
        }
        let Some(session) = session else {
            return;
        };
        let Some(this) = self.this.upgrade() else {
            return;
        };
        if let Some(secure) = session.secure_container() {
            let weak = self.this.clone();
            secure.set_picture_loader(Some(Rc::new(move |path, size, device_size, done| {
                weak.upgrade()
                    .and_then(|wallpaper| wallpaper.load_picture(path, size, device_size, done))
            })));
            if self.phases.borrow().is_some() {
                secure.refresh_shared_picture(&self.selection().path);
            }
        }
        self.set_sleeping(session.is_sleeping());
        let observer: Rc<dyn SessionObserver> = this;
        let id = session.add_observer(&observer);
        self.session.replace(Some((Rc::downgrade(session), id)));
    }
    pub fn set_sleeping(&self, sleeping: bool) {
        self.sleeping.set(sleeping);
        if sleeping {
            if let Some(clock) = self.phases.borrow().as_ref().and_then(|p| p.clock.as_ref()) {
                clock.stop();
            }
        } else {
            self.refresh_phase(false);
            self.refresh_ordinary_picture();
        }
    }
    pub fn set_theme(&self, theme: &Theme) {
        self.set_dark_mode(theme.dark_mode);
    }
    pub fn set_dark_mode(&self, dark: bool) {
        self.dark.set(dark);
        self.theme_changed();
    }
    fn apply_phase(&self, background: Background, force: bool) {
        let revision = if background.kind == 0 {
            SourceRevision::observe(&background.path)
        } else {
            None
        };
        if !force
            && self.background.borrow().as_ref() == Some(&background)
            && *self.background_revision.borrow() == revision
        {
            return;
        }
        self.background.replace(Some(background.clone()));
        self.background_revision.replace(revision.clone());
        let screens = self.screens.borrow().clone();
        for screen in screens {
            self.reload(&screen);
            // Do not continue an outer publication superseded by a
            // synchronous managed fallback or a reentrant observer.
            if self.background.borrow().as_ref() != Some(&background)
                || *self.background_revision.borrow() != revision
            {
                return;
            }
        }
        if self.phases.borrow().is_some() {
            let selected = self.selection().path;
            let session = self
                .session
                .borrow()
                .as_ref()
                .and_then(|(weak, _)| weak.upgrade());
            if let Some(secure) = session.and_then(|session| session.secure_container()) {
                secure.refresh_shared_picture(&selected);
            }
            self.shared_picture_changed.emit(selected);
        }
        self.background_changed.emit(());
    }
    /// Shell::updateOutputs: exactly one logical output per mirror group,
    /// with first destination's actual oriented pixels (or rounded fallback).
    pub fn set_display_configuration(
        &self,
        t: &mut SurfaceHierarchy,
        configuration: Option<&AppliedConfiguration>,
    ) {
        if self.stopped.get() {
            return;
        }
        let mut outputs: Vec<_> = configuration
            .into_iter()
            .flat_map(|c| {
                c.logical_displays
                    .iter()
                    .filter(|logical| !logical.bounds.is_empty())
                    .map(|logical| {
                        let mut pixels = logical
                            .destinations
                            .first()
                            .map_or_else(Size::default, |destination| {
                                c.pixel_size(logical, destination)
                            });
                        if pixels.is_empty() {
                            pixels = Size::new(
                                (f64::from(logical.bounds.width()) * logical.scale.value()).round()
                                    as i32,
                                (f64::from(logical.bounds.height()) * logical.scale.value()).round()
                                    as i32,
                            );
                        }
                        WallpaperOutput {
                            name: logical.wayland_name.clone(),
                            bounds: logical.bounds,
                            scale: logical.scale.value(),
                            primary: logical.primary,
                            pixel_size: pixels,
                        }
                    })
            })
            .collect();
        if outputs.is_empty() {
            self.explicit_outputs.set(false);
            self.update_fallback_outputs(t);
            return;
        }
        self.explicit_outputs.set(true);
        outputs.sort_by_key(|output| !output.primary);
        self.update_outputs(t, outputs);
    }
    pub fn set_native_outputs(&self, t: &mut SurfaceHierarchy, outputs: &[(Output, bool)]) {
        if self.stopped.get() {
            return;
        }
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
        if self.explicit_outputs.get() || self.stopped.get() {
            return;
        }
        let native = self.manager.display_manager().is_some();
        let outputs = self
            .manager
            .output_areas()
            .into_iter()
            .enumerate()
            .map(|(index, area)| WallpaperOutput {
                name: if native {
                    area.name.clone()
                } else {
                    String::new()
                },
                bounds: area.bounds,
                scale: area.scale,
                primary: if native { area.primary } else { index == 0 },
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
        let mut removed_captures = vec![];
        let mut changed_captures = vec![];
        {
            let mut screens = self.screens.borrow_mut();
            screens.retain(|screen| {
                let mut screen = screen.borrow_mut();
                if outputs.iter().any(|o| o.name == screen.output.name) {
                    true
                } else {
                    if let Some(capture) = screen.retire() {
                        removed_captures.push(capture);
                    }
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
                        &self.manager,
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
                    s.capture_node.set_geometry(s.output.bounds);
                    if let Some(source) = s.capture_source.as_ref() {
                        let bounds_changed =
                            source.bounds.replace(s.output.bounds) != s.output.bounds;
                        let scale_changed = source.scale.replace(s.output.scale) != s.output.scale;
                        let name = t
                            .output_views()
                            .iter()
                            .find(|view| {
                                view.wayland_name == s.output.name
                                    || view.id == s.output.name
                                    || (s.output.name.is_empty() && view.bounds == s.output.bounds)
                            })
                            .map(|view| {
                                if view.wayland_name.is_empty() {
                                    view.id.clone()
                                } else {
                                    view.wayland_name.clone()
                                }
                            })
                            .unwrap_or_else(|| s.output.name.clone());
                        let name_changed = *source.output_name.borrow() != name;
                        source.output_name.replace(name);
                        if bounds_changed || scale_changed || name_changed {
                            changed_captures.push(source.clone());
                        }
                    }
                    reload
                };
                if reload {
                    changed.push(screen);
                }
            }
        }
        for capture in removed_captures.into_iter().chain(changed_captures) {
            capture.changed.emit(());
        }
        for screen in changed {
            self.reload(&screen);
        }
        self.update_gradient();
        self.manager.overview().set_wallpaper_nodes(self.nodes());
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
                s.pending_key.take();
                s.shown_key.take();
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
                s.pending_key = self.picture_key(s.output.pixel_size);
                if s.pending_key.is_none() {
                    s.pending_done = true;
                }
                (
                    s.generation,
                    if s.swap_pending() {
                        s.pending_key.clone().map(|key| (key, s.bar_rows))
                    } else {
                        None
                    },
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
        if screen.borrow().pending_key.is_none() && self.phases.borrow().is_some() {
            let selection = self.selection();
            if background.path != selection.path {
                self.apply_phase(selection, false);
                return;
            }
        }
        if let Some((key, rows)) = request {
            self.update_shown_pictures();
            let weak = self.this.clone();
            let target = Rc::downgrade(screen);
            let expected = key.clone();
            let request = self.cache.load_picture_key(key, rows, move |picture| {
                if let (Some(wallpaper), Some(screen)) = (weak.upgrade(), target.upgrade()) {
                    if screen.borrow().generation != generation
                        || screen.borrow().pending_key.as_ref() != Some(&expected)
                    {
                        return;
                    }
                    let background = wallpaper.background();
                    let selection = wallpaper.selection();
                    let current = expected.matches_selection(&background.path, expected.size());
                    if !current && wallpaper.phases.borrow().is_none() {
                        // A worker may observe a replacement before the
                        // watch event arrives; keep the old shown key and
                        // converge through the same owner observation.
                        {
                            let mut s = screen.borrow_mut();
                            s.pending_done = true;
                            s.pending_picture.take();
                        }
                        wallpaper.try_commit(&screen);
                        wallpaper.queue_ordinary_refresh();
                        return;
                    }
                    let picture = if current { picture } else { None };
                    if picture.is_none()
                        && wallpaper.phases.borrow().is_some()
                        && background.path != selection.path
                    {
                        wallpaper.apply_phase(selection, false);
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
        self.update_shown_pictures();
        self.try_commit(screen);
    }
    fn try_commit(&self, screen: &Rc<RefCell<Screen>>) {
        let background = self.background.borrow().clone();
        let Some(background) = background.filter(|background| background.kind == 0) else {
            return;
        };
        // Sampling is asynchronous too. Revalidate the exact wanted
        // revision before it becomes the shown picture, even when a new
        // file event is queued but hasn't run yet.
        let obsolete = {
            let s = screen.borrow();
            s.active
                && s.swap_pending()
                && s.pending_picture.is_some()
                && s.pending_key.as_ref().is_some_and(|key| {
                    !key.matches_selection(&background.path, s.output.pixel_size)
                })
        };
        let managed_fallback = if obsolete {
            screen.borrow_mut().pending_picture.take();
            if self.phases.borrow().is_none() {
                self.queue_ordinary_refresh();
                None
            } else {
                let selection = self.selection();
                (background.path != selection.path).then_some(selection)
            }
        } else {
            None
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
            if s.pending_key.is_none() || (swap && s.pending_picture.is_none()) {
                if !s.showing_image {
                    s.showing_color = true;
                    s.node.with(|node| {
                        WallpaperNode::set_color(node, opaque_color(background.color))
                    });
                    drop(s);
                    self.update_gradient();
                } else {
                    drop(s);
                }
                if let Some(selection) = managed_fallback {
                    self.apply_phase(selection, false);
                }
                return;
            }
            let key = SampleKey::new(s.pending_key.clone().unwrap(), s.bar_rows);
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
                s.shown_key = s.pending_key.clone();
            }
            s.showing_image = true;
            s.showing_color = false;
            if primary {
                self.samples
                    .borrow()
                    .get(&SampleKey::new(s.shown_key.clone().unwrap(), s.bar_rows))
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
        let (key, rows) = {
            let s = screen.borrow();
            (s.pending_key.clone().unwrap(), s.bar_rows)
        };
        let weak = self.this.clone();
        let target = Rc::downgrade(screen);
        let request = self.cache.load_key(key, move |image| {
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
                pictures.extend(s.shown_key.clone());
            }
            pictures.extend(s.pending_key.clone());
        }
        self.cache.set_shown_keys(pictures);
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
    /// The session's effective maximized policy is independent of explicit
    /// MenuBar background settings. Neither owner can cancel the other one.
    pub fn set_maximized_gradient_suppressed(&self, suppressed: bool) {
        if self.maximized_gradient_suppressed.replace(suppressed) != suppressed {
            self.update_gradient();
        }
    }
    pub fn theme_changed(&self) {
        self.refresh_phase(false);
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
                && !self.maximized_gradient_suppressed.get()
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
    /// Stop all asynchronous owners and remove scene nodes even if a caller
    /// still holds an Rc to the wallpaper. Never revive after shutdown.
    pub fn shutdown(&self) {
        if self.stopped.replace(true) {
            return;
        }
        self.follow_session(None);
        self.appearance.borrow_mut().take();
        self.settings_job.borrow_mut().cancel();
        self.ordinary_watch.borrow_mut().take();
        self.phases.borrow_mut().take();
        self.manager.overview().set_wallpaper_nodes(vec![]);
        if let Some(observer) = self.observer.take() {
            self.manager.remove_observer(observer);
        }
        let screens = self.screens.take();
        let captures: Vec<_> = screens
            .into_iter()
            .filter_map(|screen| screen.borrow_mut().retire())
            .collect();
        self.cache.shutdown();
        for capture in captures {
            capture.changed.emit(());
        }
    }
}
impl WindowManagerObserver for Wallpaper {
    fn on_outputs_changed(&self, t: &mut SurfaceHierarchy) {
        self.update_fallback_outputs(t);
    }
}
impl SessionObserver for Wallpaper {
    fn on_session_state_changed(&self, _: SessionState) {}
    fn on_session_sleeping_changed(&self, sleeping: bool) {
        self.set_sleeping(sleeping);
    }
}
impl Drop for Wallpaper {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        compositor::fence_watch::SurfaceDispatcher, core::main_loop::MainLoop, input::seat::Seat,
        scene::scene::Scene,
    };
    use lawn_toolkit::{
        base::file,
        ui::bitmap::{Bitmap, Format},
    };
    use std::{fs, thread, time::Instant};

    #[test]
    fn ordinary_synchronous_stale_callback_coalesces_one_owner_turn() {
        let temp =
            file::temporary_directory(&std::env::temp_dir(), "wallpaper-owner-turn-").unwrap();
        let selected = temp.path().join("selected.png");
        let replacement = temp.path().join("replacement.png");
        let size = Size::new(144, 96);
        let write = |path: &Path, color| {
            let mut bitmap = Bitmap::new(size.width, size.height, Format::Argb32Premultiplied);
            bitmap.fill(color);
            assert!(bitmap.save_png(path));
        };
        write(&selected, 0xff204060);
        write(&replacement, 0xff805020);
        let old = SourceRevision::observe(&selected).unwrap();
        let main = MainLoop::new().unwrap();
        let ev = main.event_loop();
        let scene = Scene::default();
        let dispatcher = SurfaceDispatcher::with_surface_container(ev.clone(), scene.root());
        let manager = WindowManager::new(dispatcher.clone(), ev.clone(), Some(Seat::new()));
        dispatcher
            .mutate(|tree| {
                manager.set_output_bounds(tree, Rect::new(0, 0, size.width, size.height))
            })
            .unwrap();
        let wallpaper = dispatcher
            .mutate(|tree| {
                Wallpaper::with_managed_settings(
                    tree,
                    ev,
                    manager.clone(),
                    temp.path().join("cache"),
                    temp.path().join("services.conf"),
                    temp.path().join("not-managed"),
                    temp.path().join("location.conf"),
                )
            })
            .unwrap();
        let background = Background {
            kind: 0,
            path: selected.clone(),
            color: UiColor::rgb(0x112233),
        };
        // Isolate the exact request boundary: the owner already observed the
        // old source, but a rename occurs before its first screen request.
        // Do not install a FileWatch in this fixture; native watch delivery
        // is covered separately. The cache calls back synchronously here.
        wallpaper.selection.replace(Some(background.clone()));
        wallpaper.background.replace(Some(background));
        wallpaper.background_revision.replace(Some(old.clone()));
        let screen = wallpaper.screens.borrow()[0].clone();
        fs::rename(&replacement, &selected).unwrap();
        let new = SourceRevision::observe(&selected).unwrap();
        assert_ne!(new, old);
        let changes = Rc::new(Cell::new(0));
        let _subscription = wallpaper.background_changed.connect({
            let weak = Rc::downgrade(&wallpaper);
            let changes = changes.clone();
            move |_| {
                let wallpaper = weak.upgrade().unwrap();
                changes.set(changes.get() + 1);
                assert!(wallpaper.ordinary_refresh_queued.get());
                // A reentrant stale-rejection request during the queued
                // observation must not arrange a fresh self-driven turn.
                wallpaper.queue_ordinary_refresh();
            }
        });
        for _ in 0..3 {
            wallpaper.reload(&screen);
            assert!(screen.borrow().pending_done);
            assert!(screen.borrow().pending_picture.is_none());
            assert!(wallpaper.ordinary_refresh_queued.get());
            assert_eq!(wallpaper.background_revision.borrow().as_ref(), Some(&old));
        }
        assert_eq!(changes.get(), 0, "no synchronous recursive reload");
        ev.dispatch().unwrap();
        assert_eq!(changes.get(), 1);
        assert_eq!(wallpaper.background_revision.borrow().as_ref(), Some(&new));
        assert!(!wallpaper.ordinary_refresh_queued.get());
        let expected = PictureKey::observe(&selected, size).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while screen.borrow().shown_key.as_ref() != Some(&expected) {
            ev.dispatch().unwrap();
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
        let picture = screen
            .borrow()
            .node
            .with(|node| node.behavior::<WallpaperNode>().unwrap().picture())
            .flatten()
            .unwrap();
        assert_eq!(picture.image().pixel(8, 8), 0xff805020);
        assert_eq!(changes.get(), 1);
        assert!(!wallpaper.ordinary_refresh_queued.get());
        wallpaper.shutdown();
    }
}
