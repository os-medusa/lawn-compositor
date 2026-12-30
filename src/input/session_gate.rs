// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//
// Modelled on chromium/src/ash/wm/event_client_impl.cc
// (EventClientImpl::GetCanProcessEventsWithinSubtree) and
// chromium/src/ash/wm/window_util.cc (GetBlockingContainersForRoot).
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::event_sink::EventSink;
use crate::{compositor::sub_surface::SurfaceId, scene::node::NodeRef};
use std::rc::Rc;

/// A restrictive gate has no fallback to the normal input tree.
pub trait SessionGate {
    fn restricts_input(&self) -> bool;
    fn secure_input(&self) -> Option<Rc<dyn EventSink>> {
        None
    }
    /// None means nothing is targetable.
    fn input_root(&self) -> Option<NodeRef>;
    fn allows_focus(&self, surface: Option<SurfaceId>) -> bool;
    /// Windows never live in the secure container.
    fn allows_activation(&self) -> bool;
    /// Scope of a new surface touch contact during synchronous fan-out.
    /// Static gates have no generation source; Seat still checks the same
    /// gate, route and target. Dynamic gates must override this using their
    /// authority epoch, including a revoke followed by immediate return.
    /// A restricted gate admitting a secure surface root is distinct from
    /// ordinary application focus permission.
    fn touch_down_epoch(&self) -> Option<u64> {
        (!self.restricts_input() || self.input_root().is_some()).then_some(0)
    }
    /// Authorization for a delayed clipboard paste. The real session
    /// overrides this with its transition epoch and full awake/seat policy.
    fn clipboard_paste_epoch(&self) -> Option<u64> {
        self.allows_activation().then_some(0)
    }
}
