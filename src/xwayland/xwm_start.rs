// Copyright 2017 The ChromiumOS Authors
// Copyright 2021 The ChromiumOS Authors
// Use of this source code is governed by the BSD license in LICENSE.sommelier.
// Upstream: chromiumos/platform2/vm_tools/sommelier/{sommelier,sommelier-window}.cc
// Revision: aa8a57908bdcff297e229679dc3240b1b108f57e
//! Dedicated Xwm::start worker: only this thread blocks on X setup/extensions.
use super::{root_cursor::find_cursor_format, xwm_replies::NativeConnection};
use crate::ipc::local_dispatch::LocalEndpoint;
use lawn_toolkit::base::event_loop::EventLoop;
use std::{cell::RefCell, io, net::Shutdown, os::unix::net::UnixStream, rc::Rc, thread};
use x11rb::{
    connection::{Connection, RequestConnection},
    protocol::{composite, res, shape, sync, xfixes},
};
#[derive(Debug, PartialEq, Eq)]
pub struct Capabilities {
    pub root: u32,
    pub cursor_format: u32,
    pub shape_event: u8,
    pub sync_event: u8,
    pub client_pids: bool,
    pub xfixes_event: u8,
}
pub struct Connected {
    pub native: NativeConnection,
    pub capabilities: Capabilities,
}
fn probe(stream: UnixStream) -> io::Result<Connected> {
    let native = NativeConnection::connect(stream)?;
    let c = native.wire();
    let root = c.setup().roots.first().map(|r| r.root);
    let ext = |name| c.extension_information(name).ok().flatten();
    let comp = ext(composite::X11_EXTENSION_NAME).is_some();
    let cursor_format = find_cursor_format(c);
    let shape_event = ext(shape::X11_EXTENSION_NAME).map_or(0, |s| s.first_event);
    let sync_event = ext(sync::X11_EXTENSION_NAME).map_or(0, |s| {
        if let Ok(q) = sync::initialize(c, 3, 1) {
            let _ = q.reply();
        }
        s.first_event
    });
    let client_pids = ext(res::X11_EXTENSION_NAME).is_some()
        && res::query_version(c, 1, 2)
            .ok()
            .and_then(|q| q.reply().ok())
            .is_some_and(|r| r.server_major > 1 || r.server_major == 1 && r.server_minor >= 2);
    let fixes = ext(xfixes::X11_EXTENSION_NAME);
    let (Some(root), true, Some(fixes)) = (root, comp, fixes) else {
        return Err(io::Error::other(
            "XWM requires a root, Composite and XFixes",
        ));
    };
    let version = xfixes::query_version(c, 5, 0)
        .map_err(io::Error::other)?
        .reply()
        .map_err(io::Error::other)?;
    if version.major_version < 2 {
        return Err(io::Error::other("XWM requires XFixes 2 or newer"));
    }
    Ok(Connected {
        native,
        capabilities: Capabilities {
            root,
            cursor_format,
            shape_event,
            sync_event,
            client_pids,
            xfixes_event: fixes.first_event,
        },
    })
}
/// Holds the source shutdown FD so destructor can interrupt even an unfinished
/// XCB handshake. LocalEndpoint delivers only to the original owning loop.
pub struct Startup {
    shutdown: RefCell<Option<UnixStream>>,
    worker: RefCell<Option<thread::JoinHandle<()>>>,
    endpoint: RefCell<Option<LocalEndpoint<Self>>>,
    initialized: RefCell<Option<Box<dyn FnOnce(io::Result<Connected>)>>>,
}
impl Startup {
    pub fn start(
        fd: UnixStream,
        ev: &EventLoop,
        done: impl FnOnce(io::Result<Connected>) + 'static,
    ) -> io::Result<Rc<Self>> {
        let shutdown = fd.try_clone()?;
        let this = Rc::new(Self {
            shutdown: RefCell::new(Some(shutdown)),
            worker: Default::default(),
            endpoint: Default::default(),
            initialized: RefCell::new(Some(Box::new(done))),
        });
        let endpoint = LocalEndpoint::register(&this, ev);
        let proxy = endpoint.proxy();
        *this.endpoint.borrow_mut() = Some(endpoint);
        *this.worker.borrow_mut() = Some(thread::Builder::new().name("xwm-setup".into()).spawn(
            move || {
                let result = probe(fd);
                proxy.post(move |owner| {
                    let worker = owner.worker.borrow_mut().take();
                    if let Some(worker) = worker {
                        let _ = worker.join();
                    }
                    owner.shutdown.borrow_mut().take(); // the live XCB owner now controls the socket
                    let done = owner.initialized.borrow_mut().take();
                    if let Some(done) = done {
                        done(result);
                    }
                });
            },
        )?);
        Ok(this)
    }
}
impl Drop for Startup {
    fn drop(&mut self) {
        self.endpoint.get_mut().take();
        if let Some(fd) = self.shutdown.get_mut().take() {
            let _ = fd.shutdown(Shutdown::Both);
        }
        if let Some(worker) = self.worker.get_mut().take() {
            let _ = worker.join();
        }
    }
}
