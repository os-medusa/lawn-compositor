// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//
// Source CaptureOverlay::View interaction/layout state. Real ShellWindow,
// embedded GPUI view, visual effects and event delivery remain host-owned.
use super::screen_capture::{Intent, Output, Picked, ScreenCapture, Source, Style};
use lawn_toolkit::base::geometry::{Point, PointF, Rect, RectF, SizeF};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Shape {
    #[default]
    Arrow,
    Crosshair,
    Camera,
    OpenHand,
    ClosedHand,
    ResizeHorizontal,
    ResizeVertical,
    ResizeDiagonal,
    ResizeAntiDiagonal,
}
#[derive(Clone, Copy, Debug, Default)]
pub struct Modifiers {
    pub shift: bool,
    pub alt: bool,
    pub control: bool,
}
#[derive(Clone, Copy, Debug)]
pub struct PointerEvent {
    pub position: PointF,
    pub modifiers: Modifiers,
    pub left: bool,
    pub touch: bool,
    pub pointer_inside: bool,
}
impl PointerEvent {
    pub fn left(position: PointF) -> Self {
        Self {
            position,
            modifiers: Modifiers::default(),
            left: true,
            touch: false,
            pointer_inside: true,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Escape,
    Return,
    KeypadEnter,
    Space,
    Other,
}

pub fn js_round(value: f64) -> f64 {
    (value + 0.5).floor()
}
pub fn between(a: PointF, b: PointF) -> RectF {
    RectF::new(
        a.x.min(b.x),
        a.y.min(b.y),
        (a.x - b.x).abs(),
        (a.y - b.y).abs(),
    )
}
pub fn local_rect(screen: Rect, rect: Rect) -> RectF {
    RectF::new(
        f64::from(rect.x() - screen.x()),
        f64::from(rect.y() - screen.y()),
        f64::from(rect.width()),
        f64::from(rect.height()),
    )
}
/// Round the individual edges with the source JS rounding rule.
pub fn global_rect(screen: Rect, rect: RectF) -> Rect {
    let left = js_round(rect.x() + f64::from(screen.x())) as i32;
    let top = js_round(rect.y() + f64::from(screen.y())) as i32;
    Rect::new(
        left,
        top,
        js_round(rect.right() + f64::from(screen.x())) as i32 - left,
        js_round(rect.bottom() + f64::from(screen.y())) as i32 - top,
    )
}
pub fn contains_centre(screen: Rect, rect: Rect) -> bool {
    let centre = rect.center_f();
    centre.x >= f64::from(screen.x())
        && centre.x < f64::from(screen.right())
        && centre.y >= f64::from(screen.y())
        && centre.y < f64::from(screen.bottom())
}
pub fn place_toolbar(screen: Rect, area: Rect, saved: Rect, size: SizeF) -> RectF {
    let (x, y) = if saved.width() > 0 && contains_centre(screen, saved) {
        let local = local_rect(screen, saved);
        (
            js_round(local.x())
                .min(f64::from(screen.width()) - size.width)
                .max(0.),
            js_round(local.y())
                .min(f64::from(screen.height()) - size.height)
                .max(0.),
        )
    } else {
        let area = local_rect(screen, area);
        (
            js_round(area.x() + (area.width() - size.width) / 2.),
            js_round(area.bottom() - size.height),
        )
    };
    RectF::new(x, y, size.width, size.height)
}
/// Source handle indices: corners 0..3, edges 4..7, inside 8, outside -1.
pub fn handle_at(screen: Rect, selection: Rect, pointer: PointF) -> i32 {
    if selection.width() <= 0 || !contains_centre(screen, selection) {
        return -1;
    }
    let s = local_rect(screen, selection);
    let corners = [
        PointF::new(s.x(), s.y()),
        PointF::new(s.right(), s.y()),
        PointF::new(s.right(), s.bottom()),
        PointF::new(s.x(), s.bottom()),
    ];
    for (i, p) in corners.iter().enumerate() {
        if (pointer.x - p.x).abs() <= 8. && (pointer.y - p.y).abs() <= 8. {
            return i as i32;
        }
    }
    let within_x = pointer.x >= s.x() && pointer.x <= s.right();
    let within_y = pointer.y >= s.y() && pointer.y <= s.bottom();
    if within_x && (pointer.y - s.y()).abs() <= 5. {
        return 4;
    }
    if within_y && (pointer.x - s.right()).abs() <= 5. {
        return 5;
    }
    if within_x && (pointer.y - s.bottom()).abs() <= 5. {
        return 6;
    }
    if within_y && (pointer.x - s.x()).abs() <= 5. {
        return 7;
    }
    if within_x && within_y { 8 } else { -1 }
}

pub struct CaptureOverlay {
    output: Output,
    active: bool,
    draft: RectF,
    pointer: PointF,
    pointer_inside: bool,
    held: bool,
    dragging: bool,
    drag_handle: i32,
    drag_anchor: PointF,
    drag_last: PointF,
    drag_start: RectF,
    space_held: bool,
    shift_point: PointF,
    shift_draft: RectF,
    at_right_edge: bool,
    at_bottom_edge: bool,
}
impl CaptureOverlay {
    pub fn new(output: Output) -> Self {
        Self {
            output,
            active: false,
            draft: RectF::default(),
            pointer: PointF::default(),
            pointer_inside: false,
            held: false,
            dragging: false,
            drag_handle: -1,
            drag_anchor: PointF::default(),
            drag_last: PointF::default(),
            drag_start: RectF::default(),
            space_held: false,
            shift_point: PointF::new(-1., -1.),
            shift_draft: RectF::default(),
            at_right_edge: false,
            at_bottom_edge: false,
        }
    }
    pub fn output(&self) -> &Output {
        &self.output
    }
    pub fn set_output(&mut self, output: Output) {
        self.output = output;
    }
    pub fn sync(&mut self, capture: &ScreenCapture) {
        if self.active != capture.active() {
            self.active = capture.active();
            self.dragging = false;
            self.space_held = false;
        }
    }
    pub fn dragging(&self) -> bool {
        self.dragging
    }
    pub fn draft(&self) -> RectF {
        self.draft
    }
    pub fn drag_handle(&self) -> i32 {
        self.drag_handle
    }
    fn width(&self) -> f64 {
        f64::from(self.output.bounds.width())
    }
    fn height(&self) -> f64 {
        f64::from(self.output.bounds.height())
    }
    fn toolbar(capture: &ScreenCapture) -> bool {
        capture.style() == Some(Style::Toolbar)
    }
    fn clamp_point(&self, p: PointF) -> PointF {
        PointF::new(
            if self.width() - p.x <= 1. {
                self.width()
            } else {
                p.x.max(0.)
            },
            if self.height() - p.y <= 1. {
                self.height()
            } else {
                p.y.max(0.)
            },
        )
    }
    fn stick_to_edges(&mut self, p: PointF) -> PointF {
        self.at_right_edge = self.width() - p.x <= if self.at_right_edge { 2. } else { 1. };
        self.at_bottom_edge = self.height() - p.y <= if self.at_bottom_edge { 2. } else { 1. };
        PointF::new(
            if self.at_right_edge {
                self.width()
            } else {
                p.x
            },
            if self.at_bottom_edge {
                self.height()
            } else {
                p.y
            },
        )
    }
    fn adjusted(&self, p: PointF) -> RectF {
        let s = self.drag_start;
        let d = p - self.drag_anchor;
        if self.drag_handle == 8 {
            return RectF::new(
                (s.x() + d.x).min(self.width() - s.width()).max(0.),
                (s.y() + d.y).min(self.height() - s.height()).max(0.),
                s.width(),
                s.height(),
            );
        }
        if self.drag_handle < 0 {
            return between(self.drag_anchor, self.clamp_point(p));
        }
        let mut l = s.x();
        let mut t = s.y();
        let mut r = s.right();
        let mut b = s.bottom();
        let h = self.drag_handle;
        if matches!(h, 0 | 3 | 7) {
            l += d.x;
        }
        if matches!(h, 1 | 2 | 5) {
            r += d.x;
        }
        if matches!(h, 0 | 1 | 4) {
            t += d.y;
        }
        if matches!(h, 2 | 3 | 6) {
            b += d.y;
        }
        between(
            self.clamp_point(PointF::new(l, t)),
            self.clamp_point(PointF::new(r, b)),
        )
    }
    fn drafted(&mut self, p: PointF, modifiers: Modifiers) -> RectF {
        if self.space_held {
            let d = p - self.drag_last;
            self.drag_anchor += d;
            return self.draft.translated(d.x, d.y);
        }
        let mut rect = if modifiers.alt {
            let w = (p.x - self.drag_anchor.x).abs();
            let h = (p.y - self.drag_anchor.y).abs();
            RectF::new(
                self.drag_anchor.x - w,
                self.drag_anchor.y - h,
                w * 2.,
                h * 2.,
            )
        } else {
            between(self.drag_anchor, p)
        };
        if modifiers.shift {
            if self.shift_point.x < 0. {
                self.shift_point = p;
                self.shift_draft = self.draft;
            }
            if (p.x - self.shift_point.x).abs() >= (p.y - self.shift_point.y).abs() {
                rect = RectF::new(
                    rect.x(),
                    self.shift_draft.y(),
                    rect.width(),
                    self.shift_draft.height(),
                );
            } else {
                rect = RectF::new(
                    self.shift_draft.x(),
                    rect.y(),
                    self.shift_draft.width(),
                    rect.height(),
                );
            }
        } else {
            self.shift_point = PointF::new(-1., -1.);
        }
        between(
            self.clamp_point(rect.origin()),
            self.clamp_point(rect.bottom_right()),
        )
    }
    fn global_point(&self, p: PointF) -> Point {
        (p + PointF::new(
            f64::from(self.output.bounds.x()),
            f64::from(self.output.bounds.y()),
        ))
        .to_point()
    }
    /// Existing Shell/WindowManager owner provides the actual source picker.
    /// This model never requests system input and never discovers windows.
    fn pick(&self, capture: &ScreenCapture, p: PointF, resolve: &dyn Fn(Point) -> Option<Picked>) {
        capture.pointer_moved(self.global_point(p), resolve);
    }
    pub fn hover_changed(&mut self, hovered: bool) {
        if !hovered {
            self.pointer_inside = false;
        }
    }
    pub fn hover_move(
        &mut self,
        capture: &ScreenCapture,
        event: PointerEvent,
        resolve: &dyn Fn(Point) -> Option<Picked>,
    ) {
        if !self.held {
            self.moved(capture, event, false, resolve);
        }
    }
    pub fn pointer_move(
        &mut self,
        capture: &ScreenCapture,
        event: PointerEvent,
        resolve: &dyn Fn(Point) -> Option<Picked>,
    ) {
        self.moved(capture, event, true, resolve);
    }
    fn moved(
        &mut self,
        capture: &ScreenCapture,
        event: PointerEvent,
        held: bool,
        resolve: &dyn Fn(Point) -> Option<Picked>,
    ) {
        self.pointer_inside = true;
        self.pick(capture, event.position, resolve);
        let dragged = self.dragging && held && capture.countdown() == 0;
        let point = if dragged {
            self.stick_to_edges(event.position)
        } else {
            event.position
        };
        if dragged {
            if Self::toolbar(capture) {
                capture.set_selection(global_rect(self.output.bounds, self.adjusted(point)));
            } else {
                self.draft = self.drafted(point, event.modifiers);
            }
        }
        self.drag_last = point;
        self.pointer = event.position;
    }
    pub fn pointer_press(&mut self, capture: &ScreenCapture, event: PointerEvent) {
        if !event.left {
            return;
        }
        self.held = true;
        if capture.countdown() > 0 || capture.source() != Source::Region {
            return;
        }
        self.dragging = true;
        self.at_right_edge = false;
        self.at_bottom_edge = false;
        let stuck = self.stick_to_edges(event.position);
        self.drag_anchor = self.clamp_point(stuck);
        self.drag_last = self.drag_anchor;
        self.shift_point = PointF::new(-1., -1.);
        if Self::toolbar(capture) {
            self.drag_handle = handle_at(self.output.bounds, capture.selection(), event.position);
            self.drag_start = local_rect(self.output.bounds, capture.selection());
        } else {
            self.drag_handle = -1;
            self.draft = RectF::new(self.drag_anchor.x, self.drag_anchor.y, 0., 0.);
        }
    }
    pub fn pointer_release(
        &mut self,
        capture: &ScreenCapture,
        event: PointerEvent,
        outputs: &[Output],
        resolve: &dyn Fn(Point) -> Option<Picked>,
    ) -> Option<Intent> {
        if !event.left || !std::mem::take(&mut self.held) || capture.countdown() > 0 {
            return None;
        }
        let cancelled = event.touch && !event.pointer_inside;
        let clipboard = event.modifiers.control;
        if capture.source() != Source::Region {
            if cancelled {
                return None;
            }
            if capture.source() == Source::Window {
                self.pointer = event.position;
                self.pick(capture, event.position, resolve);
            }
            return capture.click_at(&self.output.name, outputs, clipboard);
        }
        if !self.dragging {
            return None;
        }
        self.dragging = false;
        self.space_held = false;
        if Self::toolbar(capture) {
            return None;
        }
        let draft = std::mem::take(&mut self.draft);
        if !cancelled && draft.width() >= 2. && draft.height() >= 2. {
            return capture.finish_selection(
                global_rect(self.output.bounds, draft),
                outputs,
                clipboard,
            );
        }
        None
    }
    pub fn key_press(
        &mut self,
        capture: &ScreenCapture,
        key: Key,
        repeat: bool,
        modifiers: Modifiers,
        outputs: &[Output],
        toolbar: Option<&Output>,
        resolve: &dyn Fn(Point) -> Option<Picked>,
    ) -> (bool, Option<Intent>) {
        match key {
            Key::Escape => {
                capture.cancel();
                (true, None)
            }
            Key::Return | Key::KeypadEnter => (
                true,
                if Self::toolbar(capture) {
                    capture.perform(outputs, toolbar, modifiers.control)
                } else {
                    None
                },
            ),
            Key::Space => {
                if !repeat && !Self::toolbar(capture) {
                    if self.dragging {
                        self.space_held = true;
                    } else {
                        capture.toggle_window_selection();
                        capture.refresh_picked(resolve);
                    }
                }
                (true, None)
            }
            Key::Other => (false, None),
        }
    }
    pub fn key_release(&mut self, key: Key, repeat: bool) -> bool {
        if key == Key::Space && !repeat {
            self.space_held = false;
        }
        false
    }
    pub fn shape(
        &self,
        capture: &ScreenCapture,
        toolbar: Option<RectF>,
        options_open: bool,
    ) -> Shape {
        if capture.countdown() > 0 || options_open {
            return Shape::Arrow;
        }
        if let Some(toolbar) = toolbar
            && !self.dragging
            && self.pointer_inside
            && toolbar.contains(self.pointer)
        {
            return Shape::Arrow;
        }
        if capture.source() != Source::Region {
            return Shape::Camera;
        }
        let handle = if self.dragging {
            self.drag_handle
        } else if Self::toolbar(capture) {
            handle_at(self.output.bounds, capture.selection(), self.pointer)
        } else {
            -1
        };
        match handle {
            0 | 2 => Shape::ResizeDiagonal,
            1 | 3 => Shape::ResizeAntiDiagonal,
            4 | 6 => Shape::ResizeVertical,
            5 | 7 => Shape::ResizeHorizontal,
            8 if self.dragging => Shape::ClosedHand,
            8 => Shape::OpenHand,
            _ => Shape::Crosshair,
        }
    }
    pub fn coordinates(&self, capture: &ScreenCapture) -> Option<String> {
        if Self::toolbar(capture)
            || capture.source() != Source::Region
            || !self.pointer_inside
            || !self.active
        {
            return None;
        }
        let (x, y) = if self.dragging {
            (self.draft.width(), self.draft.height())
        } else {
            (self.pointer.x, self.pointer.y)
        };
        Some(format!("{}\n{}", js_round(x) as i32, js_round(y) as i32))
    }
    pub fn coordinates_geometry(&self, size: SizeF) -> RectF {
        let p = self.pointer;
        RectF::new(
            if p.x + 12. + size.width < self.width() {
                p.x + 12.
            } else {
                p.x - 12. - size.width
            },
            if p.y + 12. + size.height < self.height() {
                p.y + 12.
            } else {
                p.y - 12. - size.height
            },
            size.width,
            size.height,
        )
    }
    pub fn countdown_badge(&self, capture: &ScreenCapture) -> Option<(i32, RectF)> {
        let area = local_rect(self.output.bounds, capture.countdown_area());
        let shown = area.intersected(RectF::new(0., 0., self.width(), self.height()));
        if capture.countdown() <= 0 || shown.is_empty() {
            return None;
        }
        Some((
            capture.countdown(),
            RectF::new(
                shown.x() + (shown.width() - 96.) / 2.,
                shown.y() + (shown.height() - 96.) / 2.,
                96.,
                96.,
            ),
        ))
    }
}
