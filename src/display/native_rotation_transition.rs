// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! DisplayRuntime::captureOutgoingFrames. Reuse the existing internal native
//! capture owner and source ScreenTransitionNode, before output model/layout
//! publication. An unproved capture never prevents applying the new layout.
use super::{
    display_types::{AppliedConfiguration, DisplayId},
    native_initial_outputs::{NativeBoundHead, NativeInitialOutputs},
};
use crate::{
    compositor::{fence_watch::SurfaceDispatcher, output::OutputTransform},
    core::{capture_runtime::CaptureRuntime, shell_desks_runtime::ShellDesksRuntime},
    scene::{
        node::NodeRef,
        screen_transition_node::{Paint, ScreenTransitionNode},
    },
    session::{
        session_controller::{SessionController, SessionObserverId},
        session_state::{SessionObserver, SessionState},
    },
    wm::{types::WindowRole, window_manager::WindowManager},
};
use lawn_toolkit::base::{event_loop::EventLoop, geometry::Rect, timer::Timer};
use std::{
    cell::{Cell, RefCell},
    io,
    rc::{Rc, Weak},
    time::Duration,
};

const SCREEN_TRANSITION_TIMEOUT: Duration = Duration::from_millis(1000);
pub(crate) struct RotationDependencies<'a> {
    pub event_loop: &'a Rc<EventLoop>,
    pub capture: &'a Rc<CaptureRuntime>,
    pub compositor: SurfaceDispatcher,
    pub outputs: &'a Rc<NativeInitialOutputs>,
    pub windows: &'a Rc<WindowManager>,
    pub session: &'a Rc<SessionController>,
    pub effects: &'a ShellDesksRuntime,
    pub background_ready: Rc<dyn Fn() -> bool>,
}
struct Candidate {
    head: Rc<NativeBoundHead>,
    name: String,
    outgoing: Rect,
    cover: Rect,
    degrees: i32,
}
struct TrackedSurface {
    window: u64,
    revision: u64,
}
pub(crate) struct NativeRotationTransition {
    this: Weak<Self>,
    capture: Weak<CaptureRuntime>,
    compositor: SurfaceDispatcher,
    outputs: Weak<NativeInitialOutputs>,
    windows: Weak<WindowManager>,
    session: Rc<SessionController>,
    observer: Cell<Option<SessionObserverId>>,
    transition: NodeRef,
    // Exact native owners that actually belonged to the previous published
    // logical layout; disabled/replaced/provisional heads are not old frames.
    published_heads: RefCell<Vec<(DisplayId, Weak<NativeBoundHead>)>>,
    // Retain identities, not the native heads or their scanout storage.
    frame_heads: RefCell<Vec<(String, Weak<NativeBoundHead>)>>,
    retained_layers: [NodeRef; 2],
    effects_visible: Rc<dyn Fn() -> bool>,
    background_ready: Rc<dyn Fn() -> bool>,
    deadline: Rc<Timer>,
}
impl NativeRotationTransition {
    pub(crate) fn new(d: RotationDependencies<'_>) -> io::Result<Rc<Self>> {
        let deadline = Timer::new(d.event_loop);
        deadline.set_single_shot(true);
        let this = Rc::new_cyclic(|weak| Self {
            this: weak.clone(),
            capture: Rc::downgrade(d.capture),
            compositor: d.compositor,
            outputs: Rc::downgrade(d.outputs),
            windows: Rc::downgrade(d.windows),
            session: d.session.clone(),
            observer: Cell::new(None),
            transition: d.capture.screen_transition_node(),
            published_heads: RefCell::default(),
            frame_heads: RefCell::default(),
            retained_layers: [d.effects.switch.clone(), d.effects.move_window.clone()],
            effects_visible: d.effects.effects_visible_predicate(),
            background_ready: d.background_ready,
            deadline: deadline.clone(),
        });
        let weak = Rc::downgrade(&this);
        this.transition
            .with(|node| {
                ScreenTransitionNode::set_render_allowed(
                    node,
                    Some(Rc::new(move || {
                        weak.upgrade()
                            .is_some_and(|owner| owner.allowed() && owner.frame_owners_current())
                    })),
                )
            })
            .ok_or(io::ErrorKind::NotConnected)?;
        let weak = Rc::downgrade(&this);
        deadline.on_timeout(move |_| {
            if let Some(owner) = weak.upgrade() {
                owner.deadline();
            }
        });
        let observer: Rc<dyn SessionObserver> = this.clone();
        this.observer
            .set(Some(this.session.add_observer(&observer)));
        Ok(this)
    }
    fn allowed(&self) -> bool {
        self.capture.upgrade().is_some_and(|capture| {
            capture.rotation_allowed(&self.retained_layers, (self.effects_visible)())
        })
    }
    fn cancel(&self) {
        self.deadline.stop();
        self.frame_heads.borrow_mut().clear();
        self.transition.with(ScreenTransitionNode::cancel);
    }
    fn has_frame(&self, name: &str) -> bool {
        self.transition
            .with(|node| {
                node.behavior::<ScreenTransitionNode>()
                    .is_some_and(|transition| transition.has_frame_for(name))
            })
            .unwrap_or(false)
    }
    fn frame_owners_current(&self) -> bool {
        let frames = self.frame_heads.borrow();
        !frames.is_empty()
            && self.outputs.upgrade().is_some_and(|outputs| {
                let heads = outputs.heads();
                frames.iter().all(|(name, owner)| {
                    owner.upgrade().is_some_and(|owner| {
                        heads.iter().any(|head| {
                            Rc::ptr_eq(head, &owner) && head.output.binding.model().name == *name
                        })
                    })
                })
            })
    }
    fn owns_frame(&self, head: &Rc<NativeBoundHead>) -> bool {
        let name = head.output.binding.model().name;
        self.frame_heads.borrow().iter().any(|(n, owner)| {
            n == &name
                && owner
                    .upgrade()
                    .is_some_and(|owner| Rc::ptr_eq(&owner, head))
        }) && self.has_frame(&name)
    }
    fn retire_removed_frames(&self, applied: &AppliedConfiguration) {
        let active = self
            .transition
            .with(|node| {
                node.behavior::<ScreenTransitionNode>()
                    .is_some_and(|transition| transition.is_active())
            })
            .unwrap_or(false);
        if !active {
            self.frame_heads.borrow_mut().clear();
            return;
        }
        let still_configured = self.frame_heads.borrow().iter().all(|(_, owner)| {
            owner.upgrade().is_some_and(|owner| {
                let id = DisplayId::new(&owner.output.binding.model().display_id);
                applied
                    .logical_displays
                    .iter()
                    .any(|logical| logical.has_destination(&id))
            })
        });
        if !still_configured || !self.frame_owners_current() {
            self.cancel();
        }
    }
    fn deadline(&self) {
        if !self.allowed() || !self.frame_owners_current() {
            self.cancel();
            return;
        }
        // A parked/removed output cannot advance its own scene animation.
        // Retire held images when none of their native heads is still lit.
        let lit = self.outputs.upgrade().is_some_and(|outputs| {
            outputs.heads().iter().any(|head| {
                self.owns_frame(head)
                    && head
                        .output
                        .runtime
                        .inspect(|driver| driver.enabled() && !driver.blanked())
                        .unwrap_or(true)
            })
        });
        if lit {
            self.transition.with(|node| node.notify_changed());
        } else {
            self.cancel();
        }
    }
    fn candidates(
        &self,
        applied: &AppliedConfiguration,
        heads: &[Rc<NativeBoundHead>],
    ) -> Vec<Candidate> {
        let published = self.published_heads.borrow();
        heads
            .iter()
            .filter_map(|head| {
                let model = head.output.binding.model();
                // Initial/unpublished models have no logical extent. They cannot
                // constitute an old visible frame for a rotation transition.
                if model.logical_extent.is_empty() {
                    return None;
                }
                let id = DisplayId::new(&model.display_id);
                if !published.iter().any(|(old_id, old)| {
                    old_id == &id && old.upgrade().is_some_and(|old| Rc::ptr_eq(&old, head))
                }) {
                    return None;
                }
                let logical = applied
                    .logical_displays
                    .iter()
                    .find(|logical| logical.has_destination(&id))?;
                let old = match model.transform {
                    OutputTransform::Normal => 0,
                    OutputTransform::Rotate90 => 1,
                    OutputTransform::Rotate180 => 2,
                    OutputTransform::Rotate270 => 3,
                };
                let new = logical.rotation.raw();
                if new >= 4 || old == new {
                    return None;
                }
                let degrees = [0, 90, -180, -90][((new + 4 - old) % 4) as usize];
                let outgoing = model.logical_bounds();
                Some(Candidate {
                    head: head.clone(),
                    name: model.name,
                    outgoing,
                    cover: logical.bounds,
                    degrees,
                })
            })
            .collect()
    }
    fn tracked(
        &self,
        outgoing: &[Rect],
        mut covers: Vec<Rect>,
    ) -> Option<(Vec<TrackedSurface>, Vec<Rect>)> {
        let windows = self.windows.upgrade()?;
        self.compositor
            .try_read(|tree| {
                let mut tracked = Vec::new();
                let mut has_desktop = false;
                for window in windows.windows() {
                    if !matches!(
                        window.role(),
                        WindowRole::Desktop | WindowRole::Panel | WindowRole::Dock
                    ) {
                        continue;
                    }
                    let Some(node) = window.surface_node(tree) else {
                        continue;
                    };
                    node.with(|node| {
                        if !node.is_effectively_visible() {
                            return;
                        }
                        has_desktop |= window.role() == WindowRole::Desktop;
                        if outgoing
                            .iter()
                            .any(|bounds| node.absolute_geometry().intersects(*bounds))
                        {
                            tracked.push(TrackedSurface {
                                window: window.id(),
                                revision: node.content_revision(),
                            });
                        }
                    });
                }
                if !has_desktop {
                    covers.clear();
                }
                (tracked, covers)
            })
            .ok()
    }
    fn ready(&self, tracked: &[TrackedSurface], covers: &[Rect]) -> bool {
        if !self.allowed() || !(self.background_ready)() {
            return false;
        }
        let Some(windows) = self.windows.upgrade() else {
            return false;
        };
        self.compositor
            .try_read(|tree| {
                for old in tracked {
                    if windows
                        .window_by_id(old.window)
                        .and_then(|window| window.surface_node(tree))
                        .is_some_and(|node| {
                            node.with(|node| {
                                node.is_effectively_visible()
                                    && node.content_revision() == old.revision
                            })
                            .unwrap_or(false)
                        })
                    {
                        return false;
                    }
                }
                covers.iter().all(|bounds| {
                    windows.windows().iter().any(|window| {
                        window.role() == WindowRole::Desktop
                            && window.surface_node(tree).is_some_and(|node| {
                                node.with(|node| {
                                    node.is_effectively_visible()
                                        && node.absolute_geometry().contains_rect(*bounds)
                                })
                                .unwrap_or(false)
                            })
                    })
                })
            })
            .unwrap_or(false)
    }
    pub(crate) fn capture_outgoing(
        &self,
        applied: &AppliedConfiguration,
        heads: &[Rc<NativeBoundHead>],
    ) {
        if !self.allowed() || applied.logical_displays.is_empty() {
            self.cancel();
            return;
        }
        self.retire_removed_frames(applied);
        self.transition.with(ScreenTransitionNode::stop_animating);
        let candidates = self.candidates(applied, heads);
        if candidates.is_empty() {
            return;
        }
        let Some(capture) = self.capture.upgrade() else {
            return;
        };
        let epoch = capture.rotation_epoch();
        let pairs = candidates
            .iter()
            .map(|c| (c.head.clone(), c.degrees))
            .collect::<Vec<_>>();
        let frames = capture.capture_rotation_outputs(
            &pairs,
            &self.retained_layers,
            self.effects_visible.as_ref(),
        );
        if frames.is_empty() || !self.allowed() {
            return;
        }
        // Do not attach a snapshot generated against a replaced output owner.
        let Some(outputs) = self.outputs.upgrade() else {
            return;
        };
        let current = outputs.heads();
        if current.len() != heads.len()
            || !heads
                .iter()
                .zip(&current)
                .all(|(old, new)| Rc::ptr_eq(old, new))
        {
            return;
        }
        let outgoing = candidates
            .iter()
            .filter(|c| frames.contains_key(&c.name))
            .map(|c| c.outgoing)
            .collect::<Vec<_>>();
        let covers = candidates
            .iter()
            .filter(|c| frames.contains_key(&c.name))
            .map(|c| c.cover)
            .collect::<Vec<_>>();
        let Some((tracked, covers)) = self.tracked(&outgoing, covers) else {
            return;
        };
        // Reading the tracked windows drains deferred source callbacks.
        // Do not revive an old snapshot after a protection/layout transition.
        let current = outputs.heads();
        if !self.allowed()
            || capture.rotation_epoch() != epoch
            || current.len() != heads.len()
            || !heads
                .iter()
                .zip(&current)
                .all(|(old, now)| Rc::ptr_eq(old, now))
        {
            return;
        }
        self.frame_heads.replace(
            candidates
                .iter()
                .filter(|c| frames.contains_key(&c.name))
                .map(|c| (c.name.clone(), Rc::downgrade(&c.head)))
                .collect(),
        );
        let weak = self.this.clone();
        let paint: Paint = Rc::new(move |renderer| {
            if let Some(owner) = weak.upgrade()
                && owner.allowed()
                && let Some(capture) = owner.capture.upgrade()
            {
                capture.paint_rotation_layers(renderer, false);
            } else {
                renderer.fail_frame();
            }
        });
        let weak = self.this.clone();
        let ready = Rc::new(move || {
            weak.upgrade()
                .is_some_and(|owner| owner.ready(&tracked, &covers))
        });
        self.transition.with(|node| {
            ScreenTransitionNode::start(
                node,
                frames,
                Some(paint),
                Some(ready),
                SCREEN_TRANSITION_TIMEOUT.as_millis() as i64,
            )
        });
        if self.deadline.start_with(SCREEN_TRANSITION_TIMEOUT).is_err() {
            self.cancel();
        }
    }
    pub(crate) fn clear_layout(&self) {
        self.published_heads.borrow_mut().clear();
        self.cancel();
        self.transition
            .with(|node| node.set_geometry(Rect::default()));
    }
    pub(crate) fn publish_geometry(
        &self,
        applied: &AppliedConfiguration,
        heads: &[Rc<NativeBoundHead>],
        desktop: Rect,
    ) {
        self.retire_removed_frames(applied);
        let mut covered = Rect::default();
        let mut published = Vec::new();
        for head in heads {
            let model = head.output.binding.model();
            let id = DisplayId::new(&model.display_id);
            if let Some(logical) = applied
                .logical_displays
                .iter()
                .find(|logical| logical.has_destination(&id))
            {
                // An actual configured route, never the provisional horizontal
                // model installed before first KMS configuration.
                if head
                    .output
                    .runtime
                    .inspect(|driver| {
                        driver.route_proof()
                            == crate::backend::drm::drm_output_frames::RouteProof::Configured
                    })
                    .unwrap_or(false)
                {
                    published.push((id, Rc::downgrade(head)));
                }
                if self.owns_frame(head) {
                    covered = covered.united(logical.bounds);
                }
            }
        }
        self.published_heads.replace(published);
        if covered.is_empty() {
            self.cancel();
        }
        self.transition
            .with(|node| node.set_geometry(if covered.is_empty() { desktop } else { covered }));
    }
}
impl SessionObserver for NativeRotationTransition {
    fn on_session_state_changed(&self, state: SessionState) {
        if state != SessionState::Active {
            self.cancel();
        }
    }
    fn on_session_sleeping_changed(&self, sleeping: bool) {
        if sleeping {
            self.cancel();
        }
    }
    fn on_session_seat_active_changed(&self, active: bool) {
        if !active {
            self.cancel();
        }
    }
}
impl Drop for NativeRotationTransition {
    fn drop(&mut self) {
        self.cancel();
        self.transition
            .with(|node| ScreenTransitionNode::set_render_allowed(node, None));
        if let Some(observer) = self.observer.take() {
            self.session.remove_observer(observer);
        }
    }
}
