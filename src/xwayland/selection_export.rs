// Copyright 2017 The ChromiumOS Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.sommelier file.
// Upstream: chromiumos/platform2/vm_tools/sommelier/sommelier.cc (selection handlers)
// Revision: aa8a57908bdcff297e229679dc3240b1b108f57e
//! The sending half of SelectionBridge::readPipe and notify.
use crate::clipboard::selection::create_selection_pipe;
use std::{io, os::fd::OwnedFd, rc::Rc};
use x11rb::{
    connection::Connection,
    errors::ConnectionError,
    protocol::xproto::{
        Atom, ConnectionExt as _, EventMask, PropMode, SELECTION_NOTIFY_EVENT,
        SelectionNotifyEvent, SelectionRequestEvent,
    },
    wrapper::ConnectionExt as _,
};
pub const CHUNK_SIZE: usize = 65536;
pub struct Outgoing {
    fd: Rc<OwnedFd>,
    request: SelectionRequestEvent,
    target: Atom,
    incr: Atom,
    pending: bool,
    incremental: bool,
    notified: bool,
    eof: bool,
    data: Vec<u8>,
}
pub enum WriteAction {
    WaitRead,
    WaitDelete,
    Finished,
    Failed,
}
trait Sink {
    type Error;
    fn announce(&mut self, r: &SelectionRequestEvent, incr: Atom) -> Result<(), Self::Error>;
    fn data(
        &mut self,
        r: &SelectionRequestEvent,
        target: Atom,
        bytes: &[u8],
    ) -> Result<(), Self::Error>;
    fn notify(&mut self, r: &SelectionRequestEvent, success: bool) -> Result<(), Self::Error>;
    fn flush(&mut self) -> Result<(), Self::Error>;
}
struct X11<'a, C>(&'a C);
impl<C: Connection> Sink for X11<'_, C> {
    type Error = ConnectionError;
    fn announce(&mut self, r: &SelectionRequestEvent, incr: Atom) -> Result<(), Self::Error> {
        self.0.change_property32(
            PropMode::REPLACE,
            r.requestor,
            r.property,
            incr,
            &[CHUNK_SIZE as u32],
        )?;
        Ok(())
    }
    fn data(
        &mut self,
        r: &SelectionRequestEvent,
        target: Atom,
        bytes: &[u8],
    ) -> Result<(), Self::Error> {
        self.0
            .change_property8(PropMode::REPLACE, r.requestor, r.property, target, bytes)?;
        Ok(())
    }
    fn notify(&mut self, r: &SelectionRequestEvent, success: bool) -> Result<(), Self::Error> {
        notify(self.0, r, success)
    }
    fn flush(&mut self) -> Result<(), Self::Error> {
        self.0.flush()
    }
}
pub fn notify(
    c: &impl Connection,
    r: &SelectionRequestEvent,
    success: bool,
) -> Result<(), ConnectionError> {
    let event = SelectionNotifyEvent {
        response_type: SELECTION_NOTIFY_EVENT,
        sequence: 0,
        requestor: r.requestor,
        selection: r.selection,
        target: r.target,
        time: r.time,
        property: if success { r.property } else { x11rb::NONE },
    };
    c.send_event(false, r.requestor, EventMask::NO_EVENT, event)?;
    c.flush()
}
impl Outgoing {
    /// Called after request() has checked owner, generation, MIME and limit. Give
    /// the write end to the actual Wayland DataSource; start the read watch only
    /// once the X requestor's event mask has been updated.
    pub fn new(
        mut r: SelectionRequestEvent,
        text: Atom,
        utf8: Atom,
        incr: Atom,
    ) -> io::Result<(Self, OwnedFd)> {
        if r.property == x11rb::NONE {
            r.property = r.target;
        }
        let target = if r.target == text { utf8 } else { r.target };
        let (fd, w) = create_selection_pipe()?;
        Ok((
            Self {
                fd: Rc::new(fd),
                request: r,
                target,
                incr,
                pending: false,
                incremental: false,
                notified: false,
                eof: false,
                data: vec![],
            },
            w,
        ))
    }
    pub fn fd(&self) -> &OwnedFd {
        &self.fd
    }
    pub(super) fn fd_handle(&self) -> Rc<OwnedFd> {
        self.fd.clone()
    }
    pub fn request(&self) -> &SelectionRequestEvent {
        &self.request
    }
    pub fn pending(&self) -> bool {
        self.pending
    }
    pub fn requestor_mask(previous: EventMask) -> EventMask {
        previous | EventMask::PROPERTY_CHANGE | EventMask::STRUCTURE_NOTIFY
    }
    pub fn deleted(&mut self) {
        self.pending = false;
    }
    pub fn read_pipe(&mut self, c: &impl Connection) -> Result<WriteAction, ConnectionError> {
        self.read_pipe_with(c, || {})
    }
    pub(super) fn read_pipe_with(
        &mut self,
        c: &impl Connection,
        progress: impl FnMut(),
    ) -> Result<WriteAction, ConnectionError> {
        self.advance_with(&mut X11(c), progress)
    }
    pub fn cancel(&self, c: &impl Connection) -> Result<(), ConnectionError> {
        if !self.notified {
            notify(c, &self.request, false)?;
        }
        c.flush()
    }
    #[cfg(test)]
    fn advance<S: Sink>(&mut self, sink: &mut S) -> Result<WriteAction, S::Error> {
        self.advance_with(sink, || {})
    }
    fn advance_with<S: Sink>(
        &mut self,
        sink: &mut S,
        mut progress: impl FnMut(),
    ) -> Result<WriteAction, S::Error> {
        if self.pending {
            return Ok(WriteAction::WaitDelete);
        }
        let mut buf = [0; 8192];
        while !self.eof && self.data.len() < CHUNK_SIZE {
            let count = (CHUNK_SIZE - self.data.len()).min(buf.len());
            match rustix::io::read(self.fd.as_ref(), &mut buf[..count]) {
                Ok(0) => {
                    self.eof = true;
                    progress();
                }
                Ok(n) => {
                    self.data.extend_from_slice(&buf[..n]);
                    progress();
                }
                Err(rustix::io::Errno::INTR) => continue,
                Err(rustix::io::Errno::AGAIN) => return Ok(WriteAction::WaitRead),
                Err(_) => {
                    if !self.notified {
                        sink.notify(&self.request, false)?;
                    }
                    sink.flush()?;
                    return Ok(WriteAction::Failed);
                }
            }
        }
        if !self.incremental && !self.eof {
            self.incremental = true;
            sink.announce(&self.request, self.incr)?;
            self.pending = true;
            self.notified = true;
            sink.notify(&self.request, true)?;
        } else {
            sink.data(&self.request, self.target, &self.data)?;
            let done = self.eof && (self.data.is_empty() || !self.incremental);
            self.data.clear();
            if !self.notified {
                self.notified = true;
                sink.notify(&self.request, true)?;
            }
            if done {
                sink.flush()?;
                return Ok(WriteAction::Finished);
            }
            self.pending = true;
        }
        sink.flush()?;
        Ok(WriteAction::WaitDelete)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs::File, io::Write, thread};
    use x11rb::protocol::xproto::SELECTION_REQUEST_EVENT;
    #[derive(Default)]
    struct Record {
        announced: Vec<Atom>,
        data: Vec<(Atom, Vec<u8>)>,
        notified: Vec<bool>,
    }
    impl Sink for Record {
        type Error = ();
        fn announce(&mut self, _: &SelectionRequestEvent, incr: Atom) -> Result<(), ()> {
            self.announced.push(incr);
            Ok(())
        }
        fn data(&mut self, _: &SelectionRequestEvent, atom: Atom, data: &[u8]) -> Result<(), ()> {
            self.data.push((atom, data.to_vec()));
            Ok(())
        }
        fn notify(&mut self, _: &SelectionRequestEvent, ok: bool) -> Result<(), ()> {
            self.notified.push(ok);
            Ok(())
        }
        fn flush(&mut self) -> Result<(), ()> {
            Ok(())
        }
    }
    fn request() -> SelectionRequestEvent {
        SelectionRequestEvent {
            response_type: SELECTION_REQUEST_EVENT,
            sequence: 0,
            time: 45,
            owner: 3,
            requestor: 4,
            selection: 5,
            target: 6,
            property: 0,
        }
    }
    #[test]
    fn direct_and_zero_byte_selections_use_utf8_and_notify_once() {
        for bytes in [&b""[..], &b"plain UTF-8"[..]] {
            let (mut out, w) = Outgoing::new(request(), 6, 7, 8).unwrap();
            assert_eq!(out.request.property, 6);
            let mut sink = Record::default();
            assert!(matches!(out.advance(&mut sink), Ok(WriteAction::WaitRead)));
            let mut f = File::from(w);
            f.write_all(bytes).unwrap();
            drop(f);
            assert!(matches!(out.advance(&mut sink), Ok(WriteAction::Finished)));
            assert!(sink.announced.is_empty());
            assert_eq!(sink.notified, vec![true]);
            assert_eq!(sink.data, vec![(7, bytes.to_vec())]);
        }
    }
    #[test]
    fn incremental_threshold_handshakes_and_zero_final_property() {
        for size in [CHUNK_SIZE, CHUNK_SIZE + 9, 2 * CHUNK_SIZE + 1] {
            let (mut out, w) = Outgoing::new(request(), 6, 7, 8).unwrap();
            let data = (0..size).map(|i| (i % 251) as u8).collect::<Vec<_>>();
            let payload = data.clone();
            let writer = thread::spawn(move || File::from(w).write_all(&payload).unwrap());
            let mut sink = Record::default();
            let end = std::time::Instant::now() + std::time::Duration::from_secs(3);
            loop {
                assert!(std::time::Instant::now() < end);
                match out.advance(&mut sink).unwrap() {
                    WriteAction::WaitRead => thread::yield_now(),
                    WriteAction::WaitDelete => {
                        assert!(matches!(
                            out.advance(&mut sink),
                            Ok(WriteAction::WaitDelete)
                        ));
                        out.deleted();
                    }
                    WriteAction::Finished => break,
                    WriteAction::Failed => panic!("outgoing pipe failed"),
                }
            }
            writer.join().unwrap();
            assert_eq!(sink.announced, vec![8]);
            assert_eq!(sink.notified, vec![true]);
            assert_eq!(sink.data.last(), Some(&(7, vec![])));
            assert_eq!(
                sink.data
                    .into_iter()
                    .flat_map(|(target, b)| {
                        assert_eq!(target, 7);
                        b
                    })
                    .collect::<Vec<_>>(),
                data
            );
        }
    }
}
