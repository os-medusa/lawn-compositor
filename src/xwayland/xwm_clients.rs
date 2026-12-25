// Copyright 2017 The ChromiumOS Authors
// Copyright 2021 The ChromiumOS Authors
// Use of this source code is governed by the BSD license in LICENSE.sommelier.
// Upstream: chromiumos/platform2/vm_tools/sommelier/{sommelier,sommelier-window}.cc
// Revision: aa8a57908bdcff297e229679dc3240b1b108f57e
//! Xwm::clients, queryClientPid and XwaylandServer's lazy idle timers.
use super::xwm_replies::ReplyPump;
use lawn_toolkit::base::{event_loop::EventLoop, timer::Timer};
use std::{cell::Cell, collections::BTreeMap, io, rc::Rc, time::Duration};
use x11rb::{
    connection::Connection,
    errors::ConnectionError,
    protocol::res::{self, ClientIdMask, ClientIdSpec},
};
/// The source accepts complete entries up to the first truncated one. The
/// X-Resource length here counts *bytes*, including zero for a server client.
fn pids(r: &[u8]) -> BTreeMap<u32, i64> {
    let mut out = BTreeMap::new();
    let word = |i| u32::from_ne_bytes(r[i..i + 4].try_into().unwrap());
    if r.len() < 32 {
        return out;
    }
    let limit = (32u64 + u64::from(word(4)) * 4).min(r.len() as u64) as usize;
    let mut off = 32;
    for _ in 0..word(8) {
        if limit.saturating_sub(off) < 12 {
            break;
        }
        let xid = word(off);
        let mask = word(off + 4);
        let len = word(off + 8) as usize;
        off += 12;
        if len > limit - off {
            break;
        }
        let pid = out.entry(xid).or_insert(0);
        if mask == u32::from(ClientIdMask::LOCAL_CLIENT_PID) && len == 4 {
            *pid = i64::from(word(off));
        }
        off += len;
    }
    out
}
pub fn clients(
    p: &ReplyPump,
    xres: bool,
    done: impl FnOnce(Vec<i64>) + 'static,
) -> Result<(), ConnectionError> {
    if !xres {
        return Ok(());
    }
    let own = p.connection().setup().resource_id_base;
    p.reply_bytes(
        |c| {
            res::query_client_ids(
                c,
                &[
                    ClientIdSpec {
                        client: 0,
                        mask: ClientIdMask::CLIENT_XID,
                    },
                    ClientIdSpec {
                        client: 0,
                        mask: ClientIdMask::LOCAL_CLIENT_PID,
                    },
                ],
            )
        },
        move |r| {
            if let Some(r) = r {
                done(
                    pids(r)
                        .into_iter()
                        .filter(|(id, _)| *id != own && *id != 0)
                        .map(|(_, pid)| pid)
                        .collect(),
                )
            }
        },
    )
}
pub fn client_pid(
    p: &ReplyPump,
    window: u32,
    done: impl FnOnce(i64) + 'static,
) -> Result<(), ConnectionError> {
    p.reply_bytes(
        move |c| {
            res::query_client_ids(
                c,
                &[ClientIdSpec {
                    client: window,
                    mask: ClientIdMask::LOCAL_CLIENT_PID,
                }],
            )
        },
        move |r| {
            if let Some(r) = r {
                done(pids(r).into_values().next().unwrap_or(0));
            }
        },
    )
}
pub struct IdleMonitor {
    check: Rc<Timer>,
    stop: Rc<Timer>,
    count: Cell<usize>,
}
impl IdleMonitor {
    /// Called after lazy publication with idleExitMs > 0. Keep checking at
    /// idleExitMs/2; two consecutive replies containing no foreground client
    /// schedule the stop for another loop turn, outside the XWM callback.
    pub fn start(
        p: Rc<ReplyPump>,
        ev: &Rc<EventLoop>,
        xres: bool,
        idle_ms: i32,
        background: Option<Rc<dyn Fn(i32) -> bool>>,
        stopping: impl Fn() + 'static,
    ) -> io::Result<Rc<Self>> {
        let this = Rc::new(Self {
            check: Timer::new(ev),
            stop: Timer::new(ev),
            count: 0.into(),
        });
        this.stop.set_single_shot(true);
        this.stop.on_timeout(move |_| stopping());
        let weak = Rc::downgrade(&this);
        this.check.on_timeout(move |_| {
            let w = weak.clone();
            let bg = background.clone();
            let _ = clients(&p, xres, move |pids| {
                let Some(s) = w.upgrade() else { return };
                let busy = pids
                    .into_iter()
                    .any(|pid| pid <= 0 || !bg.as_ref().is_some_and(|f| f(pid as i32)));
                s.count.set(if busy {
                    0
                } else {
                    s.count.get().saturating_add(1)
                });
                if s.count.get() >= 2 {
                    let _ = s.stop.start_with(Duration::ZERO);
                }
            });
        });
        if idle_ms > 0 {
            this.check
                .start_with(Duration::from_millis((idle_ms / 2) as u64))?;
        }
        Ok(this)
    }
}
