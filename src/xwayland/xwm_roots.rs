// Copyright 2017 The ChromiumOS Authors
// Copyright 2021 The ChromiumOS Authors
// Use of this source code is governed by the BSD license in LICENSE.sommelier.
// Upstream: chromiumos/platform2/vm_tools/sommelier/{sommelier,sommelier-window}.cc
// Revision: aa8a57908bdcff297e229679dc3240b1b108f57e
//! Xwm::roots uses the real WindowManager z-order and active flag, independent
//! of the sequence in which the X11 client windows were mapped.
use super::{
    surface_association::SurfaceAssociation, xwm_claim::ClaimedRoot, xwm_geometry::Coordinates,
};
use crate::wm::{window::Window as WmWindow, window_manager::WindowManager};
use lawn_toolkit::base::geometry::Rect;
use std::{cell::Cell, rc::Rc};
use x11rb::{
    errors::ConnectionError,
    protocol::xproto::{Atom, AtomEnum, ClientMessageEvent, PropMode, Window},
    wrapper::ConnectionExt as _,
    xcb_ffi::XCBConnection,
};
#[derive(Default)]
pub struct RootProperties {
    last_output: Cell<Rect>,
    last_work: Cell<Rect>,
}
impl RootProperties {
    pub fn changed(&self, manager: &WindowManager) -> bool {
        self.last_output.get() != manager.output_bounds()
            || self.last_work.get() != manager.work_area()
    }
    /// managed entries: XID, original map sequence, real compositor window.
    pub fn write(
        &self,
        c: &XCBConnection,
        claim: &ClaimedRoot,
        manager: &WindowManager,
        scale: f64,
        managed: &[(Window, u64, Rc<WmWindow>)],
    ) -> Result<(), ConnectionError> {
        if claim.root == 0 || claim.atom("_NET_DESKTOP_GEOMETRY") == 0 {
            return Ok(());
        }
        let output = manager.output_bounds();
        let work = manager.work_area();
        self.last_output.set(output);
        self.last_work.set(work);
        let coord = Coordinates {
            origin: output.top_left(),
            scale,
        };
        let desktop = coord.size_to_x(output.size());
        let org = coord.to_x(work.top_left());
        let area = coord.size_to_x(work.size());
        let prop = |name, ty: AtomEnum, data: &[u32]| {
            c.change_property32(PropMode::REPLACE, claim.root, claim.atom(name), ty, data)
                .map(|_| ())
        };
        prop(
            "_NET_DESKTOP_GEOMETRY",
            AtomEnum::CARDINAL,
            &[desktop.width as u32, desktop.height as u32],
        )?;
        prop(
            "_NET_WORKAREA",
            AtomEnum::CARDINAL,
            &[
                org.x as u32,
                org.y as u32,
                area.width as u32,
                area.height as u32,
            ],
        )?;
        prop("_NET_NUMBER_OF_DESKTOPS", AtomEnum::CARDINAL, &[1])?;
        prop("_NET_CURRENT_DESKTOP", AtomEnum::CARDINAL, &[0])?;
        let mut ordered = managed.iter().collect::<Vec<_>>();
        ordered.sort_unstable_by_key(|x| x.1);
        let list: Vec<u32> = ordered.into_iter().map(|x| x.0).collect();
        let mut stack = Vec::new();
        let mut active = 0;
        for wm in manager.windows() {
            for (id, _, w) in managed {
                if Rc::ptr_eq(w, &wm) {
                    stack.push(*id);
                    if wm.is_active() {
                        active = *id
                    }
                }
            }
        }
        prop("_NET_CLIENT_LIST", AtomEnum::WINDOW, &list)?;
        prop("_NET_CLIENT_LIST_STACKING", AtomEnum::WINDOW, &stack)?;
        prop("_NET_ACTIVE_WINDOW", AtomEnum::WINDOW, &[active])
    }
}
/// Xwm::event's WL_SURFACE_SERIAL branch after the XID lookup. A client
/// SendEvent is not the server's own serial announcement.
pub fn window_serial(
    association: &mut SurfaceAssociation,
    known_window: bool,
    serial_atom: Atom,
    event: &ClientMessageEvent,
) -> bool {
    if !known_window || event.format != 32 || event.type_ != serial_atom {
        return false;
    }
    if event.response_type & 0x80 == 0 {
        let d = event.data.as_data32();
        association.add_window(SurfaceAssociation::serial(d[0], d[1]), event.window);
    }
    true
}
