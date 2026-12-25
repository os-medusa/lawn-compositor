// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source shell/wallpaper/wallpaper.cpp followAppearance/reloadAppearance.
// Wire contract from Cutefish Framework clients/appearance/appearance.cpp
// at 9c61873bfd63350b4d37955f367f7a102866e289 (BSD-3-Clause).
use super::wallpaper::Wallpaper;
use crate::ipc::local_dispatch::LocalEndpoint;
use futures_lite::StreamExt;
use lawn_toolkit::{
    base::{
        dbus::{Connection, Slot},
        dbus_types::VariantMap,
        event_loop::EventLoop,
    },
    ui::appearance::{INTERFACE, PATH, SERVICE},
};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};

// Framework Appearance::changed is emitted after any of these notifications
// (wallpaperFolderImagesChanged emits its own separate signal, not changed).
const RELOAD_SIGNALS: &[&str] = &[
    "darkModeChanged",
    "darkModeScheduleChanged",
    "wallpaperChanged",
    "userWallpapersChanged",
    "wallpaperFoldersChanged",
    "continuousCornersChanged",
    "reduceTransparencyChanged",
    "coloredWindowControlsChanged",
    "accentColorChanged",
    "backgroundTypeChanged",
    "backgroundColorChanged",
    "cursorThemeChanged",
    "cursorSizeChanged",
    "iconThemeChanged",
    "systemFontPointSizeChanged",
    "systemFontChanged",
];

pub(super) struct AppearanceTransport {
    wallpaper: Weak<Wallpaper>,
    bus: Connection,
    endpoint: RefCell<Option<LocalEndpoint<Self>>>,
    owner: RefCell<String>,
    owner_watch: RefCell<Slot>,
    signals: RefCell<Slot>,
    pending: RefCell<Slot>,
    generation: Cell<u64>,
    available: Cell<bool>,
}
impl AppearanceTransport {
    pub(super) fn new(wallpaper: Weak<Wallpaper>, ev: &Rc<EventLoop>, bus: Connection) -> Rc<Self> {
        let a = Rc::new(Self {
            wallpaper,
            bus,
            endpoint: Default::default(),
            owner: Default::default(),
            owner_watch: Default::default(),
            signals: Default::default(),
            pending: Default::default(),
            generation: Cell::default(),
            available: Cell::default(),
        });
        a.endpoint.replace(Some(LocalEndpoint::register(&a, ev)));
        // Source Framework reads once before the wallpaper uses the values.
        // No ambient connection is opened: the caller already owns this bus.
        let initial = async_io::block_on(a.bus.proxy(SERVICE, PATH, INTERFACE).get_all());
        a.apply(initial.ok());
        let local = a.endpoint.borrow().as_ref().unwrap().proxy();
        if let Ok(watch) = async_io::block_on(a.bus.watch_name(SERVICE, move |owner| {
            let owner = owner.to_owned();
            local.post(move |a| a.owner_changed(owner));
        })) {
            drop(a.owner_watch.replace(watch));
        }
        a
    }
    fn apply(&self, reply: Option<VariantMap>) {
        let Some(wallpaper) = self.wallpaper.upgrade() else {
            return;
        };
        if let Some(properties) = reply {
            let kind = properties
                .get("backgroundType")
                .and_then(|v| i32::try_from(v).ok())
                .unwrap_or(0);
            let path = properties
                .get("wallpaper")
                .and_then(|v| <&str>::try_from(v).ok())
                .unwrap_or("");
            let color = properties
                .get("backgroundColor")
                .and_then(|v| <&str>::try_from(v).ok())
                .unwrap_or("");
            self.available.set(true);
            wallpaper.apply_appearance_properties(kind, path, color);
        } else if !self.available.get() {
            // Source initial failure falls back to services.conf. Once a
            // background is present, even service disappearance preserves it.
            wallpaper.appearance_unavailable();
        }
    }
    fn next_generation(&self) -> u64 {
        let g = self.generation.get().wrapping_add(1);
        self.generation.set(g);
        g
    }
    fn owner_changed(&self, owner: String) {
        let changed = *self.owner.borrow() != owner;
        if changed {
            self.next_generation();
            self.pending.borrow_mut().reset();
            self.signals.borrow_mut().reset();
            self.owner.replace(owner.clone());
        }
        if owner.is_empty() {
            self.available.set(false);
            if let Some(wallpaper) = self.wallpaper.upgrade() {
                wallpaper.appearance_unavailable();
            }
            return;
        }
        if changed || self.signals.borrow().is_null() {
            // Subscribe to the resolved unique owner, not arbitrary peers
            // using this interface/path. Install before refreshing so any
            // startup notification supersedes an outstanding GetAll.
            let proxy = self.bus.proxy(&owner, PATH, INTERFACE);
            if let Ok(mut signals) = async_io::block_on(proxy.signals(None)) {
                let local = self.endpoint.borrow().as_ref().unwrap().proxy();
                let signal_owner = owner.clone();
                let slot = self.bus.spawn(async move {
                    while let Some(message) = signals.next().await {
                        if message
                            .header()
                            .member()
                            .is_some_and(|m| RELOAD_SIGNALS.contains(&m.as_str()))
                        {
                            let owner = signal_owner.clone();
                            local.post(move |a| {
                                if *a.owner.borrow() == owner {
                                    a.reload();
                                }
                            });
                        }
                    }
                });
                drop(self.signals.replace(slot));
            }
        }
        self.reload();
    }
    fn reload(&self) {
        let owner = self.owner.borrow().clone();
        if owner.is_empty() {
            return;
        }
        let generation = self.next_generation();
        self.pending.borrow_mut().reset();
        let proxy = self.bus.proxy(&owner, PATH, INTERFACE);
        let local = self.endpoint.borrow().as_ref().unwrap().proxy();
        let slot = self.bus.spawn(async move {
            let reply = proxy.get_all().await.ok();
            local.post(move |a| {
                if a.generation.get() == generation && *a.owner.borrow() == owner {
                    a.apply(reply);
                }
            });
        });
        drop(self.pending.replace(slot));
    }
}
