// Copyright 2017 The ChromiumOS Authors
// Copyright 2021 The ChromiumOS Authors
// Use of this source code is governed by the BSD license in LICENSE.sommelier.
// Upstream: chromiumos/platform2/vm_tools/sommelier/{sommelier,sommelier-window}.cc
// Revision: aa8a57908bdcff297e229679dc3240b1b108f57e
//! Xwm::present, focus, application actions and real WM observer ownership.
use super::*;
use crate::wm::{
    types::{FocusPolicy, Insets, InsetsExt, ResizeEdge, WindowStateType},
    window::WindowHost,
    window_manager::WindowInit,
    window_observer::WindowObserver,
};
use crate::xwayland::xwm_geometry::content_position_for_gravity;
use lawn_toolkit::base::geometry::{Point, Size};
use std::time::Duration;
impl X11Windows {
    pub(super) fn owner_pid(&self, w: &X11Window) -> u32 {
        let m = w.meta.borrow();
        if m.machine.is_empty() {
            return m.pid;
        }
        // Linux gethostname reads utsname.nodename, compared as raw bytes.
        if m.machine == rustix::system::uname().nodename().to_bytes() {
            m.pid
        } else {
            0
        }
    }
    pub(super) fn managed_present(&self, t: &mut SurfaceHierarchy, w: &X11Window, s: SurfaceId) {
        let coord = self.coord();
        let exterior = coord.exterior(w.meta.borrow().extents);
        let size = t.surface(s).map_or(Size::default(), |s| s.content_size());
        if let Some(win) = w.window.borrow().clone() {
            let h = self.manager.event_handler();
            let edge = if h
                .dragged_window()
                .as_ref()
                .is_some_and(|v| Rc::ptr_eq(v, &win))
            {
                h.dragged_edge()
            } else {
                ResizeEdge::None
            };
            win.set_client_exterior_insets(t, exterior);
            let delta = win.content_bounds().size() - exterior.inset_size(size);
            win.set_surface_origin(
                t,
                Point::new(
                    if edge.is_left() { delta.width } else { 0 },
                    if edge.is_top() { delta.height } else { 0 },
                ) - exterior.top_left(),
            );
            return;
        }
        let id = w.id;
        let weak = self.this.clone();
        let (init, use_position, position) = {
            let m = w.meta.borrow();
            let use_position = m.has_position
                && (!m.decorated || m.state.skip_taskbar)
                && (m.transient == 0 || m.utility);
            let frame = if m.decorated {
                self.manager
                    .frame_provider()
                    .map(|x| x.default_extents())
                    .unwrap_or_default()
            } else {
                Insets::default()
            };
            let position = content_position_for_gravity(
                coord.body_from_x(w.x_geometry.get(), m.extents).top_left(),
                m.gravity,
                frame,
            );
            (
                WindowInit {
                    title: m.display_title().into(),
                    application_id: m.application_id(),
                    process_id: i64::from(self.owner_pid(w)),
                    decorated: m.decorated,
                    requested_size: exterior.inset_size(size),
                    minimum_size: coord.hint_from_x(m.min, m.extents),
                    maximum_size: if m.max.is_empty() {
                        m.max
                    } else {
                        coord.hint_from_x(m.max, m.extents)
                    },
                    focus_policy: if m.input || m.take_focus {
                        FocusPolicy::Normal
                    } else {
                        FocusPolicy::NoFocus
                    },
                    transient_parent: self
                        .get(m.transient)
                        .and_then(|p| p.window.borrow().clone()),
                    position_managed: use_position,
                    modal: m.state.modal,
                    close_callback: Some(Rc::new(move || {
                        if let Some(o) = weak.upgrade() {
                            o.close(id);
                        }
                    })),
                    ..Default::default()
                },
                use_position,
                position,
            )
        };
        t.set_hidden(s, false);
        self.apply_hints(t, w);
        t.surface_mut(s)
            .unwrap()
            .set_requested_position(use_position.then_some(position));
        let win = self.manager.create_window(t, Some(s), init);
        if let Some(surface) = t.surface_mut(s) {
            surface.set_requested_position(None);
        }
        let Some(win) = win else { return };
        w.window.replace(Some(win.clone()));
        win.set_icon_file(t, w.icon_file.borrow().clone());
        w.meta.borrow_mut().requests.clear();
        let weak = self.this.clone();
        let generation = w.generation;
        win.set_graceful_close_callback(
            t,
            Some(Rc::new(move |send| {
                let Some(owner) = weak.upgrade() else {
                    return false;
                };
                owner.close_gracefully(id, generation, send)
            })),
        );
        let weak = self.this.clone();
        win.set_ping_callback(Some(Rc::new(move || {
            if let Some(o) = weak.upgrade() {
                o.ping(id);
            }
        })));
        let weak = self.this.clone();
        win.set_kill_callback(Some(Rc::new(move || {
            if let Some(o) = weak.upgrade() {
                o.kill(id);
            }
        })));
        if let Some((p, c, _, _, _)) = self.protocol() {
            let _ = p.connection().change_property32(
                PropMode::REPLACE,
                id,
                c.atom("_NET_WM_DESKTOP"),
                AtomEnum::CARDINAL,
                &[0],
            );
        }
        if let Some(own) = self.get(id) {
            let observer: Rc<dyn WindowObserver> = own;
            w.wm_observer.set(Some(win.add_observer(&observer)));
        }
        let (max, full, min) = {
            let m = w.meta.borrow();
            win.set_opacity(m.opacity);
            win.set_minimum_size(coord.hint_from_x(m.min, m.extents));
            win.set_maximum_size(if m.max.is_empty() {
                m.max
            } else {
                coord.hint_from_x(m.max, m.extents)
            });
            (m.state.maximized, m.state.fullscreen, m.initially_minimized)
        };
        if max {
            win.maximize(t)
        }
        if full {
            win.set_fullscreen(t, true)
        }
        if min {
            win.minimize(t)
        } else {
            win.activate(t)
        }
        self.sync(t, w);
        self.write_roots();
    }
    pub(super) fn apply_hints(&self, t: &mut SurfaceHierarchy, w: &X11Window) {
        if let Some(s) = w.surface.get() {
            let (above, skip) = {
                let m = w.meta.borrow();
                (m.state.above, m.state.skip_taskbar)
            };
            t.set_always_on_top(s, above);
            t.set_skip_taskbar(s, skip);
        }
    }
    pub(super) fn message(&self, id: u32, protocol: u32, time: u32) {
        if let Some((p, c, _, _, _)) = self.protocol() {
            let con = p.connection();
            let _ = con.send_event(
                false,
                id,
                EventMask::NO_EVENT,
                ClientMessageEvent::new(32, id, c.atom("WM_PROTOCOLS"), [protocol, time, 0, 0, 0]),
            );
            let _ = con.flush();
        }
    }
    /// The task controller may only send WM_DELETE_WINDOW. In particular
    /// never call the ordinary X11 close fallback, which disconnects a
    /// client that lacks this protocol (possibly owning multiple windows).
    fn close_gracefully(&self, id: u32, generation: u64, send: bool) -> bool {
        let (Some(w), Some((p, c, _, _, _))) = (self.current(id, generation), self.protocol())
        else {
            return false;
        };
        if !w.meta.borrow().delete_window || w.window.borrow().is_none() {
            return false;
        }
        if !send {
            return true;
        }
        let con = p.connection();
        con.send_event(
            false,
            id,
            EventMask::NO_EVENT,
            ClientMessageEvent::new(
                32,
                id,
                c.atom("WM_PROTOCOLS"),
                [c.atom("WM_DELETE_WINDOW"), 0, 0, 0, 0],
            ),
        )
        .is_ok()
            && con.flush().is_ok()
    }
    fn close(&self, id: u32) {
        let (Some(w), Some((p, c, _, _, _))) = (self.get(id), self.protocol()) else {
            return;
        };
        if w.meta.borrow().delete_window {
            self.message(id, c.atom("WM_DELETE_WINDOW"), 0)
        } else {
            let _ = p.connection().kill_client(id);
            let _ = p.connection().flush();
        }
    }
    pub(super) fn kill(&self, id: u32) {
        let (Some(w), Some((p, _, _, _, _))) = (self.get(id), self.protocol()) else {
            return;
        };
        let pid = self.owner_pid(&w);
        if pid != 0
            && let Some(cb) = self.terminate_local.borrow().clone()
        {
            cb(pid)
        }
        let _ = p.connection().kill_client(id);
        let _ = p.connection().flush();
    }
    pub(super) fn after(
        &self,
        w: &X11Window,
        ms: u64,
        then: impl FnOnce(&Self, &mut SurfaceHierarchy, &X11Window) + 'static,
    ) {
        let weak = self.this.clone();
        let (id, g) = (w.id, w.generation);
        self.manager.run_later(
            Duration::from_millis(ms),
            Box::new(move |t| {
                if let Some(o) = weak.upgrade()
                    && let Some(w) = o.current(id, g)
                {
                    then(&o, t, &w);
                }
            }),
        );
    }
    pub(super) fn ping(&self, id: u32) {
        let (Some(w), Some((p, c, _, _, _))) = (self.get(id), self.protocol()) else {
            return;
        };
        if !w.meta.borrow().pingable || w.ping.get() != 0 {
            return;
        }
        let serial = self.ping_serial.get().wrapping_add(1).max(1);
        self.ping_serial.set(serial);
        w.ping.set(serial);
        let con = p.connection();
        let _ = con.send_event(
            false,
            id,
            EventMask::NO_EVENT,
            ClientMessageEvent::new(
                32,
                id,
                c.atom("WM_PROTOCOLS"),
                [c.atom("_NET_WM_PING"), serial, id, 0, 0],
            ),
        );
        let _ = con.flush();
        self.after(&w, self.ping_timeout.get(), move |_, t, w| {
            if w.ping.get() == serial
                && let Some(win) = w.window.borrow().clone()
            {
                win.set_responsive(t, false)
            }
        });
    }
    pub(super) fn focus(&self, t: &mut SurfaceHierarchy, w: &X11Window, active: bool) {
        let Some((p, c, _, _, _)) = self.protocol() else {
            return;
        };
        let con = p.connection();
        if active {
            w.meta.borrow_mut().state.attention = false;
            let _ = con.configure_window(
                w.id,
                &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE),
            );
            let _ = con.change_property32(
                PropMode::REPLACE,
                c.support(),
                c.atom("_CUTEFISH_FOCUS_TIMESTAMP"),
                AtomEnum::INTEGER,
                &[w.id],
            );
        } else {
            let _ = con.set_input_focus(InputFocus::POINTER_ROOT, 0u32, 0u32);
        }
        self.sync(t, w);
        self.write_roots();
        let _ = con.flush();
    }
}
impl WindowObserver for X11Window {
    fn on_window_bounds_changed(&self, t: &mut SurfaceHierarchy, _: &WmWindow, _: Rect) {
        if let Some(o) = self.owner.upgrade() {
            o.sync(t, self);
            o.hold(self);
        }
    }
    fn on_window_state_type_changed(
        &self,
        t: &mut SurfaceHierarchy,
        _: &WmWindow,
        _: WindowStateType,
    ) {
        if let Some(o) = self.owner.upgrade() {
            o.sync(t, self);
            o.hold(self);
        }
    }
    fn on_window_frame_changed(&self, t: &mut SurfaceHierarchy, _: &WmWindow) {
        if let Some(o) = self.owner.upgrade() {
            o.sync(t, self)
        }
    }
    fn on_window_activation_changed(&self, t: &mut SurfaceHierarchy, _: &WmWindow, active: bool) {
        if let Some(o) = self.owner.upgrade() {
            o.focus(t, self, active)
        }
    }
    fn on_window_visibility_changed(&self, t: &mut SurfaceHierarchy, _: &WmWindow, _: bool) {
        if let Some(o) = self.owner.upgrade() {
            o.sync(t, self)
        }
    }
    fn on_window_destroying(&self, _: &mut SurfaceHierarchy, _: &WmWindow) {
        self.window.take();
        self.wm_observer.set(None);
    }
}
impl X11Windows {
    pub(super) fn managed_message(
        &self,
        t: &mut SurfaceHierarchy,
        w: &X11Window,
        kind: u32,
        d: [u32; 5],
    ) {
        use crate::wm::toplevel_event_handler::DragResult;
        let (Some(win), Some((_, c, _, _, _))) = (w.window.borrow().clone(), self.protocol())
        else {
            return;
        };
        if kind == c.atom("_NET_WM_MOVERESIZE") {
            let h = self.manager.event_handler();
            if d[2] == 11
                && h.dragged_window()
                    .as_ref()
                    .is_some_and(|v| Rc::ptr_eq(v, &win))
            {
                h.complete_drag(t, DragResult::Revert)
            } else if let Some(seat) = self.manager.seat() {
                let loc = if seat.pointer_grab_surface() == w.surface.get()
                    && seat.pressed_buttons() != 0
                {
                    Some((seat.pointer_location(), None))
                } else {
                    seat.touch_point_on(t, w.surface.get(), None)
                        .map(|p| (p.location, Some(p.id)))
                };
                let edges = [
                    ResizeEdge::TopLeft,
                    ResizeEdge::Top,
                    ResizeEdge::TopRight,
                    ResizeEdge::Right,
                    ResizeEdge::BottomRight,
                    ResizeEdge::Bottom,
                    ResizeEdge::BottomLeft,
                    ResizeEdge::Left,
                ];
                if let Some((p, touch)) = loc {
                    if let Some(edge) = edges.get(d[2] as usize) {
                        h.begin_resize(t, &win, *edge, p, touch);
                    } else if d[2] == 8 {
                        h.begin_move(t, &win, p, touch);
                    }
                }
            }
        } else if kind == c.atom("_NET_ACTIVE_WINDOW") {
            if !win.is_visible() {
                win.restore(t)
            }
            win.activate(t)
        } else if kind == c.atom("_NET_CLOSE_WINDOW") {
            win.request_close()
        } else if kind == c.atom("WM_CHANGE_STATE") && d[0] == 3 {
            win.minimize(t)
        } else if kind == c.atom("_NET_WM_STATE") && d[0] <= 2 {
            for i in 1..=2 {
                if i == 2 && d[1] == d[2] {
                    continue;
                }
                let a = d[i];
                let current = win.state_type();
                let yes = |v: bool| d[0] == 1 || (d[0] == 2 && !v);
                if a == c.atom("_NET_WM_STATE_DEMANDS_ATTENTION") {
                    let old = w.meta.borrow().state.attention;
                    w.meta.borrow_mut().state.attention = yes(old);
                    self.sync(t, w);
                } else if [
                    c.atom("_NET_WM_STATE_ABOVE"),
                    c.atom("_NET_WM_STATE_SKIP_TASKBAR"),
                    c.atom("_NET_WM_STATE_SKIP_PAGER"),
                ]
                .contains(&a)
                {
                    {
                        let mut m = w.meta.borrow_mut();
                        let b = if a == c.atom("_NET_WM_STATE_ABOVE") {
                            &mut m.state.above
                        } else if a == c.atom("_NET_WM_STATE_SKIP_TASKBAR") {
                            &mut m.state.skip_taskbar
                        } else {
                            &mut m.state.skip_pager
                        };
                        *b = yes(*b);
                    }
                    self.apply_hints(t, w);
                    self.sync(t, w);
                } else if a == c.atom("_NET_WM_STATE_MODAL") {
                    let val = yes(w.meta.borrow().state.modal);
                    w.meta.borrow_mut().state.modal = val;
                    win.set_modal(t, val);
                    self.sync(t, w);
                } else if a == c.atom("_NET_WM_STATE_FULLSCREEN") {
                    win.set_fullscreen(t, yes(current == WindowStateType::Fullscreen));
                } else {
                    let max = |v| {
                        v == c.atom("_NET_WM_STATE_MAXIMIZED_HORZ")
                            || v == c.atom("_NET_WM_STATE_MAXIMIZED_VERT")
                    };
                    if max(a) && !(i == 2 && max(d[1])) {
                        if yes(current == WindowStateType::Maximized) {
                            win.maximize(t)
                        } else if current == WindowStateType::Maximized {
                            win.restore(t)
                        }
                    }
                }
            }
        }
    }
}
