// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! Source dock_tooltip.cpp and hover ownership of dock_window_interaction.cpp.
//! Label size must come from native text measurement at Dock scale; no fake
//! font metrics, paint or popup window creation.
use super::dock_settings::Direction;
use crate::{
    render::glass::GlassParams,
    shell::{
        shell_data::popup_glass,
        shell_style::{ShellComponent, component_glass, component_radius},
    },
};
use lawn_toolkit::{
    base::{
        event_loop::EventLoop,
        geometry::{PointF, Rect, RectF, SizeF},
        signal::Signal,
        timer::Timer,
    },
    ui::{
        bubble_shape::{BubbleShape, Edge},
        geometry::RectF as UiRectF,
        path::Path,
        popup_placement::{PopupAnchor, PopupPlacement},
        theme::Theme,
    },
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};
pub struct TooltipPlacement {
    pub popup: PopupPlacement,
    pub size: SizeF,
    pub label: UiRectF,
    pub bubble: BubbleShape,
    pub blur: Rect,
    pub radius: i32,
    pub glass: GlassParams,
    pub outline: Path,
}
#[allow(clippy::too_many_arguments)]
pub fn place(
    text_size: SizeF,
    target: PointF,
    far_side: f64,
    offset: PointF,
    across: bool,
    contained: bool,
    direction: Direction,
    dock_window: Rect,
    available: Rect,
    theme: &Theme,
) -> TooltipPlacement {
    let mut bubble = BubbleShape {
        radius: component_radius(ShellComponent::DockTooltip, theme.medium_radius),
        continuous_corners: true,
        arrow_edge: if across { Edge::None } else { Edge::Bottom },
        ..Default::default()
    };
    let width = (text_size.width + theme.large_spacing * 1.5)
        .max(if across {
            0.
        } else {
            bubble.minimum_edge_length()
        })
        .ceil();
    let height =
        (text_size.height + theme.large_spacing + if across { 0. } else { bubble.arrow_length })
            .ceil();
    let available = available.translated(-dock_window.x(), -dock_window.y());
    let gap = theme.small_spacing + if across { bubble.arrow_length } else { 0. };
    let within = |pos: f64, size: f64, start: f64, length: f64| {
        if !contained {
            (pos - size / 2.).round()
        } else {
            (pos - size / 2.)
                .min(start + length - size)
                .max(start)
                .round()
        }
    };
    let (mut x, mut y) = if across {
        (
            if direction == Direction::Left {
                far_side + gap
            } else {
                far_side - gap - width
            },
            within(
                target.y,
                height,
                available.y() as f64,
                available.height() as f64,
            ),
        )
    } else {
        (
            within(
                target.x,
                width,
                available.x() as f64,
                available.width() as f64,
            ),
            far_side - gap - height,
        )
    };
    bubble.width = width;
    bubble.height = height;
    bubble.arrow_position = if across { target.y - y } else { target.x - x };
    x += offset.x;
    y += offset.y;
    let body = bubble.body_rect();
    let popup = PopupPlacement {
        anchor_rect: UiRectF {
            x,
            y,
            width: 1.,
            height: 1.,
        },
        anchor: PopupAnchor::TopLeft,
        gravity: PopupAnchor::BottomRight,
        flip_x: false,
        flip_y: false,
        slide: false,
        ..Default::default()
    };
    let label = UiRectF {
        x: body.x + (body.width - text_size.width) / 2.,
        y: body.y + (body.height - text_size.height) / 2.,
        width: text_size.width,
        height: text_size.height,
    };
    let glass = component_glass(
        ShellComponent::DockTooltip,
        if theme.dark_mode {
            popup_glass(0.17, 0.17, 0.19, 0.6)
        } else {
            popup_glass(1., 1., 1., 0.6)
        },
        theme.dark_mode,
    );
    let blur = Rect::new(
        body.x.floor() as i32,
        body.y.floor() as i32,
        body.width.ceil() as i32,
        body.height.ceil() as i32,
    );
    let radius = bubble.radius.min(body.width.min(body.height) / 2.).round() as i32;
    TooltipPlacement {
        popup,
        size: SizeF::new(width, height),
        label,
        bubble,
        blur,
        radius,
        glass,
        outline: bubble.path(),
    }
}
/// Original farSide: the tooltip must clear the full magnified reach while
/// tracking/held, not merely the currently drawn icon.
pub fn far_side(
    direction: Direction,
    full_magnification: bool,
    reach: f64,
    rest: RectF,
    slot: RectF,
    drawn: RectF,
    rest_panel: Rect,
) -> f64 {
    match direction {
        Direction::Left => (rest_panel.right() as f64)
            .max(if full_magnification {
                rest.right() + reach
            } else {
                slot.x() + drawn.right()
            })
            .ceil(),
        Direction::Right => (rest_panel.x() as f64)
            .min(if full_magnification {
                rest.x() - reach
            } else {
                slot.x() + drawn.x()
            })
            .floor(),
        _ => (rest_panel.y() as f64)
            .min(if full_magnification {
                rest.y() - reach
            } else {
                slot.y() + drawn.y()
            })
            .floor(),
    }
}
pub struct TooltipOwner {
    timer: Rc<Timer>,
    owner: RefCell<Option<String>>,
    text: RefCell<String>,
    shown: Cell<bool>,
    menu_open: Cell<bool>,
    pub changed: Signal<()>,
}
impl TooltipOwner {
    pub fn new(ev: &Rc<EventLoop>) -> Rc<Self> {
        let a = Rc::new(Self {
            timer: Timer::new(ev),
            owner: Default::default(),
            text: Default::default(),
            shown: Default::default(),
            menu_open: Default::default(),
            changed: Default::default(),
        });
        a.timer.set_single_shot(true);
        let w = Rc::downgrade(&a);
        a.timer.on_timeout(move |_| {
            if let Some(a) = w.upgrade() {
                a.hide();
            }
        });
        a
    }
    pub fn is_shown(&self) -> bool {
        self.shown.get()
    }
    pub fn owner(&self) -> Option<String> {
        self.owner.borrow().clone()
    }
    pub fn text(&self) -> String {
        self.text.borrow().clone()
    }
    pub fn hide(&self) {
        self.timer.stop();
        self.owner.take();
        if self.shown.replace(false) {
            self.changed.emit(());
        }
    }
    pub fn set_menu_open(&self, open: bool) {
        self.menu_open.set(open);
        if open {
            self.hide();
        }
    }
    pub fn hover(&self, id: &str, text: &str, entered: bool) {
        if entered {
            self.timer.stop();
            if self.menu_open.get() || text.is_empty() {
                return;
            }
            self.owner.replace(Some(id.into()));
            self.text.replace(text.into());
            self.shown.set(true);
            self.changed.emit(());
        } else if self.owner.borrow().as_deref() == Some(id) {
            let _ = self.timer.start_with(Duration::from_millis(150));
        }
    }
    pub fn icon_bounced(&self, id: &str) {
        if self.is_shown() && self.owner.borrow().as_deref() == Some(id) {
            self.changed.emit(());
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    #[test]
    fn bottom_tooltip_clamps_to_workarea_and_arrow_stays_before_bounce() {
        let theme = Theme::default();
        let window = Rect::new(0, 780, 1000, 60);
        let work = Rect::new(0, 28, 1000, 800);
        let a = place(
            SizeF::new(100., 18.),
            PointF::new(10., 20.),
            -30.,
            PointF::new(3., -4.),
            false,
            true,
            Direction::Bottom,
            window,
            work,
            &theme,
        );
        assert_eq!(a.popup.anchor_rect.x, 3.);
        assert_eq!(a.bubble.arrow_position, 10.);
        assert_eq!(a.bubble.arrow_edge, Edge::Bottom);
        assert_eq!(a.blur.height(), a.size.height as i32 - 6);
        assert!(!a.popup.slide);
        assert_eq!(a.label.width, 100.);
        let b = place(
            SizeF::new(100., 18.),
            PointF::new(50., 55.),
            90.,
            PointF::default(),
            true,
            true,
            Direction::Left,
            window,
            work,
            &theme,
        );
        assert_eq!(b.bubble.arrow_edge, Edge::None);
        assert_eq!(b.popup.anchor_rect.x, 90. + theme.small_spacing + 6.);
        assert_eq!(b.blur.height(), b.size.height as i32);
        let rest = RectF::new(40., 10., 50., 50.);
        let slot = RectF::new(30., 15., 60., 60.);
        let drawn = RectF::new(5., 2., 55., 55.);
        let panel = Rect::new(20, 10, 100, 70);
        assert_eq!(
            far_side(Direction::Bottom, true, 30., rest, slot, drawn, panel),
            -20.
        );
        assert_eq!(
            far_side(Direction::Bottom, false, 30., rest, slot, drawn, panel),
            10.
        );
    }
    #[test]
    fn next_enter_owns_tooltip_before_previous_leave_and_real_timer_hides_after_last_leave() {
        let ev = EventLoop::new().unwrap();
        let a = TooltipOwner::new(&ev);
        a.hover("a", "App A", true);
        a.hover("b", "App B", true);
        a.hover("a", "App A", false);
        assert_eq!(a.owner().as_deref(), Some("b"));
        assert!(!a.timer.is_active());
        a.hover("b", "App B", false);
        assert!(a.timer.is_active());
        let until = Instant::now() + Duration::from_secs(2);
        while a.is_shown() {
            ev.dispatch().unwrap();
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(1));
        }
        a.set_menu_open(true);
        a.hover("c", "App C", true);
        assert!(!a.is_shown());
        assert!(a.owner().is_none());
    }
}
