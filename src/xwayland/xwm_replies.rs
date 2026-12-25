// Copyright 2017 The ChromiumOS Authors
// Copyright 2021 The ChromiumOS Authors
// Use of this source code is governed by the BSD license in LICENSE.sommelier.
// Upstream: chromiumos/platform2/vm_tools/sommelier/{sommelier,sommelier-window}.cc
// Revision: aa8a57908bdcff297e229679dc3240b1b108f57e
// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Port of Xwm::reply and the budgeted event/reply/queued-event phases of Xwm::drain in src/xwayland/xwm.cpp.
// libxcb owns the connection and wire buffers; x11rb owns protocol request serialization
// and reply parsing. Never call a blocking reply() on the compositor thread.
use libloading::Library;
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    ffi::c_void,
    io,
    os::fd::IntoRawFd,
    os::unix::net::UnixStream,
    ptr::{self, NonNull},
};
use x11rb::{
    connection::{Connection, RequestConnection},
    cookie::Cookie,
    errors::{ConnectionError, ParseError},
    protocol::{Event, xproto::GE_GENERIC_EVENT},
    x11_utils::TryParse,
    xcb_ffi::XCBConnection,
};
type Connect = unsafe extern "C" fn(libc::c_int, *mut c_void) -> *mut c_void;
type HasError = unsafe extern "C" fn(*mut c_void) -> libc::c_int;
type Disconnect = unsafe extern "C" fn(*mut c_void);
type Poll =
    unsafe extern "C" fn(*mut c_void, u64, *mut *mut c_void, *mut *mut c_void) -> libc::c_int;
type PollQueued = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
struct Api {
    poll_queued: PollQueued,
    connect: Connect,
    has_error: HasError,
    disconnect: Disconnect,
    poll: Poll,
    _library: Library,
}
impl Api {
    #[allow(unsafe_code)]
    fn load() -> io::Result<Self> {
        // SAFETY: standard Linux libxcb.so.1 ABI; all symbols below are
        // required, with C signatures from xcb.h/xcbext.h. Library outlives pointers.
        unsafe {
            let lib = Library::new("libxcb.so.1").map_err(io::Error::other)?;
            Ok(Self {
                poll_queued: *lib
                    .get(b"xcb_poll_for_queued_event\0")
                    .map_err(io::Error::other)?,
                connect: *lib.get(b"xcb_connect_to_fd\0").map_err(io::Error::other)?,
                has_error: *lib
                    .get(b"xcb_connection_has_error\0")
                    .map_err(io::Error::other)?,
                disconnect: *lib.get(b"xcb_disconnect\0").map_err(io::Error::other)?,
                poll: *lib
                    .get(b"xcb_poll_for_reply64\0")
                    .map_err(io::Error::other)?,
                _library: lib,
            })
        }
    }
}
struct Allocation(NonNull<c_void>);
impl Drop for Allocation {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        // SAFETY: libxcb returns caller-owned malloc allocations for replies, errors and events.
        unsafe { libc::free(self.0.as_ptr()) }
    }
}
impl Allocation {
    #[allow(unsafe_code)]
    fn event(&mut self, connection: &XCBConnection) -> Result<(Event, u32), ParseError> {
        // SAFETY: all libxcb events have 32 bytes of wire header, then a
        // full_sequence u32. For XGE only, libxcb allocates the complete wire
        // payload after that u32. Match x11rb XCBConnection::wrap_event,
        // using overlap-safe copy and exclusive allocation ownership.
        unsafe {
            let p = self.0.as_ptr().cast::<u8>();
            let seq = ptr::read_unaligned(p.add(32).cast::<u32>());
            let mut len = 32;
            if *p & 0x7f == GE_GENERIC_EVENT {
                let words = ptr::read_unaligned(p.add(4).cast::<u32>()) as usize;
                let n = words
                    .checked_mul(4)
                    .filter(|n| *n <= isize::MAX as usize - 36)
                    .ok_or(ParseError::ConversionFailed)?;
                ptr::copy(p.add(36), p.add(32), n);
                len += n;
            }
            connection
                .parse_event(std::slice::from_raw_parts(p, len))
                .map(|e| (e, seq))
        }
    }
    #[allow(unsafe_code)]
    fn reply(&self) -> Option<&[u8]> {
        // SAFETY: libxcb has received and allocated a complete standard X11
        // reply. Header is 32 bytes; length at byte 4 counts four-byte units
        // after that header. The slice never outlives this RAII allocation.
        unsafe {
            let p = self.0.as_ptr().cast::<u8>();
            let words = ptr::read_unaligned(p.add(4).cast::<u32>()) as usize;
            let len = words.checked_mul(4)?.checked_add(32)?;
            if len > isize::MAX as usize {
                return None;
            }
            Some(std::slice::from_raw_parts(p, len))
        }
    }
}
type Handler = Box<dyn FnOnce(Option<&[u8]>)>;
struct Pending {
    sequence: u64,
    handler: Handler,
}
pub struct ReplyPump {
    connection: XCBConnection,
    api: Api,
    queue: RefCell<VecDeque<Pending>>,
    draining: Cell<bool>,
    event_sequence: Cell<u32>,
}
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Drain {
    pub delivered: usize,
    pub reschedule: bool,
}
#[derive(Debug, Default, PartialEq, Eq)]
pub struct EventDrain {
    pub events: usize,
    pub replies: usize,
    pub queued: usize,
    /// The owning event loop schedules another invocation at zero delay.
    pub reschedule: bool,
}
struct Reset<'a>(&'a Cell<bool>);
impl Drop for Reset<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

pub struct NativeConnection {
    connection: XCBConnection,
    api: Api,
}
impl NativeConnection {
    /// Like upstream Xwm::start, perform this handshake off the compositor
    /// thread. Accept only the private, already-connected XWM socketpair end.
    #[allow(unsafe_code)]
    pub fn connect(stream: UnixStream) -> io::Result<Self> {
        let api = Api::load()?;
        // SAFETY: libxcb takes sole ownership of the fd even on connection
        // failure. No auth-info pointer is needed on the private WM channel.
        unsafe {
            let raw = (api.connect)(stream.into_raw_fd(), ptr::null_mut());
            let Some(raw) = NonNull::new(raw) else {
                return Err(io::Error::other("null XCB connection"));
            };
            let code = (api.has_error)(raw.as_ptr());
            if code != 0 {
                (api.disconnect)(raw.as_ptr());
                return Err(io::Error::other(format!("XCB connection error {code}")));
            }
            // On error x11rb disconnects before returning; on success its
            // XCBConnection owns one disconnect on drop.
            let connection = XCBConnection::from_raw_xcb_connection(raw.as_ptr(), true)
                .map_err(io::Error::other)?;
            Ok(Self { connection, api })
        }
    }
    pub(crate) fn wire(&self) -> &XCBConnection {
        &self.connection
    }
    pub fn into_pump(self) -> ReplyPump {
        ReplyPump {
            connection: self.connection,
            api: self.api,
            queue: Default::default(),
            draining: Cell::new(false),
            event_sequence: 0.into(),
        }
    }
}
impl ReplyPump {
    pub(super) fn event_sequence(&self) -> u32 {
        self.event_sequence.get()
    }
    pub fn connection(&self) -> &XCBConnection {
        &self.connection
    }
    pub fn pending(&self) -> usize {
        self.queue.borrow().len()
    }
    pub fn reply<R: TryParse + 'static>(
        &self,
        send: impl for<'c> FnOnce(
            &'c XCBConnection,
        ) -> Result<Cookie<'c, XCBConnection, R>, ConnectionError>,
        callback: impl FnOnce(Option<R>) + 'static,
    ) -> Result<(), ConnectionError> {
        self.reply_bytes(send, move |bytes| {
            callback(bytes.and_then(|buf| R::try_parse(buf).ok().map(|(r, _)| r)))
        })
    }
    /// A few XWM source replies have deliberately prefix-tolerant parsers.
    /// Use the same checked typed request, but hand that parser the libxcb-owned
    /// response for the duration of the callback only.
    pub(super) fn reply_bytes<R: TryParse + 'static>(
        &self,
        send: impl for<'c> FnOnce(
            &'c XCBConnection,
        ) -> Result<Cookie<'c, XCBConnection, R>, ConnectionError>,
        callback: impl FnOnce(Option<&[u8]>) + 'static,
    ) -> Result<(), ConnectionError> {
        let cookie = send(&self.connection)?;
        let sequence = cookie.sequence_number();
        // x11rb 0.13.2 Cookie contains only the borrow, sequence and PhantomData;
        // its normal Drop would discard this reply. Transfer it to the sole
        // libxcb polling owner instead. Dropping the connection frees any that
        // remain outstanding. No cookie owning file descriptors is accepted.
        std::mem::forget(cookie);
        self.queue.borrow_mut().push_back(Pending {
            sequence,
            handler: Box::new(callback),
        });
        Ok(())
    }
    fn enter(&self) -> Option<Reset<'_>> {
        if self.draining.replace(true) {
            None
        } else {
            Some(Reset(&self.draining))
        }
    }
    pub fn drain_replies(&self) -> Drain {
        let Some(_reset) = self.enter() else {
            return Drain::default();
        };
        self.replies()
    }
    /// Poll only libxcb's already-read event queue: reply polling and
    /// flushing may consume data from the fd without another readiness edge.
    #[allow(unsafe_code)]
    fn poll_queued(&self) -> Result<Option<(Event, u32)>, ConnectionError> {
        // SAFETY: the XCBConnection is live and owns this connection; non-null
        // results are transferred into Allocation, which frees exactly once.
        let raw = unsafe { (self.api.poll_queued)(self.connection.get_raw_xcb_connection()) };
        NonNull::new(raw)
            .map(|p| Allocation(p).event(&self.connection))
            .transpose()
            .map_err(Into::into)
    }
    /// Xwm::drain. The middle hook checks readiness and output/workarea changes.
    /// A returned connection error is terminal (disable the notifier); a
    /// saturated budget is rescheduled, never dispatched recursively.
    pub fn drain(
        &self,
        mut event: impl FnMut(&Event) -> Result<(), ConnectionError>,
        roots: impl FnOnce(),
    ) -> Result<EventDrain, ConnectionError> {
        let Some(_reset) = self.enter() else {
            return Ok(EventDrain::default());
        };
        let mut out = EventDrain::default();
        while out.events < 256 {
            let Some((e, seq)) = self.connection.poll_for_event_with_sequence()? else {
                break;
            };
            self.event_sequence.set(seq as u32);
            event(&e)?;
            out.events += 1;
        }
        let replies = self.replies();
        out.replies = replies.delivered;
        roots();
        while out.queued < 256 {
            self.connection.flush()?;
            let Some((e, seq)) = self.poll_queued()? else {
                break;
            };
            self.event_sequence.set(seq);
            event(&e)?;
            out.queued += 1;
        }
        out.reschedule = out.events == 256 || replies.reschedule || out.queued == 256;
        Ok(out)
    }
    #[allow(unsafe_code)]
    fn replies(&self) -> Drain {
        let mut n = 0;
        while n < 256 {
            let Some(seq) = self.queue.borrow().front().map(|p| p.sequence) else {
                break;
            };
            let mut reply = ptr::null_mut();
            let mut err = ptr::null_mut();
            // SAFETY: one owner, valid xcb_connection_t, sequence registered
            // above, and valid distinct out-pointers. This is a *nonblocking* poll.
            let available = unsafe {
                (self.api.poll)(
                    self.connection.get_raw_xcb_connection(),
                    seq,
                    &mut reply,
                    &mut err,
                )
            };
            let reply = NonNull::new(reply).map(Allocation);
            let _err = NonNull::new(err).map(Allocation);
            if available == 0 {
                break;
            }
            let entry = self
                .queue
                .borrow_mut()
                .pop_front()
                .expect("polled pending reply");
            (entry.handler)(reply.as_ref().and_then(Allocation::reply));
            n += 1;
        }
        Drain {
            delivered: n,
            reschedule: n == 256 && !self.queue.borrow().is_empty(),
        }
    }
}
