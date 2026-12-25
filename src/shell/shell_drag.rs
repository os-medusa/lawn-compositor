// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Source ShellDrag, binding real Seat/DragController and native data pipes
//! to the embedded toolkit's drag/drop callbacks. The actual widget host
//! must supply the view callbacks; no independent GPUI renderer is used.
use crate::{
    clipboard::selection::{DataSource, DataSourceDelegate, create_selection_pipe},
    compositor::{
        fence_watch::SurfaceDispatcher,
        shell_buffer::ShellBitmapBuffer,
        sub_surface::{SurfaceHierarchy, SurfaceId},
        surface::SurfaceBuffer,
    },
    input::{drag::DragOffer, seat::Seat, types::ButtonFlag},
};
use lawn_toolkit::{
    base::{
        event_loop::EventLoop,
        geometry::{Point, PointF, Rect, Size},
        signal::Subscription,
    },
    ui::{
        bitmap::Bitmap,
        drag::{accepted_drop_actions, preferred_drop_action},
    },
};
use rustix::{
    fs::{OFlags, fcntl_getfl, fcntl_setfl},
    io::{Errno, read, write},
};
use std::{
    cell::{Cell, RefCell},
    os::fd::OwnedFd,
    rc::{Rc, Weak},
};

const MAX_DROP_DATA: usize = 16 * 1024 * 1024;
type ReadDone = Box<dyn FnOnce(Vec<u8>)>;
type DragData = Rc<dyn Fn(&[u8]) -> Vec<u8>>;
pub struct ShellDragSource {
    pub mime_types: Vec<Vec<u8>>,
    pub actions: u32,
    pub icon: Option<Bitmap<'static>>,
    pub icon_scale: f64,
    pub hot_spot: PointF,
    pub data: Option<DragData>,
    pub on_finished: Option<Box<dyn FnOnce(u32)>>,
}
impl ShellDragSource {
    fn reject(mut self) {
        if let Some(f) = self.on_finished.take() {
            f(0);
        }
    }
}
struct Writer {
    fd: OwnedFd,
    bytes: Vec<u8>,
    offset: Cell<usize>,
    watch: Cell<u64>,
}
impl Writer {
    fn pump(&self) -> bool {
        while self.offset.get() < self.bytes.len() {
            match write(&self.fd, &self.bytes[self.offset.get()..]) {
                Ok(n) if n > 0 => self.offset.set(self.offset.get() + n),
                Err(Errno::INTR) => continue,
                Err(Errno::AGAIN) => return false,
                _ => break,
            }
        }
        true
    }
}
fn write_async(ev: &Rc<EventLoop>, fd: OwnedFd, bytes: Vec<u8>) {
    let Ok(flags) = fcntl_getfl(&fd) else { return };
    if fcntl_setfl(&fd, flags | OFlags::NONBLOCK).is_err() {
        return;
    }
    let writer = Rc::new(Writer {
        fd,
        bytes,
        offset: Cell::new(0),
        watch: Cell::new(0),
    });
    if writer.pump() {
        return;
    }
    let owned = writer.clone();
    if let Ok(id) = ev.watch(&writer.fd, libc::EPOLLOUT as u32, move |ev, _| {
        if owned.pump() {
            ev.unwatch(owned.watch.replace(0));
            let owned = owned.clone();
            ev.post(move |_| drop(owned));
        }
    }) {
        writer.watch.set(id);
    }
}
struct Reader {
    fd: OwnedFd,
    bytes: RefCell<Vec<u8>>,
    watch: Cell<u64>,
    done: RefCell<Option<ReadDone>>,
}
fn read_async(ev: &Rc<EventLoop>, fd: OwnedFd, done: ReadDone) {
    let reader = Rc::new(Reader {
        fd,
        bytes: RefCell::default(),
        watch: Cell::new(0),
        done: RefCell::new(Some(done)),
    });
    let owned = reader.clone();
    if let Ok(id) = ev.watch(&reader.fd, libc::EPOLLIN as u32, move |ev, _| {
        let mut chunk = [0u8; 16384];
        loop {
            let data = match read(&owned.fd, &mut chunk) {
                Ok(n) if n > 0 && owned.bytes.borrow().len() + n <= MAX_DROP_DATA => {
                    owned.bytes.borrow_mut().extend_from_slice(&chunk[..n]);
                    continue;
                }
                Err(Errno::INTR) => continue,
                Err(Errno::AGAIN) => return,
                Ok(0) => std::mem::take(&mut *owned.bytes.borrow_mut()),
                _ => Vec::new(),
            };
            ev.unwatch(owned.watch.replace(0));
            let done = owned.done.borrow_mut().take();
            if let Some(done) = done {
                done(data);
            }
            let owned = owned.clone();
            ev.post(move |_| drop(owned));
            return;
        }
    }) {
        reader.watch.set(id);
    } else if let Some(done) = reader.done.borrow_mut().take() {
        done(Vec::new());
    }
}
struct SourceDelegate {
    ev: Weak<EventLoop>,
    data: Option<DragData>,
    finished: RefCell<Option<Box<dyn FnOnce(u32)>>>,
    action: Cell<u32>,
}
impl SourceDelegate {
    fn finish(&self, action: u32) {
        let f = self.finished.borrow_mut().take();
        if let Some(f) = f {
            f(action);
        }
    }
}
impl DataSourceDelegate for SourceDelegate {
    fn send(&self, mime: &[u8], fd: OwnedFd) {
        if let Some(ev) = self.ev.upgrade() {
            write_async(
                &ev,
                fd,
                self.data.as_ref().map_or_else(Vec::new, |f| f(mime)),
            );
        }
    }
    fn action(&self, action: u32) {
        self.action.set(action)
    }
    fn finished(&self) {
        self.finish(self.action.get())
    }
    fn cancelled(&self) {
        self.finish(0)
    }
}
impl Drop for SourceDelegate {
    fn drop(&mut self) {
        self.finish(0)
    }
}
pub trait ShellDropTarget {
    fn surface(&self) -> SurfaceId;
    fn drag_enter(&self, at: PointF, offer: Rc<ShellDropOffer>, modifiers: u32) -> u32;
    fn drag_motion(&self, at: PointF, modifiers: u32) -> u32;
    fn drag_leave(&self);
    fn dropped(&self) -> u32;
}
pub trait ShellDragHost {
    fn window_exists(&self, window: SurfaceId) -> bool;
    fn target_for_surface(&self, surface: SurfaceId) -> Option<Rc<dyn ShellDropTarget>>;
    fn modifiers(&self) -> u32;
}
pub struct ShellDropOffer {
    ev: Rc<EventLoop>,
    pub offer: Rc<DragOffer>,
    target: RefCell<Option<Weak<dyn ShellDropTarget>>>,
    pending: Cell<usize>,
    dropped: Cell<bool>,
    finished: Cell<bool>,
    on_finished: RefCell<Option<Box<dyn FnOnce()>>>,
}
impl ShellDropOffer {
    fn new(ev: Rc<EventLoop>, target: &Rc<dyn ShellDropTarget>, offer: Rc<DragOffer>) -> Rc<Self> {
        Rc::new(Self {
            ev,
            offer,
            target: RefCell::new(Some(Rc::downgrade(target))),
            pending: Cell::new(0),
            dropped: Cell::new(false),
            finished: Cell::new(false),
            on_finished: RefCell::default(),
        })
    }
    pub fn mime_types(&self) -> &[Vec<u8>] {
        self.offer.formats()
    }
    pub fn source_actions(&self) -> u32 {
        self.offer.source_actions()
    }
    pub fn action(&self) -> u32 {
        self.offer.action()
    }
    fn target(&self) -> Option<Rc<dyn ShellDropTarget>> {
        self.target.borrow().as_ref()?.upgrade()
    }
    pub fn read(self: &Rc<Self>, mime: &[u8], done: ReadDone) {
        if !self.mime_types().iter().any(|f| f == mime) {
            self.ev.post(move |_| done(Vec::new()));
            return;
        }
        let Ok((read, write)) = create_selection_pipe() else {
            self.ev.post(move |_| done(Vec::new()));
            return;
        };
        self.pending.set(self.pending.get() + 1);
        self.offer.receive(mime, write);
        let weak = Rc::downgrade(self);
        read_async(
            &self.ev,
            read,
            Box::new(move |bytes| {
                if let Some(offer) = weak.upgrade() {
                    offer.pending.set(offer.pending.get() - 1)
                }
                done(bytes);
                if let Some(offer) = weak.upgrade() {
                    offer.finish_if_done()
                }
            }),
        );
    }
    fn finish_if_done(&self) {
        if self.dropped.get() && self.pending.get() == 0 && !self.finished.replace(true) {
            self.offer.finish();
            self.finish_callback();
        }
    }
    fn finish_callback(&self) {
        let f = self.on_finished.borrow_mut().take();
        if let Some(f) = f {
            f()
        }
    }
    fn reject(&self) {
        self.offer.invalidate();
        self.finished.set(true);
        self.finish_callback()
    }
    fn apply(&self, answer: u32) {
        let allowed = self.offer.source_actions();
        let p = preferred_drop_action(answer) & allowed;
        let preferred = p & p.wrapping_neg();
        let accepted = (accepted_drop_actions(answer) & allowed) | preferred;
        self.offer.set_actions(accepted, preferred);
        self.offer.accept(if accepted != 0 {
            self.offer.formats().first().map(Vec::as_slice)
        } else {
            None
        });
    }
}
pub struct ShellDrag {
    ev: Rc<EventLoop>,
    dispatcher: SurfaceDispatcher,
    seat: Rc<Seat>,
    host: Rc<dyn ShellDragHost>,
    icon: Cell<Option<SurfaceId>>,
    icon_buffer: RefCell<Option<Rc<dyn SurfaceBuffer>>>,
    starting: Cell<bool>,
    current: RefCell<Option<Rc<ShellDropOffer>>>,
    dropped: RefCell<Vec<Rc<ShellDropOffer>>>,
    subscriptions: RefCell<Vec<Subscription>>,
}
impl ShellDrag {
    pub fn new(
        ev: &Rc<EventLoop>,
        dispatcher: SurfaceDispatcher,
        seat: Rc<Seat>,
        host: Rc<dyn ShellDragHost>,
    ) -> Rc<Self> {
        let this = Rc::new(Self {
            ev: ev.clone(),
            dispatcher,
            seat,
            host,
            icon: Cell::new(None),
            icon_buffer: RefCell::default(),
            starting: Cell::new(false),
            current: RefCell::default(),
            dropped: RefCell::default(),
            subscriptions: RefCell::default(),
        });
        let drag = this.seat.drag();
        let mut subs = Vec::new();
        let weak = Rc::downgrade(&this);
        subs.push(drag.entered.connect(move |(surface, at)| {
            if let Some(s) = weak.upgrade() {
                s.enter(surface, at)
            }
        }));
        let weak = Rc::downgrade(&this);
        subs.push(drag.moved.connect(move |(_, at)| {
            if let Some(s) = weak.upgrade() {
                s.motion(at)
            }
        }));
        let weak = Rc::downgrade(&this);
        subs.push(drag.left.connect(move |_| {
            if let Some(s) = weak.upgrade() {
                s.leave()
            }
        }));
        let weak = Rc::downgrade(&this);
        subs.push(drag.dropped.connect(move |o| {
            if let Some(s) = weak.upgrade() {
                s.drop_offer(o)
            }
        }));
        let weak = Rc::downgrade(&this);
        subs.push(drag.ended.connect(move |_| {
            if let Some(s) = weak.upgrade() {
                s.destroy_icon()
            }
        }));
        this.subscriptions.replace(subs);
        this
    }
    pub fn start(
        self: &Rc<Self>,
        tree: &SurfaceHierarchy,
        origin: SurfaceId,
        source: ShellDragSource,
    ) -> bool {
        if self.starting.get() || self.seat.drag().busy() {
            return false;
        }
        let touch = self
            .seat
            .touch_point_on(tree, Some(origin), None)
            .map(|t| t.id);
        self.starting.set(true);
        let weak = Rc::downgrade(self);
        self.ev.post(move |_| {
            let Some(s) = weak.upgrade() else { return };
            s.starting.set(false);
            let dispatcher = s.dispatcher.clone();
            dispatcher.mutate_when_idle(move |tree| {
                if !s.host.window_exists(origin)
                    || touch.is_some_and(|id| {
                        s.seat
                            .touch_point_on(tree, Some(origin), None)
                            .is_none_or(|t| t.id != id)
                    })
                {
                    source.reject();
                    return;
                }
                s.begin(tree, origin, source);
            });
        });
        true
    }
    fn begin(&self, tree: &mut SurfaceHierarchy, origin: SurfaceId, mut source: ShellDragSource) {
        let touch = self.seat.touch_point_on(tree, Some(origin), None);
        let pointer =
            self.seat.pressed_buttons() != 0 && self.seat.pointer_grab_surface() == Some(origin);
        if self.seat.drag().busy() || (!pointer && touch.is_none()) {
            source.reject();
            return;
        }
        if let Some(bitmap) = source.icon.take().filter(|b| !b.is_null()) {
            let id = tree.create_surface();
            self.icon.set(Some(id));
            let scale = if source.icon_scale > 0. {
                source.icon_scale
            } else {
                1.
            };
            let size = bitmap.size();
            let logical = Size::new(
                ((size.width as f64 / scale).round() as i32).max(1),
                ((size.height as f64 / scale).round() as i32).max(1),
            );
            let hot = Point::new(
                -(source.hot_spot.x.round() as i32),
                -(source.hot_spot.y.round() as i32),
            );
            let buffer: Rc<dyn SurfaceBuffer> = ShellBitmapBuffer::new(bitmap);
            let surface = tree.surface_mut(id).unwrap();
            surface.attach(Some(&buffer), hot);
            self.icon_buffer.replace(Some(buffer));
            surface.set_viewport(Some(logical));
            surface.damage(Rect::from(logical));
            tree.commit(id);
        }
        let delegate = Rc::new(SourceDelegate {
            ev: Rc::downgrade(&self.ev),
            data: source.data,
            finished: RefCell::new(source.on_finished),
            action: Cell::new(0),
        });
        let data = DataSource::new(delegate.clone());
        for mime in source.mime_types {
            data.offer(mime);
        }
        let drag = self.seat.drag();
        let started = if pointer {
            drag.start(
                tree,
                origin,
                self.icon.get(),
                Some(data),
                source.actions,
                ButtonFlag::LeftButton as u32,
            )
        } else {
            let t = touch.unwrap();
            drag.start_touch(
                tree,
                origin,
                self.icon.get(),
                Some(data),
                source.actions,
                t.id,
                t.location,
            )
        };
        if !started {
            delegate.finish(0);
            if let Some(id) = self.icon.take() {
                tree.destroy_surface(id);
                self.icon_buffer.borrow_mut().take();
            }
        }
    }
    pub fn target(&self) -> Option<SurfaceId> {
        self.current
            .borrow()
            .as_ref()?
            .target()
            .map(|t| t.surface())
    }
    pub fn window_destroying(&self, window: SurfaceId) {
        if self.target() == Some(window) {
            self.current.borrow_mut().take();
        }
        for offer in self.dropped.borrow().iter() {
            if offer.target().is_some_and(|t| t.surface() == window) {
                offer.target.borrow_mut().take();
            }
        }
    }
    fn enter(&self, surface: SurfaceId, at: PointF) {
        let Some(target) = self.host.target_for_surface(surface) else {
            return;
        };
        if !self.seat.drag().has_source() {
            return;
        }
        let Some(offer) = self.seat.drag().create_offer(false) else {
            return;
        };
        let offer = ShellDropOffer::new(self.ev.clone(), &target, offer);
        self.current.replace(Some(offer.clone()));
        offer.apply(target.drag_enter(at, offer.clone(), self.host.modifiers()));
    }
    fn motion(&self, at: PointF) {
        let offer = self.current.borrow().clone();
        if let Some(offer) = offer {
            if let Some(target) = offer.target() {
                offer.apply(target.drag_motion(at, self.host.modifiers()))
            }
        }
    }
    fn leave(&self) {
        let offer = self.current.borrow_mut().take();
        if let Some(target) = offer.and_then(|o| o.target()) {
            target.drag_leave()
        }
    }
    fn drop_offer(self: &Rc<Self>, native: Rc<DragOffer>) {
        let Some(offer) = self
            .current
            .borrow()
            .clone()
            .filter(|o| Rc::ptr_eq(&o.offer, &native))
        else {
            return;
        };
        self.dropped.borrow_mut().push(offer.clone());
        let weak = Rc::downgrade(self);
        let dropped = Rc::downgrade(&offer);
        offer.on_finished.replace(Some(Box::new(move || {
            if let Some(owner) = weak.upgrade() {
                let weak = Rc::downgrade(&owner);
                owner.ev.post(move |_| {
                    if let (Some(owner), Some(dropped)) = (weak.upgrade(), dropped.upgrade()) {
                        owner
                            .dropped
                            .borrow_mut()
                            .retain(|o| !Rc::ptr_eq(o, &dropped));
                    }
                })
            }
        })));
        offer.dropped.set(true);
        let taken = offer.target().map_or(0, |t| t.dropped());
        if taken == 0 {
            offer.reject()
        } else {
            offer.finish_if_done()
        }
    }
    fn destroy_icon(&self) {
        if let Some(id) = self.icon.take() {
            let buffer = self.icon_buffer.borrow_mut().take();
            self.dispatcher.mutate_when_idle(move |tree| {
                tree.destroy_surface(id);
                drop(buffer);
            })
        }
    }
}
impl Drop for ShellDrag {
    fn drop(&mut self) {
        self.subscriptions.get_mut().clear();
        self.current.get_mut().take();
        self.dropped.get_mut().clear();
        if let Some(icon) = self.icon.take() {
            let buffer = self.icon_buffer.get_mut().take();
            let seat = self.seat.clone();
            self.dispatcher.mutate_when_idle(move |tree| {
                if seat.drag().active() {
                    seat.drag().cancel(tree)
                }
                tree.destroy_surface(icon);
                drop(buffer);
            });
        }
    }
}
