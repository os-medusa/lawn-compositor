// Copyright 2017 The ChromiumOS Authors
// Copyright 2021 The ChromiumOS Authors
// Use of this source code is governed by the BSD license in LICENSE.sommelier.
// Upstream: chromiumos/platform2/vm_tools/sommelier/{sommelier,sommelier-window}.cc
// Revision: aa8a57908bdcff297e229679dc3240b1b108f57e
//! Xwm::X11Window live identity, root-child adoption, reparent/withdrawal,
//! Shape and serial association, MapRequest/property batching and auxiliary
//! presentation. Managed toplevel creation/synchronization is ported separately.
#[path = "xwm_window_icon_cache.rs"]
mod icon_cache;
use icon_cache::IconCache;
#[path = "xwm_window_managed.rs"]
mod managed;
#[path = "xwm_window_queue.rs"]
mod property_queue;
#[path = "xwm_window_sync.rs"]
mod synchronization;
use super::xwm_window_metadata::{Metadata, followed};
use super::{
    surface_association::{LIMIT, SurfaceAssociation},
    xwm_claim::ClaimedRoot,
    xwm_geometry::Coordinates,
    xwm_replies::ReplyPump,
    xwm_roots::window_serial,
    xwm_setup::{ClientWindows, XwmSetup},
    xwm_start::Capabilities,
};
use crate::wm::{types::InsetsExt, window::WindowObserverId};
use crate::{
    compositor::{
        fence_watch::SurfaceDispatcher,
        sub_surface::{SurfaceHierarchy, SurfaceId},
        surface_observer::{ObserverId, SurfaceObserver},
    },
    scene::surface_node::SurfaceNode,
    wm::{window::Window as WmWindow, window_manager::WindowManager},
};
use lawn_toolkit::base::{geometry::Rect, region::Region};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::{Rc, Weak},
};
use synchronization::SyncState;
use x11rb::{
    connection::Connection,
    errors::ConnectionError,
    protocol::{Event, shape, xproto::*},
    wrapper::ConnectionExt as _,
};
struct X11Window {
    icon_file: RefCell<String>,
    icon_job: RefCell<Option<lawn_toolkit::base::thread_pool::Job>>,
    owner: Weak<X11Windows>,
    id: Window,
    generation: u64,
    surface: Cell<Option<SurfaceId>>,
    observer: Cell<Option<ObserverId>>,
    wm_observer: Cell<Option<WindowObserverId>>,
    xsync: SyncState,
    ping: Cell<u32>,
    window: RefCell<Option<Rc<WmWindow>>>,
    x_geometry: Cell<Rect>,
    geometry: Cell<Rect>,
    size_unknown: Cell<bool>,
    override_redirect: Cell<bool>,
    map_order: Cell<u64>,
    meta: RefCell<Metadata>,
    mapped: Cell<bool>,
    metadata_ready: Cell<bool>,
    properties_pending: Cell<bool>,
    all_dirty: Cell<bool>,
    dirty: RefCell<Vec<u32>>,
    apply: Cell<bool>,
    shape_revision: Cell<u64>,
    bounding: RefCell<Option<Region>>,
    input: RefCell<Option<Region>>,
}
impl SurfaceObserver for X11Window {
    fn on_surface_destroying(&self, t: &mut SurfaceHierarchy, _: SurfaceId) {
        if let Some(o) = self.owner.upgrade() {
            o.detach(t, self);
        }
    }
    fn on_surface_commit(&self, t: &mut SurfaceHierarchy, id: SurfaceId) {
        if let Some(o) = self.owner.upgrade() {
            if self.xsync.synced.get()
                && let Some(size) = self.xsync.size.get()
                && t.surface(id).is_some_and(|s| s.buffer_size() == size)
            {
                o.release(self)
            }
            o.present_shape(t, self);
        }
    }
}
pub struct X11Windows {
    this: Weak<Self>,
    icons: RefCell<Option<Rc<IconCache>>>,
    setup: RefCell<Weak<XwmSetup>>,
    manager: Rc<WindowManager>,
    tree: SurfaceDispatcher,
    association: Rc<RefCell<SurfaceAssociation>>,
    windows: RefCell<BTreeMap<Window, Rc<X11Window>>>,
    generation: Cell<u64>,
    map_order: Cell<u64>,
    ping_serial: Cell<u32>,
    ping_timeout: Cell<u64>,
    terminate_local: RefCell<Option<Rc<dyn Fn(u32)>>>,
    server_pid: Cell<Option<u32>>,
    disconnecting: Cell<u32>,
    window_limit: usize,
}
impl X11Windows {
    pub fn new(
        manager: Rc<WindowManager>,
        tree: SurfaceDispatcher,
        association: Rc<RefCell<SurfaceAssociation>>,
        window_limit: usize,
    ) -> Rc<Self> {
        let s = Rc::new_cyclic(|w| Self {
            this: w.clone(),
            icons: Default::default(),
            setup: Default::default(),
            manager,
            tree,
            association: association.clone(),
            windows: Default::default(),
            generation: 0.into(),
            map_order: 0.into(),
            server_pid: None.into(),
            ping_serial: 0.into(),
            ping_timeout: 5000.into(),
            terminate_local: Default::default(),
            disconnecting: 0.into(),
            window_limit,
        });
        let w = Rc::downgrade(&s);
        association.borrow_mut().associated_in_tree = Some(Box::new(move |tree, id, surface| {
            let Some(s) = w.upgrade() else { return };
            let Some(win) = s.get(id) else { return };
            if let Some(t) = tree {
                s.associate(t, &win, surface);
            } else {
                let weak = s.this.clone();
                let generation = win.generation;
                s.tree.mutate_when_idle(move |t| {
                    if let Some(s) = weak.upgrade()
                        && let Some(w) = s.current(id, generation)
                    {
                        s.associate(t, &w, surface);
                    }
                });
            }
        }));
        s
    }
    fn get(&self, id: Window) -> Option<Rc<X11Window>> {
        self.windows.borrow().get(&id).cloned()
    }
    fn current(&self, id: Window, gen_id: u64) -> Option<Rc<X11Window>> {
        self.get(id).filter(|w| w.generation == gen_id)
    }
    /// No host signal is installed by default. Called only for a positive XRes
    /// local-client PID, excluding our compositor and its Xwayland server.
    pub fn set_local_termination_handler(&self, cb: Option<Rc<dyn Fn(u32)>>) {
        self.terminate_local.replace(cb);
    }
    pub fn set_ping_timeout(&self, ms: u64) {
        self.ping_timeout.set(ms);
    }
    fn protocol(&self) -> Option<(Rc<ReplyPump>, Rc<ClaimedRoot>, u32, bool, bool)> {
        self.setup.borrow().upgrade()?.window_protocol()
    }
    fn coord(&self) -> Coordinates {
        self.setup.borrow().upgrade().map_or(
            Coordinates {
                origin: self.manager.output_bounds().top_left(),
                scale: 1.,
            },
            |x| x.coord(),
        )
    }
    fn logical(&self, b: Rect) -> Rect {
        let c = self.coord();
        Rect::from_origin_size(c.from_x(b.top_left()), c.size_from_x(b.size()))
    }
    fn present_shape(&self, t: &mut SurfaceHierarchy, w: &X11Window) {
        let Some(s) = w.surface.get() else { return };
        let c = self.coord();
        let bound = w.bounding.borrow().as_ref().map(|r| c.region_from_x(r));
        if let Some(node) = t.surface_node(s) {
            node.with(|n| SurfaceNode::set_content_shape(n, bound.clone()));
        }
        let input = w.input.borrow().as_ref().map(|r| c.region_from_x(r));
        let input = match (bound, input) {
            (Some(b), Some(i)) => Some(i.intersected(&b)),
            (Some(b), None) => Some(b),
            (None, i) => i,
        };
        if let Some(surface) = t.surface_mut(s) {
            surface.set_external_input_region(if w.meta.borrow().drag_icon {
                Some(Region::default())
            } else {
                input
            });
        }
        if w.mapped.get()
            && w.metadata_ready.get()
            && t.surface(s).is_some_and(|s| s.has_contents())
        {
            let (aux, parent) = {
                let mut m = w.meta.borrow_mut();
                m.role_locked = true;
                (w.override_redirect.get() || m.popup, m.transient)
            };
            if aux {
                t.set_surface_position(s, w.geometry.get().top_left());
                t.set_hidden(s, false);
                let parent = self.get(parent).and_then(|w| w.window.borrow().clone());
                t.set_hidden(s, parent.as_ref().is_some_and(|p| !p.is_visible()));
                self.manager.set_auxiliary_surface(t, s, parent.as_deref());
            } else {
                self.managed_present(t, w, s);
            }
        }
    }
    fn present(&self, w: &Rc<X11Window>) {
        let this = self.this.clone();
        let (id, gen_id) = (w.id, w.generation);
        self.tree.mutate_when_idle(move |t| {
            if let Some(s) = this.upgrade()
                && let Some(w) = s.current(id, gen_id)
            {
                s.present_shape(t, &w);
            }
        });
    }
    fn detach(&self, t: &mut SurfaceHierarchy, w: &X11Window) {
        Self::retire(t, w, &self.manager);
    }
    fn associate(&self, t: &mut SurfaceHierarchy, w: &Rc<X11Window>, s: SurfaceId) {
        self.detach(t, w);
        if t.surface(s).is_none() {
            return;
        }
        w.surface.set(Some(s));
        let observer: Rc<dyn SurfaceObserver> = w.clone();
        w.observer.set(t.add_surface_observer(s, &observer));
        self.present_shape(t, w);
    }
    fn adjust_mask(
        p: &ReplyPump,
        id: Window,
        set: EventMask,
        clear: EventMask,
    ) -> Result<(), ConnectionError> {
        // Source synchronously reads this connection's current subscriptions.
        // Never overwrite STRUCTURE_NOTIFY installed for an active transfer.
        let c = p.connection();
        if let Ok(attrs) = c.get_window_attributes(id)?.reply() {
            let mask = (u32::from(attrs.your_event_mask) | u32::from(set)) & !u32::from(clear);
            c.change_window_attributes(
                id,
                &ChangeWindowAttributesAux::new().event_mask(EventMask::from(mask)),
            )?;
        }
        Ok(())
    }
    fn adopt(
        &self,
        id: Window,
        b: Rect,
        over: bool,
        p: &Rc<ReplyPump>,
        claim: &ClaimedRoot,
        caps: &Capabilities,
    ) -> Result<Option<Rc<X11Window>>, ConnectionError> {
        if id == claim.support()
            || self
                .setup
                .borrow()
                .upgrade()
                .is_some_and(|x| x.owns_dnd_window(id))
        {
            return Ok(None);
        }
        let c = p.connection();
        let bits = !c.setup().resource_id_mask;
        if self.windows.borrow().len() < self.window_limit.min(LIMIT) {
            self.disconnecting.set(0);
        } else if id & bits == self.disconnecting.get() {
            return Ok(None);
        } else {
            let mut clients = BTreeMap::<u32, (usize, u32)>::new();
            for xid in self.windows.borrow().keys() {
                let prefix = xid & bits;
                if prefix != claim.support() & bits {
                    let n = clients.entry(prefix).or_default();
                    n.0 += 1;
                    n.1 = *xid;
                }
            }
            // std::max_element keeps the FIRST item on ties; <= would choose the last.
            let Some((prefix, (count, rep))) = clients
                .into_iter()
                .reduce(|a, b| if b.1.0 > a.1.0 { b } else { a })
            else {
                return Ok(None);
            };
            debug_assert!(count > 0);
            if self.disconnecting.get() != prefix {
                c.kill_client(rep)?;
                c.flush()?;
                self.disconnecting.set(prefix);
            }
            if id & bits == prefix {
                return Ok(None);
            }
        }
        let generation = self.generation.get().wrapping_add(1);
        self.generation.set(generation);
        let w = Rc::new(X11Window {
            icon_file: Default::default(),
            icon_job: Default::default(),
            owner: self.this.clone(),
            id,
            generation,
            surface: Default::default(),
            observer: Default::default(),
            wm_observer: Default::default(),
            xsync: Default::default(),
            ping: 0.into(),
            window: Default::default(),
            x_geometry: Cell::new(b),
            geometry: Cell::new(self.logical(b)),
            size_unknown: false.into(),
            override_redirect: over.into(),
            map_order: 0.into(),
            meta: Default::default(),
            mapped: false.into(),
            metadata_ready: false.into(),
            properties_pending: false.into(),
            all_dirty: false.into(),
            dirty: Default::default(),
            apply: false.into(),
            shape_revision: 0.into(),
            bounding: Default::default(),
            input: Default::default(),
        });
        Self::adjust_mask(
            p,
            id,
            EventMask::PROPERTY_CHANGE | EventMask::FOCUS_CHANGE,
            EventMask::NO_EVENT,
        )?;
        if caps.shape_event != 0 {
            shape::select_input(c, id, true)?;
            self.shape(&w, p)?;
        }
        let old = self.windows.borrow_mut().insert(id, w.clone());
        if let Some(old) = old {
            let manager = self.manager.clone();
            self.tree
                .mutate_when_idle(move |t| Self::retire(t, &old, &manager));
        }
        Ok(Some(w))
    }
    fn retire(t: &mut SurfaceHierarchy, w: &X11Window, manager: &WindowManager) {
        w.xsync.extents.take();
        w.xsync.states.take();
        w.xsync.wm.take();
        if let Some(s) = w.surface.take() {
            if let Some(ob) = w.observer.take() {
                t.remove_surface_observer(s, ob);
            }
            t.set_hidden(s, true);
            if let Some(surface) = t.surface_mut(s) {
                surface.set_requested_position(None);
                surface.set_external_input_region(None);
            }
            if let Some(node) = t.surface_node(s) {
                node.with(|n| SurfaceNode::set_content_shape(n, None));
            }
            manager.clear_surface_owner(t, s);
        }
        let win = w.window.take();
        if let Some(window) = win {
            if let Some(observer) = w.wm_observer.take() {
                window.remove_observer(observer)
            }
            // Xwm::detach revokes the close callback before notifying the
            // WM about removal. A retained Rust Window can also outlive its
            // mapping: its XID must no longer accept any of its WM actions.
            window.set_close_callback(None);
            window.set_ping_callback(None);
            window.set_kill_callback(None);
            manager.destroy_window(t, &window);
        }
    }
    fn forget(&self, id: Window) {
        let old = self.windows.borrow_mut().remove(&id);
        if let Some(old) = old {
            self.association.borrow_mut().remove_window(id);
            let manager = self.manager.clone();
            self.tree
                .mutate_when_idle(move |t| Self::retire(t, &old, &manager));
            let windows = self.windows.borrow().values().cloned().collect::<Vec<_>>();
            for child in windows {
                if child.meta.borrow().transient == id {
                    child.meta.borrow_mut().transient = 0;
                    if child.override_redirect.get() || child.meta.borrow().popup {
                        self.present(&child);
                    }
                }
            }
        }
    }
    fn shape(&self, w: &Rc<X11Window>, p: &Rc<ReplyPump>) -> Result<(), ConnectionError> {
        let revision = w.shape_revision.get().wrapping_add(1);
        w.shape_revision.set(revision);
        let (id, gen_id) = (w.id, w.generation);
        let weak = self.this.clone();
        let pp = Rc::downgrade(p);
        p.reply(
            move |c| shape::query_extents(c, id),
            move |reply| {
                let (Some(r), Some(s), Some(p)) = (reply, weak.upgrade(), pp.upgrade()) else {
                    return;
                };
                let Some(w) = s
                    .current(id, gen_id)
                    .filter(|w| w.shape_revision.get() == revision)
                else {
                    return;
                };
                if !r.bounding_shaped {
                    w.bounding.borrow_mut().take();
                }
                for kind in [shape::SK::BOUNDING, shape::SK::INPUT] {
                    if kind == shape::SK::BOUNDING && !r.bounding_shaped {
                        continue;
                    }
                    let owner = s.this.clone();
                    let _ = p.reply(
                        move |c| shape::get_rectangles(c, id, kind),
                        move |r| {
                            let (Some(s), Some(r)) = (owner.upgrade(), r) else {
                                return;
                            };
                            let Some(w) = s
                                .current(id, gen_id)
                                .filter(|w| w.shape_revision.get() == revision)
                            else {
                                return;
                            };
                            let mut region = Region::default();
                            for a in r.rectangles {
                                region += Region::from(Rect::new(
                                    a.x.into(),
                                    a.y.into(),
                                    a.width.into(),
                                    a.height.into(),
                                ));
                            }
                            if kind == shape::SK::BOUNDING {
                                w.bounding.replace(Some(region));
                            } else {
                                w.input.replace(Some(region));
                            }
                            s.present(&w);
                        },
                    );
                }
                s.present(&w);
            },
        )
    }
    fn write_roots(&self) {
        if let Some(x) = self.setup.borrow().upgrade() {
            let _ = x.write_roots();
        }
    }
}
impl Drop for X11Window {
    fn drop(&mut self) {
        if let Some(o) = self.owner.upgrade() {
            o.destroy_alarm(self)
        }
    }
}
impl Drop for X11Windows {
    fn drop(&mut self) {
        if let Ok(mut assoc) = self.association.try_borrow_mut() {
            assoc.associated_in_tree.take();
        }
        let wins = std::mem::take(self.windows.get_mut());
        let manager = self.manager.clone();
        self.tree.mutate_when_idle(move |t| {
            for (_, w) in wins {
                Self::retire(t, &w, &manager);
            }
        });
    }
}
impl ClientWindows for X11Windows {
    fn set_icon_directory(&self, directory: &std::path::Path) -> std::io::Result<()> {
        self.icons.replace(if directory.as_os_str().is_empty() {
            None
        } else {
            Some(Rc::new(IconCache::new(directory)?))
        });
        Ok(())
    }
    fn set_server_pid(&self, pid: Option<u32>) {
        self.server_pid.set(pid);
    }
    fn attached(&self, owner: Weak<XwmSetup>) {
        self.setup.replace(owner);
    }
    fn window_for_surface(&self, s: SurfaceId) -> Window {
        self.windows
            .borrow()
            .values()
            .find(|w| w.surface.get() == Some(s))
            .map_or(0, |w| w.id)
    }
    fn root_entries(&self) -> Vec<(Window, u64, Rc<WmWindow>)> {
        self.windows
            .borrow()
            .values()
            .filter_map(|w| {
                w.window
                    .borrow()
                    .clone()
                    .map(|win| (w.id, w.map_order.get(), win))
            })
            .collect()
    }
    fn scale_changed(&self, c: &Coordinates) {
        let wins = self.windows.borrow().values().cloned().collect::<Vec<_>>();
        for w in wins {
            let b = w.x_geometry.get();
            if w.window.borrow().is_some() {
                let weak = self.this.clone();
                self.tree.mutate_when_idle(move |t| {
                    if let Some(o) = weak.upgrade() {
                        o.sync(t, &w)
                    }
                });
            } else if !b.is_empty() {
                w.geometry.set(Rect::from_origin_size(
                    c.from_x(b.top_left()),
                    c.size_from_x(b.size()),
                ));
                self.present(&w);
            }
        }
    }
    fn event(
        &self,
        e: &Event,
        p: &Rc<ReplyPump>,
        claim: &ClaimedRoot,
        caps: &Capabilities,
    ) -> Result<(), ConnectionError> {
        if let Event::SyncAlarmNotify(n) = e
            && caps.sync_event != 0
        {
            let target = self
                .windows
                .borrow()
                .values()
                .find(|v| v.xsync.alarm.get() == n.alarm)
                .cloned();
            if let Some(w) = target {
                let weak = self.this.clone();
                self.tree.mutate_when_idle(move |t| {
                    if let Some(o) = weak.upgrade() {
                        o.sync_reached(t, &w)
                    }
                });
            }
            return Ok(());
        }
        if !e.server_generated() && !matches!(e, Event::ClientMessage(_)) {
            return Ok(());
        }
        if let Event::PropertyNotify(n) = e
            && n.window == claim.support()
            && n.atom == claim.atom("_CUTEFISH_FOCUS_TIMESTAMP")
        {
            for w in self.windows.borrow().values() {
                if w.window
                    .borrow()
                    .as_ref()
                    .is_some_and(|win| win.is_active())
                {
                    let m = w.meta.borrow();
                    if m.input {
                        p.connection()
                            .set_input_focus(InputFocus::POINTER_ROOT, w.id, n.time)?;
                    }
                    if m.take_focus {
                        self.message(w.id, claim.atom("WM_TAKE_FOCUS"), n.time);
                    }
                    break;
                }
            }
            p.connection().flush()?;
            return Ok(());
        }
        if let Event::ClientMessage(n) = e
            && n.format == 32
            && n.window == caps.root
            && n.type_ == claim.atom("WM_PROTOCOLS")
            && n.data.as_data32()[0] == claim.atom("_NET_WM_PING")
        {
            let d = n.data.as_data32();
            if let Some(w) = self.get(d[2])
                && w.ping.get() != 0
                && w.ping.get() == d[1]
            {
                w.ping.set(0);
                if let Some(win) = w.window.borrow().clone() {
                    self.tree
                        .mutate_when_idle(move |t| win.set_responsive(t, true));
                }
            }
            return Ok(());
        }
        match e {
            Event::FocusIn(n) if n.mode == NotifyMode::NORMAL => {
                if let Some(w) = self.get(n.event)
                    && w.window
                        .borrow()
                        .as_ref()
                        .is_some_and(|win| !win.is_active())
                {
                    let active = self
                        .windows
                        .borrow()
                        .values()
                        .filter(|v| {
                            v.window
                                .borrow()
                                .as_ref()
                                .is_some_and(|win| win.is_active())
                        })
                        .last()
                        .cloned();
                    let weak = self.this.clone();
                    self.tree.mutate_when_idle(move |t| {
                        if let Some(o) = weak.upgrade() {
                            if let Some(a) = active {
                                o.focus(t, &a, true)
                            } else {
                                o.focus(t, &w, false)
                            }
                        }
                    });
                }
            }
            Event::ShapeNotify(n) if caps.shape_event != 0 => {
                if let Some(w) = self.get(n.affected_window) {
                    self.shape(&w, p)?;
                }
            }
            Event::CreateNotify(n) if n.parent == caps.root => {
                self.adopt(
                    n.window,
                    Rect::new(n.x.into(), n.y.into(), n.width.into(), n.height.into()),
                    n.override_redirect,
                    p,
                    claim,
                    caps,
                )?;
            }
            Event::ReparentNotify(n) if n.parent == caps.root && self.get(n.window).is_none() => {
                if let Some(w) = self.adopt(
                    n.window,
                    Rect::new(n.x.into(), n.y.into(), 1, 1),
                    n.override_redirect,
                    p,
                    claim,
                    caps,
                )? {
                    w.size_unknown.set(true);
                    let (id, gen_id) = (w.id, w.generation);
                    let s = self.this.clone();
                    p.reply(
                        move |c| c.get_geometry(id),
                        move |r| {
                            if let (Some(s), Some(r)) = (s.upgrade(), r)
                                && let Some(w) = s.current(id, gen_id)
                                && w.size_unknown.replace(false)
                                && w.window.borrow().is_none()
                            {
                                let b = Rect::new(
                                    r.x.into(),
                                    r.y.into(),
                                    r.width.into(),
                                    r.height.into(),
                                );
                                w.x_geometry.set(b);
                                w.geometry.set(s.logical(b));
                                s.present(&w);
                            }
                        },
                    )?;
                }
            }
            Event::ReparentNotify(n) if n.parent != caps.root && self.get(n.window).is_some() => {
                Self::adjust_mask(
                    p,
                    n.window,
                    EventMask::NO_EVENT,
                    EventMask::PROPERTY_CHANGE | EventMask::FOCUS_CHANGE,
                )?;
                if caps.shape_event != 0 {
                    shape::select_input(p.connection(), n.window, false)?;
                }
                self.forget(n.window);
                self.write_roots();
            }
            Event::MapRequest(n) => {
                if let Some(w) = self.get(n.window) {
                    w.metadata_ready.set(false);
                    self.properties(&w, vec![])?;
                    p.connection().map_window(w.id)?;
                }
            }
            Event::MapNotify(n) => {
                if let Some(w) = self.get(n.window) {
                    w.override_redirect.set(n.override_redirect);
                    if !w.mapped.replace(true) {
                        let order = self.map_order.get().wrapping_add(1);
                        self.map_order.set(order);
                        w.map_order.set(order)
                    }
                    if caps.shape_event != 0 {
                        self.shape(&w, p)?;
                    }
                    self.properties(&w, vec![])?;
                    self.icon(&w)?;
                    self.present(&w);
                }
            }
            Event::PropertyNotify(n) => {
                if let Some(w) = self.get(n.window) {
                    if n.atom == u32::from(AtomEnum::WM_CLASS)
                        || n.atom == claim.atom("_NET_STARTUP_ID")
                    {
                        let children = self
                            .windows
                            .borrow()
                            .values()
                            .filter(|v| v.id != w.id && v.meta.borrow().leader == w.id)
                            .cloned()
                            .collect::<Vec<_>>();
                        for ch in children {
                            self.properties(&ch, vec![claim.atom("WM_CLIENT_LEADER")])?;
                        }
                    }
                    if n.atom == claim.atom("_NET_WM_ICON") {
                        self.icon(&w)?;
                    }
                    if n.atom != claim.atom("_NET_WM_STATE") && followed(claim).contains(&n.atom) {
                        self.properties(&w, vec![n.atom])?;
                    }
                }
            }
            Event::ConfigureRequest(n) => {
                if let Some(w) = self.get(n.window) {
                    let window = w.window.borrow().clone();
                    let ext = w.meta.borrow().extents;
                    let mut b = if let Some(win) = window.as_ref() {
                        self.coord().body_to_x(win.content_bounds(), ext)
                    } else if w.size_unknown.replace(false) {
                        Rect::new(n.x.into(), n.y.into(), n.width.into(), n.height.into())
                    } else {
                        w.x_geometry.get()
                    };
                    let mask = u16::from(n.value_mask);
                    let has = |flag: ConfigWindow| mask & u16::from(flag) != 0;
                    if has(ConfigWindow::X) {
                        b.move_left(n.x.into());
                    }
                    if has(ConfigWindow::Y) {
                        b.move_top(n.y.into());
                    }
                    if has(ConfigWindow::WIDTH) {
                        b.set_width(i32::from(n.width).max(1));
                    }
                    if has(ConfigWindow::HEIGHT) {
                        b.set_height(i32::from(n.height).max(1));
                    }
                    if let Some(win) = window {
                        let rect = self.coord().body_from_x(b, ext);
                        let insets = win.frame_insets();
                        let weak = self.this.clone();
                        self.tree.mutate_when_idle(move |t| {
                            let Some(o) = weak.upgrade() else { return };
                            win.request_bounds(
                                t,
                                Rect::from_origin_size(
                                    rect.top_left() - insets.top_left(),
                                    insets.outset_size(rect.size()),
                                ),
                            );
                            o.sync(t, &w);
                        });
                        return Ok(());
                    }
                    w.geometry.set(self.logical(b));
                    w.x_geometry.set(b);
                    p.connection().configure_window(
                        w.id,
                        &ConfigureWindowAux::new()
                            .x(b.x())
                            .y(b.y())
                            .width(b.width() as u32)
                            .height(b.height() as u32),
                    )?;
                }
            }
            Event::ConfigureNotify(n) => {
                if let Some(w) = self.get(n.window) {
                    if caps.shape_event != 0 {
                        self.shape(&w, p)?;
                    }
                    if w.window.borrow().is_none() {
                        w.size_unknown.set(false);
                        let b = Rect::new(n.x.into(), n.y.into(), n.width.into(), n.height.into());
                        w.x_geometry.set(b);
                        w.geometry.set(self.logical(b));
                        self.present(&w);
                    }
                }
            }
            Event::DestroyNotify(n) if self.get(n.window).is_some() => {
                self.forget(n.window);
                self.write_roots();
            }
            Event::UnmapNotify(n) => {
                if let Some(w) = self.get(n.window) {
                    w.mapped.set(false);
                    w.metadata_ready.set(false);
                    {
                        let mut m = w.meta.borrow_mut();
                        m.role_locked = false;
                        m.requests.clear();
                    }
                    self.association.borrow_mut().remove_window(w.id);
                    let manager = self.manager.clone();
                    self.tree
                        .mutate_when_idle(move |t| Self::retire(t, &w, &manager));
                    let atom = claim.atom("WM_STATE");
                    p.connection().change_property32(
                        PropMode::REPLACE,
                        n.window,
                        atom,
                        atom,
                        &[0, 0],
                    )?;
                    self.write_roots();
                }
            }
            Event::ClientMessage(n) => {
                if n.format == 32
                    && let Some(w) = self.get(n.window)
                {
                    if n.type_ == claim.atom("_NET_REQUEST_FRAME_EXTENTS")
                        && w.window.borrow().is_some()
                    {
                        w.xsync.extents.take();
                        let weak = self.this.clone();
                        self.tree.mutate_when_idle(move |t| {
                            if let Some(o) = weak.upgrade() {
                                o.sync(t, &w);
                            }
                        });
                        return Ok(());
                    }
                    if w.window.borrow().is_some() && n.type_ != claim.atom("WL_SURFACE_SERIAL") {
                        let (kind, data) = (n.type_, n.data.as_data32());
                        let weak = self.this.clone();
                        self.tree.mutate_when_idle(move |t| {
                            if let Some(o) = weak.upgrade() {
                                o.managed_message(t, &w, kind, data);
                            }
                        });
                        return Ok(());
                    }
                    if n.type_ == claim.atom("_NET_REQUEST_FRAME_EXTENTS")
                        && w.window.borrow().is_none()
                    {
                        p.connection().change_property32(
                            PropMode::REPLACE,
                            w.id,
                            claim.atom("_NET_FRAME_EXTENTS"),
                            AtomEnum::CARDINAL,
                            &[0; 4],
                        )?;
                    } else if n.type_ == claim.atom("_NET_WM_STATE")
                        && w.window.borrow().is_none()
                        && w.mapped.get()
                        && !w.override_redirect.get()
                    {
                        let d = n.data.as_data32();
                        let mut m = w.meta.borrow_mut();
                        if d[0] <= 2 && !m.popup && m.requests.len() < 16 {
                            let r = [d[0], d[1], d[2]];
                            m.requests.push(r);
                            m.state.apply(claim, r);
                        }
                    }
                }
                window_serial(
                    &mut self.association.borrow_mut(),
                    self.get(n.window).is_some(),
                    claim.atom("WL_SURFACE_SERIAL"),
                    n,
                );
            }
            _ => {}
        }
        Ok(())
    }
}
