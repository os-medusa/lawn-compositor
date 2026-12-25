// Copyright 2014 The Chromium Authors
// Use of this source code is governed by the BSD license in LICENSE.chromium.
// Upstream: chromium/src/ui/base/x/x11_drag_drop_client.cc, 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::*;
use crate::clipboard::selection::DataSourceDelegate;
use lawn_toolkit::base::geometry::round_to_int;
use std::os::fd::OwnedFd;
struct Forwarding(Rc<DataSource>);
impl DataSourceDelegate for Forwarding {
    fn send(&self, mime: &[u8], fd: OwnedFd) {
        if self.0.alive() {
            self.0.send(mime, fd)
        }
    }
}
fn one(r: Option<GetPropertyReply>, ty: AtomEnum) -> u32 {
    r.filter(|r| r.type_ == u32::from(ty) && r.format == 32 && r.value_len == 1)
        .and_then(|r| r.value32()?.next())
        .unwrap_or(0)
}
impl DndBridge {
    pub(super) fn drag_entered(self: &Rc<Self>, surface: SurfaceId) {
        let drag = self.seat.drag();
        let window = (self.geom.window_for_surface)(surface);
        if self.proxy() == 0 || window == 0 || drag.is_external() || drag.source().is_none() {
            return;
        }
        let hover = self.hover.get().wrapping_add(1);
        self.hover.set(hover);
        *self.outgoing.borrow_mut() = Some(Outgoing {
            hover,
            window,
            target: 0,
            version: 0,
            offer: None,
            entered: false,
            waiting: false,
            queued: false,
        });
        self.export_source();
        self.resolve_target(hover, window);
    }
    fn export_source(self: &Rc<Self>) {
        let Some(src) = self.seat.drag().source() else {
            return;
        };
        if !src.alive()
            || self.controller.source().is_some()
                && self
                    .exported
                    .borrow()
                    .upgrade()
                    .is_some_and(|s| Rc::ptr_eq(&s, &src))
        {
            return;
        }
        if self.dropped.borrow().is_some() {
            self.complete_drop(false, 0)
        }
        let g = self.export.get().wrapping_add(1);
        self.export.set(g);
        *self.exported.borrow_mut() = Rc::downgrade(&src);
        self.interned.set(false);
        self.owned.set(false);
        self.ready.set(false);
        self.types.borrow_mut().clear();
        let f = DataSource::new(Rc::new(Forwarding(src.clone())));
        let formats = src.formats();
        for mime in &formats {
            f.offer(mime);
        }
        self.controller.set_source(Some(f));
        for mime in formats {
            let w = Rc::downgrade(self);
            let _ = self.pump.reply(
                move |c| c.intern_atom(false, &mime),
                move |r| {
                    if let (Some(s), Some(r)) = (w.upgrade(), r)
                        && s.export.get() == g
                    {
                        s.types.borrow_mut().push(r.atom)
                    }
                },
            );
        }
        let w = Rc::downgrade(self);
        let _ = self.pump.reply(
            |c| c.get_input_focus(),
            move |r| {
                if let Some(s) = w.upgrade()
                    && r.is_some()
                    && s.export.get() == g
                {
                    s.interned.set(true);
                    s.ready.set(s.owned.get());
                    s.enter()
                }
            },
        );
    }
    fn current_hover(&self, g: u64) -> bool {
        self.outgoing
            .borrow()
            .as_ref()
            .is_some_and(|o| o.hover == g)
    }
    fn resolve_target(self: &Rc<Self>, hover: u64, window: Window) {
        let atom = self.atom("XdndProxy");
        let w = Rc::downgrade(self);
        let _ = self.pump.reply(
            move |c| c.get_property(false, window, atom, AtomEnum::WINDOW, 0, 1),
            move |r| {
                let Some(s) = w.upgrade() else { return };
                if !s.current_hover(hover) {
                    return;
                }
                let proxy = one(r, AtomEnum::WINDOW);
                if proxy == 0 {
                    s.aware(hover, window);
                    return;
                }
                let w = Rc::downgrade(&s);
                let _ = s.pump.reply(
                    move |c| c.get_property(false, proxy, atom, AtomEnum::WINDOW, 0, 1),
                    move |r| {
                        if let Some(s) = w.upgrade()
                            && s.current_hover(hover)
                        {
                            s.aware(
                                hover,
                                if one(r, AtomEnum::WINDOW) == proxy {
                                    proxy
                                } else {
                                    window
                                },
                            )
                        }
                    },
                );
            },
        );
    }
    fn aware(self: &Rc<Self>, hover: u64, target: Window) {
        let atom = self.atom("XdndAware");
        let w = Rc::downgrade(self);
        let _ = self.pump.reply(
            move |c| c.get_property(false, target, atom, AtomEnum::ATOM, 0, 1),
            move |r| {
                let Some(s) = w.upgrade() else { return };
                let version = one(r, AtomEnum::ATOM);
                let drag = s.seat.drag();
                if !s.current_hover(hover) || version < 3 || !drag.active() {
                    return;
                }
                let offer = drag.create_offer(false);
                if let Some(o) = s.outgoing.borrow_mut().as_mut()
                    && o.hover == hover
                {
                    o.target = target;
                    o.version = version.min(5);
                    o.offer = offer;
                }
                s.enter();
            },
        );
    }
    pub(super) fn enter(&self) {
        if !self.ready.get() {
            return;
        }
        let (window, target, version) = {
            let mut out = self.outgoing.borrow_mut();
            let Some(o) = out.as_mut() else { return };
            if o.offer.is_none() || o.entered {
                return;
            }
            o.entered = true;
            (o.window, o.target, o.version)
        };
        let source = self.selection.window();
        let types = self.types.borrow();
        let mut data = [source, version << 24, 0, 0, 0];
        if types.len() > 3 {
            data[1] |= 1;
            let _ = self.pump.connection().change_property32(
                PropMode::REPLACE,
                source,
                self.atom("XdndTypeList"),
                AtomEnum::ATOM,
                &types,
            );
        } else {
            data[2..2 + types.len()].copy_from_slice(&types);
        }
        drop(types);
        self.send(window, target, "XdndEnter", data);
        self.send_position();
    }
    pub(super) fn send_position(&self) {
        let (window, target, actions) = {
            let mut out = self.outgoing.borrow_mut();
            let Some(o) = out.as_mut() else { return };
            if !o.entered {
                return;
            }
            if o.waiting {
                o.queued = true;
                return;
            }
            o.waiting = true;
            o.queued = false;
            (
                o.window,
                o.target,
                o.offer.as_ref().map_or(0, |f| f.source_actions()),
            )
        };
        let drag = self.seat.drag();
        let modifier = drag.modifier_action();
        let action = if actions & modifier != 0 {
            modifier
        } else if actions & COPY != 0 {
            COPY
        } else if actions & MOVE != 0 {
            MOVE
        } else {
            actions & ASK
        };
        let p = drag.location();
        let p = (self.geom.to_root)(Point::new(round_to_int(p.x), round_to_int(p.y)));
        self.send(
            window,
            target,
            "XdndPosition",
            [
                self.selection.window(),
                0,
                (p.x as u32) << 16 | (p.y as u32 & 0xffff),
                self.selection.timestamp(),
                self.action_atom(action),
            ],
        );
    }
    pub(super) fn status(&self, d: [u32; 5]) {
        let offer = {
            let mut out = self.outgoing.borrow_mut();
            let Some(o) = out.as_mut() else { return };
            if !o.entered {
                return;
            }
            let Some(f) = o.offer.clone() else { return };
            o.waiting = false;
            f
        };
        if d[1] & 1 != 0 {
            let a = self.action_from_atom(d[4]);
            offer.set_actions(a, a);
            offer.accept(offer.formats().first().map(Vec::as_slice));
        } else {
            offer.accept(None)
        }
        if self.outgoing.borrow().as_ref().is_some_and(|o| o.queued) {
            self.send_position()
        }
    }
    pub(super) fn drag_left(&self) {
        let out = self.outgoing.borrow_mut().take();
        if let Some(o) = out
            && o.entered
        {
            self.send(
                o.window,
                o.target,
                "XdndLeave",
                [self.selection.window(), 0, 0, 0, 0],
            );
        }
    }
    pub(super) fn drag_dropped(&self, f: &Rc<DragOffer>) {
        if !self
            .outgoing
            .borrow()
            .as_ref()
            .is_some_and(|o| o.entered && o.offer.as_ref().is_some_and(|c| Rc::ptr_eq(c, f)))
        {
            return;
        }
        let prev = self.dropped.borrow_mut().take();
        if let Some(prev) = prev
            && let Some(f) = prev.offer
        {
            f.invalidate()
        }
        let out = self.outgoing.borrow_mut().take();
        let Some(o) = out else { return };
        let (window, target) = (o.window, o.target);
        *self.dropped.borrow_mut() = Some(o);
        self.send(
            window,
            target,
            "XdndDrop",
            [self.selection.window(), 0, self.selection.timestamp(), 0, 0],
        );
        let _ = self.finish_timeout.start_with(Duration::from_secs(10));
    }
    pub(super) fn finished(&self, d: [u32; 5]) {
        let version = {
            let out = self.dropped.borrow();
            let Some(o) = out.as_ref() else { return };
            if o.window != d[0] {
                return;
            }
            o.version
        };
        if version < 5 {
            self.complete_drop(true, 0);
            return;
        }
        let a = if d[2] == self.atom("XdndActionCopy") {
            COPY
        } else if d[2] == self.atom("XdndActionMove") {
            MOVE
        } else {
            0
        };
        self.complete_drop(d[1] & 1 != 0, a);
    }
    pub(super) fn complete_drop(&self, success: bool, action: u32) {
        self.finish_timeout.stop();
        let dropped = self.dropped.borrow_mut().take();
        if let Some(o) = dropped
            && let Some(f) = o.offer
        {
            if success && f.action() == ASK && f.source_actions() & action != 0 {
                f.set_actions(action, action)
            }
            if !success || !f.finish() {
                f.invalidate()
            }
        }
        if !self.seat.drag().active() {
            self.clear_export()
        }
    }
    pub(super) fn drag_ended(&self) {
        self.outgoing.borrow_mut().take();
        if self.dropped.borrow().is_none() {
            self.clear_export()
        }
    }
    fn clear_export(&self) {
        if !self.ready.get() && self.controller.source().is_none() {
            return;
        }
        self.export.set(self.export.get().wrapping_add(1));
        *self.exported.borrow_mut() = Weak::new();
        self.interned.set(false);
        self.owned.set(false);
        self.ready.set(false);
        self.types.borrow_mut().clear();
        self.controller.set_source(None);
    }
}
