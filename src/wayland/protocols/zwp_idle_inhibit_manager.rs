// Copyright 2021 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/wayland/zwp_idle_inhibit_manager.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::ProtocolState;
use crate::{
    compositor::{
        fence_watch::SurfaceDispatcher,
        sub_surface::{SurfaceHierarchy, SurfaceId},
        surface_observer::{ObserverId, SurfaceObserver},
    },
    wayland::idle_inhibition::IdleInhibition,
};
use lawn_toolkit::base::signal::Subscription;
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};
use wayland_protocols::wp::idle_inhibit::zv1::server::{
    zwp_idle_inhibit_manager_v1 as manager, zwp_idle_inhibitor_v1 as inhibitor,
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
    backend::{ClientId, GlobalId},
};

pub(super) struct IdleInhibitor {
    active: Cell<bool>,
    scene_changed: RefCell<Subscription>,
    inhibition: Weak<IdleInhibition>,
    surface: Cell<Option<SurfaceId>>,
    observer: Cell<Option<ObserverId>>,
    dispatcher: SurfaceDispatcher,
}
impl IdleInhibitor {
    fn new(
        inhibition: &Rc<IdleInhibition>,
        surface: SurfaceId,
        dispatcher: SurfaceDispatcher,
    ) -> Rc<Self> {
        let this = Rc::new(Self {
            active: Cell::new(false),
            scene_changed: RefCell::default(),
            inhibition: Rc::downgrade(inhibition),
            surface: Cell::new(Some(surface)),
            observer: Cell::new(None),
            dispatcher: dispatcher.clone(),
        });
        let weak = Rc::downgrade(&this);
        *this.scene_changed.borrow_mut() = inhibition.scene_changed.connect(move |_| {
            let weak = weak.clone();
            dispatcher.mutate_when_idle(move |t| {
                if let Some(i) = weak.upgrade() {
                    i.update(t);
                }
            });
        });
        this
    }
    fn register(self: &Rc<Self>, t: &mut SurfaceHierarchy) {
        if let Some(id) = self.surface.get() {
            let obs: Rc<dyn SurfaceObserver> = self.clone();
            self.observer.set(t.add_surface_observer(id, &obs));
            if self.observer.get().is_none() {
                self.surface.set(None);
            }
            self.update(t);
        }
    }
    fn update(&self, t: &SurfaceHierarchy) {
        // Source IdleInhibitor::update uses isShownOnAnyOutput. A mapped
        // surface may nevertheless be off every lit head or fully covered;
        // it must not keep the session awake in that case.
        let active = self
            .surface
            .get()
            .is_some_and(|s| t.is_shown_on_any_output(s));
        if active != self.active.replace(active) {
            if let Some(i) = self.inhibition.upgrade() {
                if active {
                    i.acquire();
                } else {
                    i.release();
                }
            }
        }
    }
    fn detach(&self, t: &mut SurfaceHierarchy) {
        if let (Some(id), Some(obs)) = (self.surface.take(), self.observer.take()) {
            t.remove_surface_observer(id, obs);
        }
        self.update(t);
    }
}
impl SurfaceObserver for IdleInhibitor {
    fn on_surface_destroying(&self, t: &mut SurfaceHierarchy, _: SurfaceId) {
        self.detach(t);
    }
    fn on_surface_commit(&self, t: &mut SurfaceHierarchy, _: SurfaceId) {
        self.update(t);
    }
}
impl Drop for IdleInhibitor {
    fn drop(&mut self) {
        self.scene_changed.get_mut().reset();
        if let (Some(id), Some(observer)) = (self.surface.take(), self.observer.take()) {
            self.dispatcher
                .mutate_when_idle(move |t| t.remove_surface_observer(id, observer));
        }
        if self.active.get() {
            if let Some(i) = self.inhibition.upgrade() {
                i.release();
            }
        }
    }
}
pub(super) fn create_idle_inhibit_manager_global(display: &DisplayHandle) -> GlobalId {
    display.create_global::<ProtocolState, manager::ZwpIdleInhibitManagerV1, _>(1, ())
}
impl GlobalDispatch<manager::ZwpIdleInhibitManagerV1, ()> for ProtocolState {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        r: New<manager::ZwpIdleInhibitManagerV1>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(r, ());
    }
}
impl Dispatch<manager::ZwpIdleInhibitManagerV1, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &manager::ZwpIdleInhibitManagerV1,
        request: manager::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let manager::Request::CreateInhibitor { id, surface } = request {
            let r = init.init(id, ());
            if let (Some(s), Some(g)) = (
                state.surface_resources.surface_from_resource(&surface),
                state.idle_globals.as_ref(),
            ) {
                let i = IdleInhibitor::new(&g.inhibition, s, state.surfaces.clone());
                state.surfaces.mutate_when_idle({
                    let i = i.clone();
                    move |t| i.register(t)
                });
                state.idle_inhibitors.insert(r.id(), i);
            }
        }
    }
}
impl Dispatch<inhibitor::ZwpIdleInhibitorV1, ()> for ProtocolState {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &inhibitor::ZwpIdleInhibitorV1,
        _: inhibitor::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
    fn destroyed(state: &mut Self, _: ClientId, r: &inhibitor::ZwpIdleInhibitorV1, _: &()) {
        if let Some(i) = state.idle_inhibitors.remove(&r.id()) {
            state.surfaces.mutate_when_idle(move |t| i.detach(t));
        }
    }
}
