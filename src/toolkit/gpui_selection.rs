// SPDX-License-Identifier: BSD-3-Clause
//! Clipboard/PRIMARY for the compositor's embedded GPUI Platform. The Seat
//! controllers remain the selection owners. Only the current selection is
//! cached (not clipboard history); foreign data crosses the actual selection
//! pipe on the existing Toolkit loop. GPUI's synchronous API never pumps a
//! nested compositor dispatch or pretends data is ready before EOF.
use crate::{
    clipboard::{
        selection::{DataSource, DataSourceDelegate, SelectionController, create_selection_pipe},
        stored_source::StoredSource,
    },
    input::seat::Seat,
    session::{
        session_controller::{SessionController, SessionObserverId},
        session_state::{SessionObserver, SessionState},
    },
};
use gpui::{
    ClipboardEntry, ClipboardItem, ClipboardReadError, ExternalPaths, ForegroundExecutor, Image,
    ImageFormat, Task,
};
use lawn_toolkit::base::{event_loop::EventLoop, signal::Subscription, strings, timer::Timer, url};
use rustix::io::{Errno, read};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    os::{fd::OwnedFd, unix::ffi::OsStrExt},
    rc::{Rc, Weak},
    time::Duration,
};

// Source clipboard monitor's bound/deadline, independently for each current
// selection. No disk store or historical/restored entry is consulted here.
const MAX_ITEM_BYTES: usize = 16 * 1024 * 1024;
const READ_TIMEOUT: Duration = Duration::from_secs(2);
const READ_BUDGET: usize = 256 * 1024;
const WRITE_TEXT: [&[u8]; 3] = [b"text/plain;charset=utf-8", b"UTF8_STRING", b"text/plain"];
const READ_TEXT: [&[u8]; 6] = [
    b"text/plain;charset=utf-8",
    b"UTF8_STRING",
    b"text/plain;charset=UTF-8",
    b"text/plain",
    b"TEXT",
    b"STRING",
];
const URI_LIST: &[u8] = b"text/uri-list";
const IMAGES: [ImageFormat; 9] = [
    ImageFormat::Png,
    ImageFormat::Jpeg,
    ImageFormat::Webp,
    ImageFormat::Gif,
    ImageFormat::Svg,
    ImageFormat::Bmp,
    ImageFormat::Tiff,
    ImageFormat::Ico,
    ImageFormat::Pnm,
];
type ReadResult = Result<Option<ClipboardItem>, ClipboardReadError>;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    generation: u64,
    epoch: u64,
}
#[derive(Clone, Copy, PartialEq, Eq)]
struct Attempt {
    stamp: Stamp,
    number: u64,
}
#[derive(Clone, Copy)]
enum Decode {
    Utf8,
    Latin1,
    Image(ImageFormat),
    Paths,
}
struct Format {
    mime: Vec<u8>,
    decode: Decode,
}
fn formats(source: &DataSource) -> VecDeque<Format> {
    let offered = source.formats();
    let mut out = VecDeque::new();
    // Same GPUI text-before-image preference, including the source
    // compositor's legacy text aliases. Send the EXACT offered MIME bytes.
    for mime in READ_TEXT {
        if offered.iter().any(|name| name == mime) {
            out.push_back(Format {
                mime: mime.to_vec(),
                decode: if mime == b"STRING" {
                    Decode::Latin1
                } else {
                    Decode::Utf8
                },
            });
        }
    }
    for image in IMAGES {
        for mime in &offered {
            if std::str::from_utf8(mime)
                .ok()
                .and_then(ImageFormat::from_mime_type)
                == Some(image)
            {
                out.push_back(Format {
                    mime: mime.clone(),
                    decode: Decode::Image(image),
                });
            }
        }
    }
    if offered.iter().any(|name| name == URI_LIST) {
        out.push_back(Format {
            mime: URI_LIST.to_vec(),
            decode: Decode::Paths,
        });
    }
    out
}
fn decode(format: Decode, bytes: Vec<u8>) -> Option<ClipboardItem> {
    match format {
        // Native Linux GPUI normalizes CRLF on receiving text. The stored
        // source sends the caller's bytes unchanged, never a lossy conversion.
        Decode::Utf8 => String::from_utf8(bytes)
            .ok()
            .map(|text| ClipboardItem::new_string(text.replace("\r\n", "\n"))),
        Decode::Latin1 => Some(ClipboardItem::new_string(
            strings::latin1_to_utf8(&bytes).replace("\r\n", "\n"),
        )),
        Decode::Image(format) => {
            (!bytes.is_empty()).then(|| ClipboardItem::from(Image::from_bytes(format, bytes)))
        }
        Decode::Paths => {
            let text = std::str::from_utf8(&bytes).ok()?;
            let paths = ExternalPaths(
                url::parse_uri_list(text)
                    .into_iter()
                    .filter_map(url::to_local_file)
                    .filter(|p| !p.as_os_str().as_bytes().contains(&0))
                    .collect(),
            );
            (!paths.0.is_empty()).then(|| ClipboardItem {
                entries: vec![ClipboardEntry::ExternalPaths(paths)],
            })
        }
    }
}

struct PipeRead {
    format: Format,
    fd: OwnedFd,
    watch: u64,
    bytes: Vec<u8>,
}
struct Pending {
    formats: VecDeque<Format>,
    pipe: Option<PipeRead>,
    total: usize,
}
struct Slot {
    this: Weak<Self>,
    ev: Rc<EventLoop>,
    seat: Weak<Seat>,
    session: Weak<SessionController>,
    selection: Weak<SelectionController>,
    changed: RefCell<Subscription>,
    destroyed: RefCell<Subscription>,
    timer: Rc<Timer>,
    key: Cell<Option<Attempt>>,
    next: Cell<u64>,
    pending: RefCell<Option<Pending>>,
    ready: RefCell<Option<ReadResult>>,
    waiters: RefCell<Vec<async_channel::Sender<()>>>,
    stopped: Cell<bool>,
}
impl Slot {
    fn new(
        ev: &Rc<EventLoop>,
        seat: &Rc<Seat>,
        session: &Rc<SessionController>,
        selection: &Rc<SelectionController>,
    ) -> Rc<Self> {
        let me = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            ev: ev.clone(),
            seat: Rc::downgrade(seat),
            session: Rc::downgrade(session),
            selection: Rc::downgrade(selection),
            changed: Default::default(),
            destroyed: Default::default(),
            timer: Timer::new(ev),
            key: Cell::new(None),
            next: Cell::new(0),
            pending: Default::default(),
            ready: Default::default(),
            waiters: Default::default(),
            stopped: Cell::new(false),
        });
        me.timer.set_single_shot(true);
        let weak = me.this.clone();
        me.timer.on_timeout(move |_| {
            if let Some(me) = weak.upgrade() {
                let pending = me.pending.borrow().is_some();
                if let Some(key) = me.key.get()
                    && pending
                {
                    me.finish(key, Err(ClipboardReadError::Unavailable));
                }
            }
        });
        let weak = me.this.clone();
        *me.changed.borrow_mut() = selection.selection_changed.connect(move |()| {
            if let Some(me) = weak.upgrade() {
                me.ensure(false);
            }
        });
        let weak = me.this.clone();
        *me.destroyed.borrow_mut() = selection.destroyed.connect(move |()| {
            if let Some(me) = weak.upgrade() {
                me.shutdown();
            }
        });
        me
    }
    fn live(&self) -> Option<(Stamp, Option<Rc<DataSource>>)> {
        let (seat, session, selection) = (
            self.seat.upgrade()?,
            self.session.upgrade()?,
            self.selection.upgrade()?,
        );
        if self.stopped.get()
            || seat.was_shutdown()
            || !session.allows_supervised_shell()
            || selection.is_isolated()
        {
            return None;
        }
        let source = selection.source();
        if source.as_ref().is_some_and(|s| !s.alive()) {
            return None;
        }
        Some((
            Stamp {
                generation: selection.generation(),
                epoch: session.transition_epoch(),
            },
            source,
        ))
    }
    fn current(&self, key: Attempt) -> bool {
        self.key.get() == Some(key) && self.live().is_some_and(|(s, _)| s == key.stamp)
    }
    fn wake(&self) {
        let waiters = self.waiters.take();
        for waiter in waiters {
            let _ = waiter.try_send(());
        }
    }
    fn close_pending(&self) {
        self.timer.stop();
        if let Some(pending) = self.pending.take()
            && let Some(pipe) = pending.pipe
        {
            self.ev.unwatch(pipe.watch);
        }
    }
    fn cancel(&self) {
        self.key.set(None);
        self.ready.take();
        self.close_pending();
        self.wake();
    }
    fn finish(&self, key: Attempt, result: ReadResult) {
        if self.key.get() != Some(key) {
            return;
        }
        if !self.current(key) {
            self.cancel();
            return;
        }
        self.close_pending();
        self.ready.replace(Some(result));
        self.wake();
    }
    fn ensure(&self, retry: bool) -> Option<Attempt> {
        let Some((stamp, source)) = self.live() else {
            self.cancel();
            return None;
        };
        if let Some(key) = self.key.get()
            && key.stamp == stamp
            && !(retry
                && matches!(
                    self.ready.borrow().as_ref(),
                    Some(Err(ClipboardReadError::Unavailable))
                ))
        {
            return Some(key);
        }
        self.cancel();
        let number = self
            .next
            .get()
            .checked_add(1)
            .expect("GPUI selection attempt exhausted");
        self.next.set(number);
        let key = Attempt { stamp, number };
        self.key.set(Some(key));
        if let Some(source) = source {
            self.pending.replace(Some(Pending {
                formats: formats(&source),
                pipe: None,
                total: 0,
            }));
            if self.timer.start_with(READ_TIMEOUT).is_err() {
                self.finish(key, Err(ClipboardReadError::Unavailable));
            } else {
                // Selection signals can run during native protocol/source
                // cancellation. Defer transfer issuance until the same loop
                // is idle; never pump the loop from a synchronous GPUI read.
                let weak = self.this.clone();
                self.ev.post(move |_| {
                    if let Some(me) = weak.upgrade() {
                        me.start_next(key);
                    }
                });
            }
        } else {
            self.finish(key, Ok(None));
        }
        Some(key)
    }
    fn start_next(&self, key: Attempt) {
        if !self.current(key) {
            return;
        }
        let format = {
            let mut pending = self.pending.borrow_mut();
            let Some(pending) = pending.as_mut() else {
                return;
            };
            if pending.pipe.is_some() {
                return;
            }
            pending.formats.pop_front()
        };
        let Some(format) = format else {
            self.finish(key, Err(ClipboardReadError::UnsupportedContent));
            return;
        };
        let Some((stamp, Some(source))) = self.live().filter(|(s, _)| *s == key.stamp) else {
            return;
        };
        debug_assert!(stamp == key.stamp);
        let Ok((reader, writer)) = create_selection_pipe() else {
            self.finish(key, Err(ClipboardReadError::Unavailable));
            return;
        };
        let weak = self.this.clone();
        let Ok(watch) = self.ev.watch(&reader, libc::EPOLLIN as u32, move |_, _| {
            if let Some(me) = weak.upgrade() {
                me.readable(key);
            }
        }) else {
            self.finish(key, Err(ClipboardReadError::Unavailable));
            return;
        };
        let mime = format.mime.clone();
        self.pending.borrow_mut().as_mut().unwrap().pipe = Some(PipeRead {
            format,
            fd: reader,
            watch,
            bytes: vec![],
        });
        // DataSourceDelegate::send consumes writer and may synchronously
        // replace the selection. Never hold slot borrows across transport.
        source.send(&mime, writer);
    }
    fn readable(&self, key: Attempt) {
        if !self.current(key) {
            if self.key.get() == Some(key) {
                self.cancel();
            }
            return;
        }
        let mut chunk = [0u8; 64 * 1024];
        let mut budget = READ_BUDGET;
        while budget != 0 {
            let result = {
                let pending = self.pending.borrow();
                let Some(pipe) = pending.as_ref().and_then(|p| p.pipe.as_ref()) else {
                    return;
                };
                let size = budget.min(chunk.len());
                read(&pipe.fd, &mut chunk[..size])
            };
            match result {
                Ok(0) => {
                    let pipe = self
                        .pending
                        .borrow_mut()
                        .as_mut()
                        .unwrap()
                        .pipe
                        .take()
                        .unwrap();
                    self.ev.unwatch(pipe.watch);
                    if let Some(item) = decode(pipe.format.decode, pipe.bytes) {
                        self.finish(key, Ok(Some(item)));
                    } else {
                        // Defer another format to avoid re-entering transport
                        // from the current watch. A single total deadline holds.
                        let weak = self.this.clone();
                        self.ev.post(move |_| {
                            if let Some(me) = weak.upgrade() {
                                me.start_next(key);
                            }
                        });
                    }
                    return;
                }
                Ok(n) => {
                    let exceeded = {
                        let mut pending = self.pending.borrow_mut();
                        let pending = pending.as_mut().unwrap();
                        pending.total += n;
                        if pending.total <= MAX_ITEM_BYTES {
                            pending
                                .pipe
                                .as_mut()
                                .unwrap()
                                .bytes
                                .extend_from_slice(&chunk[..n]);
                            false
                        } else {
                            true
                        }
                    };
                    if exceeded {
                        self.finish(key, Err(ClipboardReadError::UnsupportedContent));
                        return;
                    }
                    budget -= n;
                }
                Err(Errno::INTR) => continue,
                Err(Errno::AGAIN) => return,
                Err(_) => {
                    self.finish(key, Err(ClipboardReadError::Unavailable));
                    return;
                }
            }
        }
        // Level-triggered nonblocking readiness continues on a later turn.
    }
    fn sync(&self) -> Option<ClipboardItem> {
        let key = self.ensure(true)?;
        if !self.current(key) {
            return None;
        }
        self.ready
            .borrow()
            .as_ref()
            .and_then(|x| x.as_ref().ok())
            .cloned()
            .flatten()
    }
    fn async_read(&self, executor: &ForegroundExecutor) -> Task<ReadResult> {
        let Some(key) = self.ensure(true) else {
            return Task::ready(Err(ClipboardReadError::Unavailable));
        };
        let waiter = if self.ready.borrow().is_none() {
            let (tx, rx) = async_channel::bounded(1);
            let mut waiters = self.waiters.borrow_mut();
            waiters.retain(|s| !s.is_closed());
            if waiters.len() >= 64 {
                return Task::ready(Err(ClipboardReadError::Unavailable));
            }
            waiters.push(tx);
            Some(rx)
        } else {
            None
        };
        let weak = self.this.clone();
        executor.spawn(async move {
            if let Some(rx) = waiter {
                let _ = rx.recv().await;
            }
            let Some(me) = weak.upgrade() else {
                return Err(ClipboardReadError::Unavailable);
            };
            // Completion can be queued before a lock/VT/selection transition.
            // The delivered GPUI task must not expose that old item.
            if !me.current(key) {
                return Err(ClipboardReadError::Unavailable);
            }
            let result = me
                .ready
                .borrow()
                .clone()
                .unwrap_or(Err(ClipboardReadError::Unavailable));
            result
        })
    }
    fn write(&self, item: ClipboardItem) -> bool {
        let Some((before, _)) = self.live() else {
            return false;
        };
        // Toolkit Clipboard::clear passes an empty ClipboardItem. Revoke
        // the actual selection instead of silently refusing or advertising
        // a fictitious zero-format source. A nonempty unsupported item is
        // still rejected without changing the current selection.
        if item.entries().is_empty() {
            let Some(selection) = self.selection.upgrade() else {
                return false;
            };
            if !selection.set_source(None) {
                return false;
            }
            return self
                .live()
                .is_some_and(|(stamp, source)| stamp.epoch == before.epoch && source.is_none());
        }
        let Some(stored) = stored_payloads(&item) else {
            return false;
        };
        let mime: Vec<_> = stored.payloads.borrow().keys().cloned().collect();
        let delegate = Rc::new(ProviderSource {
            stored,
            seat: self.seat.clone(),
            session: self.session.clone(),
            selection: self.selection.clone(),
            source: Default::default(),
        });
        let source = DataSource::new(delegate.clone());
        delegate.source.replace(Rc::downgrade(&source));
        for name in mime {
            if !source.offer(name) {
                return false;
            }
        }
        let Some(selection) = self.selection.upgrade() else {
            return false;
        };
        if !selection.set_source(Some(source.clone()))
            || !selection.source().is_some_and(|s| Rc::ptr_eq(&s, &source))
        {
            return false;
        }
        let Some(key) = self.ensure(false) else {
            return false;
        };
        if !self.current(key) || key.stamp.epoch != before.epoch {
            return false;
        }
        // GPUI rich local clipboard metadata belongs only to this exact
        // source generation, never to a self-claimed MIME marker from a client.
        self.finish(key, Ok(Some(item)));
        self.current(key)
    }
    fn shutdown(&self) {
        if self.stopped.replace(true) {
            return;
        }
        self.changed.borrow_mut().reset();
        self.destroyed.borrow_mut().reset();
        self.cancel();
    }
}
impl Drop for Slot {
    fn drop(&mut self) {
        self.shutdown();
    }
}

// Same underlying StoredSource writer as screenshots and other internal
// selections. Keep the selection's ordinary saved content across unlock;
// each transfer separately checks its starting source/session generation.
struct ProviderSource {
    stored: StoredSource,
    seat: Weak<Seat>,
    session: Weak<SessionController>,
    selection: Weak<SelectionController>,
    source: RefCell<Weak<DataSource>>,
}
impl DataSourceDelegate for ProviderSource {
    fn send(&self, mime: &[u8], fd: OwnedFd) {
        let (Some(seat), Some(session), Some(selection)) = (
            self.seat.upgrade(),
            self.session.upgrade(),
            self.selection.upgrade(),
        ) else {
            return;
        };
        let Some(source) = self.source.borrow().upgrade().filter(|s| s.alive()) else {
            return;
        };
        if seat.was_shutdown()
            || !session.allows_supervised_shell()
            || selection.is_isolated()
            || !selection.source().is_some_and(|s| Rc::ptr_eq(&s, &source))
        {
            return;
        }
        let stamp = Stamp {
            generation: selection.generation(),
            epoch: session.transition_epoch(),
        };
        let (seat, session, selection) = (
            self.seat.clone(),
            self.session.clone(),
            self.selection.clone(),
        );
        self.stored.send_guarded(
            mime,
            fd,
            Rc::new(move || {
                seat.upgrade().is_some_and(|s| !s.was_shutdown())
                    && session.upgrade().is_some_and(|s| {
                        s.allows_supervised_shell() && s.transition_epoch() == stamp.epoch
                    })
                    && selection
                        .upgrade()
                        .is_some_and(|s| !s.is_isolated() && s.generation() == stamp.generation)
            }),
        );
    }
}

fn stored_payloads(item: &ClipboardItem) -> Option<StoredSource> {
    // Bound the actual owned item (including local metadata), not only the
    // exported aliases. No application-private metadata is advertised.
    let mut used = 0usize;
    let mut text = String::new();
    let mut has_text = false;
    let mut paths = String::new();
    let stored = StoredSource::new();
    for entry in item.entries() {
        match entry {
            ClipboardEntry::String(s) => {
                used = used
                    .checked_add(s.text.len())?
                    .checked_add(s.metadata.as_ref().map_or(0, String::len))?;
                if used > MAX_ITEM_BYTES {
                    return None;
                }
                has_text = true;
                text.push_str(&s.text);
            }
            ClipboardEntry::Image(image) => {
                used = used.checked_add(image.bytes.len())?;
                if used > MAX_ITEM_BYTES {
                    return None;
                }
                // A single payload per exact MIME, first image of each format.
                if !image.bytes.is_empty() {
                    stored
                        .payloads
                        .borrow_mut()
                        .entry(image.format.mime_type().as_bytes().to_vec())
                        .or_insert_with(|| Rc::from(image.bytes.as_slice()));
                }
            }
            ClipboardEntry::ExternalPaths(list) => {
                for path in &list.0 {
                    used = used.checked_add(path.as_os_str().as_bytes().len())?;
                    if used > MAX_ITEM_BYTES {
                        return None;
                    }
                    if path.is_absolute() && !path.as_os_str().as_bytes().contains(&0) {
                        let uri = url::from_local_file(path);
                        if paths.len().checked_add(uri.len())?.checked_add(2)? > MAX_ITEM_BYTES {
                            return None;
                        }
                        paths.push_str(&uri);
                        paths.push_str("\r\n");
                    }
                }
            }
        }
    }
    let exported = stored
        .payloads
        .borrow()
        .values()
        .try_fold(text.len().checked_add(paths.len())?, |size, bytes| {
            size.checked_add(bytes.len())
        })?;
    if exported > MAX_ITEM_BYTES {
        return None;
    }
    if has_text {
        let bytes: Rc<[u8]> = Rc::from(text.into_bytes());
        for mime in WRITE_TEXT {
            stored
                .payloads
                .borrow_mut()
                .insert(mime.to_vec(), bytes.clone());
        }
    }
    if !paths.is_empty() {
        stored
            .payloads
            .borrow_mut()
            .insert(URI_LIST.to_vec(), Rc::from(paths.into_bytes()));
    }
    if stored.payloads.borrow().is_empty() {
        return None;
    }
    Some(stored)
}

/// Owned by the real embedded Platform. Both selection slots are isolated
/// independently; one current cached value can never shadow the other.
pub struct GpuiSelectionProvider {
    clipboard: Rc<Slot>,
    primary: Rc<Slot>,
    session: Weak<SessionController>,
    observer: Cell<Option<SessionObserverId>>,
}
impl GpuiSelectionProvider {
    pub fn new(ev: &Rc<EventLoop>, seat: &Rc<Seat>, session: &Rc<SessionController>) -> Rc<Self> {
        let this = Rc::new(Self {
            clipboard: Slot::new(ev, seat, session, seat.selection()),
            primary: Slot::new(ev, seat, session, seat.primary_selection()),
            session: Rc::downgrade(session),
            observer: Cell::new(None),
        });
        let observer: Rc<dyn SessionObserver> = this.clone();
        this.observer.set(Some(session.add_observer(&observer)));
        this
    }
    fn refresh(&self) {
        self.clipboard.ensure(false);
        self.primary.ensure(false);
    }
    pub fn read_from_clipboard(&self) -> Option<ClipboardItem> {
        self.clipboard.sync()
    }
    pub fn read_from_clipboard_async(
        &self,
        executor: &ForegroundExecutor,
    ) -> Task<Result<Option<ClipboardItem>, ClipboardReadError>> {
        self.clipboard.async_read(executor)
    }
    pub fn read_from_primary(&self) -> Option<ClipboardItem> {
        self.primary.sync()
    }
    pub fn write_to_clipboard(&self, item: ClipboardItem) -> bool {
        self.clipboard.write(item)
    }
    pub fn write_to_primary(&self, item: ClipboardItem) -> bool {
        self.primary.write(item)
    }
    pub fn shutdown(&self) {
        self.clipboard.shutdown();
        self.primary.shutdown();
        if let (Some(session), Some(id)) = (self.session.upgrade(), self.observer.take()) {
            session.remove_observer(id);
        }
    }
}
impl Drop for GpuiSelectionProvider {
    fn drop(&mut self) {
        self.shutdown();
    }
}
impl SessionObserver for GpuiSelectionProvider {
    fn on_session_state_changed(&self, _: SessionState) {
        self.refresh();
    }
    fn on_session_sleeping_changed(&self, _: bool) {
        self.refresh();
    }
    fn on_session_outputs_changed(&self) {
        // Route/output changes may retire the proof epoch even while Active.
        self.refresh();
    }
    fn on_session_seat_active_changed(&self, _: bool) {
        self.refresh();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        clipboard::selection::{DataOffer, Recipient},
        core::main_loop::MainLoop,
        toolkit::gpui_dispatcher::LawnGpuiDispatcher,
    };
    use rustix::io::write;
    use std::{
        num::{NonZeroU64, NonZeroUsize},
        path::PathBuf,
        thread,
        time::Instant,
    };

    fn pump(main: &MainLoop, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(
                Instant::now() < deadline,
                "real source pipe/GPUI task did not settle"
            );
            main.event_loop().dispatch().unwrap();
            thread::sleep(Duration::from_millis(1));
        }
    }
    fn stored(mime: &[u8], bytes: Vec<u8>) -> Rc<DataSource> {
        let source = StoredSource::new();
        let data = source.data_source();
        assert!(data.offer(mime));
        source
            .payloads
            .borrow_mut()
            .insert(mime.to_vec(), Rc::from(bytes));
        data
    }
    fn executor(main: &MainLoop) -> ForegroundExecutor {
        ForegroundExecutor::new(
            LawnGpuiDispatcher::new(main.event_loop(), NonZeroUsize::new(1).unwrap()).unwrap(),
        )
    }
    fn session() -> Rc<SessionController> {
        SessionController::new(None, None, SessionState::Active)
    }

    #[test]
    fn seat_pipe_read_and_real_foreground_async_use_independent_current_selections() {
        let main = MainLoop::new().unwrap();
        let seat = Seat::new();
        let session = session();
        let gpui = GpuiSelectionProvider::new(main.event_loop(), &seat, &session);
        let text = "x".repeat(READ_BUDGET + 65000) + "\r\ny";
        assert!(
            seat.selection()
                .set_source(Some(stored(b"UTF8_STRING", text.as_bytes().to_vec())))
        );
        assert!(
            seat.primary_selection()
                .set_source(Some(stored(b"STRING", vec![0xe9])))
        );
        assert_eq!(
            gpui.read_from_clipboard(),
            None,
            "synchronous read cannot block for a pipe"
        );
        let executor = executor(&main);
        let task = gpui.read_from_clipboard_async(&executor);
        let result = Rc::new(RefCell::new(None));
        let out = result.clone();
        executor
            .spawn(async move {
                out.replace(Some(task.await));
            })
            .detach();
        pump(&main, || {
            result.borrow().is_some() && gpui.read_from_primary().is_some()
        });
        let expected = text.replace("\r\n", "\n");
        assert_eq!(
            result.take().unwrap().unwrap().unwrap().text(),
            Some(expected.clone())
        );
        assert_eq!(gpui.read_from_clipboard().unwrap().text(), Some(expected));
        assert_eq!(
            gpui.read_from_primary().unwrap().text().as_deref(),
            Some("é")
        );
        gpui.shutdown();
        assert_eq!(gpui.read_from_primary(), None);
    }

    fn drain(main: &MainLoop, fd: &OwnedFd, first: Vec<u8>) -> Vec<u8> {
        let bytes = RefCell::new(first);
        pump(main, || {
            let mut chunk = [0; 65536];
            match read(fd, &mut chunk) {
                Ok(0) => true,
                Ok(n) => {
                    bytes.borrow_mut().extend_from_slice(&chunk[..n]);
                    false
                }
                Err(Errno::AGAIN | Errno::INTR) => false,
                Err(error) => panic!("actual pipe failed: {error}"),
            }
        });
        bytes.into_inner()
    }
    fn receive(main: &MainLoop, selection: &Rc<SelectionController>, mime: &[u8]) -> Vec<u8> {
        selection.set_recipient(Some(Recipient(NonZeroU64::new(1).unwrap())));
        let offer = DataOffer::new(selection);
        assert!(offer.valid());
        let (reader, writer) = create_selection_pipe().unwrap();
        offer.receive(mime, writer);
        drain(main, &reader, vec![])
    }

    #[test]
    fn gpui_writes_real_mime_payloads_and_keeps_local_metadata_only_for_exact_source() {
        let main = MainLoop::new().unwrap();
        let seat = Seat::new();
        let session = session();
        let gpui = GpuiSelectionProvider::new(main.event_loop(), &seat, &session);
        // Valid encoded 1x1 grayscale PNG; raw encoded bytes stay byte-exact.
        let png = vec![
            137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1,
            8, 0, 0, 0, 0, 58, 126, 155, 85, 0, 0, 0, 10, 73, 68, 65, 84, 120, 156, 99, 104, 0, 0,
            0, 130, 0, 129, 119, 205, 114, 182, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
        ];
        let mut item =
            ClipboardItem::new_string_with_metadata("α\r\nβ".into(), "local-only".into());
        item.entries.push(ClipboardEntry::Image(Image::from_bytes(
            ImageFormat::Png,
            png.clone(),
        )));
        item.entries
            .push(ClipboardEntry::ExternalPaths(ExternalPaths(
                [PathBuf::from("/tmp/a b")].into_iter().collect(),
            )));
        assert!(gpui.write_to_clipboard(item.clone()));
        assert_eq!(gpui.read_from_clipboard(), Some(item));
        let source = seat.selection().source().unwrap();
        for mime in WRITE_TEXT {
            assert_eq!(receive(&main, seat.selection(), mime), "α\r\nβ".as_bytes());
        }
        assert_eq!(receive(&main, seat.selection(), b"image/png"), png);
        assert_eq!(
            receive(&main, seat.selection(), URI_LIST),
            b"file:///tmp/a%20b\r\n"
        );
        assert_eq!(source.formats().len(), 5);
        assert!(gpui.write_to_primary(ClipboardItem::new_string("primary".into())));
        assert_eq!(
            receive(&main, seat.primary_selection(), b"UTF8_STRING"),
            b"primary"
        );
        assert!(
            seat.selection()
                .set_source(Some(stored(b"text/plain", b"new".to_vec())))
        );
        assert_eq!(gpui.read_from_clipboard(), None);
        pump(&main, || gpui.read_from_clipboard().is_some());
        let latest = gpui.read_from_clipboard().unwrap();
        assert_eq!(latest.text().as_deref(), Some("new"));
        assert_eq!(latest.metadata(), None);
        // A stale retained source pointer cannot start a read from the old
        // local content even if the caller bypasses DataOffer's checks.
        let (r, w) = create_selection_pipe().unwrap();
        source.send(b"UTF8_STRING", w);
        assert!(drain(&main, &r, vec![]).is_empty());

        assert!(gpui.write_to_clipboard(ClipboardItem { entries: vec![] }));
        assert!(seat.selection().source().is_none());
        assert_eq!(gpui.read_from_clipboard(), None);
        assert_eq!(
            gpui.read_from_primary().unwrap().text().as_deref(),
            Some("primary")
        );
        assert!(gpui.write_to_primary(ClipboardItem { entries: vec![] }));
        assert!(seat.primary_selection().source().is_none());
        assert_eq!(gpui.read_from_primary(), None);
    }

    #[derive(Default)]
    struct HeldSource {
        writers: RefCell<Vec<OwnedFd>>,
    }
    impl DataSourceDelegate for HeldSource {
        fn send(&self, _: &[u8], fd: OwnedFd) {
            self.writers.borrow_mut().push(fd);
        }
    }
    fn held() -> (Rc<DataSource>, Rc<HeldSource>) {
        let hold = Rc::new(HeldSource::default());
        let source = DataSource::new(hold.clone());
        assert!(source.offer(b"text/plain"));
        (source, hold)
    }

    #[test]
    fn in_flight_read_and_completed_task_are_revoked_at_session_or_selection_edge() {
        let main = MainLoop::new().unwrap();
        let seat = Seat::new();
        let session = session();
        let gpui = GpuiSelectionProvider::new(main.event_loop(), &seat, &session);
        let (source, hold) = held();
        assert!(seat.selection().set_source(Some(source)));
        let executor = executor(&main);
        let task = gpui.read_from_clipboard_async(&executor);
        let result = Rc::new(RefCell::new(None));
        let out = result.clone();
        executor
            .spawn(async move {
                out.replace(Some(task.await));
            })
            .detach();
        pump(&main, || !hold.writers.borrow().is_empty());
        assert_eq!(
            write(&hold.writers.borrow()[0], b"old confidential").unwrap(),
            16
        );
        // Source may hold the pipe across sleep; neither stale bytes nor
        // a scheduled GPUI task may cross the current session epoch.
        session.set_sleeping(true);
        assert_eq!(gpui.read_from_clipboard(), None);
        assert!(!gpui.write_to_clipboard(ClipboardItem::new_string("no".into())));
        hold.writers.take();
        session.set_sleeping(false);
        assert!(
            seat.selection()
                .set_source(Some(stored(b"UTF8_STRING", b"fresh".to_vec())))
        );
        pump(&main, || {
            result.borrow().is_some() && gpui.read_from_clipboard().is_some()
        });
        assert_eq!(result.take().unwrap(), Err(ClipboardReadError::Unavailable));
        assert_eq!(
            gpui.read_from_clipboard().unwrap().text().as_deref(),
            Some("fresh")
        );

        // Even a completed cached result queued on the real GPUI executor
        // is checked again when the task actually runs.
        let task = gpui.read_from_clipboard_async(&executor);
        let out = result.clone();
        executor
            .spawn(async move {
                out.replace(Some(task.await));
            })
            .detach();
        seat.selection().set_isolated(true);
        pump(&main, || result.borrow().is_some());
        assert_eq!(result.take().unwrap(), Err(ClipboardReadError::Unavailable));
        assert_eq!(gpui.read_from_clipboard(), None);
        seat.selection().set_isolated(false);
        pump(&main, || gpui.read_from_clipboard().is_some());
        assert_eq!(
            gpui.read_from_clipboard().unwrap().text().as_deref(),
            Some("fresh")
        );
    }

    #[test]
    fn actual_read_deadline_and_mid_write_revocation_do_not_keep_old_transfer() {
        let main = MainLoop::new().unwrap();
        let seat = Seat::new();
        let session = session();
        let gpui = GpuiSelectionProvider::new(main.event_loop(), &seat, &session);
        let (source, hold) = held();
        assert!(seat.selection().set_source(Some(source)));
        let executor = executor(&main);
        let task = gpui.read_from_clipboard_async(&executor);
        let result = Rc::new(RefCell::new(None));
        let out = result.clone();
        executor
            .spawn(async move {
                out.replace(Some(task.await));
            })
            .detach();
        pump(&main, || result.borrow().is_some());
        assert_eq!(result.take().unwrap(), Err(ClipboardReadError::Unavailable));
        hold.writers.take();

        let text = "s".repeat(READ_BUDGET * 4);
        assert!(gpui.write_to_clipboard(ClipboardItem::new_string(text.clone())));
        let source = seat.selection().source().unwrap();
        let (r, w) = create_selection_pipe().unwrap();
        source.send(b"UTF8_STRING", w);
        // One native writer readiness fills at most the actual pipe capacity.
        main.event_loop().dispatch().unwrap();
        let mut first = vec![0; 65536];
        let n = read(&r, first.as_mut_slice()).unwrap();
        first.truncate(n);
        assert!(n > 0 && n < text.len());
        session.set_seat_active(false);
        assert_eq!(gpui.read_from_clipboard(), None);
        let partial = drain(&main, &r, first);
        assert!(partial.len() < text.len());
        session.set_seat_active(true);
        pump(&main, || gpui.read_from_clipboard().is_some());
        assert_eq!(gpui.read_from_clipboard().unwrap().text(), Some(text));
    }
}
