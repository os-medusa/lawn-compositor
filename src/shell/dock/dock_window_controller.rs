// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source DockWindow model/settings subscriptions and MagnificationFrames.
// The actual native host owns the supplied per-window FrameClients and paints
// its views from these source layout updates.
use super::{
    dock::Dock,
    dock_settings::Direction,
    dock_window_layout::DockOutput,
    dock_window_rows::{DockWindowGeometry, DockWindowRows, IconKey, IconRow},
};
use crate::shell::common::application_badges::ApplicationBadges;
use lawn_toolkit::{
    base::{
        geometry::{PointF, Rect},
        signal::{Signal, Subscription},
    },
    ui::{
        frame_client::{FrameClient, FrameClientHandle, FrameClients, FrameControl},
        theme::Theme,
    },
};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};

const REBUILD: u8 = 1;
const RESIZE: u8 = 2;
const RESIZE_INSTANT: u8 = 4;
const LAYOUT: u8 = 8;
struct MagnificationFrames(Weak<DockWindowController>);
impl FrameClient for MagnificationFrames {
    fn tick(&self, frame_time_ns: u64, control: &FrameControl) {
        let Some(owner) = self.0.upgrade() else {
            control.stop_ticking();
            return;
        };
        let moving = {
            let mut rows = owner.rows.borrow_mut();
            rows.magnifier.advance(frame_time_ns as f64 / 1e6);
            let moving = rows.magnifier.is_moving();
            if !moving {
                rows.magnifier.stop();
            }
            moving
        };
        owner.request(LAYOUT);
        if !moving {
            control.stop_ticking();
        }
    }
}
pub struct DockWindowController {
    dock: Rc<Dock>,
    rows: RefCell<DockWindowRows>,
    output: Cell<Option<DockOutput>>,
    theme: RefCell<Theme>,
    handling: Cell<bool>,
    pending: Cell<u8>,
    announced: Cell<Rect>,
    magnification_frame: FrameClientHandle,
    subscriptions: RefCell<Vec<Subscription>>,
    pub changed: Signal<()>,
}
impl DockWindowController {
    pub fn new(
        dock: Rc<Dock>,
        badges: Rc<ApplicationBadges>,
        frames: &FrameClients,
        theme: Theme,
    ) -> Rc<Self> {
        let rows = DockWindowRows::new(dock.clone(), badges.clone(), frames);
        let owner = Rc::new_cyclic(|weak| Self {
            dock,
            rows: RefCell::new(rows),
            output: Cell::new(None),
            theme: RefCell::new(theme),
            handling: Cell::new(false),
            pending: Cell::new(0),
            announced: Cell::new(Rect::default()),
            magnification_frame: frames.add(MagnificationFrames(weak.clone())),
            subscriptions: RefCell::default(),
            changed: Signal::default(),
        });
        let presentations = {
            let rows = owner.rows.borrow();
            [rows.applications.clone(), rows.minimized.clone()]
        };
        for presentation in presentations {
            let weak = Rc::downgrade(&owner);
            presentation.set_on_changed(move || {
                if let Some(o) = weak.upgrade() {
                    o.request(LAYOUT);
                }
            });
        }
        let weak = Rc::downgrade(&owner);
        owner.dock.set_primary_geometry(Some(Rc::new(move || {
            weak.upgrade()
                .map_or(Rect::default(), |o| o.announced.get())
        })));
        let weak = Rc::downgrade(&owner);
        owner.dock.minimized_windows().set_on_restore(move |_| {
            if let Some(o) = weak.upgrade() {
                o.rows.borrow().minimized.set_next_change(600.);
            }
        });
        for model in [
            &owner.dock.applications().signals,
            &owner.dock.minimized_windows().signals,
        ] {
            for signal in [&model.rows_inserted, &model.rows_removed, &model.row_moved] {
                let weak = Rc::downgrade(&owner);
                owner
                    .subscriptions
                    .borrow_mut()
                    .push(signal.connect(move |_| {
                        if let Some(o) = weak.upgrade() {
                            o.request(REBUILD | RESIZE);
                        }
                    }));
            }
            let weak = Rc::downgrade(&owner);
            owner
                .subscriptions
                .borrow_mut()
                .push(model.data_changed.connect(move |_| {
                    if let Some(o) = weak.upgrade() {
                        o.request(REBUILD | LAYOUT);
                    }
                }));
            let weak = Rc::downgrade(&owner);
            owner
                .subscriptions
                .borrow_mut()
                .push(model.model_reset.connect(move |_| {
                    if let Some(o) = weak.upgrade() {
                        o.request(REBUILD | RESIZE);
                    }
                }));
        }
        let weak = Rc::downgrade(&owner);
        owner
            .subscriptions
            .borrow_mut()
            .push(
                owner
                    .dock
                    .applications()
                    .sections_changed
                    .connect(move |_| {
                        if let Some(o) = weak.upgrade() {
                            o.request(REBUILD | RESIZE);
                        }
                    }),
            );
        let weak = Rc::downgrade(&owner);
        owner
            .subscriptions
            .borrow_mut()
            .push(owner.dock.applications().loaded_signal.connect(move |_| {
                if let Some(o) = weak.upgrade() {
                    o.rows.borrow_mut().mark_initial_items_ready();
                    o.request(REBUILD | RESIZE_INSTANT);
                }
            }));
        let settings = owner.dock.settings();
        for signal in [
            &settings.ready_signal,
            &settings.icon_size_changed,
            &settings.direction_changed,
            &settings.visibility_changed,
            &settings.style_changed,
            &settings.magnified_icon_size_changed,
        ] {
            let weak = Rc::downgrade(&owner);
            owner
                .subscriptions
                .borrow_mut()
                .push(signal.connect(move |_| {
                    if let Some(o) = weak.upgrade() {
                        o.request(RESIZE_INSTANT);
                    }
                }));
        }
        let weak = Rc::downgrade(&owner);
        owner
            .subscriptions
            .borrow_mut()
            .push(settings.glass_tint_changed.connect(move |_| {
                if let Some(o) = weak.upgrade() {
                    o.request(LAYOUT);
                }
            }));
        let weak = Rc::downgrade(&owner);
        owner
            .subscriptions
            .borrow_mut()
            .push(badges.changed.connect(move |_| {
                if let Some(o) = weak.upgrade() {
                    o.request(REBUILD | LAYOUT);
                }
            }));
        let weak = Rc::downgrade(&owner);
        owner
            .subscriptions
            .borrow_mut()
            .push(owner.dock.trash().empty_changed.connect(move |_| {
                if let Some(o) = weak.upgrade() {
                    o.request(REBUILD | LAYOUT);
                }
            }));
        owner
    }
    // Model emits synchronously; a presentation update may signal while the
    // layout is borrowed. Coalesce only that nested action, drain before
    // returning to the caller/host's current frame rather than starting a timer.
    fn request(&self, request: u8) {
        self.pending.set(self.pending.get() | request);
        if self.handling.replace(true) {
            return;
        }
        while self.pending.get() != 0 {
            let bits = self.pending.replace(0);
            let theme = self.theme.borrow();
            let mut rows = self.rows.borrow_mut();
            if bits & REBUILD != 0 {
                rows.rebuild();
            }
            if bits & (RESIZE | RESIZE_INSTANT) != 0 {
                rows.resize(self.output.get(), &theme, bits & RESIZE_INSTANT == 0);
            } else if bits & LAYOUT != 0 {
                rows.layout_items(&theme);
            }
            let primary = rows.geometry.primary;
            let gap = rows.drop_gap;
            drop(rows);
            drop(theme);
            if !gap && self.announced.replace(primary) != primary {
                self.dock.notify_primary_geometry_changed();
            }
            self.changed.emit(());
        }
        self.handling.set(false);
    }
    pub fn set_output(&self, output: Option<DockOutput>) {
        self.output.set(output);
        self.request(RESIZE_INSTANT);
    }
    pub fn set_theme(&self, theme: Theme) {
        self.theme.replace(theme.clone());
        self.dock.applications().on_theme_changed(theme);
        self.request(REBUILD | LAYOUT);
    }
    pub fn geometry(&self) -> DockWindowGeometry {
        self.rows.borrow().geometry.clone()
    }
    pub fn application_icon(&self, id: &str) -> Option<IconRow> {
        self.rows.borrow().application_icon(id).cloned()
    }
    pub fn minimized_icon(&self, id: u64) -> Option<IconRow> {
        self.rows.borrow().minimized_icon(id).cloned()
    }
    pub fn trash_icon(&self) -> IconRow {
        self.rows.borrow().trash_icon().clone()
    }
    pub fn take_retired(&self) -> Vec<IconKey> {
        self.rows.borrow_mut().take_retired()
    }
    pub fn pointer_moved(&self, position: PointF, touch_screen: bool) {
        if touch_screen {
            self.pointer_left();
            return;
        }
        let along = if self.dock.settings().direction() == Direction::Bottom {
            position.x
        } else {
            position.y
        };
        let moved = self.rows.borrow_mut().magnifier.track(along);
        if moved {
            self.request(LAYOUT);
            self.magnification_frame.start_ticking();
        }
    }
    pub fn pointer_left(&self) {
        let changed = self.rows.borrow_mut().magnifier.leave();
        if changed {
            self.request(LAYOUT);
            self.magnification_frame.start_ticking();
        }
    }
    pub fn set_drop_gap(&self, gap: bool) {
        self.rows.borrow_mut().drop_gap = gap;
        self.request(RESIZE);
    }
}
impl Drop for DockWindowController {
    fn drop(&mut self) {
        self.dock.set_primary_geometry(None);
    }
}
