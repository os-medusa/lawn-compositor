// SPDX-FileCopyrightText: 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause

//! The content-producer interface in original src/compositor/compositor.h.
//! The compositor calls the producer before updating surface textures.

pub trait ContentProducer<Host> {
    type Renderer;
    type Viewport;

    fn has_pending_content(&self, host: &Host, viewport: &Self::Viewport) -> bool;
    fn produce_content(&mut self, host: &mut Host, renderer: &mut Self::Renderer);
}
