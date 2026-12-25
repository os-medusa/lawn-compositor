// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! DisplayRuntime::bindFrames token and completion routing. The production
//! renderer still supplies the source prepare/render phases.
use crate::{
    backend::drm::{
        drm_output_frames::OutputFrameEvent,
        drm_output_runtime::{DrmOutputRuntime, WeakDrmOutputRuntime},
    },
    compositor::{fence_watch::SurfaceDispatcher, output::Output, sub_surface::SurfaceHierarchy},
    render::output_scheduler::Reason,
    wayland::server_util::now_in_milliseconds,
};
use lawn_toolkit::base::signal::{Signal, Subscription};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    io,
    rc::Rc,
};

/// One source DisplayRuntime nextFrameToken, shared by every bound output.
#[derive(Default)]
pub struct FrameTokens(Cell<u64>);
impl FrameTokens {
    fn next(&self) -> u64 {
        let next = self
            .0
            .get()
            .checked_add(1)
            .expect("frame generation exhaustion");
        self.0.set(next);
        next
    }
}

pub struct OutputFrameBinding {
    compositor: SurfaceDispatcher,
    output: WeakDrmOutputRuntime,
    model: RefCell<Output>,
    allocator: Rc<FrameTokens>,
    tokens: RefCell<BTreeMap<u64, u64>>,
    subscriptions: RefCell<Vec<Subscription>>,
    pub output_drawn: Signal<(u64, u64)>,
    pub output_presented: Signal<(u64, u64)>,
    pub output_discarded: Signal<u64>,
    pub securely_presented: Signal<String>,
}
impl OutputFrameBinding {
    pub fn new(
        compositor: SurfaceDispatcher,
        runtime: &DrmOutputRuntime,
        model: Output,
        allocator: Rc<FrameTokens>,
        secure_scanout: bool,
    ) -> io::Result<Rc<Self>> {
        runtime.update(|driver| {
            driver.set_presentation_output(Some(model.presentation.clone()));
            driver.set_direct_scanout(true);
            driver.set_secure_scanout(secure_scanout);
        })?;
        let binding = Rc::new(Self {
            compositor: compositor.clone(),
            output: runtime.downgrade(),
            model: RefCell::new(model),
            allocator,
            tokens: RefCell::default(),
            subscriptions: RefCell::default(),
            output_drawn: Signal::default(),
            output_presented: Signal::default(),
            output_discarded: Signal::default(),
            securely_presented: Signal::default(),
        });
        let weak = Rc::downgrade(&binding);
        let events = runtime.events().connect(move |event| {
            if let Some(binding) = weak.upgrade() {
                binding.frame_event(event);
            }
        });
        let runtime = runtime.downgrade();
        let repaint = compositor.read(|tree| {
            tree.repaint_needed.connect(move |decoration| {
                if let Some(output) = runtime.upgrade() {
                    output.schedule_frame(
                        if decoration {
                            Reason::Decoration
                        } else {
                            Reason::Surface
                        },
                        false,
                    );
                }
            })
        });
        binding.subscriptions.borrow_mut().extend([events, repaint]);
        Ok(binding)
    }
    /// The source binding keeps its generation map when the connector is
    /// retained while its model changes.
    pub fn replace_model(&self, model: Output) -> io::Result<()> {
        let runtime = self.output.upgrade().ok_or(io::ErrorKind::NotConnected)?;
        let presentation = model.presentation.clone();
        let previous = self.model.replace(model);
        if let Err(error) =
            runtime.update(|driver| driver.set_presentation_output(Some(presentation)))
        {
            self.model.replace(previous);
            return Err(error);
        }
        Ok(())
    }

    fn prepare(
        &self,
        local_generation: u64,
        work: impl FnOnce(u64, &Output, &mut SurfaceHierarchy),
    ) -> io::Result<u64> {
        if let Some(token) = self.tokens.borrow().get(&local_generation).copied() {
            return Ok(token);
        }
        let token = self.allocator.next();
        let model = self.model.borrow().clone();
        self.tokens.borrow_mut().insert(local_generation, token);
        if let Err(error) = self.compositor.mutate(|tree| work(token, &model, tree)) {
            self.tokens.borrow_mut().remove(&local_generation);
            let _ = self.compositor.frame_discarded_all(token);
            return Err(error);
        }
        Ok(token)
    }

    /// Lower-level entry point for a host that has already installed the
    /// output context and uploaded source textures.
    pub fn submit_prepared_frame(&self, local_generation: u64) -> io::Result<u64> {
        self.prepare(local_generation, |token, model, tree| {
            tree.frame_submitted_for_output(model.logical_bounds(), token)
        })
    }
    fn frame_event(&self, event: OutputFrameEvent) {
        match event {
            OutputFrameEvent::ImagePresented {
                frame,
                monotonic_ns,
            } => {
                let token = self.tokens.borrow().get(&frame).copied();
                if let Some(token) = token {
                    self.output_presented.emit((token, monotonic_ns));
                }
            }
            OutputFrameEvent::Drawn { frame, aimed_ns } => {
                let token = self.tokens.borrow().get(&frame).copied();
                if let Some(token) = token {
                    let _ = self
                        .compositor
                        .frame_drawn_all(now_in_milliseconds(), token);
                    self.output_drawn.emit((token, aimed_ns));
                }
            }
            OutputFrameEvent::Presented { frame, .. } => {
                let token = self.tokens.borrow_mut().remove(&frame);
                if token.is_some()
                    && self
                        .output
                        .upgrade()
                        .is_some_and(|output| output.last_presented_secure())
                {
                    let id = self.model.borrow().display_id.clone();
                    self.securely_presented.emit(id);
                }
            }
            OutputFrameEvent::Discarded { frame } => {
                let token = self.tokens.borrow_mut().remove(&frame);
                if let Some(token) = token {
                    self.output_discarded.emit(token);
                    let _ = self.compositor.frame_discarded_all(token);
                }
            }
            _ => {}
        }
    }
}
