// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
use super::decoration_theme::Theme;
use crate::{
    core::{look::read_look, preferences::preferences_file},
    ipc::local_dispatch::LocalEndpoint,
};
use futures_lite::StreamExt;
use lawn_toolkit::base::{
    dbus::{Connection, Match, MatchRule, PendingCall, Reply},
    dbus_types::Variant,
    event_loop::EventLoop,
    file_watcher::FileWatch,
    settings::Settings,
};
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
};
const SERVICE: &str = "org.cutefish.Services";
const PATH: &str = "/org/cutefish/Services/Appearance";
const INTERFACE: &str = "org.cutefish.Services.Appearance";
pub struct ThemePreferences {
    theme: Rc<Theme>,
    settings: RefCell<Settings>,
    _watch: RefCell<Option<FileWatch>>,
    _signals: RefCell<Vec<Match>>,
    endpoint: RefCell<Option<LocalEndpoint<Self>>>,
    pending: RefCell<Option<PendingCall>>,
    caption_request: Cell<u64>,
    bus: Option<Connection>,
    sender: String,
}
impl ThemePreferences {
    pub fn new(theme: &Rc<Theme>, ev: &Rc<EventLoop>) -> Rc<Self> {
        Self::with_settings(
            theme,
            ev,
            preferences_file("services"),
            Connection::session().ok(),
            SERVICE,
        )
    }
    pub fn with_settings(
        theme: &Rc<Theme>,
        ev: &Rc<EventLoop>,
        path: PathBuf,
        bus: Option<Connection>,
        sender: &str,
    ) -> Rc<Self> {
        let p = Rc::new(Self {
            theme: theme.clone(),
            settings: RefCell::new(Settings::new(path.clone())),
            _watch: Default::default(),
            _signals: Default::default(),
            endpoint: Default::default(),
            pending: Default::default(),
            caption_request: Default::default(),
            bus,
            sender: sender.into(),
        });
        if let Some(d) = path.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let w = Rc::downgrade(&p);
        p._watch.replace(
            FileWatch::file(ev, path, move || {
                if let Some(p) = w.upgrade() {
                    p.reload()
                }
            })
            .ok(),
        );
        if let Some(bus) = &p.bus {
            let endpoint = LocalEndpoint::register(&p, ev);
            let local = endpoint.proxy();
            p.endpoint.replace(Some(endpoint));
            for member in [
                "darkModeChanged",
                "continuousCornersChanged",
                "reduceTransparencyChanged",
                "coloredWindowControlsChanged",
                "accentColorChanged",
                "lookChanged",
                "systemFontPointSizeChanged",
            ] {
                let rule = MatchRule {
                    sender: sender.into(),
                    path: PATH.into(),
                    interface: INTERFACE.into(),
                    member: member.into(),
                    ..Default::default()
                };
                if let Ok(mut stream) = async_io::block_on(bus.subscribe(&rule)) {
                    let local = local.clone();
                    p._signals.borrow_mut().push(bus.spawn(async move {
                        while let Some(Ok(msg)) = stream.next().await {
                            match member {
                                "darkModeChanged"
                                | "continuousCornersChanged"
                                | "reduceTransparencyChanged"
                                | "coloredWindowControlsChanged" => {
                                    let value = msg.body().deserialize::<bool>().unwrap_or(false);
                                    local.post(move |p| match member {
                                        "darkModeChanged" => p.theme.set_dark_mode(value),
                                        "continuousCornersChanged" => {
                                            p.theme.set_continuous_corners(value)
                                        }
                                        "reduceTransparencyChanged" => {
                                            p.theme.set_reduce_transparency(value)
                                        }
                                        _ => p.theme.set_colored_window_controls(value),
                                    });
                                }
                                "accentColorChanged" => {
                                    if let Ok(v) = msg.body().deserialize::<i32>() {
                                        local.post(move |p| p.theme.set_accent_color(v));
                                    }
                                }
                                "lookChanged" => {
                                    if let Ok(v) = msg.body().deserialize::<String>() {
                                        local.post(move |p| p.theme.set_look(read_look(&v)));
                                    }
                                }
                                _ => {
                                    local.post(|p| p.reload_caption_point_size());
                                }
                            }
                        }
                    }));
                }
            }
        }
        p.reload();
        p
    }
    pub fn reload(&self) {
        let (dark, corners, transparency, colored, accent, points, look) = {
            let mut s = self.settings.borrow_mut();
            s.reload();
            (
                s.bool_value("Appearance/DarkMode", false),
                s.bool_value("Appearance/ContinuousCorners", true),
                s.bool_value("Appearance/ReduceTransparency", false),
                s.bool_value("Appearance/ColoredWindowControls", false),
                s.int_value("Appearance/AccentColor", 0) as i32,
                s.double_value("Appearance/FontSize", 9.),
                s.string_value("Appearance/Look", ""),
            )
        };
        self.theme.set_dark_mode(dark);
        self.theme.set_continuous_corners(corners);
        self.theme.set_reduce_transparency(transparency);
        self.theme.set_colored_window_controls(colored);
        self.theme.set_accent_color(accent);
        self.set_caption_point_size(points);
        self.theme.set_look(read_look(&look));
    }
    pub fn set_caption_point_size(&self, v: f64) {
        if v > 0. {
            self.theme.set_caption_point_size(v)
        }
    }
    pub fn reload_caption_point_size(&self) {
        let Some(bus) = &self.bus else {
            return;
        };
        let Some(local) = self.endpoint.borrow().as_ref().map(LocalEndpoint::proxy) else {
            return;
        };
        let request = self.caption_request.get().wrapping_add(1);
        self.caption_request.set(request);
        self.pending.take();
        self.pending.replace(Some(
            bus.proxy(&self.sender, PATH, INTERFACE).get_property_async(
                "systemFontPointSize",
                move |reply: Reply<Variant>| {
                    let v = reply.ok().and_then(|v| {
                        f64::try_from(&v)
                            .ok()
                            .or_else(|| i32::try_from(v).ok().map(f64::from))
                    });
                    local.post(move |p| {
                        if p.caption_request.get() != request {
                            return;
                        }
                        let _done = p.pending.take();
                        if let Some(v) = v {
                            p.set_caption_point_size(v)
                        } else {
                            p.reload()
                        }
                    });
                },
            ),
        ));
    }
}
