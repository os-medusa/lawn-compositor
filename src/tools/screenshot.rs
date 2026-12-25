// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! src/tools/screenshot.cpp. This is only the source CLI client: the shell
//! takes the picture; the compositor lets no CLI client read the screen.
//! `--list` binds ordinary wl_output only. Capture has no native protocol,
//! direct access, or fallback and relies on the existing shell's authorization.

use crate::shell::screenshot::screenshot_service::{PATH, SERVICE};
use lawn_toolkit::base::{
    command_line::{CommandLineOption, CommandLineParser},
    dbus::{Connection, Error},
    file,
};
use std::{
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};
use wayland_client::{
    Connection as WaylandConnection, Dispatch, QueueHandle,
    protocol::{wl_output, wl_registry},
};

pub const CAPTURE_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Help(String),
    List,
    Capture {
        output: String,
        cursor: bool,
        destination: PathBuf,
    },
}

pub fn parse(args: &[String]) -> Result<Command, String> {
    let mut parser = CommandLineParser::default();
    parser.set_application_description("Save a picture of an output to PNG, taken by the shell.");
    parser.add_help_option();
    parser.add_option(CommandLineOption::new(
        ["list"],
        "List output names.",
        "",
        "",
    ));
    parser.add_option(CommandLineOption::new(
        ["output"],
        "Output to capture (required with multiple outputs).",
        "name",
        "",
    ));
    parser.add_option(CommandLineOption::new(
        ["cursor"],
        "Include the pointer cursor.",
        "",
        "",
    ));
    parser.add_positional_argument("file", "Destination PNG file.", "[file]");
    if !parser.parse(args) {
        return Err(format!(
            "{}\nTry '{} --help' for more information.",
            parser.error_text(),
            parser.program_name()
        ));
    }
    if parser.is_set("help") {
        return Ok(Command::Help(parser.help_text()));
    }
    // Source lists outputs before checking the destination count.
    if parser.is_set("list") {
        return Ok(Command::List);
    }
    let [destination] = parser.positional_arguments() else {
        return Err("Specify one destination PNG file".into());
    };
    Ok(Command::Capture {
        output: parser.value("output").to_owned(),
        cursor: parser.is_set("cursor"),
        destination: PathBuf::from(destination),
    })
}

struct Output {
    _proxy: wl_output::WlOutput,
    name: String,
}
#[derive(Default)]
struct Outputs(Vec<Output>);

impl Dispatch<wl_registry::WlRegistry, ()> for Outputs {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &WaylandConnection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
            && interface == "wl_output"
            && version != 0
        {
            let index = state.0.len();
            let proxy = registry.bind::<wl_output::WlOutput, _, _>(name, version.min(4), qh, index);
            state.0.push(Output {
                _proxy: proxy,
                name: String::new(),
            });
        }
    }
}
impl Dispatch<wl_output::WlOutput, usize> for Outputs {
    fn event(
        state: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        index: &usize,
        _: &WaylandConnection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_output::Event::Name { name } = event
            && let Some(output) = state.0.get_mut(*index)
        {
            output.name = name;
        }
    }
}

/// Explicit connection makes the original two roundtrips and output-only
/// enumeration testable using an isolated socketpair server. The source prints
/// known names (even empty names for versions <4) before reporting a failure.
pub fn list_outputs(connection: &WaylandConnection, mut out: impl Write) -> Result<(), String> {
    let mut queue = connection.new_event_queue();
    let handle = queue.handle();
    let _registry = connection.display().get_registry(&handle, ());
    let mut state = Outputs::default();
    let ok = queue.roundtrip(&mut state).is_ok() && queue.roundtrip(&mut state).is_ok();
    for output in state.0 {
        // The source reports the roundtrip result, not printf's return value.
        let _ = writeln!(out, "{}", output.name);
    }
    if ok {
        Ok(())
    } else {
        Err("Cannot connect to Wayland display".into())
    }
}

/// Exact original named service, output string and bool; ay reply is saved
/// unchanged using Toolkit's source atomic-file helper. The explicit peer
/// destination is used by the in-process tests, never a CLI option.
pub async fn capture_output(
    bus: &Connection,
    output: &str,
    cursor: bool,
    destination: &Path,
) -> Result<(), String> {
    capture_from(bus, SERVICE, output, cursor, destination, CAPTURE_TIMEOUT).await
}

async fn capture_from(
    bus: &Connection,
    service: &str,
    output: &str,
    cursor: bool,
    destination: &Path,
    timeout: Duration,
) -> Result<(), String> {
    // The existing Toolkit proxy decodes the result type before returning;
    // source Reply::value distinguishes a *successful but malformed* response
    // from a wire error. Use the underlying pinned zbus connection for this
    // single call to preserve that diagnostic and the exact 30s deadline.
    let reply = futures_lite::future::or(
        async {
            bus.native()
                .call_method(
                    Some(service),
                    PATH,
                    Some(SERVICE),
                    "captureOutput",
                    &(output, cursor),
                )
                .await
                .map_err(Error::from)
        },
        async {
            async_io::Timer::after(timeout).await;
            Err(Error {
                name: "org.freedesktop.DBus.Error.Timeout".into(),
                message: "Method call timed out".into(),
            })
        },
    )
    .await
    .map_err(|error| {
        if error.message.is_empty() {
            error.name
        } else {
            error.message
        }
    })?;
    let png: Vec<u8> = reply
        .body()
        .deserialize()
        .ok()
        .filter(|p: &Vec<u8>| !p.is_empty())
        .ok_or_else(|| "The shell sent no picture".to_owned())?;
    file::write_atomically(destination, png).map_err(|_| "Cannot save PNG".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        core::main_loop::MainLoop,
        shell::screenshot::screenshot_service::{ScreenshotBackend, ScreenshotService},
    };
    use lawn_toolkit::{
        base::geometry::Size,
        ui::bitmap::{Bitmap, Format},
    };
    use std::{
        cell::{Cell, RefCell},
        os::unix::net::UnixStream,
        rc::Rc,
        sync::{Arc, mpsc},
        thread,
        time::Instant,
    };
    use zbus::{
        Guid,
        connection::{Builder, socket::Channel},
    };

    fn args(parts: &[&str]) -> Vec<String> {
        std::iter::once("cutefish-screenshot")
            .chain(parts.iter().copied())
            .map(String::from)
            .collect()
    }

    #[test]
    fn source_flags_help_and_destination_count() {
        let Command::Help(help) = parse(&args(&["--help"])).unwrap() else {
            panic!("not help")
        };
        assert!(help.contains("Save a picture of an output to PNG, taken by the shell."));
        for part in ["--list", "--output", "--cursor", "[file]"] {
            assert!(help.contains(part), "{part}: {help}");
        }
        assert_eq!(
            parse(&args(&["--list", "extra", "positional"])).unwrap(),
            Command::List
        );
        assert_eq!(
            parse(&args(&["--output=eDP-1", "--cursor", "picture.png"])).unwrap(),
            Command::Capture {
                output: "eDP-1".into(),
                cursor: true,
                destination: "picture.png".into()
            }
        );
        assert_eq!(
            parse(&args(&["picture.png"])).unwrap(),
            Command::Capture {
                output: String::new(),
                cursor: false,
                destination: "picture.png".into()
            }
        );
        assert_eq!(
            parse(&args(&[])).unwrap_err(),
            "Specify one destination PNG file"
        );
        assert_eq!(
            parse(&args(&["one", "two"])).unwrap_err(),
            "Specify one destination PNG file"
        );
        assert!(
            parse(&args(&["--output"]))
                .unwrap_err()
                .contains("Missing value")
        );
        assert!(
            parse(&args(&["--unknown"]))
                .unwrap_err()
                .contains("Unknown option")
        );
    }

    #[derive(Default)]
    struct MockOutputs {
        binds: Vec<(String, u32)>,
    }
    use wayland_server::{
        Client, DataInit, Dispatch as ServerDispatch, Display, DisplayHandle, GlobalDispatch, New,
        Resource, protocol::wl_output as server_output,
    };
    impl GlobalDispatch<server_output::WlOutput, String> for MockOutputs {
        fn bind(
            state: &mut Self,
            _: &DisplayHandle,
            _: &Client,
            resource: New<server_output::WlOutput>,
            name: &String,
            init: &mut DataInit<'_, Self>,
        ) {
            let output = init.init(resource, ());
            state.binds.push((name.clone(), output.version()));
            if output.version() >= 4 {
                output.name(name.clone());
            }
            if output.version() >= 2 {
                output.done();
            }
        }
    }
    impl ServerDispatch<server_output::WlOutput, ()> for MockOutputs {
        fn request(
            _: &mut Self,
            _: &Client,
            _: &server_output::WlOutput,
            _: server_output::Request,
            _: &(),
            _: &DisplayHandle,
            _: &mut DataInit<'_, Self>,
        ) {
        }
    }

    #[test]
    fn list_native_output_names_from_two_roundtrips_only() {
        let (server_socket, client_socket) = UnixStream::pair().unwrap();
        let mut display = Display::<MockOutputs>::new().unwrap();
        let mut handle = display.handle();
        handle
            .create_global::<MockOutputs, server_output::WlOutput, _>(4, "eDP-fixture".to_owned());
        handle
            .create_global::<MockOutputs, server_output::WlOutput, _>(3, "old-fixture".to_owned());
        handle
            .create_global::<MockOutputs, server_output::WlOutput, _>(4, "HDMI-fixture".to_owned());
        handle.insert_client(server_socket, Arc::new(())).unwrap();
        let (tx, rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            let connection = WaylandConnection::from_socket(client_socket).unwrap();
            let mut out = Vec::new();
            let result = list_outputs(&connection, &mut out);
            tx.send((result, String::from_utf8(out).unwrap())).unwrap();
        });
        let mut state = MockOutputs::default();
        let deadline = Instant::now() + Duration::from_secs(5);
        let (result, names) = loop {
            if let Ok(v) = rx.try_recv() {
                break v;
            }
            display.dispatch_clients(&mut state).unwrap();
            display.flush_clients().unwrap();
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        };
        worker.join().unwrap();
        result.unwrap();
        assert_eq!(names, "eDP-fixture\n\nHDMI-fixture\n");
        assert_eq!(
            state.binds,
            vec![
                ("eDP-fixture".into(), 4),
                ("old-fixture".into(), 3),
                ("HDMI-fixture".into(), 4)
            ]
        );
    }

    struct Ready;
    #[zbus::interface(name = "org.lawn.ScreenshotCliFixture")]
    impl Ready {
        fn ping(&self) {}
    }
    struct Malformed;
    #[zbus::interface(name = "org.cutefish.Screenshot")]
    impl Malformed {
        #[zbus(name = "captureOutput")]
        fn capture_output(&self, _output: String, _cursor: bool) -> String {
            "wrong type".into()
        }
    }
    fn peers(malformed: bool) -> (Connection, Connection) {
        async_io::block_on(async {
            let (a, b) = Channel::pair();
            let guid = Guid::generate();
            let mut builder = Builder::authenticated_socket(a, guid.clone())
                .unwrap()
                .p2p()
                .unique_name(":1.10")
                .unwrap()
                .serve_at("/org/lawn/ScreenshotCliFixture", Ready)
                .unwrap();
            if malformed {
                builder = builder.serve_at(PATH, Malformed).unwrap();
            }
            let host = builder.build().await.unwrap();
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
    type Done = Box<dyn FnOnce(Result<Vec<u8>, String>)>;
    struct FixtureBackend {
        calls: RefCell<Vec<(String, bool)>>,
        pending: RefCell<Option<Done>>,
        png: Vec<u8>,
    }
    impl FixtureBackend {
        fn new() -> Rc<Self> {
            let mut bitmap = Bitmap::new(3, 2, Format::Argb32Premultiplied);
            bitmap.fill(0xff336699);
            Rc::new(Self {
                calls: Default::default(),
                pending: Default::default(),
                png: bitmap.encode_png().unwrap(),
            })
        }
    }
    impl ScreenshotBackend for FixtureBackend {
        fn recording(&self) -> bool {
            false
        }
        fn take_screenshot(&self, _: bool) {
            panic!("not captureOutput");
        }
        fn take_partial_screenshot(&self, _: bool) {
            panic!("not captureOutput");
        }
        fn start_capture_mode(&self) {
            panic!("not captureOutput");
        }
        fn stop_recording(&self) {
            panic!("not captureOutput");
        }
        fn capture_output(&self, output: String, cursor: bool, done: Done) {
            self.calls.borrow_mut().push((output.clone(), cursor));
            match output.as_str() {
                "" | "eDP-fixture" => done(Ok(self.png.clone())),
                "empty" => done(Ok(vec![])),
                "pending" => {
                    assert!(self.pending.replace(Some(done)).is_none());
                }
                _ => done(Err(
                    "Select an output with --output NAME; use --list to see names".into(),
                )),
            }
        }
    }
    struct PeerFixture {
        main: MainLoop,
        _service: Rc<ScreenshotService>,
        backend: Rc<FixtureBackend>,
        client: Connection,
        allow: Rc<Cell<bool>>,
        directory: file::TemporaryDirectory,
    }
    impl PeerFixture {
        fn new() -> Self {
            let main = MainLoop::new().unwrap();
            let (host, client) = peers(false);
            let backend = FixtureBackend::new();
            let allow = Rc::new(Cell::new(true));
            let a = allow.clone();
            let service = ScreenshotService::new(
                main.event_loop(),
                backend.clone(),
                host,
                Rc::new(|sender| sender == ":1.11"),
                Rc::new(move || a.get()),
                Rc::new(|| 0),
            );
            assert!(service.register());
            let directory =
                file::temporary_directory(std::env::temp_dir(), "lawn-screenshot-cli-").unwrap();
            Self {
                main,
                _service: service,
                backend,
                client,
                allow,
                directory,
            }
        }
        fn run(&self, command: Command, timeout: Duration) -> Result<(), String> {
            let Command::Capture {
                output,
                cursor,
                destination,
            } = command
            else {
                panic!("fixture expects capture")
            };
            let peer = self.client.clone();
            let (tx, rx) = mpsc::channel();
            let worker = thread::spawn(move || {
                tx.send(async_io::block_on(capture_from(
                    &peer,
                    ":1.10",
                    &output,
                    cursor,
                    &destination,
                    timeout,
                )))
                .unwrap();
            });
            let deadline = Instant::now() + Duration::from_secs(6);
            let result = loop {
                if let Ok(r) = rx.try_recv() {
                    break r;
                }
                self.main.event_loop().dispatch().unwrap();
                assert!(Instant::now() < deadline);
                thread::sleep(Duration::from_millis(1));
            };
            worker.join().unwrap();
            result
        }
        fn cmd(&self, output: &str, cursor: bool, name: &str) -> Command {
            Command::Capture {
                output: output.into(),
                cursor,
                destination: self.directory.path().join(name),
            }
        }
    }

    #[test]
    fn source_cli_gets_picture_from_shell_and_preserves_wire_flags() {
        let f = PeerFixture::new();
        let path = f.directory.path().join("screen.png");
        std::fs::write(&path, b"old fixture content").unwrap();
        let command = parse(&args(&["--cursor", path.to_str().unwrap()])).unwrap();
        f.run(command, CAPTURE_TIMEOUT).unwrap();
        assert_eq!(&*f.backend.calls.borrow(), &[("".into(), true)]);
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(bytes, f.backend.png);
        let bitmap = Bitmap::decode(&bytes);
        assert_eq!(bitmap.size(), Size::new(3, 2));
        assert_eq!(bitmap.pixel(0, 0), 0xff336699);
        let missing = f.directory.path().join("missing.png");
        let command = parse(&args(&["--output", "HDMI-9", missing.to_str().unwrap()])).unwrap();
        assert_eq!(
            f.run(command, CAPTURE_TIMEOUT).unwrap_err(),
            "Select an output with --output NAME; use --list to see names"
        );
        assert!(!missing.exists());
        assert_eq!(
            &*f.backend.calls.borrow(),
            &[("".into(), true), ("HDMI-9".into(), false)]
        );
    }

    #[test]
    fn denied_empty_timeout_and_unwritable_destinations_do_not_publish_picture() {
        let f = PeerFixture::new();
        let empty = f.directory.path().join("empty.png");
        std::fs::write(&empty, b"existing").unwrap();
        assert_eq!(
            f.run(f.cmd("empty", false, "empty.png"), CAPTURE_TIMEOUT)
                .unwrap_err(),
            "The shell sent no picture"
        );
        assert_eq!(std::fs::read(&empty).unwrap(), b"existing");
        f.allow.set(false);
        let previous = f.backend.calls.borrow().len();
        assert_eq!(
            f.run(f.cmd("eDP-fixture", false, "blocked.png"), CAPTURE_TIMEOUT)
                .unwrap_err(),
            "Capture access denied"
        );
        assert!(!f.directory.path().join("blocked.png").exists());
        assert_eq!(f.backend.calls.borrow().len(), previous);
        f.allow.set(true);
        assert_eq!(
            f.run(
                f.cmd("pending", false, "timeout.png"),
                Duration::from_millis(80)
            )
            .unwrap_err(),
            "Method call timed out"
        );
        assert!(!f.directory.path().join("timeout.png").exists());
        let callback = f.backend.pending.take().expect("fixture request pending");
        callback(Ok(f.backend.png.clone()));
        assert!(!f.directory.path().join("timeout.png").exists());
        let unusable = f.directory.path().join("dir.png");
        std::fs::create_dir(&unusable).unwrap();
        assert_eq!(
            f.run(f.cmd("eDP-fixture", false, "dir.png"), CAPTURE_TIMEOUT)
                .unwrap_err(),
            "Cannot save PNG"
        );
        assert!(unusable.is_dir());
    }

    #[test]
    fn malformed_success_wire_reply_is_not_a_picture() {
        let (_host, peer) = peers(true);
        let directory =
            file::temporary_directory(std::env::temp_dir(), "lawn-screenshot-malformed-").unwrap();
        let path = directory.path().join("wrong.png");
        assert_eq!(
            async_io::block_on(capture_from(
                &peer,
                ":1.10",
                "fixture",
                false,
                &path,
                CAPTURE_TIMEOUT
            ))
            .unwrap_err(),
            "The shell sent no picture"
        );
        assert!(!path.exists());
    }
}
