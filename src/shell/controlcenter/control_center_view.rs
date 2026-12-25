// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{
    control_center_services::*,
    level_slider::LevelSlider,
    status_panels::{Detail, ethernet_status},
    tiles::{DeviceUsersTile, MediaTile},
};
use lawn_toolkit::base::{
    event_loop::EventLoop,
    i18n::tr,
    signal::{Signal, Subscription},
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tile {
    Wireless,
    Ethernet,
    Bluetooth,
    DarkMode,
    DoNotDisturb,
    Camera,
    Microphone,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Card {
    pub tile: Tile,
    pub visible: bool,
    pub checked: bool,
    pub status: String,
}
fn on_off(checked: bool) -> String {
    tr(if checked { "On" } else { "Off" })
}
#[derive(Clone, Debug, PartialEq)]
pub struct ViewState {
    pub cards: Vec<Card>,
    pub users: DeviceUsersTile,
    pub users_visible: bool,
    pub media: MediaTile,
    pub brightness_visible: bool,
    pub sound_visible: bool,
    pub volume_icon: &'static str,
}
pub struct ControlCenterView {
    services: Rc<dyn ControlCenterServices>,
    separate: bool,
    dark: Cell<bool>,
    state: RefCell<ViewState>,
    pub brightness: Rc<LevelSlider>,
    pub sound: Rc<LevelSlider>,
    pub changed: Signal<()>,
    pub show_detail: Signal<Detail>,
    _slider_hooks: Vec<Subscription>,
}
impl ControlCenterView {
    pub fn new(
        ev: &Rc<EventLoop>,
        services: Rc<dyn ControlCenterServices>,
        separate: bool,
        dark: bool,
    ) -> Rc<Self> {
        let brightness = LevelSlider::new(ev);
        brightness.set_range(1., 100., 1.);
        brightness.set_line(separate);
        let sound = LevelSlider::new(ev);
        sound.set_range(0., 1., 0.01);
        sound.set_line(separate);
        let s = services.clone();
        let a = brightness
            .moved
            .connect(move |v| s.action(ServiceAction::SetBrightness(v.round() as i32)));
        let s = services.clone();
        let b = sound.moved.connect(move |v| {
            if s.state().audio.has_sink {
                s.action(ServiceAction::SetVolume(v));
                s.action(ServiceAction::SetMuted(v == 0.));
            }
        });
        let this = Rc::new(Self {
            state: RefCell::new(Self::derive(&services.state(), separate, dark)),
            services,
            separate,
            dark: Cell::new(dark),
            brightness,
            sound,
            changed: Default::default(),
            show_detail: Default::default(),
            _slider_hooks: vec![a, b],
        });
        this.refresh(dark);
        this
    }
    fn derive(s: &ServiceState, separate: bool, dark: bool) -> ViewState {
        let wifi = s.network_devices.wifi;
        let bluetooth = s.bluetooth.available;
        let wireless_checked = s.network.wireless_hw_enabled && s.network.wireless_enabled;
        let cards = vec![
            Card {
                tile: Tile::Wireless,
                visible: if separate {
                    s.network.wireless_hw_enabled
                } else {
                    wifi
                },
                checked: wireless_checked,
                status: if !wireless_checked {
                    tr("Off")
                } else if !s.network.wireless_name.is_empty() {
                    s.network.wireless_name.clone()
                } else {
                    tr("On")
                },
            },
            Card {
                tile: Tile::Ethernet,
                visible: !separate
                    && s.network_devices.ethernet != Ethernet::NoCarrier
                    && !(wifi && bluetooth),
                checked: s.network_devices.ethernet == Ethernet::Connected,
                status: ethernet_status(s.network_devices.ethernet),
            },
            Card {
                tile: Tile::Bluetooth,
                visible: bluetooth,
                checked: s.bluetooth.enabled,
                status: on_off(s.bluetooth.enabled),
            },
            Card {
                tile: Tile::DarkMode,
                visible: true,
                checked: dark,
                status: on_off(dark),
            },
            Card {
                tile: Tile::DoNotDisturb,
                visible: true,
                checked: s.do_not_disturb,
                status: on_off(s.do_not_disturb),
            },
            Card {
                tile: Tile::Camera,
                visible: true,
                checked: s.camera_enabled,
                status: on_off(s.camera_enabled),
            },
            Card {
                tile: Tile::Microphone,
                visible: true,
                checked: s.microphone_enabled,
                status: on_off(s.microphone_enabled),
            },
        ];
        ViewState {
            cards,
            users_visible: !s.device_users.is_empty(),
            users: DeviceUsersTile::from_users(&s.device_users),
            media: MediaTile::from_state(&s.media),
            brightness_visible: s.brightness_enabled,
            sound_visible: s.audio.has_sink,
            volume_icon: volume_icon_name(s.audio.has_sink, s.audio.volume),
        }
    }
    pub fn state(&self) -> ViewState {
        self.state.borrow().clone()
    }
    pub fn connection_target(&self) -> f64 {
        if self.separate
            || !self.state.borrow().cards.iter().any(|c| {
                c.visible && matches!(c.tile, Tile::Wireless | Tile::Bluetooth | Tile::Ethernet)
            })
        {
            0.
        } else {
            super::control_center_layout::ROW_STEP
        }
    }
    pub fn layout(
        &self,
        measurements: super::control_center_layout::Measurements,
        connection_extent: f64,
        scale: f64,
    ) -> super::control_center_layout::CenterLayout {
        super::control_center_layout::layout(
            &self.state.borrow(),
            self.separate,
            measurements,
            connection_extent,
            scale,
        )
    }
    pub fn separate(&self) -> bool {
        self.separate
    }
    pub fn refresh(&self, dark: bool) {
        self.dark.set(dark);
        let s = self.services.state();
        let v = Self::derive(&s, self.separate, dark);
        self.brightness.set_enabled(s.brightness_enabled);
        self.brightness.set_value(s.brightness as f64);
        self.sound.set_enabled(s.audio.has_sink);
        self.sound
            .set_value(if s.audio.has_sink { s.audio.volume } else { 0. });
        let changed = *self.state.borrow() != v;
        self.state.replace(v);
        if changed {
            self.changed.emit(());
        }
    }
    pub fn click(&self, tile: Tile) {
        let Some(card) = self
            .state
            .borrow()
            .cards
            .iter()
            .find(|c| c.tile == tile && c.visible)
            .cloned()
        else {
            return;
        };
        let s = self.services.state();
        match tile {
            Tile::Wireless => self
                .services
                .action(ServiceAction::EnableWireless(!card.checked)),
            Tile::Bluetooth => self
                .services
                .action(ServiceAction::SetBluetoothEnabled(!s.bluetooth.enabled)),
            Tile::Ethernet => self.show_detail.emit(Detail::Ethernet),
            Tile::DarkMode => self
                .services
                .action(ServiceAction::SetDarkMode(!self.dark.get())),
            Tile::DoNotDisturb => self
                .services
                .action(ServiceAction::SetDoNotDisturb(!s.do_not_disturb)),
            Tile::Camera => self
                .services
                .action(ServiceAction::SetCameraEnabled(!card.checked)),
            Tile::Microphone => self
                .services
                .action(ServiceAction::SetMicrophoneEnabled(!card.checked)),
        }
    }
    pub fn open_detail(&self, detail: Detail) {
        let tile = match detail {
            Detail::Network => Some(Tile::Wireless),
            Detail::Ethernet => Some(Tile::Ethernet),
            Detail::Bluetooth => Some(Tile::Bluetooth),
            Detail::Volume => None,
            Detail::Battery => return,
        };
        if tile.map_or(self.state.borrow().sound_visible, |t| {
            self.state
                .borrow()
                .cards
                .iter()
                .any(|c| c.tile == t && c.visible)
        }) {
            self.show_detail.emit(detail);
        }
    }
    pub fn media(&self, action: MediaAction) {
        let tile = self.state.borrow().media.clone();
        match action {
            MediaAction::Previous if tile.previous => {
                self.services.action(ServiceAction::Media(action))
            }
            MediaAction::Next if tile.next => self.services.action(ServiceAction::Media(action)),
            MediaAction::Play if tile.play_pause && !tile.playing => {
                self.services.action(ServiceAction::Media(action))
            }
            MediaAction::Pause if tile.play_pause && tile.playing => {
                self.services.action(ServiceAction::Media(action))
            }
            _ => {}
        }
    }
}
