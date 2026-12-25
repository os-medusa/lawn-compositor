// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    compositor::{fence_watch::SurfaceDispatcher, sub_surface::SurfaceHierarchy},
    core::main_loop::MainLoop,
    input::seat::Seat,
    scene::scene::Scene,
    shell::{
        common::{
            app_launcher::ApplicationLauncher, applications::RegistryApplications,
            file_thread::wait_for_file_thread, process_info::ProcessCommand,
            task_manager::TaskManager, wm_task_windows::WmTaskWindows,
        },
        dock::{
            dock_model::{DockModel, LAUNCHPAD_ID},
            pinned_applications,
        },
    },
    wm::{
        window::Window,
        window_manager::{WindowInit, WindowManager},
    },
};
use lawn_toolkit::{
    base::{
        application_registry::ApplicationRegistry,
        geometry::{Rect, Size},
    },
    ui::theme::Theme,
};
use std::{
    fs,
    path::PathBuf,
    rc::Rc,
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
};
struct Fixture {
    main: MainLoop,
    dispatcher: SurfaceDispatcher,
    manager: Rc<WindowManager>,
    _scene: Scene,
    path: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "lawn-dock-model-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(path.join("applications")).unwrap();
        fs::create_dir_all(path.join("bundles")).unwrap();
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        let dispatcher =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let manager = WindowManager::new(
            dispatcher.clone(),
            main.event_loop().clone(),
            Some(Seat::new()),
        );
        dispatcher
            .mutate(|t| manager.set_output_bounds(t, Rect::new(0, 0, 1000, 800)))
            .unwrap();
        let f = Self {
            main,
            dispatcher,
            manager,
            _scene: scene,
            path,
        };
        f.add("terminal", "Terminal");
        f.add("files", "Files");
        f.add("editor", "Editor");
        f
    }
    fn add(&self, id: &str, name: &str) {
        fs::write(
            self.path.join("applications").join(format!("{id}.desktop")),
            format!("[Desktop Entry]\nType=Application\nName={name}\nExec={id}\nIcon={id}-icon\n"),
        )
        .unwrap();
    }
    fn bundle(&self) -> PathBuf {
        self.path.join("bundles/Editor.app")
    }
    fn create_bundle(&self) {
        let p = self.bundle().join("Contents");
        fs::create_dir_all(&p).unwrap();
        fs::write(p.join("Info.plist"),"<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>CFBundleName</key><string>Editor</string><key>CFBundleIdentifier</key><string>org.example.Bundle</string></dict></plist>").unwrap();
    }
    fn start(&self, pins: Option<&str>) -> Rc<DockModel> {
        let pins_path = self.path.join("shell.conf");
        if let Some(pins) = pins {
            fs::write(&pins_path, format!("[Dock]\nPinned={pins}\n")).unwrap();
        }
        let registry = ApplicationRegistry::create(
            self.main.event_loop(),
            vec![self.path.join("applications")],
            vec![self.path.join("bundles")],
        );
        let apps = RegistryApplications::with_registry(self.main.event_loop(), registry, vec![]);
        let windows = self
            .dispatcher
            .mutate(|t| WmTaskWindows::new(t, self.manager.clone()))
            .unwrap();
        let tasks = TaskManager::new(
            windows,
            apps,
            Some(Rc::new(|_| ProcessCommand::default())),
            Some(Rc::new(|_| 0)),
        );
        let launcher = Rc::new(ApplicationLauncher::new(self.main.event_loop(), None));
        let model = DockModel::new(
            self.main.event_loop(),
            tasks,
            launcher,
            pins_path,
            Theme::light(),
        );
        self.until(|| model.is_loaded());
        model
    }
    fn until(&self, condition: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(6);
        while !condition() {
            self.main.event_loop().dispatch().unwrap();
            assert!(Instant::now() < end, "condition timeout");
            thread::sleep(Duration::from_millis(2));
        }
    }
    fn open(&self, t: &mut SurfaceHierarchy, app: &str, title: &str) -> Rc<Window> {
        let s = t.create_surface();
        self.manager
            .create_window(
                t,
                Some(s),
                WindowInit {
                    requested_size: Size::new(200, 100),
                    application_id: app.into(),
                    title: title.into(),
                    ..Default::default()
                },
            )
            .unwrap()
    }
    fn pins(&self) -> Option<Vec<String>> {
        wait_for_file_thread();
        pinned_applications::load(&self.path.join("shell.conf"))
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        wait_for_file_thread();
        let _ = fs::remove_dir_all(&self.path);
    }
}
fn ids(m: &DockModel) -> Vec<String> {
    m.items().into_iter().map(|i| i.id).collect()
}
#[test]
fn source_loads_pins_discards_missing_non_bundle_and_keeps_default_unsaved() {
    let f = Fixture::new();
    let m = f.start(Some("terminal, gone, files"));
    assert_eq!(ids(&m), [LAUNCHPAD_ID, "terminal", "files"]);
    assert!(m.at(0).unwrap().fixed);
    assert_eq!(m.at(1).unwrap().icon_name, "terminal-icon");
    assert_eq!(m.pinned_count(), 3);
    assert_eq!(f.pins().unwrap(), ["terminal", "files"]);
    drop(m);
    drop(f);
    let g = Fixture::new();
    g.add("cutefish-terminal", "Terminal");
    let n = g.start(None);
    assert_eq!(ids(&n), [LAUNCHPAD_ID, "cutefish-terminal"]);
    assert_eq!(g.pins(), None);
}
#[test]
fn source_windowless_bundle_retained_missing_and_reappears() {
    let f = Fixture::new();
    let bundle = f.bundle();
    let b = bundle.to_str().unwrap();
    let m = f.start(Some(&format!("{b}, files")));
    assert_eq!(ids(&m), [LAUNCHPAD_ID, b, "files"]);
    assert!(m.at(1).unwrap().missing);
    assert_eq!(m.at(1).unwrap().visible_name, "Editor");
    assert_eq!(f.pins().unwrap(), [b, "files"]);
    f.create_bundle();
    f.until(|| !m.at(1).unwrap().missing);
    assert!(!m.at(1).unwrap().uninstalled);
    fs::remove_dir_all(&bundle).unwrap();
    f.until(|| m.at(1).unwrap().missing);
    assert!(m.at(1).unwrap().is_pinned);
    assert_eq!(f.pins().unwrap(), [b, "files"]);
}
#[test]
fn source_pins_moves_drops_and_follows_real_windows() {
    let f = Fixture::new();
    let m = f.start(Some("files"));
    f.dispatcher
        .mutate(|t| {
            let terminal = f.open(t, "terminal", "Terminal");
            let editor = f.open(t, "editor", "Editor");
            assert_eq!(ids(&m), [LAUNCHPAD_ID, "files", "terminal", "editor"]);
            m.pin("editor");
            assert_eq!(ids(&m), [LAUNCHPAD_ID, "files", "editor", "terminal"]);
            assert_eq!(f.pins().unwrap(), ["files", "editor"]);
            m.move_row(2, 1, false);
            assert_eq!(ids(&m), [LAUNCHPAD_ID, "editor", "files", "terminal"]);
            m.move_row(1, 0, false);
            m.move_row(1, 3, true);
            assert_eq!(ids(&m), [LAUNCHPAD_ID, "editor", "files", "terminal"]);
            assert!(m.drop_application("terminal", 1, true));
            assert_eq!(ids(&m), [LAUNCHPAD_ID, "terminal", "editor", "files"]);
            assert_eq!(f.pins().unwrap(), ["terminal", "editor", "files"]);
            m.un_pin("terminal");
            assert_eq!(ids(&m), [LAUNCHPAD_ID, "editor", "files", "terminal"]);
            assert!(
                m.insert(
                    f.path
                        .join("applications/terminal.desktop")
                        .to_str()
                        .unwrap(),
                    1,
                    -1
                )
            );
            assert_eq!(ids(&m), [LAUNCHPAD_ID, "terminal", "editor", "files"]);
            f.manager.activation().activate(t, Some(&editor));
            assert!(m.at(2).unwrap().is_active);
            f.manager.destroy_window(t, &terminal);
            assert!(!m.at(1).unwrap().running);
            let unknown = f.open(t, "test.NoThemedIcon", "Tool");
            let row = m.index_of("test.NoThemedIcon");
            assert_eq!(m.at(row).unwrap().icon_name, "application-x-executable");
            unknown.set_icon_file(t, "/run/icon.png");
            assert_eq!(m.at(row).unwrap().icon_name, "/run/icon.png");
            unknown.set_icon_file(t, "");
            assert_eq!(m.at(row).unwrap().icon_name, "application-x-executable");
            f.manager.destroy_window(t, &unknown);
            assert_eq!(m.index_of("test.NoThemedIcon"), -1);
        })
        .unwrap();
}

#[test]
fn source_click_cycles_real_windows_unhides_and_quits_deduplicated() {
    use std::cell::RefCell;
    let f = Fixture::new();
    let m = f.start(Some("files"));
    let quits = Rc::new(RefCell::new(vec![]));
    f.manager.set_application_quit(Some(Rc::new({
        let quits = quits.clone();
        move |w| {
            quits.borrow_mut().push(w.id());
            true
        }
    })));
    f.dispatcher
        .mutate(|t| {
            let first = f.open(t, "files", "Home");
            let second = f.open(t, "files", "Documents");
            f.manager.activation().activate(t, Some(&second));
            assert!(m.at(1).unwrap().is_active);
            m.clicked(t, "files");
            assert_eq!(
                f.manager.activation().active_window().unwrap().id(),
                first.id()
            );
            m.clicked(t, "files");
            assert_eq!(
                f.manager.activation().active_window().unwrap().id(),
                second.id()
            );
            first.set_hidden(t, true);
            m.clicked(t, "files");
            assert!(!first.is_hidden());
            m.activate_window(t, first.id());
            assert_eq!(
                f.manager.activation().active_window().unwrap().id(),
                first.id()
            );
            m.raise_window(t, "files");
            assert_eq!(
                f.manager.activation().active_window().unwrap().id(),
                first.id()
            );
            assert_eq!(
                m.windows("files")
                    .iter()
                    .map(|w| w.title.as_str())
                    .collect::<Vec<_>>(),
                ["Home", "Documents"]
            );
            m.quit(t, "files");
            assert_eq!(quits.borrow().len(), 1);
        })
        .unwrap();
}
#[test]
fn source_launchpad_launch_notification_and_mime_policy() {
    use std::cell::{Cell, RefCell};
    let f = Fixture::new();
    fs::write(f.path.join("applications/launch.desktop"),"[Desktop Entry]\nType=Application\nName=Launch\nExec=/bin/true\nStartupNotify=true\nMimeType=image/*;text/plain;inode/directory;\n").unwrap();
    fs::write(
        f.path.join("applications/capture.desktop"),
        "[Desktop Entry]\nType=Application\nName=Capture\nExec=/bin/true\nStartupNotify=false\n",
    )
    .unwrap();
    let m = f.start(Some("launch, capture, files"));
    let hidden = Rc::new(Cell::new(false));
    let toggled = Rc::new(Cell::new(false));
    let launched = Rc::new(RefCell::new(vec![]));
    m.set_hide_launchpad({
        let c = hidden.clone();
        move || c.set(true)
    });
    m.set_toggle_launchpad({
        let c = toggled.clone();
        move || c.set(true)
    });
    m.set_launched({
        let c = launched.clone();
        move |id| c.borrow_mut().push(id.to_owned())
    });
    f.dispatcher
        .mutate(|t| {
            m.clicked(t, "launch");
            assert!(hidden.get());
            assert_eq!(*launched.borrow(), ["launch"]);
            m.clicked(t, LAUNCHPAD_ID);
            assert!(toggled.get());
            m.clicked(t, "capture");
            assert_eq!(*launched.borrow(), ["launch"]);
            assert!(m.opens_files("launch", &["image/png".into(), "inode/directory".into()]));
            assert!(m.opens_files("launch", &["text/x-csrc".into()]));
            assert!(!m.opens_files("launch", &["image/png".into(), "audio/mpeg".into()]));
            assert!(!m.opens_files("files", &["image/png".into()]));
            assert!(!m.opens_files(LAUNCHPAD_ID, &["image/png".into()]));
            assert!(m.open_files("launch", &["/tmp/isolated-test-file".into()])); // benign /bin/true, no file operation
            let unknown = f.open(t, "test.NoDesktopEntry", "Unknown");
            assert!(!m.open_new_instance("test.NoDesktopEntry"));
            f.manager.destroy_window(t, &unknown);
        })
        .unwrap();
}
#[test]
fn source_minimized_area_real_task_events_fallback_and_restore() {
    use lawn_compositor::shell::dock::{
        dock_settings::DockSettings, minimized_windows::MinimizedWindows,
    };
    use lawn_toolkit::ui::bitmap::{Bitmap, Format};
    use std::cell::RefCell;
    let f = Fixture::new();
    let dock = f.start(Some("editor"));
    let settings = DockSettings::new(f.path.join("shell.conf")).unwrap();
    f.until(|| settings.is_ready());
    let windows = f
        .dispatcher
        .mutate(|t| WmTaskWindows::new(t, f.manager.clone()))
        .unwrap();
    let minimized = MinimizedWindows::new(f.main.event_loop(), windows, dock, settings.clone());
    let w = f
        .dispatcher
        .mutate(|t| {
            let w = f.open(t, "editor", "Notes");
            w.set_bounds(t, Rect::new(0, 0, 400, 200));
            w.minimize(t);
            w
        })
        .unwrap();
    assert_eq!(minimized.count(), 1);
    assert_eq!(minimized.title(0), "Notes");
    assert_eq!(minimized.icon_name(0), "editor-icon");
    assert_eq!(minimized.aspect(0), 2.);
    f.dispatcher
        .mutate(|t| w.set_minimized_snapshot(t, Bitmap::new(40, 20, Format::Argb32Premultiplied)))
        .unwrap();
    assert!(minimized.thumbnail(0).is_some());
    f.until(|| minimized.entries()[0].landed);
    let restored = Rc::new(RefCell::new(vec![]));
    minimized.set_on_restore({
        let restored = restored.clone();
        move |id| restored.borrow_mut().push(id)
    });
    f.dispatcher
        .mutate(|t| minimized.restore(t, w.id()))
        .unwrap();
    assert_eq!(*restored.borrow(), [w.id()]);
    assert_eq!(minimized.count(), 0);
    f.dispatcher.mutate(|t| w.minimize(t)).unwrap();
    assert_eq!(minimized.count(), 1);
    f.until(|| minimized.entries()[0].landed);
    settings.set_minimized_area(false);
    assert_eq!(minimized.count(), 0);
    settings.set_minimized_area(true);
    assert_eq!(minimized.count(), 1);
    assert!(minimized.entries()[0].landed);
    assert!(!minimized.entries()[0].flown_in);
    f.dispatcher.mutate(|t| w.set_hidden(t, true)).unwrap();
    assert_eq!(minimized.count(), 0);
    f.dispatcher.mutate(|t| w.set_hidden(t, false)).unwrap();
    assert!(minimized.entries()[0].landed);
}

#[test]
fn source_dock_aggregate_shares_settings_and_models_in_no_bus_mode() {
    use lawn_compositor::shell::dock::{dock::Dock, trash_monitor::TrashMonitor};
    use std::cell::Cell;
    let f = Fixture::new();
    let pins = f.path.join("shell.conf");
    fs::write(&pins, "[Dock]\nPinned=files\nIconSize=72\n").unwrap();
    let registry = ApplicationRegistry::create(
        f.main.event_loop(),
        vec![f.path.join("applications")],
        vec![f.path.join("bundles")],
    );
    let apps = RegistryApplications::with_registry(f.main.event_loop(), registry, vec![]);
    let windows = f
        .dispatcher
        .mutate(|t| WmTaskWindows::new(t, f.manager.clone()))
        .unwrap();
    let tasks = TaskManager::new(
        windows,
        apps,
        Some(Rc::new(|_| ProcessCommand::default())),
        Some(Rc::new(|_| 0)),
    );
    let launcher = Rc::new(ApplicationLauncher::new(f.main.event_loop(), None));
    let mount = f.path.join("mountinfo");
    fs::write(&mount, "").unwrap();
    let trash = TrashMonitor::new(f.main.event_loop(), mount, f.path.join("Trash"));
    let dock = Dock::new(
        f.main.event_loop(),
        tasks,
        launcher,
        pins,
        Theme::light(),
        Some(trash),
    )
    .unwrap();
    f.until(|| dock.applications().is_loaded() && dock.settings().is_ready());
    assert_eq!(dock.settings().icon_size(), 72);
    assert_eq!(ids(dock.applications()), [LAUNCHPAD_ID, "files"]);
    assert!(dock.trash().is_empty());
    assert!(!dock.register_service());
    let w = f
        .dispatcher
        .mutate(|t| {
            let w = f.open(t, "editor", "Notes");
            w.minimize(t);
            w
        })
        .unwrap();
    assert!(dock.minimized_windows().contains(w.id()));
    dock.settings().set_minimized_area(false);
    assert_eq!(dock.minimized_windows().count(), 0);
    let changes = Rc::new(Cell::new(0));
    let _c = dock.primary_geometry_changed.connect({
        let c = changes.clone();
        move |_| c.set(c.get() + 1)
    });
    assert_eq!(dock.primary_geometry(), Rect::default());
    dock.set_primary_geometry(Some(Rc::new(|| Rect::new(40, 50, 60, 70))));
    dock.notify_primary_geometry_changed();
    assert_eq!(changes.get(), 1);
    assert_eq!(dock.primary_geometry(), Rect::new(40, 50, 60, 70));
    drop(dock);
}
#[test]
fn source_dock_window_rebuilds_actual_models_and_retires_after_frame() {
    use lawn_compositor::shell::{
        common::application_badges::{ApplicationBadges, BadgeInteger},
        dock::{
            dock::Dock,
            dock_window_layout::DockOutput,
            dock_window_rows::{DockWindowRows, IconKey},
            trash_monitor::TrashMonitor,
        },
    };
    use lawn_toolkit::ui::frame_client::FrameClients;
    let f = Fixture::new();
    let pins = f.path.join("shell.conf");
    fs::write(&pins, "[Dock]\nPinned=terminal, files\n").unwrap();
    let registry = ApplicationRegistry::create(
        f.main.event_loop(),
        vec![f.path.join("applications")],
        vec![],
    );
    let apps = RegistryApplications::with_registry(f.main.event_loop(), registry, vec![]);
    let windows = f
        .dispatcher
        .mutate(|t| WmTaskWindows::new(t, f.manager.clone()))
        .unwrap();
    let tasks = TaskManager::new(
        windows,
        apps,
        Some(Rc::new(|_| ProcessCommand::default())),
        Some(Rc::new(|_| 0)),
    );
    let launcher = Rc::new(ApplicationLauncher::new(f.main.event_loop(), None));
    let mount = f.path.join("mountinfo");
    fs::write(&mount, "").unwrap();
    let trash = TrashMonitor::new(f.main.event_loop(), mount, f.path.join("Trash"));
    let dock = Dock::new(
        f.main.event_loop(),
        tasks,
        launcher,
        pins,
        Theme::light(),
        Some(trash),
    )
    .unwrap();
    f.until(|| dock.settings().is_ready() && dock.applications().is_loaded());
    let theme = Theme::light();
    let frames = FrameClients::default();
    let badges = Rc::new(ApplicationBadges::default());
    badges.update(
        ":1.1",
        "application://terminal.desktop",
        Some(BadgeInteger::I64(7)),
        Some(true),
    );
    let mut rows = DockWindowRows::new(dock.clone(), badges.clone(), &frames);
    let output = DockOutput {
        bounds: Rect::new(0, 0, 1440, 960),
        work_area: Rect::new(0, 30, 1440, 930),
        scale: 1.,
    };
    assert!(rows.resize(Some(output), &theme, false));
    assert_eq!(rows.geometry.panel.width(), 320);
    assert_eq!(rows.geometry.panel.height(), 86);
    assert_eq!(rows.geometry.window, Rect::new(5, 866, 1430, 94));
    assert!(!rows.application_icon(LAUNCHPAD_ID).unwrap().draggable);
    assert_eq!(rows.application_icon("terminal").unwrap().count, 7);
    assert!(
        rows.application_icon("terminal")
            .unwrap()
            .geometry
            .is_some()
    );
    assert_eq!(rows.trash_icon().icon_name, "user-trash-empty");
    let editor = f
        .dispatcher
        .mutate(|t| f.open(t, "editor", "Draft"))
        .unwrap();
    rows.rebuild();
    rows.resize(Some(output), &theme, true);
    frames.tick(1_000_000_000);
    frames.tick(2_000_000_000);
    rows.layout_items(&theme);
    let previous = rows.application_icon("editor").unwrap().geometry.unwrap();
    assert!(rows.application_icon("editor").unwrap().running);
    f.dispatcher
        .mutate(|t| f.manager.destroy_window(t, &editor))
        .unwrap();
    rows.rebuild();
    rows.resize(Some(output), &theme, true);
    let leaving = rows.application_icon("editor").unwrap();
    assert!(!leaving.enabled);
    assert!(leaving.leaving);
    assert_eq!(leaving.geometry.unwrap().slot, previous.slot);
    frames.tick(2_100_000_000);
    frames.tick(3_000_000_000);
    rows.layout_items(&theme);
    assert!(rows.application_icon("editor").is_none());
    assert!(
        rows.take_retired()
            .contains(&IconKey::Application("editor".into()))
    );
    assert_eq!(rows.geometry.panel.width(), 320);
    dock.settings().set_magnified_icon_size(96);
    rows.resize(Some(output), &theme, false);
    assert_eq!(rows.geometry.edge_reach, 94);
    let focus = rows
        .application_icon("terminal")
        .unwrap()
        .geometry
        .unwrap()
        .rest_icon
        .center()
        .x;
    rows.magnifier.track(focus);
    let mut now = 4000.;
    while rows.magnifier.is_moving() && now < 5000. {
        now += lawn_compositor::shell::dock::dock_magnification::FRAME_INTERVAL_MS;
        rows.magnifier.advance(now);
    }
    rows.layout_items(&theme);
    assert!(rows.geometry.drawn_panel.width() > rows.geometry.panel.width());
    assert_eq!(
        rows.application_icon("terminal")
            .unwrap()
            .geometry
            .unwrap()
            .raster_size,
        96
    );
    assert!(rows.geometry.glass.is_some());
}
#[test]
fn source_controller_wires_models_settings_and_native_frame_clients() {
    use lawn_compositor::shell::{
        common::application_badges::{ApplicationBadges, BadgeInteger},
        dock::{
            dock::Dock, dock_window_controller::DockWindowController,
            dock_window_layout::DockOutput, trash_monitor::TrashMonitor,
        },
    };
    use lawn_toolkit::{base::geometry::PointF, ui::frame_client::FrameClients};
    let f = Fixture::new();
    let pins = f.path.join("shell.conf");
    fs::write(&pins, "[Dock]\nPinned=terminal, files\n").unwrap();
    let registry = ApplicationRegistry::create(
        f.main.event_loop(),
        vec![f.path.join("applications")],
        vec![],
    );
    let apps = RegistryApplications::with_registry(f.main.event_loop(), registry, vec![]);
    let windows = f
        .dispatcher
        .mutate(|t| WmTaskWindows::new(t, f.manager.clone()))
        .unwrap();
    let tasks = TaskManager::new(
        windows,
        apps,
        Some(Rc::new(|_| ProcessCommand::default())),
        Some(Rc::new(|_| 0)),
    );
    let launcher = Rc::new(ApplicationLauncher::new(f.main.event_loop(), None));
    let mount = f.path.join("mountinfo");
    fs::write(&mount, "").unwrap();
    let dock = Dock::new(
        f.main.event_loop(),
        tasks,
        launcher,
        pins,
        Theme::light(),
        Some(TrashMonitor::new(
            f.main.event_loop(),
            mount,
            f.path.join("Trash"),
        )),
    )
    .unwrap();
    let frames = FrameClients::default();
    let badges = Rc::new(ApplicationBadges::default());
    let controller =
        DockWindowController::new(dock.clone(), badges.clone(), &frames, Theme::light());
    controller.set_output(Some(DockOutput {
        bounds: Rect::new(0, 0, 1440, 960),
        work_area: Rect::new(0, 30, 1440, 930),
        scale: 1.,
    }));
    f.until(|| {
        dock.settings().is_ready()
            && dock.applications().is_loaded()
            && !controller.geometry().window.is_empty()
    });
    assert_eq!(controller.geometry().panel.width(), 320);
    assert_eq!(dock.primary_geometry(), controller.geometry().primary);
    badges.update(
        ":1.2",
        "application://terminal.desktop",
        Some(BadgeInteger::I64(7)),
        Some(true),
    );
    assert_eq!(controller.application_icon("terminal").unwrap().count, 7);
    let editor = f
        .dispatcher
        .mutate(|t| f.open(t, "editor", "Draft"))
        .unwrap();
    assert!(controller.application_icon("editor").is_some());
    frames.tick(1_000_000_000);
    frames.tick(2_000_000_000);
    assert!(controller.geometry().panel.width() > 320);
    f.dispatcher
        .mutate(|t| f.manager.destroy_window(t, &editor))
        .unwrap();
    assert!(controller.application_icon("editor").unwrap().leaving);
    frames.tick(2_100_000_000);
    frames.tick(3_000_000_000);
    assert!(controller.application_icon("editor").is_none());
    assert_eq!(controller.geometry().panel.width(), 320);
    dock.settings().set_magnified_icon_size(96);
    let idle = controller.geometry();
    let center = controller
        .application_icon("terminal")
        .unwrap()
        .geometry
        .unwrap()
        .rest_icon
        .center();
    controller.pointer_moved(PointF::new(center.x, center.y), false);
    frames.tick(4_000_000_000);
    for i in 1..30 {
        frames.tick(4_000_000_000 + i * 16_666_667);
    }
    let grown = controller.geometry();
    assert_eq!(grown.primary, idle.primary);
    assert!(grown.drawn_panel.width() > idle.panel.width());
    controller.pointer_moved(PointF::new(center.x, center.y), true);
    for i in 30..60 {
        frames.tick(4_000_000_000 + i * 16_666_667);
    }
    assert_eq!(
        controller.geometry().drawn_panel,
        controller.geometry().panel
    );
    drop(controller);
    assert_eq!(dock.primary_geometry(), Rect::default());
}
