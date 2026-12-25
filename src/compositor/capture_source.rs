// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::output::Output;
use crate::scene::node::NodeRef;
use lawn_toolkit::base::{
    geometry::{Rect, Size, round_to_int},
    signal::Signal,
};
use std::cell::{Cell, RefCell};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CaptureKind {
    #[default]
    Output,
    Window,
}

/// The source owner updates fields and emits changed on pixel-constraint
/// changes or retirement. NodeRef is a non-owning stable scene identity.
pub struct CaptureSource {
    pub kind: CaptureKind,
    pub output: RefCell<Output>,
    pub node: RefCell<Option<NodeRef>>,
    pub bounds: Cell<Rect>,
    pub scale: Cell<f64>,
    pub output_name: RefCell<String>,
    pub active: Cell<bool>,
    pub changed: Signal<()>,
}
impl Default for CaptureSource {
    fn default() -> Self {
        Self {
            kind: CaptureKind::Output,
            output: RefCell::default(),
            node: RefCell::default(),
            bounds: Cell::default(),
            scale: Cell::new(1.),
            output_name: RefCell::default(),
            active: Cell::new(true),
            changed: Signal::default(),
        }
    }
}
impl CaptureSource {
    pub fn pixel_size(&self) -> Size {
        match self.kind {
            CaptureKind::Output => self.output.borrow().pixel_size,
            CaptureKind::Window => {
                let b = self.bounds.get();
                let s = self.scale.get();
                Size::new(
                    round_to_int(f64::from(b.width()) * s),
                    round_to_int(f64::from(b.height()) * s),
                )
            }
        }
    }
    pub fn rendered_on(&self) -> String {
        match self.kind {
            CaptureKind::Output => self.output.borrow().name.clone(),
            CaptureKind::Window => self.output_name.borrow().clone(),
        }
    }
}
