// Copyright 2014 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/display/types/display_snapshot.h/.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
// Pinned Medusa display_types.h/.cpp retains physical destination and logical
// display identity separately; existing compositor OutputScale is shared.
use crate::compositor::output_scale::OutputScale;
use lawn_toolkit::base::geometry::{Rect, Size};
use std::{
    collections::BTreeSet,
    ops::{BitOr, BitOrAssign},
};
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DisplayId(String);
impl DisplayId {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
    pub fn is_valid(&self) -> bool {
        !self.0.is_empty()
    }
    pub fn value(&self) -> &str {
        &self.0
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DisplayRotation {
    #[default]
    Normal,
    Rotate90,
    Rotate180,
    Rotate270,
    /// C++ accepts a raw integer on IPC. Preserve it safely until the
    /// original transaction validator reports the appropriate error.
    Unknown(u32),
}
impl DisplayRotation {
    pub fn from_wire(value: u32) -> Self {
        Self::try_from(value).unwrap_or(Self::Unknown(value))
    }
    pub fn raw(self) -> u32 {
        match self {
            Self::Normal => 0,
            Self::Rotate90 => 1,
            Self::Rotate180 => 2,
            Self::Rotate270 => 3,
            Self::Unknown(value) => value,
        }
    }
    pub fn is_valid(self) -> bool {
        !matches!(self, Self::Unknown(_))
    }
}
impl TryFrom<u32> for DisplayRotation {
    type Error = ();
    fn try_from(value: u32) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Normal),
            1 => Ok(Self::Rotate90),
            2 => Ok(Self::Rotate180),
            3 => Ok(Self::Rotate270),
            _ => Err(()),
        }
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub enum DisplayConnectionType {
    #[default]
    Unknown,
    Internal,
    External,
    Virtual,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub enum DisplayCapability {
    #[default]
    None = 0,
    Scale = 1 << 0,
    Rotation = 1 << 1,
    SoftwareMirror = 1 << 2,
    Power = 1 << 3,
    VariableRefreshRate = 1 << 4,
    HighDynamicRange = 1 << 5,
    PrivacyScreen = 1 << 6,
    ColorTransform = 1 << 7,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DisplayCapabilities(u32);
impl DisplayCapabilities {
    pub const fn test_flag(self, capability: DisplayCapability) -> bool {
        let bits = capability as u32;
        if bits == 0 {
            self.0 == 0
        } else {
            self.0 & bits == bits
        }
    }
    pub const fn to_int(self) -> u32 {
        self.0
    }
}
impl From<DisplayCapability> for DisplayCapabilities {
    fn from(capability: DisplayCapability) -> Self {
        Self(capability as u32)
    }
}
impl BitOrAssign for DisplayCapabilities {
    fn bitor_assign(&mut self, other: Self) {
        self.0 |= other.0;
    }
}
impl BitOr for DisplayCapabilities {
    type Output = Self;
    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}
impl BitOr<DisplayCapability> for DisplayCapabilities {
    type Output = Self;
    fn bitor(self, other: DisplayCapability) -> Self {
        self | Self::from(other)
    }
}
impl BitOr for DisplayCapability {
    type Output = DisplayCapabilities;
    fn bitor(self, other: Self) -> DisplayCapabilities {
        DisplayCapabilities::from(self) | DisplayCapabilities::from(other)
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct DisplayMode {
    pub pixel_size: Size,
    pub refresh_millihz: i32,
    pub pixel_clock_khz: i32,
    pub horizontal_total: i32,
    pub vertical_total: i32,
    pub flags: u32,
    pub name: String,
    pub preferred: bool,
}
impl Default for DisplayMode {
    fn default() -> Self {
        Self {
            pixel_size: Size::new(-1, -1),
            refresh_millihz: 0,
            pixel_clock_khz: 0,
            horizontal_total: 0,
            vertical_total: 0,
            flags: 0,
            name: String::new(),
            preferred: false,
        }
    }
}
impl DisplayMode {
    pub fn is_valid(&self) -> bool {
        self.pixel_size.width > 0
            && self.pixel_size.height > 0
            && self.refresh_millihz > 0
            && self.horizontal_total >= self.pixel_size.width
            && self.vertical_total >= self.pixel_size.height
    }
    pub fn stable_key(&self) -> String {
        format!(
            "{}x{}@{}:{}:{}:{}:{}",
            self.pixel_size.width,
            self.pixel_size.height,
            self.refresh_millihz,
            self.pixel_clock_khz,
            self.horizontal_total,
            self.vertical_total,
            self.flags
        )
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OutputColorSettings {
    pub hdr: bool,
    pub reference_white: i32,
}
impl Default for OutputColorSettings {
    fn default() -> Self {
        Self {
            hdr: false,
            reference_white: 203,
        }
    }
}
impl OutputColorSettings {
    pub fn is_valid(self) -> bool {
        (80..=400).contains(&self.reference_white)
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct DisplaySnapshot {
    pub session_id: DisplayId,
    pub persistent_key: String,
    pub port_key: String,
    pub edid_key: String,
    pub connector_name: String,
    pub device_path: String,
    pub base_connector_key: String,
    pub path_topology: Vec<String>,
    pub make: String,
    pub model: String,
    pub physical_size_mm: Size,
    pub connection_type: DisplayConnectionType,
    pub capabilities: DisplayCapabilities,
    pub modes: Vec<DisplayMode>,
    pub current_mode: Option<DisplayMode>,
    pub native_mode: Option<DisplayMode>,
    pub color: OutputColorSettings,
}
impl Default for DisplaySnapshot {
    fn default() -> Self {
        Self {
            session_id: DisplayId::default(),
            persistent_key: String::new(),
            port_key: String::new(),
            edid_key: String::new(),
            connector_name: String::new(),
            device_path: String::new(),
            base_connector_key: String::new(),
            path_topology: vec![],
            make: String::new(),
            model: String::new(),
            physical_size_mm: Size::new(-1, -1),
            connection_type: DisplayConnectionType::Unknown,
            capabilities: DisplayCapabilities::default(),
            modes: vec![],
            current_mode: None,
            native_mode: None,
            color: OutputColorSettings::default(),
        }
    }
}
impl DisplaySnapshot {
    pub fn is_valid(&self) -> bool {
        if !self.session_id.is_valid()
            || self.persistent_key.is_empty()
            || self.port_key.is_empty()
            || self.connector_name.is_empty()
            || self.device_path.is_empty()
            || self.physical_size_mm.width < 0
            || self.physical_size_mm.height < 0
            || self.modes.is_empty()
        {
            return false;
        }
        let mut mode_keys = BTreeSet::new();
        for mode in &self.modes {
            if !mode.is_valid() || !mode_keys.insert(mode.stable_key()) {
                return false;
            }
        }
        self.current_mode
            .as_ref()
            .is_none_or(|m| mode_keys.contains(&m.stable_key()))
            && self
                .native_mode
                .as_ref()
                .is_none_or(|m| mode_keys.contains(&m.stable_key()))
    }
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HardwareSnapshot {
    pub compositor_instance_id: String,
    pub seat_id: String,
    pub topology_generation: u64,
    pub displays: Vec<DisplaySnapshot>,
}
impl HardwareSnapshot {
    pub fn is_valid(&self) -> bool {
        if self.compositor_instance_id.is_empty()
            || self.seat_id.is_empty()
            || self.topology_generation == 0
        {
            return false;
        }
        let mut ids = BTreeSet::new();
        let mut ports = BTreeSet::new();
        self.displays.iter().all(|display| {
            display.is_valid() && ids.insert(&display.session_id) && ports.insert(&display.port_key)
        })
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LayoutEdge {
    Top,
    #[default]
    Right,
    Bottom,
    Left,
    Unknown(u32),
}
impl LayoutEdge {
    pub fn from_wire(value: u32) -> Self {
        Self::try_from(value).unwrap_or(Self::Unknown(value))
    }
    pub fn raw(self) -> u32 {
        match self {
            Self::Top => 0,
            Self::Right => 1,
            Self::Bottom => 2,
            Self::Left => 3,
            Self::Unknown(value) => value,
        }
    }
    pub fn is_valid(self) -> bool {
        !matches!(self, Self::Unknown(_))
    }
}
impl TryFrom<u32> for LayoutEdge {
    type Error = ();
    fn try_from(value: u32) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Top),
            1 => Ok(Self::Right),
            2 => Ok(Self::Bottom),
            3 => Ok(Self::Left),
            _ => Err(()),
        }
    }
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DisplayPlacement {
    pub display: DisplayId,
    pub parent: DisplayId,
    pub edge: LayoutEdge,
    pub offset: i32,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DisplayConfigurationBase {
    pub compositor_instance_id: String,
    pub topology_generation: u64,
    pub applied_revision: u64,
}
#[derive(Clone, Debug, PartialEq)]
pub struct DisplayRequest {
    pub display: DisplayId,
    pub enabled: bool,
    pub mode: DisplayMode,
    pub scale: OutputScale,
    pub rotation: DisplayRotation,
    pub color: Option<OutputColorSettings>,
}
impl Default for DisplayRequest {
    fn default() -> Self {
        Self {
            display: DisplayId::default(),
            enabled: true,
            mode: DisplayMode::default(),
            scale: OutputScale::default(),
            rotation: DisplayRotation::Normal,
            color: None,
        }
    }
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DisplayConfiguration {
    pub base: DisplayConfigurationBase,
    pub displays: Vec<DisplayRequest>,
    pub primary: DisplayId,
    pub placements: Vec<DisplayPlacement>,
    pub mirror_groups: Vec<Vec<DisplayId>>,
    // Internal recovery policy; never accepted from IPC or persisted.
    pub allow_mode_fallback: bool,
    pub restoring_preview: bool,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LogicalDisplay {
    pub id: DisplayId,
    pub destinations: Vec<DisplayId>,
    pub wayland_name: String,
    pub bounds: Rect,
    pub work_area: Rect,
    pub scale: OutputScale,
    pub rotation: DisplayRotation,
    pub primary: bool,
}
impl LogicalDisplay {
    pub fn has_destination(&self, destination: &DisplayId) -> bool {
        self.destinations.contains(destination)
    }
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AppliedConfiguration {
    pub compositor_instance_id: String,
    pub topology_generation: u64,
    pub revision: u64,
    pub physical_displays: Vec<DisplaySnapshot>,
    pub logical_displays: Vec<LogicalDisplay>,
    pub placements: Vec<DisplayPlacement>,
}
impl AppliedConfiguration {
    /// Device pixels of one physical destination, upright like the logical display.
    pub fn pixel_size(&self, logical: &LogicalDisplay, destination: &DisplayId) -> Size {
        for physical in &self.physical_displays {
            if &physical.session_id != destination {
                continue;
            }
            let Some(mode) = physical.current_mode.as_ref() else {
                continue;
            };
            let size = mode.pixel_size;
            if size.is_empty() {
                return Size::default();
            }
            return if matches!(
                logical.rotation,
                DisplayRotation::Rotate90 | DisplayRotation::Rotate270
            ) {
                size.transposed()
            } else {
                size
            };
        }
        Size::default()
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub enum DisplayErrorCode {
    #[default]
    None,
    Unavailable,
    Unauthorized,
    Busy,
    StaleConfiguration,
    UnknownOutput,
    UnsupportedMode,
    UnsupportedProperty,
    InvalidLayout,
    NoEnabledOutput,
    ResourceExhausted,
    TestFailed,
    CommitFailed,
    Cancelled,
    RevertFailed,
    PersistenceFailed,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DisplayError {
    pub code: DisplayErrorCode,
    pub message: String,
    pub affected_displays: Vec<DisplayId>,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConfigurationResult {
    pub succeeded: bool,
    pub degraded: bool,
    pub error: DisplayError,
    pub applied: Option<AppliedConfiguration>,
    pub selected: Option<DisplayConfiguration>,
}
