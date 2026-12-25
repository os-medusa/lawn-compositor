// Copyright 2017 The ChromiumOS Authors
// Copyright 2021 The ChromiumOS Authors
// Use of this source code is governed by the BSD license in LICENSE.sommelier.
// Upstream: chromiumos/platform2/vm_tools/sommelier/{sommelier,sommelier-window}.cc
// Revision: aa8a57908bdcff297e229679dc3240b1b108f57e
//! The typed fields owned by each Xwm::X11Window and the matching X11
//! property decoders. WM_CLASS is Latin-1 bytes, not UTF-8.
use super::xwm_claim::ClaimedRoot;
use crate::wm::types::Insets;
use lawn_toolkit::base::{
    geometry::Size,
    strings::{latin1_to_utf8, sanitized_utf8},
};
use x11rb::protocol::xproto::{Atom, AtomEnum, GetPropertyReply, Gravity};

pub(super) fn followed(c: &ClaimedRoot) -> [Atom; 16] {
    [
        AtomEnum::WM_NAME.into(),
        c.atom("_NET_WM_NAME"),
        AtomEnum::WM_CLASS.into(),
        AtomEnum::WM_TRANSIENT_FOR.into(),
        AtomEnum::WM_HINTS.into(),
        AtomEnum::WM_NORMAL_HINTS.into(),
        c.atom("WM_PROTOCOLS"),
        c.atom("_MOTIF_WM_HINTS"),
        c.atom("_NET_WM_STATE"),
        c.atom("_NET_WM_WINDOW_TYPE"),
        c.atom("WM_CLIENT_LEADER"),
        c.atom("_NET_STARTUP_ID"),
        c.atom("WM_CLIENT_MACHINE"),
        c.atom("_NET_WM_SYNC_REQUEST_COUNTER"),
        c.atom("_NET_WM_WINDOW_OPACITY"),
        c.atom("_GTK_FRAME_EXTENTS"),
    ]
}
pub(super) fn label(c: &ClaimedRoot, a: Atom) -> bool {
    [
        u32::from(AtomEnum::WM_NAME),
        c.atom("_NET_WM_NAME"),
        AtomEnum::WM_CLASS.into(),
        c.atom("WM_CLIENT_LEADER"),
        c.atom("_NET_STARTUP_ID"),
        c.atom("WM_CLIENT_MACHINE"),
    ]
    .contains(&a)
}
pub(super) fn classes(r: &GetPropertyReply) -> Option<(&[u8], &[u8])> {
    if r.type_ != u32::from(AtomEnum::STRING) || r.format != 8 {
        return None;
    }
    let mut parts = r.value.split(|&b| b == 0);
    Some((parts.next()?, parts.next()?))
}
fn lower_latin1(v: &[u8]) -> String {
    let lower: Vec<_> = v
        .iter()
        .map(|&x| {
            if x.is_ascii_uppercase() || ((0xc0..=0xde).contains(&x) && x != 0xd7) {
                x + 32
            } else {
                x
            }
        })
        .collect();
    latin1_to_utf8(&lower)
}
#[derive(Default, Clone)]
pub(super) struct EwmhState {
    pub fullscreen: bool,
    pub maximized: bool,
    pub above: bool,
    pub skip_taskbar: bool,
    pub skip_pager: bool,
    pub modal: bool,
    pub attention: bool,
}
impl EwmhState {
    pub fn apply(&mut self, c: &ClaimedRoot, req: [u32; 3]) {
        let set = |v: &mut bool| *v = req[0] == 1 || (req[0] == 2 && !*v);
        let mut maximize = false;
        for i in 1..=2 {
            if i == 2 && req[1] == req[2] {
                continue;
            }
            let a = req[i];
            if a == c.atom("_NET_WM_STATE_FULLSCREEN") {
                set(&mut self.fullscreen)
            } else if a == c.atom("_NET_WM_STATE_MAXIMIZED_HORZ")
                || a == c.atom("_NET_WM_STATE_MAXIMIZED_VERT")
            {
                maximize = true
            } else if a == c.atom("_NET_WM_STATE_ABOVE") {
                set(&mut self.above)
            } else if a == c.atom("_NET_WM_STATE_SKIP_TASKBAR") {
                set(&mut self.skip_taskbar)
            } else if a == c.atom("_NET_WM_STATE_SKIP_PAGER") {
                set(&mut self.skip_pager)
            } else if a == c.atom("_NET_WM_STATE_MODAL") {
                set(&mut self.modal)
            } else if a == c.atom("_NET_WM_STATE_DEMANDS_ATTENTION") {
                set(&mut self.attention)
            }
        }
        if maximize {
            set(&mut self.maximized)
        }
    }
}
#[derive(Clone)]
pub(super) struct Metadata {
    pub title: String,
    pub legacy_title: String,
    pub has_title: bool,
    pub instance: Vec<u8>,
    pub class: Vec<u8>,
    pub leader_class: Vec<u8>,
    pub leader: u32,
    pub startup_id: String,
    pub machine: Vec<u8>,
    pub transient: u32,
    pub pid: u32,
    pub popup: bool,
    pub dialog: bool,
    pub utility: bool,
    pub drag_icon: bool,
    pub role_locked: bool,
    pub decorated: bool,
    pub extents: Insets,
    pub opacity: f32,
    pub urgent: bool,
    pub initially_minimized: bool,
    pub input: bool,
    pub take_focus: bool,
    pub delete_window: bool,
    pub pingable: bool,
    pub syncable: bool,
    pub sync_counter: u32,
    pub min: Size,
    pub max: Size,
    pub increment: Size,
    pub base: Size,
    pub has_position: bool,
    pub gravity: u32,
    pub state: EwmhState,
    pub requests: Vec<[u32; 3]>,
}
impl Default for Metadata {
    fn default() -> Self {
        Self {
            title: String::new(),
            legacy_title: String::new(),
            has_title: false,
            instance: vec![],
            class: vec![],
            leader_class: vec![],
            leader: 0,
            startup_id: String::new(),
            machine: vec![],
            transient: 0,
            pid: 0,
            popup: false,
            dialog: false,
            utility: false,
            drag_icon: false,
            role_locked: false,
            decorated: true,
            extents: Default::default(),
            opacity: 1.,
            urgent: false,
            initially_minimized: false,
            input: true,
            take_focus: false,
            delete_window: false,
            pingable: false,
            syncable: false,
            sync_counter: 0,
            min: Size::new(1, 1),
            max: Size::default(),
            increment: Size::new(1, 1),
            base: Size::new(0, 0),
            has_position: false,
            gravity: u32::from(Gravity::NORTH_WEST),
            state: Default::default(),
            requests: vec![],
        }
    }
}
impl Metadata {
    pub fn display_title(&self) -> &str {
        if self.has_title {
            &self.title
        } else {
            &self.legacy_title
        }
    }
    pub fn application_id(&self) -> String {
        lower_latin1(if self.class.is_empty() {
            &self.leader_class
        } else {
            &self.class
        })
    }
    pub fn read(&mut self, c: &ClaimedRoot, a: u32, r: &GetPropertyReply, managed: bool) {
        let w: Vec<_> = r.value32().into_iter().flatten().collect();
        let is = |t: AtomEnum| r.type_ == u32::from(t);
        let utf = c.atom("UTF8_STRING");
        if a == c.atom("_NET_WM_SYNC_REQUEST_COUNTER") {
            self.sync_counter = if is(AtomEnum::CARDINAL) {
                w.first().copied().unwrap_or(0)
            } else {
                0
            };
        } else if a == c.atom("WM_CLIENT_MACHINE") {
            self.machine = if is(AtomEnum::STRING) && r.format == 8 {
                r.value.clone()
            } else {
                vec![]
            };
        } else if a == c.atom("_NET_WM_WINDOW_TYPE") && !self.role_locked {
            self.dialog = false;
            self.utility = false;
            self.popup = false;
            self.drag_icon = false;
            for &ty in w.iter().filter(|_| is(AtomEnum::ATOM)) {
                if ty == c.atom("_NET_WM_WINDOW_TYPE_NORMAL") {
                    break;
                }
                if ty == c.atom("_NET_WM_WINDOW_TYPE_DIALOG") {
                    self.dialog = true;
                    break;
                }
                if ty == c.atom("_NET_WM_WINDOW_TYPE_UTILITY") {
                    self.utility = true;
                    break;
                }
                self.popup = [
                    "MENU",
                    "DROPDOWN_MENU",
                    "POPUP_MENU",
                    "TOOLTIP",
                    "COMBO",
                    "DND",
                    "NOTIFICATION",
                ]
                .iter()
                .any(|n| ty == c.atom(&format!("_NET_WM_WINDOW_TYPE_{n}")));
                self.drag_icon = ty == c.atom("_NET_WM_WINDOW_TYPE_DND");
                if self.popup {
                    break;
                }
            }
        } else if a == u32::from(AtomEnum::WM_NAME) {
            self.legacy_title = if is(AtomEnum::STRING) && r.format == 8 {
                latin1_to_utf8(&r.value)
            } else {
                String::new()
            };
        } else if a == c.atom("_NET_WM_NAME") {
            self.has_title = r.type_ == utf && r.format == 8;
            self.title = if self.has_title {
                sanitized_utf8(&r.value).into_owned()
            } else {
                String::new()
            };
        } else if a == u32::from(AtomEnum::WM_CLASS) {
            let (i, k) = classes(r).unwrap_or((&[], &[]));
            self.instance = i.to_vec();
            self.class = k.to_vec();
        } else if a == u32::from(AtomEnum::WM_TRANSIENT_FOR) {
            self.transient = if is(AtomEnum::WINDOW) && w.len() == 1 {
                w[0]
            } else {
                0
            };
        } else if a == c.atom("WM_CLIENT_LEADER") {
            self.leader = if is(AtomEnum::WINDOW) && w.len() == 1 {
                w[0]
            } else {
                0
            };
            self.leader_class.clear();
        } else if a == c.atom("_NET_STARTUP_ID") {
            self.startup_id = if r.type_ == utf && r.format == 8 {
                sanitized_utf8(&r.value).into_owned()
            } else {
                String::new()
            };
        } else if a == u32::from(AtomEnum::WM_HINTS) {
            let ok = is(AtomEnum::WM_HINTS);
            let flags = w.first().copied().unwrap_or(0);
            self.urgent = ok && flags & (1 << 8) != 0;
            if !managed {
                self.initially_minimized = ok && w.len() >= 3 && flags & 2 != 0 && w[2] == 3;
            }
            self.input = !(ok && w.len() >= 2 && flags & 1 != 0) || w[1] != 0;
        } else if a == c.atom("WM_PROTOCOLS") {
            let has = |name| is(AtomEnum::ATOM) && w.contains(&c.atom(name));
            self.delete_window = has("WM_DELETE_WINDOW");
            self.take_focus = has("WM_TAKE_FOCUS");
            self.pingable = has("_NET_WM_PING");
            self.syncable = has("_NET_WM_SYNC_REQUEST");
        } else if a == c.atom("_NET_WM_WINDOW_OPACITY") {
            self.opacity = if is(AtomEnum::CARDINAL) && !w.is_empty() {
                (f64::from(w[0]) / f64::from(u32::MAX)) as f32
            } else {
                1.
            };
        } else if a == c.atom("_MOTIF_WM_HINTS") {
            self.decorated = !(r.type_ == a && w.len() >= 3 && w[0] & 2 != 0)
                || if w[2] & 1 != 0 {
                    w[2] & 8 == 0
                } else {
                    w[2] & 8 != 0
                };
        } else if a == c.atom("_GTK_FRAME_EXTENTS") {
            self.extents = if is(AtomEnum::CARDINAL) && w.len() >= 4 {
                let e = |i: usize| w[i].min(4096) as i32;
                Insets::new(e(0), e(2), e(1), e(3))
            } else {
                Default::default()
            };
        } else if a == u32::from(AtomEnum::WM_NORMAL_HINTS) {
            self.min = Size::new(1, 1);
            self.max = Size::default();
            self.increment = Size::new(1, 1);
            self.base = Size::new(0, 0);
            self.has_position = false;
            self.gravity = u32::from(Gravity::NORTH_WEST);
            if is(AtomEnum::WM_SIZE_HINTS) && w.len() >= 15 {
                let size = |i: usize, min: i32| {
                    Size::new(
                        (w[i] as i32).clamp(min, 65535),
                        (w[i + 1] as i32).clamp(min, 65535),
                    )
                };
                let f = w[0];
                self.has_position = f & 5 != 0;
                if f & 16 != 0 {
                    self.min = size(5, 1)
                }
                if f & 32 != 0 {
                    self.max = size(7, 1).expanded_to(self.min)
                }
                if f & 64 != 0 {
                    self.increment = size(9, 1)
                }
                self.base = if w.len() >= 17 && f & 256 != 0 {
                    size(15, 0)
                } else {
                    self.min
                };
                if w.len() >= 18 && f & 512 != 0 {
                    self.gravity = w[17]
                }
            }
        } else if a == c.atom("_NET_WM_STATE") && !self.role_locked {
            let has = |n| is(AtomEnum::ATOM) && w.contains(&c.atom(n));
            self.state = EwmhState {
                fullscreen: has("_NET_WM_STATE_FULLSCREEN"),
                maximized: has("_NET_WM_STATE_MAXIMIZED_HORZ")
                    && has("_NET_WM_STATE_MAXIMIZED_VERT"),
                above: has("_NET_WM_STATE_ABOVE"),
                skip_taskbar: has("_NET_WM_STATE_SKIP_TASKBAR"),
                skip_pager: has("_NET_WM_STATE_SKIP_PAGER"),
                modal: has("_NET_WM_STATE_MODAL"),
                attention: has("_NET_WM_STATE_DEMANDS_ATTENTION"),
            };
            for &req in &self.requests {
                self.state.apply(c, req)
            }
        }
    }
}
