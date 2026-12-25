// Copyright 2017 The ChromiumOS Authors
// Copyright 2021 The ChromiumOS Authors
// Use of this source code is governed by the BSD license in LICENSE.sommelier.
// Upstream: chromiumos/platform2/vm_tools/sommelier/{sommelier,sommelier-window}.cc
// Revision: aa8a57908bdcff297e229679dc3240b1b108f57e
//! Xwm::setup through verified root subscription, redirection and selections.
//! Claiming a private X11 root is not full XWM readiness or window management.
use super::{xwm_replies::ReplyPump, xwm_resources::Resources};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    io,
    rc::{Rc, Weak},
};
use x11rb::{
    connection::{Connection, RequestConnection},
    cookie::VoidCookie,
    protocol::{composite, xproto::*},
    wrapper::ConnectionExt as _,
    xcb_ffi::XCBConnection,
};
const ATOMS: &[&str] = &[
    "WL_SURFACE_SERIAL",
    "_CUTEFISH_FOCUS_TIMESTAMP",
    "WM_PROTOCOLS",
    "WM_DELETE_WINDOW",
    "WM_TAKE_FOCUS",
    "WM_STATE",
    "WM_CHANGE_STATE",
    "WM_S0",
    "_NET_WM_CM_S0",
    "MANAGER",
    "UTF8_STRING",
    "_NET_WM_NAME",
    "_NET_WM_ICON",
    "_NET_SUPPORTING_WM_CHECK",
    "_NET_SUPPORTED",
    "_NET_CLIENT_LIST",
    "_NET_CLIENT_LIST_STACKING",
    "_NET_ACTIVE_WINDOW",
    "_NET_CLOSE_WINDOW",
    "_NET_WM_STATE",
    "_NET_WM_STATE_FULLSCREEN",
    "_NET_WM_STATE_MAXIMIZED_HORZ",
    "_NET_WM_STATE_MAXIMIZED_VERT",
    "_NET_WM_STATE_HIDDEN",
    "_NET_WM_STATE_FOCUSED",
    "_NET_WM_STATE_DEMANDS_ATTENTION",
    "_NET_WM_STATE_MODAL",
    "WM_CLIENT_LEADER",
    "_NET_STARTUP_ID",
    "_NET_WM_WINDOW_TYPE",
    "_NET_WM_WINDOW_TYPE_NORMAL",
    "_NET_WM_WINDOW_TYPE_DIALOG",
    "_NET_WM_WINDOW_TYPE_UTILITY",
    "_NET_WM_WINDOW_TYPE_MENU",
    "_NET_WM_WINDOW_TYPE_DROPDOWN_MENU",
    "_NET_WM_WINDOW_TYPE_POPUP_MENU",
    "_NET_WM_WINDOW_TYPE_TOOLTIP",
    "_NET_WM_WINDOW_TYPE_COMBO",
    "_NET_WM_WINDOW_TYPE_DND",
    "_NET_WM_WINDOW_TYPE_NOTIFICATION",
    "_MOTIF_WM_HINTS",
    "_GTK_FRAME_EXTENTS",
    "_NET_FRAME_EXTENTS",
    "_NET_REQUEST_FRAME_EXTENTS",
    "_NET_WM_MOVERESIZE",
    "_NET_DESKTOP_GEOMETRY",
    "_NET_WORKAREA",
    "_NET_CURRENT_DESKTOP",
    "_NET_NUMBER_OF_DESKTOPS",
    "_NET_WM_DESKTOP",
    "_XSETTINGS_S0",
    "_XSETTINGS_SETTINGS",
    "_NET_WM_PING",
    "_NET_WM_STATE_ABOVE",
    "_NET_WM_STATE_SKIP_TASKBAR",
    "_NET_WM_STATE_SKIP_PAGER",
    "WM_CLIENT_MACHINE",
    "_NET_WM_SYNC_REQUEST",
    "_NET_WM_SYNC_REQUEST_COUNTER",
    "_NET_WM_WINDOW_OPACITY",
];
const SUPPORTED: &[&str] = &[
    "_NET_SUPPORTING_WM_CHECK",
    "_NET_WM_NAME",
    "_NET_WM_ICON",
    "_NET_CLIENT_LIST",
    "_NET_CLIENT_LIST_STACKING",
    "_NET_ACTIVE_WINDOW",
    "_NET_CLOSE_WINDOW",
    "_NET_WM_STATE",
    "_NET_WM_STATE_FULLSCREEN",
    "_NET_WM_STATE_MAXIMIZED_HORZ",
    "_NET_WM_STATE_MAXIMIZED_VERT",
    "_NET_WM_STATE_HIDDEN",
    "_NET_WM_STATE_FOCUSED",
    "_NET_WM_STATE_DEMANDS_ATTENTION",
    "_NET_WM_STATE_MODAL",
    "_NET_WM_STATE_ABOVE",
    "_NET_WM_STATE_SKIP_TASKBAR",
    "_NET_WM_STATE_SKIP_PAGER",
    "_NET_WM_PING",
    "_NET_FRAME_EXTENTS",
    "_NET_REQUEST_FRAME_EXTENTS",
    "_NET_WM_MOVERESIZE",
    "_NET_DESKTOP_GEOMETRY",
    "_NET_WORKAREA",
    "_NET_NUMBER_OF_DESKTOPS",
    "_NET_CURRENT_DESKTOP",
    "_NET_WM_DESKTOP",
];
pub struct ClaimedRoot {
    pump: Weak<ReplyPump>,
    pub root: Window,
    support: Cell<Window>,
    atoms: RefCell<BTreeMap<&'static str, Atom>>,
    resources: Rc<RefCell<Resources>>,
    cursor_format: u32,
    claimed_wm: Cell<bool>,
    done: RefCell<Option<Box<dyn FnOnce(bool)>>>,
}
impl ClaimedRoot {
    pub fn start(
        pump: &Rc<ReplyPump>,
        root: Window,
        cursor_format: u32,
        resources: Rc<RefCell<Resources>>,
        done: impl FnOnce(bool) + 'static,
    ) -> io::Result<Rc<Self>> {
        let this = Rc::new(Self {
            pump: Rc::downgrade(pump),
            root,
            support: Cell::new(0),
            atoms: Default::default(),
            resources,
            cursor_format,
            claimed_wm: Cell::new(false),
            done: RefCell::new(Some(Box::new(done))),
        });
        for &name in ATOMS {
            let weak = Rc::downgrade(&this);
            pump.reply(
                move |c| c.intern_atom(false, name.as_bytes()),
                move |r| {
                    if let (Some(this), Some(r)) = (weak.upgrade(), r) {
                        this.atoms.borrow_mut().insert(name, r.atom);
                    }
                },
            )
            .map_err(io::Error::other)?;
        }
        let weak = Rc::downgrade(&this);
        pump.reply(
            |c| c.get_input_focus(),
            move |r| {
                let Some(this) = weak.upgrade() else { return };
                if r.is_none() || this.atoms.borrow().len() != ATOMS.len() || this.claim().is_err()
                {
                    this.finish(false)
                }
            },
        )
        .map_err(io::Error::other)?;
        pump.connection().flush().map_err(io::Error::other)?;
        Ok(this)
    }
    pub fn atom(&self, name: &str) -> Atom {
        self.atoms.borrow().get(name).copied().unwrap_or(0)
    }
    pub fn support(&self) -> Window {
        self.support.get()
    }
    fn finish(&self, ok: bool) {
        let done = self.done.borrow_mut().take();
        if let Some(done) = done {
            done(ok)
        }
    }
    fn claim(self: &Rc<Self>) -> io::Result<()> {
        let Some(p) = self.pump.upgrade() else {
            return Ok(());
        };
        let c = p.connection();
        let mask = EventMask::SUBSTRUCTURE_REDIRECT
            | EventMask::SUBSTRUCTURE_NOTIFY
            | EventMask::STRUCTURE_NOTIFY;
        // Voids are already checked on the libxcb backend; retain the sequence
        // instead of submitting it to x11rb's discarded-cookie event queue.
        fn keep(q: VoidCookie<'_, XCBConnection>) -> u64 {
            let seq = q.sequence_number();
            std::mem::forget(q);
            seq
        }
        let sub = keep(
            c.change_window_attributes(
                self.root,
                &ChangeWindowAttributesAux::new().event_mask(mask),
            )
            .map_err(io::Error::other)?,
        );
        let redir = keep(
            composite::redirect_subwindows(c, self.root, composite::Redirect::MANUAL)
                .map_err(io::Error::other)?,
        );
        let support = c.generate_id().map_err(io::Error::other)?;
        self.support.set(support);
        c.create_window(
            0,
            support,
            self.root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            0,
            &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )
        .map_err(io::Error::other)?;
        for window in [self.root, support] {
            c.change_property32(
                PropMode::REPLACE,
                window,
                self.atom("_NET_SUPPORTING_WM_CHECK"),
                AtomEnum::WINDOW,
                &[support],
            )
            .map_err(io::Error::other)?;
        }
        c.change_property8(
            PropMode::REPLACE,
            support,
            self.atom("_NET_WM_NAME"),
            self.atom("UTF8_STRING"),
            b"Cutefish",
        )
        .map_err(io::Error::other)?;
        let claim = |name: &str| -> io::Result<()> {
            let atom = self.atom(name);
            c.set_selection_owner(support, atom, x11rb::CURRENT_TIME)
                .map_err(io::Error::other)?;
            let event = ClientMessageEvent::new(
                32,
                self.root,
                self.atom("MANAGER"),
                [0, atom, support, 0, 0],
            );
            c.send_event(false, self.root, EventMask::STRUCTURE_NOTIFY, event)
                .map_err(io::Error::other)?;
            Ok(())
        };
        claim("_XSETTINGS_S0")?;
        self.resources.borrow().publish(
            &p,
            self.root,
            support,
            Some(self.atom("_XSETTINGS_SETTINGS")),
            self.cursor_format,
            false,
        )?;
        claim("WM_S0")?;
        claim("_NET_WM_CM_S0")?;
        let supported: Vec<u32> = SUPPORTED.iter().map(|name| self.atom(name)).collect();
        c.change_property32(
            PropMode::REPLACE,
            self.root,
            self.atom("_NET_SUPPORTED"),
            AtomEnum::ATOM,
            &supported,
        )
        .map_err(io::Error::other)?;
        let wm = self.atom("WM_S0");
        let cm = self.atom("_NET_WM_CM_S0");
        let weak = Rc::downgrade(self);
        p.reply(
            move |c| c.get_selection_owner(wm),
            move |r| {
                if let Some(this) = weak.upgrade() {
                    this.claimed_wm.set(r.is_some_and(|r| r.owner == support))
                }
            },
        )
        .map_err(io::Error::other)?;
        let weak = Rc::downgrade(self);
        p.reply(
            move |c| c.get_selection_owner(cm),
            move |r| {
                if let Some(this) = weak.upgrade()
                    && let Some(p) = this.pump.upgrade()
                {
                    // A response following both checked voids has arrived; no round trip.
                    let a = p.connection().check_for_error(sub);
                    let b = p.connection().check_for_error(redir);
                    this.finish(
                        this.claimed_wm.get()
                            && a.is_ok()
                            && b.is_ok()
                            && r.is_some_and(|r| r.owner == support),
                    );
                }
            },
        )
        .map_err(io::Error::other)?;
        c.flush().map_err(io::Error::other)
    }
}
