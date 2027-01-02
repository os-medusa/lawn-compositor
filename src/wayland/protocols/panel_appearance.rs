//! Read-only appearance for the supervised Panel or an exact scoped Panel child. Complete
//! replacement snapshots make output teardown and lock transitions atomic.
use super::{
    ProtocolState,
    layer_shell::{LayerGeometryObservation, LayerGeometrySample, PassiveShellAssociation},
    unified_shell_role::{LEGACY_PANEL_OBSERVATION_VERSION, optional_panel_observation},
};
use crate::{
    core::wallpaper_runtime::WallpaperRuntime,
    session::session_controller::SessionController,
    shell::menubar::panel_appearance::PanelAppearance,
    wayland::{
        privileged_client::{PrivilegeGate, ShellComponent},
        server::Server,
    },
};
use lawn_toolkit::base::{event_loop::EventLoop, signal::Subscription};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    io,
    rc::{Rc, Weak},
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak as WlWeak,
    backend::{ClientId, GlobalId, ObjectId},
};
pub mod protocol {
    #![allow(
        dead_code,
        non_camel_case_types,
        unused_unsafe,
        unused_variables,
        non_upper_case_globals,
        non_snake_case,
        unused_imports,
        missing_docs,
        clippy::all
    )]
    use wayland_server;
    use wayland_server::protocol::*;
    pub mod __interfaces {
        use wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/cutefish-panel-appearance-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_server_code!("protocols/cutefish-panel-appearance-v1.xml");
}
use protocol::cutefish_panel_appearance_v1 as panel;
type ResourceType = panel::CutefishPanelAppearanceV1;
#[derive(Clone)]
pub struct GlobalData {
    gate: PrivilegeGate,
}
#[derive(Default)]
struct LastPanelSnapshot {
    previous: Option<(u64, Option<(String, PanelAppearance)>)>,
    revision: u64,
}
impl LastPanelSnapshot {
    // An unrelated output may bump the shared source revision. Only republish
    // the scoped view when it changes or the source's admission must be renewed.
    fn next(&mut self, epoch: u64, state: &Option<(String, PanelAppearance)>) -> Option<u64> {
        if self
            .previous
            .as_ref()
            .is_some_and(|(old, prior)| *old == epoch && prior == state)
        {
            return None;
        }
        self.revision = self.revision.checked_add(1)?;
        self.previous = Some((epoch, state.clone()));
        Some(self.revision)
    }
}
struct RoleAppearance {
    role: Weak<PassiveShellAssociation>,
    resource: WlWeak<ResourceType>,
    version: u32,
    _retirement: Subscription,
    geometry: LayerGeometryObservation,
    _geometry_changes: Subscription,
    last: RefCell<LastPanelSnapshot>,
}
pub struct PanelAppearanceRuntime {
    event_loop: Weak<EventLoop>,
    prepare: Cell<Option<u64>>,
    dirtied: Cell<bool>,
    polling: Cell<bool>,
    server: Weak<Server<ProtocolState>>,
    wallpaper: Weak<WallpaperRuntime>,
    session: Weak<SessionController>,
    gate: PrivilegeGate,
    global: RefCell<Option<GlobalId>>,
    changes: RefCell<Option<Subscription>>,
    resources: RefCell<Vec<WlWeak<ResourceType>>>,
    role_resources: RefCell<HashMap<ObjectId, Rc<RoleAppearance>>>,
}
fn flags(state: PanelAppearance) -> panel::Flag {
    let mut bits = panel::Flag::empty();
    for (enabled, flag) in [
        (state.look.light_contents, panel::Flag::LightContents),
        (state.look.maximized, panel::Flag::Maximized),
        (state.fullscreen, panel::Flag::Fullscreen),
        (state.blur_allowed, panel::Flag::BlurAllowed),
        (state.wallpaper_valid, panel::Flag::WallpaperValid),
        (state.look.gradient.is_some(), panel::Flag::HasGradient),
    ] {
        if enabled {
            bits.insert(flag);
        }
    }
    bits
}
impl PanelAppearanceRuntime {
    pub fn register(
        server: &Rc<Server<ProtocolState>>,
        wallpaper: &Rc<WallpaperRuntime>,
        session: &Rc<SessionController>,
        gate: PrivilegeGate,
    ) -> io::Result<Rc<Self>> {
        let runtime = Rc::new(Self {
            event_loop: wallpaper.panel_event_loop(),
            prepare: Cell::new(None),
            dirtied: Cell::new(false),
            polling: Cell::new(false),
            server: Rc::downgrade(server),
            wallpaper: Rc::downgrade(wallpaper),
            session: Rc::downgrade(session),
            gate: gate.clone(),
            global: RefCell::default(),
            changes: RefCell::default(),
            resources: RefCell::default(),
            role_resources: RefCell::default(),
        });
        server.with_state_mut(|state| {
            if state.panel_appearance.upgrade().is_some() {
                return Err(io::ErrorKind::AlreadyExists);
            }
            state.panel_appearance = Rc::downgrade(&runtime);
            Ok(())
        })??;
        runtime.global.replace(Some(
            server
                .handle()
                .create_global::<ProtocolState, ResourceType, _>(
                    LEGACY_PANEL_OBSERVATION_VERSION,
                    GlobalData { gate },
                ),
        ));
        let weak = Rc::downgrade(&runtime);
        runtime
            .changes
            .replace(Some(wallpaper.panel_appearance_changed.connect(
                move |_| {
                    if let Some(runtime) = weak.upgrade() {
                        runtime.publish();
                    }
                },
            )));
        Ok(runtime)
    }
    /// A fixed v1 child constructor, not another global. Its registration
    /// is removed on destruction of this exact child or retirement of its role.
    pub(super) fn bind_role(
        self: &Rc<Self>,
        client: &Client,
        role: &Rc<PassiveShellAssociation>,
        id: New<ResourceType>,
        init: &mut DataInit<'_, ProtocolState>,
    ) -> bool {
        self.bind_role_with(client, role, || init.init(id, ()))
    }

    fn bind_role_with(
        self: &Rc<Self>,
        client: &Client,
        role: &Rc<PassiveShellAssociation>,
        create: impl FnOnce() -> ResourceType,
    ) -> bool {
        if self.global.borrow().is_none()
            || self.wallpaper.upgrade().is_none()
            || self.event_loop.upgrade().is_none()
            || self
                .session
                .upgrade()
                .and_then(|session| role.panel_appearance_context(client, &session))
                .is_none()
        {
            return false;
        }
        let Some(geometry) = role.panel_appearance_geometry() else {
            return false;
        };
        let runtime = Rc::downgrade(self);
        let Some(geometry_changes) = geometry.on_invalidated(move |()| {
            if let Some(runtime) = runtime.upgrade() {
                runtime.queue_scoped();
            }
        }) else {
            return false;
        };
        let resource = create();
        let child_id = resource.id();
        let runtime = Rc::downgrade(self);
        let retirement = role.on_role_retired(move |()| {
            if let Some(runtime) = runtime.upgrade() {
                runtime.remove_scoped(&child_id, true);
            }
        });
        let binding = Rc::new(RoleAppearance {
            role: Rc::downgrade(role),
            resource: resource.downgrade(),
            version: resource.version(),
            _retirement: retirement,
            geometry,
            _geometry_changes: geometry_changes,
            last: RefCell::default(),
        });
        self.role_resources
            .borrow_mut()
            .insert(resource.id(), binding.clone());
        self.queue_scoped();
        true
    }
    fn remove_scoped(&self, id: &ObjectId, notify: bool) {
        // Withdraw the exact binding before any terminal wire event.
        let binding = self.role_resources.borrow_mut().remove(id);
        if notify
            && let Some(resource) = binding.and_then(|binding| binding.resource.upgrade().ok())
            && optional_panel_observation(resource.version())
        {
            resource.unavailable();
            if let Some((server, client)) = self.server.upgrade().zip(resource.client()) {
                let _ = server.flush_client(&client.id());
            }
        }
    }

    fn scoped_unavailable(&self, binding: &RoleAppearance) -> bool {
        // Preserve the old v1 scoped/legacy event contract. Only an exact
        // current v2 child can receive terminal unavailable (once).
        let current = self
            .role_resources
            .borrow()
            .get(&binding.resource.id())
            .is_some_and(|current| std::ptr::eq(current.as_ref(), binding));
        if current && optional_panel_observation(binding.version) {
            self.remove_scoped(&binding.resource.id(), true);
        }
        false
    }
    // Sample only after native output/WM publication settles. An invalidation
    // during an existing pass, or a nested busy prepare, retains the same hook.
    fn queue_scoped(self: &Rc<Self>) {
        if self.role_resources.borrow().is_empty() {
            return;
        }
        self.dirtied.set(true);
        if self.prepare.get().is_some() {
            return;
        }
        let Some(ev) = self.event_loop.upgrade() else {
            return;
        };
        let weak = Rc::downgrade(self);
        self.prepare.set(Some(ev.add_prepare_hook(move |ev| {
            let Some(runtime) = weak.upgrade() else {
                return;
            };
            if runtime.polling.replace(true) {
                return;
            }
            runtime.dirtied.set(false);
            let bindings: Vec<_> = runtime.role_resources.borrow().values().cloned().collect();
            let mut busy = false;
            for binding in bindings {
                busy |= runtime.scoped_snapshot(&binding);
            }
            runtime.polling.set(false);
            if !busy && !runtime.dirtied.get() {
                if let Some(hook) = runtime.prepare.take() {
                    ev.remove_prepare_hook(hook);
                }
            }
        })));
        ev.post(|_| {});
    }
    /// Returns true only when a nested or unsettled publication needs another prepare.
    fn scoped_snapshot(&self, binding: &RoleAppearance) -> bool {
        let (Ok(resource), Some(role), Some(source), Some(session)) = (
            binding.resource.upgrade(),
            binding.role.upgrade(),
            self.wallpaper.upgrade(),
            self.session.upgrade(),
        ) else {
            return self.scoped_unavailable(binding);
        };
        let Some(client) = resource.client() else {
            return self.scoped_unavailable(binding);
        };
        let Some((output_id, manager)) = role.panel_appearance_context(&client, &session) else {
            return self.scoped_unavailable(binding);
        };
        let output = match manager
            .display_manager()
            .map(|display| binding.geometry.sample_for(&display))
        {
            Some(LayerGeometrySample::Busy) => {
                // Existing settled publication may need another prepare.
                // A stopped/replaced source is terminal even while geometry
                // is busy; do not retain the old optional snapshot.
                if optional_panel_observation(binding.version)
                    && source
                        .scoped_panel_appearance(&session, &manager, None)
                        .is_none()
                {
                    return self.scoped_unavailable(binding);
                }
                return true;
            }
            Some(LayerGeometrySample::Ready(current)) => current
                .outputs
                .into_iter()
                .find(|current| current.output == output_id)
                .map(|found| found.logical.wayland_name),
            _ => None,
        };
        let Some(state) = source.scoped_panel_appearance(&session, &manager, output.as_deref())
        else {
            return self.scoped_unavailable(binding);
        };
        if self.global.borrow().is_none()
            || role
                .panel_appearance_context(&client, &session)
                .is_none_or(|(id, wm)| id != output_id || !Rc::ptr_eq(&manager, &wm))
            || !self
                .role_resources
                .borrow()
                .get(&resource.id())
                .is_some_and(|live| std::ptr::eq(live.as_ref(), binding))
        {
            return self.scoped_unavailable(binding);
        }
        // Outer None above means the original source is unavailable. The
        // still-live source may instead supply no current matching paint:
        // publish its genuine empty replacement to clear stale appearance,
        // and retain the same binding for the next real source revision.
        let state = output.zip(state);
        let Some(revision) = binding
            .last
            .borrow_mut()
            .next(session.transition_epoch(), &state)
        else {
            return false;
        };
        if let Some((output, state)) = state {
            resource.state(
                output,
                flags(state),
                state.look.fill.argb(),
                state.look.gradient.map_or(0, |color| color.argb()),
            );
        }
        resource.done((revision >> 32) as u32, revision as u32);
        if let Some(server) = self.server.upgrade() {
            let _ = server.flush_client(&client.id());
        }
        false
    }
    fn allowed(&self, resource: &ResourceType) -> bool {
        self.global.borrow().is_some()
            && resource.client().is_some_and(|client| {
                self.gate
                    .is_supervised_shell(&client, ShellComponent::Panel)
            })
    }
    fn snapshot(&self, resource: &ResourceType) {
        if !self.allowed(resource) {
            return;
        }
        let Some(wallpaper) = self.wallpaper.upgrade() else {
            return;
        };
        let (revision, states) = wallpaper.panel_appearance_snapshot();
        if self
            .session
            .upgrade()
            .is_some_and(|s| s.allows_supervised_shell())
        {
            for (name, state) in states {
                resource.state(
                    name,
                    flags(state),
                    state.look.fill.argb(),
                    state.look.gradient.map_or(0, |color| color.argb()),
                );
            }
        }
        resource.done((revision >> 32) as u32, revision as u32);
        if let Some((server, client)) = self.server.upgrade().zip(resource.client()) {
            let _ = server.flush_client(&client.id());
        }
    }
    fn publish(self: &Rc<Self>) {
        let resources: Vec<_> = self
            .resources
            .borrow()
            .iter()
            .filter_map(|w| w.upgrade().ok())
            .filter(|r| self.allowed(r))
            .collect();
        self.resources
            .replace(resources.iter().map(Resource::downgrade).collect());
        for resource in resources {
            self.snapshot(&resource);
        }
        self.queue_scoped();
    }
    pub fn shutdown(&self) {
        self.changes.borrow_mut().take();
        self.resources.borrow_mut().clear();
        let scoped: Vec<_> = self.role_resources.borrow().keys().cloned().collect();
        for id in scoped {
            self.remove_scoped(&id, true);
        }
        if let Some((ev, hook)) = self.event_loop.upgrade().zip(self.prepare.take()) {
            ev.remove_prepare_hook(hook);
        }
        if let Some((server, global)) = self.server.upgrade().zip(self.global.borrow_mut().take()) {
            server.handle().remove_global::<ProtocolState>(global);
        }
    }
}
/// The optional factory always initializes the exact new_id. There is no
/// service registration or snapshot when its original role or source fails.
pub(super) fn bind_optional_role(
    state: &ProtocolState,
    client: &Client,
    role: Option<Rc<PassiveShellAssociation>>,
    id: New<ResourceType>,
    init: &mut DataInit<'_, ProtocolState>,
) {
    let resource = init.init(id, ());
    if !optional_panel_observation(resource.version()) {
        resource.post_error(0u32, "invalid optional Panel appearance version");
        return;
    }
    let bound = state
        .panel_appearance
        .upgrade()
        .zip(role)
        .is_some_and(|(runtime, role)| {
            // This optional constructor cannot replace or duplicate an incumbent
            // on the very same role. Keep the original v1 binder unchanged.
            let incumbent = runtime.role_resources.borrow().values().any(|binding| {
                binding
                    .role
                    .upgrade()
                    .is_some_and(|current| Rc::ptr_eq(&current, &role))
            });
            if incumbent {
                return false;
            }
            // Negative preflight of the actual original source only. The
            // nested Some(None) is a live source without a paint sample,
            // not an unavailable service. The binder rechecks the role.
            let source_current = runtime
                .wallpaper
                .upgrade()
                .zip(runtime.session.upgrade())
                .is_some_and(|(source, session)| {
                    role.panel_appearance_context(client, &session)
                        .is_some_and(|(_, manager)| {
                            source
                                .scoped_panel_appearance(&session, &manager, None)
                                .is_some()
                        })
                });
            source_current && runtime.bind_role_with(client, &role, || resource.clone())
        });
    if !bound {
        resource.unavailable();
    }
}

impl Drop for PanelAppearanceRuntime {
    fn drop(&mut self) {
        self.shutdown();
    }
}
impl GlobalDispatch<ResourceType, GlobalData> for ProtocolState {
    fn can_view(client: Client, data: &GlobalData) -> bool {
        data.gate
            .is_supervised_shell(&client, ShellComponent::Panel)
    }
    fn bind(
        state: &mut Self,
        _: &DisplayHandle,
        client: &Client,
        resource: New<ResourceType>,
        data: &GlobalData,
        init: &mut DataInit<'_, Self>,
    ) {
        let resource = init.init(resource, ());
        if !data.gate.is_supervised_shell(client, ShellComponent::Panel) {
            resource.post_error(0u32, "Panel appearance capability revoked");
            return;
        }
        if let Some(runtime) = state.panel_appearance.upgrade() {
            runtime.resources.borrow_mut().push(resource.downgrade());
            runtime.snapshot(&resource);
        }
    }
}
impl Dispatch<ResourceType, ()> for ProtocolState {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &ResourceType,
        _: panel::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
    fn destroyed(state: &mut Self, _: ClientId, resource: &ResourceType, _: &()) {
        if let Some(runtime) = state.panel_appearance.upgrade() {
            runtime.remove_scoped(&resource.id(), false);
            runtime
                .resources
                .borrow_mut()
                .retain(|r| r.id() != resource.id());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        backend::headless::headless_backend::HeadlessBackend,
        compositor::{fence_watch::SurfaceDispatcher, output::Output},
        core::{main_loop::MainLoop, wallpaper_runtime::WallpaperDependencies},
        decoration::decoration_theme::Theme,
        display::{display_manager::DisplayManager, display_runtime::initialize_virtual},
        input::{input_manager::InputManager, seat::Seat},
        scene::scene::Scene,
        session::session_state::SessionState,
        wayland::privileged_client::PrivilegedClients,
        wm::window_manager::WindowManager,
    };
    use lawn_toolkit::base::{
        geometry::{Rect, Size},
        uuid::Uuid,
    };
    use std::{
        fs,
        os::unix::net::UnixStream,
        path::PathBuf,
        sync::mpsc,
        thread,
        time::{Duration, Instant},
    };
    use wayland_client::{
        Connection, Dispatch as ClientDispatch, QueueHandle,
        globals::{GlobalListContents, registry_queue_init},
        protocol::wl_registry,
    };
    mod wire {
        #![allow(
            dead_code,
            non_camel_case_types,
            unused_unsafe,
            unused_variables,
            non_upper_case_globals,
            non_snake_case,
            unused_imports,
            missing_docs,
            clippy::all
        )]
        use wayland_client;
        use wayland_client::protocol::*;
        pub mod __interfaces {
            use wayland_client::protocol::__interfaces::*;
            wayland_scanner::generate_interfaces!("protocols/cutefish-panel-appearance-v1.xml");
        }
        use self::__interfaces::*;
        wayland_scanner::generate_client_code!("protocols/cutefish-panel-appearance-v1.xml");
    }
    use wire::cutefish_panel_appearance_v1 as client_panel;
    #[derive(Default)]
    struct ClientState {
        pending: Vec<String>,
        last: Vec<String>,
        revision: u64,
    }
    impl ClientDispatch<wl_registry::WlRegistry, GlobalListContents> for ClientState {
        fn event(
            _: &mut Self,
            _: &wl_registry::WlRegistry,
            _: wl_registry::Event,
            _: &GlobalListContents,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }
    impl ClientDispatch<client_panel::CutefishPanelAppearanceV1, ()> for ClientState {
        fn event(
            state: &mut Self,
            _: &client_panel::CutefishPanelAppearanceV1,
            event: client_panel::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                client_panel::Event::State { output, .. } => state.pending.push(output),
                client_panel::Event::Done {
                    revision_hi,
                    revision_lo,
                } => {
                    state.revision = (u64::from(revision_hi) << 32) | u64::from(revision_lo);
                    state.last = std::mem::take(&mut state.pending);
                }
                client_panel::Event::Unavailable => panic!("legacy v1 received v2 event"),
            }
        }
    }
    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn drive<T>(server: &Server<ProtocolState>, rx: &mpsc::Receiver<T>) -> T {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match rx.try_recv() {
                Ok(value) => return value,
                Err(mpsc::TryRecvError::Disconnected) => panic!("fixture client ended"),
                _ => {}
            }
            server.dispatch(Duration::from_millis(1)).unwrap();
            server.flush().unwrap();
            assert!(Instant::now() < deadline);
        }
    }
    #[test]
    fn still_current_optional_appearance_can_clear_and_publish_again() {
        assert!(optional_panel_observation(2));
        let actual = Some((
            "DP-1".to_string(),
            PanelAppearance {
                look: Default::default(),
                wallpaper_valid: true,
                fullscreen: false,
                blur_allowed: false,
            },
        ));
        let mut last = LastPanelSnapshot::default();
        assert_eq!(last.next(1, &None), Some(1));
        assert_eq!(last.next(1, &actual), Some(2));
        // A still-current source with no matching applied paint clears
        // the last projection, rather than terminally retiring the child.
        assert_eq!(last.next(1, &None), Some(3));
        assert_eq!(last.next(1, &None), None);
        assert_eq!(last.next(1, &actual), Some(4));
    }

    #[test]
    fn scoped_appearance_suppresses_unrelated_changes_but_clears_and_renews() {
        let appearance = PanelAppearance {
            look: Default::default(),
            wallpaper_valid: false,
            fullscreen: false,
            blur_allowed: false,
        };
        let first = Some(("DP-1".to_string(), appearance));
        let mut history = LastPanelSnapshot::default();
        assert_eq!(history.next(1, &None), Some(1));
        assert_eq!(history.next(1, &first), Some(2));
        assert_eq!(history.next(1, &first), None);
        assert_eq!(history.next(1, &None), Some(3));
        assert_eq!(history.next(1, &None), None);
        assert_eq!(history.next(2, &None), Some(4));
        assert_eq!(history.next(2, &first), Some(5));
        assert_eq!(history.next(3, &first), Some(6));
        assert_eq!(history.next(3, &Some(("DP-2".into(), appearance))), Some(7));
    }

    #[test]
    fn ordinary_and_dock_cannot_bind_panel_snapshot_clears_on_sleep() {
        let tmp =
            Temp(std::env::temp_dir().join(format!("lawn-panel-appearance-{}", Uuid::generate())));
        fs::create_dir(&tmp.0).unwrap();
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        scene.set_size(Size::new(1920, 1080));
        let tree =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let seat = Seat::new();
        let windows =
            WindowManager::new(tree.clone(), main.event_loop().clone(), Some(seat.clone()));
        let input = InputManager::new(seat, tree.clone(), main.event_loop().clone());
        let display = Rc::new(DisplayManager::default());
        let session = SessionController::new(None, None, SessionState::Active);
        let theme = Rc::new(Theme::default());
        tree.mutate(|t| windows.set_display_manager(t, Some(&display)))
            .unwrap();
        let wallpaper = WallpaperRuntime::attach(WallpaperDependencies {
            event_loop: main.event_loop(),
            compositor: tree.clone(),
            windows: windows.clone(),
            display: display.clone(),
            session: session.clone(),
            theme: theme.clone(),
            appearance_bus: None,
            cache_directory: tmp.0.join("cache"),
            services_settings: tmp.0.join("services.conf"),
            shell_settings: tmp.0.join("shell.conf"),
            managed_root: tmp.0.join("heic"),
            location_settings: tmp.0.join("wallpaper.conf"),
        })
        .unwrap();
        let backend = HeadlessBackend::new(tree.clone(), main.event_loop(), 1);
        let mut primary = Output::default();
        let extra = backend.create_outputs(&mut primary);
        let mut outputs = vec![primary];
        outputs.extend(extra);
        tree.mutate(|t| {
            windows.set_output_bounds(t, Rect::new(0, 0, 1920, 1080));
            assert!(initialize_virtual(
                &display,
                &mut outputs,
                "appearance-fixture",
                &[],
                t,
                &input
            ));
        })
        .unwrap();
        assert!(!wallpaper.panel_appearance_snapshot().1.is_empty());
        let server = ProtocolState::create_server(tree, false).unwrap();
        let privileges = PrivilegedClients::new(&server);
        let runtime =
            PanelAppearanceRuntime::register(&server, &wallpaper, &session, privileges.gate())
                .unwrap();
        let (server_peer, ordinary) = UnixStream::pair().unwrap();
        server.insert_client(server_peer).unwrap();
        let (dock, dock_lease) = privileges
            .supervised_shell_connections()
            .create(ShellComponent::Dock)
            .unwrap();
        dock_lease.activate(std::process::id()).unwrap();
        for peer in [ordinary, dock] {
            let (tx, rx) = mpsc::channel();
            let child = thread::spawn(move || {
                let conn = Connection::from_socket(peer).unwrap();
                let (globals, q) = registry_queue_init::<ClientState>(&conn).unwrap();
                tx.send(
                    globals
                        .bind::<client_panel::CutefishPanelAppearanceV1, _, _>(
                            &q.handle(),
                            1..=1,
                            (),
                        )
                        .is_err(),
                )
                .unwrap();
            });
            assert!(drive(&server, &rx));
            child.join().unwrap();
        }
        let (peer, lease) = privileges
            .supervised_shell_connections()
            .create(ShellComponent::Panel)
            .unwrap();
        lease.activate(std::process::id()).unwrap();
        let (tx, rx) = mpsc::channel();
        let (resume, step) = mpsc::channel();
        let child = thread::spawn(move || {
            let conn = Connection::from_socket(peer).unwrap();
            let (globals, mut q) = registry_queue_init::<ClientState>(&conn).unwrap();
            let _client: client_panel::CutefishPanelAppearanceV1 =
                globals.bind(&q.handle(), 1..=1, ()).unwrap();
            let mut state = ClientState::default();
            q.roundtrip(&mut state).unwrap();
            tx.send((state.revision, !state.last.is_empty())).unwrap();
            step.recv_timeout(Duration::from_secs(5)).unwrap();
            q.roundtrip(&mut state).unwrap();
            tx.send((state.revision, !state.last.is_empty())).unwrap();
        });
        let (rev, shown) = drive(&server, &rx);
        assert!(shown);
        session.set_sleeping(true);
        resume.send(()).unwrap();
        let (new_rev, shown) = drive(&server, &rx);
        assert!(new_rev > rev && !shown);
        child.join().unwrap();
        runtime.shutdown();
        drop(lease);
        drop(dock_lease);
    }
}
