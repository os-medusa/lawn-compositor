// Copyright 2017 The ChromiumOS Authors
// Copyright 2021 The ChromiumOS Authors
// Use of this source code is governed by the BSD license in LICENSE.sommelier.
// Upstream: chromiumos/platform2/vm_tools/sommelier/{sommelier,sommelier-window}.cc
// Revision: aa8a57908bdcff297e229679dc3240b1b108f57e
//! Xwm::synchronize / requestSync / holdContent / syncReached / releaseContent.
use super::*;
use crate::xwayland::xwm_geometry::constrained_extent;
use crate::{
    scene::window_animation::WindowAnimation,
    wm::types::{InsetsExt, WindowStateType},
};
use lawn_toolkit::base::geometry::{Size, round_to_int};
use std::num::NonZeroU32;
use x11rb::protocol::sync;
#[derive(Default)]
pub(super) struct SyncState {
    pub syncing: Cell<bool>,
    pub pending: Cell<bool>,
    pub deferred: Cell<bool>,
    pub value: Cell<i64>,
    pub alarm: Cell<u32>,
    pub size: Cell<Option<Size>>,
    pub synced: Cell<bool>,
    pub revision: Cell<u64>,
    pub extents: RefCell<Option<Vec<u32>>>,
    pub states: RefCell<Option<Vec<u32>>>,
    pub wm: RefCell<Option<Vec<u32>>>,
}
impl X11Windows {
    pub(super) fn reset_counter(&self, w: &X11Window) {
        w.xsync.pending.set(false);
        w.xsync.value.set(0);
        self.destroy_alarm(w)
    }
    pub(super) fn destroy_alarm(&self, w: &X11Window) {
        let alarm = w.xsync.alarm.replace(0);
        if alarm != 0
            && let Some((p, _, _, _, _)) = self.protocol()
        {
            let _ = sync::destroy_alarm(p.connection(), alarm);
        }
    }
    fn request_sync(&self, w: &X11Window) -> bool {
        let Some((p, c, _, true, _)) = self.protocol() else {
            return false;
        };
        let con = p.connection();
        let counter = {
            let m = w.meta.borrow();
            if !m.syncable || m.sync_counter == 0 {
                return false;
            }
            m.sync_counter
        };
        let v = w.xsync.value.get().wrapping_add(1);
        w.xsync.value.set(v);
        let value = sync::Int64 {
            hi: (v >> 32) as i32,
            lo: v as u32,
        };
        let alarm = w.xsync.alarm.get();
        if alarm == 0 {
            let Ok(alarm) = con.generate_id() else {
                return false;
            };
            w.xsync.alarm.set(alarm);
            let _ = sync::create_alarm(
                con,
                alarm,
                &sync::CreateAlarmAux {
                    counter: Some(counter),
                    value_type: Some(sync::VALUETYPE::ABSOLUTE),
                    value: Some(value),
                    test_type: Some(sync::TESTTYPE::POSITIVE_COMPARISON),
                    delta: Some(sync::Int64 { hi: 0, lo: 1 }),
                    events: Some(1),
                },
            );
        } else {
            let _ = sync::change_alarm(
                con,
                alarm,
                &sync::ChangeAlarmAux {
                    value: Some(value),
                    ..Default::default()
                },
            );
        }
        let _ = con.send_event(
            false,
            w.id,
            EventMask::NO_EVENT,
            ClientMessageEvent::new(
                32,
                w.id,
                c.atom("WM_PROTOCOLS"),
                [
                    c.atom("_NET_WM_SYNC_REQUEST"),
                    0,
                    value.lo,
                    value.hi as u32,
                    0,
                ],
            ),
        );
        w.xsync.pending.set(true);
        w.xsync.deferred.set(false);
        self.after(w, 1000, move |o, t, w| {
            if w.xsync.pending.get() && w.xsync.value.get() == v {
                o.sync_reached(t, w)
            }
        });
        true
    }
    pub(super) fn sync_reached(&self, t: &mut SurfaceHierarchy, w: &X11Window) {
        w.xsync.pending.set(false);
        if w.xsync.deferred.replace(false) {
            self.sync(t, w)
        }
        if w.xsync.pending.get() || w.xsync.size.get().is_none() {
            return;
        }
        w.xsync.synced.set(true);
        let rev = w.xsync.revision.get();
        self.after(w, 100, move |o, _, w| {
            if w.xsync.revision.get() == rev {
                o.release(w)
            }
        });
    }
    pub(super) fn hold(&self, w: &X11Window) {
        if w.xsync.size.get().is_none() {
            return;
        }
        let Some(node) = w.window.borrow().as_ref().and_then(|v| v.node()) else {
            return;
        };
        if !node
            .with(|n| {
                n.behavior::<WindowAnimation>()
                    .is_some_and(|a| a.is_running() && a.animation_type().is_cross_fade())
            })
            .unwrap_or(false)
        {
            return;
        }
        node.with(|n| WindowAnimation::set_bounds_content_ready(n, false));
        let rev = w.xsync.revision.get();
        self.after(w, 1000, move |o, _, w| {
            if w.xsync.revision.get() == rev {
                o.release(w)
            }
        });
    }
    pub(super) fn release(&self, w: &X11Window) {
        w.xsync.size.set(None);
        w.xsync.revision.set(w.xsync.revision.get().wrapping_add(1));
        if let Some(node) = w.window.borrow().as_ref().and_then(|v| v.node()) {
            node.with(|n| WindowAnimation::set_bounds_content_ready(n, true));
        }
    }
    pub(super) fn sync(&self, t: &mut SurfaceHierarchy, w: &X11Window) {
        let Some(win) = w.window.borrow().clone() else {
            return;
        };
        let Some((p, c, _, _, _)) = self.protocol() else {
            return;
        };
        if w.xsync.syncing.replace(true) {
            return;
        }
        let children = self
            .windows
            .borrow()
            .values()
            .filter(|v| {
                let m = v.meta.borrow();
                m.transient == w.id && (m.popup || v.override_redirect.get())
            })
            .cloned()
            .collect::<Vec<_>>();
        for child in children {
            self.present_shape(t, &child)
        }
        let coord = self.coord();
        let mut rect = win.content_bounds();
        let (ext, min, max, inc, base) = {
            let m = w.meta.borrow();
            (m.extents, m.min, m.max, m.increment, m.base)
        };
        let mut xsize = ext.outset_size(coord.size_to_x(rect.size()));
        if win.state_type() == WindowStateType::Normal {
            let one = |value, base, inc: i32, min, max| {
                constrained_extent(
                    value,
                    base,
                    NonZeroU32::new(inc as u32).unwrap_or(NonZeroU32::MIN),
                    min,
                    max,
                )
            };
            let constrained = Size::new(
                one(xsize.width, base.width, inc.width, min.width, max.width),
                one(
                    xsize.height,
                    base.height,
                    inc.height,
                    min.height,
                    max.height,
                ),
            );
            if constrained != xsize {
                let size = coord.size_from_x(ext.inset_size(constrained));
                if size != rect.size() {
                    win.set_bounds(
                        t,
                        Rect::from_origin_size(
                            win.bounds().top_left(),
                            win.frame_insets().outset_size(size),
                        ),
                    );
                    rect = win.content_bounds();
                }
                xsize = if rect.size() == size {
                    constrained
                } else {
                    ext.outset_size(coord.size_to_x(rect.size()))
                };
            }
        }
        self.present_shape(t, w);
        w.geometry.set(coord.exterior(ext).outset_rect(rect));
        let pos = coord.body_to_x(rect, ext).top_left();
        let mut deferred = false;
        if xsize != w.x_geometry.get().size() {
            if w.xsync.size.get() != Some(xsize) {
                w.xsync.size.set(Some(xsize));
                w.xsync.revision.set(w.xsync.revision.get().wrapping_add(1));
            }
            w.xsync.synced.set(false);
            if w.xsync.pending.get() {
                deferred = true;
                w.xsync.deferred.set(true)
            } else {
                w.xsync.synced.set(!self.request_sync(w))
            }
        }
        let con = p.connection();
        if !deferred {
            w.size_unknown.set(false);
            w.x_geometry.set(Rect::from_origin_size(pos, xsize));
            let _ = con.configure_window(
                w.id,
                &ConfigureWindowAux::new()
                    .x(pos.x)
                    .y(pos.y)
                    .width(xsize.width as u32)
                    .height(xsize.height as u32)
                    .border_width(0),
            );
            let event = ConfigureNotifyEvent {
                response_type: CONFIGURE_NOTIFY_EVENT,
                event: w.id,
                window: w.id,
                x: pos.x as i16,
                y: pos.y as i16,
                width: xsize.width as u16,
                height: xsize.height as u16,
                ..Default::default()
            };
            let _ = con.send_event(false, w.id, EventMask::STRUCTURE_NOTIFY, event);
        }
        let write = |name, ty, values: Vec<u32>, saved: &RefCell<Option<Vec<u32>>>| {
            if saved.borrow().as_ref() == Some(&values) {
                return;
            }
            let _ = con.change_property32(PropMode::REPLACE, w.id, c.atom(name), ty, &values);
            saved.replace(Some(values));
        };
        let ins = win.frame_insets();
        let x = |v| round_to_int(f64::from(v) * coord.scale) as u32;
        write(
            "_NET_FRAME_EXTENTS",
            u32::from(AtomEnum::CARDINAL),
            vec![x(ins.left), x(ins.right), x(ins.top), x(ins.bottom)],
            &w.xsync.extents,
        );
        let state = win.presented_state_type();
        let m = w.meta.borrow();
        let mut states = vec![];
        let mut add = |yes, name| {
            if yes {
                states.push(c.atom(name));
            }
        };
        let fullscreen = state == WindowStateType::Fullscreen;
        add(fullscreen, "_NET_WM_STATE_FULLSCREEN");
        let max = state == WindowStateType::Maximized
            || (fullscreen && win.state().restore_state_type() == WindowStateType::Maximized);
        add(max, "_NET_WM_STATE_MAXIMIZED_HORZ");
        add(max, "_NET_WM_STATE_MAXIMIZED_VERT");
        let iconic = state == WindowStateType::Minimized || win.is_hidden();
        add(iconic, "_NET_WM_STATE_HIDDEN");
        add(win.is_modal(), "_NET_WM_STATE_MODAL");
        add(m.state.above, "_NET_WM_STATE_ABOVE");
        add(m.state.skip_taskbar, "_NET_WM_STATE_SKIP_TASKBAR");
        add(m.state.skip_pager, "_NET_WM_STATE_SKIP_PAGER");
        add(win.is_active(), "_NET_WM_STATE_FOCUSED");
        add(
            !win.is_active() && (m.urgent || m.state.attention),
            "_NET_WM_STATE_DEMANDS_ATTENTION",
        );
        write(
            "_NET_WM_STATE",
            u32::from(AtomEnum::ATOM),
            states,
            &w.xsync.states,
        );
        write(
            "WM_STATE",
            c.atom("WM_STATE"),
            vec![if iconic { 3 } else { 1 }, 0],
            &w.xsync.wm,
        );
        let _ = con.flush();
        w.xsync.syncing.set(false);
    }
}
