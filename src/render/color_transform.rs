// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

/// Applied to the encoded values sent to the display after composition.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColorTransform {
    pub red: f32,
    pub green: f32,
    pub blue: f32,
}
impl Default for ColorTransform {
    fn default() -> Self {
        Self {
            red: 1.,
            green: 1.,
            blue: 1.,
        }
    }
}
impl ColorTransform {
    pub fn is_identity(&self) -> bool {
        self.red == 1. && self.green == 1. && self.blue == 1.
    }
}
