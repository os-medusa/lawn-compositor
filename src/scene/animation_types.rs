// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(i32)]
pub enum MinimizeEffect {
    #[default]
    Scale = 0,
    Genie = 1,
}
impl MinimizeEffect {
    pub const fn from_int(value: i32) -> Self {
        if value == 1 { Self::Genie } else { Self::Scale }
    }
}
