// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
use lawn_compositor::{
    compositor::{fence_watch::SurfaceDispatcher, sub_surface::SurfaceHierarchy},
    input::seat::Seat,
    scene::scene::Scene,
    shell::{
        common::{
            applications::RegistryApplications, process_info::ProcessCommand,
            task_manager::TaskManager, wm_task_windows::WmTaskWindows,
        },
        menubar::device_usage::*,
    },
    wm::{
        window::Window,
        window_manager::{WindowInit, WindowManager},
    },
};
use lawn_toolkit::base::{
    application_registry::ApplicationRegistry,
    event_loop::EventLoop,
    geometry::{Rect, Size},
};
use std::{
    cell::{Cell, RefCell},
    fs::{self, File},
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    rc::Rc,
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
};
fn props(properties: &[(&str, &str)]) -> Option<Properties> {
    Some(
        properties
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    )
}
fn add(capture: &PipeWireCapture, id: u32, kind: GlobalKind, properties: &[(&str, &str)]) {
    capture.add_global(id, kind, props(properties));
}
fn link(capture: &PipeWireCapture, id: u32, output: u32, input: u32) {
    add(
        capture,
        id,
        GlobalKind::Link,
        &[
            ("link.output.node", &output.to_string()),
            ("link.input.node", &input.to_string()),
        ],
    );
}
fn run_stream(capture: &PipeWireCapture, id: u32, properties: &[(&str, &str)]) {
    add(capture, id, GlobalKind::Node, properties);
    capture.node_info(id, None, Some(true));
}
fn use_(kind: Kind, pid: u32, app_id: &str, name: &str) -> DeviceUse {
    DeviceUse {
        kind,
        pid,
        app_id: app_id.into(),
        name: name.into(),
    }
}
#[test]
fn graph_uses_only_live_links_and_authenticated_client_pid() {
    let ev = EventLoop::new().unwrap();
    let capture = PipeWireCapture::new(&ev);
    let changes = Rc::new(Cell::new(0));
    let counter = changes.clone();
    let _sub = capture
        .uses_changed
        .connect(move |_| counter.set(counter.get() + 1));
    add(
        &capture,
        1,
        GlobalKind::Client,
        &[
            ("pipewire.sec.pid", "42"),
            ("application.process.id", "999"),
            ("pipewire.access.portal.app_id", "org.example.Recorder"),
            ("application.name", "client"),
        ],
    );
    add(
        &capture,
        2,
        GlobalKind::Client,
        &[
            ("client.api", "pipewire-pulse"),
            ("pipewire.sec.pid", "13"),
            ("application.process.id", "52"),
            ("application.name", "Pulse app"),
        ],
    );
    for (id, class, extra) in [
        (5, "Audio/Source", ("media.role", "")),
        (6, "Audio/Source/Virtual", ("media.role", "")),
        (7, "Audio/Sink", ("media.role", "")),
        (8, "Video/Source", ("device.api", "v4l2")),
        (9, "Video/Source", ("media.role", "Camera")),
        (10, "Video/Source", ("device.api", "libcamera")),
        (11, "Video/Source", ("media.role", "Screen")),
        (12, "Other", ("media.role", "Camera")),
    ] {
        add(
            &capture,
            id,
            GlobalKind::Node,
            &[("media.class", class), extra],
        );
    }
    run_stream(
        &capture,
        20,
        &[
            ("media.class", "Stream/Input/Audio"),
            ("client.id", "1"),
            ("application.name", "recorder"),
        ],
    );
    run_stream(
        &capture,
        21,
        &[("media.class", "Stream/Input/Video"), ("client.id", "1")],
    );
    run_stream(
        &capture,
        22,
        &[("media.class", "Stream/Input/Audio"), ("client.id", "2")],
    );
    run_stream(
        &capture,
        23,
        &[
            ("media.class", "Stream/Input/Audio"),
            ("client.id", "1"),
            ("node.name", "cutefish.internal.test"),
        ],
    );
    run_stream(
        &capture,
        24,
        &[
            ("media.class", "Stream/Input/Audio"),
            ("client.id", "1"),
            ("stream.monitor", "true"),
        ],
    );
    run_stream(
        &capture,
        25,
        &[
            ("media.class", "Stream/Input/Audio"),
            ("client.id", "1"),
            ("node.link-group", ""),
        ],
    );
    add(
        &capture,
        26,
        GlobalKind::Node,
        &[("media.class", "Stream/Input/Audio"), ("client.id", "1")],
    ); // idle
    for (id, (src, dst)) in [
        (5, 20),
        (6, 20),
        (7, 20),
        (8, 21),
        (9, 21),
        (10, 21),
        (11, 21),
        (12, 21),
        (5, 22),
        (5, 23),
        (5, 24),
        (5, 25),
        (5, 26),
        (20, 5),
        (0, 20),
        (5, 0),
        (99, 20),
    ]
    .into_iter()
    .enumerate()
    {
        link(&capture, 100 + id as u32, src, dst);
    }
    add(
        &capture,
        118,
        GlobalKind::Link,
        &[("link.output.node", "5"), ("link.input.node", "4294967296")],
    );
    assert!(capture.uses().is_empty());
    ev.dispatch().unwrap();
    assert_eq!(
        capture.uses(),
        vec![
            use_(Kind::Camera, 42, "org.example.Recorder", "client"),
            use_(Kind::Microphone, 42, "org.example.Recorder", "recorder"),
            use_(Kind::Microphone, 52, "", "Pulse app"),
            use_(Kind::SystemAudio, 42, "org.example.Recorder", "recorder"),
        ]
    );
    assert_eq!(changes.get(), 1);
    capture.node_info(20, None, Some(false));
    capture.remove_global(1);
    ev.dispatch().unwrap();
    assert_eq!(
        capture.uses(),
        vec![
            use_(Kind::Camera, 0, "", ""),
            use_(Kind::Microphone, 52, "", "Pulse app")
        ]
    );
    assert_eq!(changes.get(), 2);
    capture.client_info(
        2,
        props(&[
            ("client.api", "pipewire-pulse"),
            ("application.process.id", "-1"),
        ]),
    );
    capture.remove_global(8);
    capture.remove_global(9);
    capture.remove_global(10);
    ev.dispatch().unwrap();
    assert_eq!(capture.uses(), vec![use_(Kind::Microphone, 0, "", "")]);
    capture.disconnected();
    assert!(capture.uses().is_empty());
    let count = changes.get();
    ev.dispatch().unwrap();
    assert_eq!(changes.get(), count);
}
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "lawn-device-usage-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn process(&self, pid: &str, name: &str, target: &Path) -> PathBuf {
        let path = self.0.join("proc").join(pid);
        fs::create_dir_all(path.join("fd")).unwrap();
        fs::write(path.join("comm"), format!("{name}\nignored second line")).unwrap();
        symlink(target, path.join("fd/3")).unwrap();
        path
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn until(ev: &EventLoop, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(4);
    while !condition() {
        ev.dispatch().unwrap();
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    }
}
#[test]
fn video_inotify_uses_synthetic_directory_and_one_second_settle() {
    let f = Fixture::new();
    let dev = f.0.join("dev");
    fs::create_dir(&dev).unwrap();
    let camera = dev.join("video0");
    File::create(&camera).unwrap();
    let not_camera = dev.join("videoX");
    File::create(&not_camera).unwrap();
    f.process("7", "camera app", &camera);
    f.process("8", "pipewire", &camera);
    f.process("9", "wireplumber", &camera);
    f.process("10", "not a camera", &not_camera);
    f.process("4294967296", "invalid pid", &camera);
    f.process("12a", "invalid pid", &camera);
    let ev = EventLoop::new().unwrap();
    let video = VideoDeviceWatch::new(&ev, dev.clone(), f.0.join("proc"));
    assert_eq!(video.uses(), vec![use_(Kind::Camera, 7, "", "camera app")]);
    // Exact duplicates from PipeWire and /dev are reported once.
    let capture = PipeWireCapture::new(&ev);
    let usage = DeviceUsage::new(Some(capture.clone()), Some(video.clone()), None);
    add(
        &capture,
        1,
        GlobalKind::Client,
        &[
            ("pipewire.sec.pid", "7"),
            ("application.name", "camera app"),
        ],
    );
    add(
        &capture,
        2,
        GlobalKind::Node,
        &[("media.class", "Video/Source"), ("device.api", "v4l2")],
    );
    run_stream(
        &capture,
        3,
        &[("media.class", "Stream/Input/Video"), ("client.id", "1")],
    );
    link(&capture, 4, 2, 3);
    ev.dispatch().unwrap();
    assert_eq!(usage.uses(), vec![use_(Kind::Camera, 7, "", "camera app")]);
    capture.disconnected();
    assert!(usage.camera());
    // Open/close the fixture regular file, never a real /dev node.
    fs::remove_file(f.0.join("proc/7/fd/3")).unwrap();
    let start = Instant::now();
    drop(File::open(&camera).unwrap());
    ev.dispatch().unwrap();
    assert!(usage.camera());
    until(&ev, || !usage.camera());
    assert!(start.elapsed() >= VideoDeviceWatch::SETTLE_DELAY);
    // Hotplug a new synthetic path and a holder while the watcher is live.
    let camera2 = dev.join("video12");
    let start = Instant::now();
    File::create(&camera2).unwrap();
    f.process("21", "new camera", &camera2);
    ev.dispatch().unwrap();
    assert!(usage.uses().is_empty());
    until(&ev, || usage.camera());
    assert!(start.elapsed() >= VideoDeviceWatch::SETTLE_DELAY);
    assert_eq!(usage.uses(), vec![use_(Kind::Camera, 21, "", "new camera")]);
    fs::remove_file(&camera2).unwrap();
    until(&ev, || !usage.camera());
}
#[test]
fn application_grouping_resolves_actual_task_manager_and_reacts_to_window_entry() {
    let f = Fixture::new();
    fs::write(
        f.0.join("org.example.Editor.desktop"),
        "[Desktop Entry]\nType=Application\nName=Editor\nExec=editor\nIcon=editor-icon\n",
    )
    .unwrap();
    let ev = EventLoop::new().unwrap();
    let scene = Scene::default();
    let d = SurfaceDispatcher::with_surface_container(ev.clone(), scene.root());
    let wm = WindowManager::new(d.clone(), ev.clone(), Some(Seat::new()));
    d.mutate(|t| wm.set_output_bounds(t, Rect::new(0, 0, 800, 600)))
        .unwrap();
    let registry = ApplicationRegistry::create(&ev, vec![f.0.clone()], vec![]);
    let apps = RegistryApplications::with_registry(&ev, registry, vec![]);
    let windows = d.mutate(|t| WmTaskWindows::new(t, wm.clone())).unwrap();
    let tasks = TaskManager::new(
        windows,
        apps,
        Some(Rc::new(|_| ProcessCommand::default())),
        Some(Rc::new(|pid| if pid == 22 { 21 } else { 0 })),
    );
    until(&ev, || tasks.is_ready());
    let usage = DeviceUsage::new(None, None, Some(tasks.clone()));
    let events = Rc::new(RefCell::new(Vec::new()));
    let u = events.clone();
    let _uses = usage
        .uses_changed
        .connect(move |_| u.borrow_mut().push("uses"));
    let a = events.clone();
    let _apps = usage
        .applications_changed
        .connect(move |_| a.borrow_mut().push("applications"));
    let new_uses = vec![
        use_(Kind::SystemAudio, 22, "", "child"),
        use_(Kind::Microphone, 17, "org.example.Editor", "app"),
        use_(Kind::Camera, 22, "", "child"),
        use_(Kind::Camera, 30, "", "other"),
    ];
    usage.set_uses_for_testing(new_uses.clone());
    assert_eq!(events.borrow().as_slice(), &["uses", "applications"]);
    assert_eq!(
        usage.applications(),
        vec![
            Application {
                name: "child".into(),
                camera: true,
                system_audio: true,
                ..Default::default()
            },
            Application {
                name: "other".into(),
                camera: true,
                ..Default::default()
            },
            Application {
                name: "Editor".into(),
                icon: "editor-icon".into(),
                microphone: true,
                ..Default::default()
            },
        ]
    );
    let open = |t: &mut SurfaceHierarchy| -> Rc<Window> {
        let surface = t.create_surface();
        wm.create_window(
            t,
            Some(surface),
            WindowInit {
                requested_size: Size::new(100, 100),
                application_id: "org.example.Editor".into(),
                title: "Editor".into(),
                process_id: 21,
                ..Default::default()
            },
        )
        .unwrap()
    };
    let _window = d.mutate(open).unwrap();
    until(&ev, || usage.applications().len() == 2);
    assert_eq!(
        usage.applications(),
        vec![
            Application {
                name: "Editor".into(),
                icon: "editor-icon".into(),
                camera: true,
                microphone: true,
                system_audio: true
            },
            Application {
                name: "other".into(),
                camera: true,
                ..Default::default()
            },
        ]
    );
    assert!(usage.camera() && usage.microphone() && usage.system_audio());
    assert_eq!(
        events.borrow().as_slice(),
        &["uses", "applications", "applications"]
    );
    usage.set_uses_for_testing(new_uses);
    assert_eq!(events.borrow().len(), 3);
}
