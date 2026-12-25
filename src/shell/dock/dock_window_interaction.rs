// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! Host-independent portions of dock_window_interaction.cpp. Retains the
//! original menu data and drop rules; native pointer/drag, material and
//! shell-window owner still provide actual visual events.
use super::{
    dock_model::{DockItem, LAUNCHPAD_ID, WindowInfo},
    dock_settings::Direction,
    dock_window_rows::IconKey,
};
use crate::compositor::menu_model::{MenuModel, MenuToggle, plain_menu_label};
use lawn_toolkit::base::{
    event_loop::EventLoop,
    geometry::{PointF, Rect, SizeF},
    i18n::tr,
    signal::{Signal, Subscription},
    timer::Timer,
    url,
};
use lawn_toolkit::ui::bubble_shape::Edge;
use std::{
    cell::RefCell,
    collections::BTreeSet,
    path::PathBuf,
    rc::{Rc, Weak},
    time::Duration,
};
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    ActivateWindow(u64),
    Foreign(i32),
    SetPinned(bool),
    NewInstance,
    Quit,
    Restore(u64),
    Close(u64),
    OpenTrash,
    EmptyTrash,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuRow {
    Item {
        label: String,
        action: Action,
        enabled: bool,
        checked: Option<bool>,
        maximum_width: Option<i32>,
    },
    Submenu {
        label: String,
        rows: Vec<MenuRow>,
    },
    Separator,
}
fn row(label: &str, action: Action) -> MenuRow {
    MenuRow::Item {
        label: tr(label),
        action,
        enabled: true,
        checked: None,
        maximum_width: None,
    }
}
fn foreign_rows(model: &dyn MenuModel, id: i32, visiting: &mut BTreeSet<i32>) -> Vec<MenuRow> {
    if visiting.len() >= 64 || !visiting.insert(id) {
        return vec![];
    }
    let mut rows = vec![];
    let mut pending = false;
    if let Some(item) = model.item(id) {
        for child in item.children {
            let Some(entry) = model.item(child) else {
                continue;
            };
            if !entry.visible {
                continue;
            }
            if entry.separator {
                pending = !rows.is_empty();
                continue;
            }
            if std::mem::take(&mut pending) {
                rows.push(MenuRow::Separator);
            }
            let label = plain_menu_label(&entry.label);
            if entry.has_submenu {
                rows.push(MenuRow::Submenu {
                    label,
                    rows: foreign_rows(model, child, visiting),
                });
            } else {
                rows.push(MenuRow::Item {
                    label,
                    action: Action::Foreign(child),
                    enabled: entry.enabled,
                    checked: (entry.toggle != MenuToggle::None).then_some(entry.toggle_state == 1),
                    maximum_width: None,
                });
            }
        }
    }
    visiting.remove(&id);
    rows
}
pub struct DockMenu {
    pub entries: Vec<MenuRow>,
    model: Option<Weak<dyn MenuModel>>,
}
impl DockMenu {
    pub fn application(
        item: &DockItem,
        windows: &[WindowInfo],
        client_menu: Option<&Rc<dyn MenuModel>>,
    ) -> Option<Self> {
        if item.id == LAUNCHPAD_ID {
            return None;
        }
        let mut entries = vec![];
        for w in windows {
            entries.push(MenuRow::Item {
                label: if w.title.is_empty() {
                    item.visible_name.clone()
                } else {
                    w.title.clone()
                },
                action: Action::ActivateWindow(w.id),
                enabled: true,
                checked: Some(w.active),
                maximum_width: Some(320),
            });
        }
        if !entries.is_empty() {
            entries.push(MenuRow::Separator);
        }
        let model = if item.running { client_menu } else { None };
        if let Some(model) = model {
            let rows = foreign_rows(model.as_ref(), 0, &mut BTreeSet::new());
            if !rows.is_empty() {
                entries.extend(rows);
                entries.push(MenuRow::Separator);
            }
        }
        if item.pinnable() || (item.missing && item.is_pinned) {
            entries.push(row(
                if item.is_pinned {
                    "Remove from Dock"
                } else {
                    "Keep in Dock"
                },
                Action::SetPinned(!item.is_pinned),
            ));
        }
        entries.push(if item.running {
            row("Quit", Action::Quit)
        } else {
            row("Open", Action::NewInstance)
        });
        Some(Self {
            entries,
            model: model.map(Rc::downgrade),
        })
    }
    pub fn minimized(window: u64) -> Self {
        Self {
            entries: vec![
                row("Restore", Action::Restore(window)),
                row("Close", Action::Close(window)),
            ],
            model: None,
        }
    }
    pub fn trash(empty: bool) -> Self {
        let mut entries = vec![row("Open", Action::OpenTrash)];
        if !empty {
            entries.push(row("Empty Trash", Action::EmptyTrash));
        }
        Self {
            entries,
            model: None,
        }
    }
    pub fn activate_foreign(&self, id: i32) -> bool {
        fn allows(rows: &[MenuRow], id: i32) -> bool {
            rows.iter().any(|r| match r {
                MenuRow::Item {
                    action: Action::Foreign(x),
                    enabled: true,
                    ..
                } => *x == id,
                MenuRow::Submenu { rows, .. } => allows(rows, id),
                _ => false,
            })
        }
        if !allows(&self.entries, id) {
            return false;
        }
        let Some(model) = self.model.as_ref().and_then(Weak::upgrade) else {
            return false;
        };
        model.activate(id);
        true
    }
}
pub struct MenuPrepare {
    timer: Rc<Timer>,
    active: RefCell<Option<(String, Subscription)>>,
    pub ready: Signal<String>,
}
impl MenuPrepare {
    pub fn new(ev: &Rc<EventLoop>) -> Rc<Self> {
        let a = Rc::new(Self {
            timer: Timer::new(ev),
            active: Default::default(),
            ready: Default::default(),
        });
        a.timer.set_single_shot(true);
        let w = Rc::downgrade(&a);
        a.timer.on_timeout(move |_| {
            if let Some(a) = w.upgrade() {
                a.complete();
            }
        });
        a
    }
    pub fn prepare(self: &Rc<Self>, id: &str, model: &Rc<dyn MenuModel>) {
        self.cancel();
        let w = Rc::downgrade(self);
        let sub = model.signals().menu_updated.connect(move |id| {
            if id == 0
                && let Some(a) = w.upgrade()
            {
                a.complete();
            }
        });
        self.active.replace(Some((id.into(), sub)));
        let _ = self.timer.start_with(Duration::from_millis(150));
        model.prepare(0);
    }
    fn complete(&self) {
        self.timer.stop();
        if let Some((id, _sub)) = self.active.take() {
            self.ready.emit(id);
        }
    }
    pub fn cancel(&self) {
        self.timer.stop();
        self.active.take();
    }
}
pub const MENU_ARROW_WIDTH: f64 = 14.;
pub const MENU_ARROW_LENGTH: f64 = 8.;
pub fn menu_geometry(
    direction: Direction,
    icon_start: PointF,
    icon_size: SizeF,
    menu_size: SizeF,
    far_side: f64,
    minimum_edge_length: f64,
    gap: f64,
) -> (Edge, PointF, PointF) {
    let centre = PointF::new(
        icon_start.x + icon_size.width / 2.,
        icon_start.y + icon_size.height / 2.,
    );
    let (mut origin, edge) = match direction {
        Direction::Left => (
            PointF::new(far_side + gap, centre.y - menu_size.height / 2.),
            Edge::Left,
        ),
        Direction::Right => (
            PointF::new(
                far_side - menu_size.width - gap,
                centre.y - menu_size.height / 2.,
            ),
            Edge::Right,
        ),
        _ => (
            PointF::new(
                centre.x - menu_size.width / 2.,
                far_side - menu_size.height - gap,
            ),
            Edge::Bottom,
        ),
    };
    let inset = minimum_edge_length / 2.;
    if direction == Direction::Bottom {
        origin.x = icon_start.x.min(centre.x - inset);
    } else {
        origin.y = icon_start.y.min(centre.y - inset);
    }
    (
        edge,
        centre,
        PointF::new(origin.x.round(), origin.y.round()),
    )
}
pub const APPLICATION_MIME: &str = "application/x-cutefish-dock-app-id";
pub const WINDOW_MIME: &str = "application/x-cutefish-dock-window-id";
pub const DESKTOP_MIME: &str = "application/x-cutefish-desktop-id";
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropAction {
    None,
    Move,
    Copy,
}
pub fn uri_list(data: &str) -> Vec<PathBuf> {
    data.split('\n')
        .map(|s| s.trim_matches(|c: char| c == ' ' || ('\t'..='\r').contains(&c)))
        .filter(|s| !s.is_empty() && !s.starts_with('#'))
        .filter_map(url::to_local_file)
        .collect()
}
pub fn distance_off_dock(direction: Direction, panel: Rect, position: PointF) -> f64 {
    match direction {
        Direction::Left => position.x - panel.right() as f64,
        Direction::Right => panel.x() as f64 - position.x,
        _ => panel.y() as f64 - position.y,
    }
}
pub fn removal_state(
    was_removing: bool,
    pinned: bool,
    fixed: bool,
    distance: f64,
    thickness: f64,
) -> bool {
    if !pinned || fixed {
        return was_removing;
    }
    if distance > 1.5 * thickness {
        true
    } else if distance < 1.25 * thickness {
        false
    } else {
        was_removing
    }
}
pub fn choose_drop_action(
    in_area: bool,
    slot: i32,
    opener: bool,
    hovered: Option<&IconKey>,
    files: bool,
    window: bool,
    offer_move: bool,
) -> DropAction {
    if in_area && slot >= 0 {
        DropAction::Move
    } else if opener {
        DropAction::Copy
    } else if matches!(hovered, Some(IconKey::Trash)) && files {
        if offer_move {
            DropAction::Move
        } else {
            DropAction::Copy
        }
    } else if window && matches!(hovered, Some(IconKey::Minimized(_))) {
        DropAction::Move
    } else {
        DropAction::None
    }
}
pub fn in_application_area(
    along: f64,
    start: f64,
    length_padding: f64,
    apps_length: f64,
    separator: f64,
) -> bool {
    let origin = start + length_padding;
    along >= origin - length_padding && along < origin + apps_length + separator / 2.
}
pub fn anchor_application_area(
    start: f64,
    padding: f64,
    target_length: f64,
    target_trailing: f64,
    length: f64,
    trailing: f64,
) -> f64 {
    start + padding - (target_length + target_trailing - length - trailing) / 2.
}
pub fn gap_reference(
    surface: f64,
    resting: f64,
    bias: f64,
    padding: f64,
    gap: bool,
    pitch: f64,
) -> f64 {
    (surface - resting) / 2. + bias + padding + if gap { pitch / 2. } else { 0. }
}
#[derive(Clone, Copy, Debug)]
pub struct SlotInputs {
    pub pitch: f64,
    pub icon_gap: f64,
    pub separator: f64,
    pub count: i32,
    pub pinned_count: i32,
    pub first_movable: i32,
    pub removed: i32,
    pub placeholder: i32,
    pub placeholder_pinned: bool,
    pub external: bool,
    pub source_pinned: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DropSlot {
    pub row: i32,
    pub pinned: bool,
}
#[derive(Default)]
pub struct SlotTracker {
    last: Option<f64>,
    pub reference: f64,
}
impl SlotTracker {
    pub fn reanchor(&mut self, reference: f64) {
        self.reference = reference;
        self.last = None;
    }
    pub fn update(&mut self, along: f64, s: SlotInputs) -> Option<DropSlot> {
        let along = along - self.reference;
        if !s.pitch.is_finite()
            || s.pitch <= 0.
            || self.last.is_some_and(|v| (v - along).abs() < 0.5)
        {
            return None;
        }
        self.last = Some(along);
        let remaining = s.count - i32::from(s.removed >= 0);
        let pins = s.pinned_count - i32::from(s.removed >= 0 && s.removed < s.pinned_count);
        let pin_gap = i32::from(s.placeholder >= 0 && s.placeholder_pinned);
        let external_shift = if s.external { s.pitch / 2. } else { 0. };
        let shift =
            (i32::from(s.removed >= 0) - i32::from(s.placeholder >= 0)) as f64 * s.pitch / 2.;
        let pins_only = s.source_pinned || s.external;
        let divider = if pins_only {
            s.separator
        } else {
            (s.separator - s.icon_gap) / 2.
        };
        let bound = (pins + pin_gap) as f64 * s.pitch + divider + shift;
        let pinned = along < bound;
        if !pinned && pins_only {
            return Some(DropSlot {
                row: -1,
                pinned: false,
            });
        }
        let row = ((along + if pinned { external_shift } else { -s.separator } + s.icon_gap / 2.)
            / s.pitch)
            .floor() as i32;
        Some(DropSlot {
            row: if pinned {
                s.first_movable.max(pins.min(row))
            } else {
                pins.max(remaining.min(row))
            },
            pinned,
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::compositor::menu_model::{MenuItem, MenuSignals};
    use std::{cell::Cell, time::Instant};
    struct Foreign {
        signals: MenuSignals,
        activated: Cell<i32>,
        sync: bool,
    }
    impl MenuModel for Foreign {
        fn item(&self, id: i32) -> Option<MenuItem> {
            let v = match id {
                0 => MenuItem {
                    id,
                    children: vec![1, 2, 3, 4, 5, 6],
                    ..Default::default()
                },
                1 | 2 | 5 => MenuItem {
                    id,
                    separator: true,
                    ..Default::default()
                },
                3 => MenuItem {
                    id,
                    label: "_Pause".into(),
                    toggle: MenuToggle::Checkmark,
                    toggle_state: 1,
                    ..Default::default()
                },
                4 => MenuItem {
                    id,
                    label: "Private".into(),
                    visible: false,
                    ..Default::default()
                },
                6 => MenuItem {
                    id,
                    label: "Sub".into(),
                    has_submenu: true,
                    children: vec![7],
                    ..Default::default()
                },
                7 => MenuItem {
                    id,
                    label: "__Disabled".into(),
                    enabled: false,
                    ..Default::default()
                },
                _ => return None,
            };
            Some(v)
        }
        fn refresh(&self, _: i32) {}
        fn prepare(&self, id: i32) {
            if self.sync {
                self.signals.menu_updated.emit(id);
            }
        }
        fn opened(&self, _: i32) {}
        fn closed(&self, _: i32) {}
        fn activate(&self, id: i32) {
            self.activated.set(id);
        }
        fn signals(&self) -> &MenuSignals {
            &self.signals
        }
    }
    #[test]
    fn native_menu_mirrors_original_order_mnemonics_visibility_and_weak_activation() {
        let app = DockItem {
            id: "test".into(),
            visible_name: "Fixture".into(),
            running: true,
            is_pinned: true,
            desktop_path: "/fixture".into(),
            ..Default::default()
        };
        let real = Rc::new(Foreign {
            signals: Default::default(),
            activated: 0.into(),
            sync: true,
        });
        let menu: Rc<dyn MenuModel> = real.clone();
        let model = DockMenu::application(
            &app,
            &[WindowInfo {
                id: 1,
                title: String::new(),
                active: true,
            }],
            Some(&menu),
        )
        .unwrap();
        assert_eq!(model.entries.len(), 8);
        assert_eq!(
            model.entries[0],
            MenuRow::Item {
                label: "Fixture".into(),
                action: Action::ActivateWindow(1),
                enabled: true,
                checked: Some(true),
                maximum_width: Some(320)
            }
        );
        assert_eq!(
            model.entries[2],
            MenuRow::Item {
                label: "Pause".into(),
                action: Action::Foreign(3),
                enabled: true,
                checked: Some(true),
                maximum_width: None
            }
        );
        assert!(model.activate_foreign(3));
        assert_eq!(real.activated.get(), 3);
        assert!(!model.activate_foreign(7));
        drop(menu);
        drop(real);
        assert!(!model.activate_foreign(3));
        assert_eq!(DockMenu::trash(true).entries.len(), 1);
        assert_eq!(DockMenu::trash(false).entries.len(), 2);
    }
    #[test]
    fn preparing_menu_waits_for_root_update_or_150ms_timeout() {
        let ev = EventLoop::new().unwrap();
        let p = MenuPrepare::new(&ev);
        let ready = Rc::new(RefCell::new(vec![]));
        let r = ready.clone();
        let _s = p.ready.connect(move |v| r.borrow_mut().push(v));
        let sync: Rc<dyn MenuModel> = Rc::new(Foreign {
            signals: Default::default(),
            activated: 0.into(),
            sync: true,
        });
        p.prepare("sync", &sync);
        assert_eq!(&*ready.borrow(), &["sync"]);
        assert!(!p.timer.is_active());
        let silent: Rc<dyn MenuModel> = Rc::new(Foreign {
            signals: Default::default(),
            activated: 0.into(),
            sync: false,
        });
        p.prepare("timeout", &silent);
        silent.signals().menu_updated.emit(1);
        assert!(p.timer.is_active());
        let until = Instant::now() + Duration::from_secs(2);
        while ready.borrow().len() < 2 {
            ev.dispatch().unwrap();
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(&*ready.borrow(), &["sync", "timeout"]);
    }
    #[test]
    fn pinned_drop_does_not_cross_running_separator_stationary_pointer_does_not_reorder() {
        let mut t = SlotTracker::default();
        t.reanchor(20.);
        let a = SlotInputs {
            pitch: 70.,
            icon_gap: 16.,
            separator: 30.,
            count: 6,
            pinned_count: 3,
            first_movable: 1,
            removed: 1,
            placeholder: -1,
            placeholder_pinned: false,
            external: false,
            source_pinned: true,
        };
        assert_eq!(
            t.update(90., a),
            Some(DropSlot {
                row: 1,
                pinned: true
            })
        );
        assert_eq!(
            t.update(
                90.1,
                SlotInputs {
                    placeholder: 1,
                    placeholder_pinned: true,
                    ..a
                }
            ),
            None
        );
        assert_eq!(
            t.update(500., a),
            Some(DropSlot {
                row: -1,
                pinned: false
            })
        );
        assert!(
            t.update(
                501.,
                SlotInputs {
                    source_pinned: false,
                    ..a
                }
            )
            .is_some_and(|s| !s.pinned && s.row == 5)
        );
        assert_eq!(
            choose_drop_action(false, -1, false, Some(&IconKey::Trash), true, false, true),
            DropAction::Move
        );
        assert_eq!(
            choose_drop_action(false, -1, true, None, false, false, true),
            DropAction::Copy
        );
        assert_eq!(
            uri_list("#header\r\nfile:///tmp/F%20ile\r\nhttps://example.com/x\n"),
            [PathBuf::from("/tmp/F ile")]
        );
        assert!(removal_state(false, true, false, 151., 100.));
        assert!(removal_state(true, true, false, 140., 100.));
        assert!(!removal_state(true, true, false, 124., 100.));
    }
}
