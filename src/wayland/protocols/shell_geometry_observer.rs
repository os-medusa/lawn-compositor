//! Read-only companion to the existing typed role manager, available only on
//! the original verified host's current passive registration.
pub mod protocol {
    #![allow(
        dead_code,
        non_camel_case_types,
        unused_unsafe,
        unused_variables,
        non_upper_case_globals,
        non_snake_case,
        unused_imports,
        missing_docs,
        clippy::all
    )]
    use super::super::unified_shell_role::protocol::*;
    use wayland_server;
    use wayland_server::protocol::*;
    pub mod __interfaces {
        use super::super::super::unified_shell_role::protocol::__interfaces::*;
        use wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/lawn-shell-geometry-observer-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_server_code!("protocols/lawn-shell-geometry-observer-v1.xml");
}

use super::{
    ProtocolState,
    layer_shell::SettledRestingGeometry,
    shell_surface_policy::PlacementTarget,
    unified_shell_role::{ManagerBinding, PassiveHostAvailability},
    wl_output::OutputId,
};
use crate::ipc::display_config_service::{DisplayConfigPublisherObservation, DisplayConfigService};
use lawn_toolkit::base::geometry::Rect;
use protocol::{
    lawn_shell_geometry_observer_v1 as observer, lawn_shell_geometry_publisher_v1 as publisher,
};
use std::{
    rc::{Rc, Weak},
    sync::Arc,
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak as WlWeak,
    backend::{ClientId, ObjectId},
};

pub(super) type Publisher = publisher::LawnShellGeometryPublisherV1;

/// Initial native placement selection is pinned to this manager/session.
/// Renewal of a read-only geometry observation never silently moves a
/// surface pinned to the native owner's selected output.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Targets {
    pub primary: OutputId,
    pub selected: OutputId,
}
impl Targets {
    pub(super) fn output(self, target: PlacementTarget) -> OutputId {
        match target {
            PlacementTarget::Primary => self.primary,
            PlacementTarget::Selected => self.selected,
        }
    }

    pub(super) fn select(
        settled: &SettledRestingGeometry,
        existing_selected: Option<OutputId>,
        selected_target: Rect,
    ) -> Option<Self> {
        let rows = settled
            .outputs
            .iter()
            .map(|row| (row.output, row.logical.primary, row.logical.bounds));
        let (primary, selected) = select_targets(rows, existing_selected, selected_target)?;
        Some(Self { primary, selected })
    }

    fn matches(self, settled: &SettledRestingGeometry) -> bool {
        let mut primary = settled.outputs.iter().filter(|row| row.logical.primary);
        primary.next().is_some_and(|row| row.output == self.primary)
            && primary.next().is_none()
            && settled
                .outputs
                .iter()
                .any(|row| row.output == self.selected)
    }
}

fn select_targets<T: Copy + PartialEq>(
    rows: impl Iterator<Item = (T, bool, Rect)> + Clone,
    existing_selected: Option<T>,
    selected_target: Rect,
) -> Option<(T, T)> {
    let mut primary = rows.clone().filter(|(_, primary, _)| *primary);
    let primary_target = primary.next()?.0;
    if primary.next().is_some() {
        return None;
    }
    let selected = if let Some(existing) =
        existing_selected.filter(|id| rows.clone().any(|(output, _, _)| output == *id))
    {
        existing
    } else {
        let mut targets = rows.filter(|(_, _, bounds)| *bounds == selected_target);
        let selected = targets.next()?.0;
        if targets.next().is_some() {
            return None;
        }
        selected
    };
    Some((primary_target, selected))
}

pub(super) struct Placement {
    pub manager: Weak<ManagerBinding>,
    pub epoch: u64,
    pub targets: Targets,
    pub registration: DisplayConfigPublisherObservation,
}
impl Placement {
    pub(super) fn matches(&self, manager: &Rc<ManagerBinding>, epoch: u64) -> bool {
        self.epoch == epoch
            && self.manager.ptr_eq(&Rc::downgrade(manager))
            && self.registration.registration_live()
    }
}

pub(super) struct PublisherBinding {
    resource: WlWeak<Publisher>,
    manager: Weak<ManagerBinding>,
    epoch: u64,
    source: DisplayConfigPublisherObservation,
    service: Weak<DisplayConfigService>,
    revision: u64,
    targets: Targets,
}
impl PublisherBinding {
    pub(super) fn new(
        resource: &Publisher,
        manager: &Rc<ManagerBinding>,
        epoch: u64,
        source: DisplayConfigPublisherObservation,
        service: &Rc<DisplayConfigService>,
        revision: u64,
        targets: Targets,
    ) -> Self {
        Self {
            resource: resource.downgrade(),
            manager: Rc::downgrade(manager),
            epoch,
            source,
            service: Rc::downgrade(service),
            revision,
            targets,
        }
    }

    pub(super) fn id(&self) -> ObjectId {
        self.resource.id()
    }

    /// Always observe on the idle native owner turn; never query settled
    /// geometry while mutating the SurfaceHierarchy or running reflow.
    fn owner_current(&self, placement: &Placement) -> bool {
        self.epoch == placement.epoch
            && self.manager.ptr_eq(&placement.manager)
            && self.targets == placement.targets
            && self
                .resource
                .upgrade()
                .ok()
                .and_then(|r| r.client())
                .zip(self.manager.upgrade())
                .is_some_and(|(client, manager)| manager.current(&client, self.epoch))
            && self.source.is_current()
    }

    /// Unrelated event-loop turns must not rebuild all output rows. The
    /// revision belongs to this exact service/manager and is never reused.
    pub(super) fn retained(&self, placement: &Placement) -> bool {
        self.owner_current(placement)
            && self
                .service
                .upgrade()
                .is_some_and(|service| service.retains_geometry_revision(self.revision))
    }

    /// Check the actual rows before issuing an observation or admitting a
    /// role. A retained revision alone is never authorization.
    pub(super) fn current(&self, placement: &Placement) -> bool {
        self.owner_current(placement)
            && self
                .service
                .upgrade()
                .and_then(|service| service.geometry_snapshot().ok())
                .is_some_and(|snapshot| {
                    snapshot.revision == self.revision
                        && snapshot.ready.is_some_and(|rows| {
                            rows.instance == self.source.instance()
                                && rows.seat == self.source.seat()
                                && self.targets.matches(&rows)
                        })
                })
    }

    pub(super) fn publish(&self) {
        let Ok(resource) = self.resource.upgrade() else {
            return;
        };
        let split = |value: u64| ((value >> 32) as u32, value as u32);
        let (lh, ll) = split(self.source.lifecycle_revision());
        let (gh, gl) = split(self.revision);
        // Preserve the current v1 wire order: primary then selected.
        let (dh, dl) = split(self.targets.primary.incarnation());
        let (ph, pl) = split(self.targets.selected.incarnation());
        resource.publisher(
            self.source.bus_guid().into(),
            self.source.unique_owner().into(),
            lh,
            ll,
            gh,
            gl,
            dh,
            dl,
            ph,
            pl,
        );
    }

    pub(super) fn withdraw(&self) -> Option<ClientId> {
        let resource = self.resource.upgrade().ok()?;
        let client = resource.client()?.id();
        resource.withdrawn();
        Some(client)
    }
}

pub(super) struct GlobalData(pub(super) Arc<PassiveHostAvailability>);
impl GlobalDispatch<observer::LawnShellGeometryObserverV1, GlobalData> for ProtocolState {
    fn can_view(client: Client, data: &GlobalData) -> bool {
        data.0.matches(&client)
    }
    fn bind(
        state: &mut Self,
        _: &DisplayHandle,
        client: &Client,
        new: New<observer::LawnShellGeometryObserverV1>,
        data: &GlobalData,
        init: &mut DataInit<'_, Self>,
    ) {
        let resource = init.init(new, data.0.clone());
        if !data.0.matches(client) || !state.passive_availability_current(&data.0) {
            resource.post_error(0u32, "Shell geometry observation unavailable");
        }
    }
}
impl Dispatch<observer::LawnShellGeometryObserverV1, Arc<PassiveHostAvailability>>
    for ProtocolState
{
    fn request(
        state: &mut Self,
        client: &Client,
        _: &observer::LawnShellGeometryObserverV1,
        request: observer::Request,
        availability: &Arc<PassiveHostAvailability>,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            observer::Request::Observe { id, manager } => {
                let publisher = init.init(id, ());
                state.observe_shell_geometry(client, &manager, &publisher, availability);
            }
            observer::Request::Destroy => {}
        }
    }
}
impl Dispatch<Publisher, ()> for ProtocolState {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &Publisher,
        _: publisher::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
    fn destroyed(state: &mut Self, _: ClientId, resource: &Publisher, _: &()) {
        state.retire_shell_geometry(&resource.id());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_policy_keeps_the_selected_panel_and_follows_only_applied_primary() {
        let a = Rect::new(0, 0, 800, 600);
        let b = Rect::new(800, 0, 800, 600);
        let rows = [(10, true, a), (20, false, b)];
        assert_eq!(select_targets(rows.into_iter(), None, b), Some((10, 20)));
        assert_eq!(
            select_targets(rows.into_iter(), Some(20), a),
            Some((10, 20))
        );
        let remapped = [(10, false, a), (30, true, b)];
        assert_eq!(
            select_targets(remapped.into_iter(), Some(20), a),
            Some((30, 10))
        );
    }

    #[test]
    fn ambiguous_or_absent_output_never_guesses() {
        let a = Rect::new(0, 0, 800, 600);
        let b = Rect::new(800, 0, 800, 600);
        assert_eq!(
            select_targets([(10, true, a), (20, true, b)].into_iter(), None, b),
            None
        );
        assert_eq!(select_targets([(10, false, a)].into_iter(), None, a), None);
        assert_eq!(select_targets([(10, true, a)].into_iter(), None, b), None);
        assert_eq!(
            select_targets([(10, true, a), (20, false, a)].into_iter(), None, a),
            None
        );
    }
}
