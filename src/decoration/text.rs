// Copyright 2012, 2014 The Chromium Authors
// Use of this source code is governed by a BSD-style license in LICENSE.chromium.
// Cutefish decoration/text.cpp; Chromium revision 7acd40ddefff49c9d36144999aafdbb674dbd07a.
use super::{raster::Image, text_native::Fonts};
use crate::render::renderer::Color;
use lawn_toolkit::{base::geometry::Size, ui::bitmap::Format};
use std::cell::RefCell;
fn single_line(text: &str) -> Vec<u16> {
    let mut units = text.encode_utf16().take(4096).collect::<Vec<_>>();
    if units.last().is_some_and(|v| (0xd800..=0xdbff).contains(v)) {
        units.pop();
    }
    for c in &mut units {
        match *c {
            10 | 13 | 9 | 0x2028 | 0x2029 => *c = 32,
            0 => *c = 0xfffd,
            _ => (),
        }
    }
    units
}
#[derive(Default)]
struct Layout {
    glyphs: Vec<(usize, u32, f32, f32)>,
    advance: f32,
    left: i32,
    right: i32,
    top: i32,
    bottom: i32,
}
impl Layout {
    fn size(&self) -> Size {
        Size::new(self.right - self.left, self.bottom - self.top)
    }
}
struct Run {
    start: usize,
    end: usize,
    script: i32,
    font: Option<usize>,
}
fn shape(text: &[u16], pixels: i32, fonts: &mut Fonts) -> Layout {
    let mut l = Layout::default();
    if text.is_empty() || !fonts.set_size(pixels) {
        return l;
    }
    let breaks = fonts.breaks(text);
    for (start, end, rtl) in fonts.visual_runs(text) {
        let mut offset = start;
        let mut previous = 0;
        let mut runs: Vec<Run> = vec![];
        while offset < end {
            let next = breaks.partition_point(|x| *x <= offset);
            let stop = breaks.get(next).copied().unwrap_or(end).min(end);
            let script = char::decode_utf16(text[offset..stop].iter().copied())
                .filter_map(Result::ok)
                .map(|c| fonts.script(c))
                .find(|&s| s != 0 && s != 1)
                .unwrap_or(previous);
            let font = fonts.for_text(&text[offset..stop]);
            if let Some(r) = runs
                .last_mut()
                .filter(|r| r.font == font && (r.script == script || r.script == 0))
            {
                r.end = stop;
                r.script = script;
            } else {
                runs.push(Run {
                    start: offset,
                    end: stop,
                    script,
                    font,
                });
            }
            previous = script;
            offset = stop;
        }
        if rtl {
            runs.reverse();
        }
        for r in runs {
            let Some(font) = r.font else { continue };
            let Some(result) = fonts.shape(text, r.start, r.end, rtl, r.script, font) else {
                continue;
            };
            l.top = l.top.min(-(result.asc.ceil() as i32));
            l.bottom = l.bottom.max(-(result.desc.floor() as i32));
            for g in result.glyphs {
                let x = l.advance + g.x;
                let y = g.y;
                l.glyphs.push((font, g.id, x, y));
                l.left = l.left.min((x + g.bearing_x).floor() as i32);
                l.right = l.right.max((x + g.bearing_x + g.width).ceil() as i32);
                l.top = l.top.min((y - g.bearing_y).floor() as i32);
                l.bottom = l.bottom.max((y + g.height - g.bearing_y).ceil() as i32);
                l.advance += g.advance;
            }
            l.right = l.right.max(l.advance.ceil() as i32);
        }
    }
    l
}
pub struct TextRenderer {
    fonts: RefCell<Option<Fonts>>,
}
impl Default for TextRenderer {
    fn default() -> Self {
        Self::new()
    }
}
impl TextRenderer {
    pub fn new() -> Self {
        Self {
            fonts: RefCell::new(Fonts::new()),
        }
    }
    pub fn available(&self) -> bool {
        self.fonts.borrow().is_some()
    }
    pub fn text_size(&self, text: &str, pixels: i32) -> Size {
        self.fonts
            .borrow_mut()
            .as_mut()
            .map(|f| shape(&single_line(text), pixels, f).size())
            .unwrap_or_default()
    }
    pub fn render_text(&self, text: &str, pixels: i32, color: Color, density: f64) -> Image {
        let mut f = self.fonts.borrow_mut();
        let Some(f) = f.as_mut() else {
            return Image::new(Size::default());
        };
        let l = shape(&single_line(text), pixels, f);
        let d = if density.is_finite() {
            density.clamp(1., 4.)
        } else {
            1.
        };
        let size = Size::new(
            (l.size().width as f64 * d).ceil() as i32,
            (l.size().height as f64 * d).ceil() as i32,
        );
        // Bound allocator work for maliciously wide captions before native upload.
        // Source truncates at 4096 UTF-16 units; pixel budget exceeds all typical
        // caption regions and prevents huge, unpaintable temporary buffers.
        if i64::from(size.width) * i64::from(size.height) > 64 * 1024 * 1024 {
            return Image::new(Size::default());
        }
        let mut image = Image::new(size);
        for (font, id, x, y) in l.glyphs {
            let Some(m) = f.mask(font, id, d) else {
                continue;
            };
            let x =
                ((x - l.left as f32) as f64 * d + m.left as f64 * m.scale as f64).round() as i32;
            let y = ((y - l.top as f32) as f64 * d - m.top as f64 * m.scale as f64).round() as i32;
            let b = m.bitmap;
            let colored = b.format() == Format::Rgba8888Premultiplied;
            for row in 0..b.height() {
                let Some(data) = b.scan_line(row) else {
                    continue;
                };
                for col in 0..b.width() {
                    if colored {
                        let p = &data[col as usize * 4..][..4];
                        if p[3] != 0 {
                            let alpha = p[3] as f32;
                            image.blend(
                                x + col,
                                y + row,
                                Color {
                                    r: p[0] as f32 / alpha,
                                    g: p[1] as f32 / alpha,
                                    b: p[2] as f32 / alpha,
                                    a: color.a,
                                },
                                alpha / 255.,
                            );
                        }
                    } else {
                        image.blend(x + col, y + row, color, data[col as usize] as f32 / 255.);
                    }
                }
            }
        }
        image
    }
    pub fn elide_text(&self, text: &str, pixels: i32, max_width: i32) -> String {
        if max_width <= 0 || !(1..=128).contains(&pixels) {
            return String::new();
        }
        let mut fonts = self.fonts.borrow_mut();
        let Some(f) = fonts.as_mut() else {
            return String::new();
        };
        let line = single_line(text);
        if shape(&line, pixels, f).size().width <= max_width {
            return String::from_utf16_lossy(&line);
        }
        if shape(&[0x2026], pixels, f).size().width > max_width {
            return String::new();
        }
        let boundaries = f.breaks(&line);
        let base = f.direction(&line);
        let mut low = 0;
        let mut high = boundaries.len() as i32 - 2;
        let mut best = vec![0x2026];
        while low <= high {
            let guess = (low + high) / 2;
            let prefix = &line[..boundaries[guess as usize]];
            let mut candidate = prefix.to_vec();
            candidate.push(0x2026);
            if let Some(direction) = char::decode_utf16(prefix.iter().copied())
                .filter_map(Result::ok)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .map(|ch| f.char_direction(ch))
                .find(|d| [0, 1, 13].contains(d))
            {
                let rtl = direction != 0;
                if rtl != (base == 1) {
                    candidate.push(if rtl { 0x200f } else { 0x200e });
                }
            }
            if shape(&candidate, pixels, f).size().width <= max_width {
                best = candidate;
                low = guess + 1;
            } else {
                high = guess - 1;
            }
        }
        String::from_utf16_lossy(&best)
    }
}
