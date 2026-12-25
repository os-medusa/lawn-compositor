// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! CompositorShell::scheduleSceneSync / syncSceneToClients.
use crate::{
    compositor::fence_watch::SurfaceDispatcher,
    wayland::{
        input_method_globals::InputMethodGlobals,
        protocols::{ProtocolState, wl_output::OutputId},
        server::Server,
    },
};
use lawn_toolkit::base::{event_loop::EventLoop, timer::Timer};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};

pub struct SceneSync {
    compositor: SurfaceDispatcher,
    server: Weak<Server<ProtocolState>>,
    input_method: RefCell<Option<Weak<InputMethodGlobals>>>,
    output_globals: RefCell<Vec<OutputId>>,
    updating_output: Cell<bool>,
    stopped: Cell<bool>,
    timer: Rc<Timer>,
}
impl SceneSync {
    pub fn new(
        compositor: SurfaceDispatcher,
        server: &Rc<Server<ProtocolState>>,
        event_loop: &Rc<EventLoop>,
    ) -> Rc<Self> {
        let timer = Timer::new(event_loop);
        timer.set_single_shot(true);
        let this = Rc::new(Self {
            compositor,
            server: Rc::downgrade(server),
            input_method: RefCell::default(),
            output_globals: RefCell::default(),
            updating_output: Cell::new(false),
            stopped: Cell::new(false),
            timer,
        });
        let weak = Rc::downgrade(&this);
        this.timer.on_timeout(move |_| {
            if let Some(sync) = weak.upgrade() {
                sync.sync_scene_to_clients();
            }
        });
        this
    }
    pub fn set_output_globals(&self, output_globals: Vec<OutputId>) {
        self.output_globals.replace(output_globals);
    }
    pub fn set_updating_output(&self, value: bool) {
        self.updating_output.set(value);
    }
    pub fn set_input_method(&self, input_method: Option<&Rc<InputMethodGlobals>>) {
        self.input_method.replace(input_method.map(Rc::downgrade));
    }
    pub fn schedule(&self) {
        if !self.stopped.get() && !self.timer.is_active() {
            let _ = self.timer.start();
        }
    }
    pub fn stop(&self) {
        self.stopped.set(true);
        self.timer.stop();
        self.input_method.take();
        self.output_globals.borrow_mut().clear();
    }
    fn sync_scene_to_clients(&self) {
        if self.stopped.get() {
            return;
        }
        let Some(server) = self.server.upgrade() else {
            return;
        };
        let Ok((registry, resources, inhibition)) = server.with_state(|s| {
            (
                s.outputs.clone(),
                s.surface_resources.clone(),
                s.idle_inhibition(),
            )
        }) else {
            self.schedule();
            return;
        };
        let Ok(moved) = self.compositor.mutate(|tree| {
            let moved = tree.take_moved_surfaces();
            for &id in &moved {
                // An observer may destroy any live surface. IDs are never reused.
                tree.notify_output_scale_changed(id);
            }
            moved
        }) else {
            self.schedule();
            return;
        };
        if !self.updating_output.get() && !moved.is_empty() {
            for id in self.output_globals.borrow().clone() {
                registry.update_moved_membership(id, &self.compositor, &resources, &moved);
            }
        }
        // Original ProtocolGlobals::sceneChanged order; service callbacks
        // run after the hierarchy and native protocol state borrows end.
        if let Some(inhibition) = inhibition {
            inhibition.scene_changed.emit(());
        }
        if let Some(input_method) = self.input_method.borrow().as_ref().and_then(Weak::upgrade) {
            input_method.scene_changed();
        }
    }
}
