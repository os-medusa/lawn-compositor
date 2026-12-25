// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{
    window::Window,
    window_manager::{ManagerObserverId, WindowManager},
    window_manager_observer::WindowManagerObserver,
};
use crate::{
    compositor::{fence_watch::SurfaceDispatcher, sub_surface::SurfaceHierarchy},
    render::output_scheduler::monotonic_now,
};
use lawn_toolkit::base::timer::Timer;
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::{Rc, Weak},
    time::Duration,
};
pub const CANCELLED_AFTER_MS: i64 = 2000;
pub const UNRESPONSIVE_AFTER_MS: i64 = 10000;
const POLL_MS: u64 = 100;
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Outcome {
    #[default]
    Quit,
    Cancelled,
    Unresponsive,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QuitResult {
    pub outcome: Outcome,
    pub application_id: String,
}
#[derive(Clone, Copy)]
struct Asked {
    at: i64,
    prompt_seen: Option<i64>,
}
type Clock = Rc<dyn Fn() -> i64>;
type Done = Box<dyn FnOnce(&mut SurfaceHierarchy, &QuitResult)>;
pub struct QuitAll {
    manager: Weak<WindowManager>,
    dispatcher: SurfaceDispatcher,
    clock: Clock,
    done: RefCell<Option<Done>>,
    asked: RefCell<BTreeMap<u64, Asked>>,
    timer: Rc<Timer>,
    observer: Cell<Option<ManagerObserverId>>,
    this: Weak<Self>,
}
impl QuitAll {
    pub fn new(manager: &Rc<WindowManager>, clock: Option<Clock>) -> Rc<Self> {
        let timer = Timer::new(manager.event_loop());
        timer.set_interval(Duration::from_millis(POLL_MS));
        let result = Rc::new_cyclic(|this| Self {
            manager: Rc::downgrade(manager),
            dispatcher: manager.surface_dispatcher(),
            clock: clock.unwrap_or_else(|| Rc::new(|| monotonic_now() / 1_000_000)),
            done: RefCell::default(),
            asked: RefCell::default(),
            timer: timer.clone(),
            observer: Cell::new(None),
            this: this.clone(),
        });
        let weak = Rc::downgrade(&result);
        timer.on_timeout(move |_| {
            if let Some(q) = weak.upgrade() {
                let weak = Rc::downgrade(&q);
                q.dispatcher.mutate_when_idle(move |t| {
                    if let Some(q) = weak.upgrade() {
                        q.update(t);
                    }
                });
            }
        });
        let observer: Rc<dyn WindowManagerObserver> = result.clone();
        result.observer.set(Some(manager.add_observer(&observer)));
        result
    }
    pub fn is_running(&self) -> bool {
        self.done.borrow().is_some()
    }
    pub fn start(
        &self,
        t: &mut SurfaceHierarchy,
        done: impl FnOnce(&mut SurfaceHierarchy, &QuitResult) + 'static,
    ) -> bool {
        if self.is_running() {
            return false;
        }
        self.done.replace(Some(Box::new(done)));
        self.asked.borrow_mut().clear();
        if self.timer.start().is_err() {
            self.done.borrow_mut().take();
            return false;
        }
        self.update(t);
        true
    }
    fn application_window(t: &SurfaceHierarchy, w: &Window) -> bool {
        w.transient_parent().is_none() && !w.skip_taskbar(t)
    }
    fn has_prompt(w: &Window) -> bool {
        w.transient_children()
            .iter()
            .any(|child| !child.is_popup() || Self::has_prompt(child))
    }
    fn ask(&self, t: &mut SurfaceHierarchy, manager: &WindowManager, w: &Window, now: i64) {
        for candidate in manager.windows() {
            if Self::application_window(t, &candidate)
                && manager.belongs_to_application(t, &candidate, w)
            {
                self.asked.borrow_mut().insert(
                    candidate.id(),
                    Asked {
                        at: now,
                        prompt_seen: None,
                    },
                );
            }
        }
        manager.quit_application(t, Some(w));
    }
    pub fn update(&self, t: &mut SurfaceHierarchy) {
        if !self.is_running() {
            return;
        }
        let Some(manager) = self.manager.upgrade() else {
            return;
        };
        let now = (self.clock)();
        let windows: Vec<_> = manager
            .windows()
            .into_iter()
            .filter(|w| Self::application_window(t, w))
            .collect();
        if windows.is_empty() {
            self.finish(t, QuitResult::default());
            return;
        }
        for window in &windows {
            if self.asked.borrow().contains_key(&window.id()) || !manager.has_window(window) {
                continue;
            }
            let asked_before = windows.iter().any(|other| {
                other.id() != window.id()
                    && self.asked.borrow().contains_key(&other.id())
                    && manager.belongs_to_application(t, window, other)
            });
            if !asked_before {
                self.ask(t, &manager, window, now);
                continue;
            }
            self.asked.borrow_mut().insert(
                window.id(),
                Asked {
                    at: now,
                    prompt_seen: None,
                },
            );
            if window.can_close() {
                window.request_close();
            }
        }
        for window in windows {
            if !manager.has_window(&window) {
                continue;
            }
            let mut asked = self.asked.borrow_mut();
            let Some(a) = asked.get_mut(&window.id()) else {
                continue;
            };
            if Self::has_prompt(&window) {
                a.prompt_seen = Some(now);
                continue;
            }
            let outcome = if let Some(prompt) = a.prompt_seen {
                (now - prompt > CANCELLED_AFTER_MS).then_some(Outcome::Cancelled)
            } else {
                (now - a.at > UNRESPONSIVE_AFTER_MS).then_some(Outcome::Unresponsive)
            };
            drop(asked);
            if let Some(outcome) = outcome {
                self.finish(
                    t,
                    QuitResult {
                        outcome,
                        application_id: window.application_id(),
                    },
                );
                return;
            }
        }
    }
    fn finish(&self, t: &mut SurfaceHierarchy, result: QuitResult) {
        self.timer.stop();
        self.asked.borrow_mut().clear();
        let done = self.done.borrow_mut().take();
        if let Some(done) = done {
            done(t, &result);
        }
    }
}
impl WindowManagerObserver for QuitAll {
    fn on_window_removed(&self, _: &mut SurfaceHierarchy, _: &Window) {
        if !self.is_running() {
            return;
        }
        if let Some(manager) = self.manager.upgrade() {
            let weak = self.this.clone();
            manager.event_loop().post(move |_| {
                if let Some(q) = weak.upgrade() {
                    let weak = Rc::downgrade(&q);
                    q.dispatcher.mutate_when_idle(move |t| {
                        if let Some(q) = weak.upgrade() {
                            q.update(t);
                        }
                    });
                }
            });
        }
    }
}
impl Drop for QuitAll {
    fn drop(&mut self) {
        self.timer.stop();
        if let (Some(manager), Some(observer)) = (self.manager.upgrade(), self.observer.take()) {
            manager.remove_observer(observer);
        }
    }
}
