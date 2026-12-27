// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source WindowManager event sink; actual mutable hierarchy is passed through
// the input boundary instead of retaining a raw compositor pointer.
use super::WindowManager;
use crate::{
    compositor::sub_surface::{SurfaceHierarchy, SurfaceId},
    input::{
        cursor_shape::CursorShape,
        hit_test::{
            find_captured_surface_in, find_target_surface_in, find_target_surface_local,
            input_root_for, is_input_method_surface, location_in_surface,
        },
        types::Timestamp,
    },
    wm::{
        resize_cursor::resize_cursor,
        resize_handles::server_resize_edge_for_shape,
        stacking::{StackingLayer, layer_for},
        types::{ResizeEdge, WindowRole},
        window::{Window, WindowHost},
        window_frame::FrameArea,
        window_modality_controller::{is_modal_in_effect, modal_transient},
        window_visual_controller::WindowVisualController,
    },
};
use lawn_toolkit::base::geometry::PointF;
use std::rc::{Rc, Weak};
impl WindowManager {
    fn input_root(&self, t: &SurfaceHierarchy) -> Option<crate::scene::node::NodeRef> {
        input_root_for(Some(t), self.gate.borrow().as_deref())
    }
    pub fn window_at(
        &self,
        t: &SurfaceHierarchy,
        location: PointF,
    ) -> (Option<Rc<Window>>, Option<SurfaceId>) {
        let hit =
            find_target_surface_in(t, self.input_root(t).as_ref(), location).map(|hit| hit.surface);
        (hit.and_then(|id| self.window_for_surface(t, id)), hit)
    }
    pub fn capturable_window_at(
        &self,
        t: &SurfaceHierarchy,
        location: PointF,
    ) -> Option<Rc<Window>> {
        let surface = find_captured_surface_in(t, t.surface_container().as_ref(), location)?;
        let mut window = self.window_for_surface(t, surface)?;
        while window.is_popup() {
            if let Some(parent) = window.transient_parent() {
                window = parent;
            } else {
                break;
            }
        }
        Some(window)
    }
    fn popup_surface(&self, t: &SurfaceHierarchy, mut surface: Option<SurfaceId>) -> bool {
        while let Some(parent) = surface.and_then(|id| t.parent_surface(id)) {
            surface = Some(parent);
        }
        surface.is_some_and(|id| {
            self.window_for_surface(t, id).is_some_and(|w| w.is_popup())
                || self.stacking.surface_owner(id).is_some()
        }) || is_input_method_surface(t, surface)
    }
    fn popup_at(&self, t: &SurfaceHierarchy, location: PointF) -> bool {
        let root = self.input_root(t);
        let hit = if let Some(seat) = &self.seat {
            seat.pointer_target_at(t, root.as_ref(), location)
        } else {
            find_target_surface_in(t, root.as_ref(), location)
        };
        self.popup_surface(t, hit.map(|h| h.surface))
    }
    // The scene's actual surface hit test checks the window's animation root
    // before descending into the visual node. The WM frame/resize scans must
    // use the same presentation gate, especially for a native edge layer
    // sliding towards an adjacent output during Overview.
    fn presentation_accepts(w: &Window, location: PointF) -> bool {
        w.is_visible()
            && !w.is_presentation_hidden()
            && w.node().is_none_or(|node| {
                node.with(|n| n.is_effectively_visible() && n.accepts_input(location))
                    .unwrap_or(false)
            })
    }
    fn visual_accepts(w: &Window, location: PointF) -> bool {
        w.visual_node()
            .is_none_or(|node| node.with(|n| n.accepts_input(location)).unwrap_or(false))
    }
    pub fn frame_at(
        &self,
        t: &SurfaceHierarchy,
        location: PointF,
    ) -> Option<(Rc<Window>, FrameArea)> {
        if !self.allows_activation() || self.popup_at(t, location) {
            return None;
        }
        for w in self.windows().into_iter().rev() {
            if !Self::presentation_accepts(&w, location) {
                continue;
            }
            let point = location.to_point();
            let offset = w.presentation_offset();
            let drawn = point - offset;
            let frame = w.frame();
            if offset != Default::default() {
                if frame
                    .as_ref()
                    .is_some_and(|f| f.input_bounds().contains(drawn))
                    || (w.bounds().contains(drawn) && Self::visual_accepts(&w, location))
                {
                    return None;
                }
                continue;
            }
            if let Some(frame) = frame.filter(|f| f.input_bounds().contains(point)) {
                let area = frame.area_at(location);
                return (area != FrameArea::None).then_some((w, area));
            }
            if w.bounds().contains(point) && Self::visual_accepts(&w, location) {
                return None;
            }
        }
        None
    }
    fn server_resize_edge(
        &self,
        t: &SurfaceHierarchy,
        w: &Window,
        location: PointF,
        touch: bool,
    ) -> ResizeEdge {
        let Some(surface) = w.root_surface().and_then(|id| t.surface(id)) else {
            return ResizeEdge::None;
        };
        if w.is_decorated()
            || w.is_popup()
            || w.role() != WindowRole::Normal
            || !w.is_visible()
            || !w.is_resizable()
            || w.state().is_fullscreen()
            || w.state().is_minimized()
            || modal_transient(w).is_some()
        {
            return ResizeEdge::None;
        }
        let visual = WindowVisualController::evaluate(w, t, &self.style.get());
        server_resize_edge_for_shape(
            &visual.shape,
            location.to_point() - w.bounds().top_left(),
            surface.server_resize() || w.state().is_maximized(),
            touch,
        )
    }
    pub fn resize_handle_at(
        &self,
        t: &SurfaceHierarchy,
        location: PointF,
        touch: bool,
    ) -> Option<(Rc<Window>, ResizeEdge)> {
        if !self.allows_activation() || self.popup_at(t, location) {
            return None;
        }
        for w in self.windows().into_iter().rev() {
            if !Self::presentation_accepts(&w, location) {
                continue;
            }
            let offset = w.presentation_offset();
            let edge = if offset == Default::default() {
                self.server_resize_edge(t, &w, location, touch)
            } else {
                ResizeEdge::None
            };
            if edge != ResizeEdge::None {
                return Some((w, edge));
            }
            let drawn = location.to_point() - offset;
            if w.frame().is_some_and(|f| f.input_bounds().contains(drawn)) {
                return None;
            }
            // A subsurface may take input outside its root window's bounds.
            // Use the same committed hierarchy as normal pointer dispatch.
            let takes_input = match w.root_surface() {
                Some(surface) => find_target_surface_local(
                    t,
                    surface,
                    location_in_surface(t, Some(surface), location),
                )
                .is_some(),
                None => w.bounds().contains(drawn),
            };
            if takes_input && Self::visual_accepts(&w, location) {
                return None;
            }
        }
        None
    }
    pub fn drawn_window_at(&self, location: PointF) -> Option<Rc<Window>> {
        self.windows().into_iter().rev().find(|w| {
            if !Self::presentation_accepts(w, location) {
                return false;
            }
            let drawn = location.to_point() - w.presentation_offset();
            w.frame().is_some_and(|f| f.input_bounds().contains(drawn))
                || (w.bounds().contains(drawn) && Self::visual_accepts(w, location))
        })
    }
    fn modal_blocked_window_at(
        &self,
        t: &SurfaceHierarchy,
        location: PointF,
    ) -> Option<Rc<Window>> {
        if !self.windows().iter().any(|w| is_modal_in_effect(w)) {
            return None;
        }
        self.frame_at(t, location)
            .map(|(w, _)| w)
            .or_else(|| self.window_at(t, location).0)
            .filter(|w| modal_transient(w).is_some())
    }
    fn window_tracking_frame_press(&self) -> Option<Rc<Window>> {
        self.windows()
            .into_iter()
            .find(|w| w.frame().is_some_and(|f| f.is_tracking_press()))
    }
    fn set_frame_hover(&self, window: Option<&Window>) {
        let old = self.frame_hover.borrow().upgrade();
        if old.as_ref().map(|w| w.id()) == window.map(Window::id) {
            return;
        }
        self.frame_hover
            .replace(window.map(Window::reference).unwrap_or_default());
        if let Some(frame) = old.and_then(|w| w.frame()) {
            frame.on_pointer_leave();
        }
    }
    pub(super) fn clear_window_input(&self, w: &Window) {
        if self
            .frame_hover
            .borrow()
            .upgrade()
            .is_some_and(|hover| hover.id() == w.id())
        {
            self.set_frame_hover(None);
        }
        self.frame_touches
            .borrow_mut()
            .retain(|_, window| window.upgrade().is_some_and(|window| window.id() != w.id()));
    }
    pub fn activate_for_press(&self, t: &mut SurfaceHierarchy, window: Option<&Window>) {
        let mut root = window.and_then(|w| w.reference().upgrade());
        while let Some(parent) = root.as_ref().and_then(|w| w.transient_parent()) {
            root = Some(parent);
        }
        let released = self
            .keyboard_grab()
            .is_some_and(|grab| root.as_ref().is_none_or(|w| w.id() != grab.id()));
        if released {
            self.keyboard_grab.replace(Weak::new());
        }
        self.activation().activate(t, window);
        if released {
            self.release_keyboard_grab(t);
        }
    }
    fn popup_press_consumed(&self, t: &mut SurfaceHierarchy, location: PointF) -> bool {
        if !self.has_popup_grabs() {
            return false;
        }
        let (target, hit) = self.window_at(t, location);
        let inside = hit.is_some_and(|id| {
            self.is_inside_popup_grab_chain(t, id) || self.is_popup_grab_anchor(t, id)
        });
        let allowed = target.as_ref().is_some_and(|w| {
            layer_for(Some(w)) == StackingLayer::Capture || self.is_popup_grab_menu_bar(w)
        });
        if inside || allowed {
            return false;
        }
        let reaches_bar = target
            .as_ref()
            .is_some_and(|w| self.press_reaches_popup_grab_root(w));
        self.dismiss_popup_grabs(t);
        !reaches_bar
    }
    pub fn on_pointer_motion(
        &self,
        t: &mut SurfaceHierarchy,
        timestamp: Timestamp,
        location: PointF,
    ) -> bool {
        self.notify(t, |o, t| o.on_pointer_moved(t, location));
        if self.event_handler().on_pointer_motion(t, location) {
            return true;
        }
        if let Some(w) = self.window_tracking_frame_press() {
            self.set_frame_hover(Some(&w));
            return w
                .frame()
                .is_some_and(|f| f.on_pointer_motion(timestamp, location));
        }
        if self
            .seat
            .as_ref()
            .is_some_and(|s| s.pointer_grab_surface().is_some())
        {
            return false;
        }
        if let Some(blocked) = self.modal_blocked_window_at(t, location) {
            self.modality()
                .process_located_event(t, Some(&blocked), false);
            self.set_frame_hover(None);
            return true;
        }
        if let Some((_, edge)) = self.resize_handle_at(t, location, false) {
            self.set_frame_hover(None);
            if let Some(seat) = &self.seat {
                seat.set_compositor_cursor_shape(resize_cursor(edge));
                seat.clear_pointer_focus(t);
            }
            return true;
        }
        let w = self.frame_at(t, location).map(|(w, _)| w);
        if let Some(seat) = &self.seat {
            seat.set_compositor_cursor_shape(
                w.as_ref()
                    .and_then(|w| w.frame())
                    .map(|f| f.cursor_shape_at(location))
                    .unwrap_or(CursorShape::Default),
            );
        }
        self.set_frame_hover(w.as_deref());
        let Some(w) = w else {
            return false;
        };
        if let Some(seat) = &self.seat {
            seat.clear_pointer_focus(t);
        }
        if let Some(frame) = w.frame() {
            frame.on_pointer_motion(timestamp, location);
        }
        true
    }
    pub fn on_pointer_button(
        &self,
        t: &mut SurfaceHierarchy,
        timestamp: Timestamp,
        location: PointF,
        code: u32,
        pressed: bool,
    ) -> bool {
        if pressed {
            self.consumed_buttons.borrow_mut().remove(&code);
            let consumed = self.handle_pointer_button(t, timestamp, location, true);
            if consumed {
                self.consumed_buttons.borrow_mut().insert(code);
            }
            consumed
        } else {
            let consumed = self.handle_pointer_button(t, timestamp, location, false);
            self.consumed_buttons.borrow_mut().remove(&code) || consumed
        }
    }
    fn handle_pointer_button(
        &self,
        t: &mut SurfaceHierarchy,
        timestamp: Timestamp,
        location: PointF,
        pressed: bool,
    ) -> bool {
        let handler = self.event_handler();
        if handler.is_dragging() {
            return pressed || handler.on_pointer_button_released(t);
        }
        if let Some(w) = self.window_tracking_frame_press() {
            return w
                .frame()
                .is_some_and(|f| f.on_pointer_button_in_tree(t, timestamp, location, pressed));
        }
        if !pressed
            || self
                .seat
                .as_ref()
                .is_some_and(|s| s.pointer_grab_surface().is_some())
        {
            return false;
        }
        if is_input_method_surface(t, self.window_at(t, location).1) {
            return false;
        }
        if self.popup_press_consumed(t, location) {
            return true;
        }
        if let Some(w) = self.modal_blocked_window_at(t, location) {
            self.modality().process_located_event(t, Some(&w), true);
            return true;
        }
        if self.show_desktop().is_active() {
            if let Some(w) = self
                .drawn_window_at(location)
                .filter(|w| self.show_desktop().is_moved_aside(w))
            {
                self.show_desktop().exit(t, Some(&w));
                return true;
            }
        }
        if let Some((w, edge)) = self.resize_handle_at(t, location, false) {
            self.activate_for_press(t, Some(&w));
            if !self.has_window(&w) {
                return true;
            }
            w.ping();
            handler.begin_resize(t, &w, edge, location, None);
            return true;
        }
        if let Some((w, _)) = self.frame_at(t, location) {
            self.activate_for_press(t, Some(&w));
            if !self.has_window(&w) {
                return true;
            }
            w.ping();
            if let Some(seat) = &self.seat {
                seat.clear_pointer_focus(t);
            }
            self.set_frame_hover(Some(&w));
            if let Some(frame) = w.frame() {
                frame.on_pointer_button_in_tree(t, timestamp, location, true);
            }
            return true;
        }
        let w = self.window_at(t, location).0;
        self.activate_for_press(t, w.as_deref());
        if let Some(w) = w.filter(|w| self.has_window(w)) {
            w.ping();
        }
        false
    }
    pub fn on_touch_down(
        &self,
        t: &mut SurfaceHierarchy,
        timestamp: Timestamp,
        id: i32,
        location: PointF,
    ) -> bool {
        let handler = self.event_handler();
        if handler.is_dragging() {
            return true;
        }
        if is_input_method_surface(t, self.window_at(t, location).1) {
            return false;
        }
        if self.popup_press_consumed(t, location) {
            return true;
        }
        if let Some(w) = self.modal_blocked_window_at(t, location) {
            self.modality().process_located_event(t, Some(&w), true);
            return true;
        }
        if let Some((w, edge)) = self.resize_handle_at(t, location, true) {
            self.activate_for_press(t, Some(&w));
            if !self.has_window(&w) {
                return true;
            }
            w.ping();
            handler.begin_resize(t, &w, edge, location, Some(id));
            return true;
        }
        if let Some((w, _)) = self.frame_at(t, location) {
            self.activate_for_press(t, Some(&w));
            if !self.has_window(&w) {
                return true;
            }
            w.ping();
            if let Some(frame) = w.frame() {
                self.frame_touches.borrow_mut().insert(id, w.reference());
                frame.on_touch_down_in_tree(t, timestamp, id, location);
            }
            return true;
        }
        let w = self.window_at(t, location).0;
        self.activate_for_press(t, w.as_deref());
        if let Some(w) = w.filter(|w| self.has_window(w)) {
            w.ping();
        }
        false
    }
    pub fn on_touch_motion(
        &self,
        t: &mut SurfaceHierarchy,
        timestamp: Timestamp,
        id: i32,
        location: PointF,
    ) -> bool {
        if self.event_handler().on_touch_motion(t, id, location) {
            return true;
        }
        let w = self.frame_touches.borrow().get(&id).and_then(Weak::upgrade);
        let Some(w) = w else {
            return false;
        };
        if let Some(frame) = w.frame() {
            frame.on_touch_motion(timestamp, id, location);
        }
        true
    }
    pub fn on_touch_up(&self, t: &mut SurfaceHierarchy, timestamp: Timestamp, id: i32) -> bool {
        let w = self
            .frame_touches
            .borrow_mut()
            .remove(&id)
            .and_then(|x| x.upgrade());
        if self.event_handler().on_touch_up(t, id) {
            return true;
        }
        let Some(w) = w else {
            return false;
        };
        if let Some(frame) = w.frame() {
            frame.on_touch_up_in_tree(t, timestamp, id);
        }
        true
    }
    pub fn on_touch_cancel(&self, t: &mut SurfaceHierarchy, _: Timestamp) {
        self.event_handler().on_touch_cancel(t);
        let touches = std::mem::take(&mut *self.frame_touches.borrow_mut());
        for (_, w) in touches {
            if let Some(w) = w.upgrade().filter(|w| self.has_window(w)) {
                if let Some(frame) = w.frame() {
                    frame.on_touch_cancel();
                }
            }
        }
    }
    pub fn on_pointer_axis(
        &self,
        t: &SurfaceHierarchy,
        _: Timestamp,
        location: PointF,
        _: PointF,
        _: bool,
    ) -> bool {
        if self.event_handler().is_dragging() {
            return true;
        }
        if self
            .seat
            .as_ref()
            .is_some_and(|s| s.pointer_grab_surface().is_some())
        {
            return false;
        }
        self.modal_blocked_window_at(t, location).is_some()
    }
    pub fn on_pointer_axis_stop(
        &self,
        t: &SurfaceHierarchy,
        timestamp: Timestamp,
        location: PointF,
    ) -> bool {
        self.on_pointer_axis(t, timestamp, location, PointF::default(), false)
    }
    pub fn on_key(&self, t: &mut SurfaceHierarchy, _: Timestamp, code: u32, pressed: bool) -> bool {
        if !self.allows_activation() {
            return false;
        }
        if pressed && self.keyboard_grab().is_none() {
            if let Some(w) = self.activation().active_window() {
                w.ping();
            }
        }
        if !self.event_handler().is_dragging() {
            return false;
        }
        if pressed {
            self.event_handler().on_key_pressed(t, code);
        }
        true
    }
}

impl crate::input::event_sink::EventSink for WindowManager {
    fn pointer_motion_in_tree(&self, t: &mut SurfaceHierarchy, ts: Timestamp, p: PointF) -> bool {
        self.on_pointer_motion(t, ts, p)
    }
    fn pointer_button_in_tree(
        &self,
        t: &mut SurfaceHierarchy,
        ts: Timestamp,
        p: PointF,
        b: u32,
        pressed: bool,
    ) -> bool {
        self.on_pointer_button(t, ts, p, b, pressed)
    }
    fn pointer_axis_in_tree(
        &self,
        t: &mut SurfaceHierarchy,
        ts: Timestamp,
        p: PointF,
        o: PointF,
        d: bool,
    ) -> bool {
        self.on_pointer_axis(t, ts, p, o, d)
    }
    fn pointer_axis_stop_in_tree(
        &self,
        t: &mut SurfaceHierarchy,
        ts: Timestamp,
        p: PointF,
    ) -> bool {
        self.on_pointer_axis_stop(t, ts, p)
    }
    fn key_in_tree(&self, t: &mut SurfaceHierarchy, ts: Timestamp, k: u32, p: bool) -> bool {
        self.on_key(t, ts, k, p)
    }
    fn touch_down_in_tree(
        &self,
        t: &mut SurfaceHierarchy,
        ts: Timestamp,
        id: i32,
        p: PointF,
    ) -> bool {
        self.on_touch_down(t, ts, id, p)
    }
    fn touch_motion_in_tree(
        &self,
        t: &mut SurfaceHierarchy,
        ts: Timestamp,
        id: i32,
        p: PointF,
    ) -> bool {
        self.on_touch_motion(t, ts, id, p)
    }
    fn touch_up_in_tree(&self, t: &mut SurfaceHierarchy, ts: Timestamp, id: i32) -> bool {
        self.on_touch_up(t, ts, id)
    }
    fn touch_cancel_in_tree(&self, t: &mut SurfaceHierarchy, ts: Timestamp) {
        self.on_touch_cancel(t, ts);
    }
}
