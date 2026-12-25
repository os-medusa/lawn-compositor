// Copyright 2014 The Chromium Authors
// Use of this source code is governed by the BSD license in LICENSE.chromium.
// Upstream: chromium/src/ui/base/x/x11_drag_drop_client.cc, 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::*;
use crate::{
    clipboard::selection::DataSourceDelegate, compositor::sub_surface::SurfaceHierarchy,
    input::hit_test::find_target_surface,
};
use std::os::fd::OwnedFd;
struct Imported {
    bridge: Weak<DndBridge>,
    source: RefCell<Weak<DataSource>>,
    generation: u64,
    targets: RefCell<BTreeMap<Vec<u8>, Atom>>,
}
impl Imported {
    fn current(&self, b: &DndBridge) -> bool {
        let current = b.incoming.borrow().as_ref().and_then(|i| i.data.clone());
        current
            .zip(self.source.borrow().upgrade())
            .is_some_and(|(a, s)| Rc::ptr_eq(&a, &s))
    }
}
impl DataSourceDelegate for Imported {
    fn send(&self, mime: &[u8], fd: OwnedFd) {
        let Some(s) = self.source.borrow().upgrade() else {
            return;
        };
        let Some(b) = self.bridge.upgrade() else {
            return;
        };
        let Some(&target) = self.targets.borrow().get(mime) else {
            return;
        };
        if !s.alive() {
            return;
        }
        let time = if self.current(&b) {
            b.incoming.borrow().as_ref().map_or(0, |i| i.time)
        } else {
            0
        };
        let _ = b.selection.receive(target, fd, self.generation, None, time);
    }
    fn target(&self, mime: Option<&[u8]>) {
        if let Some(b) = self.bridge.upgrade()
            && self.current(&b)
        {
            if let Some(i) = b.incoming.borrow_mut().as_mut() {
                i.mime = mime.unwrap_or_default().to_vec();
            }
            b.send_status();
        }
    }
    fn action(&self, action: u32) {
        if let Some(b) = self.bridge.upgrade()
            && self.current(&b)
        {
            if let Some(i) = b.incoming.borrow_mut().as_mut() {
                i.action = action;
            }
            b.send_status();
        }
    }
    fn finished(&self) {
        if let Some(b) = self.bridge.upgrade()
            && self.current(&b)
        {
            b.send_finished(true)
        }
    }
    fn cancelled(&self) {
        if let Some(b) = self.bridge.upgrade()
            && self.current(&b)
            && b.incoming.borrow().as_ref().is_some_and(|i| i.dropped)
        {
            b.send_finished(false)
        }
    }
}
impl DndBridge {
    pub(super) fn owner_changed(self: &Rc<Self>, owner: Window) {
        self.owner.set(if owner != 0 && !self.owns(owner) {
            owner
        } else {
            0
        });
        if self.incoming.borrow().as_ref().is_some_and(|i| !i.dropped) {
            self.reset_incoming()
        }
        if self.owner.get() != 0 && !self.tracker.is_active() {
            let _ = self.tracker.start();
        }
        self.track()
    }
    fn dragging(&self) -> bool {
        self.incoming.borrow().is_some()
            || self.owner.get() != 0
                && self.seat.pressed_buttons() != 0
                && self
                    .seat
                    .pointer_grab_surface()
                    .is_some_and(|s| (self.geom.window_for_surface)(s) != 0)
    }
    pub(super) fn track(self: &Rc<Self>) {
        if self.proxy() == 0 || !self.dragging() {
            self.tracker.stop();
            self.set_mapped(false);
            return;
        }
        let run = |t: &SurfaceHierarchy| {
            let target = find_target_surface(t, self.seat.pointer_location());
            self.set_mapped(target.is_some_and(|x| (self.geom.window_for_surface)(x.surface) == 0))
        };
        // A DataSource finish may synchronously call this while a native drag is
        // already borrowing the scene; use its authoritative tree as soon as idle.
        if self.tree.try_read(run).is_err() {
            let w = Rc::downgrade(self);
            self.tree.mutate_when_idle(move |t| {
                if let Some(s) = w.upgrade() {
                    if !s.dragging() {
                        s.tracker.stop();
                        s.set_mapped(false);
                    } else {
                        let target = find_target_surface(t, s.seat.pointer_location());
                        s.set_mapped(
                            target.is_some_and(|x| (s.geom.window_for_surface)(x.surface) == 0),
                        )
                    }
                }
            })
        }
    }
    fn set_mapped(&self, mapped: bool) {
        let p = self.proxy();
        if p == 0 || self.mapped.replace(mapped) == mapped {
            return;
        }
        let c = self.pump.connection();
        if mapped {
            let size = (self.geom.root_size)();
            let aux = ConfigureWindowAux::new()
                .x(0)
                .y(0)
                .width(size.width as u32)
                .height(size.height as u32)
                .stack_mode(StackMode::ABOVE);
            let _ = c.configure_window(p, &aux);
            let _ = c.map_window(p);
        } else {
            let _ = c.unmap_window(p);
        }
        let _ = c.flush();
    }
    pub(super) fn on_enter(self: &Rc<Self>, d: [u32; 5]) -> Result<(), ConnectionError> {
        let version = d[1] >> 24;
        if version < 3
            || self.owner.get() == 0
            || !self.mapped.get()
            || self.seat.pressed_buttons() == 0
        {
            return Ok(());
        }
        self.reset_incoming();
        let source = d[0];
        *self.incoming.borrow_mut() = Some(Incoming {
            source,
            _version: version.min(5),
            data: None,
            position: None,
            mime: Vec::new(),
            action: 0,
            time: 0,
            dropped: false,
            finished: false,
        });
        if d[1] & 1 == 0 {
            self.start_incoming(d[2..].iter().copied().filter(|&id| id != 0))?
        } else {
            let prop = self.atom("XdndTypeList");
            let w = Rc::downgrade(self);
            self.pump.reply(
                move |c| c.get_property(false, source, prop, AtomEnum::ATOM, 0, 128),
                move |r| {
                    let Some(s) = w.upgrade() else { return };
                    if !s
                        .incoming
                        .borrow()
                        .as_ref()
                        .is_some_and(|i| i.source == source)
                    {
                        return;
                    }
                    let types = r
                        .filter(|r| r.type_ == u32::from(AtomEnum::ATOM) && r.format == 32)
                        .and_then(|r| Some(r.value32()?.collect::<Vec<_>>()))
                        .unwrap_or_default();
                    let _ = s.start_incoming(types);
                },
            )?;
        }
        Ok(())
    }
    fn start_incoming(
        self: &Rc<Self>,
        types: impl IntoIterator<Item = Atom>,
    ) -> Result<(), ConnectionError> {
        let Some(window) = self.incoming.borrow().as_ref().map(|i| i.source) else {
            return Ok(());
        };
        let delegate = Rc::new(Imported {
            bridge: Rc::downgrade(self),
            generation: self.selection.generation(),
            source: Default::default(),
            targets: Default::default(),
        });
        let src = DataSource::new(delegate.clone());
        *delegate.source.borrow_mut() = Rc::downgrade(&src);
        for ty in types {
            let src = src.clone();
            let dl = delegate.clone();
            self.pump.reply(
                move |c| c.get_atom_name(ty),
                move |r| {
                    if let Some(r) = r {
                        if r.name == b"UTF8_STRING" {
                            for name in [b"text/plain;charset=utf-8".as_slice(), b"text/plain"] {
                                if !src.supports(name) && src.offer(name) {
                                    dl.targets.borrow_mut().insert(name.to_vec(), ty);
                                }
                            }
                        } else if src.offer(&r.name) {
                            dl.targets.borrow_mut().insert(r.name, ty);
                        }
                    }
                },
            )?;
        }
        let w = Rc::downgrade(self);
        self.pump.reply(
            |c| c.get_input_focus(),
            move |r| {
                let Some(s) = w.upgrade() else { return };
                if r.is_none()
                    || !s
                        .incoming
                        .borrow()
                        .as_ref()
                        .is_some_and(|i| i.source == window && i.data.is_none())
                {
                    return;
                }
                let Some(origin) = s.seat.pointer_grab_surface() else {
                    return;
                };
                let drag = s.seat.drag().clone();
                if src.formats().is_empty()
                    || (s.geom.window_for_surface)(origin) == 0
                    || drag.busy()
                {
                    return;
                }
                if let Some(i) = s.incoming.borrow_mut().as_mut() {
                    i.data = Some(src.clone());
                }
                let _ = s.tree.mutate(|t| {
                    drag.start_external(t, origin, src, COPY | MOVE | ASK);
                    let pos = s.incoming.borrow().as_ref().and_then(|i| i.position);
                    if drag.is_external()
                        && let Some(pos) = pos
                    {
                        drag.motion(t, 0, pos)
                    }
                });
                s.send_status();
            },
        )
    }
    fn external(&self, data: Option<Rc<DataSource>>) -> bool {
        self.seat.drag().is_external()
            && data
                .zip(self.seat.drag().source())
                .is_some_and(|(a, b)| Rc::ptr_eq(&a, &b))
    }
    pub(super) fn position(&self, d: [u32; 5]) {
        let pos = (self.geom.from_root)(Point::new(
            (d[2] >> 16) as i16 as i32,
            (d[2] & 0xffff) as i16 as i32,
        ));
        let pos = PointF::new(f64::from(pos.x), f64::from(pos.y));
        let data = {
            let mut incoming = self.incoming.borrow_mut();
            let Some(i) = incoming.as_mut() else { return };
            if i.source != d[0] {
                return;
            }
            i.time = d[3];
            i.position = Some(pos);
            i.data.clone()
        };
        if self.external(data) {
            let drag = self.seat.drag();
            let _ = self.tree.mutate(|t| drag.motion(t, 0, pos));
        }
        self.send_status()
    }
    fn send_status(&self) {
        let incoming = self.incoming.borrow();
        let Some(i) = incoming.as_ref() else { return };
        if i.finished {
            return;
        }
        let accepted = !i.mime.is_empty() && i.action != 0;
        self.send(
            i.source,
            i.source,
            "XdndStatus",
            [
                self.proxy(),
                if accepted { 3 } else { 2 },
                0,
                0,
                if accepted {
                    self.action_atom(i.action)
                } else {
                    0
                },
            ],
        );
    }
    pub(super) fn drop_incoming(self: &Rc<Self>, d: [u32; 5]) {
        let data = {
            let mut incoming = self.incoming.borrow_mut();
            let Some(i) = incoming.as_mut() else { return };
            if i.source != d[0] {
                return;
            }
            i.time = d[2];
            i.dropped = true;
            i.data.clone()
        };
        if self.external(data) {
            let drag = self.seat.drag();
            let _ = self.tree.mutate(|t| drag.perform_drop(t));
        } else {
            self.send_finished(false)
        }
    }
    fn send_finished(self: &Rc<Self>, success: bool) {
        let info = {
            let mut income = self.incoming.borrow_mut();
            let Some(i) = income.as_mut() else { return };
            if i.finished {
                return;
            }
            i.finished = true;
            (i.source, i.action)
        };
        self.send(
            info.0,
            info.0,
            "XdndFinished",
            [
                self.proxy(),
                u32::from(success),
                if success { self.action_atom(info.1) } else { 0 },
                0,
                0,
            ],
        );
        self.incoming.borrow_mut().take();
        self.track()
    }
    pub(super) fn reset_incoming(&self) {
        let old = self.incoming.borrow_mut().take();
        let data = old.and_then(|i| i.data);
        if self.external(data.clone()) {
            let drag = self.seat.drag().clone();
            self.tree.mutate_when_idle(move |t| {
                if drag.is_external()
                    && data
                        .zip(drag.source())
                        .is_some_and(|(a, b)| Rc::ptr_eq(&a, &b))
                {
                    drag.cancel(t)
                }
            });
        }
    }
}
