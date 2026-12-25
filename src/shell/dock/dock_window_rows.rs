// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Model-to-view portion of source DockWindow::rebuild and layoutItems.
// The native DockIcon view owns paint and retirement; no fake window/buffer.
use super::{
    dock::Dock,
    dock_icon_layout::{DockIconLayout, DockSlotLayout},
    dock_layout_state::DockLayoutState,
    dock_magnification::{DockMagnification, DockMagnifier},
    dock_model::LAUNCHPAD_ID,
    dock_presentation::DockPresentation,
    dock_settings::Direction,
    dock_surface_geometry::{
        DockGlassGeometry, DockStrut, glass_geometry, input_band, primary_geometry, strut,
    },
    dock_window_layout::{
        DockOutput, rest_window_thickness, window_across, window_rect, window_thickness,
    },
    minimized_windows::Entry as MinimizedEntry,
};
use crate::shell::{common::application_badges::ApplicationBadges, shell_data::shell_data_file};
use lawn_toolkit::{
    base::{
        geometry::{Rect, RectF},
        i18n::tr,
        region::Region,
    },
    ui::{bitmap::Bitmap, frame_client::FrameClients, theme::Theme},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum IconKey {
    Application(String),
    Minimized(u64),
    Trash,
}
#[derive(Clone)]
pub struct IconRow {
    pub key: IconKey,
    pub icon_name: String,
    pub force_symbolic: bool,
    pub tooltip: String,
    pub running: bool,
    pub draggable: bool,
    pub count: i64,
    pub thumbnail: Option<Bitmap<'static>>,
    pub aspect: f64,
    pub badge_opacity: f64,
    pub geometry: Option<DockIconLayout>,
    pub enabled: bool,
    pub leaving: bool,
}
impl IconRow {
    fn new(key: IconKey) -> Self {
        Self {
            key,
            icon_name: String::new(),
            force_symbolic: false,
            tooltip: String::new(),
            running: false,
            draggable: false,
            count: 0,
            thumbnail: None,
            aspect: 1.,
            badge_opacity: 1.,
            geometry: None,
            enabled: true,
            leaving: false,
        }
    }
    fn place(&mut self, geometry: DockIconLayout) {
        self.geometry = Some(geometry);
        self.enabled = true;
        self.leaving = false;
    }
    fn leave(&mut self, opacity: f64) {
        self.leaving = true;
        self.enabled = false;
        if let Some(g) = &mut self.geometry {
            g.opacity = opacity;
        }
    }
}
#[derive(Clone)]
pub struct DockWindowGeometry {
    pub window: Rect,
    pub panel: Rect,
    pub drawn_panel: Rect,
    pub primary: Rect,
    pub input: Region,
    pub glass: Option<DockGlassGeometry>,
    pub strut: Option<DockStrut>,
    pub edge_reach: i32,
    pub divider: RectF,
    pub trailing_divider: RectF,
    pub trailing_opacity: f64,
    pub minimize_field: DockMagnification,
}
impl Default for DockWindowGeometry {
    fn default() -> Self {
        Self {
            window: Rect::default(),
            panel: Rect::default(),
            drawn_panel: Rect::default(),
            primary: Rect::default(),
            input: Region::default(),
            glass: None,
            strut: None,
            edge_reach: 0,
            divider: RectF::default(),
            trailing_divider: RectF::default(),
            trailing_opacity: 0.,
            minimize_field: DockMagnification::default(),
        }
    }
}
pub struct DockWindowRows {
    dock: Rc<Dock>,
    badges: Rc<ApplicationBadges>,
    pub applications: Rc<DockPresentation>,
    pub minimized: Rc<DockPresentation>,
    application_icons: BTreeMap<String, IconRow>,
    minimized_icons: BTreeMap<u64, IconRow>,
    minimized_states: BTreeMap<u64, MinimizedEntry>,
    trash: IconRow,
    pub state: DockLayoutState,
    pub magnifier: DockMagnifier,
    pub geometry: DockWindowGeometry,
    window: Rect,
    pixel_ratio: f64,
    pub drop_gap: bool,
    initial_items_ready: bool,
    retired: Vec<IconKey>,
}
impl DockWindowRows {
    pub fn new(dock: Rc<Dock>, badges: Rc<ApplicationBadges>, frames: &FrameClients) -> Self {
        let applications = DockPresentation::new(frames);
        applications.set_opens_for_new_icons(true);
        let minimized = DockPresentation::new(frames);
        let mut trash = IconRow::new(IconKey::Trash);
        trash.tooltip = tr("Trash");
        let initial_items_ready = dock.applications().is_loaded();
        let mut rows = Self {
            dock,
            badges,
            applications,
            minimized,
            application_icons: BTreeMap::new(),
            minimized_icons: BTreeMap::new(),
            minimized_states: BTreeMap::new(),
            trash,
            state: DockLayoutState::default(),
            magnifier: DockMagnifier::default(),
            geometry: DockWindowGeometry::default(),
            window: Rect::default(),
            pixel_ratio: 1.,
            drop_gap: false,
            initial_items_ready,
            retired: vec![],
        };
        rows.rebuild();
        rows
    }
    pub fn mark_initial_items_ready(&mut self) {
        self.initial_items_ready = true;
    }
    pub fn rebuild(&mut self) {
        let items = self.dock.applications().items();
        let mut keys = vec![];
        for item in items {
            keys.push(item.id.clone());
            let icon = self
                .application_icons
                .entry(item.id.clone())
                .or_insert_with(|| IconRow::new(IconKey::Application(item.id.clone())));
            icon.draggable = !item.fixed;
            icon.force_symbolic = item.id == LAUNCHPAD_ID;
            icon.icon_name = if item.id == LAUNCHPAD_ID {
                shell_data_file("launchpad.svg")
                    .to_string_lossy()
                    .into_owned()
            } else if item.missing {
                shell_data_file("application-missing.svg")
                    .to_string_lossy()
                    .into_owned()
            } else if item.icon_name.is_empty() {
                "application-x-desktop".into()
            } else {
                item.icon_name
            };
            icon.tooltip = item.visible_name;
            icon.running = item.running;
            icon.count = self.badges.count(&item.id);
        }
        // Do not remove missing keys until DockPresentation's leaving entry
        // finishes. The original view keeps its last geometry in place.
        self.applications.set_keys(&keys);
        let minimized = self.dock.minimized_windows();
        let mut keys = vec![];
        for (row, entry) in minimized.entries().into_iter().enumerate() {
            let id = entry.id;
            keys.push(id.to_string());
            let icon = self
                .minimized_icons
                .entry(id)
                .or_insert_with(|| IconRow::new(IconKey::Minimized(id)));
            icon.draggable = true;
            let name = minimized.icon_name(row as i32);
            icon.icon_name = if name.is_empty() {
                "application-x-desktop".into()
            } else {
                name
            };
            icon.tooltip = minimized.title(row as i32);
            icon.thumbnail = minimized.thumbnail(row as i32);
            icon.aspect = minimized.aspect(row as i32);
            icon.badge_opacity = if entry.landed { 1. } else { 0. };
            self.minimized_states.insert(id, entry);
        }
        self.minimized.set_keys(&keys);
        self.trash.icon_name = if self.dock.trash().is_empty() {
            "user-trash-empty"
        } else {
            "user-trash-full"
        }
        .into();
    }
    /// Source resize computes real geometry; native ShellWindow applies the returned state.
    pub fn resize(&mut self, output: Option<DockOutput>, theme: &Theme, animate: bool) -> bool {
        let dock = self.dock.clone();
        let settings = dock.settings();
        if !settings.is_ready() {
            return false;
        }
        let Some(output) = output.filter(|output| !output.work_area.is_empty()) else {
            return false;
        };
        let model = dock.applications();
        self.state.update_metrics(
            settings,
            Some(output),
            &self.applications,
            &self.minimized,
            model.count(),
            model.pinned_count(),
            self.dock.minimized_windows().count(),
            self.drop_gap,
            animate,
        );
        self.magnifier.set_enabled(settings.magnification());
        self.pixel_ratio = output.scale;
        self.window = window_rect(
            settings,
            Some(output),
            window_thickness(settings, self.state.metrics, self.state.from_metrics),
        );
        self.state.surface_length = f64::from(if settings.direction() == Direction::Bottom {
            self.window.width()
        } else {
            self.window.height()
        });
        if self.window.is_empty() {
            return false;
        }
        self.layout_items(theme);
        self.geometry.edge_reach = if settings.magnification() {
            window_across(
                settings,
                Some(output),
                rest_window_thickness(self.state.metrics, self.state.from_metrics),
            )
        } else {
            0
        };
        if !self.drop_gap {
            self.geometry.strut = strut(settings, self.state.metrics, true);
        }
        if self.initial_items_ready {
            self.applications.set_animations_enabled(true);
            self.minimized.set_animations_enabled(true);
        }
        true
    }
    pub fn layout_items(&mut self, theme: &Theme) {
        if self.window.is_empty() {
            return;
        }
        self.state
            .update_layout_start(&self.applications, &self.minimized);
        let settings = self.dock.settings();
        let layout = DockSlotLayout::new(
            &self.state,
            settings,
            self.window,
            &self.magnifier,
            self.pixel_ratio,
        );
        let entries = self.applications.entries();
        let staying: BTreeSet<_> = entries
            .iter()
            .filter(|e| !e.leaving)
            .map(|e| e.key.as_str())
            .collect();
        let mut present = BTreeSet::new();
        for entry in &entries {
            let Some(icon) = self.application_icons.get_mut(&entry.key) else {
                continue;
            };
            present.insert(entry.key.clone());
            if entry.leaving {
                if !staying.contains(entry.key.as_str()) {
                    icon.leave(self.applications.appearance(entry));
                    icon.running = false;
                }
            } else {
                icon.place(layout.application(&self.applications, entry));
            }
        }
        self.application_icons.retain(|key, _| {
            if present.contains(key) {
                true
            } else {
                self.retired.push(IconKey::Application(key.clone()));
                false
            }
        });
        let entries = self.minimized.entries();
        let staying: BTreeSet<_> = entries
            .iter()
            .filter(|e| !e.leaving)
            .map(|e| e.key.as_str())
            .collect();
        let mut present = BTreeSet::new();
        for entry in &entries {
            let Ok(id) = entry.key.parse::<u64>() else {
                continue;
            };
            let Some(icon) = self.minimized_icons.get_mut(&id) else {
                continue;
            };
            present.insert(id);
            let state = self.minimized_states.get(&id);
            let landed = state.is_none_or(|s| s.landed);
            if entry.leaving {
                if !staying.contains(entry.key.as_str()) {
                    icon.leave(if landed {
                        self.minimized.appearance(entry)
                    } else {
                        0.
                    });
                }
            } else {
                icon.place(layout.minimized(
                    &self.applications,
                    &self.minimized,
                    entry,
                    landed,
                    state.is_some_and(|s| s.flown_in),
                ));
            }
        }
        self.minimized_icons.retain(|id, _| {
            if present.contains(id) {
                true
            } else {
                self.retired.push(IconKey::Minimized(*id));
                self.minimized_states.remove(id);
                false
            }
        });
        self.trash
            .place(layout.trash(&self.applications, &self.minimized));
        let (divider, trailing_divider, trailing_opacity) = layout.dividers(&self.applications);
        let rest = layout.panel;
        let drawn = layout.drawn_panel;
        self.geometry = DockWindowGeometry {
            window: self.window,
            panel: rest,
            drawn_panel: drawn,
            primary: primary_geometry(rest, self.window),
            input: input_band(
                settings,
                rest,
                self.window,
                self.state.metrics,
                self.magnifier.is_tracking() || self.magnifier.is_held(),
            ),
            glass: glass_geometry(settings, theme, rest, drawn, self.state.metrics),
            divider,
            trailing_divider,
            trailing_opacity,
            minimize_field: layout.field,
            strut: self.geometry.strut,
            edge_reach: self.geometry.edge_reach,
        };
    }
    pub fn application_icon(&self, id: &str) -> Option<&IconRow> {
        self.application_icons.get(id)
    }
    pub fn minimized_icon(&self, id: u64) -> Option<&IconRow> {
        self.minimized_icons.get(&id)
    }
    pub fn trash_icon(&self) -> &IconRow {
        &self.trash
    }
    pub fn take_retired(&mut self) -> Vec<IconKey> {
        std::mem::take(&mut self.retired)
    }
}
