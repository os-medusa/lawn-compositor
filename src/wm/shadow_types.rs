// Copyright 2015 The Chromium Authors
// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/wm/core/shadow_types.{h,cc}
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ShadowElevation {
    #[default]
    None,
    Popup,
    Osd,
    Dock,
    MenuOrTooltip,
    Inactive,
    Active,
}
impl ShadowElevation {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Dock => "dock",
            Self::Popup => "popup",
            Self::Osd => "osd",
            Self::MenuOrTooltip => "menu",
            Self::Inactive => "inactive",
            Self::Active => "active",
        }
    }
}
