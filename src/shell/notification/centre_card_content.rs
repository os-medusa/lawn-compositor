// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! The text children of the source NotificationCentre row's NotificationCard.
//! Called by its existing embedded content owner, not a window or a presenter.
//! Layout and link geometry come from actual GPUI-backed Toolkit Labels.

use super::{
    notification::Notification, notification_card::styled_text_spans_limited,
    notification_centre::Row,
};
use crate::toolkit::compositor_colors::{CompositorColor, add_compositor_colors};
use gpui::{App, Div, Font, FontWeight, ParentElement, Styled, TextRun, Window, div, px};
use lawn_toolkit::{
    base::i18n::trn,
    ui::{
        color_mixer::ColorRecipe,
        color_provider::ColorProvider,
        geometry::{Color, PointF, RectF},
        label::{Elide, Label, Span},
        theme::Theme,
    },
};

struct ContentColors;
impl gpui::Global for ContentColors {}

/// Initialize this native GPUI App once; the Toolkit caches its real providers
/// per app and invalidates them on theme changes.
pub fn init_content(cx: &mut App) {
    lawn_toolkit::ui::init(cx);
    if !cx.has_global::<ContentColors>() {
        ColorProvider::add_mixer(Box::new(add_compositor_colors), cx);
        cx.set_global(ContentColors);
    }
}

// notification_card.h. Centre rows clear the source actions and progress.
const PAD_H: f64 = 14.;
const PAD_V: f64 = 12.;
const ICON: f64 = 38.;
const ICON_GAP: f64 = 11.;
const THUMB: f64 = 40.;
const BODY_LINES: usize = 4;
const DETAIL_LINES: usize = 1000;
// Source limits apply to the painted rows, not to input size. The optional
// native presenter must also bound app-supplied text and styling work before
// handing it to the shaper. Keep the original notification/history intact.
const LABEL_BYTES: usize = 4 * 1024;
const BODY_BYTES: usize = 64 * 1024;
const BODY_SPANS: usize = 2048;
const BODY_SPAN_BYTES: usize = 128 * 1024;
const LINK_BYTES: usize = 4 * 1024;
const TRUNCATED: &str = "…";

/// Obtain a bounded UTF-8 prefix without scanning or cloning the full input.
fn bounded_prefix(text: &str, bytes: usize) -> (&str, bool) {
    let end = text.floor_char_boundary(bytes.min(text.len()));
    (&text[..end], end < text.len())
}

fn label_preview(text: &str) -> String {
    let (prefix, truncated) = bounded_prefix(text, LABEL_BYTES);
    if truncated {
        let (prefix, _) = bounded_prefix(prefix, LABEL_BYTES - TRUNCATED.len());
        let mut result = prefix.to_owned();
        result.push_str(TRUNCATED);
        result
    } else {
        prefix.to_owned()
    }
}

/// In addition to the parser's checked span/payload budget, cut explicit
/// paragraphs before native measurement: pinned GPUI's raw shape_text only
/// clamps soft wrap boundaries. Never leave a truncated URI active.
fn body_preview(markup: &str, input_truncated: bool, color: Color, lines: usize) -> Vec<Span> {
    let (mut spans, exhausted) = styled_text_spans_limited(
        markup,
        color,
        BODY_SPANS - 1, // reserve one inert ellipsis span
        BODY_SPAN_BYTES - TRUNCATED.len(),
        LINK_BYTES,
    );
    let mut remaining_breaks = lines.saturating_sub(1);
    let mut cut = None;
    for (i, span) in spans.iter_mut().enumerate() {
        for (offset, _) in span.text.match_indices('\n') {
            if remaining_breaks == 0 {
                cut = Some((i, offset));
                break;
            }
            remaining_breaks -= 1;
        }
        if cut.is_some() {
            break;
        }
    }
    if let Some((i, offset)) = cut {
        spans[i].text.truncate(offset);
        spans.truncate(i + usize::from(offset > 0));
    }
    if input_truncated || exhausted || cut.is_some() {
        spans.push(Span {
            text: TRUNCATED.to_owned(),
            ..Default::default()
        });
    }
    spans
}

struct BodySource {
    markup: String,
    truncated: bool,
    generation: u64,
    lines: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CardLayout {
    pub title: Option<RectF>,
    pub time: Option<RectF>,
    pub app_name: Option<RectF>,
    pub body: Option<RectF>,
    pub more: Option<RectF>,
    pub icon: RectF,
    pub thumbnail: Option<RectF>,
    /// Before the Centre adds its peek-stack height.
    pub height: f64,
}

/// Persistent Label owners retain the actual prepaint data for link hit tests.
/// No private client data leaves the composited shell.
pub struct CentreCardText {
    title: Label,
    time: Label,
    app_name: Label,
    body: Label,
    more: Label,
    body_source: Option<BodySource>,
    layout: CardLayout,
}

impl Default for CentreCardText {
    fn default() -> Self {
        let mut title = Label::default();
        title.set_weight(600);
        let mut time = Label::default();
        time.set_elide(Elide::None);
        let mut app_name = Label::default();
        app_name.set_weight(500);
        let mut body = Label::default();
        body.set_wrap(true);
        let mut more = Label::default();
        more.set_weight(500);
        for label in [&mut app_name, &mut time, &mut more] {
            label.set_color(Some(ColorRecipe::reference(
                CompositorColor::NotificationSecondaryText,
            )));
        }
        Self {
            title,
            time,
            app_name,
            body,
            more,
            body_source: None,
            layout: CardLayout::default(),
        }
    }
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> RectF {
    RectF {
        x,
        y,
        width,
        height,
    }
}

// Source Label::baselineOffset measures the unwrapped title/time line before
// either child paints. The pinned Toolkit only exposes its shaped baseline
// *after* prepaint. Query the same GPUI shaper for these two plain, non-wrapping
// labels; do not read a stale prepaint after a theme/scale/text change.
fn baseline(label: &Label, weight: FontWeight, window: &Window, cx: &App) -> f64 {
    let theme = Theme::current(cx);
    let mut font = Font::default();
    if !theme.font_family.is_empty() {
        font.family = theme.font_family.clone().into();
    }
    font.weight = weight;
    let text = label.text().split('\n').next().unwrap_or_default();
    let run = TextRun {
        len: text.len(),
        font,
        ..Default::default()
    };
    let line = window.text_system().shape_line(
        text.to_owned().into(),
        px(label.pixel_size(theme) as f32),
        &[run],
        None,
    );
    let height = (label.ascent(window, cx) + label.descent(window, cx)).ceil();
    let a = f64::from(f32::from(line.ascent));
    let d = f64::from(f32::from(line.descent));
    (height - a - d) / 2. + a
}

impl CentreCardText {
    /// The source model determines the timestamp, expanded/collapsed line
    /// limit and translated stack count. An image error is reported by the
    /// real thumbnail owner; no file probing or image substitute is done here.
    pub fn element_for_row(
        &mut self,
        row: &Row,
        card_width: f64,
        thumbnail_failed: bool,
        window: &Window,
        cx: &App,
    ) -> Div {
        let more = if row.is_stacked() {
            trn(
                "{n} more notification",
                "{n} more notifications",
                row.stack_count.get() as u64,
            )
        } else {
            String::new()
        };
        let element = row.with_card_content(|notification, time| {
            self.element(
                notification,
                time,
                &more,
                row.detailed.get(),
                card_width,
                thumbnail_failed,
                window,
                cx,
            )
        });
        // Drop the row's data borrows before publishing the measured height.
        // set_implicit_height coalesces a deferred Centre layout only on change.
        row.set_implicit_height(self.layout.height);
        element
    }

    pub fn layout(&self) -> CardLayout {
        self.layout
    }

    /// Card-local logical coordinates; coordinates on the icon, timestamp
    /// or ellipsis are not actions and do not produce a URL.
    pub fn link_at(&self, p: PointF) -> Option<&str> {
        let r = self.layout.body.filter(|r| r.contains(p))?;
        self.body.link_at(PointF {
            x: p.x - r.x,
            y: p.y - r.y,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn element(
        &mut self,
        n: &Notification,
        time: &str,
        more: &str,
        detailed: bool,
        width: f64,
        thumbnail_failed: bool,
        window: &Window,
        cx: &App,
    ) -> Div {
        let theme = Theme::current(cx);
        let generation = Theme::generation(cx);
        let title = if n.summary.is_empty() {
            &n.app_name
        } else {
            &n.summary
        };
        let subtitle = n.app_icon.is_empty()
            && !n.summary.is_empty()
            && !n.app_name.is_empty()
            && bounded_prefix(&n.app_name, LABEL_BYTES) != bounded_prefix(&n.summary, LABEL_BYTES);
        self.title.set_text(label_preview(title));
        self.app_name.set_text(label_preview(&n.app_name));
        self.time.set_text(time);
        self.more.set_text(more);
        let small = theme.font_point_size * 0.85 * 4. / 3.;
        for label in [&mut self.app_name, &mut self.time, &mut self.more] {
            label.set_font_size(small);
        }
        let body_lines = if detailed { DETAIL_LINES } else { BODY_LINES };
        self.body.set_maximum_line_count(body_lines);
        let (markup, truncated) = bounded_prefix(&n.body, BODY_BYTES);
        if !self.body_source.as_ref().is_some_and(|source| {
            source.markup == markup
                && source.truncated == truncated
                && source.generation == generation
                && source.lines == body_lines
        }) {
            let spans = body_preview(markup, truncated, theme.highlight, body_lines);
            if let [s] = spans.as_slice()
                && s.weight == 0
                && s.color.is_none()
                && !s.italic
                && !s.underline
            {
                self.body.set_text(&s.text);
            } else {
                self.body.set_spans(spans);
            }
            self.body_source = Some(BodySource {
                markup: markup.to_owned(),
                truncated,
                generation,
                lines: body_lines,
            });
        }

        let tx = PAD_H + ICON + ICON_GAP;
        let text_w = (width - PAD_H - tx).max(0.);
        let thumbnail = !n.image.is_empty() && !thumbnail_failed;
        let thumb_x = width - PAD_H - THUMB;
        let body_w = ((if thumbnail {
            thumb_x - 10.
        } else {
            width - PAD_H
        }) - tx)
            .max(0.);
        let mut y = PAD_V;
        let mut first = true;
        let mut place = |h: f64, gap: f64| {
            if !first {
                y += gap;
            }
            first = false;
            let at = y;
            y += h;
            at
        };

        let mut g = CardLayout::default();
        if !title.is_empty() {
            let h = self.title.size_hint(window, cx).height;
            let ty = place(h, 0.);
            let trailing = if time.is_empty() {
                width - PAD_H
            } else {
                let when = self.time.size_hint(window, cx);
                let right = width - PAD_H - when.width;
                g.time = Some(rect(
                    right,
                    ty + baseline(&self.title, FontWeight::SEMIBOLD, window, cx)
                        - baseline(&self.time, FontWeight::NORMAL, window, cx),
                    when.width,
                    when.height,
                ));
                right - 8.
            };
            g.title = Some(rect(tx, ty, (trailing - tx).max(0.), h));
        }
        if subtitle {
            let h = self.app_name.size_hint(window, cx).height;
            g.app_name = Some(rect(tx, place(h, 1.), body_w, h));
        }
        if !n.body.is_empty() {
            // The preview is already bounded before shaping. Keep the
            // measured and painted/hit-tested height capped to actual Label
            // line pitch, including a mixture of wraps and hard breaks.
            // This Label has no fixed line height or baseline padding.
            let line_height = (self.body.ascent(window, cx) + self.body.descent(window, cx)).ceil();
            let h = self
                .body
                .height_for_width(body_w, window, cx)
                .min(line_height * body_lines as f64);
            g.body = Some(rect(tx, place(h, 2.), body_w, h));
        }
        if !more.is_empty() {
            let h = self.more.size_hint(window, cx).height;
            g.more = Some(rect(tx, place(h, 5.), text_w, h));
        }
        let thumb_y = g.title.map_or(PAD_V, |t| t.y + t.height + 4.);
        g.thumbnail = thumbnail.then(|| rect(thumb_x, thumb_y, THUMB, THUMB));
        let bottom = y.max(g.thumbnail.map_or(0., |t| t.y + t.height));
        let block_h = bottom - PAD_V;
        let icon_y = PAD_V
            + if block_h <= 56. {
                ((block_h - ICON) / 2.).max(0.)
            } else {
                2.
            };
        g.icon = rect(PAD_H, icon_y, ICON, ICON);
        g.height = bottom.max(PAD_V + ICON) + PAD_V;

        let mut element = div().relative().w(px(width as f32)).h(px(g.height as f32));
        for (label, bounds) in [
            (&self.title, g.title),
            (&self.time, g.time),
            (&self.app_name, g.app_name),
            (&self.body, g.body),
            (&self.more, g.more),
        ] {
            if let Some(r) = bounds {
                let mut child = label
                    .element(window, cx)
                    .absolute()
                    .left(px(r.x as f32))
                    .top(px(r.y as f32))
                    .w(px(r.width as f32))
                    .h(px(r.height as f32));
                if std::ptr::eq(label, &self.body) {
                    child = child.overflow_hidden();
                }
                element = element.child(child);
            }
        }
        self.layout = g;
        element
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn preview(markup: &str, lines: usize) -> Vec<Span> {
        let (prefix, truncated) = bounded_prefix(markup, BODY_BYTES);
        body_preview(prefix, truncated, Color::rgb(0x336699), lines)
    }

    fn plain(spans: &[Span]) -> String {
        spans.iter().map(|s| s.text.as_str()).collect()
    }

    fn assert_budget(spans: &[Span]) {
        assert!(spans.len() <= BODY_SPANS);
        assert!(
            spans
                .iter()
                .map(|s| s.text.len() + s.link.len())
                .sum::<usize>()
                <= BODY_SPAN_BYTES
        );
        assert!(spans.iter().all(|s| s.link.len() <= LINK_BYTES));
    }

    #[test]
    fn visual_notification_budget_preserves_utf8_and_normal_markup() {
        let long_title = "a".repeat(LABEL_BYTES - 4) + "é🐟" + &"b".repeat(4096);
        let shown = label_preview(&long_title);
        assert!(shown.len() <= LABEL_BYTES);
        assert!(shown.ends_with("…"));
        assert!(long_title.starts_with(shown.strip_suffix("…").unwrap()));

        let original = "<b>a</b><br><a href='docs'>é</a>&amp;";
        let normal = preview(original, BODY_LINES);
        let unbounded =
            super::super::notification_card::styled_text_spans(original, Color::rgb(0x336699));
        assert_eq!(plain(&normal), "a\né&");
        assert_eq!(normal.len(), unbounded.len());
        for (actual, source) in normal.iter().zip(unbounded.iter()) {
            assert_eq!(actual.text, source.text);
            assert_eq!(actual.link, source.link);
            assert_eq!(actual.weight, source.weight);
            assert_eq!(actual.italic, source.italic);
            assert_eq!(actual.underline, source.underline);
            assert_eq!(actual.color.is_some(), source.color.is_some());
        }

        // An incomplete tag or UTF-8 scalar at the raw markup boundary
        // must not invent a clickable destination or a partial character.
        let input = "a".repeat(BODY_BYTES - 1) + "🐟";
        let shown = preview(&input, DETAIL_LINES);
        assert!(plain(&shown).ends_with("…"));
        assert!(shown.iter().all(|s| s.link.is_empty()));
        assert_budget(&shown);
        let cut_link = "a".repeat(BODY_BYTES - 3) + "<a href='wrong'>";
        let shown = preview(&cut_link, DETAIL_LINES);
        assert!(plain(&shown).ends_with("…"));
        assert!(shown.iter().all(|s| s.link.is_empty()));
        assert_budget(&shown);
    }

    #[test]
    fn visual_notification_budget_bounds_hard_breaks_and_link_amplification() {
        let markup = "<a href='docs'>".to_owned() + &"row<br>".repeat(20_000) + "</a>";
        for lines in [BODY_LINES, DETAIL_LINES] {
            let shown = preview(&markup, lines);
            let text = plain(&shown);
            assert_eq!(text.lines().count(), lines);
            assert_eq!(shown.last().unwrap().text, "…");
            assert!(shown.last().unwrap().link.is_empty());
            assert_eq!(shown.first().unwrap().link, "docs");
            assert_budget(&shown);
        }

        // The same large link is duplicated by each differently styled
        // span. A raw byte limit alone would permit amplified memory use.
        let url = "x".repeat(LINK_BYTES);
        let markup = format!("<a href='{url}'>{}</a>", "<b>x</b>y".repeat(1024));
        let shown = preview(&markup, DETAIL_LINES);
        assert_budget(&shown);
        assert!(!shown.first().unwrap().link.is_empty());
        assert_eq!(shown.last().unwrap().text, "…");
        assert!(shown.last().unwrap().link.is_empty());
        assert!(shown.len() < BODY_SPANS);

        let too_long = format!("<a href='{}'>text</a>", "x".repeat(LINK_BYTES + 1));
        let shown = preview(&too_long, BODY_LINES);
        assert_eq!(plain(&shown), "text");
        assert!(shown.iter().all(|s| s.link.is_empty()));
        assert_budget(&shown);

        // A short tag sequence can also exhaust the span-count budget even
        // without long links. Keep the explicit unlinked truncation marker.
        let shown = preview(&"<b>x</b>y".repeat(BODY_SPANS), DETAIL_LINES);
        assert_eq!(shown.len(), BODY_SPANS);
        assert_eq!(shown.last().unwrap().text, "…");
        assert!(shown.last().unwrap().link.is_empty());
        assert_budget(&shown);
    }
}
