// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! Source LaunchpadView::openMenu actions and ordering. Native Toolkit popup
//! is a host responsibility: this is its typed menu content and callbacks.
use super::{launchpad::Launchpad, launchpad_category::FAVORITES, launchpad_model::LaunchpadModel};
use lawn_toolkit::base::i18n::tr;
use std::collections::BTreeSet;
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Open,
    Rename,
    Ungroup,
    NewFolder,
    RemoveFromFolder,
    MoveToFolder(String),
    SendToDesktop,
    SendToDock,
    RemoveFromDock,
    SetFavorite(bool),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    Item {
        label: String,
        action: Action,
        glyph: Option<String>,
    },
    Submenu {
        label: String,
        items: Vec<Entry>,
    },
    Separator,
}
fn item(label: &str, action: Action) -> Entry {
    Entry::Item {
        label: tr(label),
        action,
        glyph: None,
    }
}
pub fn new_folder_name(model: &LaunchpadModel) -> String {
    let names: BTreeSet<_> = model
        .all_items()
        .into_iter()
        .filter(|a| a.is_folder())
        .map(|a| a.name)
        .collect();
    let base = tr("New Folder");
    let mut name = base.clone();
    let mut n = 2;
    while names.contains(&name) {
        name = format!("{base} {n}");
        n += 1;
    }
    name
}
pub fn entries(launchpad: &Launchpad, id: &str, searching: bool) -> Vec<Entry> {
    let model = launchpad.applications();
    let Some(app) = model.item(id) else {
        return vec![];
    };
    if app.is_folder() {
        return vec![
            item("Open", Action::Open),
            item("Rename", Action::Rename),
            item("Ungroup", Action::Ungroup),
        ];
    }
    let mut rows = vec![item("Open", Action::Open)];
    if !searching && !model.is_filtered() {
        let current = model.folder_of(id);
        rows.push(if current.is_empty() {
            item("New Folder", Action::NewFolder)
        } else {
            item("Remove from Folder", Action::RemoveFromFolder)
        });
        let folders: Vec<_> = model
            .all_items()
            .into_iter()
            .filter(|a| a.is_folder() && a.id != current)
            .map(|a| Entry::Item {
                label: a.name,
                action: Action::MoveToFolder(a.id),
                glyph: None,
            })
            .collect();
        if !folders.is_empty() {
            rows.push(Entry::Submenu {
                label: tr("Move to Folder"),
                items: folders,
            });
        }
    }
    rows.push(item("Send to Desktop", Action::SendToDesktop));
    rows.push(if launchpad.is_pinned_in_dock(id) {
        item("Remove from Dock", Action::RemoveFromDock)
    } else {
        item("Send to Dock", Action::SendToDock)
    });
    rows.push(Entry::Separator);
    let favorite = model.is_favorite(id);
    rows.push(Entry::Item {
        label: tr(if favorite {
            "Remove from Favorites"
        } else {
            "Add to Favorites"
        }),
        action: Action::SetFavorite(!favorite),
        glyph: Some(FAVORITES.glyph.into()),
    });
    rows
}
pub fn allows(rows: &[Entry], action: &Action) -> bool {
    rows.iter().any(|row| match row {
        Entry::Item { action: a, .. } => a == action,
        Entry::Submenu { items, .. } => allows(items, action),
        Entry::Separator => false,
    })
}
