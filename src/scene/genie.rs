// Copyright 2026 Jordi Gomez <gnugomez@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Original minimize funnel mesh, canonical dock coordinates and clipping.
use lawn_toolkit::base::geometry::{PointF, RectF};
const FUNNEL_END: f64 = 0.445;
const SLIDE_START: f64 = 0.34;
const MAX_CELLS: i32 = 128;
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GenieSetup {
    pub frame: RectF,
    pub drawn: RectF,
    pub icon: RectF,
    pub screen: RectF,
    pub dock: RectF,
    pub bump: Option<f64>,
    pub duration_ms: f64,
    pub grid_resolution: f64,
    pub restore: bool,
}
impl Default for GenieSetup {
    fn default() -> Self {
        Self {
            frame: RectF::default(),
            drawn: RectF::default(),
            icon: RectF::default(),
            screen: RectF::default(),
            dock: RectF::default(),
            bump: None,
            duration_ms: 490.,
            grid_resolution: 30.,
            restore: false,
        }
    }
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GenieFrame {
    pub columns: i32,
    pub rows: i32,
    pub points: Vec<PointF>,
    pub clip: Option<RectF>,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Bottom,
    Top,
    Left,
    Right,
}
fn ease(t: f64) -> f64 {
    1. / 2. * (1. - (std::f64::consts::PI * t.clamp(0., 1.)).cos())
}
fn dock_side(icon: RectF, screen: RectF) -> Side {
    let c = icon.center();
    let left = (c.x - screen.left()).abs();
    let top = (c.y - screen.top()).abs();
    let right = (screen.right() - c.x).abs();
    let bottom = (screen.bottom() - c.y).abs();
    let nearest = left.min(top).min(right).min(bottom);
    if left == nearest {
        Side::Left
    } else if top == nearest {
        Side::Top
    } else if right == nearest {
        Side::Right
    } else {
        Side::Bottom
    }
}
fn to_canonical(p: PointF, side: Side) -> PointF {
    match side {
        Side::Bottom => p,
        Side::Top => PointF::new(p.x, -p.y),
        Side::Right => PointF::new(p.y, p.x),
        Side::Left => PointF::new(p.y, -p.x),
    }
}
fn from_canonical(p: PointF, side: Side) -> PointF {
    match side {
        Side::Bottom => p,
        Side::Top => PointF::new(p.x, -p.y),
        Side::Right => PointF::new(p.y, p.x),
        Side::Left => PointF::new(-p.y, p.x),
    }
}
fn normalized(a: PointF, b: PointF) -> RectF {
    RectF::new(
        a.x.min(b.x),
        a.y.min(b.y),
        (a.x - b.x).abs(),
        (a.y - b.y).abs(),
    )
}
fn canonical_rect(rect: RectF, side: Side) -> RectF {
    normalized(
        to_canonical(rect.top_left(), side),
        to_canonical(rect.bottom_right(), side),
    )
}
fn screen_rect(rect: RectF, side: Side) -> RectF {
    normalized(
        from_canonical(rect.top_left(), side),
        from_canonical(rect.bottom_right(), side),
    )
}
struct Model {
    side: Side,
    frame: RectF,
    drawn: RectF,
    icon: RectF,
    bump: f64,
    bump_ms: f64,
    length_ms: f64,
}
fn model_for(setup: &GenieSetup) -> Model {
    let side = dock_side(setup.icon, setup.screen);
    let frame = canonical_rect(setup.frame, side);
    let drawn = canonical_rect(setup.drawn, side);
    let icon = canonical_rect(setup.icon, side);
    let bump = setup.bump.map(|b| b.max(0.)).unwrap_or_else(|| {
        let clear_of = if setup.dock.is_empty() {
            icon.top()
        } else {
            icon.top().min(canonical_rect(setup.dock, side).top())
        };
        (frame.bottom() - clear_of).max(0.)
    });
    let length_ms = genie_duration(setup);
    let bump_ms = if bump != 0. {
        FUNNEL_END * length_ms
    } else {
        0.
    };
    Model {
        side,
        frame,
        drawn,
        icon,
        bump,
        bump_ms,
        length_ms,
    }
}
pub fn genie_rise(setup: &GenieSetup) -> f64 {
    model_for(&GenieSetup {
        bump: None,
        ..*setup
    })
    .bump
}
pub fn genie_envelope(setup: &GenieSetup, rise: f64) -> RectF {
    let m = model_for(setup);
    let margin = 2.
        + 0f64
            .max(m.frame.left() - m.drawn.left())
            .max(m.drawn.right() - m.frame.right())
            .max(m.frame.top() - m.drawn.top())
            .max(m.drawn.bottom() - m.frame.bottom());
    let left = m.drawn.left().min(m.icon.left()) - margin;
    let right = m.drawn.right().max(m.icon.right()) + margin;
    let top = m.drawn.top() - rise.max(0.) - margin;
    let bottom = m.drawn.bottom().max(m.icon.bottom()) + margin;
    screen_rect(RectF::from_edges(left, top, right, bottom), m.side)
}
pub fn genie_duration(setup: &GenieSetup) -> f64 {
    setup.duration_ms.max(1.)
}
pub fn genie_rise_ms(setup: &GenieSetup) -> f64 {
    model_for(setup).bump_ms
}
pub fn genie_over_dock(setup: &GenieSetup, elapsed_ms: f64) -> bool {
    let m = model_for(setup);
    if m.bump == 0. {
        return true;
    }
    let t = if setup.restore {
        m.length_ms - elapsed_ms
    } else {
        elapsed_ms
    };
    if setup.restore {
        t > m.bump_ms
    } else {
        t >= m.bump_ms
    }
}
pub fn genie_frame(setup: &GenieSetup, elapsed_ms: f64) -> GenieFrame {
    let mut frame = GenieFrame::default();
    genie_frame_into(setup, elapsed_ms, &mut frame);
    frame
}
pub fn genie_frame_into(setup: &GenieSetup, elapsed_ms: f64, frame: &mut GenieFrame) {
    frame.points.clear();
    frame.clip = None;
    frame.columns = 0;
    frame.rows = 0;
    let m = model_for(setup);
    if setup.drawn.is_empty() || setup.frame.is_empty() {
        return;
    }
    let t = if setup.restore {
        m.length_ms - elapsed_ms
    } else {
        elapsed_ms
    };
    let g = (t / m.length_ms).clamp(0., 1.);
    let funnel = ease(g / FUNNEL_END);
    let slide = ease((g - SLIDE_START) / (1. - SLIDE_START));
    let clip = t >= m.bump_ms;
    let resolution = setup.grid_resolution.max(1.);
    frame.columns = ((setup.drawn.width() / resolution).ceil() as i32).clamp(1, MAX_CELLS);
    frame.rows = ((setup.drawn.height() / resolution).ceil() as i32).clamp(1, MAX_CELLS);
    let vertical = matches!(m.side, Side::Bottom | Side::Top);
    let along_count = (if vertical { frame.rows } else { frame.columns }) + 1;
    let across_count = (if vertical { frame.columns } else { frame.rows }) + 1;
    let risen = m.frame.top() - m.bump * funnel;
    let distance = (m.icon.top() - risen).max(1.);
    let top = risen + slide * distance;
    let resting_bottom = risen + m.frame.height();
    let lowest = resting_bottom.max(m.icon.bottom());
    let squeezed_bottom = lowest + slide * (m.icon.bottom() - lowest);
    let bottom = top.max((resting_bottom + slide * distance).min(squeezed_bottom));
    let mut alongs = [(0., 0.); (MAX_CELLS + 1) as usize];
    let mut acrosses = [(0., 0.); (MAX_CELLS + 1) as usize];
    for i in 0..along_count {
        let f = i as f64 / (along_count - 1) as f64;
        let screen = PointF::new(
            setup.drawn.x() + setup.drawn.width() * f,
            setup.drawn.y() + setup.drawn.height() * f,
        );
        let along = to_canonical(screen, m.side).y - m.frame.top();
        let y = top + (bottom - top) * along / m.frame.height();
        alongs[i as usize] = (funnel * ease((y - risen) / distance), y);
    }
    for i in 0..across_count {
        let f = i as f64 / (across_count - 1) as f64;
        let screen = PointF::new(
            setup.drawn.x() + setup.drawn.width() * f,
            setup.drawn.y() + setup.drawn.height() * f,
        );
        let x = to_canonical(screen, m.side).x;
        acrosses[i as usize] = (
            x,
            m.icon.left() + m.icon.width() * (x - m.frame.left()) / m.frame.width(),
        );
    }
    frame
        .points
        .reserve(((frame.columns + 1) * (frame.rows + 1)) as usize);
    for r in 0..=frame.rows {
        for c in 0..=frame.columns {
            let (scale, y) = alongs[(if vertical { r } else { c }) as usize];
            let (x, target) = acrosses[(if vertical { c } else { r }) as usize];
            frame.points.push(from_canonical(
                PointF::new(x + scale * (target - x), y),
                m.side,
            ));
        }
    }
    if clip {
        let left = m.drawn.left().min(m.icon.left());
        let right = m.drawn.right().max(m.icon.right());
        let top = m.drawn.top() - m.bump;
        frame.clip = Some(screen_rect(
            RectF::from_edges(left, top, right, m.icon.bottom()),
            m.side,
        ));
    }
}
