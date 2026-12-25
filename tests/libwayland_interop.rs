// Copyright 2026 The Cutefish Authors
// SPDX-License-Identifier: BSD-3-Clause
//! Independent libwayland-client process, connecting through the native
//! WAYLAND_SOCKET descriptor. No named socket or actual desktop is used.
use lawn_compositor::{
    compositor::fence_watch::SurfaceDispatcher,
    core::{
        compositor_options::CompositorOptions,
        compositor_shell::{HeadlessDependencies, init_headless},
        main_loop::MainLoop,
        wayland_initialization::{WaylandDependencies, WaylandInitialization},
    },
    cursor::cursor::Cursor,
    display::display_manager::DisplayManager,
    input::{input_manager::InputManager, input_method_settings::InputMethodSettings, seat::Seat},
    scene::{node::Node, scene::Scene},
    session::{session_controller::SessionController, session_state::SessionState},
    wm::window_manager::WindowManager,
};
use lawn_toolkit::base::{geometry::Size, process::Process};
use std::{
    cell::Cell,
    os::{fd::AsFd, unix::net::UnixStream},
    rc::Rc,
    thread,
    time::{Duration, Instant},
};

#[test]
fn source_wayland_headless_startup_accepts_independent_libwayland_registry() {
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    let dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let seat = Seat::new();
    let manager = WindowManager::new(
        dispatcher.clone(),
        main.event_loop().clone(),
        Some(seat.clone()),
    );
    let input = InputManager::new(seat.clone(), dispatcher.clone(), main.event_loop().clone());
    let display = Rc::new(DisplayManager::default());
    let popup = scene
        .root()
        .add_child(Node::new("input-method-popup"))
        .ok()
        .unwrap();
    let cursor = Cursor::new(&seat, scene.root(), main.event_loop(), 24);
    let session = SessionController::new(None, None, SessionState::Active);
    let dir = std::env::temp_dir().join(format!(
        "lawn-libwayland-{}",
        lawn_toolkit::base::uuid::Uuid::generate()
    ));
    std::fs::create_dir(&dir).unwrap();
    let settings = Rc::new(InputMethodSettings::new(
        Some(dir.join("compositor.conf")),
        vec![dir.clone()],
    ));
    let options = CompositorOptions::parse(
        &[
            "cutefish-compositor",
            "--no-drm",
            "--headless-outputs",
            "2",
            "--scale",
            "1.5",
        ],
        false,
    )
    .unwrap();
    let startup = WaylandInitialization::new(WaylandDependencies {
        options: &options,
        event_loop: main.event_loop(),
        compositor: &dispatcher,
        seat: &seat,
        input: &input,
        window_manager: &manager,
        display_manager: &display,
        input_method_popup_layer: popup,
        input_method_settings: settings,
        dependency_bindir: &dir,
        portal_backend: &dir.join("portal"),
        packed_rgb10_shm: false,
    })
    .unwrap();
    let _headless = init_headless(
        HeadlessDependencies {
            event_loop: main.event_loop(),
            scene: &scene,
            compositor: &dispatcher,
            window_manager: &manager,
            input_manager: &input,
            cursor: &cursor,
            session: &session,
            server: &startup.server,
            display_manager: &display,
            input_method: Some(&startup.restricted.input_method),
        },
        options.headless_outputs,
        "independent-wayland-instance",
        &[],
    )
    .unwrap();
    assert_eq!(scene.size(), Size::new(2560, 720));
    assert_eq!(manager.output_areas().len(), 2);
    // Use the same native loop as the actual Wayland server. Named listening
    // is separate; the accepted socket is supplied by the local test.
    startup.server.start_on(main.event_loop()).unwrap();
    for trusted in [false, true] {
        let (accepted, peer) = UnixStream::pair().unwrap();
        if trusted {
            startup
                .restricted
                .privileged
                .adopt_shell_connection(accepted)
                .unwrap();
        } else {
            startup.server.insert_client(accepted).unwrap();
        }
        let process = Process::new(main.event_loop());
        let finished = Rc::new(Cell::new(None));
        let copy = finished.clone();
        process.on_finished(move |_, code, signaled| copy.set(Some((code, signaled))));
        let mut env: Vec<_> = std::env::vars_os()
            .filter(|(key, _)| {
                key != "WAYLAND_SOCKET"
                    && key != "WAYLAND_DISPLAY"
                    && key != "DISPLAY"
                    && key != "LAWN_LIBWAYLAND_TRUSTED"
            })
            .collect();
        env.push(("WAYLAND_SOCKET".into(), "3".into()));
        env.push((
            "LAWN_LIBWAYLAND_TRUSTED".into(),
            if trusted { "1" } else { "0" }.into(),
        ));
        process.set_environment(env);
        process.set_inherited_fd(Some(peer.as_fd())).unwrap();
        process
            .start(
                std::env::current_exe().unwrap(),
                &[
                    "--ignored",
                    "--exact",
                    "libwayland_child_registry_probe",
                    "--nocapture",
                ],
            )
            .unwrap();
        process.set_inherited_fd(None).unwrap();
        drop(peer);
        let deadline = Instant::now() + Duration::from_secs(5);
        while finished.get().is_none() {
            main.event_loop().dispatch().unwrap();
            if Instant::now() >= deadline {
                process.kill();
                panic!("independent libwayland child timed out");
            }
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(
            finished.get(),
            Some((0, false)),
            "libwayland child output: {}\n{}",
            String::from_utf8_lossy(&process.standard_output()),
            String::from_utf8_lossy(&process.standard_error()),
        );
        let deadline = Instant::now() + Duration::from_secs(3);
        while startup.server.tracked_client_count() != 0 {
            assert!(Instant::now() < deadline);
            main.event_loop().dispatch().unwrap();
        }
    }
    startup.shutdown().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

/// Runs as its own local process via the test above. Never connect to a
/// display when invoked without the explicitly inherited FD and marker.
#[test]
#[ignore = "invoked by parent using an isolated inherited native Wayland socket"]
#[allow(unsafe_code)]
fn libwayland_child_registry_probe() {
    use std::{
        ffi::{CStr, c_char, c_int, c_uint, c_void},
        ptr,
    };
    let trusted = match std::env::var("LAWN_LIBWAYLAND_TRUSTED").as_deref() {
        Ok("0") => false,
        Ok("1") => true,
        _ => panic!("this child must be started by its isolated parent"),
    };
    assert_eq!(std::env::var("WAYLAND_SOCKET").as_deref(), Ok("3"));

    #[repr(C)]
    struct RegistryListener {
        global: unsafe extern "C" fn(*mut c_void, *mut c_void, c_uint, *const c_char, c_uint),
        remove: unsafe extern "C" fn(*mut c_void, *mut c_void, c_uint),
    }
    unsafe extern "C" fn global(
        data: *mut c_void,
        _: *mut c_void,
        _: c_uint,
        name: *const c_char,
        version: c_uint,
    ) {
        // SAFETY: add_listener below gives the address of the live Vec,
        // and libwayland supplies a temporary NUL-terminated interface name.
        let list = unsafe { &mut *data.cast::<Vec<(String, u32)>>() };
        let name = unsafe { CStr::from_ptr(name) };
        if let Ok(name) = name.to_str() {
            list.push((name.to_owned(), version));
        }
    }
    unsafe extern "C" fn remove(_: *mut c_void, _: *mut c_void, _: c_uint) {}
    let listener = RegistryListener { global, remove };
    let mut list: Vec<(String, u32)> = Vec::new();
    // SAFETY: use only stable libwayland-client C ABI. The registry
    // constructor is the generated wl_display_get_registry inline helper's
    // underlying marshal call (opcode 1, new_id NULL placeholder). The
    // stack listener and Vec stay live until the registry is destroyed.
    unsafe {
        let library = libloading::Library::new("libwayland-client.so.0").unwrap();
        let connect = library
            .get::<unsafe extern "C" fn(*const c_char) -> *mut c_void>(b"wl_display_connect\0")
            .unwrap();
        let disconnect = library
            .get::<unsafe extern "C" fn(*mut c_void)>(b"wl_display_disconnect\0")
            .unwrap();
        let roundtrip = library
            .get::<unsafe extern "C" fn(*mut c_void) -> c_int>(b"wl_display_roundtrip\0")
            .unwrap();
        let version = library
            .get::<unsafe extern "C" fn(*mut c_void) -> c_uint>(b"wl_proxy_get_version\0")
            .unwrap();
        let marshal = library
            .get::<unsafe extern "C" fn(
                *mut c_void,
                c_uint,
                *const c_void,
                c_uint,
                c_uint,
                ...
            ) -> *mut c_void>(b"wl_proxy_marshal_flags\0")
            .unwrap();
        let add = library.get::<unsafe extern "C" fn(*mut c_void, *const RegistryListener, *mut c_void) -> c_int>(b"wl_proxy_add_listener\0").unwrap();
        let destroy = library
            .get::<unsafe extern "C" fn(*mut c_void)>(b"wl_proxy_destroy\0")
            .unwrap();
        let registry_interface = library
            .get::<*const c_void>(b"wl_registry_interface\0")
            .unwrap();
        let display = connect(ptr::null());
        assert!(!display.is_null());
        let registry = marshal(
            display,
            1,
            *registry_interface,
            version(display),
            0,
            ptr::null_mut::<c_void>(),
        );
        assert!(!registry.is_null());
        assert_eq!(
            add(
                registry,
                &listener,
                (&mut list as *mut Vec<(String, u32)>).cast()
            ),
            0
        );
        assert!(roundtrip(display) >= 0);
        assert!(roundtrip(display) >= 0);
        destroy(registry);
        disconnect(display);
    }
    assert!(list.contains(&("wl_compositor".into(), 4)));
    assert!(list.contains(&("xdg_wm_base".into(), 6)));
    assert_eq!(
        list.iter()
            .filter(|(name, version)| name == "wl_output" && *version == 4)
            .count(),
        2
    );
    assert!(list.contains(&("zwp_text_input_manager_v3".into(), 1)));
    assert_eq!(
        list.iter().any(|(name, _)| name == "cutefish_shell_v1"),
        trusted
    );
    assert_eq!(
        list.iter()
            .any(|(name, _)| name == "ext_data_control_manager_v1"),
        trusted
    );
    assert!(
        !list
            .iter()
            .any(|(name, _)| name == "zwp_input_method_manager_v2")
    );
}
