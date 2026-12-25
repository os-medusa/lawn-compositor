// Copyright 2014 The Chromium Authors
// Use of this source code is governed by the BSD license in LICENSE.chromium.
// Upstream: chromium/src/ui/base/x/x11_drag_drop_client.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
//! XdndBridge v3..v5 over the same private XCB connection and native Seat.
mod incoming;
mod outgoing;
use super::{native_selection::SelectionBridge, selection_bridge::Kind, xwm_replies::ReplyPump};
use crate::{
    clipboard::selection::{DataSource, SelectionController},
    compositor::{fence_watch::SurfaceDispatcher, sub_surface::SurfaceId},
    input::{drag::DragOffer, seat::Seat},
};
use lawn_toolkit::base::{
    event_loop::EventLoop,
    geometry::{Point, PointF, Size},
    signal::Subscription,
    timer::Timer,
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    io,
    rc::{Rc, Weak},
    time::Duration,
};
use x11rb::{
    connection::Connection,
    errors::ConnectionError,
    protocol::{Event, xproto::*},
    wrapper::ConnectionExt as _,
};
const NAMES: [&str; 14] = [
    "XdndAware",
    "XdndProxy",
    "XdndEnter",
    "XdndPosition",
    "XdndStatus",
    "XdndLeave",
    "XdndDrop",
    "XdndFinished",
    "XdndTypeList",
    "XdndActionCopy",
    "XdndActionMove",
    "XdndActionAsk",
    "XdndActionLink",
    "XdndActionPrivate",
];
const COPY: u32 = 1;
const MOVE: u32 = 2;
const ASK: u32 = 4;
pub struct Geometry {
    pub window_for_surface: Rc<dyn Fn(SurfaceId) -> Window>,
    pub to_root: Rc<dyn Fn(Point) -> Point>,
    pub from_root: Rc<dyn Fn(Point) -> Point>,
    pub root_size: Rc<dyn Fn() -> Size>,
}
struct Outgoing {
    hover: u64,
    window: Window,
    target: Window,
    version: u32,
    offer: Option<Rc<DragOffer>>,
    entered: bool,
    waiting: bool,
    queued: bool,
}
struct Incoming {
    source: Window,
    _version: u32,
    data: Option<Rc<DataSource>>,
    position: Option<PointF>,
    mime: Vec<u8>,
    action: u32,
    time: u32,
    dropped: bool,
    finished: bool,
}
pub struct DndBridge {
    pump: Rc<ReplyPump>,
    root: Window,
    tree: SurfaceDispatcher,
    seat: Rc<Seat>,
    geom: Geometry,
    atoms: RefCell<BTreeMap<&'static str, Atom>>,
    controller: Rc<SelectionController>,
    selection: Rc<SelectionBridge>,
    proxy: Cell<Window>,
    mapped: Cell<bool>,
    outgoing: RefCell<Option<Outgoing>>,
    dropped: RefCell<Option<Outgoing>>,
    hover: Cell<u64>,
    export: Cell<u64>,
    exported: RefCell<Weak<DataSource>>,
    interned: Cell<bool>,
    owned: Cell<bool>,
    ready: Cell<bool>,
    types: RefCell<Vec<Atom>>,
    finish_timeout: Rc<Timer>,
    owner: Cell<Window>,
    incoming: RefCell<Option<Incoming>>,
    tracker: Rc<Timer>,
    subscriptions: RefCell<Vec<Subscription>>,
}
impl DndBridge {
    pub fn new(
        pump: Rc<ReplyPump>,
        ev: Rc<EventLoop>,
        root: Window,
        tree: SurfaceDispatcher,
        seat: Rc<Seat>,
        geom: Geometry,
    ) -> Rc<Self> {
        let controller = SelectionController::new();
        let selection =
            SelectionBridge::new(pump.clone(), ev.clone(), root, Kind::Dnd, &controller);
        let this = Rc::new(Self {
            pump,
            root,
            tree,
            seat,
            geom,
            atoms: Default::default(),
            controller,
            selection,
            proxy: 0.into(),
            mapped: false.into(),
            outgoing: Default::default(),
            dropped: Default::default(),
            hover: 0.into(),
            export: 0.into(),
            exported: Default::default(),
            interned: false.into(),
            owned: false.into(),
            ready: false.into(),
            types: Default::default(),
            finish_timeout: Timer::new(&ev),
            owner: 0.into(),
            incoming: Default::default(),
            tracker: Timer::new(&ev),
            subscriptions: Default::default(),
        });
        this.finish_timeout.set_single_shot(true);
        let w = Rc::downgrade(&this);
        this.finish_timeout.on_timeout(move |_| {
            if let Some(s) = w.upgrade() {
                s.complete_drop(false, 0)
            }
        });
        this.tracker.set_interval(Duration::from_millis(16));
        let w = Rc::downgrade(&this);
        this.tracker.on_timeout(move |_| {
            if let Some(s) = w.upgrade() {
                s.track()
            }
        });
        let drag = this.seat.drag();
        let mut subs = this.subscriptions.borrow_mut();
        let w = Rc::downgrade(&this);
        subs.push(drag.entered.connect(move |(id, _)| {
            if let Some(s) = w.upgrade() {
                s.drag_entered(id)
            }
        }));
        let w = Rc::downgrade(&this);
        subs.push(drag.moved.connect(move |_| {
            if let Some(s) = w.upgrade() {
                s.send_position()
            }
        }));
        let w = Rc::downgrade(&this);
        subs.push(drag.left.connect(move |_| {
            if let Some(s) = w.upgrade() {
                s.drag_left()
            }
        }));
        let w = Rc::downgrade(&this);
        subs.push(drag.dropped.connect(move |offer| {
            if let Some(s) = w.upgrade() {
                s.drag_dropped(&offer)
            }
        }));
        let w = Rc::downgrade(&this);
        subs.push(drag.ended.connect(move |_| {
            if let Some(s) = w.upgrade() {
                s.drag_ended()
            }
        }));
        drop(subs);
        let w = Rc::downgrade(&this);
        *this.selection.owner_changed.borrow_mut() = Some(Rc::new(move |owner| {
            if let Some(s) = w.upgrade() {
                s.owner_changed(owner)
            }
        }));
        let w = Rc::downgrade(&this);
        *this.selection.acquired.borrow_mut() = Some(Rc::new(move || {
            if let Some(s) = w.upgrade()
                && s.controller.source().is_some()
            {
                s.owned.set(true);
                s.ready.set(s.interned.get());
                s.enter()
            }
        }));
        this
    }
    pub fn start(self: &Rc<Self>) -> Result<(), ConnectionError> {
        self.selection.start()?;
        for name in NAMES {
            let w = Rc::downgrade(self);
            self.pump.reply(
                move |c| c.intern_atom(false, name.as_bytes()),
                move |r| {
                    if let (Some(s), Some(r)) = (w.upgrade(), r) {
                        s.atoms.borrow_mut().insert(name, r.atom);
                    }
                },
            )?;
        }
        let w = Rc::downgrade(self);
        self.pump.reply(
            |c| c.get_input_focus(),
            move |r| {
                if let Some(s) = w.upgrade()
                    && r.is_some()
                    && s.atoms.borrow().len() == NAMES.len()
                {
                    let _ = s.create_proxy();
                }
            },
        )?;
        self.pump.connection().flush()
    }
    fn create_proxy(&self) -> io::Result<()> {
        let c = self.pump.connection();
        let p = c.generate_id().map_err(io::Error::other)?;
        c.create_window(
            0,
            p,
            self.root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            0,
            &CreateWindowAux::new().override_redirect(1_u32),
        )
        .map_err(io::Error::other)?;
        c.change_property32(
            PropMode::REPLACE,
            p,
            self.atom("XdndAware"),
            AtomEnum::ATOM,
            &[5],
        )
        .map_err(io::Error::other)?;
        c.flush().map_err(io::Error::other)?;
        self.proxy.set(p);
        Ok(())
    }
    fn atom(&self, name: &str) -> Atom {
        self.atoms.borrow().get(name).copied().unwrap_or(0)
    }
    fn action_atom(&self, a: u32) -> Atom {
        match a {
            COPY => self.atom("XdndActionCopy"),
            MOVE => self.atom("XdndActionMove"),
            ASK => self.atom("XdndActionAsk"),
            _ => 0,
        }
    }
    fn action_from_atom(&self, a: Atom) -> u32 {
        if a == self.atom("XdndActionMove") {
            MOVE
        } else if a == self.atom("XdndActionAsk") {
            ASK
        } else if a != 0 {
            COPY
        } else {
            0
        }
    }
    pub fn proxy(&self) -> Window {
        self.proxy.get()
    }
    pub fn owns(&self, w: Window) -> bool {
        w != 0 && (w == self.proxy() || w == self.selection.window())
    }
    fn send(&self, window: Window, target: Window, name: &str, data: [u32; 5]) {
        let c = self.pump.connection();
        let e = ClientMessageEvent::new(32, window, self.atom(name), data);
        if c.send_event(false, target, EventMask::NO_EVENT, e).is_ok() {
            let _ = c.flush();
        }
    }
    pub fn event(self: &Rc<Self>, e: &Event) -> Result<bool, ConnectionError> {
        if self.selection.event(e)? {
            return Ok(true);
        }
        let Event::ClientMessage(e) = e else {
            return Ok(false);
        };
        if self.proxy() == 0 || e.format != 32 {
            return Ok(false);
        }
        let d = e.data.as_data32();
        if e.window == self.selection.window() {
            if e.type_ == self.atom("XdndStatus") {
                self.status(d)
            } else if e.type_ == self.atom("XdndFinished") {
                self.finished(d)
            };
            return Ok(true);
        }
        if e.window != self.proxy() {
            return Ok(false);
        }
        if e.type_ == self.atom("XdndEnter") {
            self.on_enter(d)?
        } else if e.type_ == self.atom("XdndPosition") {
            self.position(d)
        } else if e.type_ == self.atom("XdndLeave") {
            if self
                .incoming
                .borrow()
                .as_ref()
                .is_some_and(|i| i.source == d[0])
            {
                self.reset_incoming()
            }
        } else if e.type_ == self.atom("XdndDrop") {
            self.drop_incoming(d)
        }
        Ok(true)
    }
}
impl Drop for DndBridge {
    fn drop(&mut self) {
        self.subscriptions.get_mut().clear();
        self.reset_incoming();
        if let Some(o) = self.dropped.get_mut().take()
            && let Some(offer) = o.offer
        {
            offer.invalidate()
        }
        self.selection.owner_changed.borrow_mut().take();
        self.selection.acquired.borrow_mut().take();
        self.selection.stop();
        if self.proxy() != 0 {
            let _ = self.pump.connection().destroy_window(self.proxy());
        }
    }
}
