// SPDX-License-Identifier: BSD-3-Clause
//! Native switcher content host. Toolkit's standalone EmbeddedWindow metadata
//! does not expose a live GPUI embedded platform on this pinned revision.
// Keep the existing SwitcherView metrics, assets and window-cycle owner, and
//! render the actual application icons/names into its compositor-owned texture.
// Icon decoding stays off the compositor render loop.
use super::{
    application_info::{ApplicationInfo, FALLBACK_ICON},
    switcher_view::{Metrics, SwitcherContentHost},
};
use crate::{
    decoration::text::TextRenderer,
    render::{
        renderer::{Color, Renderer},
        texture::{PixelFormat, Texture},
    },
    shell::common::file_theme_icon::FileIconCache,
};
use lawn_toolkit::{
    base::{
        event_loop::EventLoop,
        geometry::{Size, SizeF},
    },
    ui::{
        bitmap::{Bitmap, Format},
        bitmap_painter::BitmapPainter,
        embedded_window::EmbeddedWindow,
        geometry::RectF,
    },
};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};

const LOGICAL_ICON_SIZE: i32 = 96;
const MAX_PIXELS: i64 = 16 * 1024 * 1024;
struct Layout {
    entries: Vec<ApplicationInfo>,
    selected: i32,
    metrics: Metrics,
    dark: bool,
    theme: String,
}
pub struct NativeSwitcherContent {
    this: Weak<Self>,
    icons: Rc<FileIconCache>,
    text: TextRenderer,
    layout: RefCell<Option<Layout>>,
    image: RefCell<Bitmap<'static>>,
    texture: RefCell<Option<Rc<dyn Texture>>>,
    dirty: Cell<bool>,
    generation: Cell<u64>,
    changed: RefCell<Option<Rc<dyn Fn()>>>,
}
impl NativeSwitcherContent {
    pub fn new(ev: &Rc<EventLoop>) -> Rc<Self> {
        Self::with_icon_cache(FileIconCache::new(ev))
    }
    pub fn with_icon_cache(icons: Rc<FileIconCache>) -> Rc<Self> {
        Rc::new_cyclic(|weak| Self {
            this: weak.clone(),
            icons,
            text: TextRenderer::new(),
            layout: RefCell::default(),
            image: RefCell::default(),
            texture: RefCell::default(),
            dirty: Cell::new(true),
            generation: Cell::new(0),
            changed: RefCell::default(),
        })
    }
    pub fn set_changed(&self, callback: Option<Rc<dyn Fn()>>) {
        self.changed.replace(callback);
    }
    fn invalidate(&self) {
        self.dirty.set(true);
        // Never borrow the callback across a potentially reentrant layout.
        let changed = self.changed.borrow().clone();
        if let Some(changed) = changed {
            changed();
        }
    }
    fn text_bitmap(&self, text: &str, size: i32, dark: bool, density: f64) -> Bitmap<'static> {
        let c = if dark { 1.0 } else { 0.08 };
        let image = self.text.render_text(
            text,
            size,
            Color {
                r: c,
                g: c,
                b: c,
                a: 1.0,
            },
            density,
        );
        let Size { width, height } = image.size();
        Bitmap::copy_of(
            image.bits(),
            width,
            height,
            image.stride() as usize,
            Format::Rgba8888Premultiplied,
        )
    }
    fn compose(&self) -> Bitmap<'static> {
        let layout = self.layout.borrow();
        let Some(layout) = layout.as_ref() else {
            return Bitmap::default();
        };
        let m = layout.metrics;
        let scale = m.scale;
        if !scale.is_finite() || scale <= 0. || m.cell_size < 1. {
            return Bitmap::default();
        }
        let width = (f64::from(m.bounds.width()) * scale).ceil() as i32;
        let height = (f64::from(m.bounds.height()) * scale).ceil() as i32;
        if width <= 0 || height <= 0 || i64::from(width) * i64::from(height) > MAX_PIXELS {
            return Bitmap::default();
        }
        let mut bitmap = Bitmap::new(width, height, Format::Rgba8888Premultiplied);
        bitmap.fill(0);
        {
            let mut painter = BitmapPainter::new(&mut bitmap);
            painter.scale(scale, scale);
            painter.set_antialiasing(true);
            let density = scale.clamp(1., 4.);
            for (i, e) in layout.entries.iter().enumerate().take(m.count) {
                let rect = m.icon_rect(i);
                let icon = self
                    .icons
                    .bitmap(&layout.theme, &e.icon, LOGICAL_ICON_SIZE, scale)
                    .or_else(|| {
                        self.icons
                            .bitmap(&layout.theme, FALLBACK_ICON, LOGICAL_ICON_SIZE, scale)
                    });
                if let Some(icon) = icon.filter(|icon| !icon.is_null()) {
                    painter.draw_bitmap(
                        RectF {
                            x: rect.x(),
                            y: rect.y(),
                            width: rect.width(),
                            height: rect.height(),
                        },
                        &icon,
                        true,
                    );
                } else {
                    // Missing desktop icon/theme or still loading: show the
                    // actual application's initial, not a blank switcher.
                    let initial = e.name.chars().next().unwrap_or('?').to_string();
                    let text = self.text_bitmap(
                        &initial,
                        (m.cell_size * 0.35).round().max(1.) as i32,
                        layout.dark,
                        density,
                    );
                    let w = f64::from(text.width()) / density;
                    let h = f64::from(text.height()) / density;
                    let x = rect.x() + (rect.width() - w) / 2.;
                    let y = rect.y() + (rect.height() - h) / 2.;
                    painter.draw_bitmap(
                        RectF {
                            x,
                            y,
                            width: w,
                            height: h,
                        },
                        &text,
                        true,
                    );
                }
            }
            if let Some(entry) = usize::try_from(layout.selected)
                .ok()
                .and_then(|i| layout.entries.get(i))
            {
                let font_size = (m.cell_size * 12.0 / 108.0).round().max(9.) as i32;
                let available = (m.bounds.width() - 32).max(0);
                let name = self.text.elide_text(&entry.name, font_size, available);
                let text = self.text_bitmap(&name, font_size, layout.dark, density);
                let hint = SizeF {
                    width: f64::from(text.width()) / density,
                    height: f64::from(text.height()) / density,
                };
                let rect = m.name_rect(layout.selected, hint);
                painter.draw_bitmap(
                    RectF {
                        x: rect.x(),
                        y: rect.y(),
                        width: rect.width(),
                        height: rect.height(),
                    },
                    &text,
                    true,
                );
            }
        }
        bitmap
    }
}
impl SwitcherContentHost for NativeSwitcherContent {
    fn layout(
        &self,
        _: &mut EmbeddedWindow,
        entries: &[ApplicationInfo],
        selected: i32,
        metrics: Metrics,
        dark: bool,
        icon_theme: &str,
    ) {
        self.layout.replace(Some(Layout {
            entries: entries.to_vec(),
            selected,
            metrics,
            dark,
            theme: icon_theme.into(),
        }));
        self.dirty.set(true);
        let generation = self.generation.get().wrapping_add(1);
        self.generation.set(generation);
        if metrics.cell_size >= 1. && metrics.scale.is_finite() && metrics.scale > 0. {
            let mut names: Vec<_> = entries
                .iter()
                .take(metrics.count)
                .map(|e| e.icon.clone())
                .collect();
            names.push(FALLBACK_ICON.into());
            names.sort_unstable();
            names.dedup();
            let weak = self.this.clone();
            self.icons.preload(
                icon_theme,
                names,
                LOGICAL_ICON_SIZE,
                metrics.scale,
                Some(Box::new(move || {
                    if let Some(this) = weak.upgrade()
                        && this.generation.get() == generation
                    {
                        this.invalidate();
                    }
                })),
            );
        }
    }
    fn select(&self, selected: i32) {
        if let Some(layout) = self.layout.borrow_mut().as_mut() {
            layout.selected = selected;
        }
        self.dirty.set(true);
    }
    fn texture(&self, renderer: &mut dyn Renderer, dirty: bool) -> Option<Rc<dyn Texture>> {
        if dirty {
            self.dirty.set(true);
        }
        let image = self.render_image();
        if image.is_null() {
            return None;
        }
        if let Some(texture) = self.texture.borrow().as_ref()
            && renderer.can_reuse_texture(texture.as_ref())
        {
            return Some(texture.clone());
        }
        let texture: Rc<dyn Texture> = Rc::from(renderer.create_owned_texture(
            Size::new(image.width(), image.height()),
            image.bits(),
            image.stride().try_into().ok()?,
            PixelFormat::Rgba8888,
        )?);
        self.texture.replace(Some(texture.clone()));
        Some(texture)
    }
    fn render_image(&self) -> Bitmap<'static> {
        if self.dirty.replace(false) {
            self.image.replace(self.compose());
            self.texture.replace(None);
        }
        self.image.borrow().clone()
    }
    fn image(&self) -> Bitmap<'static> {
        self.image.borrow().clone()
    }
    fn release_render_resources(&self) {
        self.texture.replace(None);
    }
    fn preload_icon(&self, theme: &str, name: &str, pixels: i32) -> bool {
        let scale = f64::from(pixels) / f64::from(LOGICAL_ICON_SIZE);
        if self
            .icons
            .bitmap(theme, name, LOGICAL_ICON_SIZE, scale)
            .is_some()
        {
            return true;
        }
        self.icons
            .preload(theme, vec![name.to_owned()], LOGICAL_ICON_SIZE, scale, None);
        false
    }
}
