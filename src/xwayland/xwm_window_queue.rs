// Copyright 2017 The ChromiumOS Authors
// Copyright 2021 The ChromiumOS Authors
// Use of this source code is governed by the BSD license in LICENSE.sommelier.
// Upstream: chromiumos/platform2/vm_tools/sommelier/{sommelier,sommelier-window}.cc
// Revision: aa8a57908bdcff297e229679dc3240b1b108f57e
//! Xwm::properties: source FIFO batching with a GetInputFocus sentinel.
use super::*;
use crate::wm::types::FocusPolicy;
use crate::xwayland::xwm_window_metadata::{classes, followed, label};
use lawn_toolkit::base::strings::sanitized_utf8;
use x11rb::protocol::sync;

impl X11Windows {
    pub(super) fn properties(
        &self,
        w: &Rc<X11Window>,
        atoms: Vec<u32>,
    ) -> Result<(), ConnectionError> {
        let Some((p, c, root, sync, pids)) = self
            .setup
            .borrow()
            .upgrade()
            .and_then(|s| s.window_protocol())
        else {
            return Ok(());
        };
        if w.properties_pending.replace(true) {
            if atoms.is_empty() {
                w.all_dirty.set(true)
            } else {
                w.dirty.borrow_mut().extend(atoms)
            }
            return Ok(());
        }
        if atoms.is_empty() || atoms.iter().any(|&a| !label(&c, a)) {
            w.apply.set(true)
        }
        let all = atoms.is_empty();
        let props = if all { followed(&c).to_vec() } else { atoms };
        let (id, gen_id) = (w.id, w.generation);
        for a in props {
            let owner = self.this.clone();
            let c = c.clone();
            let weak_p = Rc::downgrade(&p);
            p.reply(
                move |x| x.get_property(false, id, a, AtomEnum::ANY, 0, 2048),
                move |r| {
                    let (Some(o), Some(r), Some(p)) = (owner.upgrade(), r, weak_p.upgrade()) else {
                        return;
                    };
                    let Some(w) = o.current(id, gen_id) else {
                        return;
                    };
                    let (old, counter, leader, close_changed) = {
                        let mut m = w.meta.borrow_mut();
                        let old = m.sync_counter;
                        let close_before = m.delete_window;
                        m.read(&c, a, &r, w.window.borrow().is_some());
                        (
                            old,
                            m.sync_counter,
                            m.leader,
                            close_before != m.delete_window,
                        )
                    };
                    if close_changed && let Some(win) = w.window.borrow().clone() {
                        o.tree
                            .mutate_when_idle(move |t| win.notify_graceful_close_changed(t));
                    }
                    if old != counter {
                        o.reset_counter(&w);
                    }
                    if old != counter && counter != 0 && sync {
                        let _ = sync::set_counter(
                            p.connection(),
                            counter,
                            sync::Int64 { hi: 0, lo: 0 },
                        );
                    }
                    if a != c.atom("WM_CLIENT_LEADER") || leader == 0 || leader == id {
                        return;
                    }
                    let owner = o.this.clone();
                    let _ = p.reply(
                        move |x| {
                            x.get_property(
                                false,
                                leader,
                                AtomEnum::WM_CLASS,
                                AtomEnum::STRING,
                                0,
                                2048,
                            )
                        },
                        move |r| {
                            let (Some(o), Some(r)) = (owner.upgrade(), r) else {
                                return;
                            };
                            let Some(w) = o.current(id, gen_id) else {
                                return;
                            };
                            let value = {
                                let mut m = w.meta.borrow_mut();
                                if m.leader != leader {
                                    return;
                                }
                                if let Some((_, v)) = classes(&r) {
                                    m.leader_class = v.to_vec()
                                }
                                if m.class.is_empty() {
                                    Some(m.application_id())
                                } else {
                                    None
                                }
                            };
                            if let Some(value) = value
                                && let Some(win) = w.window.borrow().clone()
                            {
                                o.tree
                                    .mutate_when_idle(move |t| win.set_application_id(t, value));
                            }
                        },
                    );
                    let owner = o.this.clone();
                    let utf = c.atom("UTF8_STRING");
                    let startup = c.atom("_NET_STARTUP_ID");
                    let _ = p.reply(
                        move |x| x.get_property(false, leader, startup, utf, 0, 2048),
                        move |r| {
                            let (Some(o), Some(r)) = (owner.upgrade(), r) else {
                                return;
                            };
                            let Some(w) = o.current(id, gen_id) else {
                                return;
                            };
                            let mut m = w.meta.borrow_mut();
                            if m.leader == leader
                                && m.startup_id.is_empty()
                                && r.type_ == utf
                                && r.format == 8
                            {
                                m.startup_id = sanitized_utf8(&r.value).into_owned()
                            }
                        },
                    );
                },
            )?;
        }
        if all && pids && w.meta.borrow().pid == 0 {
            let owner = self.this.clone();
            crate::xwayland::xwm_clients::client_pid(&p, id, move |pid| {
                let Some(o) = owner.upgrade() else { return };
                if pid > 0
                    && pid <= i64::from(i32::MAX)
                    && pid != i64::from(std::process::id())
                    && Some(pid as u32) != o.server_pid.get()
                    && let Some(w) = o.current(id, gen_id)
                {
                    w.meta.borrow_mut().pid = pid as u32
                }
            })?;
        }
        let owner = self.this.clone();
        p.reply(
            |x| x.get_input_focus(),
            move |_| {
                let Some(o) = owner.upgrade() else { return };
                let Some(w) = o.current(id, gen_id) else {
                    return;
                };
                w.properties_pending.set(false);
                if w.all_dirty.replace(false) {
                    w.dirty.borrow_mut().clear();
                    let _ = o.properties(&w, vec![]);
                    return;
                }
                let dirty = std::mem::take(&mut *w.dirty.borrow_mut());
                if !dirty.is_empty() {
                    let _ = o.properties(&w, dirty);
                    return;
                }
                let full = w.apply.replace(false) || !w.metadata_ready.get();
                if full {
                    w.metadata_ready.set(true);
                    let parent = {
                        let m = w.meta.borrow();
                        (w.override_redirect.get() || m.popup || m.transient == root)
                            && (m.transient == 0 || m.transient == root)
                    };
                    if parent
                        && let Some(other) = o.windows.borrow().values().find(|v| {
                            v.id != id && v.window.borrow().as_ref().is_some_and(|w| w.is_active())
                        })
                    {
                        w.meta.borrow_mut().transient = other.id;
                    }
                }
                let owner = o.this.clone();
                o.tree.mutate_when_idle(move |t| {
                    let Some(o) = owner.upgrade() else { return };
                    let Some(w) = o.current(id, gen_id) else {
                        return;
                    };
                    if let Some(win) = w.window.borrow().clone() {
                        let m = w.meta.borrow().clone();
                        win.set_title(t, m.display_title());
                        win.set_application_id(t, m.application_id());
                        if full {
                            let coord = o.coord();
                            win.set_minimum_size(coord.hint_from_x(m.min, m.extents));
                            win.set_maximum_size(if m.max.is_empty() {
                                m.max
                            } else {
                                coord.hint_from_x(m.max, m.extents)
                            });
                            win.set_decorated(t, m.decorated);
                            win.set_opacity(m.opacity);
                            win.set_focus_policy(if m.input || m.take_focus {
                                FocusPolicy::Normal
                            } else {
                                FocusPolicy::NoFocus
                            });
                            win.set_modal(t, m.state.modal);
                        }
                    }
                    if full {
                        o.present_shape(t, &w);
                        if w.window.borrow().is_some() {
                            o.sync(t, &w);
                        }
                        let children = o.windows.borrow().values().cloned().collect::<Vec<_>>();
                        for child in children {
                            if let Some(win) = child.window.borrow().clone() {
                                let parent = o
                                    .get(child.meta.borrow().transient)
                                    .and_then(|p| p.window.borrow().clone());
                                win.set_transient_parent(t, parent.as_ref());
                            }
                        }
                    }
                });
            },
        )
    }
}
