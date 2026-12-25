// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::control_center_services::*;
use lawn_toolkit::base::i18n::{format, tr};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsageBadge {
    Camera,
    Microphone,
    SystemAudio,
}
pub fn badge(user: &DeviceUser) -> UsageBadge {
    if user.camera {
        UsageBadge::Camera
    } else if user.microphone {
        UsageBadge::Microphone
    } else {
        UsageBadge::SystemAudio
    }
}
pub fn combined_badge(users: &[DeviceUser]) -> Option<UsageBadge> {
    if users.iter().any(|u| u.camera) {
        Some(UsageBadge::Camera)
    } else if users.iter().any(|u| u.microphone) {
        Some(UsageBadge::Microphone)
    } else if !users.is_empty() {
        Some(UsageBadge::SystemAudio)
    } else {
        None
    }
}
pub fn device_usage_text(user: &DeviceUser) -> String {
    let pattern = match (user.camera, user.microphone, user.system_audio) {
        (true, true, true) => {
            "{name} is using the camera and microphone and recording system audio"
        }
        (true, true, false) => "{name} is using the camera and microphone",
        (true, false, true) => "{name} is using the camera and recording system audio",
        (false, true, true) => "{name} is using the microphone and recording system audio",
        (true, false, false) => "{name} is using the camera",
        (false, true, false) => "{name} is using the microphone",
        _ => "{name} is recording system audio",
    };
    format(&tr(pattern), &[("name", user.name.as_str())])
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsageRow {
    pub icon: String,
    pub text: String,
    pub badge: UsageBadge,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceUsersTile {
    pub names: String,
    pub badge: Option<UsageBadge>,
    pub rows: Vec<UsageRow>,
}
impl DeviceUsersTile {
    pub fn from_users(users: &[DeviceUser]) -> Self {
        Self {
            names: users
                .iter()
                .map(|u| u.name.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            badge: combined_badge(users),
            rows: users
                .iter()
                .map(|u| UsageRow {
                    icon: if u.icon.is_empty() {
                        "application-x-executable".into()
                    } else {
                        u.icon.clone()
                    },
                    text: device_usage_text(u),
                    badge: badge(u),
                })
                .collect(),
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaTile {
    pub title: String,
    pub artist: String,
    pub art_url: String,
    pub playing: bool,
    pub previous: bool,
    pub play_pause: bool,
    pub next: bool,
}
impl MediaTile {
    pub fn from_state(state: &MediaState) -> Self {
        let control = state.has_player && state.can_control;
        Self {
            title: if !state.has_player {
                tr("Not Playing")
            } else if !state.title.is_empty() {
                state.title.clone()
            } else {
                state.identity.clone()
            },
            artist: if state.has_player {
                state.artist.clone()
            } else {
                String::new()
            },
            art_url: if state.has_player {
                state.art_url.clone()
            } else {
                String::new()
            },
            playing: state.playing,
            previous: control && state.can_go_previous,
            next: control && state.can_go_next,
            play_pause: control
                && if state.playing {
                    state.can_pause
                } else {
                    state.can_play
                },
        }
    }
}
