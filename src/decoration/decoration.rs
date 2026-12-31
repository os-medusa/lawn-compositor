use super::{
    caption_button::{CaptionButton, CaptionButtonType},
    decoration_node::DecorationNode,
    decoration_theme::{Theme, ThemeObserver},
};
use crate::{
    compositor::{fence_watch::SurfaceDispatcher, sub_surface::SurfaceHierarchy},
    input::{cursor_shape::CursorShape, types::Timestamp},
    render::{output_scheduler::MILLISECOND, rounded_shape::RoundedShape},
    scene::node::NodeRef,
    wm::{
        resize_cursor::resize_cursor,
        resize_handles::resize_edge_for,
        types::{Insets, InsetsExt, ResizeEdge, WindowStateType},
        window::{Window, WindowObserverId},
        window_frame::{FrameArea, FrameProvider, WindowFrame},
        window_manager::WindowManager,
        window_observer::WindowObserver,
        window_visual_controller::WindowVisualController,
    },
};
use lawn_toolkit::base::geometry::{Point, PointF, Rect};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};
// Decoration-specific presentation inputs. Client pixel damage, buffer
// identity and frame callbacks are deliberately not part of this state.
// Title, activation, theme and control interaction have their own observers.
#[derive(Clone, Copy, Debug, PartialEq)]
struct FramePresentation {
    presented: Rect,
    shape: RoundedShape,
    insets: Insets,
    restore_button: bool,
}
impl FramePresentation {
    fn evaluate(t: &SurfaceHierarchy, w: &Window, theme: &Theme) -> Self {
        let presented = w.presented_bounds(t);
        let mut shape = WindowVisualController::evaluate(w, t, &theme.visual_style()).shape;
        let p = presented.top_left();
        shape.bounds = shape.bounds.translated(-f64::from(p.x), -f64::from(p.y));
        Self {
            presented,
            shape,
            insets: w.frame_insets(),
            restore_button: Self::restore_button(w),
        }
    }

    fn restore_button(w: &Window) -> bool {
        w.state().is_maximized() || (w.state().is_snapped() && !w.is_restoring_from_drag())
    }
}
pub struct Decoration {
    window: RefCell<Weak<Window>>,
    manager: Weak<WindowManager>,
    dispatcher: SurfaceDispatcher,
    theme: Rc<Theme>,
    node: RefCell<Option<NodeRef>>,
    observer: Cell<Option<WindowObserverId>>,
    presentation: Cell<FramePresentation>,
    buttons: RefCell<[CaptionButton; 3]>,
    hovered_button: Cell<Option<usize>>,
    controls_hovered: Cell<bool>,
    pressed_button: Cell<Option<usize>>,
    touch: Cell<Option<i32>>,
    touch_point: Cell<Point>,
    last_title_press: Cell<Option<(Timestamp, Point)>>,
}
impl Decoration {
    pub fn new(
        window: &Window,
        manager: &Weak<WindowManager>,
        tree: SurfaceDispatcher,
        theme: &Rc<Theme>,
    ) -> Rc<Self> {
        let d = Rc::new(Self {
            window: RefCell::new(window.reference()),
            manager: manager.clone(),
            dispatcher: tree,
            theme: theme.clone(),
            node: Default::default(),
            observer: Default::default(),
            presentation: Cell::new(FramePresentation {
                presented: Rect::from(window.bounds().size()),
                shape: RoundedShape::default(),
                insets: window.frame_insets(),
                restore_button: FramePresentation::restore_button(window),
            }),
            buttons: RefCell::new([
                CaptionButton::new(CaptionButtonType::Close),
                CaptionButton::new(CaptionButtonType::Minimize),
                CaptionButton::new(CaptionButtonType::Maximize),
            ]),
            hovered_button: Default::default(),
            controls_hovered: Default::default(),
            pressed_button: Default::default(),
            touch: Default::default(),
            touch_point: Default::default(),
            last_title_press: Default::default(),
        });
        if let Some(visual) = window.visual_node() {
            let node = visual
                .with(|v| {
                    let n = v.add_child(DecorationNode::create(&d, theme)).ok()?;
                    v.lower(&n);
                    Some(n)
                })
                .flatten();
            d.node.replace(node);
        }
        let w: Rc<dyn WindowObserver> = d.clone();
        d.observer.set(Some(window.add_observer(&w)));
        let t: Rc<dyn ThemeObserver> = d.clone();
        theme.add_observer(&t);
        d.layout();
        d.update_node();
        d
    }
    pub fn window(&self) -> Option<Rc<Window>> {
        self.window.borrow().upgrade().filter(|w| !w.is_retired())
    }
    pub fn is_active(&self) -> bool {
        self.window().is_some_and(|w| w.is_active())
    }
    pub fn title(&self) -> String {
        self.window().map(|w| w.title()).unwrap_or_default()
    }
    pub fn buttons(&self) -> [CaptionButton; 3] {
        *self.buttons.borrow()
    }
    pub fn node(&self) -> Option<NodeRef> {
        self.node.borrow().clone()
    }
    pub fn is_restore_button(&self) -> bool {
        self.window()
            .is_some_and(|w| FramePresentation::restore_button(&w))
    }
    pub fn controls_hovered(&self) -> bool {
        self.controls_hovered.get()
    }
    fn frame_rect(&self) -> Rect {
        if self.window().is_some() {
            Rect::from(self.presentation.get().presented.size())
        } else {
            Rect::default()
        }
    }
    fn title_bar_rect(&self) -> Rect {
        let f = self.frame_rect();
        Rect::new(
            0,
            0,
            f.width(),
            f.height().min(self.theme.metrics().title_bar_height),
        )
    }
    fn controls_rect(&self) -> Rect {
        let b = self.buttons.borrow();
        b[0].geometry().united(b[2].geometry())
    }
    pub fn caption_area(&self) -> Rect {
        let a = self.title_bar_rect();
        let m = self.theme.metrics().caption_margin;
        a.adjusted(self.controls_rect().right() - a.left() + m, 0, -m, 0)
    }
    fn layout(&self) {
        let m = self.theme.metrics();
        let b = self.title_bar_rect();
        let mut left = b.left() + m.buttons_margin;
        let top = b.top() + ((b.height() - m.button_size) / 2).max(0);
        for button in self.buttons.borrow_mut().iter_mut() {
            button.set_geometry(Rect::new(left, top, m.button_size, m.button_size));
            left += m.button_size + m.button_spacing;
        }
    }
    fn update_node(&self) {
        if let (Some(n), Some(w)) = (self.node(), self.window()) {
            n.with(|n| {
                n.set_geometry(self.presentation.get().presented);
                n.set_visible(!w.frame_insets().is_null());
            });
        }
    }
    fn sync(&self, t: &SurfaceHierarchy, w: &Window) {
        let presentation = FramePresentation::evaluate(t, w, &self.theme);
        if self.presentation.replace(presentation) == presentation {
            return;
        }
        self.layout();
        self.update_node();
        self.schedule_repaint();
    }
    fn schedule_repaint(&self) {
        // Decoration edits are retained scene damage, not animation clock
        // edges. The node records them even when hidden; its ordinary change
        // callback wakes visible output demand, and the next reveal repairs
        // hidden edits. WindowAnimation owns its own frame clock.
        if let Some(n) = self.node() {
            n.with(|n| n.notify_changed());
        }
    }
    fn origin(&self) -> Point {
        self.window()
            .map(|w| w.bounds().top_left() + self.presentation.get().presented.top_left())
            .unwrap_or_default()
    }
    fn to_frame(&self, at: PointF) -> Point {
        at.to_point() - self.origin()
    }
    fn resize_edge(&self, p: Point) -> ResizeEdge {
        if self.window().is_none_or(|w| {
            !w.is_resizable() || w.state().is_fullscreen() || w.state().is_minimized()
        }) {
            return ResizeEdge::None;
        }
        let m = self.theme.metrics();
        resize_edge_for(
            &self.presentation.get().shape,
            self.frame_rect(),
            p,
            m.resize_margin,
            m.resize_corner,
        )
    }
    fn button_index(&self, p: Point) -> Option<usize> {
        if self.resize_edge(p) != ResizeEdge::None {
            return None;
        }
        self.buttons
            .borrow()
            .iter()
            .position(|b| b.geometry().contains(p))
    }
    fn set_hovered_button(&self, i: Option<usize>) {
        let old = self.hovered_button.replace(i);
        if i == old {
            return;
        }
        let mut b = self.buttons.borrow_mut();
        if let Some(j) = old {
            b[j].set_hovered(false);
        }
        if let Some(j) = i {
            b[j].set_hovered(true);
        }
        drop(b);
        self.schedule_repaint();
    }
    fn set_controls_hovered(&self, v: bool) {
        if self.controls_hovered.replace(v) != v {
            self.schedule_repaint();
        }
    }
    fn set_button_inside(&self, i: usize, p: Point) {
        let changed = {
            let mut bs = self.buttons.borrow_mut();
            let inside = bs[i].geometry().contains(p);
            bs[i].set_hovered(inside)
        };
        if changed {
            self.schedule_repaint();
        }
    }
    fn toggle_maximize(&self, t: &mut SurfaceHierarchy, w: &Window) {
        if w.state().is_maximized() {
            w.restore(t)
        } else {
            w.maximize(t)
        }
    }
    fn press(
        &self,
        t: &mut SurfaceHierarchy,
        ts: Timestamp,
        at: PointF,
        touch: Option<i32>,
    ) -> bool {
        let Some(w) = self.window() else {
            return false;
        };
        if self.pressed_button.get().is_some() {
            return true;
        }
        let p = self.to_frame(at);
        if let Some(i) = self.button_index(p) {
            self.pressed_button.set(Some(i));
            self.touch.set(touch);
            self.touch_point.set(p);
            self.buttons.borrow_mut()[i].set_pressed(true);
            self.set_hovered_button(Some(i));
            self.schedule_repaint();
            return true;
        }
        let edge = self.resize_edge(p);
        if edge != ResizeEdge::None {
            if let Some(m) = self.manager.upgrade() {
                m.event_handler().begin_resize(t, &w, edge, at, touch);
            }
            return true;
        }
        if self.title_bar_rect().contains(p) {
            let slop = if touch.is_some() { 20 } else { 4 };
            let double = self.last_title_press.get().is_some_and(|(old, q)| {
                ts.saturating_sub(old) <= 400 * MILLISECOND
                    && (p.x - q.x).abs() <= slop
                    && (p.y - q.y).abs() <= slop
            });
            self.last_title_press
                .set(if double { None } else { Some((ts, p)) });
            if double {
                self.toggle_maximize(t, &w);
            } else if let Some(m) = self.manager.upgrade() {
                m.event_handler().begin_move(t, &w, at, touch);
            }
        }
        true
    }
    fn release_button(&self, t: &mut SurfaceHierarchy, p: Point) {
        let Some(i) = self.pressed_button.take() else {
            return;
        };
        let action = {
            let mut b = self.buttons.borrow_mut();
            b[i].set_pressed(false);
            b[i].geometry().contains(p).then(|| b[i].kind())
        };
        self.schedule_repaint();
        let Some(w) = self.window() else {
            return;
        };
        match action {
            Some(CaptionButtonType::Close) => w.request_close(),
            Some(CaptionButtonType::Minimize) => w.minimize(t),
            Some(CaptionButtonType::Maximize) => self.toggle_maximize(t, &w),
            None => (),
        }
    }
    fn detach_node(&self) {
        if let Some(n) = self.node.take() {
            if let Some(parent) = n.with(|n| n.parent()).flatten() {
                parent.with(|p| p.remove_child(&n));
            }
        }
    }
}
impl WindowFrame for Decoration {
    fn extents(&self) -> Insets {
        let i = self.theme.metrics().insets();
        if self.window().is_some_and(|w| w.state().is_maximized()) {
            Insets::new(0, i.top, 0, 0)
        } else {
            i
        }
    }
    fn input_bounds(&self) -> Rect {
        let m = self.theme.metrics().resize_margin;
        self.window()
            .map(|w| w.bounds().adjusted(-m, -m, m, m))
            .unwrap_or_default()
    }
    fn area_at(&self, at: PointF) -> FrameArea {
        let Some(w) = self
            .window()
            .filter(|w| w.is_visible() && !w.frame_insets().is_null())
        else {
            return FrameArea::None;
        };
        if !self.input_bounds().contains(at.to_point()) {
            return FrameArea::None;
        }
        let p = self.to_frame(at);
        if self.resize_edge(p) != ResizeEdge::None {
            FrameArea::ResizeBorder
        } else if self.button_index(p).is_some() {
            FrameArea::CaptionButton
        } else if self.title_bar_rect().contains(p) {
            FrameArea::TitleBar
        } else if self.frame_rect().contains(p)
            && !w.frame_insets().inset_rect(self.frame_rect()).contains(p)
        {
            FrameArea::ResizeBorder
        } else {
            FrameArea::None
        }
    }
    fn cursor_shape_at(&self, at: PointF) -> CursorShape {
        resize_cursor(self.resize_edge(self.to_frame(at)))
    }
    fn title_bar_bounds(&self) -> Rect {
        if self.window().is_none_or(|w| w.frame_insets().is_null()) {
            return Rect::default();
        }
        let p = self.origin();
        self.title_bar_rect().translated(p.x, p.y)
    }
    fn caption_button_bounds(&self) -> Vec<Rect> {
        if self.window().is_none_or(|w| w.frame_insets().is_null()) {
            return vec![];
        }
        let p = self.origin();
        self.buttons()
            .iter()
            .map(|b| b.geometry().translated(p.x, p.y))
            .collect()
    }
    fn on_pointer_motion(&self, _: Timestamp, at: PointF) -> bool {
        if self.window().is_none() {
            return false;
        }
        let p = self.to_frame(at);
        if self.pressed_button.get().is_some() && self.touch.get().is_some() {
            return true;
        }
        self.set_controls_hovered(
            self.controls_rect().contains(p) && self.resize_edge(p) == ResizeEdge::None,
        );
        if let Some(i) = self.pressed_button.get() {
            self.set_button_inside(i, p);
        } else {
            self.set_hovered_button(self.button_index(p));
        }
        true
    }
    fn on_pointer_button(&self, ts: Timestamp, at: PointF, pressed: bool) -> bool {
        self.dispatcher
            .mutate(|t| self.on_pointer_button_in_tree(t, ts, at, pressed))
            .unwrap_or(false)
    }
    fn on_pointer_button_in_tree(
        &self,
        t: &mut SurfaceHierarchy,
        ts: Timestamp,
        at: PointF,
        pressed: bool,
    ) -> bool {
        if self.window().is_none() {
            return false;
        }
        if pressed {
            return self.press(t, ts, at, None);
        }
        if self.pressed_button.get().is_none() || self.touch.get().is_some() {
            return false;
        }
        self.release_button(t, self.to_frame(at));
        true
    }
    fn on_touch_down(&self, ts: Timestamp, id: i32, at: PointF) -> bool {
        self.dispatcher
            .mutate(|t| self.on_touch_down_in_tree(t, ts, id, at))
            .unwrap_or(false)
    }
    fn on_touch_down_in_tree(
        &self,
        t: &mut SurfaceHierarchy,
        ts: Timestamp,
        id: i32,
        at: PointF,
    ) -> bool {
        self.press(t, ts, at, Some(id))
    }
    fn on_touch_motion(&self, _: Timestamp, id: i32, at: PointF) -> bool {
        let Some(i) = self
            .pressed_button
            .get()
            .filter(|_| self.window().is_some() && self.touch.get() == Some(id))
        else {
            return false;
        };
        let p = self.to_frame(at);
        self.touch_point.set(p);
        self.set_button_inside(i, p);
        true
    }
    fn on_touch_up(&self, ts: Timestamp, id: i32) -> bool {
        self.dispatcher
            .mutate(|t| self.on_touch_up_in_tree(t, ts, id))
            .unwrap_or(false)
    }
    fn on_touch_up_in_tree(&self, t: &mut SurfaceHierarchy, _: Timestamp, id: i32) -> bool {
        if self.window().is_none()
            || self.pressed_button.get().is_none()
            || self.touch.get() != Some(id)
        {
            return false;
        }
        self.touch.set(None);
        self.set_hovered_button(None);
        self.release_button(t, self.touch_point.get());
        true
    }
    fn on_touch_cancel(&self) {
        if self.touch.get().is_some() {
            self.cancel_press();
        }
    }
    fn on_pointer_leave(&self) {
        self.set_hovered_button(None);
        self.set_controls_hovered(false);
    }
    fn is_tracking_press(&self) -> bool {
        self.pressed_button.get().is_some() && self.touch.get().is_none()
    }
    fn cancel_press(&self) {
        if let Some(i) = self.pressed_button.take() {
            self.touch.set(None);
            self.buttons.borrow_mut()[i].set_pressed(false);
            self.set_hovered_button(None);
            self.schedule_repaint();
        }
    }
}
impl WindowObserver for Decoration {
    fn on_window_bounds_changed(&self, t: &mut SurfaceHierarchy, w: &Window, _: Rect) {
        self.sync(t, w)
    }
    fn on_window_content_changed(&self, t: &mut SurfaceHierarchy, w: &Window) {
        self.sync(t, w)
    }
    fn on_window_frame_changed(&self, t: &mut SurfaceHierarchy, w: &Window) {
        self.sync(t, w)
    }
    fn on_window_state_type_changed(
        &self,
        t: &mut SurfaceHierarchy,
        w: &Window,
        _: WindowStateType,
    ) {
        self.sync(t, w)
    }
    fn on_window_activation_changed(&self, _: &mut SurfaceHierarchy, _: &Window, _: bool) {
        self.schedule_repaint()
    }
    fn on_window_title_changed(&self, _: &mut SurfaceHierarchy, _: &Window) {
        self.schedule_repaint()
    }
    fn on_window_destroying(&self, _: &mut SurfaceHierarchy, w: &Window) {
        if let Some(id) = self.observer.take() {
            w.remove_observer(id);
        }
        self.window.replace(Weak::new());
        self.detach_node();
    }
}
impl ThemeObserver for Decoration {
    fn on_theme_changed(&self) {
        self.layout();
        self.schedule_repaint();
    }
}
impl Drop for Decoration {
    fn drop(&mut self) {
        if let (Some(w), Some(id)) = (self.window(), self.observer.take()) {
            w.remove_observer(id);
        }
        // remove_child notifies the old scene ancestry before detaching.
        self.detach_node();
    }
}
pub struct DecorationProvider {
    theme: Rc<Theme>,
    manager: Weak<WindowManager>,
    tree: SurfaceDispatcher,
}
impl DecorationProvider {
    pub fn new(
        theme: &Rc<Theme>,
        manager: &Rc<WindowManager>,
        tree: SurfaceDispatcher,
    ) -> Rc<Self> {
        Rc::new(Self {
            theme: theme.clone(),
            manager: Rc::downgrade(manager),
            tree,
        })
    }
}
impl FrameProvider for DecorationProvider {
    fn create_frame(&self, w: &Window) -> Option<Rc<dyn WindowFrame>> {
        let d = Decoration::new(w, &self.manager, self.tree.clone(), &self.theme);
        let _ = self.tree.try_read(|t| d.sync(t, w));
        Some(d)
    }
    fn create_frame_in_tree(
        &self,
        t: &mut SurfaceHierarchy,
        w: &Window,
    ) -> Option<Rc<dyn WindowFrame>> {
        let d = Decoration::new(w, &self.manager, self.tree.clone(), &self.theme);
        d.sync(t, w);
        Some(d)
    }
    fn default_extents(&self) -> Insets {
        self.theme.metrics().insets()
    }
}
