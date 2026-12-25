// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
// OverviewDeskBarNode and its shared chrome cache from Cutefish overview_node.cpp.
use super::*;
use crate::render::glass::BackdropItem;
use crate::scene::wallpaper_node::WallpaperNode;
use lawn_toolkit::ui::{
    bitmap_painter::BitmapPainter,
    geometry::{Color as UiColor, PointF as UiPoint, RectF as UiRect},
    path::{LineCap, LineJoin},
    theme::Theme,
};
use std::collections::BTreeMap;
const WHITE: Color = Color {
    r: 1.,
    g: 1.,
    b: 1.,
    a: 1.,
};
#[derive(Clone, Default)]
pub struct Desk {
    pub bounds: RectF,
    pub name: String,
    pub active: bool,
    pub highlighted: bool,
    pub pressed: bool,
    pub dragged: bool,
    pub close_shown: bool,
    pub close_hovered: bool,
    pub close_pressed: bool,
    pub id: u32,
}
#[derive(Clone, Default)]
pub struct Bar {
    pub output: Rect,
    pub bounds: RectF,
    pub desks: Vec<Desk>,
    pub new_desk: RectF,
    pub new_desk_highlighted: bool,
}
#[derive(Clone, Default)]
pub struct DeskContent {
    pub id: u32,
    pub windows: Vec<NodeRef>,
}
type Key = (i32, i32, i32, i32, u32);
fn key(b: &Bar, id: u32) -> Key {
    (
        b.output.x(),
        b.output.y(),
        b.output.width(),
        b.output.height(),
        id,
    )
}
fn scaled_from_top(r: RectF, s: f64) -> RectF {
    if s == 1. {
        r
    } else {
        RectF::new(
            r.center().x - r.width() * s / 2.,
            r.top(),
            r.width() * s,
            r.height() * s,
        )
    }
}
fn snapped_from(r: RectF, rest: RectF, s: f64) -> RectF {
    let base = snapped(rest, s);
    RectF::new(
        base.x() + snap(r.x() - rest.x(), s),
        base.y() + snap(r.y() - rest.y(), s),
        base.width() + snap(r.width() - rest.width(), s),
        base.height() + snap(r.height() - rest.height(), s),
    )
}
fn rounded(r: &mut dyn Renderer, v: RectF, radius: f64, c: Color) {
    r.push_rounded_clip(RoundedShape {
        bounds: v,
        radius,
        ..Default::default()
    });
    r.fill_rect_f(v, c);
    r.pop_rounded_clip();
}
fn ui(c: Color) -> UiColor {
    let ch = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
    UiColor {
        r: ch(c.r),
        g: ch(c.g),
        b: ch(c.b),
        a: ch(c.a),
    }
}
fn ur(x: f64, y: f64, width: f64, height: f64) -> UiRect {
    UiRect {
        x,
        y,
        width,
        height,
    }
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Button {
    Rest,
    Hovered,
    Pressed,
}
fn popup_glass(dark: bool) -> GlassParams {
    GlassParams {
        enabled: true,
        blur_sigma: 6.,
        displacement: 20.,
        chroma: 0.03,
        saturation: 1.2,
        tint_red: if dark { 0.17 } else { 1. },
        tint_green: if dark { 0.17 } else { 1. },
        tint_blue: if dark { 0.19 } else { 1. },
        tint_alpha: 0.6,
        ..Default::default()
    }
}
fn disc_shadow(d: f64, sigma: f64) -> f64 {
    #[allow(unsafe_code)]
    #[link(name = "m")]
    unsafe extern "C" {
        fn erfc(x: f64) -> f64;
    }
    // Same standard libm erfc used by std::erfc in Cutefish: pure scalar FFI, no pointers.
    #[allow(unsafe_code)]
    unsafe {
        0.5 * erfc(d / (sigma * std::f64::consts::SQRT_2))
    }
}
impl OverviewChromeCache {
    fn plus(&self, r: &mut dyn Renderer, size: SizeF) -> Option<Rc<dyn Texture>> {
        let density = r.state().raster_scale();
        let k = format!("glyph|0|{}x{}|1,1,1,1|{density}", size.width, size.height);
        if let Some((t, _)) = self.find(&k) {
            return Some(t);
        }
        let (w, h) = (
            (size.width * density).ceil().max(1.) as i32,
            (size.height * density).ceil().max(1.) as i32,
        );
        let mut b = Bitmap::new(w, h, Format::Rgba8888Premultiplied);
        let (x, y) = (w as f64 / 2., h as f64 / 2.);
        let width = (1.6 * density).max(1.);
        let half = (w.min(h) as f64) / 2. - width;
        {
            let mut p = BitmapPainter::new(&mut b);
            p.set_antialiasing(true);
            p.draw_line(
                UiPoint { x: x - half, y },
                UiPoint { x: x + half, y },
                ui(WHITE),
                width,
                LineCap::Round,
            );
            p.draw_line(
                UiPoint { x, y: y - half },
                UiPoint { x, y: y + half },
                ui(WHITE),
                width,
                LineCap::Round,
            );
        }
        self.insert(r, k, &b, size).map(|v| v.0)
    }
    fn close(
        &self,
        r: &mut dyn Renderer,
        diam: i32,
        state: Button,
        theme: &Theme,
    ) -> Option<(Rc<dyn Texture>, i32)> {
        let density = r.state().raster_scale();
        let dark = theme.dark_mode;
        let pad = (6.75 * density).ceil() as i32;
        let k = format!(
            "close|{diam}|{state:?}|{density}|{dark}|{},{},{},{}",
            theme.text.r, theme.text.g, theme.text.b, theme.text.a
        );
        if let Some((t, _)) = self.find(&k) {
            return Some((t, pad));
        }
        let side = diam.checked_add(2i32.checked_mul(pad)?)?;
        let mut b = Bitmap::new(side, side, Format::Rgba8888Premultiplied);
        if b.is_null() {
            return None;
        }
        let radius = diam as f64 / 2.;
        let centre = pad as f64 + radius;
        let shadow = if dark { 0.36 } else { 0.14 };
        let contact = if dark { 0.22 } else { 0.07 };
        let stride = b.stride();
        for (y, row) in b.bits_mut().chunks_mut(stride).enumerate() {
            for (x, px) in row.chunks_exact_mut(4).take(side as usize).enumerate() {
                let dx = x as f64 + 0.5 - centre;
                let dy = y as f64 + 0.5 - centre;
                let past = |off: f64| dx.hypot(dy - off * density) - radius;
                let outside = (dx.hypot(dy) - radius + 0.5).clamp(0., 1.);
                let far = shadow * disc_shadow(past(0.75), 2. * density);
                let near = contact * disc_shadow(past(1.), 1.5 * density);
                px[3] = ((1. - (1. - far) * (1. - near)) * outside * 255.).round() as u8;
            }
        }
        {
            let mut p = BitmapPainter::new(&mut b);
            p.set_antialiasing(true);
            let a = match (state, dark) {
                (Button::Pressed, true) => 0.18,
                (Button::Pressed, false) => 0.10,
                (Button::Hovered, true) => 0.20,
                (Button::Hovered, false) => 0.55,
                (Button::Rest, true) => 0.10,
                (Button::Rest, false) => 0.30,
            };
            let mut fill = if state == Button::Pressed {
                Color::default()
            } else {
                WHITE
            };
            fill.a = a;
            p.fill_ellipse(
                ur(pad as f64, pad as f64, diam as f64, diam as f64),
                ui(fill),
            );
            let mut border = Path::default();
            border.add_ellipse(ur(
                pad as f64 + 0.5,
                pad as f64 + 0.5,
                diam as f64 - 1.,
                diam as f64 - 1.,
            ));
            let edge = if dark {
                faded(WHITE, 0.12)
            } else {
                faded(Color::default(), 0.07)
            };
            p.stroke_path(&border, ui(edge), 1., LineCap::Butt, LineJoin::Miter, 4.);
            let half = diam as f64 * 0.45 / 2.;
            let thickness = 0.5 * density;
            let mut ink = theme.text;
            ink.a = (ink.a as f64 * 0.72).round() as u8;
            for sign in [1., -1.] {
                let (ax, ay) = (
                    half / std::f64::consts::SQRT_2,
                    sign * half / std::f64::consts::SQRT_2,
                );
                let (bx, by) = (
                    -sign * thickness / std::f64::consts::SQRT_2,
                    thickness / std::f64::consts::SQRT_2,
                );
                let points = [
                    (-ax - bx, -ay - by),
                    (ax - bx, ay - by),
                    (ax + bx, ay + by),
                    (-ax + bx, -ay + by),
                ]
                .map(|(x, y)| UiPoint {
                    x: centre + x,
                    y: centre + y,
                });
                let mut path = Path::default();
                path.add_polygon(&points, true);
                p.fill_path(&path, ink);
            }
        }
        self.insert(
            r,
            k,
            &b,
            SizeF::new(side as f64 / density, side as f64 / density),
        )
        .map(|(t, _)| (t, pad))
    }
}
#[derive(Default)]
struct Preview {
    texture: Option<Box<dyn Texture>>,
    bounds: RectF,
    scale: f64,
    drawn: f64,
    stale: bool,
}
#[derive(Clone, Default)]
struct Placement {
    from: RectF,
    shift: Option<Tween>,
    scale: Option<Tween>,
    fade: Option<Tween>,
}
impl Placement {
    fn appearing(now: f64) -> Self {
        let ds = motion::duration_scale();
        Self {
            scale: Some(Tween::new(
                now + 50. * ds,
                0.1,
                1.,
                150.,
                0.,
                motion::ACCEL_20_DECEL_100,
            )),
            fade: Some(Tween::new(
                now + 100. * ds,
                0.,
                1.,
                100.,
                0.,
                motion::TimingCurve {
                    x1: 0.,
                    y1: 0.,
                    x2: 1.,
                    y2: 1.,
                },
            )),
            ..Default::default()
        }
    }
    fn rect(&self, to: RectF, now: f64) -> RectF {
        self.shift.map_or(to, |s| lerp(self.from, to, s.value(now)))
    }
    fn moving(&self, now: f64) -> bool {
        [self.shift, self.scale, self.fade]
            .into_iter()
            .flatten()
            .any(|t| !t.is_finished(now))
    }
    fn scale(&self, now: f64) -> f64 {
        self.scale.map_or(1., |t| t.value(now))
    }
    fn opacity(&self, now: f64) -> f32 {
        self.fade.map_or(1., |t| t.value(now) as f32)
    }
    fn move_to(&mut self, old: RectF, new: RectF, now: f64) {
        if old != new {
            self.from = self.rect(old, now);
            self.shift = Some(Tween::new(
                now,
                0.,
                1.,
                150.,
                0.,
                motion::ACCEL_20_DECEL_100,
            ));
        }
    }
}
#[derive(Clone, Default)]
struct BarMotion {
    desks: BTreeMap<u32, Placement>,
    new_desk: Placement,
}
#[derive(Clone)]
struct Leaving {
    output: Rect,
    desk: Option<Desk>,
    rect: RectF,
    scale: f64,
    preview: Option<Rc<dyn Texture>>,
    fade: Tween,
}
pub struct OverviewDeskBarNode {
    overview: NodeRef,
    bars: RefCell<Vec<Bar>>,
    motions: RefCell<Vec<BarMotion>>,
    backdrop: RefCell<Vec<NodeRef>>,
    content: RefCell<Vec<DeskContent>>,
    leaving: RefCell<Vec<Leaving>>,
    previews: RefCell<BTreeMap<Key, Rc<RefCell<Preview>>>>,
    budget: Cell<i32>,
    text: RefCell<Option<OverviewTextPainter>>,
    cache: OverviewChromeCache,
    theme: RefCell<Theme>,
}
impl OverviewDeskBarNode {
    pub fn create(overview: NodeRef) -> Node {
        Node::with_behavior(
            "overview-desk-bar",
            Rc::new(Self {
                overview,
                bars: Default::default(),
                motions: Default::default(),
                backdrop: Default::default(),
                content: Default::default(),
                leaving: Default::default(),
                previews: Default::default(),
                budget: Cell::new(0),
                text: Default::default(),
                cache: Default::default(),
                theme: Default::default(),
            }),
        )
    }
    pub fn set_text_painter(&self, p: Option<OverviewTextPainter>) {
        self.text.replace(p);
    }
    pub fn set_theme(&self, n: &NodeView, t: Theme) {
        self.theme.replace(t);
        n.notify_changed();
    }
    fn overview(&self) -> Option<Rc<OverviewNode>> {
        self.overview
            .with(|n| n.behavior::<OverviewNode>())
            .flatten()
    }
    pub fn set_bars(&self, n: &NodeView, bars: Vec<Bar>) {
        let Some(o) = self.overview() else { return };
        let now = o.clock_time();
        let mut motions = vec![BarMotion::default(); bars.len()];
        let old = self.bars.borrow();
        let old_motion = self.motions.borrow();
        let mut leaving = self.leaving.borrow_mut();
        for (index, b) in bars.iter().enumerate() {
            let Some((j, prior)) = old.iter().enumerate().find(|(_, v)| v.output == b.output)
            else {
                continue;
            };
            let was = &old_motion[j];
            let next = &mut motions[index];
            let leave = |p: &Placement, to: RectF| Leaving {
                output: prior.output,
                desk: None,
                rect: p.rect(to, now),
                scale: p.scale(now),
                preview: None,
                fade: Tween::new(
                    now,
                    p.opacity(now) as f64,
                    0.,
                    200.,
                    0.,
                    motion::ACCEL_20_DECEL_100,
                ),
            };
            for d in &b.desks {
                let p = if let Some(prev) = prior.desks.iter().find(|x| x.id == d.id) {
                    if d.dragged {
                        Default::default()
                    } else {
                        let mut p = was.desks.get(&d.id).cloned().unwrap_or_default();
                        p.move_to(prev.bounds, d.bounds, now);
                        p
                    }
                } else {
                    Placement::appearing(now)
                };
                next.desks.insert(d.id, p);
            }
            for d in prior
                .desks
                .iter()
                .filter(|d| !b.desks.iter().any(|v| v.id == d.id))
            {
                let mut l = leave(&was.desks.get(&d.id).cloned().unwrap_or_default(), d.bounds);
                l.desk = Some(d.clone());
                if let Some(p) = self.previews.borrow_mut().remove(&key(prior, d.id)) {
                    l.preview = p.borrow_mut().texture.take().map(Rc::from);
                }
                leaving.push(l);
            }
            if b.new_desk.is_empty() {
                if !prior.new_desk.is_empty() {
                    leaving.push(leave(&was.new_desk, prior.new_desk));
                }
            } else if prior.new_desk.is_empty() {
                next.new_desk = Placement::appearing(now);
            } else {
                next.new_desk = was.new_desk.clone();
                next.new_desk.move_to(prior.new_desk, b.new_desk, now);
            }
        }
        leaving.retain(|l| bars.iter().any(|b| b.output == l.output));
        if !bars.is_empty() {
            self.previews.borrow_mut().retain(|k, _| {
                bars.iter()
                    .any(|b| b.desks.iter().any(|d| *k == key(b, d.id)))
            });
        }
        drop(leaving);
        drop(old_motion);
        drop(old);
        self.bars.replace(bars);
        self.motions.replace(motions);
        n.notify_changed();
    }
    pub fn set_content(&self, n: &NodeView, backdrop: Vec<NodeRef>, desks: Vec<DeskContent>) {
        self.backdrop.replace(backdrop);
        self.content.replace(desks);
        self.invalidate_previews(n);
    }
    pub fn invalidate_previews(&self, n: &NodeView) {
        for p in self.previews.borrow().values() {
            p.borrow_mut().stale = true;
        }
        n.notify_changed();
    }
    pub fn close_button_rect(v: RectF) -> RectF {
        RectF::new(v.left() - 11., v.top() - 5., 20., 20.)
    }
    pub fn slide_offset(b: &Bar, progress: f64) -> f64 {
        -(1. - progress.clamp(0., 1.)) * (b.bounds.bottom() - b.output.top() as f64)
    }
    fn update_preview(&self, n: &NodeView, r: &mut dyn Renderer, b: &Bar, d: &Desk, time: f64) {
        if r.state().capturing {
            return;
        }
        let id = key(b, d.id);
        let entry = self
            .previews
            .borrow_mut()
            .entry(id)
            .or_insert_with(|| {
                Rc::new(RefCell::new(Preview {
                    drawn: -1.,
                    stale: true,
                    ..Default::default()
                }))
            })
            .clone();
        let mut prev = entry.borrow_mut();
        if prev
            .texture
            .as_ref()
            .is_some_and(|t| !r.can_reuse_texture(t.as_ref()))
        {
            prev.texture = None;
            prev.stale = true;
        }
        let bounds = d.bounds;
        let same = (prev.bounds.width() - bounds.width()).abs() < 1e-6
            && (prev.bounds.height() - bounds.height()).abs() < 1e-6;
        let live = d.active && time - prev.drawn >= 500.;
        if prev.texture.is_some()
            && !prev.stale
            && !live
            && same
            && prev.scale == r.state().raster_scale()
        {
            return;
        }
        if self.budget.get() <= 0 {
            drop(prev);
            n.notify_changed();
            return;
        }
        self.budget.set(self.budget.get() - 1);
        let output: RectF = b.output.into();
        let target = bounds.to_enclosing_rect();
        let mut texture = prev.texture.take();
        drop(prev);
        let backdrop = self.backdrop.borrow().clone();
        let windows = self
            .content
            .borrow()
            .iter()
            .find(|c| c.id == d.id)
            .map(|c| c.windows.clone())
            .unwrap_or_default();
        let ok = r.render_to_texture(&mut texture, target, target, &mut |r| {
            r.fill_rect(target, Color::default());
            let old = r.state().suppress_background_blur;
            r.state_mut().suppress_background_blur = true;
            for node in backdrop.iter().chain(&windows) {
                node.with(|n| {
                    let g: RectF = n.absolute_geometry().into();
                    if g.intersects(output) {
                        let dest = mapped(g, output, bounds);
                        if n.behavior::<WindowAnimation>().is_some() {
                            WindowAnimation::render_presented(
                                n,
                                r,
                                Presentation {
                                    bounds: dest,
                                    ..Default::default()
                                },
                            );
                        } else if n.behavior::<WallpaperNode>().is_some() {
                            WallpaperNode::render_mapped(n, r, dest);
                        }
                    }
                });
            }
            r.state_mut().suppress_background_blur = old;
        });
        let mut p = entry.borrow_mut();
        p.texture = if ok {
            labelled(texture, "overview preview")
        } else {
            None
        };
        p.bounds = bounds;
        p.scale = r.state().raster_scale();
        p.drawn = time;
        p.stale = false;
    }
    fn render_desk(
        &self,
        n: &NodeView,
        r: &mut dyn Renderer,
        d: &Desk,
        rect: RectF,
        scale: f64,
        preview: Option<&dyn Texture>,
        a: f32,
    ) {
        if a <= 0. {
            return;
        }
        let density = r.state().raster_scale();
        let body = snapped(scaled_from_top(rect, scale), density);
        let radius = 8. * scale;
        r.push_rounded_clip(RoundedShape {
            bounds: body,
            radius,
            ..Default::default()
        });
        if let Some(t) = preview {
            r.draw_texture_f(t, body, a);
        } else {
            r.fill_rect_f(body, faded(Color::default(), a));
        }
        if d.pressed {
            r.fill_rect_f(body, faded(Color::default(), 0.25 * a));
        }
        r.pop_rounded_clip();
        let highlighted = d.active || d.highlighted;
        let gap = if highlighted { 3. } else { 0. };
        let width = if highlighted { 2. } else { 1. };
        let opacity = if d.active {
            0.85
        } else if d.highlighted {
            0.55
        } else {
            0.22
        };
        r.draw_rounded_outline(
            RoundedShape {
                bounds: body.adjusted(-gap, -gap, gap, gap),
                radius: radius + gap,
                ..Default::default()
            },
            faded(WHITE, opacity * a),
            width * density,
        );
        let text = self.text.borrow().clone();
        if let Some((label, size)) =
            self.cache
                .label(r, text.as_ref(), &d.name, 13, WHITE, rect.width() as i32)
        {
            let mut v = RectF::new(0., 0., size.width, size.height);
            v.move_center(PointF::new(
                rect.center().x,
                rect.bottom() + 6. + 13. * 0.75,
            ));
            r.draw_texture_f(label.as_ref(), snapped(v, density), a);
        }
        if d.close_shown {
            let button = snapped(Self::close_button_rect(body), density);
            let theme = self.theme.borrow().clone();
            let glass = popup_glass(theme.dark_mode);
            let lens = GlassParams {
                blur_sigma: 14.,
                ..glass
            };
            r.draw_background_blur_items(
                button.to_enclosing_rect(),
                &[BackdropItem {
                    rect: button,
                    radius: button.height() / 2.,
                    opacity: a,
                    circular: true,
                    glass: Some(lens),
                    ..Default::default()
                }],
                viewport(n, r),
                &glass,
                0,
            );
            let state = if d.close_pressed {
                Button::Pressed
            } else if d.close_hovered {
                Button::Hovered
            } else {
                Button::Rest
            };
            if let Some((tex, pad)) =
                self.cache
                    .close(r, (button.width() * density).round() as i32, state, &theme)
            {
                let e = pad as f64 / density;
                r.draw_texture_f(tex.as_ref(), button.adjusted(-e, -e, e, e), a);
            }
        }
    }
    fn render_new(&self, r: &mut dyn Renderer, v: RectF, hi: bool, a: f32) {
        if a <= 0. {
            return;
        }
        let density = r.state().raster_scale();
        r.push_rounded_clip(RoundedShape {
            bounds: v,
            radius: 8.,
            ..Default::default()
        });
        let bounds = v.to_enclosing_rect();
        r.draw_background_blur(
            bounds,
            8,
            bounds,
            &GlassParams {
                opacity: a,
                ..Default::default()
            },
            &Path::default(),
            0,
        );
        r.pop_rounded_clip();
        rounded(r, v, 8., faded(WHITE, a * if hi { 0.3 } else { 0.16 }));
        let mut plus = RectF::new(0., 0., 14., 14.);
        plus.move_center(v.center());
        if let Some(t) = self.cache.plus(r, plus.size()) {
            r.draw_texture_f(t.as_ref(), snapped(plus, density), a);
        }
    }
    fn render_bar(
        &self,
        n: &NodeView,
        r: &mut dyn Renderer,
        b: &Bar,
        m: Option<&BarMotion>,
        p: f64,
        time: f64,
    ) {
        let density = r.state().raster_scale();
        let offset = snap(Self::slide_offset(b, p), density);
        let opacity = p.clamp(0., 1.) as f32;
        let mut moving = false;
        for l in self
            .leaving
            .borrow()
            .clone()
            .into_iter()
            .filter(|l| l.output == b.output)
        {
            moving = true;
            let rect = snapped(l.rect.translated(0., offset), density);
            let a = opacity * l.fade.value(time) as f32;
            if let Some(d) = l.desk {
                self.render_desk(n, r, &d, rect, l.scale, l.preview.as_deref(), a);
            } else {
                self.render_new(
                    r,
                    snapped(scaled_from_top(rect, l.scale), density),
                    false,
                    a,
                );
            }
        }
        let mut place = |p: Option<&Placement>, rest: RectF| {
            let at = rest.translated(0., offset);
            if let Some(p) = p {
                moving |= p.moving(time);
                snapped_from(p.rect(rest, time).translated(0., offset), at, density)
            } else {
                snapped(at, density)
            }
        };
        for d in b
            .desks
            .iter()
            .filter(|d| !d.dragged)
            .chain(b.desks.iter().filter(|d| d.dragged))
        {
            let p = m.and_then(|m| m.desks.get(&d.id));
            let v = place(p, d.bounds);
            self.update_preview(n, r, b, d, time);
            let record = self.previews.borrow().get(&key(b, d.id)).cloned();
            let borrow = record.as_ref().map(|p| p.borrow());
            self.render_desk(
                n,
                r,
                d,
                v,
                p.map_or(1., |p| p.scale(time)),
                borrow.as_ref().and_then(|p| p.texture.as_deref()),
                opacity * p.map_or(1., |p| p.opacity(time)),
            );
        }
        if !b.new_desk.is_empty() {
            let p = m.map(|m| &m.new_desk);
            let v = place(p, b.new_desk);
            self.render_new(
                r,
                snapped(scaled_from_top(v, p.map_or(1., |p| p.scale(time))), density),
                b.new_desk_highlighted,
                opacity * p.map_or(1., |p| p.opacity(time)),
            );
        }
        if moving {
            n.notify_changed();
        }
    }
}
impl NodeBehavior for OverviewDeskBarNode {
    fn render(&self, n: &NodeView, r: &mut dyn Renderer) {
        let Some(o) = self.overview().filter(|o| o.is_active() && n.is_visible()) else {
            return;
        };
        let time = frame_now(&o, r);
        let v = viewport(n, r);
        let p = o.progress(time);
        self.budget.set(1);
        self.leaving
            .borrow_mut()
            .retain(|l| !l.fade.is_finished(time));
        let motions = self.motions.borrow().clone();
        for (i, b) in self.bars.borrow().clone().iter().enumerate() {
            if b.output.intersects(v) {
                self.render_bar(n, r, b, motions.get(i), p, time);
            }
        }
        self.overview.with(|n| o.render_dragged(n, r));
    }
    fn content(&self) -> Content {
        if self.overview().is_some_and(|o| o.is_active()) {
            Content::Translucent
        } else {
            Content::None
        }
    }
    fn paints_subtree(&self) -> bool {
        self.overview().is_some_and(|o| o.is_active())
    }
    fn accepts_input(&self, _: PointF) -> bool {
        false
    }
    fn release_render_resources(&self, n: &NodeView) {
        self.previews.borrow_mut().clear();
        for l in self.leaving.borrow_mut().iter_mut() {
            l.preview = None;
        }
        self.cache.clear();
        for c in n.children() {
            c.with(NodeView::release_render_resources);
        }
    }
}
