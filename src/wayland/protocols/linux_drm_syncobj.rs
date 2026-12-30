// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/buffer.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::ProtocolState;
use crate::{
    compositor::{
        buffer::{BufferRelease, ReleaseDelivery, TimelineId},
        sub_surface::SurfaceId,
        surface::Surface,
    },
    render::{
        drm_syncobj::{ReleaseFailure, SyncobjDevice, SyncobjTimeline},
        sync_fence::SyncFence,
    },
    wayland::server::Server,
};
use std::{
    cell::{Cell, RefCell},
    io,
    rc::Rc,
};
use wayland_protocols::wp::linux_drm_syncobj::v1::server::{
    wp_linux_drm_syncobj_manager_v1 as manager, wp_linux_drm_syncobj_surface_v1 as surface,
    wp_linux_drm_syncobj_timeline_v1 as timeline,
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak as WlWeak,
    backend::{ClientId, GlobalId},
    protocol::__interfaces::WL_DISPLAY_INTERFACE,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct SyncobjDeviceId(u64);
#[derive(Clone, Copy, Debug, Default)]
pub struct SyncobjCommit {
    pub buffer: bool,
    pub explicit_sync_buffer: bool,
    pub acquire: bool,
    pub release: bool,
    pub conflicting: bool,
}
pub fn syncobj_commit_error(c: SyncobjCommit) -> Option<surface::Error> {
    use surface::Error::*;
    if !c.buffer {
        return (c.acquire || c.release).then_some(NoBuffer);
    }
    if !c.explicit_sync_buffer {
        return Some(UnsupportedBuffer);
    }
    if !c.acquire {
        return Some(NoAcquirePoint);
    }
    if !c.release {
        return Some(NoReleasePoint);
    }
    if c.conflicting {
        return Some(ConflictingPoints);
    }
    None
}
type FaultRoute = Rc<dyn Fn(ReleaseFailure)>;

enum DeliveryAttempt {
    Pending(FaultRoute),
    Finished(ReleaseDelivery),
}

pub struct TimelineRelease {
    timeline: Rc<dyn SyncobjTimeline>,
    point: u64,
    // Taken BEFORE crossing the external boundary. On error the original
    // proof cannot be replaced by an empty proof in Drop or on reentry.
    attempt: Cell<DeliveryAttempt>,
}
impl TimelineRelease {
    pub fn new(
        timeline: Rc<dyn SyncobjTimeline>,
        point: u64,
        on_failure: Rc<dyn Fn(ReleaseFailure)>,
    ) -> Self {
        Self {
            timeline,
            point,
            attempt: Cell::new(DeliveryAttempt::Pending(on_failure)),
        }
    }
}
impl BufferRelease for TimelineRelease {
    fn signal(&self, fence: SyncFence) -> ReleaseDelivery {
        use ReleaseDelivery::{Accepted, NotConfirmed};
        let on_failure = match self
            .attempt
            .replace(DeliveryAttempt::Finished(NotConfirmed))
        {
            DeliveryAttempt::Pending(route) => route,
            DeliveryAttempt::Finished(result) => {
                self.attempt.set(DeliveryAttempt::Finished(result));
                return result;
            }
        };
        let result = match self.timeline.signal(self.point, &fence) {
            Ok(()) => Accepted,
            // A signalled point cannot prove installation of a *pending* fence.
            Err(ReleaseFailure::Unconfirmed)
                if fence.is_signaled() && self.timeline.is_signaled(self.point) =>
            {
                Accepted
            }
            Err(error) => {
                on_failure(error);
                NotConfirmed
            }
        };
        self.attempt.set(DeliveryAttempt::Finished(result));
        result
    }
    fn timeline(&self) -> Option<TimelineId> {
        Some(self.timeline.id())
    }
    fn timeline_point(&self) -> u64 {
        self.point
    }
}
impl Drop for TimelineRelease {
    fn drop(&mut self) {
        self.signal(SyncFence::default());
    }
}

// Protocol requests replace pending metadata, not release obligations. Only a
// validated commit with a newly attached buffer may arm a TimelineRelease.
type Point = (Rc<dyn SyncobjTimeline>, u64);

#[derive(Default)]
struct PendingPoints {
    acquire: Option<Point>,
    release: Option<Point>,
}

/// A committed obligation outlives the extension and imported timeline objects.
/// Keep only the original server/client identity; disconnection is a terminal
/// session outcome, not successful delivery to external timeline waiters.
fn release_fault_route(state: &ProtocolState, client: ClientId) -> FaultRoute {
    let owner_loop = state.surfaces.owner_loop();
    let server = state.server.clone();
    let posted = Cell::new(false);
    Rc::new(move |failure| {
        if posted.replace(true) {
            return;
        }
        let Some(event_loop) = owner_loop.upgrade() else {
            return;
        };
        let server = server.clone();
        let client = client.clone();
        event_loop.post(move |_| {
            let Some(owner) = server.upgrade() else {
                return;
            };
            // A nested event-loop turn may still be inside Wayland dispatch.
            owner.after_dispatch(move || {
                let Some(server) = server.upgrade() else {
                    return;
                };
                if server.is_client_destroyed(&client) {
                    return;
                }
                let handle = server.handle().backend_handle();
                if let Ok(display) =
                    handle.object_for_protocol_id(client.clone(), &WL_DISPLAY_INTERFACE, 1)
                {
                    let message = match failure {
                        ReleaseFailure::NotIssued => {
                            c"cannot deliver committed DRM syncobj release"
                        }
                        ReleaseFailure::Unconfirmed => {
                            c"cannot confirm committed DRM syncobj release"
                        }
                    };
                    // wayland-server intentionally does not generate a
                    // wl_display Resource; the pinned core XML defines
                    // WL_DISPLAY_ERROR_IMPLEMENTATION as 3.
                    const IMPLEMENTATION_ERROR: u32 = 3;
                    handle.post_error(display, IMPLEMENTATION_ERROR, message.to_owned());
                }
                // The native backend marks a client killed but can otherwise
                // leave its idle socket open. Wake cleanup even under backpressure.
                server.disconnect_client(client);
            });
        });
    })
}

pub(super) struct SyncobjSurface {
    resource: WlWeak<surface::WpLinuxDrmSyncobjSurfaceV1>,
    pending: RefCell<PendingPoints>,
    release_fault: FaultRoute,
}

impl SyncobjSurface {
    fn prepare_commit(&self, model: &mut Surface) -> bool {
        let PendingPoints { acquire, release } = self.pending.take();
        let supported = model.pending_attachment_explicit_sync();
        let commit = SyncobjCommit {
            buffer: supported.is_some(),
            explicit_sync_buffer: supported == Some(true),
            acquire: acquire.is_some(),
            release: release.is_some(),
            conflicting: acquire
                .as_ref()
                .zip(release.as_ref())
                .is_some_and(|((at, ap), (rt, rp))| at.id() == rt.id() && ap >= rp),
        };
        if let Some(error) = syncobj_commit_error(commit) {
            if let Ok(resource) = self.resource.upgrade() {
                let message = match error {
                    surface::Error::NoBuffer => "a timeline point was set without a buffer",
                    surface::Error::UnsupportedBuffer => {
                        "the buffer cannot be synchronized explicitly"
                    }
                    surface::Error::NoAcquirePoint => {
                        "a buffer was committed without an acquire point"
                    }
                    surface::Error::NoReleasePoint => {
                        "a buffer was committed without a release point"
                    }
                    surface::Error::ConflictingPoints => {
                        "the release point does not follow the acquire point on the same timeline"
                    }
                    _ => "invalid syncobj commit",
                };
                resource.post_error(error, message);
            }
            return false;
        }
        if let (Some((at, ap)), Some((rt, rp))) = (acquire, release) {
            model.set_acquire_point(at, ap);
            model.set_buffer_release(Some(Rc::new(TimelineRelease::new(
                rt,
                rp,
                self.release_fault.clone(),
            ))));
        }
        true
    }
}

impl ProtocolState {
    pub(super) fn commit_native_surface(&self, id: SurfaceId) {
        self.mutate_surfaces(|tree| {
            if let Some(binding) = self.syncobj_surfaces.get(&id) {
                let Some(model) = tree.surface_mut(id) else {
                    return;
                };
                if !binding.prepare_commit(model) {
                    return;
                }
            }
            tree.commit(id);
        });
    }
}
/// Same probe as the source: create alone is insufficient. Both the
/// signal eventfd for a not-yet-submitted point and signaling must work.
pub fn create_linux_drm_syncobj_global(
    server: &Rc<Server<ProtocolState>>,
    device: Rc<dyn SyncobjDevice>,
) -> io::Result<Option<GlobalId>> {
    if !device.supports_timeline_wait_signal() {
        return Ok(None);
    }
    let id = server.with_state_mut(|state| {
        state.next_syncobj_device = state
            .next_syncobj_device
            .checked_add(1)
            .expect("syncobj device identity exhaustion");
        let id = SyncobjDeviceId(state.next_syncobj_device);
        state.syncobj_devices.insert(id, device);
        id
    })?;
    Ok(Some(
        server
            .handle()
            .create_global::<ProtocolState, manager::WpLinuxDrmSyncobjManagerV1, _>(1, id),
    ))
}
impl GlobalDispatch<manager::WpLinuxDrmSyncobjManagerV1, SyncobjDeviceId> for ProtocolState {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        r: New<manager::WpLinuxDrmSyncobjManagerV1>,
        id: &SyncobjDeviceId,
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(r, *id);
    }
}
impl Dispatch<manager::WpLinuxDrmSyncobjManagerV1, SyncobjDeviceId> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        r: &manager::WpLinuxDrmSyncobjManagerV1,
        request: manager::Request,
        id: &SyncobjDeviceId,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            manager::Request::GetSurface { id, surface } => {
                let surface_id = state
                    .surface_resources
                    .surface_from_resource(&surface)
                    .filter(|_| surface.client().is_some_and(|c| c.id() == client.id()));
                let Some(surface_id) = surface_id else {
                    init.init(id, None::<SurfaceId>);
                    return;
                };
                if state.syncobj_surfaces.contains_key(&surface_id) {
                    init.init(id, None::<SurfaceId>);
                    r.post_error(
                        manager::Error::SurfaceExists,
                        "the surface already has a synchronization object",
                    );
                    return;
                }
                let native = init.init(id, Some(surface_id));
                state.syncobj_surfaces.insert(
                    surface_id,
                    SyncobjSurface {
                        resource: native.downgrade(),
                        pending: RefCell::default(),
                        release_fault: release_fault_route(state, client.id()),
                    },
                );
            }
            manager::Request::ImportTimeline {
                id: timeline_id,
                fd,
            } => {
                let native = init.init(timeline_id, ());
                if let Some(timeline) = state
                    .syncobj_devices
                    .get(id)
                    .and_then(|d| d.import_timeline(fd))
                {
                    state.syncobj_timelines.insert(native.id(), timeline);
                } else {
                    r.post_error(
                        manager::Error::InvalidTimeline,
                        "the timeline could not be imported",
                    );
                }
            }
            _ => {}
        }
    }
}
impl Dispatch<surface::WpLinuxDrmSyncobjSurfaceV1, Option<SurfaceId>> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        r: &surface::WpLinuxDrmSyncobjSurfaceV1,
        request: surface::Request,
        id: &Option<SurfaceId>,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let (timeline, hi, lo, acquire) = match request {
            surface::Request::SetAcquirePoint {
                timeline,
                point_hi,
                point_lo,
            } => (timeline, point_hi, point_lo, true),
            surface::Request::SetReleasePoint {
                timeline,
                point_hi,
                point_lo,
            } => (timeline, point_hi, point_lo, false),
            _ => return,
        };
        let Some(binding) = id.and_then(|id| state.syncobj_surfaces.get_mut(&id)) else {
            r.post_error(
                surface::Error::NoSurface,
                "the associated wl_surface was destroyed",
            );
            return;
        };
        let Some(timeline) = state
            .syncobj_timelines
            .get(&timeline.id())
            .filter(|_| timeline.client().is_some_and(|c| c.id() == client.id()))
            .cloned()
        else {
            return;
        };
        let point = (u64::from(hi) << 32) | u64::from(lo);
        let pending = binding.pending.get_mut();
        if acquire {
            pending.acquire = Some((timeline, point));
        } else {
            pending.release = Some((timeline, point));
        }
    }
    fn destroyed(
        state: &mut Self,
        _: ClientId,
        r: &surface::WpLinuxDrmSyncobjSurfaceV1,
        id: &Option<SurfaceId>,
    ) {
        if let Some(id) = id {
            // A dead resource cannot remove a different live binding.
            if state
                .syncobj_surfaces
                .get(id)
                .is_some_and(|b| b.resource.id() == r.id())
            {
                state.syncobj_surfaces.remove(id);
            }
        }
    }
}
impl Dispatch<timeline::WpLinuxDrmSyncobjTimelineV1, ()> for ProtocolState {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &timeline::WpLinuxDrmSyncobjTimelineV1,
        _: timeline::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
    fn destroyed(state: &mut Self, _: ClientId, r: &timeline::WpLinuxDrmSyncobjTimelineV1, _: &()) {
        state.syncobj_timelines.remove(&r.id());
    }
}
