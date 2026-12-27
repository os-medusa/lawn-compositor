// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Port of tests/shell/clipboard_history_test.cpp. Every file and copy is synthetic.
use lawn_compositor::{
    shell::clipboard::clipboard_store::*, shell::common::file_thread::wait_for_file_thread,
};
use lawn_toolkit::base::{event_loop::EventLoop, file, json::Value};
use std::{
    cell::RefCell,
    fs,
    os::unix::fs::PermissionsExt,
    rc::Rc,
    time::{Duration, Instant},
};
fn until(ev: &EventLoop, p: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(4);
    while !p() {
        ev.dispatch().unwrap();
        assert!(Instant::now() < end, "timed out");
        std::thread::sleep(Duration::from_millis(1));
    }
}
fn payload(p: &[(&[u8], &[u8])]) -> ClipboardPayload {
    p.iter().map(|(m, d)| (m.to_vec(), d.to_vec())).collect()
}
fn text(s: &str) -> ClipboardPayload {
    payload(&[(b"text/plain", s.as_bytes())])
}
#[test]
fn keeps_text_files_and_images_but_not_passwords() {
    let fmts = |v: &[&str]| v.iter().map(|s| s.as_bytes().to_vec()).collect::<Vec<_>>();
    for (offered, expected) in [
        (vec!["text/plain", "x-kde-passwordManagerHint"], vec![]),
        (
            vec![
                "text/html",
                "UTF8_STRING",
                "text/plain",
                "text/uri-list",
                "image/png",
            ],
            vec!["text/uri-list", "text/plain"],
        ),
        (vec!["image/jpeg", "image/png"], vec!["image/png"]),
        (vec!["image/webp"], vec!["image/webp"]),
    ] {
        assert_eq!(formats_to_keep(&fmts(&offered)), fmts(&expected));
    }
    let e = describe(&payload(&[(
        b"text/uri-list",
        b"# comment\r\nfile:///tmp/a%20b\r\nhttp://x\r\n",
    )]))
    .unwrap();
    assert_eq!(e.kind, Kind::Files);
    assert_eq!(e.files, ["/tmp/a b"]);
    let e = describe(&payload(&[(b"STRING", b"caf\xe9")])).unwrap();
    assert_eq!(e.kind, Kind::Text);
    assert_eq!(e.text, "café");
    assert!(describe(&text("   ")).is_none());
    let e = describe(&payload(&[(b"image/png", b"PNG")])).unwrap();
    assert_eq!(e.image_type, "image/png");
    assert_eq!(e.key.len(), 64);
    assert_ne!(key_for(&text("a")), key_for(&text("b")));
    let long = "x".repeat(8191);
    assert_eq!(describe(&text(&format!("{long}🍏x"))).unwrap().text, long);
}
#[test]
fn reads_and_writes_its_history() {
    let tmp = file::TemporaryDirectory::new().unwrap();
    let dir = tmp.path().join("history");
    fs::create_dir(&dir).unwrap();
    let raw=br#"[{"key":"abc","kind":2,"copied":1760000000123,"text":"/a\n/b","files":["/a","/b"],"imageType":""}]"#;
    fs::write(dir.join("index.json"), raw).unwrap();
    fs::write(
        dir.join("abc"),
        b"text/plain\n5\nhelloimage/png\n3\n\0\x01\xff",
    )
    .unwrap();
    let orphan = "e".repeat(64);
    fs::write(dir.join(&orphan), b"body").unwrap();
    fs::write(dir.join("index"), b"left over").unwrap();
    let ev = EventLoop::new().unwrap();
    let s = ClipboardStore::new(&ev, dir.clone(), 2);
    until(&ev, || s.is_loaded());
    assert_eq!(s.entries()[0].kind, Kind::Files);
    assert_eq!(s.entries()[0].files, ["/a", "/b"]);
    assert_eq!(s.entries()[0].copied, Some(1760000000123));
    assert!(!dir.join(orphan).exists());
    assert!(dir.join("index").exists());
    let result: Rc<RefCell<Option<ClipboardPayload>>> = Default::default();
    let r = result.clone();
    s.payload("abc", move |v| *r.borrow_mut() = Some(v));
    until(&ev, || result.borrow().is_some());
    assert_eq!(
        result.take().unwrap(),
        payload(&[(b"text/plain", b"hello"), (b"image/png", b"\0\x01\xff")])
    );
    assert!(s.add(&text("one"), None));
    until(&ev, || s.entries().len() == 2);
    let key = s.entries()[0].key.clone();
    assert_eq!(
        fs::metadata(s.body_path(&key))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert_eq!(
        fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    s.add(&text("two"), None);
    until(&ev, || s.entries()[0].text == "two");
    s.add(&text("one"), None);
    assert_eq!(s.entries()[0].text, "one");
    wait_for_file_thread();
    assert!(!dir.join("abc").exists());
    let idx = Value::parse(&fs::read_to_string(dir.join("index.json")).unwrap()).unwrap();
    assert_eq!(idx.size(), 2);
    assert_eq!(idx[0]["key"].as_str(""), key);
    assert_eq!(
        fs::metadata(dir.join("index.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert_eq!(fs::read(s.body_path(&key)).unwrap(), b"text/plain\n3\none");
    assert_eq!(read_body(&s.body_path(&key)), text("one"));
    for bad in [
        b"text/plain\n9\nshort".as_slice(),
        b"text/plain\n+1\na",
        b"text/plain\n\nx",
    ] {
        fs::write(dir.join("damaged"), bad).unwrap();
        assert!(read_body(&dir.join("damaged")).is_empty());
    }
    s.remove(&key);
    assert_eq!(s.entries().len(), 1);
    s.clear();
    assert!(s.entries().is_empty());
    wait_for_file_thread();
    assert!(!dir.join(key).exists());
}
#[test]
fn ordered_index_snapshots_keep_unicode_private_and_do_not_restore_removed_entries() {
    let tmp = file::TemporaryDirectory::new().unwrap();
    let dir = tmp.path().join("history");
    let ev = EventLoop::new().unwrap();
    // The final character occupies two UTF-16 units; its body tail is not
    // indexed, but must remain in the original payload.
    let preview = format!("{}🐠", "a".repeat(INDEXED_TEXT_LENGTH - 2));
    let first = text(&format!("{preview} body tail"));
    let second = text("remove me");
    let key = key_for(&first);
    {
        let store = ClipboardStore::new(&ev, dir.clone(), DEFAULT_LIMIT);
        until(&ev, || store.is_loaded());
        assert!(store.add(&first, Some(42)));
        until(&ev, || store.entries().len() == 1);
        assert!(store.add(&second, None));
        until(&ev, || store.entries().len() == 2);
        // Queue these snapshots without explicitly waiting. Store destruction
        // must drain the last one, not let an older reorder win over removal.
        store.move_to_top(&key);
        store.remove(&key_for(&second));
    }
    assert_eq!(
        fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(dir.join("index.json"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    let reopened = ClipboardStore::new(&ev, dir, DEFAULT_LIMIT);
    until(&ev, || reopened.is_loaded());
    assert_eq!(reopened.entries().len(), 1);
    assert_eq!(reopened.entries()[0].key, key);
    assert_eq!(reopened.entries()[0].text, preview);
    assert_eq!(reopened.entries()[0].copied, Some(42));
    assert_eq!(read_body(&reopened.body_path(&key)), first);
    assert!(!reopened.body_path(&key_for(&second)).exists());
}

#[test]
fn failed_index_snapshot_does_not_poison_later_snapshots_or_lose_body() {
    let tmp = file::TemporaryDirectory::new().unwrap();
    let dir = tmp.path().join("history");
    let index = dir.join("index.json");
    let ev = EventLoop::new().unwrap();
    let store = ClipboardStore::new(&ev, dir.clone(), DEFAULT_LIMIT);
    until(&ev, || store.is_loaded());
    // A directory cannot be replaced by an atomic file rename.
    fs::create_dir_all(&index).unwrap();
    let first = text("preserve this");
    assert!(store.add(&first, None));
    until(&ev, || store.entries().len() == 1);
    wait_for_file_thread();
    assert!(index.is_dir());
    assert_eq!(read_body(&store.body_path(&key_for(&first))), first);
    fs::remove_dir(&index).unwrap();
    assert!(store.add(&text("next"), None));
    until(&ev, || store.entries().len() == 2);
    wait_for_file_thread();
    let records = Value::parse(&fs::read_to_string(index).unwrap()).unwrap();
    assert_eq!(records.size(), 2);
    assert_eq!(records[1]["text"].as_str(""), "preserve this");
}

#[test]
fn clear_discards_pending_copies_and_preserves_later_copies() {
    let tmp = file::TemporaryDirectory::new().unwrap();
    let dir = tmp.path().join("history");
    let ev = EventLoop::new().unwrap();
    let old = text("old copy");
    let repeated = text("copied twice");
    {
        let s = ClipboardStore::new(&ev, dir.clone(), DEFAULT_LIMIT);
        until(&ev, || s.is_loaded());
        assert!(s.add(&old, None));
        assert!(s.add(&repeated, None));
        s.clear();
        assert!(s.entries().is_empty());
        assert!(s.add(&repeated, None));
        wait_for_file_thread();
        until(&ev, || !s.entries().is_empty());
        assert_eq!(s.entries().len(), 1);
        assert_eq!(s.entries()[0].text, "copied twice");
        assert!(!s.body_path(&key_for(&old)).exists());
    }
    let s = ClipboardStore::new(&ev, dir, DEFAULT_LIMIT);
    until(&ev, || s.is_loaded());
    assert_eq!(s.entries().len(), 1);
    assert_eq!(s.entries()[0].key, key_for(&repeated));
}
#[test]
fn clear_while_loading_does_not_restore_old_index_or_return_pending_body() {
    let tmp = file::TemporaryDirectory::new().unwrap();
    let dir = tmp.path().join("history");
    let ev = EventLoop::new().unwrap();
    let old = text("old copy");
    {
        let s = ClipboardStore::new(&ev, dir.clone(), DEFAULT_LIMIT);
        until(&ev, || s.is_loaded());
        assert!(s.add(&old, None));
        until(&ev, || !s.entries().is_empty());
        wait_for_file_thread();
    }
    let s = ClipboardStore::new(&ev, dir, DEFAULT_LIMIT);
    let result: Rc<RefCell<Option<ClipboardPayload>>> = Default::default();
    let r = result.clone();
    s.payload(&key_for(&old), move |data| *r.borrow_mut() = Some(data));
    s.clear();
    until(&ev, || s.is_loaded() && result.borrow().is_some());
    assert!(result.take().unwrap().is_empty());
    assert!(s.entries().is_empty());
    wait_for_file_thread();
    assert!(!s.body_path(&key_for(&old)).exists());
}

use lawn_compositor::{
    clipboard::{
        selection::{DataSource, DataSourceDelegate, SelectionController, create_selection_pipe},
        stored_source::StoredSource,
    },
    core::main_loop::MainLoop,
    shell::clipboard::{
        clipboard_history::ClipboardHistory,
        clipboard_monitor::{ClipboardMonitor, ENTRY_TYPE, SERVICES_TYPE},
    },
};
use std::{cell::Cell, os::fd::OwnedFd};
fn source_with(p: &ClipboardPayload) -> Rc<DataSource> {
    let stored = StoredSource::new();
    let source = stored.data_source();
    for (m, d) in p {
        source.offer(m);
        stored
            .payloads
            .borrow_mut()
            .insert(m.clone(), Rc::from(d.as_slice()));
    }
    source
}
fn receive(ev: &EventLoop, s: &DataSource, t: &[u8]) -> Vec<u8> {
    let (r, w) = create_selection_pipe().unwrap();
    s.send(t, w);
    let data = RefCell::new(vec![]);
    until(ev, || {
        let mut chunk = [0u8; 4096];
        match rustix::io::read(&r, chunk.as_mut_slice()) {
            Ok(0) => true,
            Ok(n) => {
                data.borrow_mut().extend_from_slice(&chunk[..n]);
                false
            }
            Err(rustix::io::Errno::AGAIN) => false,
            Err(e) => panic!("{e}"),
        }
    });
    data.into_inner()
}
#[test]
fn monitor_reads_in_stages_without_making_reader_wait() {
    #[derive(Default)]
    struct Slow {
        writer: RefCell<Option<OwnedFd>>,
    }
    impl DataSourceDelegate for Slow {
        fn send(&self, _: &[u8], w: OwnedFd) {
            *self.writer.borrow_mut() = Some(w);
        }
    }
    let owner = MainLoop::new().unwrap();
    let ev = owner.event_loop();
    let selection = SelectionController::new();
    let m = ClipboardMonitor::new(ev, &selection);
    let copy = Rc::new(RefCell::new(None));
    let c = copy.clone();
    let _sub = m.copied.connect(move |bytes| *c.borrow_mut() = Some(bytes));
    let slow = Rc::new(Slow::default());
    let source = DataSource::new(slow.clone());
    source.offer(b"text/plain");
    assert!(selection.set_source(Some(source)));
    let writer = slow.writer.take().unwrap();
    assert!(
        !rustix::fs::fcntl_getfl(&writer)
            .unwrap()
            .contains(rustix::fs::OFlags::NONBLOCK)
    );
    rustix::io::write(&writer, b"first").unwrap();
    ev.dispatch().unwrap();
    assert!(copy.borrow().is_none());
    rustix::io::write(&writer, b"second").unwrap();
    drop(writer);
    until(ev, || copy.borrow().is_some());
    assert_eq!(copy.take().unwrap().as_ref(), &text("firstsecond"));
}
#[test]
fn monitor_selection_and_password_hint_and_binary_aliases() {
    let owner = MainLoop::new().unwrap();
    let ev = owner.event_loop();
    let selection = SelectionController::new();
    let m = ClipboardMonitor::new(ev, &selection);
    let copies = Rc::new(RefCell::new(vec![]));
    let c = copies.clone();
    let _sub = m.copied.connect(move |v| c.borrow_mut().push(v));
    selection.set_source(Some(source_with(&payload(&[
        (b"text/html", b"<b>x</b>"),
        (b"text/plain", b"x"),
    ]))));
    until(ev, || !copies.borrow().is_empty());
    assert_eq!(copies.borrow()[0].as_ref(), &text("x"));
    selection.set_source(Some(source_with(&payload(&[
        (b"x-kde-passwordManagerHint", b"fake-password-generator"),
        (b"text/plain", b"fake"),
    ]))));
    ev.dispatch().unwrap();
    assert_eq!(copies.borrow().len(), 1);
    let own = Rc::new(RefCell::new(vec![]));
    let o = own.clone();
    let _s = m
        .own_selection_shown
        .connect(move |k| o.borrow_mut().push(k));
    assert!(m.set_selection(&payload(&[(b"STRING", b"caf\xe9")]), "k1"));
    assert_eq!(*own.borrow(), ["k1"]);
    let source = selection.source().unwrap();
    for mime in [
        b"text/plain;charset=utf-8".as_slice(),
        b"text/plain",
        b"UTF8_STRING",
        b"STRING",
        b"TEXT",
    ] {
        assert_eq!(receive(ev, &source, mime), "café".as_bytes());
    }
    assert_eq!(receive(ev, &source, ENTRY_TYPE), b"k1");
    assert_eq!(receive(ev, &source, SERVICES_TYPE), b"1");
    // The writer for already-requested bytes stays live when the selection dies.
    let (r, w) = create_selection_pipe().unwrap();
    source.send(b"TEXT", w);
    drop(source);
    assert!(m.set_selection(&text("new"), "k2"));
    let mut data = [0u8; 5];
    until(ev, || {
        let mut chunk = [0u8; 5];
        match rustix::io::read(&r, chunk.as_mut_slice()) {
            Ok(n) => {
                assert_eq!(n, 5);
                assert_eq!(chunk, "café".as_bytes());
                true
            }
            Err(rustix::io::Errno::AGAIN) => false,
            Err(e) => panic!("{e}"),
        }
    });
    assert_eq!(rustix::io::read(&r, data.as_mut_slice()).unwrap(), 0);
    assert_eq!(copies.borrow().len(), 1);
}
#[test]
fn paste_reads_body_restores_selection_then_closes_and_sends_keys() {
    let tmp = file::TemporaryDirectory::new().unwrap();
    let owner = MainLoop::new().unwrap();
    let ev = owner.event_loop();
    let s = SelectionController::new();
    let h = ClipboardHistory::new(ev, None, &s, tmp.path().join("history"), DEFAULT_LIMIT);
    assert!(!h.register_service());
    until(ev, || h.store().is_loaded());
    s.set_source(Some(source_with(&text("first"))));
    until(ev, || h.model().count() == 1);
    let a = tmp.path().join("Notes.txt");
    let b = tmp.path().join("b.png");
    let uris = format!("file://{}\nfile://{}\n", a.display(), b.display());
    s.set_source(Some(source_with(&payload(&[(
        b"text/uri-list",
        uris.as_bytes(),
    )]))));
    until(ev, || h.model().count() == 2);
    assert_eq!(h.model().title(0), "2 Files");
    assert_eq!(h.model().title(1), "first");
    assert_eq!(
        h.model().detail(0),
        format!("{}\n{}", a.display(), b.display())
    );
    h.model().set_filter_text("NOTES");
    assert_eq!(h.model().count(), 1);
    h.model().set_filter_text("");
    let calls = Rc::new(RefCell::new(vec![]));
    let c = calls.clone();
    let sel = s.clone();
    *h.close_picker.borrow_mut() = Some(Rc::new(move || {
        assert!(sel.source().unwrap().supports(ENTRY_TYPE));
        c.borrow_mut().push("close");
    }));
    let c = calls.clone();
    *h.send_paste.borrow_mut() = Some(Rc::new(move |valid| {
        assert!(valid());
        c.borrow_mut().push("paste");
    }));
    h.paste(0);
    h.paste(1);
    until(ev, || calls.borrow().len() == 2);
    assert_eq!(*calls.borrow(), ["close", "paste"]);
    assert_eq!(h.model().title(0), "first");
    assert_eq!(receive(ev, &s.source().unwrap(), b"text/plain"), b"first");
    calls.borrow_mut().clear();
    h.copy(1);
    until(ev, || !calls.borrow().is_empty());
    assert_eq!(*calls.borrow(), ["close"]);
    let toggles = Rc::new(Cell::new(0));
    let t = toggles.clone();
    *h.toggle_picker.borrow_mut() = Some(Rc::new(move || t.set(t.get() + 1)));
    h.toggle();
    assert_eq!(toggles.get(), 1);
}

#[test]
fn image_title_uses_native_local_short_time() {
    use lawn_toolkit::base::{
        i18n::{format, tr},
        locale::{ClockTime, DateTime, FormatType, Locale},
    };
    let time = ClockTime {
        hour: 17,
        minute: 4,
        second: 7,
        millisecond: 0,
    };
    // ICU's German short format is 24-hour and omits seconds; this is not
    // the C-locale fallback (HH:mm:ss) or a hardcoded strftime time.
    assert_eq!(
        Locale::new("de_DE").format_time(time, FormatType::Short),
        "17:04"
    );
    let ev = EventLoop::new().unwrap();
    let tmp = file::TemporaryDirectory::new().unwrap();
    let s = SelectionController::new();
    let h = ClipboardHistory::new(&ev, None, &s, tmp.path().join("history"), 2);
    until(&ev, || h.store().is_loaded());
    h.store()
        .add(&payload(&[(b"image/png", b"synthetic")]), Some(61447000));
    until(&ev, || h.model().count() == 1);
    let t = Locale::system().format_time(
        DateTime::from_seconds_since_epoch(61447).time,
        FormatType::Short,
    );
    assert!(!t.is_empty());
    assert_eq!(
        h.model().title(0),
        format(&tr("Image, {time}"), &[("time", &t)])
    );
}
struct PeerReady;
#[zbus::interface(name = "org.lawn.PeerReady")]
impl PeerReady {
    fn ping(&self) -> bool {
        true
    }
}
#[test]
fn service_exports_exact_lowercase_toggle_and_releases_object() {
    use lawn_compositor::shell::clipboard::clipboard_history::{SERVICE_NAME, SERVICE_PATH};
    use lawn_toolkit::base::dbus::Connection;
    use zbus::{
        Guid,
        connection::{Builder, socket::Channel},
    };
    let main = MainLoop::new().unwrap();
    let tmp = file::TemporaryDirectory::new().unwrap();
    let (server, client) = async_io::block_on(async {
        let (a, b) = Channel::pair();
        let guid = Guid::generate();
        let server = Builder::authenticated_socket(a, guid.clone())
            .unwrap()
            .p2p()
            .unique_name(":1.60")
            .unwrap()
            .serve_at("/org/lawn/PeerReady", PeerReady)
            .unwrap()
            .build()
            .await
            .unwrap();
        let client = Builder::authenticated_socket(b, guid)
            .unwrap()
            .p2p()
            .unique_name(":1.61")
            .unwrap()
            .build()
            .await
            .unwrap();
        (Connection::from_native(server), client)
    });
    use lawn_compositor::session::{
        session_controller::SessionController, session_state::SessionState,
    };
    let selection = SelectionController::new();
    let unbound = ClipboardHistory::new(
        main.event_loop(),
        Some(server.clone()),
        &selection,
        tmp.path().join("unbound"),
        DEFAULT_LIMIT,
    );
    let denied = Rc::new(Cell::new(false));
    let flag = denied.clone();
    *unbound.toggle_picker.borrow_mut() = Some(Rc::new(move || flag.set(true)));
    assert!(!unbound.register_service());
    unbound.toggle();
    assert!(!denied.get());
    drop(unbound);
    let session = SessionController::new(None, None, SessionState::Active);
    let history = ClipboardHistory::new_for_session(
        main.event_loop(),
        Some(server.clone()),
        &selection,
        tmp.path().join("history"),
        DEFAULT_LIMIT,
        &session,
    );
    let toggles = Rc::new(Cell::new(0));
    let t = toggles.clone();
    *history.toggle_picker.borrow_mut() = Some(Rc::new(move || t.set(t.get() + 1)));
    assert!(history.register_service());
    assert!(history.register_service());
    let c = client.clone();
    let call = std::thread::spawn(move || {
        async_io::block_on(async {
            c.call_method(
                Some(":1.60"),
                SERVICE_PATH,
                Some(SERVICE_NAME),
                "toggle",
                &(),
            )
            .await
            .unwrap();
        })
    });
    until(main.event_loop(), || call.is_finished());
    call.join().unwrap();
    assert_eq!(toggles.get(), 1);
    drop(history);
    let reply = async_io::block_on(client.call_method(
        Some(":1.60"),
        SERVICE_PATH,
        Some(SERVICE_NAME),
        "toggle",
        &(),
    ));
    assert!(reply.is_err());
    assert_eq!(toggles.get(), 1);
}
#[test]
fn compact_index_and_key_match_original_bytes() {
    let ev = EventLoop::new().unwrap();
    let tmp = file::TemporaryDirectory::new().unwrap();
    let dir = tmp.path().join("history");
    let s = ClipboardStore::new(&ev, dir.clone(), 2);
    until(&ev, || s.is_loaded());
    assert!(s.add(&text("one"), Some(1760000000123)));
    until(&ev, || s.entries().len() == 1);
    wait_for_file_thread();
    let key = key_for(&text("one"));
    #[cfg(target_endian = "little")]
    assert_eq!(
        key,
        "0f53c0d7edec5bce57f5d7c8b78216cd2b80ad8ee66acb86f898e3775f792b23"
    );
    assert_eq!(fs::read(dir.join("index.json")).unwrap(),format!(r#"[{{"key":"{key}","kind":0,"copied":1760000000123,"text":"one","files":[],"imageType":""}}]"#).as_bytes());
}

#[test]
fn monitor_deadline_closes_stalled_reader_and_keeps_a_later_copy() {
    #[derive(Default)]
    struct Slow(RefCell<Option<OwnedFd>>);
    impl DataSourceDelegate for Slow {
        fn send(&self, _: &[u8], w: OwnedFd) {
            self.0.replace(Some(w));
        }
    }
    let main = MainLoop::new().unwrap();
    let ev = main.event_loop();
    let s = SelectionController::new();
    let monitor = ClipboardMonitor::new(ev, &s);
    let captured = Rc::new(RefCell::new(vec![]));
    let captures = captured.clone();
    let _sub = monitor
        .copied
        .connect(move |p| captures.borrow_mut().push(p));
    let slow = Rc::new(Slow::default());
    let src = DataSource::new(slow.clone());
    src.offer(b"text/plain");
    assert!(s.set_source(Some(src)));
    let writer = slow.0.take().unwrap();
    rustix::io::write(&writer, b"partial").unwrap();
    use rustix::event::{PollFd, PollFlags, poll};
    until(ev, || {
        let mut watch = [PollFd::new(&writer, PollFlags::ERR)];
        poll(
            &mut watch,
            Some(&rustix::time::Timespec {
                tv_sec: 0,
                tv_nsec: 0,
            }),
        )
        .unwrap();
        watch[0].revents().contains(PollFlags::ERR)
    });
    assert!(captured.borrow().is_empty());
    s.set_source(Some(source_with(&text("synthetic later copy"))));
    until(ev, || !captured.borrow().is_empty());
    assert_eq!(*captured.borrow()[0], text("synthetic later copy"));
}

#[test]
fn session_clipboard_delayed_history_payload_cannot_cross_lock_sleep_or_vt() {
    use lawn_compositor::session::{
        session_controller::{SessionController, SessionDelegate},
        session_state::SessionState,
    };
    // Same selection isolation authority used by SessionTeardown; the real
    // session controller (not a mock boolean) advances the transition epoch.
    struct Isolation(Rc<SelectionController>);
    impl SessionDelegate for Isolation {
        fn on_session_blocked(&self) {
            self.0.set_isolated(true);
        }
        fn on_session_unblocked(&self) {
            self.0.set_isolated(false);
        }
    }
    let main = MainLoop::new().unwrap();
    let ev = main.event_loop();
    let tmp = file::TemporaryDirectory::new().unwrap();
    let selection = SelectionController::new();
    let session = SessionController::new(
        None,
        Some(Rc::new(Isolation(selection.clone()))),
        SessionState::Active,
    );
    let history = ClipboardHistory::new_for_session(
        ev,
        None,
        &selection,
        tmp.path().join("history"),
        DEFAULT_LIMIT,
        &session,
    );
    until(ev, || history.store().is_loaded());
    assert!(history.store().add(&text("older"), None));
    until(ev, || history.model().count() == 1);
    assert!(history.store().add(&text("newer"), None));
    until(ev, || history.model().count() == 2);
    let calls = Rc::new(Cell::new(0));
    let c = calls.clone();
    *history.send_paste.borrow_mut() = Some(Rc::new(move |valid| {
        assert!(valid());
        c.set(c.get() + 1);
    }));
    let toggles = Rc::new(Cell::new(0));
    let c = toggles.clone();
    *history.toggle_picker.borrow_mut() = Some(Rc::new(move || c.set(c.get() + 1)));

    for transition in 0..3 {
        // The real store reads on its file worker; local completion cannot
        // run until the owner dispatches. Revoke and re-admit first.
        history.paste(1);
        match transition {
            0 => {
                assert!(session.request_lock());
                session.notify_frame_presented();
                assert_eq!(session.state(), SessionState::Locked);
            }
            1 => session.set_sleeping(true),
            _ => session.set_seat_active(false),
        }
        assert!(!session.allows_supervised_shell());
        history.toggle();
        history.copy(1);
        history.remove(1);
        history.clear();
        assert_eq!(history.model().count(), 2);
        match transition {
            0 => {
                assert!(session.request_unlock());
                session.notify_frame_presented();
            }
            1 => session.set_sleeping(false),
            _ => session.set_seat_active(true),
        }
        assert!(session.allows_supervised_shell());
        wait_for_file_thread();
        // Wait for an ordered store payload completion on the same worker,
        // proving the stale callback has had a chance to execute.
        let drained = Rc::new(Cell::new(false));
        let done = drained.clone();
        history
            .store()
            .payload(&history.model().key_at(0), move |_| done.set(true));
        until(ev, || drained.get());
        assert_eq!(calls.get(), 0);
        assert_eq!(toggles.get(), 0);
        assert!(selection.source().is_none());
        assert_eq!(history.model().title(0), "newer");
    }

    // Fresh authorized actions keep the original source order and semantics.
    history.toggle();
    assert_eq!(toggles.get(), 1);
    history.paste(1);
    until(ev, || calls.get() == 1);
    assert_eq!(history.model().title(0), "older");
    assert_eq!(
        receive(ev, &selection.source().unwrap(), b"text/plain"),
        b"older"
    );
}

#[test]
fn session_clipboard_rechecks_after_synchronous_selection_callback_and_close() {
    use lawn_compositor::session::{
        session_controller::SessionController, session_state::SessionState,
    };
    let main = MainLoop::new().unwrap();
    let ev = main.event_loop();
    let tmp = file::TemporaryDirectory::new().unwrap();
    let selection = SelectionController::new();
    let session = SessionController::new(None, None, SessionState::Active);
    let history = ClipboardHistory::new_for_session(
        ev,
        None,
        &selection,
        tmp.path().join("history"),
        DEFAULT_LIMIT,
        &session,
    );
    until(ev, || history.store().is_loaded());
    assert!(history.store().add(&text("older"), None));
    until(ev, || history.model().count() == 1);
    assert!(history.store().add(&text("newer"), None));
    until(ev, || history.model().count() == 2);
    let calls = Rc::new(Cell::new(0));
    let c = calls.clone();
    *history.send_paste.borrow_mut() = Some(Rc::new(move |valid| {
        assert!(valid());
        c.set(c.get() + 1);
    }));
    let armed = Rc::new(Cell::new(true));
    let a = armed.clone();
    let s = session.clone();
    let clipboard = selection.clone();
    let _selection_reentry = selection.selection_changed.connect(move |()| {
        if clipboard
            .source()
            .is_some_and(|source| source.supports(ENTRY_TYPE))
            && a.replace(false)
        {
            // SelectionController::set_source emits a real synchronous
            // selection_changed while returning to history, not a test hook.
            s.set_sleeping(true);
            s.set_sleeping(false);
        }
    });
    history.paste(1);
    until(ev, || !armed.get());
    assert_eq!(calls.get(), 0);

    // Reenter from the real close callback too. Revocation may close the
    // picker itself, but must not dispatch application paste afterwards.
    let close_armed = Rc::new(Cell::new(true));
    let a = close_armed.clone();
    let s = session.clone();
    *history.close_picker.borrow_mut() = Some(Rc::new(move || {
        if a.replace(false) {
            s.set_seat_active(false);
            s.set_seat_active(true);
        }
    }));
    history.paste(1);
    until(ev, || !close_armed.get());
    assert_eq!(calls.get(), 0);
    history.close_picker.take();
    history.paste(1);
    until(ev, || calls.get() == 1);
}

#[test]
fn session_clipboard_wake_does_not_recapture_an_unchanged_observed_selection() {
    use lawn_compositor::session::{
        session_controller::SessionController, session_state::SessionState,
    };
    struct CountingSource(Cell<usize>);
    impl DataSourceDelegate for CountingSource {
        fn send(&self, _: &[u8], fd: OwnedFd) {
            self.0.set(self.0.get() + 1);
            assert_eq!(rustix::io::write(&fd, b"observed").unwrap(), 8);
        }
    }
    let main = MainLoop::new().unwrap();
    let ev = main.event_loop();
    let tmp = file::TemporaryDirectory::new().unwrap();
    let selection = SelectionController::new();
    let session = SessionController::new(None, None, SessionState::Active);
    let history = ClipboardHistory::new_for_session(
        ev,
        None,
        &selection,
        tmp.path().join("history"),
        DEFAULT_LIMIT,
        &session,
    );
    until(ev, || history.store().is_loaded());
    let delegate = Rc::new(CountingSource(Cell::new(0)));
    let source = DataSource::new(delegate.clone());
    source.offer(b"text/plain");
    assert!(selection.set_source(Some(source.clone())));
    until(ev, || history.model().count() == 1);
    assert_eq!(delegate.0.get(), 1);
    assert_eq!(history.model().title(0), "observed");
    // Distinguish a duplicate source read/reorder from a real new clipboard
    // copy. This later indexed item does not replace the Seat selection.
    assert!(history.store().add(&text("later history item"), None));
    until(ev, || history.model().count() == 2);
    session.set_sleeping(true);
    session.set_sleeping(false);
    session.set_seat_active(false);
    session.set_seat_active(true);
    ev.dispatch().unwrap();
    assert!(Rc::ptr_eq(&selection.source().unwrap(), &source));
    assert_eq!(delegate.0.get(), 1);
    assert_eq!(history.model().title(0), "later history item");
}

#[test]
fn session_clipboard_resumes_only_the_current_read_of_same_reentrant_source() {
    use lawn_compositor::session::{
        session_controller::SessionController, session_state::SessionState,
    };
    struct InterruptedSource {
        sends: Cell<usize>,
        first_writer: RefCell<Option<OwnedFd>>,
    }
    impl DataSourceDelegate for InterruptedSource {
        fn send(&self, _: &[u8], fd: OwnedFd) {
            let count = self.sends.get();
            self.sends.set(count + 1);
            if count == 0 {
                self.first_writer.replace(Some(fd));
            } else {
                assert_eq!(rustix::io::write(&fd, b"resumed").unwrap(), 7);
            }
        }
    }
    struct ReentrantSource {
        sends: Cell<usize>,
        session: Rc<SessionController>,
    }
    impl DataSourceDelegate for ReentrantSource {
        fn send(&self, _: &[u8], fd: OwnedFd) {
            let count = self.sends.get();
            self.sends.set(count + 1);
            if count == 0 {
                // Reenter the real session/monitor while this send owns its
                // original pipe, with the SAME SelectionController source.
                self.session.set_sleeping(true);
                self.session.set_sleeping(false);
                assert_eq!(rustix::io::write(&fd, b"stale").unwrap(), 5);
            } else {
                assert_eq!(rustix::io::write(&fd, b"fresh").unwrap(), 5);
            }
        }
    }
    let main = MainLoop::new().unwrap();
    let ev = main.event_loop();
    let tmp = file::TemporaryDirectory::new().unwrap();
    let selection = SelectionController::new();
    let session = SessionController::new(None, None, SessionState::Active);
    let history = ClipboardHistory::new_for_session(
        ev,
        None,
        &selection,
        tmp.path().join("history"),
        DEFAULT_LIMIT,
        &session,
    );
    until(ev, || history.store().is_loaded());
    let interrupted = Rc::new(InterruptedSource {
        sends: Cell::new(0),
        first_writer: RefCell::default(),
    });
    let source = DataSource::new(interrupted.clone());
    source.offer(b"text/plain");
    assert!(selection.set_source(Some(source.clone())));
    assert_eq!(interrupted.sends.get(), 1);
    assert_eq!(history.model().count(), 0);
    session.set_seat_active(false);
    interrupted.first_writer.take();
    session.set_seat_active(true);
    until(ev, || history.model().count() == 1);
    assert_eq!(interrupted.sends.get(), 2);
    assert_eq!(history.model().title(0), "resumed");
    assert!(Rc::ptr_eq(&selection.source().unwrap(), &source));

    let reentrant = Rc::new(ReentrantSource {
        sends: Cell::new(0),
        session: session.clone(),
    });
    let source = DataSource::new(reentrant.clone());
    source.offer(b"text/plain");
    assert!(selection.set_source(Some(source.clone())));
    until(ev, || history.model().count() == 2);
    assert!(Rc::ptr_eq(&selection.source().unwrap(), &source));
    assert_eq!(reentrant.sends.get(), 2);
    assert_eq!(history.model().title(0), "fresh");
    assert_eq!(history.model().title(1), "resumed");
}
