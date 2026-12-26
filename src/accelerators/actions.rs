// Copyright 2023 The Chromium Authors
// Use of this source code is governed by a BSD-style license in LICENSE.chromium.
// Port of Cutefish accelerator_actions; Chromium revision 8abbac30b9cf2fe976422c58c000c94685648b65.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
#[repr(u32)]
pub enum Action {
    ToggleAppList,
    LockScreen,
    CycleForwardMru,
    CycleBackwardMru,
    ToggleMaximized,
    WindowMinimize,
    QuitApplication,
    HideApplication,
    HideOtherApplications,
    ToggleFullscreen,
    WindowCycleSnapLeft,
    WindowCycleSnapRight,
    CloseWindow,
    MoveActiveWindowBetweenDisplays,
    ToggleOverview,
    ToggleShowDesktop,
    DesksActivateDeskLeft,
    DesksActivateDeskRight,
    DesksMoveActiveItemLeft,
    DesksMoveActiveItemRight,
    DesksNewDesk,
    DesksRemoveCurrentDesk,
    DesksActivate0,
    DesksActivate1,
    DesksActivate2,
    DesksActivate3,
    DesksActivate4,
    DesksActivate5,
    DesksActivate6,
    DesksActivate7,
    DesksToggleAssignToAllDesks,
    TakeScreenshot,
    TakeScreenshotToClipboard,
    TakePartialScreenshot,
    TakePartialScreenshotToClipboard,
    StartCaptureMode,
    StopScreenRecording,
    ToggleClipboardHistory,
    MediaPlayPause,
    MediaPause,
    MediaPrevious,
    MediaNext,
    MediaStop,
    VolumeMuteToggle,
    VolumeDown,
    VolumeUp,
    MicrophoneMuteToggle,
    BrightnessDown,
    BrightnessUp,
    KeyboardBrightnessDown,
    KeyboardBrightnessUp,
    Custom(u32) = 0x1000,
}
pub const CUSTOM_FIRST: u32 = 0x1000;
pub const CUSTOM_COUNT: u32 = 32;
pub const BUILTINS: &[(Action, &str)] = &[
    (Action::ToggleAppList, "toggle-app-list"),
    (Action::LockScreen, "lock-screen"),
    (Action::CycleForwardMru, "cycle-forward-mru"),
    (Action::CycleBackwardMru, "cycle-backward-mru"),
    (Action::ToggleMaximized, "toggle-maximized"),
    (Action::WindowMinimize, "window-minimize"),
    (Action::QuitApplication, "quit-application"),
    (Action::HideApplication, "hide-application"),
    (Action::HideOtherApplications, "hide-other-applications"),
    (Action::ToggleFullscreen, "toggle-fullscreen"),
    (Action::WindowCycleSnapLeft, "window-cycle-snap-left"),
    (Action::WindowCycleSnapRight, "window-cycle-snap-right"),
    (Action::CloseWindow, "close-window"),
    (
        Action::MoveActiveWindowBetweenDisplays,
        "move-active-window-between-displays",
    ),
    (Action::ToggleOverview, "toggle-overview"),
    (Action::ToggleShowDesktop, "toggle-show-desktop"),
    (Action::DesksActivateDeskLeft, "desks-activate-desk-left"),
    (Action::DesksActivateDeskRight, "desks-activate-desk-right"),
    (
        Action::DesksMoveActiveItemLeft,
        "desks-move-active-item-left",
    ),
    (
        Action::DesksMoveActiveItemRight,
        "desks-move-active-item-right",
    ),
    (Action::DesksNewDesk, "desks-new-desk"),
    (Action::DesksRemoveCurrentDesk, "desks-remove-current-desk"),
    (Action::DesksActivate0, "desks-activate-0"),
    (Action::DesksActivate1, "desks-activate-1"),
    (Action::DesksActivate2, "desks-activate-2"),
    (Action::DesksActivate3, "desks-activate-3"),
    (Action::DesksActivate4, "desks-activate-4"),
    (Action::DesksActivate5, "desks-activate-5"),
    (Action::DesksActivate6, "desks-activate-6"),
    (Action::DesksActivate7, "desks-activate-7"),
    (
        Action::DesksToggleAssignToAllDesks,
        "desks-toggle-assign-to-all-desks",
    ),
    (Action::TakeScreenshot, "take-screenshot"),
    (
        Action::TakeScreenshotToClipboard,
        "take-screenshot-to-clipboard",
    ),
    (Action::TakePartialScreenshot, "take-partial-screenshot"),
    (
        Action::TakePartialScreenshotToClipboard,
        "take-partial-screenshot-to-clipboard",
    ),
    (Action::StartCaptureMode, "start-capture-mode"),
    (Action::StopScreenRecording, "stop-screen-recording"),
    (Action::ToggleClipboardHistory, "toggle-clipboard-history"),
    (Action::MediaPlayPause, "media-play-pause"),
    (Action::MediaPause, "media-pause"),
    (Action::MediaPrevious, "media-previous"),
    (Action::MediaNext, "media-next"),
    (Action::MediaStop, "media-stop"),
    (Action::VolumeMuteToggle, "volume-mute-toggle"),
    (Action::VolumeDown, "volume-down"),
    (Action::VolumeUp, "volume-up"),
    (Action::MicrophoneMuteToggle, "microphone-mute-toggle"),
    (Action::BrightnessDown, "brightness-down"),
    (Action::BrightnessUp, "brightness-up"),
    (Action::KeyboardBrightnessDown, "keyboard-brightness-down"),
    (Action::KeyboardBrightnessUp, "keyboard-brightness-up"),
];
impl Action {
    /// Capture requires a trusted physical event or an explicit capture owner
    /// permission. The generic public Accelerator.perform call confers neither.
    pub fn is_screenshot(self) -> bool {
        matches!(
            self,
            Self::TakeScreenshot
                | Self::TakeScreenshotToClipboard
                | Self::TakePartialScreenshot
                | Self::TakePartialScreenshotToClipboard
                | Self::StartCaptureMode
                | Self::StopScreenRecording
        )
    }
    pub fn name(self) -> String {
        match self {
            Self::Custom(i) if i < CUSTOM_COUNT => format!("custom-{i}"),
            x => BUILTINS
                .iter()
                .find(|(a, _)| *a == x)
                .map_or("", |(_, n)| n)
                .into(),
        }
    }
    pub fn from_name(n: &str) -> Option<Self> {
        if let Some(d) = n.strip_prefix("custom-") {
            if d.is_empty() || d.len() > 3 || !d.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let i: u32 = d.parse().ok()?;
            return (i < CUSTOM_COUNT).then_some(Self::Custom(i));
        }
        BUILTINS.iter().find(|(_, s)| *s == n).map(|(a, _)| *a)
    }
    pub fn all() -> impl Iterator<Item = Self> {
        BUILTINS
            .iter()
            .map(|(a, _)| *a)
            .chain((0..CUSTOM_COUNT).map(Self::Custom))
    }
    pub fn id(self) -> u32 {
        match self {
            Self::ToggleAppList => 0,
            Self::LockScreen => 1,
            Self::CycleForwardMru => 2,
            Self::CycleBackwardMru => 3,
            Self::ToggleMaximized => 4,
            Self::WindowMinimize => 5,
            Self::QuitApplication => 6,
            Self::HideApplication => 7,
            Self::HideOtherApplications => 8,
            Self::ToggleFullscreen => 9,
            Self::WindowCycleSnapLeft => 10,
            Self::WindowCycleSnapRight => 11,
            Self::CloseWindow => 12,
            Self::MoveActiveWindowBetweenDisplays => 13,
            Self::ToggleOverview => 14,
            Self::ToggleShowDesktop => 15,
            Self::DesksActivateDeskLeft => 16,
            Self::DesksActivateDeskRight => 17,
            Self::DesksMoveActiveItemLeft => 18,
            Self::DesksMoveActiveItemRight => 19,
            Self::DesksNewDesk => 20,
            Self::DesksRemoveCurrentDesk => 21,
            Self::DesksActivate0 => 22,
            Self::DesksActivate1 => 23,
            Self::DesksActivate2 => 24,
            Self::DesksActivate3 => 25,
            Self::DesksActivate4 => 26,
            Self::DesksActivate5 => 27,
            Self::DesksActivate6 => 28,
            Self::DesksActivate7 => 29,
            Self::DesksToggleAssignToAllDesks => 30,
            Self::TakeScreenshot => 31,
            Self::TakeScreenshotToClipboard => 32,
            Self::TakePartialScreenshot => 33,
            Self::TakePartialScreenshotToClipboard => 34,
            Self::StartCaptureMode => 35,
            Self::StopScreenRecording => 36,
            Self::ToggleClipboardHistory => 37,
            Self::MediaPlayPause => 38,
            Self::MediaPause => 39,
            Self::MediaPrevious => 40,
            Self::MediaNext => 41,
            Self::MediaStop => 42,
            Self::VolumeMuteToggle => 43,
            Self::VolumeDown => 44,
            Self::VolumeUp => 45,
            Self::MicrophoneMuteToggle => 46,
            Self::BrightnessDown => 47,
            Self::BrightnessUp => 48,
            Self::KeyboardBrightnessDown => 49,
            Self::KeyboardBrightnessUp => 50,
            Self::Custom(i) => CUSTOM_FIRST + i,
        }
    }
    pub fn from_id(i: u32) -> Option<Self> {
        if (CUSTOM_FIRST..CUSTOM_FIRST + CUSTOM_COUNT).contains(&i) {
            Some(Self::Custom(i - CUSTOM_FIRST))
        } else {
            BUILTINS.iter().map(|(a, _)| *a).find(|a| a.id() == i)
        }
    }
}
