// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source WM activation, modality, stacking and MRU scenarios. The host
// owns windows and invokes the real source controllers; desktop focus,
// native pointer delivery and manager scene stacking remain separate.
use lawn_compositor::{
    compositor::{
        fence_watch::SurfaceDispatcher, sub_surface::SurfaceHierarchy, surface::WindowLevel,
    },
    core::main_loop::MainLoop,
    wm::{
        activation::{Activation, ActivationObserver, ActivationObserverId},
        mru_window_tracker::MruWindowTracker,
        stacking::{StackingLayer, layer_for},
        types::{FocusPolicy, PanelBehavior, WindowRole, WindowType},
        window::{Window, WindowHost},
        window_modality_controller::{WindowModalityController, is_modal_in_effect},
        window_observer::WindowObserver,
    },
};
use lawn_toolkit::base::geometry::Rect;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
#[derive(Default)]
struct Host {
    locked: Cell<bool>,
    windows: RefCell<Vec<Rc<Window>>>,
    activation: RefCell<Option<Rc<Activation>>>,
    modality: RefCell<Option<Rc<WindowModalityController>>>,
    mru: RefCell<Option<Rc<MruWindowTracker>>>,
    raised: RefCell<Vec<u64>>,
}
impl Host {
    fn activation(&self) -> Rc<Activation> {
        self.activation.borrow().as_ref().unwrap().clone()
    }
    fn modality(&self) -> Rc<WindowModalityController> {
        self.modality.borrow().as_ref().unwrap().clone()
    }
    fn mru(&self) -> Rc<MruWindowTracker> {
        self.mru.borrow().as_ref().unwrap().clone()
    }
}
impl WindowHost for Host {
    fn allows_activation(&self) -> bool {
        !self.locked.get()
    }
    fn windows(&self) -> Vec<Rc<Window>> {
        self.windows.borrow().clone()
    }
    fn output_bounds(&self) -> Rect {
        Rect::new(0, 0, 1000, 800)
    }
    fn activate(&self, t: &mut SurfaceHierarchy, w: &Window) {
        self.activation().activate(t, Some(w));
    }
    fn deactivate(&self, t: &mut SurfaceHierarchy, w: &Window) {
        self.activation().deactivate(t, w);
    }
    fn raise_window(&self, _: &mut SurfaceHierarchy, w: &Window) {
        self.raised.borrow_mut().push(w.id());
        // Supply ordered windows for the activation fallback; only same-layer
        // test windows are raised here. No scene stacking claim.
        let mut windows = self.windows.borrow_mut();
        if let Some(i) = windows.iter().position(|x| x.id() == w.id()) {
            let raised = windows.remove(i);
            windows.push(raised);
        }
    }
    fn on_window_modal_changed(&self, t: &mut SurfaceHierarchy, w: &Window) {
        if self.has_window(w) {
            self.modality().update_modality(t, w, true);
        }
    }
    fn on_window_modality_inputs_changed(&self, t: &mut SurfaceHierarchy, w: &Window) {
        if self.has_window(w) {
            self.modality().update_modality(t, w, false);
        }
    }
    fn destroy_window(&self, t: &mut SurfaceHierarchy, w: &Window) {
        self.windows.borrow_mut().retain(|x| x.id() != w.id());
        lawn_compositor::wm::transient_manager::TransientManager::window_destroying(t, w);
        self.activation().on_window_removing(t, w);
        self.mru().on_window_removed(w);
        w.shutdown(t);
    }
}
struct Fixture {
    _main: MainLoop,
    dispatcher: SurfaceDispatcher,
    host: Rc<Host>,
}
impl Fixture {
    fn new() -> Self {
        let main = MainLoop::new().unwrap();
        let dispatcher = SurfaceDispatcher::new(main.event_loop().clone());
        let host = Rc::new(Host::default());
        let erased: Rc<dyn WindowHost> = host.clone();
        let activation = Rc::new(Activation::new(&erased));
        let mru = MruWindowTracker::new(&erased, &activation);
        host.activation.replace(Some(activation.clone()));
        host.modality
            .replace(Some(Rc::new(WindowModalityController::new(&activation))));
        host.mru.replace(Some(mru));
        Self {
            _main: main,
            dispatcher,
            host,
        }
    }
    fn window(&self, kind: WindowType, root: bool) -> Rc<Window> {
        self.dispatcher
            .mutate(|t| {
                let root = root.then(|| t.create_surface());
                let h: Rc<dyn WindowHost> = self.host.clone();
                let w = Window::new(t, self.dispatcher.clone(), Some(&h), root, "".into(), kind)
                    .unwrap();
                w.set_bounds(t, Rect::new(0, 0, 300, 200));
                self.host.windows.borrow_mut().push(w.clone());
                w
            })
            .unwrap()
    }
    fn normal(&self) -> Rc<Window> {
        self.window(WindowType::Normal, false)
    }
    fn edit(&self, f: impl FnOnce(&mut SurfaceHierarchy)) {
        self.dispatcher.mutate(f).unwrap();
    }
    fn active(&self) -> Option<u64> {
        self.host.activation().active_window().map(|w| w.id())
    }
    fn mru(&self) -> Vec<u64> {
        self.dispatcher.read(|t| {
            self.host
                .mru()
                .build_mru_window_list(t)
                .iter()
                .map(|w| w.id())
                .collect()
        })
    }
    fn cycle(&self) -> Vec<u64> {
        self.dispatcher.read(|t| {
            self.host
                .mru()
                .build_window_list_for_cycling(t)
                .iter()
                .map(|w| w.id())
                .collect()
        })
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let windows = std::mem::take(&mut *self.host.windows.borrow_mut());
        self.dispatcher
            .mutate(|t| {
                self.host.activation().activate(t, None);
                for w in windows {
                    w.shutdown(t);
                }
            })
            .unwrap();
    }
}
#[derive(Default)]
struct Log {
    events: RefCell<Vec<(u64, bool)>>,
}
impl WindowObserver for Log {
    fn on_window_activation_changed(&self, _: &mut SurfaceHierarchy, w: &Window, active: bool) {
        self.events.borrow_mut().push((w.id(), active));
    }
}
#[test]
fn source_activation_orders_loss_before_gain_and_falls_back() {
    let f = Fixture::new();
    let a = f.normal();
    let b = f.normal();
    let c = f.normal();
    let log = Rc::new(Log::default());
    let erased: Rc<dyn WindowObserver> = log.clone();
    for w in [&a, &b, &c] {
        w.add_observer(&erased);
    }
    f.edit(|t| {
        a.activate(t);
        assert!(a.is_active());
        assert_eq!(f.active(), Some(a.id()));
        b.activate(t);
        assert!(!a.is_active());
        assert!(b.is_active());
        b.minimize(t);
        assert_eq!(f.active(), Some(a.id()));
        assert!(!b.is_active());
        b.activate(t);
        assert_eq!(f.active(), Some(a.id()));
        f.host.destroy_window(t, &a);
        assert_eq!(f.active(), Some(c.id()));
        f.host.destroy_window(t, &c);
        assert!(f.active().is_none());
    });
    assert_eq!(
        *log.events.borrow(),
        [
            (a.id(), true),
            (a.id(), false),
            (b.id(), true),
            (b.id(), false),
            (a.id(), true),
            (a.id(), false),
            (c.id(), true),
            (c.id(), false)
        ]
    );
}
#[test]
fn source_activation_exclusions_and_inactive_desk() {
    let f = Fixture::new();
    let a = f.normal();
    let b = f.normal();
    let popup = f.window(WindowType::Popup, false);
    f.edit(|t| {
        a.activate(t);
        popup.set_transient_parent(t, Some(&a));
        popup.activate(t);
        assert_eq!(f.active(), Some(a.id()));
        b.set_focus_policy(FocusPolicy::NoFocus);
        b.activate(t);
        assert_eq!(f.active(), Some(a.id()));
        b.set_focus_policy(FocusPolicy::Normal);
        for role in [WindowRole::Osd, WindowRole::Capture, WindowRole::Picker] {
            b.set_role(t, role);
            b.activate(t);
            assert_eq!(f.active(), Some(a.id()));
        }
        b.set_role(t, WindowRole::Normal);
        b.set_drag_preview(true);
        assert!(!f.host.activation().can_activate(Some(&b)));
        b.set_drag_preview(false);
        b.set_desk_hidden(t, true);
        assert!(f.host.activation().can_activate(Some(&b)));
        b.set_desk_hidden(t, false);
        b.set_transient_parent(t, Some(&a));
        b.minimize(t);
        assert_eq!(
            f.host.activation().activatable_for(&b).unwrap().id(),
            a.id()
        );
    });
}
#[test]
fn source_nested_modal_activation_and_hidden_restore() {
    let f = Fixture::new();
    let a = f.normal();
    let b = f.normal();
    let c = f.normal();
    let other = f.normal();
    f.edit(|t| {
        a.activate(t);
        b.set_transient_parent(t, Some(&a));
        b.set_modal(t, true);
        assert_eq!(f.active(), Some(b.id()));
        c.set_transient_parent(t, Some(&b));
        c.set_modal(t, true);
        assert_eq!(f.active(), Some(c.id()));
        other.activate(t);
        a.activate(t);
        assert_eq!(f.active(), Some(c.id()));
        // A modal that is hidden/minimized no longer blocks its parent.
        c.set_hidden(t, true);
        assert!(!is_modal_in_effect(&c));
        b.activate(t);
        assert_eq!(f.active(), Some(b.id()));
        c.set_hidden(t, false);
        assert_eq!(f.active(), Some(c.id()));
        c.minimize(t);
        b.activate(t);
        assert_eq!(f.active(), Some(b.id()));
        c.restore(t);
        assert_eq!(f.active(), Some(c.id()));
        f.host.destroy_window(t, &c);
        b.activate(t);
        assert_eq!(f.active(), Some(b.id()));
    });
}
#[test]
fn blocked_pointer_press_and_scroll_use_original_modal_controller_and_lock() {
    let f = Fixture::new();
    let a = f.normal();
    let b = f.normal();
    let other = f.normal();
    f.edit(|t| {
        a.activate(t);
        b.set_modal(t, true);
        assert!(!is_modal_in_effect(&b));
        assert_eq!(f.active(), Some(a.id()));
        b.set_transient_parent(t, Some(&a));
        assert_eq!(f.active(), Some(b.id()));
        other.activate(t);
        assert!(f.host.modality().process_located_event(t, Some(&a), false));
        assert_eq!(f.active(), Some(other.id()));
        assert!(
            !f.host
                .modality()
                .process_located_event(t, Some(&other), true)
        );
        assert!(f.host.modality().process_located_event(t, Some(&a), true));
        assert_eq!(f.active(), Some(b.id()));
        b.set_modal(t, false);
        a.activate(t);
        f.host.locked.set(true);
        b.set_modal(t, true);
        assert_eq!(f.active(), Some(a.id()));
        b.minimize(t);
        b.restore(t);
        a.activate(t);
        assert!(!b.is_active());
        assert_eq!(f.active(), Some(a.id()));
        assert!(f.host.modality().process_located_event(t, Some(&a), true));
        assert_eq!(f.active(), Some(a.id()));
        f.host.locked.set(false);
        a.activate(t);
        assert_eq!(f.active(), Some(b.id()));
    });
}
struct ActivationLog {
    activation: Rc<Activation>,
    remove: Cell<Option<ActivationObserverId>>,
    events: RefCell<Vec<(bool, Option<u64>, Option<u64>)>>,
}
impl ActivationObserver for ActivationLog {
    fn on_window_activating(
        &self,
        t: &mut SurfaceHierarchy,
        gained: Option<&Window>,
        lost: Option<&Window>,
    ) {
        self.events
            .borrow_mut()
            .push((false, gained.map(Window::id), lost.map(Window::id)));
        if let Some(id) = self.remove.take() {
            self.activation.remove_observer(id);
        }
        // Reentrant activation from the before callback is ignored.
        self.activation.activate(t, None);
    }
    fn on_window_activated(
        &self,
        _: &mut SurfaceHierarchy,
        gained: Option<&Window>,
        lost: Option<&Window>,
    ) {
        assert!(gained.is_none_or(Window::is_active));
        assert!(lost.is_none_or(|w| !w.is_active()));
        self.events
            .borrow_mut()
            .push((true, gained.map(Window::id), lost.map(Window::id)));
    }
}
#[test]
fn activation_observers_allow_removal_and_reject_reentry_before_change() {
    let f = Fixture::new();
    let a = f.normal();
    let b = f.normal();
    let activation = f.host.activation();
    let first = Rc::new(ActivationLog {
        activation: activation.clone(),
        remove: Cell::new(None),
        events: RefCell::default(),
    });
    let second = Rc::new(ActivationLog {
        activation: activation.clone(),
        remove: Cell::new(None),
        events: RefCell::default(),
    });
    let first_erased: Rc<dyn ActivationObserver> = first.clone();
    let second_erased: Rc<dyn ActivationObserver> = second.clone();
    let one = activation.add_observer(&first_erased);
    assert_eq!(activation.add_observer(&first_erased), one);
    first
        .remove
        .set(Some(activation.add_observer(&second_erased)));
    f.edit(|t| {
        a.activate(t);
        b.activate(t);
        assert_eq!(f.active(), Some(b.id()));
    });
    assert!(second.events.borrow().is_empty());
    assert_eq!(
        *first.events.borrow(),
        [
            (false, Some(a.id()), None),
            (true, Some(a.id()), None),
            (false, Some(b.id()), Some(a.id())),
            (true, Some(b.id()), Some(a.id()))
        ]
    );
}
#[test]
fn original_mru_hides_shell_transients_and_tracks_modal_owner() {
    let f = Fixture::new();
    let a = f.normal();
    let b = f.normal();
    let c = f.normal();
    let no_focus = f.normal();
    let skip = f.window(WindowType::Normal, true);
    let shell = f.normal();
    f.edit(|t| {
        no_focus.set_focus_policy(FocusPolicy::NoFocus);
        t.set_skip_taskbar(skip.root_surface().unwrap(), true);
        shell.set_role(t, WindowRole::Panel);
        b.activate(t);
        a.activate(t);
        c.set_transient_parent(t, Some(&a));
        c.set_modal(t, true);
    });
    assert_eq!(f.active(), Some(c.id()));
    assert_eq!(f.mru(), vec![a.id(), b.id()]);
    f.edit(|t| {
        c.set_modal(t, false);
        c.set_transient_parent(t, None);
        c.set_hidden(t, true);
        b.minimize(t);
    });
    assert_eq!(f.mru(), vec![a.id(), b.id(), c.id()]);
    f.host.locked.set(true);
    assert_eq!(f.cycle(), vec![b.id(), c.id()]);
    f.host.locked.set(false);
    f.host.mru().on_window_moved_out_from_removing_desk(&a);
    assert_eq!(f.mru(), vec![b.id(), a.id(), c.id()]);
    f.edit(|t| f.host.destroy_window(t, &b));
    assert_eq!(f.mru(), vec![a.id(), c.id()]);
}
#[test]
fn original_window_specific_layers_for_panel_popups_sheets_and_transients() {
    use StackingLayer::*;
    let f = Fixture::new();
    let panel = f.normal();
    let dock = f.normal();
    let parent = f.window(WindowType::Normal, true);
    let desktop = f.normal();
    let sheet = f.normal();
    let dialog = f.normal();
    let popup = f.window(WindowType::Popup, false);
    let submenu = f.window(WindowType::Popup, false);
    let dp = f.window(WindowType::Popup, false);
    f.edit(|t| {
        panel.set_role(t, WindowRole::Panel);
        dock.set_role(t, WindowRole::Dock);
        desktop.set_role(t, WindowRole::Desktop);
        sheet.set_role(t, WindowRole::Sheet);
        popup.set_transient_parent(t, Some(&panel));
        submenu.set_transient_parent(t, Some(&popup));
        dp.set_transient_parent(t, Some(&desktop));
        popup.set_under_panel(t, true);
        assert_eq!(layer_for(Some(&popup)), UnderPanel);
        assert_eq!(layer_for(Some(&submenu)), UnderPanel);
        popup.set_under_panel(t, false);
        assert_eq!(layer_for(Some(&popup)), AboveDock);
        assert_eq!(layer_for(Some(&submenu)), AboveDock);
        assert_eq!(layer_for(Some(&dp)), DesktopPopup);
        panel.set_panel_behavior(t, PanelBehavior::WindowsCanCover);
        assert_eq!(layer_for(Some(&popup)), Normal);
        assert_eq!(layer_for(Some(&dock)), Dock);
        parent.set_always_on_top(t, true);
        sheet.set_transient_parent(t, Some(&parent));
        dialog.set_transient_parent(t, Some(&parent));
        assert_eq!(layer_for(Some(&sheet)), AlwaysOnTop);
        assert_eq!(layer_for(Some(&dialog)), AlwaysOnTop);
        t.set_level(parent.root_surface().unwrap(), WindowLevel::AboveDock);
        assert_eq!(layer_for(Some(&sheet)), AboveDock);
        assert_eq!(layer_for(Some(&dialog)), AboveDock);
        assert_eq!(layer_for(None), Normal);
    });
}

#[derive(Clone, Copy)]
enum Invalidation {
    Hide,
    Minimize,
    NoFocus,
}

struct InvalidateTarget(Invalidation);
impl ActivationObserver for InvalidateTarget {
    fn on_window_activating(
        &self,
        tree: &mut SurfaceHierarchy,
        gaining: Option<&Window>,
        _: Option<&Window>,
    ) {
        if let Some(gaining) = gaining {
            match self.0 {
                Invalidation::Hide => gaining.set_hidden(tree, true),
                Invalidation::Minimize => gaining.minimize(tree),
                Invalidation::NoFocus => gaining.set_focus_policy(FocusPolicy::NoFocus),
            }
        }
    }
    fn on_window_activated(
        &self,
        _: &mut SurfaceHierarchy,
        _: Option<&Window>,
        _: Option<&Window>,
    ) {
    }
}

fn assert_rechecks_selected_target(change: Invalidation) {
    let f = Fixture::new();
    let source = f.normal();
    let target = f.normal();
    f.edit(|t| source.activate(t));
    let activation = f.host.activation();
    let observer: Rc<dyn ActivationObserver> = Rc::new(InvalidateTarget(change));
    let id = activation.add_observer(&observer);
    f.edit(|t| {
        target.activate(t);
        assert_eq!(f.active(), Some(source.id()));
        assert!(source.is_active() && !target.is_active());
    });
    activation.remove_observer(id);
    f.edit(|t| {
        target.set_hidden(t, false);
        target.restore(t);
        target.set_focus_policy(FocusPolicy::Normal);
        target.activate(t);
        assert_eq!(f.active(), Some(target.id()));
        assert!(!source.is_active() && target.is_active());
    });
}

#[test]
fn source_activation_rechecks_target_hidden_by_prechange_observer() {
    assert_rechecks_selected_target(Invalidation::Hide);
}

#[test]
fn source_activation_rechecks_target_minimized_by_prechange_observer() {
    assert_rechecks_selected_target(Invalidation::Minimize);
}

#[test]
fn source_activation_rechecks_target_focus_policy_changed_by_prechange_observer() {
    assert_rechecks_selected_target(Invalidation::NoFocus);
}

#[test]
fn source_activation_clears_invalid_fallback_if_old_window_was_removed() {
    let f = Fixture::new();
    let source = f.normal();
    let target = f.normal();
    f.edit(|t| source.activate(t));
    let activation = f.host.activation();
    let observer: Rc<dyn ActivationObserver> = Rc::new(InvalidateTarget(Invalidation::Hide));
    let id = activation.add_observer(&observer);
    f.edit(|t| {
        f.host.destroy_window(t, &source);
        assert_eq!(f.active(), None);
        assert!(!source.is_active() && !target.is_active());
    });
    activation.remove_observer(id);
    f.edit(|t| {
        target.set_hidden(t, false);
        target.activate(t);
        assert_eq!(f.active(), Some(target.id()));
    });
}
