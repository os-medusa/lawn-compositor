// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
use crate::input::cursor_shape::CursorShape;
use lawn_toolkit::{
    base::{byte_stream::ByteReader, geometry::Point, paths, settings::Settings},
    ui::{
        bitmap::{Bitmap, Format},
        bitmap_painter::BitmapPainter,
        geometry::{Color, PointF},
        path::LineJoin,
    },
};
use std::{
    cell::RefCell,
    collections::BTreeSet,
    fs::OpenOptions,
    io::Read,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    rc::Rc,
};

const IMAGE_TYPE: u32 = 0xfffd0002;
const MAX_FILE: u64 = 64 * 1024 * 1024;
#[derive(Clone)]
pub struct Frame {
    pub image: Bitmap<'static>,
    pub hotspot: Point,
    pub delay_ms: i32,
    pub(super) scalable: Option<Rc<super::scalable::ScalableFrame>>,
}
impl Frame {
    pub(super) fn exact_vector(&self, pixels: f64) -> Option<(Bitmap<'static>, Point)> {
        self.scalable.as_ref()?.exact(pixels)
    }
}
#[derive(Default)]
pub struct LoadedCursor {
    pub frames: Vec<Frame>,
    pub nominal: Option<i32>,
    /// None for the built-in fallback arrow.
    pub provider: Option<String>,
}
pub fn resource_name(shape: CursorShape) -> &'static str {
    const NAMES: [&str; 35] = [
        "",
        "default",
        "context-menu",
        "help",
        "pointer",
        "progress",
        "wait",
        "cell",
        "crosshair",
        "text",
        "vertical-text",
        "alias",
        "copy",
        "move",
        "no-drop",
        "not-allowed",
        "grab",
        "grabbing",
        "e-resize",
        "n-resize",
        "ne-resize",
        "nw-resize",
        "s-resize",
        "se-resize",
        "sw-resize",
        "w-resize",
        "ew-resize",
        "ns-resize",
        "nesw-resize",
        "nwse-resize",
        "col-resize",
        "row-resize",
        "all-scroll",
        "zoom-in",
        "zoom-out",
    ];
    NAMES.get(shape as usize).copied().unwrap_or("default")
}
/// Preserve source's bounded, selected-size-only validation. The generic
/// xcursor parser reads every chunk and can allocate from unbounded dimensions
/// before detecting truncation; it also rejects permitted extended headers.
pub fn read_xcursor(bytes: &[u8], size: i32) -> LoadedCursor {
    let mut reader = ByteReader::new(bytes);
    let magic = reader.read::<u32>();
    let header = reader.read::<u32>();
    reader.read::<u32>();
    let count = reader.read::<u32>();
    if !reader.ok()
        || magic != 0x72756358
        || header < 16
        || count > 4096
        || u64::from(header) + u64::from(count) * 12 > bytes.len() as u64
    {
        return LoadedCursor::default();
    }
    reader.seek(header as usize);
    let mut entries = Vec::new();
    let mut best = 0;
    let mut best_distance = i64::MAX;
    for _ in 0..count {
        let ty = reader.read::<u32>();
        let nominal = reader.read::<u32>();
        let offset = reader.read::<u32>();
        if ty != IMAGE_TYPE {
            continue;
        }
        entries.push((nominal, offset));
        let distance = (i64::from(nominal) - i64::from(size)).abs();
        if distance < best_distance || (distance == best_distance && nominal > best) {
            best_distance = distance;
            best = nominal;
        }
    }
    let mut frames = Vec::new();
    let mut total_pixels = 0u64;
    for (nominal, offset) in entries {
        if nominal != best {
            continue;
        }
        if u64::from(offset) + 36 > bytes.len() as u64 {
            return LoadedCursor::default();
        }
        reader.seek(offset as usize);
        let chunk = reader.read::<u32>();
        let ty = reader.read::<u32>();
        let nominal = reader.read::<u32>();
        reader.read::<u32>();
        let width = reader.read::<u32>();
        let height = reader.read::<u32>();
        let xhot = reader.read::<u32>();
        let yhot = reader.read::<u32>();
        let delay = reader.read::<u32>();
        // Check bounded dimensions before adding/multiplying malformed input.
        if chunk < 36
            || ty != IMAGE_TYPE
            || nominal != best
            || width == 0
            || height == 0
            || width > 256
            || height > 256
            || xhot >= width
            || yhot >= height
        {
            return LoadedCursor::default();
        }
        total_pixels += u64::from(width) * u64::from(height);
        let size = u64::from(width) * u64::from(height) * 4;
        let start = u64::from(offset) + u64::from(chunk);
        if total_pixels > 16 * 1024 * 1024 || start + size > bytes.len() as u64 {
            return LoadedCursor::default();
        }
        reader.seek(start as usize);
        let mut image = Bitmap::new(width as i32, height as i32, Format::Argb32Premultiplied);
        if image.is_null() {
            return LoadedCursor::default();
        }
        // File words are LE ARGB8888; Toolkit stores B,G,R,A bytes.
        let pixels = reader.read_bytes(size as usize);
        if !reader.ok() {
            return LoadedCursor::default();
        }
        for y in 0..height as i32 {
            let row = width as usize * 4;
            let offset = y as usize * row;
            image.scan_line_mut(y).unwrap()[..row].copy_from_slice(&pixels[offset..offset + row]);
        }
        frames.push(Frame {
            image,
            hotspot: Point::new(xhot as i32, yhot as i32),
            delay_ms: delay.clamp(1, 60000) as i32,
            scalable: None,
        });
    }
    LoadedCursor {
        nominal: (!frames.is_empty()).then_some(best as i32),
        frames,
        provider: None,
    }
}
pub fn valid_theme_name(theme: &str) -> bool {
    !theme.is_empty()
        && theme.encode_utf16().count() <= 255
        && theme != "."
        && theme != ".."
        && !theme.contains(['/', '\\', '\0'])
}
thread_local! {static TEST_PATHS:RefCell<Vec<PathBuf>>=const{RefCell::new(Vec::new())};}
pub fn set_theme_paths_for_testing(paths: Vec<PathBuf>) {
    TEST_PATHS.with(|current| current.replace(paths));
}
pub fn theme_paths() -> Vec<PathBuf> {
    let mut paths = TEST_PATHS.with(|paths| paths.borrow().clone());
    if paths.is_empty() {
        paths.push(paths::home().join(".icons"));
        paths.push(paths::data_home().join("icons"));
        paths.extend(
            paths::data_directories()
                .into_iter()
                .map(|p| p.join("icons")),
        );
        paths.push("/usr/share/pixmaps".into());
    }
    for path in &mut paths {
        if let Ok(suffix) = path.strip_prefix("~/") {
            *path = paths::home().join(suffix);
        }
    }
    let mut seen = BTreeSet::new();
    paths.retain(|path| seen.insert(path.clone()));
    paths
}
fn read_cursor_file(path: &Path) -> Option<Vec<u8>> {
    read_cursor_file_limit(path, MAX_FILE)
}
pub(super) fn read_cursor_file_limit(path: &Path, maximum: u64) -> Option<Vec<u8>> {
    // A raced replacement cannot turn a read into a FIFO block or exceed the
    // source's cap. Symlinks to normal theme files remain allowed.
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > maximum {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(maximum + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= maximum).then_some(bytes)
}
fn collect_themes(
    paths: &[PathBuf],
    name: &str,
    seen: &mut BTreeSet<String>,
    themes: &mut Vec<String>,
) {
    if !valid_theme_name(name) || seen.len() >= 64 || !seen.insert(name.into()) {
        return;
    }
    themes.push(name.into());
    for path in paths {
        let index = Settings::new(path.join(name).join("index.theme"));
        for parent in index.string_list_value("Icon Theme/Inherits", &[]) {
            collect_themes(paths, parent.trim(), seen, themes);
        }
    }
}
fn aliases(name: &str) -> &'static [&'static str] {
    match name {
        "default" => &["left_ptr", "arrow"],
        "pointer" => &["hand2", "hand1"],
        "text" => &["xterm"],
        "wait" => &["watch"],
        "progress" => &["left_ptr_watch"],
        "move" => &["fleur"],
        "ew-resize" => &["sb_h_double_arrow", "size_hor"],
        "ns-resize" => &["sb_v_double_arrow", "size_ver"],
        "nesw-resize" => &["fd_double_arrow", "size_bdiag"],
        "nwse-resize" => &["bd_double_arrow", "size_fdiag"],
        "not-allowed" => &["crossed_circle"],
        "help" => &["question_arrow"],
        "n-resize" => &["top_side"],
        "s-resize" => &["bottom_side"],
        "e-resize" => &["right_side"],
        "w-resize" => &["left_side"],
        "ne-resize" => &["top_right_corner"],
        "nw-resize" => &["top_left_corner"],
        "se-resize" => &["bottom_right_corner"],
        "sw-resize" => &["bottom_left_corner"],
        "grab" => &["openhand"],
        "grabbing" => &["closedhand"],
        _ => &[],
    }
}
pub fn load(shape: CursorShape, size: i32, theme: &str) -> LoadedCursor {
    load_in_paths(shape, size, theme, &theme_paths())
}
pub fn load_in_paths(
    shape: CursorShape,
    size: i32,
    theme: &str,
    paths: &[PathBuf],
) -> LoadedCursor {
    if shape == CursorShape::Hidden {
        return LoadedCursor::default();
    }
    let mut themes = Vec::new();
    let mut seen = BTreeSet::new();
    for name in [theme, "default", "Adwaita"] {
        collect_themes(paths, name, &mut seen, &mut themes);
    }
    let name = resource_name(shape);
    let mut names = vec![name];
    names.extend_from_slice(aliases(name));
    let find = |candidates: &[&str]| -> Option<LoadedCursor> {
        for theme in &themes {
            for name in candidates {
                for path in paths {
                    // Prefer the scalable shape in the same theme/path;
                    // aliases, inheritance and legacy files remain valid.
                    if let Some(mut loaded) = super::scalable::load(
                        &path.join(theme).join("cursors_scalable").join(name),
                        size,
                    ) {
                        loaded.provider = Some(theme.clone());
                        return Some(loaded);
                    }
                    if let Some(bytes) =
                        read_cursor_file(&path.join(theme).join("cursors").join(name))
                    {
                        let mut loaded = read_xcursor(&bytes, size);
                        if !loaded.frames.is_empty() {
                            loaded.provider = Some(theme.clone());
                            return Some(loaded);
                        }
                    }
                }
            }
        }
        None
    };
    if let Some(loaded) = find(&names).or_else(|| find(&["default", "left_ptr"])) {
        return loaded;
    }
    let pixels = size.clamp(16, 256);
    let mut image = Bitmap::new(pixels, pixels, Format::Argb32Premultiplied);
    {
        let mut painter = BitmapPainter::new(&mut image);
        painter.set_antialiasing(false);
        let scale = pixels as f64 / 24.;
        painter.scale(scale, scale);
        let points = [
            (1., 1.),
            (1., 20.),
            (6., 15.),
            (10., 23.),
            (13., 21.),
            (9., 14.),
            (17., 14.),
        ]
        .map(|(x, y)| PointF { x, y });
        painter.draw_polygon(
            &points,
            Some(Color::rgb(0)),
            Some(Color::rgb(0xffffff)),
            1.,
            LineJoin::Bevel,
        );
    }
    LoadedCursor {
        frames: vec![Frame {
            image,
            hotspot: Point::new(pixels / 24, pixels / 24),
            delay_ms: 0,
            scalable: None,
        }],
        nominal: Some(pixels),
        provider: None,
    }
}
pub const fn default_size() -> i32 {
    24
}
