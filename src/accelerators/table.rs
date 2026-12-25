// Copyright 2012 The Chromium Authors
// Use of this source code is governed by a BSD-style license in LICENSE.chromium.
// Cutefish accelerator_table.h, Chromium revision 8abbac30b9cf2fe976422c58c000c94685648b65.
use super::{accelerator::*, actions::Action};
use xkbcommon::xkb::keysyms::*;
pub const PC: &[(Accelerator, Action)] = &[
    (
        Accelerator::at(KEY_Super_L, 0, 0, KeyState::Released),
        Action::ToggleAppList,
    ),
    (
        Accelerator::at(KEY_l, 0, META, KeyState::Pressed),
        Action::LockScreen,
    ),
    (
        Accelerator::at(KEY_Tab, 0, ALT, KeyState::Pressed),
        Action::CycleForwardMru,
    ),
    (
        Accelerator::at(KEY_Tab, 0, ALT | SHIFT, KeyState::Pressed),
        Action::CycleBackwardMru,
    ),
    (
        Accelerator::at(KEY_equal, 0, ALT, KeyState::Pressed),
        Action::ToggleMaximized,
    ),
    (
        Accelerator::at(KEY_Up, 0, META, KeyState::Pressed),
        Action::ToggleMaximized,
    ),
    (
        Accelerator::at(KEY_minus, 0, ALT, KeyState::Pressed),
        Action::WindowMinimize,
    ),
    (
        Accelerator::at(KEY_Down, 0, META, KeyState::Pressed),
        Action::WindowMinimize,
    ),
    (
        Accelerator::at(KEY_f, 0, META, KeyState::Pressed),
        Action::ToggleFullscreen,
    ),
    (
        Accelerator::at(KEY_bracketleft, 0, ALT, KeyState::Pressed),
        Action::WindowCycleSnapLeft,
    ),
    (
        Accelerator::at(KEY_Left, 0, META, KeyState::Pressed),
        Action::WindowCycleSnapLeft,
    ),
    (
        Accelerator::at(KEY_bracketright, 0, ALT, KeyState::Pressed),
        Action::WindowCycleSnapRight,
    ),
    (
        Accelerator::at(KEY_Right, 0, META, KeyState::Pressed),
        Action::WindowCycleSnapRight,
    ),
    (
        Accelerator::at(KEY_F4, 0, ALT, KeyState::Pressed),
        Action::CloseWindow,
    ),
    (
        Accelerator::at(KEY_m, 0, META | ALT, KeyState::Pressed),
        Action::MoveActiveWindowBetweenDisplays,
    ),
    (
        Accelerator::at(KEY_Tab, 0, META, KeyState::Pressed),
        Action::ToggleOverview,
    ),
    (
        Accelerator::at(KEY_XF86LaunchA, 0, 0, KeyState::Pressed),
        Action::ToggleOverview,
    ),
    (
        Accelerator::at(KEY_bracketleft, 0, META, KeyState::Pressed),
        Action::DesksActivateDeskLeft,
    ),
    (
        Accelerator::at(KEY_bracketright, 0, META, KeyState::Pressed),
        Action::DesksActivateDeskRight,
    ),
    (
        Accelerator::at(KEY_bracketleft, 0, META | SHIFT, KeyState::Pressed),
        Action::DesksMoveActiveItemLeft,
    ),
    (
        Accelerator::at(KEY_bracketright, 0, META | SHIFT, KeyState::Pressed),
        Action::DesksMoveActiveItemRight,
    ),
    (
        Accelerator::at(KEY_equal, 0, META | SHIFT, KeyState::Pressed),
        Action::DesksNewDesk,
    ),
    (
        Accelerator::at(KEY_minus, 0, META | SHIFT, KeyState::Pressed),
        Action::DesksRemoveCurrentDesk,
    ),
    (
        Accelerator::at(KEY_1, 0, META | SHIFT, KeyState::Pressed),
        Action::DesksActivate0,
    ),
    (
        Accelerator::at(KEY_2, 0, META | SHIFT, KeyState::Pressed),
        Action::DesksActivate1,
    ),
    (
        Accelerator::at(KEY_3, 0, META | SHIFT, KeyState::Pressed),
        Action::DesksActivate2,
    ),
    (
        Accelerator::at(KEY_4, 0, META | SHIFT, KeyState::Pressed),
        Action::DesksActivate3,
    ),
    (
        Accelerator::at(KEY_5, 0, META | SHIFT, KeyState::Pressed),
        Action::DesksActivate4,
    ),
    (
        Accelerator::at(KEY_6, 0, META | SHIFT, KeyState::Pressed),
        Action::DesksActivate5,
    ),
    (
        Accelerator::at(KEY_7, 0, META | SHIFT, KeyState::Pressed),
        Action::DesksActivate6,
    ),
    (
        Accelerator::at(KEY_8, 0, META | SHIFT, KeyState::Pressed),
        Action::DesksActivate7,
    ),
    (
        Accelerator::at(KEY_a, 0, META | SHIFT, KeyState::Pressed),
        Action::DesksToggleAssignToAllDesks,
    ),
    (
        Accelerator::at(KEY_Print, 0, 0, KeyState::Pressed),
        Action::StartCaptureMode,
    ),
    (
        Accelerator::at(KEY_Print, 0, SHIFT, KeyState::Pressed),
        Action::TakeScreenshot,
    ),
    (
        Accelerator::at(KEY_Print, 0, META | SHIFT, KeyState::Pressed),
        Action::TakePartialScreenshot,
    ),
    (
        Accelerator::at(KEY_Escape, 0, CONTROL | META, KeyState::Pressed),
        Action::StopScreenRecording,
    ),
    (
        Accelerator::at(KEY_v, 0, META, KeyState::Pressed),
        Action::ToggleClipboardHistory,
    ),
    (
        Accelerator::at(KEY_XF86AudioPlay, 0, 0, KeyState::Pressed),
        Action::MediaPlayPause,
    ),
    (
        Accelerator::at(KEY_XF86AudioPause, 0, 0, KeyState::Pressed),
        Action::MediaPause,
    ),
    (
        Accelerator::at(KEY_XF86AudioPrev, 0, 0, KeyState::Pressed),
        Action::MediaPrevious,
    ),
    (
        Accelerator::at(KEY_XF86AudioNext, 0, 0, KeyState::Pressed),
        Action::MediaNext,
    ),
    (
        Accelerator::at(KEY_XF86AudioStop, 0, 0, KeyState::Pressed),
        Action::MediaStop,
    ),
    (
        Accelerator::at(KEY_XF86AudioMute, 0, 0, KeyState::Pressed),
        Action::VolumeMuteToggle,
    ),
    (
        Accelerator::at(KEY_XF86AudioLowerVolume, 0, 0, KeyState::Pressed),
        Action::VolumeDown,
    ),
    (
        Accelerator::at(KEY_XF86AudioRaiseVolume, 0, 0, KeyState::Pressed),
        Action::VolumeUp,
    ),
    (
        Accelerator::at(KEY_XF86AudioMicMute, 0, 0, KeyState::Pressed),
        Action::MicrophoneMuteToggle,
    ),
    (
        Accelerator::at(KEY_XF86MonBrightnessDown, 0, 0, KeyState::Pressed),
        Action::BrightnessDown,
    ),
    (
        Accelerator::at(KEY_XF86MonBrightnessUp, 0, 0, KeyState::Pressed),
        Action::BrightnessUp,
    ),
    (
        Accelerator::at(KEY_XF86KbdBrightnessDown, 0, 0, KeyState::Pressed),
        Action::KeyboardBrightnessDown,
    ),
    (
        Accelerator::at(KEY_XF86KbdBrightnessUp, 0, 0, KeyState::Pressed),
        Action::KeyboardBrightnessUp,
    ),
];
pub const COMMAND: &[(Accelerator, Action)] = &[
    (
        Accelerator::at(KEY_q, 0, CONTROL | META, KeyState::Pressed),
        Action::LockScreen,
    ),
    (
        Accelerator::at(KEY_Tab, 0, META, KeyState::Pressed),
        Action::CycleForwardMru,
    ),
    (
        Accelerator::at(KEY_Tab, 0, META | SHIFT, KeyState::Pressed),
        Action::CycleBackwardMru,
    ),
    (
        Accelerator::at(KEY_m, 0, META, KeyState::Pressed),
        Action::WindowMinimize,
    ),
    (
        Accelerator::at(KEY_q, 0, META, KeyState::Pressed),
        Action::QuitApplication,
    ),
    (
        Accelerator::at(KEY_h, 0, META, KeyState::Pressed),
        Action::HideApplication,
    ),
    (
        Accelerator::at(KEY_h, 0, META | ALT, KeyState::Pressed),
        Action::HideOtherApplications,
    ),
    (
        Accelerator::at(KEY_f, 0, CONTROL | META, KeyState::Pressed),
        Action::ToggleFullscreen,
    ),
    (
        Accelerator::at(KEY_Up, 0, CONTROL | META, KeyState::Pressed),
        Action::ToggleMaximized,
    ),
    (
        Accelerator::at(KEY_Left, 0, CONTROL | META, KeyState::Pressed),
        Action::WindowCycleSnapLeft,
    ),
    (
        Accelerator::at(KEY_Right, 0, CONTROL | META, KeyState::Pressed),
        Action::WindowCycleSnapRight,
    ),
    (
        Accelerator::at(KEY_m, 0, CONTROL | META, KeyState::Pressed),
        Action::MoveActiveWindowBetweenDisplays,
    ),
    (
        Accelerator::at(KEY_Up, 0, CONTROL, KeyState::Pressed),
        Action::ToggleOverview,
    ),
    (
        Accelerator::at(KEY_XF86LaunchA, 0, 0, KeyState::Pressed),
        Action::ToggleOverview,
    ),
    (
        Accelerator::at(KEY_bracketleft, 0, CONTROL | META, KeyState::Pressed),
        Action::DesksActivateDeskLeft,
    ),
    (
        Accelerator::at(KEY_bracketright, 0, CONTROL | META, KeyState::Pressed),
        Action::DesksActivateDeskRight,
    ),
    (
        Accelerator::at(
            KEY_bracketleft,
            0,
            CONTROL | META | SHIFT,
            KeyState::Pressed,
        ),
        Action::DesksMoveActiveItemLeft,
    ),
    (
        Accelerator::at(
            KEY_bracketright,
            0,
            CONTROL | META | SHIFT,
            KeyState::Pressed,
        ),
        Action::DesksMoveActiveItemRight,
    ),
    (
        Accelerator::at(KEY_equal, 0, CONTROL | META, KeyState::Pressed),
        Action::DesksNewDesk,
    ),
    (
        Accelerator::at(KEY_minus, 0, CONTROL | META, KeyState::Pressed),
        Action::DesksRemoveCurrentDesk,
    ),
    (
        Accelerator::at(KEY_1, 0, CONTROL | META, KeyState::Pressed),
        Action::DesksActivate0,
    ),
    (
        Accelerator::at(KEY_2, 0, CONTROL | META, KeyState::Pressed),
        Action::DesksActivate1,
    ),
    (
        Accelerator::at(KEY_3, 0, CONTROL | META, KeyState::Pressed),
        Action::DesksActivate2,
    ),
    (
        Accelerator::at(KEY_4, 0, CONTROL | META, KeyState::Pressed),
        Action::DesksActivate3,
    ),
    (
        Accelerator::at(KEY_5, 0, CONTROL | META, KeyState::Pressed),
        Action::DesksActivate4,
    ),
    (
        Accelerator::at(KEY_6, 0, CONTROL | META, KeyState::Pressed),
        Action::DesksActivate5,
    ),
    (
        Accelerator::at(KEY_7, 0, CONTROL | META, KeyState::Pressed),
        Action::DesksActivate6,
    ),
    (
        Accelerator::at(KEY_8, 0, CONTROL | META, KeyState::Pressed),
        Action::DesksActivate7,
    ),
    (
        Accelerator::at(KEY_a, 0, CONTROL | META, KeyState::Pressed),
        Action::DesksToggleAssignToAllDesks,
    ),
    (
        Accelerator::at(KEY_3, 0, META | SHIFT, KeyState::Pressed),
        Action::TakeScreenshot,
    ),
    (
        Accelerator::at(KEY_3, 0, CONTROL | META | SHIFT, KeyState::Pressed),
        Action::TakeScreenshotToClipboard,
    ),
    (
        Accelerator::at(KEY_4, 0, META | SHIFT, KeyState::Pressed),
        Action::TakePartialScreenshot,
    ),
    (
        Accelerator::at(KEY_4, 0, CONTROL | META | SHIFT, KeyState::Pressed),
        Action::TakePartialScreenshotToClipboard,
    ),
    (
        Accelerator::at(KEY_5, 0, META | SHIFT, KeyState::Pressed),
        Action::StartCaptureMode,
    ),
    (
        Accelerator::at(KEY_Print, 0, 0, KeyState::Pressed),
        Action::StartCaptureMode,
    ),
    (
        Accelerator::at(KEY_Print, 0, SHIFT, KeyState::Pressed),
        Action::TakeScreenshot,
    ),
    (
        Accelerator::at(KEY_Print, 0, META | SHIFT, KeyState::Pressed),
        Action::TakePartialScreenshot,
    ),
    (
        Accelerator::at(KEY_Escape, 0, CONTROL | META, KeyState::Pressed),
        Action::StopScreenRecording,
    ),
    (
        Accelerator::at(KEY_v, 0, CONTROL | META, KeyState::Pressed),
        Action::ToggleClipboardHistory,
    ),
    (
        Accelerator::at(KEY_XF86AudioPlay, 0, 0, KeyState::Pressed),
        Action::MediaPlayPause,
    ),
    (
        Accelerator::at(KEY_XF86AudioPause, 0, 0, KeyState::Pressed),
        Action::MediaPause,
    ),
    (
        Accelerator::at(KEY_XF86AudioPrev, 0, 0, KeyState::Pressed),
        Action::MediaPrevious,
    ),
    (
        Accelerator::at(KEY_XF86AudioNext, 0, 0, KeyState::Pressed),
        Action::MediaNext,
    ),
    (
        Accelerator::at(KEY_XF86AudioStop, 0, 0, KeyState::Pressed),
        Action::MediaStop,
    ),
    (
        Accelerator::at(KEY_XF86AudioMute, 0, 0, KeyState::Pressed),
        Action::VolumeMuteToggle,
    ),
    (
        Accelerator::at(KEY_XF86AudioLowerVolume, 0, 0, KeyState::Pressed),
        Action::VolumeDown,
    ),
    (
        Accelerator::at(KEY_XF86AudioRaiseVolume, 0, 0, KeyState::Pressed),
        Action::VolumeUp,
    ),
    (
        Accelerator::at(KEY_XF86AudioMicMute, 0, 0, KeyState::Pressed),
        Action::MicrophoneMuteToggle,
    ),
    (
        Accelerator::at(KEY_XF86MonBrightnessDown, 0, 0, KeyState::Pressed),
        Action::BrightnessDown,
    ),
    (
        Accelerator::at(KEY_XF86MonBrightnessUp, 0, 0, KeyState::Pressed),
        Action::BrightnessUp,
    ),
    (
        Accelerator::at(KEY_XF86KbdBrightnessDown, 0, 0, KeyState::Pressed),
        Action::KeyboardBrightnessDown,
    ),
    (
        Accelerator::at(KEY_XF86KbdBrightnessUp, 0, 0, KeyState::Pressed),
        Action::KeyboardBrightnessUp,
    ),
];
pub const PREFERRED_ACTIONS: &[Action] = &[
    Action::CycleBackwardMru,
    Action::CycleForwardMru,
    Action::ToggleOverview,
];
pub const RESERVED_ACTIONS: &[Action] = &[Action::LockScreen];
pub const ACTIONS_ALLOWED_AT_LOCK_SCREEN: &[Action] = &[
    Action::MediaPlayPause,
    Action::MediaPause,
    Action::MediaPrevious,
    Action::MediaNext,
    Action::MediaStop,
    Action::BrightnessDown,
    Action::BrightnessUp,
    Action::KeyboardBrightnessDown,
    Action::KeyboardBrightnessUp,
    Action::MicrophoneMuteToggle,
    Action::VolumeDown,
    Action::VolumeMuteToggle,
    Action::VolumeUp,
];
pub const REPEATABLE_ACTIONS: &[Action] = &[
    Action::BrightnessDown,
    Action::BrightnessUp,
    Action::KeyboardBrightnessDown,
    Action::KeyboardBrightnessUp,
    Action::VolumeDown,
    Action::VolumeUp,
];
pub const ACTIONS_NEEDING_WINDOW: &[Action] = &[
    Action::DesksMoveActiveItemLeft,
    Action::DesksMoveActiveItemRight,
    Action::DesksToggleAssignToAllDesks,
    Action::CloseWindow,
    Action::MoveActiveWindowBetweenDisplays,
    Action::ToggleFullscreen,
    Action::ToggleMaximized,
    Action::WindowCycleSnapLeft,
    Action::WindowCycleSnapRight,
    Action::WindowMinimize,
    Action::QuitApplication,
    Action::HideApplication,
];
pub const ACTIONS_BLOCKED_IN_OVERVIEW: &[Action] = &[
    Action::DesksMoveActiveItemLeft,
    Action::DesksMoveActiveItemRight,
    Action::DesksToggleAssignToAllDesks,
    Action::CloseWindow,
    Action::MoveActiveWindowBetweenDisplays,
    Action::ToggleFullscreen,
    Action::ToggleMaximized,
    Action::WindowCycleSnapLeft,
    Action::WindowCycleSnapRight,
    Action::WindowMinimize,
    Action::QuitApplication,
    Action::HideApplication,
    Action::HideOtherApplications,
];
