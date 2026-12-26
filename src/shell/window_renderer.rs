// SPDX-FileCopyrightText: 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause

//! Faithful scheduling port of src/shell/window_renderer.{h,cpp}.
//!
//! A shell window's identity replaces the original borrowed ShellWindow
//! pointer. The owner must cancel an identity before destroying its window
//! and must not reuse an identity while the renderer can still reference it.
//! The host seam supplies the original compositor, renderer and toolkit
//! operations; it is not a replacement ShellWindow implementation.

use crate::compositor::content_producer::ContentProducer;
use lawn_toolkit::base::geometry::Rect;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ShellWindowId(u64);

impl ShellWindowId {
    pub const fn new(identity: u64) -> Self {
        Self(identity)
    }

    pub const fn get(self) -> u64 {
        self.0
    }
}

/// The existing Cutefish operations used by WindowRenderer, expressed without
/// raw self-referential pointers. The host supplies the compositor renderer,
/// current drawn bounds in Lawn Toolkit geometry, and ShellWindow::produce_frame.
///
/// A window's render callback may schedule or cancel windows in the same pass
/// using the supplied WindowRenderer. The host must keep the original
/// PanelBatch lifetime around the closure (including cleanup on unwind).
pub trait WindowRendererHost {
    type Renderer;

    fn schedule_repaint(&mut self);
    fn drawn_bounds(&self, window: ShellWindowId) -> Rect;
    fn frame_time_ms(renderer: &Self::Renderer) -> f64;
    fn with_panel_batch<T>(
        &mut self,
        renderer: &mut Self::Renderer,
        produce: impl FnOnce(&mut Self, &mut Self::Renderer) -> T,
    ) -> T
    where
        Self: Sized;
    fn produce_frame(
        &mut self,
        windows: &mut WindowRenderer,
        renderer: &mut Self::Renderer,
        window: ShellWindowId,
        frame_time_ns: u64,
    );
}

/// Original pending queue, current pass and previous pass. No independent
/// timers: the compositor's output frame drives the actual intersecting
/// scheduled windows on the shared renderer/texture owner.
#[derive(Debug, Default)]
pub struct WindowRenderer {
    scheduled: Vec<ShellWindowId>,
    pass: Vec<ShellWindowId>,
    last_pass: Vec<ShellWindowId>,
    pass_count: u64,
}

impl WindowRenderer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn schedule_render<H: WindowRendererHost>(&mut self, host: &mut H, window: ShellWindowId) {
        if !self.is_scheduled(window) && !self.pass.contains(&window) {
            self.scheduled.push(window);
            host.schedule_repaint();
        }
    }

    pub fn cancel(&mut self, window: ShellWindowId) {
        self.scheduled.retain(|&entry| entry != window);
        self.pass.retain(|&entry| entry != window);
        self.last_pass.retain(|&entry| entry != window);
    }

    pub fn is_scheduled(&self, window: ShellWindowId) -> bool {
        self.scheduled.contains(&window)
    }

    pub fn pass_count(&self) -> u64 {
        self.pass_count
    }

    pub fn last_pass(&self) -> &[ShellWindowId] {
        &self.last_pass
    }

    pub fn has_pending_content<H: WindowRendererHost>(&self, host: &H, viewport: &Rect) -> bool {
        self.has_pending_bounds(viewport, |window| host.drawn_bounds(window))
    }

    pub fn has_pending_bounds(
        &self,
        viewport: &Rect,
        bounds: impl Fn(ShellWindowId) -> Rect,
    ) -> bool {
        self.scheduled
            .iter()
            .any(|&window| bounds(window).intersects(*viewport))
    }

    pub fn produce_content<H: WindowRendererHost>(
        &mut self,
        host: &mut H,
        renderer: &mut H::Renderer,
    ) {
        self.produce_matching(host, renderer, None);
    }

    /// The native common renderer supplies the actual logical output
    /// viewport. Shared producer identities spanning several outputs render
    /// once; disjoint pending work waits for its own output's demand.
    pub fn produce_content_for_viewport<H: WindowRendererHost>(
        &mut self,
        host: &mut H,
        renderer: &mut H::Renderer,
        viewport: Rect,
    ) {
        self.produce_matching(host, renderer, Some(viewport));
    }

    fn produce_matching<H: WindowRendererHost>(
        &mut self,
        host: &mut H,
        renderer: &mut H::Renderer,
        viewport: Option<Rect>,
    ) {
        if self.scheduled.is_empty() {
            return;
        }
        let eligible = |host: &H, window| {
            viewport.is_none_or(|viewport| host.drawn_bounds(window).intersects(viewport))
        };
        if viewport.is_none() {
            // Explicit whole-source pass (legacy ContentProducer seam).
            std::mem::swap(&mut self.pass, &mut self.scheduled);
        } else {
            let mut i = 0;
            while i < self.scheduled.len() {
                if eligible(host, self.scheduled[i]) {
                    self.pass.push(self.scheduled.remove(i));
                } else {
                    i += 1;
                }
            }
        }
        if self.pass.is_empty() {
            return;
        }
        self.last_pass.clear();
        let frame_time_ms = H::frame_time_ms(renderer);
        let frame_time_ns = if frame_time_ms >= 0.0 {
            (frame_time_ms * 1e6) as u64
        } else {
            0
        };

        host.with_panel_batch(renderer, |host, renderer| {
            while !self.pass.is_empty() {
                // Taken out first: rendering may destroy or hide any window
                // of the pass.
                let window = self.pass.remove(0);
                // A preceding source frame can move the next window to a
                // different output. Leave its exact pending identity queued.
                if !eligible(host, window) {
                    if !self.scheduled.contains(&window) {
                        self.scheduled.push(window);
                    }
                    continue;
                }
                self.last_pass.push(window);
                host.produce_frame(self, renderer, window, frame_time_ns);

                // A window this render changed is drawn in this pass too, or
                // the frame shows its new state without its pixels. A window
                // that already rendered stays scheduled for the next frame.
                let mut i = 0;
                while i < self.scheduled.len() {
                    let pending = self.scheduled[i];
                    if self.last_pass.contains(&pending) || !eligible(host, pending) {
                        i += 1;
                        continue;
                    }
                    if !self.pass.contains(&pending) {
                        self.pass.push(pending);
                    }
                    self.scheduled.remove(i);
                }
            }
        });
        self.pass_count += 1;
    }
}

impl<H: WindowRendererHost> ContentProducer<H> for WindowRenderer {
    type Renderer = H::Renderer;
    type Viewport = Rect;

    fn has_pending_content(&self, host: &H, viewport: &Self::Viewport) -> bool {
        self.has_pending_content(host, viewport)
    }

    fn produce_content(&mut self, host: &mut H, renderer: &mut Self::Renderer) {
        self.produce_content(host, renderer)
    }
}
