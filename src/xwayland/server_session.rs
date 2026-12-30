// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by the BSD license in LICENSE.
//! XwaylandServer::start/arm/stopIdle/fail/stop. Own the session files and
//! listening endpoints across epochs, never restart from an XWM callback.
use super::{
    display_sockets::DisplaySockets,
    launch::write_readiness,
    server_epoch::{Notifications, ServerEpoch},
    surface_association::SurfaceAssociation,
    xwayland_server::{Options, RestartHistory, SessionFiles},
    xwm_resources::Resources,
    xwm_setup::ClientWindows,
};
use crate::{
    compositor::fence_watch::SurfaceDispatcher,
    wayland::{protocols::ProtocolState, server::Server},
    wm::window_manager::WindowManager,
};
use lawn_toolkit::base::event_loop::EventLoop;
use std::{
    cell::{Cell, RefCell},
    fs, io,
    os::fd::AsFd,
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    time::{SystemTime, UNIX_EPOCH},
};
pub struct Callbacks {
    pub ready: Box<dyn Fn()>,
    pub started: Box<dyn Fn()>,
    pub stopping: Box<dyn Fn()>,
    pub failure: Box<dyn Fn(String)>,
    pub background_client: Option<Rc<dyn Fn(i32) -> bool>>,
}
pub type WindowFactory =
    dyn Fn(Rc<RefCell<SurfaceAssociation>>, Option<u32>, &Options, &Path) -> Rc<dyn ClientWindows>;
pub struct ServerSession {
    weak: Weak<Self>,
    server: Rc<Server<ProtocolState>>,
    manager: Rc<WindowManager>,
    tree: SurfaceDispatcher,
    ev: Rc<EventLoop>,
    callbacks: Callbacks,
    windows: Box<WindowFactory>,
    options: RefCell<Options>,
    files: RefCell<Option<SessionFiles>>,
    sockets: RefCell<Option<Rc<DisplaySockets>>>,
    epoch: RefCell<Option<Rc<ServerEpoch>>>,
    restarts: RefCell<RestartHistory>,
    generation: Cell<u64>,
    display: RefCell<String>,
    error: RefCell<String>,
    published: Cell<bool>,
    stopping: Cell<bool>,
    scale: Cell<f64>,
    cursor_size: Cell<i32>,
    cursor_theme: RefCell<String>,
}
impl ServerSession {
    /// Construct the source XWM owner for each epoch. This does not start a
    /// process or open a listener. Native SIGKILL is deliberately opt-in;
    /// a host may provide the explicit verified-local-PID callback, while
    /// XKillClient always remains on the private X connection.
    pub fn with_x11_windows(
        server: Rc<Server<ProtocolState>>,
        manager: Rc<WindowManager>,
        tree: SurfaceDispatcher,
        ev: Rc<EventLoop>,
        terminate_local: Option<Rc<dyn Fn(u32)>>,
        callbacks: Callbacks,
    ) -> Rc<Self> {
        let wm = manager.clone();
        let surfaces = tree.clone();
        Self::new(
            server,
            manager,
            tree,
            ev,
            Box::new(move |association, _server_pid, options, _directory| {
                let windows = super::xwm_windows::X11Windows::new(
                    wm.clone(),
                    surfaces.clone(),
                    association,
                    options.window_limit,
                );
                windows.set_ping_timeout(options.ping_timeout_ms.max(0) as u64);
                windows.set_local_termination_handler(terminate_local.clone());
                // ServerEpoch supplies the current process id and private icon directory.
                windows
            }),
            callbacks,
        )
    }
    pub fn new(
        server: Rc<Server<ProtocolState>>,
        manager: Rc<WindowManager>,
        tree: SurfaceDispatcher,
        ev: Rc<EventLoop>,
        windows: Box<WindowFactory>,
        callbacks: Callbacks,
    ) -> Rc<Self> {
        Rc::new_cyclic(|weak| Self {
            weak: weak.clone(),
            server,
            manager,
            tree,
            ev,
            windows,
            callbacks,
            options: Default::default(),
            files: Default::default(),
            sockets: Default::default(),
            epoch: Default::default(),
            restarts: Default::default(),
            generation: 0.into(),
            display: Default::default(),
            error: Default::default(),
            published: false.into(),
            stopping: false.into(),
            scale: 1.0.into(),
            cursor_size: 24.into(),
            cursor_theme: RefCell::new("default".into()),
        })
    }
    pub fn start(&self, options: Options) -> bool {
        let runtime = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| "/tmp".into());
        self.start_at(options, &runtime)
    }
    /// Same start path with an explicit runtime parent. No new preference or
    /// env mutation is needed by reliably sandboxed or embedded callers.
    pub fn start_at(&self, options: Options, runtime: &Path) -> bool {
        self.start_with(options, runtime, DisplaySockets::open)
    }
    fn start_with(
        &self,
        options: Options,
        runtime: &Path,
        listen: impl FnOnce(Rc<EventLoop>) -> io::Result<Rc<DisplaySockets>>,
    ) -> bool {
        self.stop();
        self.error.borrow_mut().clear();
        let lazy = options.lazy;
        *self.options.borrow_mut() = options;
        *self.restarts.borrow_mut() = Default::default();
        match SessionFiles::create(runtime) {
            Ok(f) => {
                self.files.replace(Some(f));
            }
            Err(e) => {
                self.fail(e.into());
                return false;
            }
        }
        if !lazy {
            return self.launch();
        }
        let sockets = match listen(self.ev.clone()) {
            Ok(s) => s,
            Err(_) => {
                self.fail("cannot open X11 display sockets".into());
                return false;
            }
        };
        self.display.replace(sockets.display().into());
        self.sockets.replace(Some(sockets));
        let readiness = self.options.borrow().readiness_file.clone();
        if !readiness.as_os_str().is_empty() {
            let authority = self.authority().unwrap();
            let result = authority
                .to_str()
                .ok_or("cannot publish readiness file")
                .and_then(|a| write_readiness(&readiness, &self.display.borrow(), a));
            if let Err(e) = result {
                self.fail(e.into());
                return false;
            }
        }
        self.published.set(true);
        self.arm();
        if self.error.borrow().is_empty() {
            (self.callbacks.ready)();
            true
        } else {
            false
        }
    }
    fn arm(&self) {
        let sockets = self.sockets.borrow().clone();
        let Some(sockets) = sockets else { return };
        let w = self.weak.clone();
        if let Err(e) = sockets.arm(move || {
            if let Some(s) = w.upgrade()
                && s.epoch.borrow().as_ref().and_then(|e| e.client()).is_none()
            {
                s.launch();
            }
        }) {
            self.fail(e.to_string());
        }
    }
    fn launch(&self) -> bool {
        let Some((authority, directory)) = self
            .files
            .borrow()
            .as_ref()
            .map(|f| (f.authority().to_owned(), f.directory().to_owned()))
        else {
            return false;
        };
        let gen_id = self.generation.get().wrapping_add(1);
        self.generation.set(gen_id);
        let display = self.display();
        let opts = self.options.borrow().clone();
        let policy = opts.clone();
        let mut r = Resources::default();
        r.scale = self.scale.get();
        r.cursor_size = self.cursor_size.get();
        r.cursor_theme = self.cursor_theme.borrow().clone();
        let sockets = self.sockets.borrow().clone();
        let fds = sockets
            .as_ref()
            .map(|s| s.sockets().iter().map(AsFd::as_fd).collect())
            .unwrap_or_else(Vec::new);
        let w = self.weak.clone();
        let ws = w.clone();
        let wf = w.clone();
        let wi = w.clone();
        let result = ServerEpoch::launch(
            self.server.clone(),
            self.manager.clone(),
            self.tree.clone(),
            self.ev.clone(),
            opts,
            &authority,
            &display,
            &fds,
            Rc::new(RefCell::new(r)),
            |a, pid| (self.windows)(a, pid, &policy, &directory),
            Notifications {
                ready: Box::new(move || {
                    if let Some(s) = w.upgrade().filter(|s| s.generation.get() == gen_id) {
                        if let Some(epoch) = s.epoch.borrow().as_ref() {
                            s.display.replace(epoch.display());
                        }
                        s.published.set(true);
                        (s.callbacks.ready)();
                    }
                }),
                started: Box::new(move || {
                    if let Some(s) = ws.upgrade().filter(|s| s.generation.get() == gen_id) {
                        (s.callbacks.started)();
                    }
                }),
                failure: Box::new(move |e| {
                    if let Some(s) = wf.upgrade().filter(|s| s.generation.get() == gen_id) {
                        s.fail(e);
                    }
                }),
                idle: Box::new(move || {
                    if let Some(s) = wi.upgrade().filter(|s| s.generation.get() == gen_id) {
                        (s.callbacks.stopping)();
                        s.teardown(true);
                        s.arm();
                    }
                }),
                background_client: self.callbacks.background_client.clone(),
            },
        );
        match result {
            Ok(epoch) if self.generation.get() == gen_id => {
                self.epoch.replace(Some(epoch));
                true
            }
            Ok(epoch) => {
                epoch.stop();
                false
            }
            Err(_) => false,
        }
    }
    fn fail(&self, error: String) {
        if self.stopping.get() || !self.error.borrow().is_empty() {
            return;
        }
        let limit = self.options.borrow().restart_limit;
        let now = match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(d) => d.as_millis().min(i64::MAX as u128) as i64,
            Err(e) => -(e.duration().as_millis().min(i64::MAX as u128) as i64),
        };
        if self.published.get() && self.restarts.borrow_mut().may_restart(now, limit) {
            let lazy = self.options.borrow().lazy;
            self.teardown(true);
            if lazy {
                self.arm();
            } else {
                self.launch();
            }
            return;
        }
        self.error.replace(error.clone());
        self.stop();
        (self.callbacks.failure)(error);
    }
    pub fn stop(&self) {
        self.teardown(false);
        self.published.set(false);
    }
    fn teardown(&self, keep: bool) {
        if self.stopping.replace(true) {
            return;
        }
        self.generation.set(self.generation.get().wrapping_add(1));
        let e = self.epoch.borrow_mut().take();
        if let Some(e) = e {
            e.stop();
        }
        if !keep {
            self.sockets.borrow_mut().take();
            let path = self.options.borrow().readiness_file.clone();
            if !path.as_os_str().is_empty() {
                let _ = fs::remove_file(path);
            }
            self.files.borrow_mut().take();
            self.display.borrow_mut().clear();
        }
        self.stopping.set(false);
    }
    pub fn display(&self) -> String {
        self.display.borrow().clone()
    }
    pub fn authority(&self) -> Option<PathBuf> {
        self.files
            .borrow()
            .as_ref()
            .map(|f| f.authority().to_owned())
    }
    pub fn error(&self) -> String {
        self.error.borrow().clone()
    }
    pub fn is_published(&self) -> bool {
        self.published.get()
    }
    pub fn is_ready(&self) -> bool {
        self.epoch.borrow().as_ref().is_some_and(|e| e.is_ready())
    }
    pub fn process_id(&self) -> Option<u32> {
        self.epoch.borrow().as_ref().and_then(|e| e.pid())
    }
    pub fn set_scale(&self, scale: f64) -> io::Result<()> {
        if scale <= 0. || scale == self.scale.get() {
            return Ok(());
        }
        self.scale.set(scale);
        if let Some(e) = self.epoch.borrow().clone() {
            e.set_scale(scale)?;
        }
        Ok(())
    }
    pub fn set_cursor_theme(&self, theme: &str, size: i32) -> io::Result<()> {
        self.cursor_theme.replace(theme.into());
        self.cursor_size.set(size);
        if let Some(e) = self.epoch.borrow().clone() {
            e.set_cursor_theme(theme, size)?;
        }
        Ok(())
    }
}
impl Drop for ServerSession {
    fn drop(&mut self) {
        self.stop();
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        compositor::sub_surface::SurfaceId,
        core::main_loop::MainLoop,
        input::seat::Seat,
        scene::scene::Scene,
        wm::window::Window,
        xwayland::{
            xwm_claim::ClaimedRoot, xwm_geometry::Coordinates, xwm_replies::ReplyPump,
            xwm_start::Capabilities,
        },
    };
    use std::{
        io::Write,
        os::unix::{fs::PermissionsExt, net::UnixStream},
        time::{Duration, Instant},
    };
    use x11rb::{errors::ConnectionError, protocol::Event};
    struct NoWindows;
    impl ClientWindows for NoWindows {
        fn window_for_surface(&self, _: SurfaceId) -> u32 {
            0
        }
        fn root_entries(&self) -> Vec<(u32, u64, Rc<Window>)> {
            vec![]
        }
        fn event(
            &self,
            _: &Event,
            _: &Rc<ReplyPump>,
            _: &ClaimedRoot,
            _: &Capabilities,
        ) -> Result<(), ConnectionError> {
            panic!("missing executable must not produce X11 events")
        }
        fn scale_changed(&self, _: &Coordinates) {}
    }
    #[test]
    fn published_lazy_session_rearms_existing_fds_then_stops_at_retry_limit() {
        struct Temp(PathBuf);
        impl Drop for Temp {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let root = Temp(std::env::temp_dir().join(format!(
            "lawn-xserver-session-{}",
            lawn_toolkit::base::uuid::Uuid::generate()
        )));
        fs::create_dir(&root.0).unwrap();
        fs::set_permissions(&root.0, fs::Permissions::from_mode(0o700)).unwrap();
        let dir = root.0.join(".X11-unix");
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o1700)).unwrap();
        let main = MainLoop::new().unwrap();
        let ev = main.event_loop().clone();
        let scene = Scene::default();
        let tree = SurfaceDispatcher::with_surface_container(ev.clone(), scene.root());
        let wayland = ProtocolState::create_server(tree.clone(), false).unwrap();
        let manager = WindowManager::new(tree.clone(), ev.clone(), Some(Seat::new()));
        let startup = Rc::new(Cell::new(0));
        let count = startup.clone();
        let events = Rc::new(RefCell::new(vec![]));
        let ready = events.clone();
        let fail = events.clone();
        let session = ServerSession::new(
            wayland,
            manager,
            tree,
            ev.clone(),
            Box::new(move |_, pid, _, _| {
                assert!(pid.is_none());
                count.set(count.get() + 1);
                Rc::new(NoWindows)
            }),
            Callbacks {
                ready: Box::new(move || ready.borrow_mut().push("ready".to_string())),
                started: Box::new(|| panic!("exec must fail")),
                stopping: Box::new(|| panic!("not idle")),
                failure: Box::new(move |e| fail.borrow_mut().push(e)),
                background_client: None,
            },
        );
        let mut peers = vec![];
        let output = root.0.join("ready.json");
        assert!(session.start_with(
            Options {
                lazy: true,
                restart_limit: 1,
                executable: root.0.join("nonexistent-test-fixture"),
                readiness_file: output.clone(),
                ..Default::default()
            },
            &root.0,
            |ev| DisplaySockets::open_with(
                ev,
                &root.0,
                |path, abstract_name| {
                    if !abstract_name {
                        fs::write(path, b"private regular-file stand-in")?;
                    }
                    let (a, b) = UnixStream::pair()?;
                    peers.push(b);
                    Ok(a.into())
                },
                |_| panic!("no stale file expected")
            )
        ));
        assert!(session.is_published() && !session.is_ready());
        assert_eq!(session.display(), ":0");
        assert_eq!(startup.get(), 0);
        let auth = session.authority().unwrap();
        assert!(auth.is_file() && output.is_file());
        assert_eq!(events.borrow().as_slice(), ["ready"]);
        // The readable byte stays pending: after the first failed exec the
        // very same fds wake again, exactly as a waiting client's dataless connect.
        peers[0].write_all(b"queued").unwrap();
        let end = Instant::now() + Duration::from_secs(5);
        while session.error().is_empty() {
            ev.dispatch().unwrap();
            std::thread::yield_now();
            assert!(Instant::now() < end);
        }
        assert_eq!(startup.get(), 2);
        assert_eq!(events.borrow().len(), 2);
        assert_eq!(events.borrow()[1], session.error());
        assert!(
            !auth.exists()
                && !output.exists()
                && !dir.join("X0").exists()
                && !root.0.join(".X0-lock").exists()
        );
        assert!(session.authority().is_none() && !session.is_published());
        session.stop();
    }

    /// Real XWayland, not a mocked X server. Invoke only in a disposable
    /// user/mount/network namespace with private /tmp and explicit
    /// LAWN_TEST_XWAYLAND executable. Never use the host DISPLAY.
    #[test]
    #[ignore = "requires real XWayland and a disposable private display namespace"]
    fn real_xwayland_on_private_listeners_maps_and_retires_window() {
        use crate::{
            core::{
                compositor_options::CompositorOptions,
                headless_shell::{HeadlessShell, HeadlessShellDependencies},
            },
            input::input_method_settings::InputMethodSettings,
        };
        use std::{os::unix::net::UnixListener, sync::mpsc, thread};
        use x11rb::{
            connection::Connection,
            protocol::xproto::*,
            rust_connection::{DefaultStream, RustConnection},
            wrapper::ConnectionExt as _,
        };

        let executable = PathBuf::from(
            std::env::var_os("LAWN_TEST_XWAYLAND")
                .expect("provide the XWayland executable in a disposable namespace"),
        );
        assert!(executable.is_absolute() && executable.is_file());
        struct Temp(PathBuf);
        impl Drop for Temp {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let root = Temp(std::env::temp_dir().join(format!(
            "lawn-live-x11-{}",
            lawn_toolkit::base::uuid::Uuid::generate()
        )));
        fs::create_dir(&root.0).unwrap();
        fs::set_permissions(&root.0, fs::Permissions::from_mode(0o700)).unwrap();
        let dir = root.0.join(".X11-unix");
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o1700)).unwrap();

        let main = MainLoop::new().unwrap();
        let options = CompositorOptions::parse(&["lawn-compositor", "--no-drm"], false).unwrap();
        let shell = HeadlessShell::new(HeadlessShellDependencies {
            options: &options,
            event_loop: main.event_loop(),
            input_method_settings: Rc::new(InputMethodSettings::new(
                Some(root.0.join("compositor.conf")),
                vec![root.0.clone()],
            )),
            secure_settings: &root.0.join("services.conf"),
            compositor_settings: &root.0.join("compositor.conf"),
            keyboard_settings: &root.0.join("compositor.conf"),
            shell_settings: &root.0.join("shell.conf"),
            appearance_bus: None,
            dependency_bindir: &root.0,
            portal_backend: &root.0.join("portal"),
            instance: "private-xwayland-live",
            persistent_keys: &[],
        })
        .unwrap();
        shell.wayland.server.start_on(main.event_loop()).unwrap();
        let started = Rc::new(Cell::new(0));
        let count = started.clone();
        let session = ServerSession::with_x11_windows(
            shell.wayland.server.clone(),
            shell.windows.clone(),
            shell.compositor.clone(),
            main.event_loop().clone(),
            None,
            Callbacks {
                ready: Box::new(|| {}),
                started: Box::new(move || count.set(count.get() + 1)),
                stopping: Box::new(|| {}),
                failure: Box::new(|error| eprintln!("private XWayland failed: {error}")),
                background_client: None,
            },
        );
        assert!(session.start_with(
            Options {
                executable,
                software: true,
                lazy: true,
                restart_limit: 0,
                ..Default::default()
            },
            &root.0,
            |ev| DisplaySockets::open_with(
                ev,
                &root.0,
                |path, second| {
                    // XWayland inherits only these two private listener FDs.
                    // The client connects by path: no ambient DISPLAY lookup.
                    let path = if second {
                        path.with_extension("aux")
                    } else {
                        path.to_owned()
                    };
                    UnixListener::bind(path).map(Into::into)
                },
                |_| false
            )
        ));
        assert_eq!(session.display(), ":0");
        assert!(!session.is_ready());
        assert!(session.is_published());
        let path = dir.join("X0");
        let authority = session.authority().unwrap();
        let bytes = fs::read(&authority).unwrap();
        assert_eq!(&bytes[8..26], b"MIT-MAGIC-COOKIE-1");
        let auth = bytes[28..].to_vec();
        let (mapped_tx, mapped_rx) = mpsc::channel();
        let (close_tx, close_rx) = mpsc::channel();
        let (closed_tx, closed_rx) = mpsc::channel();
        let client = thread::spawn(move || {
            let (stream, _) =
                DefaultStream::from_unix_stream(UnixStream::connect(path).unwrap()).unwrap();
            let conn = RustConnection::connect_to_stream_with_auth_info(
                stream,
                0,
                b"MIT-MAGIC-COOKIE-1".to_vec(),
                auth,
            )
            .unwrap();
            let screen = &conn.setup().roots[0];
            let id = conn.generate_id().unwrap();
            conn.create_window(
                screen.root_depth,
                id,
                screen.root,
                30,
                40,
                300,
                180,
                0,
                WindowClass::INPUT_OUTPUT,
                screen.root_visual,
                &CreateWindowAux::new().background_pixel(screen.white_pixel),
            )
            .unwrap()
            .check()
            .unwrap();
            conn.change_property8(
                PropMode::REPLACE,
                id,
                AtomEnum::WM_NAME,
                AtomEnum::STRING,
                b"Lawn private X11 window",
            )
            .unwrap()
            .check()
            .unwrap();
            conn.map_window(id).unwrap().check().unwrap();
            conn.clear_area(false, id, 0, 0, 300, 180)
                .unwrap()
                .check()
                .unwrap();
            conn.flush().unwrap();
            mapped_tx.send(()).unwrap();
            close_rx.recv().unwrap();
            conn.destroy_window(id).unwrap().check().unwrap();
            conn.flush().unwrap();
            closed_tx.send(()).unwrap();
        });
        let until = |predicate: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(15);
            while !predicate() {
                main.event_loop().dispatch().unwrap();
                assert!(session.error().is_empty(), "{}", session.error());
                assert!(shell.wayland.server.last_error().is_none());
                assert!(Instant::now() < deadline, "private XWayland timed out");
                thread::sleep(Duration::from_millis(1));
            }
        };
        let client_mapped = Cell::new(false);
        until(&|| {
            if !client_mapped.get() {
                client_mapped.set(mapped_rx.try_recv().is_ok());
            }
            client_mapped.get()
                && session.is_ready()
                && shell
                    .windows
                    .windows()
                    .iter()
                    .any(|w| w.title() == "Lawn private X11 window" && w.root_surface().is_some())
        });
        assert_eq!(started.get(), 1);
        let windows = shell.windows.windows();
        let window = windows
            .iter()
            .find(|w| w.title() == "Lawn private X11 window")
            .unwrap();
        assert!(window.is_visible());
        assert_eq!(
            shell
                .windows
                .window_for_root_surface(window.root_surface().unwrap())
                .unwrap()
                .id(),
            window.id(),
        );
        close_tx.send(()).unwrap();
        let client_closed = Cell::new(false);
        until(&|| {
            if !client_closed.get() {
                client_closed.set(closed_rx.try_recv().is_ok());
            }
            client_closed.get() && !shell.windows.has_window(window)
        });
        client.join().unwrap();
        session.stop();
        assert!(!authority.exists());
        assert!(!session.is_published());
        shell.shutdown().unwrap();
    }
}
