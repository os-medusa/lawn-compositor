// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{
    control_center_services::*,
    control_center_view::ControlCenterView,
    status_panels::{Detail, StatusPanel},
};
use crate::core::look::{ModulesStyle, ShellStyle};
use lawn_toolkit::base::{
    event_loop::EventLoop,
    geometry::{Rect, Size},
    signal::{Signal, Subscription},
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::{Rc, Weak},
};
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Panel {
    ControlCenter,
    Network,
    Bluetooth,
    Volume,
    Battery,
    NotificationCenter,
}
fn detail(panel: Panel) -> Option<Detail> {
    match panel {
        Panel::Network => Some(Detail::Network),
        Panel::Bluetooth => Some(Detail::Bluetooth),
        Panel::Volume => Some(Detail::Volume),
        Panel::Battery => Some(Detail::Battery),
        _ => None,
    }
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Indicators {
    pub audio: Audio,
    pub network: Network,
    pub bluetooth: Bluetooth,
}
/// Geometry is in global logical coordinates. Use the source measurements
/// supplied by the existing host, never substitute a new text renderer.
pub fn status_panel_geometry(bar: Rect, anchor: Rect, area: Rect, width: i32, margin: i32) -> Rect {
    let height = (area.height() - 2 * margin).max(0);
    let position_x = bar.x() + anchor.x() + 3;
    let position_y = bar.y() + anchor.y() + anchor.height();
    Rect::new(
        (area.x() + margin).max(position_x.min(area.x() + area.width() - width - margin)),
        (area.y() + margin)
            .max((position_y + margin).min(area.y() + area.height() - height - margin)),
        width,
        height,
    )
}
pub fn center_frame(bar: Rect, anchor: Rect, screen: Rect, size: Size, margin: i32) -> Rect {
    let right = screen.x() + screen.width() - size.width - margin;
    Rect::new(
        (screen.x() + margin).max((bar.x() + anchor.x() + 3).min(right)),
        screen.y() + 32 + margin,
        size.width,
        size.height,
    )
}
pub fn whole_at(scale: f64, length: f64) -> f64 {
    let mut whole = length.max(0.).floor();
    for _ in 0..120 {
        if whole <= 0. || (whole * scale - (whole * scale).round()).abs() <= 0.001 {
            break;
        }
        whole -= 1.;
    }
    whole
}
struct OpenStatus {
    status: Rc<StatusPanel>,
    _close: Subscription,
}
struct OpenCenter {
    view: Rc<ControlCenterView>,
    page: Option<OpenStatus>,
    _detail: Subscription,
}
/// The shell host owns actual embedded surfaces and presentation transitions.
/// Model signals are emitted after mutations, so the host can fit, update or
/// hide its popup without relying on any custom renderer here.
pub struct ControlCenter {
    ev: Rc<EventLoop>,
    services: Rc<dyn ControlCenterServices>,
    style: RefCell<ShellStyle>,
    dark: Cell<bool>,
    center: RefCell<Option<OpenCenter>>,
    panels: RefCell<BTreeMap<Panel, OpenStatus>>,
    indicators: RefCell<Indicators>,
    subscriptions: RefCell<Vec<Subscription>>,
    this: Weak<Self>,
    pub changed: Signal<()>,
    pub panels_changed: Signal<()>,
    pub content_changed: Signal<()>,
    pub vpn_failed: Signal<(String, String)>,
}
impl ControlCenter {
    pub fn new(
        ev: &Rc<EventLoop>,
        services: Rc<dyn ControlCenterServices>,
        style: ShellStyle,
        dark: bool,
    ) -> Rc<Self> {
        let this = Rc::new_cyclic(|w| Self {
            ev: ev.clone(),
            services: services.clone(),
            style: RefCell::new(style),
            dark: Cell::new(dark),
            center: Default::default(),
            panels: Default::default(),
            indicators: RefCell::new(Self::read_indicators(&services.state())),
            subscriptions: Default::default(),
            this: w.clone(),
            changed: Default::default(),
            panels_changed: Default::default(),
            content_changed: Default::default(),
            vpn_failed: Default::default(),
        });
        let weak = Rc::downgrade(&this);
        let changed = services.changed().connect(move |_| {
            if let Some(c) = weak.upgrade() {
                c.refresh();
            }
        });
        let weak = Rc::downgrade(&this);
        let vpn = services.vpn_failed().connect(move |e| {
            if let Some(c) = weak.upgrade() {
                c.vpn_failed.emit(e);
            }
        });
        this.subscriptions.borrow_mut().extend([changed, vpn]);
        this
    }
    fn read_indicators(s: &ServiceState) -> Indicators {
        Indicators {
            audio: s.audio.clone(),
            network: s.network.clone(),
            bluetooth: s.bluetooth,
        }
    }
    pub fn indicators(&self) -> Indicators {
        self.indicators.borrow().clone()
    }
    pub fn has_panel(&self, panel: Panel) -> bool {
        panel != Panel::NotificationCenter
    }
    pub fn is_open(&self, panel: Panel) -> bool {
        if panel == Panel::ControlCenter {
            self.center.borrow().is_some()
        } else {
            self.panels.borrow().contains_key(&panel)
        }
    }
    pub fn view(&self) -> Option<Rc<ControlCenterView>> {
        self.center.borrow().as_ref().map(|c| c.view.clone())
    }
    pub fn status(&self, panel: Panel) -> Option<Rc<StatusPanel>> {
        if panel == Panel::ControlCenter {
            self.center
                .borrow()
                .as_ref()
                .and_then(|c| c.page.as_ref().map(|p| p.status.clone()))
        } else {
            self.panels.borrow().get(&panel).map(|s| s.status.clone())
        }
    }
    fn make_status(&self, panel: Panel, detail: Detail) -> OpenStatus {
        let status = StatusPanel::new(&self.ev, detail, self.services.clone());
        let weak = self.this.clone();
        let close = status.close_requested.connect(move |_| {
            if let Some(c) = weak.upgrade() {
                c.close(panel);
            }
        });
        OpenStatus {
            status,
            _close: close,
        }
    }
    pub fn open(&self, panel: Panel) {
        if !self.has_panel(panel) {
            return;
        }
        if self.is_open(panel) {
            self.close(panel);
        }
        if panel == Panel::ControlCenter {
            let view = ControlCenterView::new(
                &self.ev,
                self.services.clone(),
                self.style.borrow().control_center.modules == ModulesStyle::Separate,
                self.dark.get(),
            );
            let weak = self.this.clone();
            let hook = view.show_detail.connect(move |detail| {
                if let Some(c) = weak.upgrade() {
                    c.show_detail(detail);
                }
            });
            self.center.replace(Some(OpenCenter {
                view,
                page: None,
                _detail: hook,
            }));
        } else if let Some(detail) = detail(panel) {
            let status = self.make_status(panel, detail);
            let opened = status.status.clone();
            self.panels.borrow_mut().insert(panel, status);
            opened.opened();
        }
        self.panels_changed.emit(());
    }
    pub fn show_detail(&self, detail: Detail) {
        if self.center.borrow().is_none() {
            return;
        }
        let next = self.make_status(Panel::ControlCenter, detail);
        let opened = next.status.clone();
        let old = self
            .center
            .borrow_mut()
            .as_mut()
            .unwrap()
            .page
            .replace(next);
        if let Some(old) = old {
            old.status.set_shown(false);
        }
        opened.opened();
        self.content_changed.emit(());
    }
    pub fn escape(&self, panel: Panel) {
        if panel == Panel::ControlCenter {
            let old = self
                .center
                .borrow_mut()
                .as_mut()
                .and_then(|c| c.page.take());
            if let Some(old) = old {
                old.status.set_shown(false);
                self.content_changed.emit(());
                return;
            }
        }
        self.close(panel);
    }
    pub fn close(&self, panel: Panel) {
        let removed = if panel == Panel::ControlCenter {
            self.center.take().is_some_and(|c| {
                if let Some(page) = &c.page {
                    page.status.set_shown(false);
                }
                c.view.brightness.cancel_press();
                c.view.sound.cancel_press();
                true
            })
        } else {
            self.panels.borrow_mut().remove(&panel).is_some_and(|p| {
                p.status.set_shown(false);
                true
            })
        };
        if removed {
            self.panels_changed.emit(());
        }
    }
    pub fn close_panels(&self) {
        for p in [
            Panel::ControlCenter,
            Panel::Network,
            Panel::Bluetooth,
            Panel::Volume,
            Panel::Battery,
        ] {
            self.close(p);
        }
    }
    pub fn set_style(&self, style: ShellStyle) {
        let close = {
            let old = self.style.borrow();
            old.menubar_panel.radius != style.menubar_panel.radius
                || old.control_center.radius != style.control_center.radius
                || old.control_center.modules != style.control_center.modules
                || old.control_center.appearance != style.control_center.appearance
                || old.control_center.icons_directory != style.control_center.icons_directory
        };
        self.style.replace(style);
        if close {
            self.close_panels();
        } else {
            self.content_changed.emit(());
        }
    }
    pub fn set_dark(&self, dark: bool) {
        self.dark.set(dark);
        self.refresh();
    }
    pub fn refresh(&self) {
        if let Some(view) = self.view() {
            view.refresh(self.dark.get());
        }
        let mut statuses = self
            .panels
            .borrow()
            .values()
            .map(|p| p.status.clone())
            .collect::<Vec<_>>();
        if let Some(page) = self.status(Panel::ControlCenter) {
            statuses.push(page);
        }
        for s in statuses {
            s.refresh();
        }
        let state = Self::read_indicators(&self.services.state());
        let changed = *self.indicators.borrow() != state;
        self.indicators.replace(state);
        if changed {
            self.changed.emit(());
        }
        self.content_changed.emit(());
    }
}
