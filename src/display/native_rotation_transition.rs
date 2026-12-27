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
    compositor::{
        fence_watch::SurfaceDispatcher, output::OutputTransform, sub_surface::SurfaceHierarchy,
    },
    core::{capture_runtime::CaptureRuntime, shell_desks_runtime::ShellDesksRuntime},
    scene::{
        node::NodeRef,
        screen_transition_node::{Paint, ScreenTransitionNode},
    },
    session::{
        session_controller::{SessionController, SessionObserverId},
        session_state::{SessionObserver, SessionState},
    },
    wayland::privileged_client::ShellComponent,
    wm::{types::WindowRole, window_manager::WindowManager},
};
use lawn_toolkit::base::{event_loop::EventLoop, geometry::Rect, timer::Timer};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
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
        covers: Vec<Rect>,
    ) -> Option<(Vec<TrackedSurface>, Vec<Rect>)> {
        let windows = self.windows.upgrade()?;
        let supervised = self.capture.upgrade()?.rotation_shell_windows()?;
        self.compositor
            .try_read(|tree| {
                Self::track_shell_surfaces(tree, &windows, &supervised, outgoing, covers)
            })
            .ok()
    }
    // Wait only for the shell components whose old pixels participate in the
    // outgoing image. Ordinary layer-shell applications retain their own timing.
    fn track_shell_surfaces(
        tree: &SurfaceHierarchy,
        windows: &WindowManager,
        supervised: &BTreeMap<u64, ShellComponent>,
        outgoing: &[Rect],
        mut covers: Vec<Rect>,
    ) -> (Vec<TrackedSurface>, Vec<Rect>) {
        let mut tracked = Vec::new();
        let mut has_desktop = false;
        for window in windows.windows() {
            if !matches!(
                window.role(),
                WindowRole::Desktop | WindowRole::Panel | WindowRole::Dock
            ) && !(window.role() == WindowRole::Layer && supervised.contains_key(&window.id()))
            {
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
    }
    fn ready(&self, tracked: &[TrackedSurface], covers: &[Rect]) -> bool {
        if !self.allowed() || !(self.background_ready)() {
            return false;
        }
        let Some(windows) = self.windows.upgrade() else {
            return false;
        };
        self.compositor
            .try_read(|tree| Self::shell_surfaces_ready(tree, &windows, tracked, covers))
            .unwrap_or(false)
    }
    fn shell_surfaces_ready(
        tree: &SurfaceHierarchy,
        windows: &WindowManager,
        tracked: &[TrackedSurface],
        covers: &[Rect],
    ) -> bool {
        for old in tracked {
            if windows
                .window_by_id(old.window)
                .and_then(|window| window.surface_node(tree))
                .is_some_and(|node| {
                    node.with(|node| {
                        node.is_effectively_visible() && node.content_revision() == old.revision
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        compositor::{shm_pool::ShmPool, surface::SurfaceBuffer},
        core::main_loop::MainLoop,
        render::texture::PixelFormat,
        scene::scene::Scene,
        wm::{window::Window, window_manager::WindowInit},
    };
    use lawn_toolkit::base::geometry::{Point, Size};
    use std::fs::File;

    #[test]
    fn rotation_waits_for_supervised_layers_on_participating_output_only() {
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        let compositor =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let windows = WindowManager::new(compositor.clone(), main.event_loop().clone(), None);
        let left = Rect::new(0, 0, 1000, 800);
        let right = Rect::new(1000, 0, 1000, 800);
        let size = Size::new(100, 32);
        let file = File::from(
            rustix::fs::memfd_create("rotation-shell-test", rustix::fs::MemfdFlags::CLOEXEC)
                .unwrap(),
        );
        let bytes = size.width * size.height * 4;
        file.set_len(bytes as u64).unwrap();
        let pool = ShmPool::create(file.into(), bytes).unwrap();
        let pixels: Rc<dyn SurfaceBuffer> = Rc::new(
            pool.create_buffer(size, 0, size.width * 4, PixelFormat::Bgra8888)
                .unwrap(),
        );
        compositor
            .mutate(|tree| {
                windows.set_output_bounds(tree, left.united(right));
                let make_layer = |tree: &mut SurfaceHierarchy,
                                  application_id: &str,
                                  position: Point|
                 -> Rc<Window> {
                    let surface = tree.create_surface();
                    let window = windows
                        .create_window(
                            tree,
                            Some(surface),
                            WindowInit {
                                application_id: application_id.into(),
                                requested_size: size,
                                ..Default::default()
                            },
                        )
                        .unwrap();
                    window.set_role(tree, WindowRole::Layer);
                    tree.surface_mut(surface)
                        .unwrap()
                        .attach(Some(&pixels), Point::default());
                    tree.commit(surface);
                    window.set_bounds(tree, Rect::from_origin_size(position, size));
                    assert!(tree.is_mapped(surface));
                    let node = window.surface_node(tree).unwrap();
                    assert_eq!(
                        node.with(|n| n.absolute_geometry()),
                        Some(Rect::from_origin_size(position, size))
                    );
                    assert!(node.with(|n| n.is_effectively_visible()).unwrap());
                    window
                };
                let panel = make_layer(tree, "panel", Point::new(0, 0));
                let dock = make_layer(tree, "dock", Point::new(10, 700));
                let ordinary = make_layer(tree, "ru.medusium.lawn.Panel", Point::new(200, 0));
                let other_panel = make_layer(tree, "panel", Point::new(1000, 0));
                // This map is the result of the existing supervised-client
                // authorization lookup; the application IDs above have no
                // effect on membership.
                let supervised = BTreeMap::from([
                    (panel.id(), ShellComponent::Panel),
                    (dock.id(), ShellComponent::Dock),
                    (other_panel.id(), ShellComponent::Panel),
                ]);
                let (tracked, covers) = NativeRotationTransition::track_shell_surfaces(
                    tree,
                    &windows,
                    &supervised,
                    &[left],
                    vec![left],
                );
                let mut ids = tracked.iter().map(|old| old.window).collect::<Vec<_>>();
                ids.sort_unstable();
                let mut expected = [panel.id(), dock.id()];
                expected.sort_unstable();
                assert_eq!(ids, expected);
                assert!(covers.is_empty());
                let ready = |tree: &SurfaceHierarchy| {
                    NativeRotationTransition::shell_surfaces_ready(
                        tree, &windows, &tracked, &covers,
                    )
                };
                assert!(!ready(tree));
                // Geometry changes and callback-only commits do not count
                // as a newly drawn shell frame.
                panel.set_bounds(tree, Rect::new(50, 0, size.width, size.height));
                let root = panel.root_surface().unwrap();
                tree.commit(root);
                assert!(!ready(tree));
                let redraw = |tree: &mut SurfaceHierarchy, window: &Window| {
                    let root = window.root_surface().unwrap();
                    tree.surface_mut(root).unwrap().damage(Rect::from(size));
                    tree.commit(root);
                };
                redraw(tree, &panel);
                assert!(!ready(tree));
                // No need to wait for unrelated layer clients or the same
                // supervised Panel process on a stationary output.
                redraw(tree, &dock);
                assert!(ready(tree));
                assert!(ordinary.surface_node(tree).is_some());
                assert!(other_panel.surface_node(tree).is_some());

                // If a participating shell surface disappears, it cannot
                // contribute stale pixels to the incoming image.
                let (tracked, covers) = NativeRotationTransition::track_shell_surfaces(
                    tree,
                    &windows,
                    &supervised,
                    &[left],
                    vec![left],
                );
                redraw(tree, &panel);
                windows.destroy_window(tree, &dock);
                assert!(NativeRotationTransition::shell_surfaces_ready(
                    tree, &windows, &tracked, &covers,
                ));
                windows.shutdown(tree);
            })
            .unwrap();
    }
}
