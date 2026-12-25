// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Original frame metrics, look palette, appearance settings and texture
//! ownership. TextRenderer and Look pack integration follow their source
//! modules, not a second text or style system.
use super::{
    shadow::{ShadowLayer, ShadowStyle},
    window_visual_style::WindowVisualStyle,
};
use crate::{
    core::look::Look,
    render::{
        renderer::{Color, Renderer, set_opaque_backdrop},
        rounded_shape::{continuous_corners, set_continuous_corners},
        texture::{PixelFormat, Texture, labelled},
    },
    wm::{shadow_types::ShadowElevation, types::Insets},
};
use lawn_toolkit::{
    base::geometry::Point,
    ui::{
        bitmap::{Bitmap, Format},
        window_controls,
    },
};
use std::{
    cell::{Cell, OnceCell, RefCell},
    collections::BTreeMap,
    rc::{Rc, Weak},
};
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Metrics {
    pub title_bar_height: i32,
    pub border_width: i32,
    pub corner_radius: i32,
    pub resize_margin: i32,
    pub resize_corner: i32,
    pub button_size: i32,
    pub button_spacing: i32,
    pub buttons_margin: i32,
    pub caption_margin: i32,
    pub text_pixel_size: i32,
    pub dock_shadow: f32,
    pub osd_shadow: f32,
}
impl Default for Metrics {
    fn default() -> Self {
        let button_size = window_controls::BUTTON as i32;
        Self {
            title_bar_height: 36,
            border_width: 0,
            corner_radius: WindowVisualStyle::default().radius,
            resize_margin: 5,
            resize_corner: 16,
            button_size,
            button_spacing: window_controls::SPACING as i32,
            buttons_margin: (36 - button_size) / 2,
            caption_margin: 20,
            text_pixel_size: 12,
            dock_shadow: Self::DOCK_SHADOW,
            osd_shadow: Self::OSD_SHADOW,
        }
    }
}
impl Metrics {
    pub const DOCK_SHADOW: f32 = 0.25;
    pub const OSD_SHADOW: f32 = 0.7;
    pub fn shadow(&self, active: bool) -> ShadowStyle {
        self.shadow_for(if active {
            ShadowElevation::Active
        } else {
            ShadowElevation::Inactive
        })
    }
    pub fn shadow_for(&self, elevation: ShadowElevation) -> ShadowStyle {
        let lobes = |wide, narrow, offset: i32, strength, contact| {
            [
                ShadowLayer {
                    sigma: wide,
                    offset: Point::new(0, offset),
                    opacity: 0.22 * strength,
                },
                ShadowLayer {
                    sigma: narrow,
                    offset: Point::new(0, (offset + 1) / 2),
                    opacity: 0.15 * strength,
                },
                ShadowLayer {
                    sigma: 1.5,
                    offset: Point::new(0, 1),
                    opacity: 0.16 * strength * contact,
                },
            ]
        };
        match elevation {
            ShadowElevation::None => ShadowStyle::default(),
            ShadowElevation::Dock => lobes(10., 4., 3, self.dock_shadow, 0.),
            ShadowElevation::Popup => lobes(8., 4., 3, 0.7, 1.),
            ShadowElevation::Osd => lobes(8., 4., 3, self.osd_shadow, 1.),
            ShadowElevation::MenuOrTooltip => lobes(14., 6., 8, 0.85, 1.),
            ShadowElevation::Inactive => lobes(24., 9., 14, 0.55, 1.),
            ShadowElevation::Active => lobes(24., 9., 14, 1., 1.),
        }
    }
    pub fn insets(&self) -> Insets {
        Insets::new(
            self.border_width,
            self.title_bar_height,
            self.border_width,
            self.border_width,
        )
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    pub title_bar: Color,
    pub caption_active: Color,
    pub caption_inactive: Color,
    pub opaque_backdrop: Color,
}
const fn rgb(r: u8, g: u8, b: u8) -> Color {
    Color {
        r: r as f32 / 255.,
        g: g as f32 / 255.,
        b: b as f32 / 255.,
        a: 1.,
    }
}
const LIGHT: Palette = Palette {
    title_bar: rgb(255, 255, 255),
    caption_active: rgb(56, 56, 56),
    caption_inactive: rgb(127, 127, 127),
    opaque_backdrop: rgb(245, 246, 250),
};
const DARK: Palette = Palette {
    title_bar: rgb(44, 44, 45),
    caption_active: rgb(202, 203, 206),
    caption_inactive: rgb(112, 112, 112),
    opaque_backdrop: rgb(44, 44, 45),
};
pub trait ThemeObserver {
    fn on_theme_changed(&self);
}
struct TextureCache {
    renderer: Weak<()>,
    textures: BTreeMap<String, Option<Rc<dyn Texture>>>,
}
impl Default for TextureCache {
    fn default() -> Self {
        Self {
            renderer: Weak::new(),
            textures: BTreeMap::new(),
        }
    }
}
#[derive(Default)]
pub struct Theme {
    metrics: Cell<Metrics>,
    look: RefCell<Look>,
    text: OnceCell<super::text::TextRenderer>,
    dark_mode: Cell<bool>,
    accent_color: Cell<i32>,
    reduce_transparency: Cell<bool>,
    colored_window_controls: Cell<bool>,
    observers: RefCell<Vec<Weak<dyn ThemeObserver>>>,
    textures: RefCell<TextureCache>,
}
impl Theme {
    pub fn add_observer(&self, observer: &Rc<dyn ThemeObserver>) {
        let weak = Rc::downgrade(observer);
        let mut list = self.observers.borrow_mut();
        list.retain(|o| o.strong_count() > 0);
        if !list.iter().any(|o| o.ptr_eq(&weak)) {
            list.push(weak);
        }
    }
    pub fn remove_observer(&self, observer: &Rc<dyn ThemeObserver>) {
        let weak = Rc::downgrade(observer);
        self.observers.borrow_mut().retain(|o| !o.ptr_eq(&weak));
    }
    fn notify_observers(&self) {
        // Source permits the observer to unregister itself or another one.
        let snapshot = self.observers.borrow().clone();
        for weak in snapshot {
            let still_registered = self.observers.borrow().iter().any(|o| o.ptr_eq(&weak));
            if still_registered {
                if let Some(observer) = weak.upgrade() {
                    observer.on_theme_changed();
                }
            }
        }
        self.observers.borrow_mut().retain(|o| o.strong_count() > 0);
    }
    pub fn metrics(&self) -> Metrics {
        self.metrics.get()
    }
    pub fn text_renderer(&self) -> &super::text::TextRenderer {
        self.text.get_or_init(super::text::TextRenderer::new)
    }
    pub fn look(&self) -> Look {
        self.look.borrow().clone()
    }
    pub fn set_look(&self, look: Look) {
        if *self.look.borrow() == look {
            return;
        }
        let mut metrics = self.metrics();
        metrics.dock_shadow = look
            .style
            .dock
            .shadow
            .unwrap_or(Metrics::DOCK_SHADOW as f64) as f32;
        metrics.osd_shadow = look.style.osd.shadow.unwrap_or(Metrics::OSD_SHADOW as f64) as f32;
        self.look.replace(look);
        self.metrics.set(metrics);
        self.notify_observers();
    }
    pub fn palette(&self) -> &'static Palette {
        if self.dark_mode.get() { &DARK } else { &LIGHT }
    }
    pub fn caption_color(&self, active: bool) -> Color {
        if active {
            self.palette().caption_active
        } else {
            self.palette().caption_inactive
        }
    }
    pub fn visual_style(&self) -> WindowVisualStyle {
        WindowVisualStyle::new(self.dark_mode.get(), self.accent_color.get())
    }
    pub fn dark_mode(&self) -> bool {
        self.dark_mode.get()
    }
    pub fn reduce_transparency(&self) -> bool {
        self.reduce_transparency.get()
    }
    pub fn colored_window_controls(&self) -> bool {
        self.colored_window_controls.get()
    }
    pub fn accent_color(&self) -> i32 {
        self.accent_color.get()
    }
    fn apply_opaque_backdrop(&self) {
        set_opaque_backdrop(
            self.reduce_transparency
                .get()
                .then(|| self.palette().opaque_backdrop),
        );
    }
    pub fn set_dark_mode(&self, dark: bool) {
        if self.dark_mode.replace(dark) == dark {
            return;
        }
        self.apply_opaque_backdrop();
        self.clear_textures();
        self.notify_observers();
    }
    pub fn set_reduce_transparency(&self, reduce: bool) {
        if self.reduce_transparency.replace(reduce) == reduce {
            return;
        }
        self.apply_opaque_backdrop();
        self.notify_observers();
    }
    pub fn set_caption_point_size(&self, points: f64) {
        let pixels = ((points * 96. / 72.).round() as i32).clamp(1, 128);
        let mut metrics = self.metrics.get();
        if pixels == metrics.text_pixel_size {
            return;
        }
        metrics.text_pixel_size = pixels;
        self.metrics.set(metrics);
        self.notify_observers();
    }
    pub fn set_continuous_corners(&self, continuous: bool) {
        if continuous == continuous_corners() {
            return;
        }
        set_continuous_corners(continuous);
        self.clear_textures();
        self.notify_observers();
    }
    pub fn set_colored_window_controls(&self, colored: bool) {
        if self.colored_window_controls.replace(colored) == colored {
            return;
        }
        let mut metrics = self.metrics.get();
        metrics.button_spacing = if colored {
            window_controls::COLORED_SPACING
        } else {
            window_controls::SPACING
        } as i32;
        self.metrics.set(metrics);
        self.notify_observers();
    }
    pub fn set_accent_color(&self, index: i32) {
        if self.accent_color.replace(index) == index {
            return;
        }
        self.notify_observers();
    }
    /// Original renderer-specific decoration asset cache. No second GL
    /// resource: cloned Rc is a short-lived native texture owner snapshot.
    pub fn texture(
        &self,
        renderer: &mut dyn Renderer,
        key: &str,
        make: impl FnOnce() -> Bitmap<'static>,
    ) -> Option<Rc<dyn Texture>> {
        let identity = renderer.state().identity();
        {
            let mut cache = self.textures.borrow_mut();
            if !cache.renderer.ptr_eq(&identity) {
                cache.textures.clear();
                cache.renderer = identity;
            }
            if let Some(texture) = cache.textures.get(key) {
                return texture.clone();
            }
        }
        let image = make();
        if image.is_null() {
            return None;
        }
        let format = if image.format() == Format::Rgba8888Premultiplied {
            PixelFormat::Rgba8888
        } else {
            PixelFormat::Bgra8888
        };
        let result: Option<Rc<dyn Texture>> = labelled(
            renderer.create_owned_texture(
                image.size(),
                image.bits(),
                image.stride() as i32,
                format,
            ),
            "decoration",
        )
        .map(Rc::from);
        self.textures
            .borrow_mut()
            .textures
            .insert(key.into(), result.clone());
        result
    }
    pub fn clear_textures(&self) {
        *self.textures.borrow_mut() = TextureCache::default();
    }
}
