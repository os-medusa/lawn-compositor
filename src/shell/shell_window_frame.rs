// SPDX-FileCopyrightText: 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause

//! Rendering portion of original src/shell/shell_window.cpp: PanelBuffer,
//! ShellWindow::produceFrame and ShellWindow::commit. The ShellWindow roles,
//! popups, geometry, input and actual surface/texture objects are ported
//! separately. Generic associated types let those objects use Lawn Toolkit
//! geometry instead of defining a second incompatible geometry library.

use std::{cell::RefCell, rc::Rc};

/// The original PanelBuffer holds a texture, not CPU pixel data. Its identity
/// remains stable until the pixel size changes, and a previously attached
/// buffer stays alive as long as the surface/scene holds it.
#[derive(Debug)]
pub struct PanelBuffer<Texture, Size> {
    size: Size,
    texture: Option<Rc<Texture>>,
}
impl<Texture, Size: Copy> PanelBuffer<Texture, Size> {
    fn new(size: Size) -> Self {
        Self {
            size,
            texture: None,
        }
    }
    pub fn size(&self) -> Size {
        self.size
    }
    pub fn texture(&self) -> Option<Rc<Texture>> {
        self.texture.clone()
    }
    fn set_texture(&mut self, texture: Rc<Texture>) {
        self.texture = Some(texture);
    }
}

pub type SharedPanelBuffer<Texture, Size> = Rc<RefCell<PanelBuffer<Texture, Size>>>;

/// Subset of the original ShellWindow fields used by its frame and commit
/// operations. Do not use these methods to replace actual show/hide or window
/// manager behavior: the Shell owner updates shown/size as those methods do.
#[derive(Debug)]
pub struct ShellWindowFrame<Texture, Size> {
    shown: bool,
    size: Size,
    producing: bool,
    buffer: Option<SharedPanelBuffer<Texture, Size>>,
}

/// The original PanelTexture, EmbeddedWindow, EmbeddedHost and Surface calls.
/// Implement with genuine toolkit/compositor objects; test fixtures alone do
/// not prove the GPUI or EGL host. Device-pixel damage comes from PanelTexture,
/// not from fabricated widget damage or a new rectangle algorithm.
pub trait ShellWindowFrameHost {
    type Texture;
    type Size: Copy + Eq;
    type Rect: Clone;
    type Renderer;

    fn size_is_empty(size: Self::Size) -> bool;
    fn texture_size(texture: &Self::Texture) -> Self::Size;

    fn has_window(&self) -> bool;
    fn has_shell_host(&self) -> bool;
    fn pixel_size(&self) -> Self::Size;
    fn set_frame_time(&mut self, frame_time_ns: u64);
    fn frame_starting(&mut self, frame: &mut ShellWindowFrame<Self::Texture, Self::Size>);
    fn shared_texture(
        &mut self,
        frame: &mut ShellWindowFrame<Self::Texture, Self::Size>,
        renderer: &mut Self::Renderer,
        dirty: bool,
    ) -> Option<Rc<Self::Texture>>;
    fn last_damage(&self) -> Vec<Self::Rect>;

    fn surface_has_buffer(&self) -> bool;
    fn attach_buffer(&mut self, buffer: SharedPanelBuffer<Self::Texture, Self::Size>);
    fn damage_buffer(&mut self, rect: Self::Rect);
    fn set_viewport(&mut self, size: Self::Size);
    fn commit_surface(&mut self);
    fn observe_window(&mut self);
    fn frame_produced(&mut self);
}

impl<Texture, Size: Copy + Eq> ShellWindowFrame<Texture, Size> {
    pub fn new(size: Size) -> Self {
        Self {
            shown: false,
            size,
            producing: false,
            buffer: None,
        }
    }

    pub fn shown(&self) -> bool {
        self.shown
    }

    pub fn set_shown(&mut self, shown: bool) {
        self.shown = shown;
    }

    pub fn size(&self) -> Size {
        self.size
    }

    pub fn set_size(&mut self, size: Size) {
        self.size = size;
    }

    pub fn is_producing(&self) -> bool {
        self.producing
    }

    pub fn buffer(&self) -> Option<SharedPanelBuffer<Texture, Size>> {
        self.buffer.clone()
    }

    pub fn produce_frame<H>(&mut self, host: &mut H, renderer: &mut H::Renderer, frame_time_ns: u64)
    where
        H: ShellWindowFrameHost<Texture = Texture, Size = Size>,
    {
        if !self.shown || H::size_is_empty(self.size) {
            return;
        }
        host.set_frame_time(frame_time_ns);
        self.producing = true;
        if host.has_window() && host.has_shell_host() {
            host.frame_starting(self);
        }
        let texture = host.shared_texture(self, renderer, true);
        self.producing = false;
        let Some(texture) = texture else {
            return;
        };
        if !self.shown {
            return;
        }

        let size = H::texture_size(&texture);
        if self
            .buffer
            .as_ref()
            .is_none_or(|buffer| buffer.borrow().size() != size)
        {
            let buffer = Rc::new(RefCell::new(PanelBuffer::new(size)));
            buffer.borrow_mut().set_texture(texture);
            self.buffer = Some(buffer.clone());
            host.attach_buffer(buffer);
        } else {
            let buffer = self.buffer.as_ref().expect("existing buffer").clone();
            buffer.borrow_mut().set_texture(texture);
            host.attach_buffer(buffer);
            for rect in host.last_damage() {
                host.damage_buffer(rect);
            }
        }
        host.set_viewport(self.size);
        host.commit_surface();
        host.observe_window();
        host.frame_produced();
    }

    pub fn commit<H>(&mut self, host: &mut H)
    where
        H: ShellWindowFrameHost<Texture = Texture, Size = Size>,
    {
        if !host.has_window() || self.producing {
            return;
        }
        let pixels = host.pixel_size();
        if H::size_is_empty(pixels) {
            return;
        }
        if self
            .buffer
            .as_ref()
            .is_none_or(|buffer| buffer.borrow().size() != pixels)
        {
            // Empty until the next render pass, which comes before the next
            // frame is composed; until then the window keeps what it showed.
            let buffer = Rc::new(RefCell::new(PanelBuffer::new(pixels)));
            self.buffer = Some(buffer.clone());
            host.attach_buffer(buffer);
        } else if !host.surface_has_buffer() {
            host.attach_buffer(self.buffer.as_ref().expect("existing buffer").clone());
        }
        host.set_viewport(self.size);
        host.commit_surface();
        host.observe_window();
    }
}
