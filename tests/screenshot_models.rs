// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    core::main_loop::MainLoop,
    shell::{
        common::file_thread::wait_for_file_thread,
        screenshot::{
            capture_settings::{CLIPBOARD, CUSTOM, CaptureSettings, DEFAULT, Values},
            screen_capture::{
                Kind, Output, Picked, PickedKind, ScreenCapture, Source, combine, crop_region,
                output_name,
            },
            screen_grabber::upright_image,
            screenshot_service::{
                DENIED, FAILED, PATH, SERVICE, ScreenshotBackend, ScreenshotService,
            },
        },
    },
};
use lawn_toolkit::{
    base::{
        dbus::{Connection, Error},
        geometry::{Rect, Size},
        settings::Settings,
        uuid::Uuid,
    },
    ui::bitmap::{Bitmap, Format},
};
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};
use zbus::{
    Guid,
    connection::{Builder, socket::Channel},
};
struct Fixture {
    main: MainLoop,
    dir: PathBuf,
    settings: Rc<CaptureSettings>,
}
impl Fixture {
    fn new() -> Self {
        let main = MainLoop::new().unwrap();
        let dir = std::env::temp_dir().join(format!("lawn-screenshot-test-{}", Uuid::generate()));
        std::fs::create_dir(&dir).unwrap();
        let mut s = Settings::new(dir.join("shell.conf"));
        s.set_value("Other/Retained", "dummy");
        s.set_value("Screenshot/ImageDestination", "unknown");
        s.set_value("Screenshot/VideoDestination", "clipboard");
        s.set_int("Screenshot/Timer", -4);
        s.sync().unwrap();
        let settings = CaptureSettings::new(main.event_loop(), dir.join("shell.conf"));
        let f = Self {
            main,
            dir,
            settings,
        };
        f.until(|| f.settings.ready());
        f
    }
    #[track_caller]
    fn until(&self, mut predicate: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(6);
        while !predicate() {
            self.main.event_loop().dispatch().unwrap();
            thread::sleep(Duration::from_millis(1));
            assert!(Instant::now() < end);
        }
    }
    fn recv<T>(&self, rx: &Receiver<T>) -> T {
        let mut result = None;
        self.until(|| {
            result = rx.try_recv().ok();
            result.is_some()
        });
        result.unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        wait_for_file_thread();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}
#[test]
fn exact_screenshot_settings_key_defaults_and_persistence() {
    let f = Fixture::new();
    let v = f.settings.values();
    assert_eq!(v.image_destination, DEFAULT);
    assert_eq!(v.video_destination, DEFAULT);
    assert_eq!(v.timer, 0);
    assert!(!v.show_pointer);
    assert!(v.record_pointer && v.remember_selection);
    let changes = Rc::new(Cell::new(0));
    let c = changes.clone();
    let _hook = f.settings.changed.connect(move |_| c.set(c.get() + 1));
    f.settings.set_destination(false, CLIPBOARD);
    f.settings.set_destination(true, CLIPBOARD);
    assert_eq!(changes.get(), 1);
    f.settings.set_custom_folder(true, "/mock-video");
    f.settings.set_custom_folder(false, "/mock-image");
    assert_eq!(f.settings.values().video_destination, CUSTOM);
    f.settings.set_timer(5);
    f.settings.set_show_pointer(true);
    f.settings.set_record_pointer(false);
    f.settings.set_microphone("mock node".into());
    f.settings.set_remember_selection(false);
    f.settings.set_last_selection(Rect::new(-210, 30, 160, 90));
    f.settings.set_last_mode(1, 1);
    let before = changes.get();
    f.settings.set_toolbar_geometry(Rect::new(-100, 5, 190, 20));
    assert_eq!(changes.get(), before + 1);
    wait_for_file_thread();
    assert_eq!(Values::load(&f.dir.join("shell.conf")), f.settings.values());
    assert_eq!(
        Settings::new(f.dir.join("shell.conf")).string_value("Other/Retained", ""),
        "dummy"
    );
}
#[test]
fn source_toolbar_selection_video_and_countdown_lock_invalidation() {
    let f = Fixture::new();
    let allow = Rc::new(Cell::new(true));
    let a = allow.clone();
    let epoch = Rc::new(Cell::new(0));
    let e = epoch.clone();
    let capture = ScreenCapture::new(
        f.settings.clone(),
        Rc::new(move || a.get()),
        Rc::new(move || e.get()),
    );
    let outputs = [
        Output {
            name: "left".into(),
            bounds: Rect::new(-100, 0, 100, 80),
        },
        Output {
            name: "right".into(),
            bounds: Rect::new(0, 0, 200, 100),
        },
    ];
    assert!(output_name(&outputs, "").is_none());
    assert_eq!(output_name(&outputs, "right"), Some("right".into()));
    capture.start_toolbar(&outputs, Some(&outputs[0]));
    assert_eq!(capture.selection(), Rect::new(-76, 19, 50, 40));
    assert_eq!(capture.source(), Source::Region);
    f.settings.set_timer(2);
    f.settings.set_show_pointer(true);
    assert!(
        capture
            .perform(&outputs, Some(&outputs[0]), false)
            .is_none()
    );
    assert_eq!(capture.countdown(), 2);
    assert!(capture.tick_countdown().is_none());
    let intent = capture.tick_countdown().unwrap();
    assert_eq!(intent.target.region, Rect::new(-76, 19, 50, 40));
    assert_eq!(intent.pointer_settle_ms, 150);
    assert!(intent.cursor && !intent.video);
    assert!(capture.allows_intent(&intent));
    assert!(!capture.active());
    capture.start_toolbar(&outputs, Some(&outputs[1]));
    assert_eq!(capture.selection(), Rect::new(-76, 19, 50, 40));
    capture.set_mode(Kind::Video, Source::Screen, Some(&outputs[1]));
    assert!(
        capture
            .perform(&outputs, Some(&outputs[1]), false)
            .is_none()
    );
    assert!(capture.tick_countdown().is_none());
    let video = capture.tick_countdown().unwrap();
    assert!(video.video);
    assert_eq!(video.target.outputs, ["right"]);
    capture.start_toolbar(&outputs, Some(&outputs[1]));
    capture.set_mode(Kind::Image, Source::Screen, None);
    capture.perform(&outputs, Some(&outputs[1]), false);
    allow.set(false);
    epoch.set(1);
    allow.set(true);
    assert!(capture.tick_countdown().is_none());
    assert!(!capture.allows_intent(&intent));
    assert!(!capture.active());
    capture.start_partial(true);
    let intent = capture
        .finish_selection(Rect::new(-10, 5, 40, 20), &outputs, false)
        .unwrap();
    assert_eq!(intent.target.region, Rect::new(0, 5, 30, 20));
    assert!(intent.to_clipboard);
    // The central pixel of a two-pixel selection straddling x=0 is x=-1.
    capture.start_partial(false);
    let crossing = capture
        .finish_selection(Rect::new(-1, 0, 2, 2), &outputs, false)
        .unwrap();
    assert_eq!(crossing.target.outputs, ["left"]);
    assert_eq!(crossing.target.region, Rect::new(-1, 0, 1, 2));
    assert_eq!(
        Picked {
            kind: PickedKind::Desktop,
            id: Some(7),
            output: "left".into(),
            geometry: outputs[0].bounds,
            radius: 0.
        }
        .target()
        .desktop,
        Some(7)
    );
}
#[test]
fn source_upright_crop_and_combination_use_real_toolkit_bitmap() {
    let mut image = Bitmap::new(2, 3, Format::Argb32Premultiplied);
    let pixels = [
        0xffff0000, 0xff00ff00, 0xff0000ff, 0xffabcdef, 0xff224466, 0xff446688,
    ];
    for y in 0..3 {
        for x in 0..2 {
            image.set_pixel(x, y, pixels[(2 * y + x) as usize]);
        }
    }
    let rotated = upright_image(image.clone(), 1);
    assert_eq!(rotated.size(), Size::new(3, 2));
    assert_eq!(
        [
            rotated.pixel(0, 0),
            rotated.pixel(1, 0),
            rotated.pixel(2, 0)
        ],
        [pixels[4], pixels[2], pixels[0]]
    );
    let mirror = upright_image(image.clone(), 4);
    assert_eq!(mirror.pixel(0, 0), pixels[1]);
    assert_eq!(mirror.pixel(1, 2), pixels[4]);
    let mut a = Bitmap::new(4, 4, Format::Argb32Premultiplied);
    a.fill(0xffff0000);
    let mut b = Bitmap::new(2, 2, Format::Argb32Premultiplied);
    b.fill(0xff0000ff);
    let canvas = combine(
        &[a.clone(), b],
        &[Rect::new(-2, 0, 2, 2), Rect::new(0, 0, 2, 2)],
    );
    assert_eq!(canvas.size(), Size::new(8, 4));
    assert_eq!(canvas.pixel(1, 1), 0xffff0000);
    assert_eq!(canvas.pixel(6, 1), 0xff0000ff);
    let crop = crop_region(&a, Rect::new(-2, 0, 2, 2), Rect::new(-1, 0, 1, 1));
    assert_eq!(crop.size(), Size::new(2, 2));
    assert_eq!(crop.pixel(0, 0), 0xffff0000);
}
type OutputDone = Box<dyn FnOnce(Result<Vec<u8>, String>)>;
#[derive(Default)]
struct Fake {
    actions: RefCell<Vec<String>>,
    pending: RefCell<Option<OutputDone>>,
    recording: Cell<bool>,
}
impl ScreenshotBackend for Fake {
    fn recording(&self) -> bool {
        self.recording.get()
    }
    fn take_screenshot(&self, clipboard: bool) {
        self.actions.borrow_mut().push(format!("image:{clipboard}"));
    }
    fn take_partial_screenshot(&self, clipboard: bool) {
        self.actions
            .borrow_mut()
            .push(format!("partial:{clipboard}"));
    }
    fn start_capture_mode(&self) {
        self.actions.borrow_mut().push("start".into());
    }
    fn stop_recording(&self) {
        self.actions.borrow_mut().push("stop".into());
    }
    fn capture_output(&self, output: String, cursor: bool, done: OutputDone) {
        self.actions.borrow_mut().push(format!("{output}:{cursor}"));
        self.pending.replace(Some(done));
    }
}
struct Ready;
#[zbus::interface(name = "org.lawn.ScreenshotTest")]
impl Ready {
    fn ping(&self) {}
}
fn peers() -> (Connection, Connection) {
    async_io::block_on(async {
        let (a, b) = Channel::pair();
        let guid = Guid::generate();
        let host = Builder::authenticated_socket(a, guid.clone())
            .unwrap()
            .p2p()
            .unique_name(":1.10")
            .unwrap()
            .serve_at("/org/lawn/ScreenshotTest", Ready)
            .unwrap()
            .build()
            .await
            .unwrap();
        let peer = Builder::authenticated_socket(b, guid)
            .unwrap()
            .p2p()
            .unique_name(":1.11")
            .unwrap()
            .build()
            .await
            .unwrap();
        (Connection::from_native(host), Connection::from_native(peer))
    })
}
fn call<B, R>(
    peer: &Connection,
    method: &'static str,
    args: B,
) -> Receiver<std::result::Result<R, Error>>
where
    B: serde::Serialize + zbus::zvariant::DynamicType + Send + Sync + 'static,
    R: for<'a> zbus::zvariant::DynamicDeserialize<'a> + Send + 'static,
{
    let (tx, rx) = mpsc::channel();
    let peer = peer.clone();
    thread::spawn(move || {
        let _ = tx.send(async_io::block_on(
            peer.proxy(":1.10", PATH, SERVICE).call(method, &args),
        ));
    });
    rx
}
#[test]
fn native_unique_bus_identity_never_authorizes_an_ordinary_peer() {
    let f = Fixture::new();
    let (host, peer) = peers();
    let fake = Rc::new(Fake::default());
    let own = host.unique_name().to_owned();
    assert_ne!(own, peer.unique_name());
    let service = ScreenshotService::new(
        f.main.event_loop(),
        fake.clone(),
        host,
        Rc::new(move |sender| sender == own),
        Rc::new(|| true),
        Rc::new(|| 0),
    );
    assert!(service.register());
    let capture = call::<_, Vec<u8>>(&peer, "captureOutput", ("synthetic", false));
    let action = call::<_, ()>(&peer, "takeScreenshot", (false,));
    assert!(f.recv(&capture).unwrap_err().to_string().contains(DENIED));
    assert!(f.recv(&action).unwrap_err().to_string().contains(DENIED));
    assert!(fake.actions.borrow().is_empty());
}

#[test]
fn screenshot_service_exact_members_wire_png_and_revocation() {
    let f = Fixture::new();
    let (host, peer) = peers();
    let fake = Rc::new(Fake::default());
    let allow = Rc::new(Cell::new(true));
    let a = allow.clone();
    let epoch = Rc::new(Cell::new(0));
    let e = epoch.clone();
    let service = ScreenshotService::new(
        f.main.event_loop(),
        fake.clone(),
        host,
        Rc::new(|caller| caller == ":1.11"),
        Rc::new(move || a.get()),
        Rc::new(move || e.get()),
    );
    assert!(service.register());
    let xml = async_io::block_on(peer.proxy(":1.10", PATH, SERVICE).introspect()).unwrap();
    for name in [
        "takeScreenshot",
        "takePartialScreenshot",
        "startCaptureMode",
        "stopRecording",
        "captureOutput",
    ] {
        assert!(xml.contains(&format!("<method name=\"{name}\">")));
    }
    assert!(xml.contains("property name=\"recording\" type=\"b\" access=\"read\""));
    assert!(xml.contains("name=\"png\" type=\"ay\""));
    f.recv(&call::<_, ()>(&peer, "takeScreenshot", (true,)))
        .unwrap();
    f.recv(&call::<_, ()>(&peer, "takePartialScreenshot", (false,)))
        .unwrap();
    f.recv(&call::<_, ()>(&peer, "startCaptureMode", ()))
        .unwrap();
    f.recv(&call::<_, ()>(&peer, "stopRecording", ())).unwrap();
    assert_eq!(
        &*fake.actions.borrow(),
        &["image:true", "partial:false", "start", "stop"]
    );
    let r = call::<_, Vec<u8>>(&peer, "captureOutput", ("synthetic", true));
    f.until(|| fake.pending.borrow().is_some());
    let mut mock = Bitmap::new(2, 2, Format::Argb32Premultiplied);
    mock.fill(0xff112233);
    let data = mock.encode_png().unwrap();
    let cb = fake.pending.take().unwrap();
    cb(Ok(data.clone()));
    assert_eq!(f.recv(&r).unwrap(), data);
    let r = call::<_, Vec<u8>>(&peer, "captureOutput", ("synthetic", false));
    f.until(|| fake.pending.borrow().is_some());
    fake.pending.take().unwrap()(Err("Select an output".into()));
    assert_eq!(f.recv(&r).unwrap_err().name, FAILED);
    let r = call::<_, Vec<u8>>(&peer, "captureOutput", ("synthetic", false));
    f.until(|| fake.pending.borrow().is_some());
    allow.set(false);
    epoch.set(1);
    allow.set(true);
    fake.pending.take().unwrap()(Ok(data));
    assert_eq!(f.recv(&r).unwrap_err().name, DENIED);
    allow.set(false);
    let prev = fake.actions.borrow().len();
    assert_eq!(
        f.recv(&call::<_, ()>(&peer, "takeScreenshot", (false,)))
            .unwrap_err()
            .name,
        DENIED
    );
    assert_eq!(fake.actions.borrow().len(), prev);
}
#[test]
fn source_screenshot_png_offered_before_encoding_and_isolation_blocks_copy() {
    use lawn_compositor::{
        clipboard::selection::{SelectionController, create_selection_pipe},
        shell::screenshot::capture_clipboard::{CaptureClipboard, MIME},
    };
    use rustix::io::{Errno, read};
    let f = Fixture::new();
    let selection = SelectionController::new();
    let allowed = Rc::new(Cell::new(true));
    let a = allowed.clone();
    let epoch = Rc::new(Cell::new(0));
    let e = epoch.clone();
    let clipboard = CaptureClipboard::new(
        f.main.event_loop(),
        &selection,
        Rc::new(move || a.get()),
        Rc::new(move || e.get()),
    );
    let mut image = Bitmap::new(8, 8, Format::Argb32Premultiplied);
    image.fill(0xff123456);
    let expected = image.encode_png().unwrap();
    assert!(clipboard.set_image(image.clone()));
    let source = selection.source().unwrap();
    assert!(source.supports(MIME));
    let (reader, writer) = create_selection_pipe().unwrap();
    source.send(MIME, writer);
    let mut data = vec![];
    f.until(|| {
        let mut buf = [0u8; 128];
        match read(&reader, &mut buf) {
            Ok(n) => {
                data.extend_from_slice(&buf[..n]);
                n == 0
            }
            Err(Errno::AGAIN) => false,
            Err(e) => panic!("{e}"),
        }
    });
    assert_eq!(data, expected);
    // A ready source restored after lock/unlock must not deliver old PNG data.
    allowed.set(false);
    epoch.set(1);
    selection.set_isolated(true);
    allowed.set(true);
    selection.set_isolated(false);
    let (reader, writer) = create_selection_pipe().unwrap();
    source.send(MIME, writer);
    assert_eq!(read(&reader, &mut [0u8; 8]), Ok(0));
    assert!(clipboard.set_image(image.clone()));
    let source = selection.source().unwrap();
    let (reader, writer) = create_selection_pipe().unwrap();
    source.send(MIME, writer);
    allowed.set(false);
    epoch.set(2);
    selection.set_isolated(true);
    assert!(!clipboard.set_image(image.clone()));
    allowed.set(true);
    assert!(!clipboard.set_image(image));
    selection.set_isolated(false);
    let mut data = vec![];
    f.until(|| {
        let mut buf = [0u8; 128];
        match read(&reader, &mut buf) {
            Ok(n) => {
                data.extend_from_slice(&buf[..n]);
                n == 0
            }
            Err(Errno::AGAIN) => false,
            Err(e) => panic!("{e}"),
        }
    });
    assert!(data.is_empty());
}
#[test]
fn source_replaced_pending_screenshot_cannot_repopulate_old_offer() {
    use lawn_compositor::{
        clipboard::selection::{SelectionController, create_selection_pipe},
        shell::screenshot::capture_clipboard::{CaptureClipboard, MIME},
    };
    use rustix::io::read;
    let f = Fixture::new();
    let selection = SelectionController::new();
    let clipboard = CaptureClipboard::new(
        f.main.event_loop(),
        &selection,
        Rc::new(|| true),
        Rc::new(|| 0),
    );
    let mut image = Bitmap::new(8, 8, Format::Argb32Premultiplied);
    image.fill(0xff123456);
    assert!(clipboard.set_image(image));
    let retired = selection.source().unwrap();
    let (r, w) = create_selection_pipe().unwrap();
    retired.send(MIME, w);
    assert!(selection.set_source(None));
    assert_eq!(read(&r, &mut [0u8; 16]), Ok(0));
    for _ in 0..10 {
        f.main.event_loop().dispatch().unwrap();
        thread::sleep(Duration::from_millis(1));
    }
    let (r, w) = create_selection_pipe().unwrap();
    retired.send(MIME, w);
    assert_eq!(read(&r, &mut [0u8; 16]), Ok(0));
}
#[test]
fn source_capture_output_rejects_invalid_arguments_and_replies_once_on_retirement() {
    let f = Fixture::new();
    let (host, peer) = peers();
    let fake = Rc::new(Fake::default());
    let service = ScreenshotService::new(
        f.main.event_loop(),
        fake.clone(),
        host,
        Rc::new(|_| true),
        Rc::new(|| true),
        Rc::new(|| 0),
    );
    assert!(service.register());
    let error = f
        .recv(&call::<_, Vec<u8>>(&peer, "captureOutput", ()))
        .unwrap_err();
    assert_eq!(error.name, "org.freedesktop.DBus.Error.InvalidArgs");
    assert_eq!(error.message, "Expected an output and a flag");
    assert!(fake.pending.borrow().is_none());
    let r = call::<_, Vec<u8>>(&peer, "captureOutput", ("synthetic", false));
    f.until(|| fake.pending.borrow().is_some());
    drop(service);
    assert_eq!(f.recv(&r).unwrap_err().name, FAILED);
    fake.pending.take().unwrap()(Ok(vec![1, 2, 3])); // backend completed after retirement; no second reply.
}
