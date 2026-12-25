// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{
    launchpad_metrics::{Direction, LaunchpadMetrics, move_launchpad_selection},
    launchpad_model::LaunchpadModel,
};
#[derive(Clone, Debug, Default)]
pub struct FolderView {
    folder: String,
    selected: String,
    page: i32,
    name_focused: bool,
}
impl FolderView {
    pub fn is_open(&self) -> bool {
        !self.folder.is_empty()
    }
    pub fn folder(&self) -> &str {
        &self.folder
    }
    pub fn open(&mut self, model: &LaunchpadModel, folder: &str, edit_name: bool) -> bool {
        if !model.item(folder).is_some_and(|a| a.is_folder()) {
            return false;
        }
        *self = Self {
            folder: folder.into(),
            name_focused: edit_name,
            ..Default::default()
        };
        true
    }
    pub fn close(&mut self) {
        *self = Default::default();
    }
    pub fn page_size(&self, model: &LaunchpadModel, m: &LaunchpadMetrics) -> i32 {
        let cols = m.columns.clamp(1, 4);
        let n = model.item(&self.folder).map_or(0, |a| a.children.len()) as i32;
        cols * ((n + cols - 1) / cols).clamp(1, (m.rows - 1).max(1))
    }
    pub fn page_total(&self, model: &LaunchpadModel, m: &LaunchpadMetrics) -> i32 {
        let n = model.item(&self.folder).map_or(0, |a| a.children.len()) as i32;
        let p = self.page_size(model, m);
        ((n + p - 1) / p).max(1)
    }
    pub fn page(&self) -> i32 {
        self.page
    }
    pub fn selected_index(&self, model: &LaunchpadModel, m: &LaunchpadMetrics) -> i32 {
        let size = self.page_size(model, m);
        model
            .item(&self.folder)
            .and_then(|a| a.children.iter().position(|c| c.id == self.selected))
            .filter(|&i| i as i32 / size == self.page)
            .map_or(-1, |i| i as i32)
    }
    pub fn sync(&mut self, model: &LaunchpadModel, m: &LaunchpadMetrics) {
        if !model.item(&self.folder).is_some_and(|a| a.is_folder()) {
            self.close();
            return;
        }
        self.page = self.page.min(self.page_total(model, m) - 1);
        if self.selected_index(model, m) < 0 {
            self.selected.clear();
        }
    }
    pub fn go_to_page(&mut self, page: i32, model: &LaunchpadModel, m: &LaunchpadMetrics) {
        if self.is_open() && page >= 0 && page < self.page_total(model, m) && page != self.page {
            self.page = page;
            self.selected.clear();
        }
    }
    pub fn move_selection(&mut self, model: &LaunchpadModel, m: &LaunchpadMetrics, d: Direction) {
        if !self.is_open() || self.name_focused {
            return;
        }
        let Some(a) = model.item(&self.folder) else {
            return;
        };
        let size = self.page_size(model, m);
        let next = move_launchpad_selection(
            self.selected_index(model, m),
            self.page,
            a.children.len() as i32,
            m.columns.clamp(1, 4),
            size,
            d,
        );
        if next >= 0 {
            self.go_to_page(next / size, model, m);
            self.selected = a.children[next as usize].id.clone();
        }
    }
    pub fn selected_for_launch(
        &self,
        model: &LaunchpadModel,
        m: &LaunchpadMetrics,
    ) -> Option<String> {
        (self.is_open() && !self.name_focused && self.selected_index(model, m) >= 0)
            .then(|| self.selected.clone())
    }
    pub fn set_name_focus(&mut self, value: bool) {
        self.name_focused = value;
    }
    pub fn name_focus(&self) -> bool {
        self.name_focused
    }
}
