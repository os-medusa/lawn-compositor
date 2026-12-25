// Copyright 2017 The ChromiumOS Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.sommelier file.
// Upstream: chromiumos/platform2/vm_tools/sommelier/sommelier.cc (selection handlers)
// Revision: aa8a57908bdcff297e229679dc3240b1b108f57e
//! The real X11 GetAtomName requests and GetInputFocus barrier from the
//! TARGETS branch of SelectionBridge::readProperty. Replies run through
//! Xwm's nonblocking FIFO and the installed source is the normal Seat source.
use super::{
    selection_bridge::{Atoms, ImportedSource, OwnerState},
    xwm_replies::ReplyPump,
};
use crate::clipboard::selection::SelectionController;
use std::rc::Rc;
use x11rb::{
    connection::Connection,
    errors::ConnectionError,
    protocol::xproto::{ConnectionExt as _, GetPropertyReply},
};

pub fn resolve_targets(
    pump: &ReplyPump,
    owner: &Rc<OwnerState>,
    source: &Rc<ImportedSource>,
    controller: &Rc<SelectionController>,
    generation: u64,
    atoms: Atoms,
    reply: &GetPropertyReply,
    save_next: impl FnOnce() + 'static,
) -> Result<bool, ConnectionError> {
    if generation != owner.generation() {
        return Ok(false);
    }
    let Some(targets) = atoms.imported_targets(reply) else {
        return Ok(false);
    };
    for target in targets {
        let owner = Rc::downgrade(owner);
        let source = source.clone();
        pump.reply(
            |c| c.get_atom_name(target),
            move |r| {
                if let (Some(owner), Some(reply)) = (owner.upgrade(), r) {
                    owner.atom_named(&source, atoms, target, &reply);
                }
            },
        )?;
        pump.connection().flush()?;
    }
    let owner = Rc::downgrade(owner);
    let controller = Rc::downgrade(controller);
    let source = source.clone();
    pump.reply(
        |c| c.get_input_focus(),
        move |reply| {
            if let (Some(_), Some(owner), Some(controller)) =
                (reply, owner.upgrade(), controller.upgrade())
                && owner.is_current(&source)
            {
                // C++ calls saveNext after setSource even if SelectionController
                // declined it (e.g. became isolated while replies were in flight).
                owner.install_if_current(&source, &controller);
                save_next();
            }
        },
    )?;
    pump.connection().flush()?;
    Ok(true)
}
