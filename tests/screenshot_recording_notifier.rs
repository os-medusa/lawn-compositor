// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source ScreenRecording and CaptureNotifier; all subprocesses are inert
// temp fixtures, all D-Bus peers synthetic and all images generated here.
use lawn_compositor::shell::screenshot::{
    capture_notifier::{
        CaptureNotifier, FILE_MANAGER_PATH, FILE_MANAGER_SERVICE, ImageData, PATH, SERVICE,
    },
    capture_settings::Values,
    screen_capture::Target as Selection,
    screen_recording::{FINISH_TIMEOUT, ScreenRecording, Target},
};
use lawn_toolkit::{
    base::{
        dbus::Connection, dbus_types::VariantMap, event_loop::EventLoop, file::TemporaryDirectory,
        geometry::Rect, url,
    },
    ui::bitmap::{Bitmap, Format},
};
use std::{
    cell::{Cell, RefCell},
    fs,
    io::{self, Read, Write},
    os::{
        fd::OwnedFd,
        unix::{fs::PermissionsExt, net::UnixStream},
    },
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};
use zbus::{
    Guid,
    connection::{Builder, socket::Channel},
};

#[track_caller]
fn until(ev: &EventLoop, mut condition: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(8);
    while !condition() {
        ev.dispatch().unwrap();
        std::thread::sleep(Duration::from_millis(1));
        assert!(Instant::now() < end, "fixture timeout");
    }
}
fn settle(ev: &EventLoop) {
    let end = Instant::now() + Duration::from_millis(60);
    while Instant::now() < end {
        ev.dispatch().unwrap();
        std::thread::sleep(Duration::from_millis(1));
    }
}
fn script(folder: &Path, name: &str, code: &str) -> PathBuf {
    let path = folder.join(name);
    fs::write(&path, format!("#!/bin/sh\n{code}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    path
}
#[test]
fn source_recording_exact_argv_window_region_cursor_microphone_and_format() {
    let target = Target {
        output: "DP-2".into(),
        region: Rect::new(-21, 9, 800, 525),
        ..Default::default()
    };
    assert_eq!(
        ScreenRecording::arguments(&target, "/fixtures/video name.mp4"),
        [
            "--output",
            "DP-2",
            "--region",
            "-21,9,800,525",
            "--cursor",
            "/fixtures/video name.mp4"
        ]
    );
    let selection = Selection {
        outputs: vec!["DP-2".into(), "HDMI-A-1".into()],
        region: target.region,
        window: Some(43),
        ..Default::default()
    };
    let settings = Values {
        record_pointer: false,
        microphone: "synthetic node".into(),
        ..Default::default()
    };
    let target = Target::from_selection(&selection, &settings);
    assert_eq!(
        ScreenRecording::arguments(&target, "test.mp4"),
        [
            "--window",
            "cutefish-43",
            "--microphone",
            "synthetic node",
            "test.mp4"
        ]
    );
    assert_eq!(
        ScreenRecording::arguments(
            &Target {
                cursor: false,
                ..Default::default()
            },
            "x.mp4"
        ),
        ["--output", "", "x.mp4"]
    );
    assert_eq!(FINISH_TIMEOUT, Duration::from_secs(30));
}

#[test]
fn source_recorder_owned_fd_handshake_stop_eof_pid_hooks_and_stderr_last_line() {
    let dir = TemporaryDirectory::new().unwrap();
    let program = script(
        dir.path(),
        "inert-recorder",
        r#"
[ "$WAYLAND_SOCKET" = 3 ] || exit 20
[ -z "${WAYLAND_DISPLAY+x}" ] || exit 21
[ "$FIXTURE_MARKER" = only ] || exit 22
printf 'sta'
printf 'hello\n' >&3
IFS= read -r handshake <&3 || exit 23
[ "$handshake" = go ] || exit 24
printf 'rted\nstarted\n'
IFS= read -r command || exit 25
[ "$command" = stop ] || exit 26
if IFS= read -r more; then exit 27; fi
for last; do :; done
printf 'inert result' > "$last"
printf 'diagnostic line\nlast message \n' >&2
exit 0
"#,
    );
    let path = dir.path().join("test file.mp4");
    let (mut peer, child) = UnixStream::pair().unwrap();
    peer.set_nonblocking(true).unwrap();
    let owned: OwnedFd = child.into();
    let child = Rc::new(RefCell::new(Some(owned)));
    let recorder = ScreenRecording::new(
        &EventLoop::new().unwrap(),
        program.clone().into_os_string(),
        vec![],
        None,
    );
    drop(recorder); // constructor alone cannot start a process
    let ev = EventLoop::new().unwrap();
    let recorder = ScreenRecording::new(
        &ev,
        program.into_os_string(),
        vec![
            ("WAYLAND_DISPLAY".into(), "forbidden-fixture".into()),
            ("WAYLAND_SOCKET".into(), "81".into()),
            ("FIXTURE_MARKER".into(), "only".into()),
        ],
        Some(Rc::new(move || {
            child
                .borrow_mut()
                .take()
                .ok_or(io::ErrorKind::NotConnected.into())
        })),
    );
    let events = Rc::new(RefCell::new(Vec::<String>::new()));
    let pid = Rc::new(Cell::new(0));
    let dest = events.clone();
    let p = pid.clone();
    recorder.set_on_started(Some(Rc::new(move |id| {
        assert!(id > 0);
        p.set(id);
        dest.borrow_mut().push("pid started".into());
    })));
    let dest = events.clone();
    let p = pid.clone();
    recorder.set_on_stopped(Some(Rc::new(move |id| {
        assert_eq!(id, p.get());
        dest.borrow_mut().push("pid stopped".into());
    })));
    let weak = Rc::downgrade(&recorder);
    let dest = events.clone();
    let _changed = recorder.recording_changed.connect(move |_| {
        let recording = weak.upgrade().unwrap().has_started_recording();
        dest.borrow_mut()
            .push(if recording { "started" } else { "stopped" }.into());
    });
    let result = Rc::new(RefCell::new(None));
    let dest = result.clone();
    let e = events.clone();
    let _finished = recorder.finished.connect(move |r| {
        dest.replace(Some(r));
        e.borrow_mut().push("finished".into());
    });
    assert!(recorder.start(&Target::default(), path.to_str().unwrap()));
    assert!(recorder.is_running());
    assert!(!recorder.start(&Target::default(), "other.mp4"));
    assert_eq!(recorder.path(), path.to_str().unwrap());
    let mut message = Vec::new();
    until(&ev, || {
        let mut buffer = [0; 16];
        match peer.read(&mut buffer) {
            Ok(n) => message.extend_from_slice(&buffer[..n]),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            Err(e) => panic!("{e}"),
        }
        message.ends_with(b"hello\n")
    });
    settle(&ev);
    assert!(!recorder.has_started_recording());
    assert_eq!(events.borrow().as_slice(), ["pid started"]);
    peer.write_all(b"go\n").unwrap();
    until(&ev, || recorder.has_started_recording());
    assert_eq!(events.borrow().as_slice(), ["pid started", "started"]);
    recorder.stop();
    assert!(recorder.is_stopping());
    recorder.stop(); // source ignores duplicate stop; fixture would reject two lines.
    until(&ev, || result.borrow().is_some());
    assert_eq!(result.take().unwrap(), (true, "last message".into()));
    assert!(!recorder.is_running() && !recorder.has_started_recording() && !recorder.is_stopping());
    assert_eq!(
        events.borrow().as_slice(),
        [
            "pid started",
            "started",
            "pid stopped",
            "stopped",
            "finished"
        ]
    );
    assert_eq!(fs::read_to_string(path).unwrap(), "inert result");
    until(&ev, || {
        let mut buf = [0; 8];
        matches!(peer.read(&mut buf), Ok(0))
    });
}

#[test]
fn source_recorder_start_failure_exit_crash_and_destructor_owned_child_only() {
    let dir = TemporaryDirectory::new().unwrap();
    let ev = EventLoop::new().unwrap();
    let bad = ScreenRecording::new(
        &ev,
        dir.path().join("no-fixture").into_os_string(),
        vec![],
        None,
    );
    let values = Rc::new(RefCell::new(Vec::new()));
    let dest = values.clone();
    let _done = bad.finished.connect(move |r| dest.borrow_mut().push(r));
    assert!(bad.start(&Target::default(), "never-created.mp4"));
    assert_eq!(
        values.borrow().as_slice(),
        [(false, "The screen recorder could not be started.".into())]
    );
    assert!(!bad.is_running());
    let denied = ScreenRecording::new(
        &ev,
        dir.path().join("not-invoked").into_os_string(),
        vec![],
        Some(Rc::new(|| Err(io::ErrorKind::PermissionDenied.into()))),
    );
    let dest = values.clone();
    let _done = denied.finished.connect(move |r| dest.borrow_mut().push(r));
    assert!(denied.start(&Target::default(), "never-created.mp4"));
    assert_eq!(values.borrow().len(), 2);
    let program = script(dir.path(), "exit-fixture", "exit 1");
    let failure = ScreenRecording::new(&ev, program.into_os_string(), vec![], None);
    let dest = values.clone();
    let _done = failure.finished.connect(move |r| dest.borrow_mut().push(r));
    assert!(failure.start(&Target::default(), "never-created.mp4"));
    until(&ev, || values.borrow().len() == 3);
    assert_eq!(
        values.borrow()[2],
        (false, "The screen recorder failed.".into())
    );
    // Only the fixture's own PID is signaled, never a host/system process.
    let program = script(dir.path(), "crash-fixture", "kill -TERM $$");
    let crash = ScreenRecording::new(&ev, program.into_os_string(), vec![], None);
    let dest = values.clone();
    let _done = crash.finished.connect(move |r| dest.borrow_mut().push(r));
    assert!(crash.start(&Target::default(), "never-created.mp4"));
    until(&ev, || values.borrow().len() == 4);
    assert_eq!(
        values.borrow()[3],
        (false, "The screen recorder crashed.".into())
    );
    let program = script(
        dir.path(),
        "eof-fixture",
        r#"
if IFS= read -r command; then exit 1; fi
for last; do :; done
printf 'EOF' > "$last"
"#,
    );
    let marker = dir.path().join("eof-marker");
    let cleanup = ScreenRecording::new(&ev, program.into_os_string(), vec![], None);
    let dest = values.clone();
    let _done = cleanup.finished.connect(move |r| dest.borrow_mut().push(r));
    assert!(cleanup.start(&Target::default(), marker.to_str().unwrap()));
    drop(cleanup);
    assert_eq!(fs::read_to_string(marker).unwrap(), "EOF");
    assert_eq!(values.borrow().len(), 4);
}

#[test]
fn source_notifier_sound_theme_priority_thumbnail_and_rgba_bytes() {
    let dir = TemporaryDirectory::new().unwrap();
    let a = dir.path().join("a");
    let b = dir.path().join("b");
    fs::create_dir_all(a.join("sounds/freedesktop/stereo")).unwrap();
    fs::create_dir_all(b.join("sounds/freedesktop/stereo")).unwrap();
    let p = a.join("sounds/freedesktop/stereo/screen-capture.wav");
    let q = a.join("sounds/freedesktop/screen-capture.oga");
    let r = b.join("sounds/freedesktop/stereo/screen-capture.oga");
    for file in [&p, &q, &r] {
        fs::write(file, b"not playable fixture").unwrap();
    }
    let roots = [a.clone(), b];
    assert_eq!(
        CaptureNotifier::sound_file_in_roots("screen-capture", &roots),
        Some(p.clone())
    );
    let better = a.join("sounds/freedesktop/stereo/screen-capture.ogg");
    fs::write(&better, b"fixture").unwrap();
    assert_eq!(
        CaptureNotifier::sound_file_in_roots("screen-capture", &roots),
        Some(better)
    );
    assert!(CaptureNotifier::sound_file_in_roots("missing", &roots).is_none());
    let ev = EventLoop::new().unwrap();
    let actions = Rc::new(RefCell::new(Vec::<(String, Vec<String>)>::new()));
    let dest = actions.clone();
    let n = CaptureNotifier::with_launcher(
        &ev,
        None,
        Rc::new(move |program, args| dest.borrow_mut().push((program.into(), args.to_vec()))),
    );
    n.play_shutter_file(Path::new(""));
    n.play_shutter_file(&p);
    assert_eq!(
        actions.borrow().as_slice(),
        [("pw-play".into(), vec![p.to_string_lossy().into_owned()])]
    );
    let played = Rc::new(RefCell::new(Vec::new()));
    let dest = played.clone();
    n.set_play_sound(Some(Rc::new(move |file| {
        dest.borrow_mut().push(file.to_owned())
    })));
    n.play_shutter_file(&q);
    assert_eq!(
        played.borrow().as_slice(),
        [q.to_string_lossy().into_owned()]
    );
    assert_eq!(actions.borrow().len(), 1);
    let mut image = Bitmap::new(2, 1, Format::Argb32Premultiplied);
    image.set_pixel(0, 0, 0x80402010);
    image.set_pixel(1, 0, 0xffff0000);
    let data = CaptureNotifier::image_data(&image).unwrap();
    assert_eq!(
        data,
        (2, 1, 8, true, 8, 4, vec![128, 64, 32, 128, 255, 0, 0, 255])
    );
    assert_eq!(
        CaptureNotifier::thumbnail(&Bitmap::new(400, 200, Format::Argb32Premultiplied)).size(),
        lawn_toolkit::base::geometry::Size::new(264, 132)
    );
    assert_eq!(
        CaptureNotifier::thumbnail(&Bitmap::new(200, 400, Format::Argb32Premultiplied)).size(),
        lawn_toolkit::base::geometry::Size::new(132, 264)
    );
    assert_eq!(
        CaptureNotifier::thumbnail(&Bitmap::new(300, 100, Format::Argb32Premultiplied)).size(),
        lawn_toolkit::base::geometry::Size::new(300, 100)
    );
    assert!(!n.announce_taken(&image)); // no actual bus, no sound or notice
}

struct Notice {
    app: String,
    replaced: u32,
    icon: String,
    summary: String,
    body: String,
    actions: Vec<String>,
    hints: VariantMap,
    expires: i32,
}
#[derive(Default)]
struct State {
    notices: Mutex<Vec<Notice>>,
    shown: Mutex<Vec<(Vec<String>, String)>>,
    next: AtomicU32,
    fail_show: AtomicBool,
    drop_next: AtomicBool,
}
struct Notifications(Arc<State>);
#[zbus::interface(name = "org.freedesktop.Notifications")]
impl Notifications {
    fn notify(
        &self,
        app: String,
        replaced: u32,
        icon: String,
        summary: String,
        body: String,
        actions: Vec<String>,
        hints: VariantMap,
        expires: i32,
    ) -> u32 {
        self.0.notices.lock().unwrap().push(Notice {
            app,
            replaced,
            icon,
            summary,
            body,
            actions,
            hints,
            expires,
        });
        if self.0.drop_next.swap(false, Ordering::SeqCst) {
            0
        } else {
            self.0.next.fetch_add(1, Ordering::SeqCst) + 1
        }
    }
}
struct FileManager(Arc<State>);
#[zbus::interface(name = "org.freedesktop.FileManager1")]
impl FileManager {
    fn show_items(&self, uris: Vec<String>, startup_id: String) -> zbus::fdo::Result<()> {
        self.0.shown.lock().unwrap().push((uris, startup_id));
        if self.0.fail_show.load(Ordering::SeqCst) {
            Err(zbus::fdo::Error::Failed(
                "synthetic absent file manager".into(),
            ))
        } else {
            Ok(())
        }
    }
}
fn peers(state: Arc<State>) -> (Connection, Connection) {
    async_io::block_on(async {
        let (a, b) = Channel::pair();
        let guid = Guid::generate();
        let server = Builder::authenticated_socket(a, guid.clone())
            .unwrap()
            .p2p()
            .unique_name(":1.87")
            .unwrap()
            .serve_at(PATH, Notifications(state.clone()))
            .unwrap()
            .serve_at(FILE_MANAGER_PATH, FileManager(state))
            .unwrap()
            .build()
            .await
            .unwrap();
        let client = Builder::authenticated_socket(b, guid)
            .unwrap()
            .p2p()
            .unique_name(":1.88")
            .unwrap()
            .build()
            .await
            .unwrap();
        (
            Connection::from_native(server),
            Connection::from_native(client),
        )
    })
}
fn action(server: &Connection, id: u32, action: &str) {
    async_io::block_on(server.emit_signal(PATH, SERVICE, "ActionInvoked", &(id, action))).unwrap();
}
#[test]
fn native_screenshot_notifications_carry_no_private_locator_pixels_or_actions() {
    let ev = EventLoop::new().unwrap();
    let state = Arc::new(State::default());
    let (server, client) = peers(state.clone());
    let launches = Rc::new(RefCell::new(Vec::<(String, Vec<String>)>::new()));
    let dest = launches.clone();
    let notifier = CaptureNotifier::with_authorities(
        &ev,
        Some(client),
        ":1.87",
        ":1.87",
        Rc::new(move |program, args| dest.borrow_mut().push((program.into(), args.to_vec()))),
    );
    notifier.notify_saved_without_preview_or_actions();
    notifier.notify_copied_without_preview();
    notifier.notify_taken_without_preview();
    until(&ev, || state.notices.lock().unwrap().len() == 3);
    settle(&ev);
    {
        let notices = state.notices.lock().unwrap();
        let mut bodies = notices.iter().map(|n| n.body.as_str()).collect::<Vec<_>>();
        bodies.sort_unstable();
        assert_eq!(
            bodies,
            [
                "Copied to the clipboard",
                "Screenshot saved",
                "Taken from the command line"
            ]
        );
        for notice in notices.iter() {
            assert_eq!(notice.summary, "Screenshot");
            assert_eq!(notice.icon, "accessories-screenshot");
            assert!(notice.actions.is_empty());
            assert_eq!(notice.hints.len(), 2);
            assert!(notice.hints.contains_key("urgency"));
            assert!(notice.hints.contains_key("desktop-entry"));
        }
    }
    for id in 1..=3 {
        action(&server, id, "default");
        action(&server, id, "show-in-folder");
    }
    settle(&ev);
    assert!(launches.borrow().is_empty());
    assert!(state.shown.lock().unwrap().is_empty());
}

#[test]
fn source_notifier_peer_wire_hints_actions_thumbnail_close_and_fallback() {
    assert_eq!(FILE_MANAGER_SERVICE, "org.freedesktop.FileManager1");
    let ev = EventLoop::new().unwrap();
    let state = Arc::new(State::default());
    let (server, client) = peers(state.clone());
    let launches = Rc::new(RefCell::new(Vec::<(String, Vec<String>)>::new()));
    let dest = launches.clone();
    let notifier = CaptureNotifier::with_authorities(
        &ev,
        Some(client),
        ":1.87",
        ":1.87",
        Rc::new(move |program, args| dest.borrow_mut().push((program.into(), args.to_vec()))),
    );
    let file = "/synthetic/fixture space/icon.png";
    notifier.notify_saved(file, false);
    until(&ev, || state.notices.lock().unwrap().len() == 1);
    settle(&ev);
    {
        let notices = state.notices.lock().unwrap();
        let n = &notices[0];
        assert_eq!(
            (
                n.app.as_str(),
                n.replaced,
                n.icon.as_str(),
                n.summary.as_str(),
                n.body.as_str(),
                n.expires
            ),
            (
                "",
                0,
                "accessories-screenshot",
                "Screenshot",
                "icon.png",
                -1
            )
        );
        assert_eq!(
            n.actions,
            ["default", "", "show-in-folder", "Show in Folder"]
        );
        assert_eq!(u8::try_from(&n.hints["urgency"]).unwrap(), 1);
        assert_eq!(
            <&str>::try_from(&n.hints["desktop-entry"]).unwrap(),
            "cutefish-screenshot"
        );
        assert_eq!(<&str>::try_from(&n.hints["image-path"]).unwrap(), file);
        assert!(!n.hints.contains_key("image-data"));
    }
    action(&server, 1, "unknown");
    settle(&ev);
    assert!(launches.borrow().is_empty());
    action(&server, 1, "default");
    until(&ev, || launches.borrow().len() == 1);
    assert_eq!(launches.borrow()[0], ("xdg-open".into(), vec![file.into()]));
    action(&server, 1, "show-in-folder");
    until(&ev, || state.shown.lock().unwrap().len() == 1);
    settle(&ev);
    assert_eq!(
        state.shown.lock().unwrap()[0],
        (vec![url::from_local_file(file)], String::new())
    );
    assert_eq!(launches.borrow().len(), 1);
    state.fail_show.store(true, Ordering::SeqCst);
    action(&server, 1, "show-in-folder");
    until(&ev, || launches.borrow().len() == 2);
    assert_eq!(
        launches.borrow()[1],
        ("xdg-open".into(), vec!["/synthetic/fixture space".into()])
    );
    async_io::block_on(server.emit_signal(PATH, SERVICE, "NotificationClosed", &(1u32, 2u32)))
        .unwrap();
    settle(&ev);
    action(&server, 1, "default");
    settle(&ev);
    assert_eq!(launches.borrow().len(), 2);
    notifier.notify_saved("/synthetic/movie.mp4", true);
    until(&ev, || state.notices.lock().unwrap().len() == 2);
    {
        let n = &state.notices.lock().unwrap()[1];
        assert_eq!(n.summary, "Screen Recording");
        assert_eq!(n.body, "movie.mp4");
        assert!(!n.hints.contains_key("image-path"));
    }
    notifier.notify_failed("Screen Recording Failed", "synthetic error");
    until(&ev, || state.notices.lock().unwrap().len() == 3);
    {
        let n = &state.notices.lock().unwrap()[2];
        assert_eq!(n.summary, "Screen Recording Failed");
        assert_eq!(n.body, "synthetic error");
        assert!(n.actions.is_empty());
    }
    let mut image = Bitmap::new(200, 400, Format::Argb32Premultiplied);
    image.fill(0x80402010);
    notifier.notify_taken(&image);
    until(&ev, || state.notices.lock().unwrap().len() == 4);
    {
        let n = &state.notices.lock().unwrap()[3];
        assert_eq!(n.body, "Taken from the command line");
        assert!(n.actions.is_empty());
        let data = ImageData::try_from(n.hints["image-data"].try_clone().unwrap()).unwrap();
        assert_eq!(
            (data.0, data.1, data.2, data.3, data.4, data.5),
            (132, 264, 528, true, 8, 4)
        );
        assert_eq!(&data.6[..4], &[128, 64, 32, 128]);
    }
    notifier.notify_copied(&image);
    until(&ev, || state.notices.lock().unwrap().len() == 5);
    {
        let n = &state.notices.lock().unwrap()[4];
        assert_eq!(n.body, "Copied to the clipboard");
    }
    state.drop_next.store(true, Ordering::SeqCst);
    notifier.notify_saved("/synthetic/dropped.png", false);
    until(&ev, || state.notices.lock().unwrap().len() == 6);
    settle(&ev);
    action(&server, 0, "default");
    settle(&ev);
    assert_eq!(launches.borrow().len(), 2);
}

#[test]
fn source_recording_owner_mp4_worker_names_task_claim_notice_and_epoch() {
    use lawn_compositor::shell::screenshot::{
        capture_settings::CUSTOM,
        recording_owner::{RecordingOwner, RecordingTasks, SavingNames, timestamp},
    };
    use lawn_toolkit::base::locale::{CalendarDate, ClockTime, DateTime};
    #[derive(Default)]
    struct Tasks(RefCell<Vec<(bool, i64, String)>>);
    impl RecordingTasks for Tasks {
        fn claim_process(&self, pid: i64, id: &str) {
            self.0.borrow_mut().push((true, pid, id.into()));
        }
        fn release_process(&self, pid: i64) {
            self.0.borrow_mut().push((false, pid, String::new()));
        }
    }
    let ev = EventLoop::new().unwrap();
    let dir = TemporaryDirectory::new().unwrap();
    let folder = dir.path().join("synthetic movies");
    fs::create_dir(&folder).unwrap();
    let at = DateTime::utc(
        CalendarDate {
            year: 2026,
            month: 12,
            day: 25,
        },
        ClockTime {
            hour: 8,
            minute: 3,
            second: 9,
            millisecond: 0,
        },
    );
    assert_eq!(timestamp(&at), "2026-12-25 at 08.03.09");
    let names = Arc::new(SavingNames::default());
    let stem = format!("Screen Recording {}", timestamp(&at));
    let a = names.unique_name(&folder, &stem, "mp4");
    let b = names.unique_name(&folder, &stem, "mp4");
    assert_eq!(a, folder.join(format!("{stem}.mp4")));
    assert_eq!(b, folder.join(format!("{stem} (2).mp4")));
    names.release(&a);
    names.release(&b);
    fs::write(&a, b"previous fixture").unwrap();
    let code = r#"
for last; do :; done
printf 'started\n'
IFS= read -r command || exit 1
[ "$command" = stop ] || exit 2
printf 'not a real video' > "$last"
"#;
    let program = script(dir.path(), "owner-recorder-fixture", code);
    let recorder = ScreenRecording::new(&ev, program.into_os_string(), vec![], None);
    let state = Arc::new(State::default());
    let (_server, client) = peers(state.clone());
    let notifier = CaptureNotifier::with_authorities(
        &ev,
        Some(client),
        ":1.87",
        ":1.87",
        Rc::new(|_, _| panic!("no desktop program in fixture")),
    );
    let tasks = Rc::new(Tasks::default());
    let allowed = Rc::new(Cell::new(true));
    let gate = allowed.clone();
    let epoch = Rc::new(Cell::new(0u64));
    let generation = epoch.clone();
    let owner = RecordingOwner::new(
        &ev,
        recorder.clone(),
        notifier,
        tasks.clone(),
        names,
        Rc::new(move || gate.get()),
        Rc::new(move || generation.get()),
    );
    let changes = Rc::new(RefCell::new(Vec::new()));
    let dest = changes.clone();
    let weak = Rc::downgrade(&owner);
    let _changed = owner.recording_changed.connect(move |_| {
        dest.borrow_mut()
            .push(weak.upgrade().unwrap().is_recording())
    });
    let mut settings = Values {
        video_destination: CUSTOM.into(),
        custom_video_folder: folder.to_string_lossy().into_owned(),
        ..Default::default()
    };
    let selection = Selection {
        outputs: vec!["mock".into()],
        ..Default::default()
    };
    assert!(owner.start_at(&selection, &settings, &at));
    assert!(owner.is_starting());
    assert!(!owner.start_at(&selection, &settings, &at));
    until(&ev, || recorder.has_started_recording());
    assert!(!owner.is_starting() && owner.is_recording());
    assert_eq!(recorder.path(), b.to_string_lossy());
    {
        let t = tasks.0.borrow();
        assert_eq!(t.len(), 1);
        assert!(t[0].0 && t[0].1 > 0);
        assert_eq!(t[0].2, "cutefish-screenshot");
    }
    owner.stop();
    until(&ev, || {
        !owner.is_recording() && state.notices.lock().unwrap().len() == 1
    });
    assert_eq!(changes.borrow().as_slice(), [true, true, false, false]);
    {
        let t = tasks.0.borrow();
        assert_eq!(t.len(), 2);
        assert!(!t[1].0);
        assert_eq!(t[1].1, t[0].1);
    }
    assert_eq!(fs::read(&a).unwrap(), b"previous fixture");
    assert_eq!(fs::read(&b).unwrap(), b"not a real video");
    {
        let n = &state.notices.lock().unwrap()[0];
        assert_eq!(n.summary, "Screen Recording");
        assert_eq!(n.body, b.file_name().unwrap().to_string_lossy());
        assert!(!n.hints.contains_key("image-path"));
    }
    // A source intent can become stale while its destination worker is busy.
    assert!(owner.start_at(&selection, &settings, &at));
    allowed.set(false);
    epoch.set(1);
    allowed.set(true);
    until(&ev, || !owner.is_starting());
    assert!(!owner.is_recording());
    assert_eq!(tasks.0.borrow().len(), 2);
    assert!(!folder.join(format!("{stem} (3).mp4")).exists());
    assert_eq!(state.notices.lock().unwrap().len(), 1);
    allowed.set(false);
    assert!(!owner.start_at(&selection, &settings, &at));
    allowed.set(true);
    let invalid = dir.path().join("not a folder");
    fs::write(&invalid, b"fixture").unwrap();
    settings.custom_video_folder = invalid.to_string_lossy().into_owned();
    assert!(owner.start_at(&selection, &settings, &at));
    until(&ev, || {
        !owner.is_starting() && state.notices.lock().unwrap().len() == 2
    });
    {
        let n = &state.notices.lock().unwrap()[1];
        assert_eq!(n.summary, "Screen Recording Failed");
        assert_eq!(
            n.body,
            format!("{} cannot be written to.", invalid.display())
        );
    }
    assert!(!owner.is_recording());
    assert_eq!(tasks.0.borrow().len(), 2);
}
