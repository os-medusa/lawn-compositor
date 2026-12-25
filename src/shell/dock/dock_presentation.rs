// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_toolkit::ui::frame_client::{FrameClient, FrameClientHandle, FrameClients, FrameControl};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    rc::{Rc, Weak},
};
pub const FRAME_INTERVAL_MS: f64 = 1000. / 60.;
pub const DURATION_MS: f64 = 260.;
pub const OPENING_DURATION_MS: f64 = 260.;
pub const REVEAL_DELAY_MS: f64 = 75.;
pub const REVEAL_DURATION_MS: f64 = 200.;
fn fuzzy_equal(a: f64, b: f64) -> bool {
    ((1. + a) - (1. + b)).abs() * 1e12 <= (1. + a).abs().min((1. + b).abs())
}
fn out_quint(t: f64) -> f64 {
    let t = t - 1.;
    t * t * t * t * t + 1.
}
fn in_out_cubic(t: f64) -> f64 {
    if t < 0.5 {
        4. * t * t * t
    } else {
        1. - (-2. * t + 2.).powi(3) / 2.
    }
}
fn out_quad(t: f64) -> f64 {
    t * (2. - t)
}
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Tween {
    pub value: f64,
    pub from: f64,
    pub to: f64,
    pub start_ms: f64,
    pub active: bool,
    pub pending: bool,
    pub revealing: bool,
    pub opening: bool,
    pub duration_ms: f64,
    pub ease_in_out: bool,
}
impl Tween {
    pub fn snap(&mut self, target: f64) {
        self.value = target;
        self.from = target;
        self.to = target;
        self.active = false;
        self.pending = false;
        self.revealing = false;
        self.opening = false;
    }
    pub fn retarget(&mut self, target: f64) -> bool {
        if fuzzy_equal(self.to, target) {
            return false;
        }
        self.from = self.value;
        self.to = target;
        self.active = true;
        self.revealing = false;
        true
    }
    fn begin(&mut self, next_change_ms: f64) {
        self.duration_ms = next_change_ms;
        self.ease_in_out = next_change_ms > 0.;
        self.pending = true;
    }
    fn apply(&mut self, target: f64, animate: bool, next_change_ms: f64) {
        if !animate {
            self.snap(target);
        } else if self.retarget(target) {
            self.begin(next_change_ms);
        }
    }
    fn advance(&mut self, now_ms: f64) -> bool {
        if !self.active || self.pending {
            return false;
        }
        let duration = if self.duration_ms > 0. {
            self.duration_ms
        } else if self.revealing {
            REVEAL_DURATION_MS
        } else if self.opening {
            OPENING_DURATION_MS
        } else {
            DURATION_MS
        };
        let delay = if self.revealing { REVEAL_DELAY_MS } else { 0. };
        let progress = ((now_ms - self.start_ms - delay) / duration).clamp(0., 1.);
        let eased = if self.ease_in_out {
            in_out_cubic(progress)
        } else if self.opening && !self.revealing {
            out_quad(progress)
        } else {
            out_quint(progress)
        };
        let next = if progress >= 1. {
            self.to
        } else {
            self.from + (self.to - self.from) * eased
        };
        self.active = progress < 1.;
        if next == self.value {
            return false;
        }
        self.value = next;
        true
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub key: String,
    pub row: i32,
    pub cells: Tween,
    pub gaps: Tween,
    pub appearance: Tween,
    pub leaving: bool,
    pub dropped: bool,
}
impl Default for Entry {
    fn default() -> Self {
        Self {
            key: String::new(),
            row: -1,
            cells: Tween::default(),
            gaps: Tween::default(),
            appearance: Tween::default(),
            leaving: false,
            dropped: false,
        }
    }
}
struct State {
    entries: Vec<Entry>,
    pitch: f64,
    from_pitch: f64,
    item_size: f64,
    section_extent: f64,
    from_section_extent: f64,
    section_row: i32,
    row_count: i32,
    length_cells: Tween,
    length_gaps: Tween,
    section_cells: Tween,
    trailing: Tween,
    resize: Tween,
    animations_enabled: bool,
    next_change_ms: f64,
    keys: Vec<String>,
    opens_for_new_icons: bool,
    opening: bool,
    drag_key: String,
    dragging: bool,
    remove_drag_source: bool,
    placeholder: i32,
    placeholder_pinned: bool,
}
impl Default for State {
    fn default() -> Self {
        let mut resize = Tween::default();
        resize.snap(1.);
        Self {
            entries: vec![],
            pitch: 70.,
            from_pitch: 70.,
            item_size: 54.,
            section_extent: 0.,
            from_section_extent: 0.,
            section_row: -1,
            row_count: 0,
            length_cells: Tween::default(),
            length_gaps: Tween::default(),
            section_cells: Tween::default(),
            trailing: Tween::default(),
            resize,
            animations_enabled: false,
            next_change_ms: 0.,
            keys: vec![],
            opens_for_new_icons: false,
            opening: false,
            drag_key: String::new(),
            dragging: false,
            remove_drag_source: false,
            placeholder: -1,
            placeholder_pinned: true,
        }
    }
}
impl State {
    fn pitch(&self) -> f64 {
        self.from_pitch + (self.pitch - self.from_pitch) * self.resize.value
    }
    fn section_extent(&self) -> f64 {
        self.from_section_extent
            + (self.section_extent - self.from_section_extent) * self.resize.value
    }
    fn dragged_row(&self) -> i32 {
        if !self.dragging || self.drag_key.is_empty() {
            return -1;
        }
        self.entries
            .iter()
            .find(|e| e.key == self.drag_key && e.row >= 0)
            .map(|e| e.row)
            .unwrap_or(-1)
    }
    fn removed_row(&self) -> i32 {
        if self.remove_drag_source {
            self.dragged_row()
        } else {
            -1
        }
    }
    fn slot_index_for(row: i32, removed: i32, placeholder: i32) -> f64 {
        let row = if removed >= 0 && row > removed {
            row - 1
        } else {
            row
        };
        f64::from(if placeholder >= 0 && row >= placeholder {
            row + 1
        } else {
            row
        })
    }
    fn slot_index(&self, row: i32) -> f64 {
        Self::slot_index_for(row, self.removed_row(), self.placeholder)
    }
    fn slot_gaps_for(row: i32, section_row: i32) -> f64 {
        if section_row >= 0 && row >= section_row {
            1.
        } else {
            0.
        }
    }
    fn slot_gaps(&self, row: i32) -> f64 {
        Self::slot_gaps_for(row, self.section_row)
    }
    fn position(&self, entry: &Entry) -> f64 {
        entry.cells.value * self.pitch() + entry.gaps.value * self.section_extent()
    }
    fn target_position(&self, entry: &Entry) -> f64 {
        entry.cells.to * self.pitch + entry.gaps.to * self.section_extent
    }
    fn appearance(&self, entry: &Entry) -> f64 {
        if self.remove_drag_source && entry.row >= 0 && entry.key == self.drag_key {
            0.
        } else {
            entry.appearance.value
        }
    }
    fn length(&self) -> f64 {
        self.length_cells.value * self.pitch() + self.length_gaps.value * self.section_extent()
    }
    fn target_length(&self) -> f64 {
        self.length_cells.to * self.pitch + self.length_gaps.to * self.section_extent
    }
    fn set_keys(&mut self, keys: &[String]) {
        let changed = self.keys != keys;
        self.keys = keys.to_vec();
        let next = self.next_change_ms;
        if !changed {
            self.next_change_ms = 0.;
        }
        let rows: BTreeMap<_, _> = keys
            .iter()
            .enumerate()
            .map(|(row, key)| (key.as_str(), row as i32))
            .collect();
        for entry in &mut self.entries {
            entry.row = if !entry.leaving {
                rows.get(entry.key.as_str()).copied().unwrap_or(-1)
            } else {
                -1
            };
        }
        self.row_count = keys.len() as i32;
        if !self.dragging {
            self.placeholder = -1;
        }
        let mut known = vec![false; keys.len()];
        for e in &self.entries {
            if e.row >= 0 {
                known[e.row as usize] = true;
            }
        }
        for row in 0..self.row_count {
            if known[row as usize] {
                continue;
            }
            let mut first = row;
            while first > 0 && !known[(first - 1) as usize] {
                first -= 1;
            }
            let mut entry = Entry {
                key: keys[row as usize].clone(),
                row,
                dropped: self.dragging
                    && self.placeholder >= 0
                    && self.removed_row() < 0
                    && row == self.placeholder,
                ..Default::default()
            };
            entry.cells.snap(self.slot_index(first));
            entry.gaps.snap(self.slot_gaps(row));
            entry
                .appearance
                .snap(if self.animations_enabled { 0. } else { 1. });
            self.opening = self.opening
                || (self.opens_for_new_icons && self.animations_enabled && !entry.dropped);
            self.entries.push(entry);
        }
        self.retarget();
        self.next_change_ms = if changed { 0. } else { next };
    }
    fn begin_resize(&mut self, animate: bool) {
        self.from_pitch = self.pitch();
        self.from_section_extent = self.section_extent();
        if !animate || !self.animations_enabled {
            self.resize.snap(1.);
            return;
        }
        self.resize.snap(0.);
        self.resize.retarget(1.);
        self.resize.begin(self.next_change_ms);
    }
    fn set_section(&mut self, row: i32, extent: f64, animate: bool) -> usize {
        let row_changed = self.section_row != row;
        let extent_changed = !fuzzy_equal(self.section_extent, extent);
        if !row_changed && !extent_changed {
            return 0;
        }
        self.section_row = row;
        if extent_changed {
            self.begin_resize(animate);
            self.section_extent = extent;
        }
        if row_changed {
            self.retarget();
        }
        if row_changed { 2 } else { 1 }
    }
    fn set_pitch(&mut self, pitch: f64, animate: bool) -> usize {
        if fuzzy_equal(self.pitch, pitch) {
            return 0;
        }
        self.begin_resize(animate);
        self.pitch = pitch;
        1
    }
    fn begin_drag(&mut self, row: i32, remove_source: bool) -> usize {
        if row < -1
            || row >= self.row_count
            || (self.dragging
                && row == self.dragged_row()
                && remove_source == self.remove_drag_source)
        {
            return 0;
        }
        self.dragging = true;
        self.remove_drag_source = remove_source;
        self.drag_key.clear();
        if row >= 0 {
            if let Some(entry) = self.entries.iter().find(|e| e.row == row) {
                self.drag_key = entry.key.clone();
            }
        }
        self.placeholder = if remove_source { row } else { -1 };
        self.placeholder_pinned = self.section_row < 0 || row < self.section_row;
        self.retarget();
        1
    }
    fn settled_for_drop(&self, landing: &str) -> bool {
        let clear = (self.pitch() - self.item_size) / 2.;
        let near = |value: f64, target: f64| (value - target).abs() <= clear;
        if self.section_row >= 0
            && !near(
                self.section_cells.value * self.pitch(),
                f64::from(self.section_row) * self.pitch(),
            )
        {
            return false;
        }
        if !near(
            self.length(),
            f64::from(self.row_count) * self.pitch()
                + if self.section_row >= 0 {
                    self.section_extent()
                } else {
                    0.
                },
        ) {
            return false;
        }
        self.entries.iter().all(|e| {
            e.row < 0
                || e.leaving
                || e.appearance.value == 0.
                || e.dropped
                || e.key == landing
                || near(
                    self.position(e),
                    self.slot_index(e.row) * self.pitch()
                        + self.slot_gaps(e.row) * self.section_extent(),
                )
        })
    }
    fn end_drag(&mut self) -> usize {
        if !self.dragging && self.placeholder < 0 {
            return 0;
        }
        let source = self.drag_key.clone();
        let removed = self.remove_drag_source;
        let gap_slot = f64::from(self.placeholder);
        let gap_gaps = if !self.placeholder_pinned && self.section_row >= 0 {
            1.
        } else {
            0.
        };
        self.dragging = false;
        self.drag_key.clear();
        self.remove_drag_source = false;
        self.placeholder = -1;
        for index in 0..self.entries.len() {
            let row = self.entries[index].row;
            if row < 0 {
                continue;
            }
            let slot = self.slot_index(row);
            let gaps = self.slot_gaps(row);
            let landing =
                self.entries[index].dropped || (removed && self.entries[index].key == source);
            if landing {
                {
                    let entry = &mut self.entries[index];
                    entry.cells.snap(slot);
                    entry.gaps.snap(gaps);
                }
                let lands_in_gap = gap_slot >= 0. && slot == gap_slot && gaps == gap_gaps;
                let settled = lands_in_gap && self.settled_for_drop(&self.entries[index].key);
                let entry = &mut self.entries[index];
                entry.appearance.snap(if settled { 1. } else { 0. });
                entry.dropped = false;
            } else if self.entries[index].appearance.value == 0. {
                self.entries[index].cells.snap(slot);
                self.entries[index].gaps.snap(gaps);
            }
        }
        self.retarget();
        1
    }
    fn set_drop_slot(&mut self, row: i32, pinned: bool) -> usize {
        let row = row.clamp(
            -1,
            self.row_count - if self.removed_row() >= 0 { 1 } else { 0 },
        );
        if row == self.placeholder && pinned == self.placeholder_pinned {
            return 0;
        }
        self.placeholder = row;
        self.placeholder_pinned = pinned;
        self.retarget();
        1
    }
    fn retarget(&mut self) {
        let animate = self.animations_enabled;
        let removed_row = self.removed_row();
        let removed = i32::from(removed_row >= 0);
        let removed_pinned = i32::from(removed_row >= 0 && removed_row < self.section_row);
        let placeholder = i32::from(self.placeholder >= 0);
        let next = self.next_change_ms;
        self.section_cells.apply(
            f64::from(
                self.section_row - removed_pinned
                    + i32::from(placeholder != 0 && self.placeholder_pinned),
            ),
            animate,
            next,
        );
        self.length_cells.apply(
            f64::from(self.row_count - removed + placeholder),
            animate,
            next,
        );
        self.length_gaps
            .apply(if self.section_row >= 0 { 1. } else { 0. }, animate, next);
        self.trailing.apply(
            if self.section_row >= 0 && self.row_count > self.section_row {
                1.
            } else {
                0.
            },
            animate,
            next,
        );
        for entry in &mut self.entries {
            if entry.row < 0 {
                if !entry.leaving {
                    entry.cells.snap(entry.cells.value);
                    entry.gaps.snap(entry.gaps.value);
                }
                entry.leaving = true;
                entry.dropped = false;
                entry.appearance.apply(0., animate, next);
                continue;
            }
            entry.cells.apply(
                Self::slot_index_for(entry.row, removed_row, self.placeholder),
                animate,
                next,
            );
            entry.gaps.apply(
                Self::slot_gaps_for(entry.row, self.section_row),
                animate,
                next,
            );
            if !animate {
                entry.appearance.snap(1.);
            } else if entry.appearance.retarget(1.) {
                entry.appearance.revealing = entry.appearance.from == 0.;
                entry.appearance.begin(next);
            } else if entry.appearance.revealing && entry.appearance.value == 0. {
                entry.appearance.begin(next);
            }
        }
        if !animate {
            self.resize.snap(1.);
            self.entries.retain(|e| !e.leaving);
        }
    }
    fn each_tween(&mut self, mut f: impl FnMut(&mut Tween)) {
        for t in [
            &mut self.resize,
            &mut self.length_cells,
            &mut self.length_gaps,
            &mut self.section_cells,
            &mut self.trailing,
        ] {
            f(t);
        }
        for e in &mut self.entries {
            for t in [&mut e.cells, &mut e.gaps, &mut e.appearance] {
                f(t);
            }
        }
    }
    fn any_active(&self) -> bool {
        [
            &self.resize,
            &self.length_cells,
            &self.length_gaps,
            &self.section_cells,
            &self.trailing,
        ]
        .into_iter()
        .any(|t| t.active || t.pending)
            || self.entries.iter().any(|e| {
                [&e.cells, &e.gaps, &e.appearance]
                    .into_iter()
                    .any(|t| t.active || t.pending)
            })
    }
    fn tick(&mut self, frame_time_ns: u64) -> (bool, bool) {
        let now = frame_time_ns as f64 / 1e6;
        let opening = self.opening;
        self.each_tween(|t| {
            if t.pending {
                t.pending = false;
                t.start_ms = now - FRAME_INTERVAL_MS;
                t.opening = opening;
            }
        });
        self.opening = false;
        let mut moved = false;
        let mut active = false;
        self.each_tween(|t| {
            moved |= t.advance(now);
            active |= t.active;
        });
        let before = self.entries.len();
        self.entries.retain(|e| !e.leaving || e.appearance.active);
        (moved || before != self.entries.len(), active)
    }
}
struct Client(Weak<DockPresentation>);
impl FrameClient for Client {
    fn tick(&self, frame_time_ns: u64, control: &FrameControl) {
        if let Some(owner) = self.0.upgrade() {
            let (changed, active) = owner.state.borrow_mut().tick(frame_time_ns);
            if !active {
                control.stop_ticking();
            }
            if changed {
                owner.changed();
            }
        } else {
            control.stop_ticking();
        }
    }
}
/// Original per-window DockPresentation using the existing Toolkit native
/// FrameClients; weak registration never owns or synthesizes the window.
pub struct DockPresentation {
    state: RefCell<State>,
    handle: Rc<FrameClientHandle>,
    on_changed: RefCell<Option<Rc<dyn Fn()>>>,
}
impl DockPresentation {
    pub fn new(frames: &FrameClients) -> Rc<Self> {
        Rc::new_cyclic(|weak| Self {
            state: RefCell::default(),
            handle: Rc::new(frames.add(Client(weak.clone()))),
            on_changed: RefCell::default(),
        })
    }
    pub fn set_on_changed(&self, callback: impl Fn() + 'static) {
        self.on_changed.replace(Some(Rc::new(callback)));
    }
    fn changed(&self) {
        let callback = self.on_changed.borrow().clone();
        if let Some(callback) = callback {
            callback();
        }
    }
    fn finish_update(&self, changes: usize) {
        if self.state.borrow().any_active() {
            self.handle.start_ticking();
        }
        for _ in 0..changes {
            self.changed();
        }
    }
    pub fn set_keys(&self, keys: &[String]) {
        self.state.borrow_mut().set_keys(keys);
        self.finish_update(1);
    }
    pub fn set_next_change(&self, duration_ms: f64) {
        self.state.borrow_mut().next_change_ms = duration_ms;
    }
    pub fn set_section(&self, row: i32, extent: f64, animate: bool) {
        let count = self.state.borrow_mut().set_section(row, extent, animate);
        self.finish_update(count);
    }
    pub fn set_pitch(&self, pitch: f64, animate: bool) {
        let count = self.state.borrow_mut().set_pitch(pitch, animate);
        self.finish_update(count);
    }
    pub fn set_item_size(&self, size: f64) {
        self.state.borrow_mut().item_size = size;
    }
    pub fn set_animations_enabled(&self, enabled: bool) {
        self.state.borrow_mut().animations_enabled = enabled;
    }
    pub fn set_opens_for_new_icons(&self, enabled: bool) {
        self.state.borrow_mut().opens_for_new_icons = enabled;
    }
    pub fn animations_enabled(&self) -> bool {
        self.state.borrow().animations_enabled
    }
    pub fn begin_drag(&self, row: i32, remove_source: bool) {
        let count = self.state.borrow_mut().begin_drag(row, remove_source);
        self.finish_update(count);
    }
    pub fn end_drag(&self) {
        let count = self.state.borrow_mut().end_drag();
        self.finish_update(count);
    }
    pub fn set_drop_slot(&self, row: i32, pinned: bool) {
        let count = self.state.borrow_mut().set_drop_slot(row, pinned);
        self.finish_update(count);
    }
    pub fn source_row_for_slot(&self, slot: i32) -> i32 {
        let removed = self.removed_row();
        slot + i32::from(removed >= 0 && slot >= removed)
    }
    pub fn is_dragging(&self) -> bool {
        self.state.borrow().dragging
    }
    pub fn dragged_row(&self) -> i32 {
        self.state.borrow().dragged_row()
    }
    pub fn removed_row(&self) -> i32 {
        self.state.borrow().removed_row()
    }
    pub fn placeholder(&self) -> i32 {
        self.state.borrow().placeholder
    }
    pub fn placeholder_pinned(&self) -> bool {
        self.state.borrow().placeholder_pinned
    }
    pub fn entries(&self) -> Vec<Entry> {
        self.state.borrow().entries.clone()
    }
    pub fn position(&self, entry: &Entry) -> f64 {
        self.state.borrow().position(entry)
    }
    pub fn target_position(&self, entry: &Entry) -> f64 {
        self.state.borrow().target_position(entry)
    }
    pub fn appearance(&self, entry: &Entry) -> f64 {
        self.state.borrow().appearance(entry)
    }
    pub fn icon_scale(&self, entry: &Entry) -> f64 {
        if entry.appearance.revealing {
            entry.appearance.value
        } else {
            1.
        }
    }
    pub fn length(&self) -> f64 {
        self.state.borrow().length()
    }
    pub fn target_length(&self) -> f64 {
        self.state.borrow().target_length()
    }
    pub fn section_position(&self) -> f64 {
        let s = self.state.borrow();
        s.section_cells.value * s.pitch()
    }
    pub fn target_section_position(&self) -> f64 {
        let s = self.state.borrow();
        s.section_cells.to * s.pitch
    }
    pub fn trailing_extent(&self) -> f64 {
        let s = self.state.borrow();
        s.trailing.value * s.section_extent()
    }
    pub fn target_trailing_extent(&self) -> f64 {
        let s = self.state.borrow();
        s.trailing.to * s.section_extent
    }
    pub fn resize_progress(&self) -> f64 {
        self.state.borrow().resize.value
    }
    pub fn is_running(&self) -> bool {
        self.handle.is_ticking()
    }
}
