// SPDX-License-Identifier: BSD-3-Clause
//! KDE-compatible vector cursor frames. Rasterize at the selected nominal
//! pixel size; the SVG canvas itself need not equal the nominal cursor size.
use super::theme::{Frame, LoadedCursor, read_cursor_file_limit};
use lawn_toolkit::{
    base::{geometry::Point, json::Value},
    ui::bitmap::{Bitmap, Format},
};
use resvg::{tiny_skia, usvg};
use std::{cell::RefCell, path::Path, rc::Rc};

const MAX_METADATA: u64 = 64 * 1024;
const MAX_SVG: u64 = 512 * 1024;
const MAX_TOTAL_SVG: u64 = 8 * 1024 * 1024;
const MAX_FRAMES: usize = 128;
const MAX_SIDE: f64 = 256.;
const MAX_PIXELS: u64 = 16 * 1024 * 1024;

type Raster = (Bitmap<'static>, Point);

pub(super) struct ScalableFrame {
    tree: usvg::Tree,
    nominal: f64,
    hotspot: (f64, f64),
    // Retain only a single additional exact-size raster for the hardware
    // cursor. The software frame cache already owns the original raster.
    exact: RefCell<Option<(u64, Raster)>>,
}
impl ScalableFrame {
    fn raster(&self, pixels: f64) -> Option<Raster> {
        let factor = pixels / self.nominal;
        let size = self.tree.size();
        let (width, height) = (
            (f64::from(size.width()) * factor).round(),
            (f64::from(size.height()) * factor).round(),
        );
        let (hx, hy) = (
            (self.hotspot.0 * factor).floor(),
            (self.hotspot.1 * factor).floor(),
        );
        if !factor.is_finite()
            || factor <= 0.
            || !(1. ..=MAX_SIDE).contains(&width)
            || !(1. ..=MAX_SIDE).contains(&height)
            || !(0. ..width).contains(&hx)
            || !(0. ..height).contains(&hy)
        {
            return None;
        }
        let mut pixmap = tiny_skia::Pixmap::new(width as u32, height as u32)?;
        resvg::render(
            &self.tree,
            tiny_skia::Transform::from_scale(factor as f32, factor as f32),
            &mut pixmap.as_mut(),
        );
        let image = Bitmap::copy_of(
            pixmap.data(),
            width as i32,
            height as i32,
            width as usize * 4,
            Format::Rgba8888Premultiplied,
        )
        .converted(Format::Argb32Premultiplied);
        (!image.is_null()).then_some((image, Point::new(hx as i32, hy as i32)))
    }

    pub(super) fn exact(&self, pixels: f64) -> Option<Raster> {
        let key = pixels.to_bits();
        if let Some((known, raster)) = &*self.exact.borrow()
            && *known == key
        {
            return Some(raster.clone());
        }
        let raster = self.raster(pixels)?;
        self.exact.replace(Some((key, raster.clone())));
        Some(raster)
    }
}

pub(super) fn load(directory: &Path, pixels: i32) -> Option<LoadedCursor> {
    if !(1..=256).contains(&pixels) {
        return None;
    }
    let meta = read_cursor_file_limit(&directory.join("metadata.json"), MAX_METADATA)?;
    let parsed = Value::parse(std::str::from_utf8(&meta).ok()?)?;
    let entries = parsed.to_array();
    if entries.is_empty() || entries.len() > MAX_FRAMES {
        return None;
    }
    let mut options = usvg::Options::default();
    // Themes are data, not a channel for fetching resources or using
    // unbounded embedded raster decoders. Pure vector references within
    // the SVG remain supported.
    options.image_href_resolver.resolve_string = Box::new(|_, _| None);
    options.image_href_resolver.resolve_data = Box::new(|_, _, _| None);
    let mut frames = Vec::new();
    let mut total_bytes = 0u64;
    let mut total_pixels = 0u64;
    for entry in entries {
        let filename = entry["filename"].as_str("");
        if filename.is_empty()
            || filename.contains(['/', '\\', '\0'])
            || !filename.ends_with(".svg")
        {
            return None;
        }
        let nominal = entry["nominal_size"].to_double(f64::NAN);
        let (hx, hy) = (
            entry["hotspot_x"].to_double(f64::NAN),
            entry["hotspot_y"].to_double(f64::NAN),
        );
        if !nominal.is_finite()
            || nominal <= 0.
            || !hx.is_finite()
            || !hy.is_finite()
            || hx < 0.
            || hy < 0.
        {
            return None;
        }
        let delay = entry["delay"].to_double(if entries.len() == 1 { 0. } else { f64::NAN });
        if !delay.is_finite()
            || delay < 0.
            || delay > 60_000.
            || delay.fract() != 0.
            || (entries.len() > 1 && delay == 0.)
        {
            return None;
        }
        let bytes = read_cursor_file_limit(&directory.join(filename), MAX_SVG)?;
        total_bytes += bytes.len() as u64;
        if total_bytes > MAX_TOTAL_SVG {
            return None;
        }
        let text = std::str::from_utf8(&bytes).ok()?;
        // Not SVGZ and no XML entity expansion.
        if text.contains("<!DOCTYPE") || text.contains("<!ENTITY") {
            return None;
        }
        let tree = usvg::Tree::from_str(text, &options).ok()?;
        let canvas = tree.size();
        if f64::from(canvas.width()) > 4096.
            || f64::from(canvas.height()) > 4096.
            || hx >= f64::from(canvas.width())
            || hy >= f64::from(canvas.height())
        {
            return None;
        }
        let source = Rc::new(ScalableFrame {
            tree,
            nominal,
            hotspot: (hx, hy),
            exact: RefCell::new(None),
        });
        let (image, hotspot) = source.raster(f64::from(pixels))?;
        total_pixels += image.width() as u64 * image.height() as u64;
        if total_pixels > MAX_PIXELS {
            return None;
        }
        frames.push(Frame {
            image,
            hotspot,
            delay_ms: delay as i32,
            scalable: Some(source),
        });
    }
    Some(LoadedCursor {
        frames,
        nominal: Some(pixels),
        provider: None,
    })
}
