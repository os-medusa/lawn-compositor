// SPDX-FileCopyrightText: 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! A decoded wallpaper shared by all native scene nodes that show it.
//! The original decode goes after the first successful native texture upload.
use crate::render::{
    renderer::Renderer,
    texture::{PixelFormat, Texture, labelled},
};
use lawn_toolkit::{base::geometry::Size, ui::bitmap::Bitmap};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};
pub struct WallpaperPicture {
    size: Size,
    image: RefCell<Bitmap<'static>>,
    bar_strip: RefCell<Bitmap<'static>>,
    bar_rows: Cell<i32>,
    texture: RefCell<Option<(Weak<()>, Rc<dyn Texture>)>>,
}
impl WallpaperPicture {
    pub fn new(image: Bitmap<'static>, bar_strip: Bitmap<'static>, bar_rows: i32) -> Rc<Self> {
        Rc::new(Self {
            size: image.size(),
            image: RefCell::new(image),
            bar_strip: RefCell::new(bar_strip),
            bar_rows: Cell::new(bar_rows),
            texture: RefCell::default(),
        })
    }
    pub fn size(&self) -> Size {
        self.size
    }
    pub fn image(&self) -> Bitmap<'static> {
        self.image.borrow().clone()
    }
    pub fn bar_strip(&self) -> Bitmap<'static> {
        self.bar_strip.borrow().clone()
    }
    pub fn bar_rows(&self) -> i32 {
        self.bar_rows.get()
    }
    pub fn set_bar_strip(&self, strip: Bitmap<'static>, bar_rows: i32) {
        self.bar_strip.replace(strip);
        self.bar_rows.set(bar_rows);
    }
    pub fn texture(&self, renderer: &mut dyn Renderer) -> Option<Rc<dyn Texture>> {
        let identity = renderer.state().identity();
        if let Some((owner, texture)) = self.texture.borrow().as_ref() {
            if owner.ptr_eq(&identity) {
                return Some(texture.clone());
            }
        }
        let image = self.image.borrow();
        if image.is_null() {
            return None;
        }
        // Source image is premultiplied ARGB32 (BGRA bytes); the wallpaper
        // texture is sampled as opaque XRGB.
        let stride = i32::try_from(image.stride()).ok()?;
        let texture = labelled(
            renderer.create_owned_texture(
                image.size(),
                image.bits(),
                stride,
                PixelFormat::Bgrx8888,
            ),
            "wallpaper",
        );
        drop(image);
        let texture = texture.map(Rc::<dyn Texture>::from);
        self.texture
            .replace(texture.as_ref().map(|texture| (identity, texture.clone())));
        if texture.is_some() {
            self.image.replace(Bitmap::default());
        }
        texture
    }
    pub fn release_texture(&self) {
        self.texture.take();
    }
}
