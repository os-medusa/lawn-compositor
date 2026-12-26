// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
#![allow(non_snake_case)] // preserve source D-Bus member/argument names
use crate::ipc::local_dispatch::{LocalEndpoint, LocalProxy};
use lawn_toolkit::base::{
    dbus::{Connection, MethodCall, Object},
    event_loop::EventLoop,
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    fmt,
    rc::{Rc, Weak},
};
use zbus::{message::Header, names::ErrorName};
pub const SERVICE: &str = "org.cutefish.Screenshot";
pub const PATH: &str = "/Screenshot";
pub const FAILED: &str = "org.cutefish.Screenshot.Error.Failed";
pub const DENIED: &str = "org.freedesktop.DBus.Error.AccessDenied";
#[derive(Clone, Debug)]
pub struct CaptureError {
    name: &'static str,
    message: String,
}
impl CaptureError {
    fn failed(message: impl Into<String>) -> Self {
        Self {
            name: FAILED,
            message: message.into(),
        }
    }
    fn denied() -> Self {
        Self {
            name: DENIED,
            message: "Capture access denied".into(),
        }
    }
}
impl fmt::Display for CaptureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.name, self.message)
    }
}
impl std::error::Error for CaptureError {}
impl zbus::DBusError for CaptureError {
    fn create_reply(&self, call: &Header<'_>) -> zbus::Result<zbus::Message> {
        zbus::Message::error(call, self.name())?.build(&(self.message.as_str(),))
    }
    fn name(&self) -> ErrorName<'_> {
        ErrorName::try_from(self.name).expect("source error name")
    }
    fn description(&self) -> Option<&str> {
        Some(&self.message)
    }
}
type Result<T> = std::result::Result<T, CaptureError>;
/// The original ScreenCapture owner supplies its fully integrated UI/grabber,
/// file/clipboard/notification/recording callbacks. Construction and export
/// never install a partial capture backend or invoke a system action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScreenshotAction {
    FullScreen,
    PartialScreen,
    CaptureMode,
    StopRecording,
}
pub trait ScreenshotBackend {
    fn supports_action(&self, _action: ScreenshotAction) -> bool {
        true
    }
    fn recording(&self) -> bool;
    fn take_screenshot(&self, to_clipboard: bool);
    fn take_partial_screenshot(&self, to_clipboard: bool);
    fn start_capture_mode(&self);
    fn stop_recording(&self);
    fn capture_output(
        &self,
        output: String,
        cursor: bool,
        done: Box<dyn FnOnce(std::result::Result<Vec<u8>, String>)>,
    );
}
type Reply = MethodCall;
pub struct ScreenshotService {
    backend: Rc<dyn ScreenshotBackend>,
    connection: Connection,
    authorize: Rc<dyn Fn(&str) -> bool>,
    allowed: Rc<dyn Fn() -> bool>,
    epoch: Rc<dyn Fn() -> u64>,
    endpoint: RefCell<Option<LocalEndpoint<Self>>>,
    object: RefCell<Option<Object<OwnerReply>>>,
    pending: RefCell<BTreeMap<u64, Reply>>,
    next: Cell<u64>,
    this: Weak<Self>,
}
impl ScreenshotService {
    pub fn new(
        ev: &EventLoop,
        backend: Rc<dyn ScreenshotBackend>,
        connection: Connection,
        authorize: Rc<dyn Fn(&str) -> bool>,
        allowed: Rc<dyn Fn() -> bool>,
        epoch: Rc<dyn Fn() -> u64>,
    ) -> Rc<Self> {
        let this = Rc::new_cyclic(|w| Self {
            backend,
            connection,
            authorize,
            allowed,
            epoch,
            endpoint: Default::default(),
            object: Default::default(),
            pending: Default::default(),
            next: Cell::new(1),
            this: w.clone(),
        });
        this.endpoint
            .replace(Some(LocalEndpoint::register(&this, ev)));
        this
    }
    pub fn register(&self) -> bool {
        if self.object.borrow().is_some() {
            return true;
        }
        let wire = Wire {
            local: self.endpoint.borrow().as_ref().unwrap().proxy(),
        };
        let Ok(object) =
            async_io::block_on(Object::publish(&self.connection, PATH, OwnerReply(wire)))
        else {
            return false;
        };
        if !async_io::block_on(self.connection.request_name(SERVICE)).unwrap_or(false) {
            let _ = async_io::block_on(object.unpublish());
            return false;
        }
        self.object.replace(Some(object));
        true
    }
    fn authorize(&self, sender: &str) -> Result<()> {
        if (self.authorize)(sender) && (self.allowed)() {
            Ok(())
        } else {
            Err(CaptureError::denied())
        }
    }
    fn action(
        &self,
        sender: &str,
        kind: ScreenshotAction,
        action: impl FnOnce(&dyn ScreenshotBackend),
    ) -> Result<()> {
        self.authorize(sender)?;
        if !self.backend.supports_action(kind) {
            return Err(CaptureError::failed("This screenshot mode is unavailable."));
        }
        action(self.backend.as_ref());
        Ok(())
    }
    fn send_reply(call: MethodCall, result: Result<Vec<u8>>) {
        match result {
            Ok(png) => {
                let _ = async_io::block_on(call.reply(&png));
            }
            Err(error) => {
                let _ = async_io::block_on(call.reply_error(error.name, &error.message));
            }
        }
    }
    fn capture(&self, sender: String, output: String, cursor: bool, reply: Reply) {
        if let Err(error) = self.authorize(&sender) {
            Self::send_reply(reply, Err(error));
            return;
        }
        let epoch = (self.epoch)();
        let id = self.next.get();
        self.next.set(id.wrapping_add(1));
        self.pending.borrow_mut().insert(id, reply);
        let weak = self.this.clone();
        self.backend.capture_output(
            output,
            cursor,
            Box::new(move |result| {
                let Some(s) = weak.upgrade() else { return };
                let call = s.pending.borrow_mut().remove(&id);
                if let Some(call) = call {
                    let result = if s.authorize(&sender).is_ok() && (s.epoch)() == epoch {
                        result.map_err(CaptureError::failed)
                    } else {
                        Err(CaptureError::denied())
                    };
                    // Exact source order: authorization and wire send happen on
                    // the compositor's owner loop without yielding to a pending
                    // lock transition or a different worker's reply queue.
                    Self::send_reply(call, result);
                }
            }),
        );
    }
}
impl Drop for ScreenshotService {
    fn drop(&mut self) {
        for (_, call) in self.pending.take() {
            Self::send_reply(call, Err(unavailable()));
        }
        if let Some(o) = self.object.take() {
            let _ = async_io::block_on(self.connection.release_name(SERVICE));
            let _ = async_io::block_on(o.unpublish());
        }
    }
}
fn unavailable() -> CaptureError {
    CaptureError::failed("The screen could not be captured.")
}
fn caller(header: &Header<'_>) -> Result<String> {
    header
        .sender()
        .map(|s| s.as_str().to_owned())
        .ok_or_else(CaptureError::denied)
}
struct Wire {
    local: LocalProxy<ScreenshotService>,
}
#[zbus::interface(name = "org.cutefish.Screenshot")]
impl Wire {
    #[zbus(property, name = "recording")]
    async fn recording(&self) -> bool {
        self.local
            .call(|s| s.backend.recording())
            .await
            .unwrap_or(false)
    }
    #[zbus(name = "takeScreenshot")]
    async fn take_screenshot(
        &self,
        toClipboard: bool,
        #[zbus(header)] h: Header<'_>,
    ) -> Result<()> {
        let sender = caller(&h)?;
        self.local
            .call(move |s| {
                s.action(&sender, ScreenshotAction::FullScreen, |b| {
                    b.take_screenshot(toClipboard)
                })
            })
            .await
            .ok_or_else(unavailable)?
    }
    #[zbus(name = "takePartialScreenshot")]
    async fn take_partial_screenshot(
        &self,
        toClipboard: bool,
        #[zbus(header)] h: Header<'_>,
    ) -> Result<()> {
        let sender = caller(&h)?;
        self.local
            .call(move |s| {
                s.action(&sender, ScreenshotAction::PartialScreen, |b| {
                    b.take_partial_screenshot(toClipboard)
                })
            })
            .await
            .ok_or_else(unavailable)?
    }
    #[zbus(name = "startCaptureMode")]
    async fn start_capture_mode(&self, #[zbus(header)] h: Header<'_>) -> Result<()> {
        let sender = caller(&h)?;
        self.local
            .call(move |s| {
                s.action(&sender, ScreenshotAction::CaptureMode, |b| {
                    b.start_capture_mode()
                })
            })
            .await
            .ok_or_else(unavailable)?
    }
    #[zbus(name = "stopRecording")]
    async fn stop_recording(&self, #[zbus(header)] h: Header<'_>) -> Result<()> {
        let sender = caller(&h)?;
        self.local
            .call(move |s| {
                s.action(&sender, ScreenshotAction::StopRecording, |b| {
                    b.stop_recording()
                })
            })
            .await
            .ok_or_else(unavailable)?
    }
    #[zbus(name = "captureOutput", out_args("png"))]
    async fn capture_output(&self, output: String, cursor: bool) -> Result<Vec<u8>> {
        // The typed declaration defines the exact original introspection.
        // OwnerReply below handles the real method with a Toolkit MethodCall
        // because the result and gate must share the owner-loop boundary.
        let _ = (output, cursor);
        Err(unavailable())
    }
}
struct OwnerReply(Wire);
use zbus::{
    Message, ObjectServer,
    names::{InterfaceName, MemberName},
    object_server::{DispatchResult2, Interface, SignalEmitter},
    zvariant::{OwnedValue, Value},
};
#[zbus::export::async_trait::async_trait]
impl Interface for OwnerReply {
    fn name() -> InterfaceName<'static> {
        Wire::name()
    }
    async fn get(
        &self,
        p: &str,
        s: &ObjectServer,
        c: &zbus::Connection,
        h: Option<&Header<'_>>,
        e: &SignalEmitter<'_>,
    ) -> Option<zbus::fdo::Result<OwnedValue>> {
        self.0.get(p, s, c, h, e).await
    }
    async fn get_all(
        &self,
        s: &ObjectServer,
        c: &zbus::Connection,
        h: Option<&Header<'_>>,
        e: &SignalEmitter<'_>,
    ) -> zbus::fdo::Result<std::collections::HashMap<String, OwnedValue>> {
        self.0.get_all(s, c, h, e).await
    }
    async fn set_mut(
        &mut self,
        p: &str,
        v: &Value<'_>,
        s: &ObjectServer,
        c: &zbus::Connection,
        h: Option<&Header<'_>>,
        e: &SignalEmitter<'_>,
    ) -> Option<zbus::fdo::Result<()>> {
        self.0.set_mut(p, v, s, c, h, e).await
    }
    fn call<'a>(
        &'a self,
        s: &'a ObjectServer,
        c: &'a zbus::Connection,
        m: &'a Message,
        name: MemberName<'a>,
    ) -> DispatchResult2<'a> {
        if name.as_str() != "captureOutput" {
            return self.0.call(s, c, m, name);
        }
        let Ok(request) = MethodCall::new(Connection::from_native(c.clone()), m.clone()) else {
            return self.0.call(s, c, m, name);
        };
        let caller = caller(&m.header());
        let args = m.body().deserialize::<(String, bool)>();
        DispatchResult2::Async(Box::pin(async move {
            let Ok((output, cursor)) = args else {
                let _ = request
                    .reply_error(
                        "org.freedesktop.DBus.Error.InvalidArgs",
                        "Expected an output and a flag",
                    )
                    .await;
                return Ok(());
            };
            let Ok(caller) = caller else {
                let _ = request.reply_error(DENIED, "Capture access denied").await;
                return Ok(());
            };
            let call = request.clone();
            if self
                .0
                .local
                .call(move |s| s.capture(caller, output, cursor, call))
                .await
                .is_none()
            {
                let _ = request
                    .reply_error(FAILED, "The screen could not be captured.")
                    .await;
            }
            Ok(())
        }))
    }
    fn call_mut<'a>(
        &'a mut self,
        s: &'a ObjectServer,
        c: &'a zbus::Connection,
        m: &'a Message,
        name: MemberName<'a>,
    ) -> DispatchResult2<'a> {
        self.0.call_mut(s, c, m, name)
    }
    fn introspect_to_writer(&self, w: &mut dyn std::fmt::Write, n: usize) {
        self.0.introspect_to_writer(w, n)
    }
}
