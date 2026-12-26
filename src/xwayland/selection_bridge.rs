// Copyright 2017 The ChromiumOS Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.sommelier file.
//
// Upstream: chromiumos/platform2/vm_tools/sommelier/sommelier.cc (selection handlers)
// Revision: aa8a57908bdcff297e229679dc3240b1b108f57e
//! X11 selection import/export target negotiation, the proxy DataSource and
//! the FD writer for readProperty/writePipe in src/xwayland/selection_bridge.cpp.
//! No blocking X11 reply waits on the compositor event loop. Callers supply
//! completed replies for the current source, never a newer owner's source.
use crate::clipboard::selection::{DataSource, DataSourceDelegate, SelectionController};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    os::fd::OwnedFd,
    rc::{Rc, Weak},
};
use x11rb::{
    connection::Connection,
    errors::ConnectionError,
    protocol::{
        xfixes::{ConnectionExt as _, SelectionEventMask},
        xproto::{Atom, AtomEnum, ConnectionExt as _, GetAtomNameReply, GetPropertyReply, Window},
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Clipboard,
    Primary,
    Dnd,
}
#[derive(Clone, Copy)]
pub struct Atoms {
    pub clipboard: Atom,
    pub clipboard_manager: Atom,
    pub targets: Atom,
    pub timestamp: Atom,
    pub utf8: Atom,
    pub text: Atom,
    pub incr: Atom,
    pub property: Atom,
    pub save_targets: Atom,
    pub xdnd: Atom,
}
pub const ATOM_NAMES: [&[u8]; 10] = [
    b"CLIPBOARD",
    b"CLIPBOARD_MANAGER",
    b"TARGETS",
    b"TIMESTAMP",
    b"UTF8_STRING",
    b"TEXT",
    b"INCR",
    b"_CUTEFISH_SELECTION",
    b"SAVE_TARGETS",
    b"XdndSelection",
];
impl Atoms {
    pub fn from_replies(ids: [Atom; 10]) -> Self {
        let [
            clipboard,
            clipboard_manager,
            targets,
            timestamp,
            utf8,
            text,
            incr,
            property,
            save_targets,
            xdnd,
        ] = ids;
        Self {
            clipboard,
            clipboard_manager,
            targets,
            timestamp,
            utf8,
            text,
            incr,
            property,
            save_targets,
            xdnd,
        }
    }
    pub fn selection(self, kind: Kind) -> Atom {
        match kind {
            Kind::Clipboard => self.clipboard,
            Kind::Primary => AtomEnum::PRIMARY.into(),
            Kind::Dnd => self.xdnd,
        }
    }
    /// The post-intern registration portion of start(). No synchronous X round trips.
    pub fn select_input(
        self,
        c: &impl Connection,
        kind: Kind,
        window: Window,
    ) -> Result<(), ConnectionError> {
        let mask = SelectionEventMask::SET_SELECTION_OWNER
            | SelectionEventMask::SELECTION_WINDOW_DESTROY
            | SelectionEventMask::SELECTION_CLIENT_CLOSE;
        c.xfixes_select_selection_input(window, self.selection(kind), mask)?;
        if kind == Kind::Clipboard {
            c.xfixes_select_selection_input(
                window,
                self.clipboard_manager,
                SelectionEventMask::SET_SELECTION_OWNER,
            )?;
            c.set_selection_owner(window, self.clipboard_manager, x11rb::CURRENT_TIME)?;
        }
        c.flush()
    }
    pub fn imported_targets(self, reply: &GetPropertyReply) -> Option<Vec<Atom>> {
        if reply.type_ != u32::from(AtomEnum::ATOM)
            || reply.format != 32
            || reply.value_len > 128
            || reply.bytes_after != 0
        {
            return None;
        }
        Some(
            reply
                .value32()?
                .filter(|a| *a != self.targets && *a != self.timestamp && *a != self.incr)
                .collect(),
        )
    }
    pub fn export_text_aliases(self, source: &DataSource, targets: &mut BTreeMap<Atom, Vec<u8>>) {
        let lower = b"text/plain;charset=utf-8".as_slice();
        let upper = b"text/plain;charset=UTF-8".as_slice();
        let plain = b"text/plain".as_slice();
        // Native MIME names remain opaque. Mirror the three explicit text
        // spellings already accepted on import, in canonical UTF-8 order.
        // Preserve the original lower/plain override of X aliases. When only
        // the newly accepted uppercase MIME exists, fill absent aliases but
        // do not overwrite a previously explicit UTF8_STRING/TEXT target.
        let Some(mime) = [lower, upper, plain]
            .into_iter()
            .find(|mime| source.supports(mime))
        else {
            return;
        };
        if source.supports(lower) || source.supports(plain) {
            targets.insert(self.utf8, mime.into());
            targets.insert(self.text, mime.into());
        } else {
            targets.entry(self.utf8).or_insert_with(|| mime.into());
            targets.entry(self.text).or_insert_with(|| mime.into());
        }
    }
}
pub type Receive = dyn Fn(Atom, OwnedFd, u64);
struct SourceDelegate {
    source: RefCell<Weak<DataSource>>,
    receive: Weak<Receive>,
    generation: u64,
    targets: RefCell<BTreeMap<Vec<u8>, Atom>>,
}
impl DataSourceDelegate for SourceDelegate {
    fn send(&self, mime: &[u8], fd: OwnedFd) {
        if !self.source.borrow().upgrade().is_some_and(|s| s.alive()) {
            return;
        }
        let atom = self.targets.borrow().get(mime).copied();
        if let (Some(atom), Some(receive)) = (atom, self.receive.upgrade()) {
            receive(atom, fd, self.generation);
        }
    }
}
pub struct ImportedSource {
    pub source: Rc<DataSource>,
    delegate: Rc<SourceDelegate>,
}
impl ImportedSource {
    pub(super) fn generation(&self) -> u64 {
        self.delegate.generation
    }
    pub(super) fn target(&self, mime: &[u8]) -> Option<Atom> {
        self.delegate.targets.borrow().get(mime).copied()
    }
    pub(super) fn targets(&self) -> BTreeMap<Vec<u8>, Atom> {
        self.delegate.targets.borrow().clone()
    }
    pub fn new(receive: &Rc<Receive>, generation: u64) -> Self {
        let delegate = Rc::new(SourceDelegate {
            source: RefCell::default(),
            receive: Rc::downgrade(receive),
            generation,
            targets: Default::default(),
        });
        let source = DataSource::new(delegate.clone());
        *delegate.source.borrow_mut() = Rc::downgrade(&source);
        Self { source, delegate }
    }
    pub fn atom_named(&self, atoms: Atoms, target: Atom, reply: &GetAtomNameReply) {
        let name = reply.name.as_slice();
        if matches!(
            name,
            b"MULTIPLE" | b"SAVE_TARGETS" | b"DELETE" | b"INSERT_SELECTION" | b"INSERT_PROPERTY"
        ) {
            return;
        }
        let mut targets = self.delegate.targets.borrow_mut();
        if self.source.offer(name) {
            targets.entry(name.into()).or_insert(target);
        }
        if target == atoms.utf8 || target == atoms.text {
            for mime in [
                b"text/plain;charset=utf-8".as_slice(),
                b"text/plain;charset=UTF-8",
                b"text/plain",
            ] {
                if target == atoms.utf8 || !self.source.supports(mime) {
                    self.source.offer(mime);
                    targets.insert(mime.to_vec(), target);
                }
            }
        }
    }
}

/// The current X owner's proxy and generation, as in discover/changed. All
/// async replies carry the generation or the identity of their originating
/// proxy. No old X client is cleared just because the Wayland selection is empty.
#[derive(Default)]
pub struct OwnerState {
    generation: std::cell::Cell<u64>,
    source: RefCell<Option<Rc<ImportedSource>>>,
    importing: std::cell::Cell<bool>,
    was_isolated: std::cell::Cell<bool>,
}
pub enum OwnerAction {
    Nothing,
    QueryOwner {
        generation: u64,
        unblocked: bool,
    },
    Export {
        generation: u64,
        source: Rc<DataSource>,
    },
}
#[derive(Eq, PartialEq, Debug)]
pub enum OwnerReply {
    Nothing,
    ClearOwnSelection,
    Discover,
}
impl OwnerState {
    pub(super) fn proxy(&self) -> Option<Rc<ImportedSource>> {
        self.source.borrow().clone()
    }
    pub(super) fn owner_gone(&self, ctl: &SelectionController) {
        // NONE can be the delayed completion of our own relinquish during
        // session isolation. If the Seat has already restored a native
        // source and there is no imported (or importing) proxy, NONE is
        // not a replacement source and must not invalidate its export.
        // Imported sources, including a pending TARGETS discovery, still
        // retire on external owner loss.
        if self.source.borrow().is_none() && ctl.source().is_some() {
            return;
        }
        self.next();
        self.retire(ctl);
    }
    pub(super) fn advance(&self) {
        self.next();
    }
    pub fn generation(&self) -> u64 {
        self.generation.get()
    }
    fn next(&self) -> u64 {
        let g = self.generation.get().wrapping_add(1);
        self.generation.set(g);
        g
    }
    fn while_importing<R>(&self, call: impl FnOnce() -> R) -> R {
        self.importing.set(true);
        let result = call();
        self.importing.set(false);
        result
    }
    fn remove_previous(&self, controller: &SelectionController) {
        let previous = self.source.borrow().clone();
        if let Some(s) = previous {
            self.while_importing(|| controller.source_destroyed(&s.source));
        }
    }
    /// discover() invalidates the last proxy even if the transfer limit has
    /// already been reached. Discovery's transport creates one window per request.
    pub fn discover(
        &self,
        controller: &SelectionController,
        receive: &Rc<Receive>,
        active_transfers: usize,
    ) -> Option<Rc<ImportedSource>> {
        let generation = self.next();
        self.remove_previous(controller);
        self.source.borrow_mut().take();
        if active_transfers >= 64 {
            return None;
        }
        let source = Rc::new(ImportedSource::new(receive, generation));
        *self.source.borrow_mut() = Some(source.clone());
        Some(source)
    }
    pub(super) fn is_proxy(&self, s: &Rc<DataSource>) -> bool {
        self.source
            .borrow()
            .as_ref()
            .is_some_and(|proxy| Rc::ptr_eq(s, &proxy.source))
    }
    pub(super) fn retire(&self, controller: &SelectionController) {
        self.remove_previous(controller);
        self.source.borrow_mut().take();
    }
    pub(super) fn is_current(&self, s: &Rc<ImportedSource>) -> bool {
        self.source
            .borrow()
            .as_ref()
            .is_some_and(|current| Rc::ptr_eq(s, current))
    }
    pub fn atom_named(
        &self,
        s: &Rc<ImportedSource>,
        a: Atoms,
        target: Atom,
        reply: &GetAtomNameReply,
    ) {
        if self.is_current(s) {
            s.atom_named(a, target, reply);
        }
    }
    pub fn install_if_current(
        &self,
        s: &Rc<ImportedSource>,
        controller: &SelectionController,
    ) -> bool {
        self.is_current(s) && self.while_importing(|| controller.set_source(Some(s.source.clone())))
    }
    /// cancel() performs finishSave/finish(active transfers) before inspecting
    /// the source, exactly as changed() does. Called after window registration.
    pub fn changed(
        &self,
        controller: &SelectionController,
        cancel: impl FnOnce(bool),
    ) -> OwnerAction {
        if self.importing.get() {
            return OwnerAction::Nothing;
        }
        let isolated = controller.is_isolated();
        let unblocked = self.was_isolated.replace(isolated) && !isolated;
        let generation = self.next();
        cancel(isolated);
        let mut source = controller.source();
        let previous = self.source.borrow().clone();
        if unblocked
            && source
                .as_ref()
                .zip(previous.as_ref())
                .is_some_and(|(s, proxy)| Rc::ptr_eq(s, &proxy.source))
        {
            self.remove_previous(controller);
            source = controller.source();
            if self.generation() != generation {
                return OwnerAction::Nothing;
            }
        }
        if !isolated {
            self.source.borrow_mut().take();
        }
        match source {
            Some(s) => OwnerAction::Export {
                generation,
                source: s,
            },
            None => OwnerAction::QueryOwner {
                generation,
                unblocked,
            },
        }
    }
    pub fn queried_owner(
        &self,
        generation: u64,
        unblocked: bool,
        reply: Option<Window>,
        window: Window,
    ) -> OwnerReply {
        if generation != self.generation() {
            return OwnerReply::Nothing;
        }
        match reply {
            Some(owner) if owner == window => OwnerReply::ClearOwnSelection,
            Some(owner) if owner != x11rb::NONE && unblocked => OwnerReply::Discover,
            _ => OwnerReply::Nothing,
        }
    }
    pub fn can_receive(
        &self,
        controller: &SelectionController,
        generation: u64,
        active_transfers: usize,
    ) -> bool {
        !controller.is_isolated() && self.generation() == generation && active_transfers < 64
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ReadAction {
    Finish(bool),
    DeleteProperty,
    WaitWritable,
    ReadProperty { offset: u32 },
}
/// One incoming conversion. The outer bridge owns the requestor window,
/// watch/timeout and generation. Offset always counts the original X property
/// in four-byte units, not the size of its transcoded output.
pub struct Incoming {
    fd: Rc<OwnedFd>,
    target: Atom,
    incremental: bool,
    data: Vec<u8>,
    offset: usize,
    more: bool,
    property_offset: u32,
}
impl Incoming {
    pub fn new(fd: OwnedFd, target: Atom) -> rustix::io::Result<Self> {
        use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
        fcntl_setfl(&fd, fcntl_getfl(&fd)? | OFlags::NONBLOCK)?;
        Ok(Self {
            fd: Rc::new(fd),
            target,
            incremental: false,
            data: vec![],
            offset: 0,
            more: false,
            property_offset: 0,
        })
    }
    pub fn read_property(&mut self, a: Atoms, r: Option<&GetPropertyReply>) -> ReadAction {
        self.read_property_with(a, r, || {})
    }
    pub(super) fn fd(&self) -> Rc<OwnedFd> {
        self.fd.clone()
    }
    pub(super) fn is_incremental(&self) -> bool {
        self.incremental
    }
    pub(super) fn has_data(&self) -> bool {
        !self.data.is_empty()
    }
    pub(super) fn read_property_with(
        &mut self,
        a: Atoms,
        r: Option<&GetPropertyReply>,
        progress: impl FnMut(),
    ) -> ReadAction {
        let Some(r) = r.filter(|r| r.type_ != x11rb::NONE) else {
            return ReadAction::Finish(false);
        };
        if r.type_ == a.incr && !self.incremental && r.format == 32 && r.value_len == 1 {
            self.incremental = true;
            return ReadAction::DeleteProperty;
        }
        if r.format != 8 {
            return ReadAction::Finish(false);
        }
        self.more = r.bytes_after != 0;
        self.property_offset = self
            .property_offset
            .wrapping_add(r.value.len().div_ceil(4) as u32);
        self.offset = 0;
        if self.target == a.text && r.type_ == u32::from(AtomEnum::STRING) {
            self.data = r
                .value
                .iter()
                .copied()
                .map(char::from)
                .collect::<String>()
                .into_bytes();
        } else {
            self.data.clone_from(&r.value);
        }
        if self.incremental && self.data.is_empty() {
            return ReadAction::Finish(true);
        }
        self.write_pipe_with(progress)
    }
    pub fn write_pipe(&mut self) -> ReadAction {
        self.write_pipe_with(|| {})
    }
    pub(super) fn write_pipe_with(&mut self, mut progress: impl FnMut()) -> ReadAction {
        while self.offset < self.data.len() {
            match rustix::io::write(self.fd.as_ref(), &self.data[self.offset..]) {
                Ok(0) => return ReadAction::Finish(false),
                Ok(n) => {
                    self.offset += n;
                    progress();
                }
                Err(rustix::io::Errno::INTR) => continue,
                Err(rustix::io::Errno::AGAIN) => return ReadAction::WaitWritable,
                Err(_) => return ReadAction::Finish(false),
            }
        }
        self.data.clear();
        if self.more {
            return ReadAction::ReadProperty {
                offset: self.property_offset,
            };
        }
        self.property_offset = 0;
        if self.incremental {
            ReadAction::DeleteProperty
        } else {
            ReadAction::Finish(true)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clipboard::selection::{SelectionController, create_selection_pipe};
    use std::{fs::File, io::Read};
    const IDS: [u32; 10] = [101, 102, 103, 104, 105, 106, 107, 108, 109, 110];
    fn prop(ty: Atom, format: u8, after: u32, data: &[u8]) -> GetPropertyReply {
        GetPropertyReply {
            type_: ty,
            format,
            sequence: 1,
            length: data.len().div_ceil(4) as u32,
            bytes_after: after,
            value_len: (data.len() * 8 / format as usize) as u32,
            value: data.into(),
        }
    }
    fn name(s: &[u8]) -> GetAtomNameReply {
        GetAtomNameReply {
            sequence: 1,
            length: s.len().div_ceil(4) as u32,
            name: s.into(),
        }
    }
    #[test]
    fn prefers_utf8_over_dead_mime_atoms_in_either_reply_order() {
        let a = Atoms::from_replies(IDS);
        for first in [true, false] {
            let got = Rc::new(RefCell::new(Vec::new()));
            let recorded = got.clone();
            let receive: Rc<Receive> = Rc::new(move |atom, fd, g| {
                assert_eq!(g, 33);
                recorded.borrow_mut().push(atom);
                // Fixture owner advertises MIME spellings but only converts UTF8_STRING.
                if atom == a.utf8 {
                    assert_eq!(rustix::io::write(&fd, b"actual X payload").unwrap(), 16);
                }
            });
            let s = ImportedSource::new(&receive, 33);
            if first {
                s.atom_named(a, a.utf8, &name(b"UTF8_STRING"));
            }
            s.atom_named(a, 150, &name(b"text/plain;charset=utf-8"));
            s.atom_named(a, 151, &name(b"text/plain;charset=UTF-8"));
            s.atom_named(a, a.text, &name(b"TEXT"));
            s.atom_named(a, 152, &name(b"text/plain"));
            s.atom_named(a, 153, &name(b"SAVE_TARGETS"));
            if !first {
                s.atom_named(a, a.utf8, &name(b"UTF8_STRING"));
            }
            assert!(!s.source.supports(b"SAVE_TARGETS"));
            let controller = SelectionController::new();
            controller.set_source(Some(s.source.clone()));
            let source = controller.source().unwrap();
            for mime in [
                b"text/plain".as_slice(),
                b"text/plain;charset=utf-8",
                b"text/plain;charset=UTF-8",
            ] {
                let (rd, wr) = create_selection_pipe().unwrap();
                source.send(mime, wr);
                let mut data = vec![];
                File::from(rd).read_to_end(&mut data).unwrap();
                assert_eq!(data, b"actual X payload");
            }
            assert_eq!(&*got.borrow(), &[a.utf8; 3]);
            let mut export = BTreeMap::new();
            a.export_text_aliases(&source, &mut export);
            assert_eq!(&export[&a.text], b"text/plain;charset=utf-8");
            source.invalidate();
            let (rd, wr) = create_selection_pipe().unwrap();
            source.send(b"text/plain", wr);
            assert_eq!(rustix::io::read(rd, &mut [0; 1]).unwrap(), 0);
            assert_eq!(got.borrow().len(), 3);
        }
    }
    #[test]
    fn targets_filters_protocol_types_and_rejects_truncation() {
        let a = Atoms::from_replies(IDS);
        let data = [a.targets, a.timestamp, a.incr, 420, a.utf8]
            .into_iter()
            .flat_map(u32::to_ne_bytes)
            .collect::<Vec<_>>();
        let good = prop(AtomEnum::ATOM.into(), 32, 0, &data);
        assert_eq!(a.imported_targets(&good), Some(vec![420, a.utf8]));
        assert!(
            a.imported_targets(&prop(AtomEnum::ATOM.into(), 32, 4, &data))
                .is_none()
        );
        assert!(
            a.imported_targets(&prop(AtomEnum::ATOM.into(), 8, 0, &data))
                .is_none()
        );
        assert!(
            a.imported_targets(&prop(AtomEnum::ATOM.into(), 32, 0, &vec![0; 129 * 4]))
                .is_none()
        );
    }
    #[test]
    fn incremental_latin1_offsets_and_terminator_use_original_property_bytes() {
        let a = Atoms::from_replies(IDS);
        let (rd, wr) = create_selection_pipe().unwrap();
        let mut t = Incoming::new(wr, a.text).unwrap();
        assert_eq!(
            t.read_property(a, Some(&prop(a.incr, 32, 0, &28u32.to_ne_bytes()))),
            ReadAction::DeleteProperty
        );
        assert_eq!(
            t.read_property(a, Some(&prop(AtomEnum::STRING.into(), 8, 2, &[0xbc; 4]))),
            ReadAction::ReadProperty { offset: 1 }
        );
        assert_eq!(
            t.read_property(a, Some(&prop(AtomEnum::STRING.into(), 8, 0, b"ok"))),
            ReadAction::DeleteProperty
        );
        assert_eq!(
            t.read_property(a, Some(&prop(AtomEnum::STRING.into(), 8, 0, b""))),
            ReadAction::Finish(true)
        );
        drop(t);
        let mut bytes = String::new();
        File::from(rd).read_to_string(&mut bytes).unwrap();
        assert_eq!(bytes, "¼¼¼¼ok");
    }
    #[test]
    fn regular_transfer_resumes_after_pipe_backpressure() {
        let a = Atoms::from_replies(IDS);
        let (rd, wr) = create_selection_pipe().unwrap();
        let capacity = rustix::pipe::fcntl_getpipe_size(&wr).unwrap();
        let payload = (0..capacity + 8192)
            .map(|n| (n % 251) as u8)
            .collect::<Vec<_>>();
        let mut t = Incoming::new(wr, a.utf8).unwrap();
        let mut action = t.read_property(a, Some(&prop(a.utf8, 8, 0, &payload)));
        assert_eq!(action, ReadAction::WaitWritable);
        let mut all = vec![];
        let mut buf = vec![0; capacity];
        while action == ReadAction::WaitWritable {
            let n = rustix::io::read(&rd, &mut buf[..]).unwrap();
            all.extend_from_slice(&buf[..n]);
            action = t.write_pipe();
        }
        assert_eq!(action, ReadAction::Finish(true));
        drop(t);
        File::from(rd).read_to_end(&mut all).unwrap();
        assert_eq!(all, payload);
    }
}

#[cfg(test)]
mod owner_tests {
    use super::*;
    #[test]
    fn owner_loss_retires_import_but_not_a_native_export() {
        let owner = OwnerState::default();
        let controller = SelectionController::new();
        let receive: Rc<Receive> = Rc::new(|_, _, _| {});
        let importing = owner.discover(&controller, &receive, 0).unwrap();
        let generation = owner.generation();
        owner.owner_gone(&controller);
        assert_ne!(owner.generation(), generation);
        assert!(!owner.install_if_current(&importing, &controller));

        let local = crate::clipboard::stored_source::StoredSource::new();
        let source = local.data_source();
        assert!(controller.set_source(Some(source.clone())));
        let OwnerAction::Export { generation, .. } = owner.changed(&controller, |_| {}) else {
            panic!("native source must export");
        };
        owner.owner_gone(&controller);
        assert_eq!(owner.generation(), generation);
        assert!(Rc::ptr_eq(&controller.source().unwrap(), &source));
    }

    #[test]
    fn isolation_cancels_and_rediscovery_never_exports_restored_proxy() {
        let owner = Rc::new(OwnerState::default());
        let controller = SelectionController::new();
        let receive: Rc<Receive> = Rc::new(|_, _, _| {});
        let first = owner.discover(&controller, &receive, 0).unwrap();
        let first_generation = owner.generation();
        assert!(owner.install_if_current(&first, &controller));
        assert!(owner.can_receive(&controller, first_generation, 0));
        controller.set_isolated(true);
        let OwnerAction::QueryOwner {
            generation: g1,
            unblocked: false,
        } = owner.changed(&controller, |isolated| assert!(isolated))
        else {
            panic!()
        };
        assert!(!owner.can_receive(&controller, first_generation, 0));
        assert_eq!(
            owner.queried_owner(g1, false, Some(12), 11),
            OwnerReply::Nothing
        );
        controller.set_isolated(false);
        assert!(Rc::ptr_eq(&controller.source().unwrap(), &first.source));
        let OwnerAction::QueryOwner {
            generation: g2,
            unblocked: true,
        } = owner.changed(&controller, |isolated| assert!(!isolated))
        else {
            panic!("stale X proxy must not be re-exported")
        };
        assert!(controller.source().is_none());
        assert_eq!(
            owner.queried_owner(g1, false, Some(11), 11),
            OwnerReply::Nothing
        );
        assert_eq!(
            owner.queried_owner(g2, true, Some(12), 11),
            OwnerReply::Discover
        );
        assert_eq!(
            owner.queried_owner(g2, true, Some(11), 11),
            OwnerReply::ClearOwnSelection
        );
        let current = owner.discover(&controller, &receive, 0).unwrap();
        assert!(!owner.install_if_current(&first, &controller));
        assert!(owner.install_if_current(&current, &controller));
        assert!(!owner.can_receive(&controller, first_generation, 0));
        assert!(!owner.can_receive(&controller, owner.generation(), 64));
        assert!(owner.can_receive(&controller, owner.generation(), 63));
    }
}
