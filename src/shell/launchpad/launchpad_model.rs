// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{launchpad_category::launchpad_categories, synced_list::SyncedList};
use crate::shell::common::{
    app_launcher::ApplicationLauncher,
    applications::{Applications, DesktopEntryPtr},
    file_thread::{file_thread, run_on_file_thread, wait_for_file_thread, write_settings},
    list_model::ListModelSignals,
    text_match::contains_ignoring_case,
};
use lawn_toolkit::base::{
    desktop_entry::DesktopEntry,
    event_loop::EventLoop,
    locale::Locale,
    settings::Settings,
    signal::{Signal, Subscription},
    thread_pool::Job,
    timer::Timer,
};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    path::{Component, Path, PathBuf},
    rc::Rc,
    time::Duration,
};
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LaunchpadItem {
    pub id: String,
    pub name: String,
    pub generic_name: String,
    pub comment: String,
    pub icon_name: String,
    pub new_installed: bool,
    pub children: Vec<LaunchpadItem>,
    pub categories: Vec<String>,
}
impl LaunchpadItem {
    const PREFIX: &'static str = "folder:";
    pub fn is_folder_id(id: &str) -> bool {
        id.starts_with(Self::PREFIX)
    }
    pub fn is_folder(&self) -> bool {
        Self::is_folder_id(&self.id)
    }
    fn number(&self) -> &str {
        self.id.strip_prefix(Self::PREFIX).unwrap_or("")
    }
    fn update(&mut self, e: &DesktopEntry) {
        self.id = e.id.clone();
        self.name = e.name.clone();
        self.generic_name = e.generic_name.clone();
        self.comment = e.comment.clone();
        self.icon_name = e.icon.clone();
        self.categories = launchpad_categories(&e.categories);
    }
}
fn item_id(id: &str) -> LaunchpadItem {
    LaunchpadItem {
        id: id.into(),
        ..Default::default()
    }
}
fn same_content(a: &LaunchpadItem, b: &LaunchpadItem) -> bool {
    a.name == b.name
        && a.generic_name == b.generic_name
        && a.comment == b.comment
        && a.icon_name == b.icon_name
        && a.categories == b.categories
        && a.new_installed == b.new_installed
        && a.children.len() == b.children.len()
        && a.children.iter().zip(&b.children).all(|(x, y)| {
            x.id == y.id
                && x.name == y.name
                && x.icon_name == y.icon_name
                && x.categories == y.categories
                && x.new_installed == y.new_installed
        })
}
fn absolute(path: &str) -> PathBuf {
    let p = std::path::absolute(path).unwrap_or_else(|_| PathBuf::from(path));
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            v => out.push(v.as_os_str()),
        }
    }
    out
}
#[derive(Default)]
struct Stored {
    valid: bool,
    items: Vec<LaunchpadItem>,
    favorites: Vec<String>,
}
impl Stored {
    fn load(path: &Path) -> Self {
        let settings = Settings::new(path);
        let mut stored = Self::default();
        let mut seen = BTreeSet::new();
        stored.favorites = settings
            .string_list_value("Launchpad/favoriteIds", &[])
            .into_iter()
            .filter(|s| !s.is_empty() && !LaunchpadItem::is_folder_id(s) && seen.insert(s.clone()))
            .collect();
        if !settings.contains("Launchpad/order") {
            return stored;
        }
        let new: BTreeSet<_> = settings
            .string_list_value("Launchpad/newAppIds", &[])
            .into_iter()
            .collect();
        for id in settings.string_list_value("Launchpad/order", &[]) {
            let mut item = item_id(&id);
            item.new_installed = new.contains(&id);
            if item.is_folder() {
                let group = format!("Launchpad/Folder{}", item.number());
                item.name = settings.string_value(&format!("{group}/name"), "");
                item.children = settings
                    .string_list_value(&format!("{group}/apps"), &[])
                    .into_iter()
                    .map(|id| LaunchpadItem {
                        new_installed: new.contains(&id),
                        id,
                        ..Default::default()
                    })
                    .collect();
            }
            stored.items.push(item);
        }
        stored.valid = true;
        stored
    }
}
#[derive(Clone, Debug, Default)]
struct Absent {
    item: LaunchpadItem,
    folder: String,
    after: String,
}
#[derive(Default)]
struct ModelState {
    items: Vec<LaunchpadItem>,
    absent: Vec<Absent>,
    favorites: Vec<String>,
    search: String,
    category: String,
    available: BTreeSet<String>,
    opened_unknown: BTreeSet<String>,
    loaded: bool,
    first: bool,
    reorder: Option<Vec<LaunchpadItem>>,
    save_due_before: bool,
    save_pending: bool,
}
impl ModelState {
    fn item(&self, id: &str) -> Option<&LaunchpadItem> {
        for a in &self.items {
            if a.id == id {
                return Some(a);
            }
            if let Some(c) = a.children.iter().find(|x| x.id == id) {
                return Some(c);
            }
        }
        None
    }
    fn item_mut(&mut self, id: &str) -> Option<&mut LaunchpadItem> {
        for a in &mut self.items {
            if a.id == id {
                return Some(a);
            }
            if let Some(c) = a.children.iter_mut().find(|x| x.id == id) {
                return Some(c);
            }
        }
        None
    }
    fn top_index(&self, id: &str) -> Option<usize> {
        self.items.iter().position(|a| a.id == id)
    }
    fn folder_of(&self, id: &str) -> String {
        self.items
            .iter()
            .find(|a| a.children.iter().any(|c| c.id == id))
            .map(|a| a.id.clone())
            .unwrap_or_default()
    }
    fn filtered(&self) -> bool {
        !self.search.is_empty() || self.category != "All"
    }
    fn update_badges(&mut self) {
        for a in &mut self.items {
            if a.is_folder() {
                a.new_installed = a.children.iter().any(|x| x.new_installed);
            }
        }
    }
    fn new_folder_id(&self) -> String {
        let max = self
            .items
            .iter()
            .chain(self.reorder.iter().flatten())
            .chain(self.absent.iter().map(|a| &a.item))
            .filter(|x| x.is_folder())
            .filter_map(|x| x.number().parse::<i32>().ok())
            .max()
            .unwrap_or(0)
            .max(0);
        format!("folder:{}", i64::from(max) + 1)
    }
    fn take(&mut self, id: &str) -> Option<LaunchpadItem> {
        for i in 0..self.items.len() {
            let a = &mut self.items[i];
            if a.id == id {
                return if a.is_folder() {
                    None
                } else {
                    Some(self.items.remove(i))
                };
            }
            if let Some(j) = a.children.iter().position(|x| x.id == id) {
                let child = a.children.remove(j);
                if a.children.is_empty() {
                    self.items.remove(i);
                } else if a.children.len() == 1 {
                    let last = a.children.remove(0);
                    self.items[i] = last;
                }
                return Some(child);
            }
        }
        None
    }
    fn place(items: &mut Vec<LaunchpadItem>, absent: &[Absent], record: &Absent) -> bool {
        let list = if record.folder.is_empty() {
            items
        } else {
            let Some(f) = items.iter_mut().find(|a| a.id == record.folder) else {
                return false;
            };
            &mut f.children
        };
        let mut index = list.len();
        let mut after = record.after.as_str();
        let mut visited = BTreeSet::new();
        loop {
            if after.is_empty() {
                index = 0;
                break;
            }
            if !visited.insert(after) {
                break;
            }
            if let Some(i) = list.iter().position(|a| a.id == after) {
                index = i + 1;
                break;
            }
            let Some(before) = absent
                .iter()
                .find(|a| a.folder == record.folder && a.item.id == after)
            else {
                break;
            };
            after = &before.after;
        }
        list.insert(index, record.item.clone());
        true
    }
    fn items_with_absent(&self) -> Vec<LaunchpadItem> {
        let mut items = self.items.clone();
        for r in &self.absent {
            if r.folder.is_empty() {
                Self::place(&mut items, &self.absent, r);
            }
        }
        for r in &self.absent {
            if !r.folder.is_empty() && !Self::place(&mut items, &self.absent, r) {
                items.push(r.item.clone());
            }
        }
        items
    }
    fn reconcile(&mut self, available: Vec<DesktopEntryPtr>) {
        let mut by_id = BTreeMap::new();
        let mut by_path = BTreeMap::new();
        // Applications is already the visible menu catalogue. Reject hidden
        // entries as well for hosts supplying test/alternate catalogues.
        let available: Vec<_> = available
            .into_iter()
            .filter(|e| !e.hidden && !e.no_display)
            .collect();
        for e in &available {
            by_id.entry(e.id.clone()).or_insert(e.clone());
            by_path.entry(absolute(&e.path)).or_insert(e.clone());
        }
        let find = |id: &str| {
            by_id
                .get(id)
                .or_else(|| by_path.get(&absolute(id)))
                .cloned()
        };
        let mut updated = vec![];
        let mut seen = BTreeSet::new();
        let refresh = |item: &mut LaunchpadItem, seen: &mut BTreeSet<String>| {
            let Some(e) = find(&item.id) else {
                return false;
            };
            if e.terminal || !seen.insert(e.id.clone()) {
                return false;
            }
            item.update(&e);
            true
        };
        let gone = |item: &LaunchpadItem| !item.name.is_empty() && find(&item.id).is_none();
        let absent_ids: BTreeSet<_> = self.absent.iter().map(|r| r.item.id.clone()).collect();
        let mut previous = String::new();
        for mut item in self.items_with_absent() {
            let after = std::mem::replace(&mut previous, item.id.clone());
            if absent_ids.contains(&item.id) {
                continue;
            }
            if !item.is_folder() {
                if refresh(&mut item, &mut seen) {
                    updated.push(item);
                } else if gone(&item) {
                    self.absent.push(Absent {
                        item,
                        folder: String::new(),
                        after,
                    });
                }
                continue;
            }
            let mut children = vec![];
            let mut prev = String::new();
            let count = item.children.len();
            for mut c in std::mem::take(&mut item.children) {
                let child_after = std::mem::replace(&mut prev, c.id.clone());
                if absent_ids.contains(&c.id) {
                    continue;
                }
                if refresh(&mut c, &mut seen) {
                    children.push(c);
                } else if gone(&c) {
                    self.absent.push(Absent {
                        item: c,
                        folder: item.id.clone(),
                        after: child_after,
                    });
                }
            }
            let waiting = self.absent.iter().any(|a| a.folder == item.id);
            if children.is_empty() {
                if waiting {
                    self.absent.push(Absent {
                        item,
                        folder: String::new(),
                        after,
                    });
                }
                continue;
            }
            if children.len() == 1 && count > 1 && !waiting {
                updated.push(children.remove(0));
                continue;
            }
            item.children = children;
            updated.push(item);
        }
        let mut returning = vec![];
        let mut remaining = vec![];
        for r in &self.absent {
            let Some(e) = (!r.item.is_folder()).then(|| find(&r.item.id)).flatten() else {
                remaining.push(r.clone());
                continue;
            };
            if e.terminal || !seen.insert(e.id.clone()) {
                continue;
            }
            let mut back = r.clone();
            back.item.update(&e);
            returning.push(back);
        }
        for r in returning {
            if !r.folder.is_empty() && !updated.iter().any(|a| a.id == r.folder) {
                if let Some(i) = remaining
                    .iter()
                    .position(|a| a.folder.is_empty() && a.item.id == r.folder)
                {
                    Self::place(&mut updated, &self.absent, &remaining.remove(i));
                }
            }
            if !Self::place(&mut updated, &self.absent, &r) {
                updated.push(r.item);
            }
        }
        let awaited: BTreeSet<_> = remaining.iter().map(|a| a.folder.clone()).collect();
        remaining.retain(|r| !r.item.is_folder() || awaited.contains(&r.item.id));
        self.absent = remaining;
        for e in available {
            if e.terminal || !seen.insert(e.id.clone()) {
                continue;
            }
            let mut a = LaunchpadItem::default();
            a.update(&e);
            a.new_installed = !self.first && !self.opened_unknown.remove(&e.id);
            updated.push(a);
        }
        if self.first {
            let locale = Locale::system();
            updated.sort_unstable_by(|a, b| locale.compare(&a.name, &b.name));
            self.first = false;
        }
        self.items = updated;
        self.update_badges();
        self.available = BTreeSet::from(["All".into()]);
        for a in &self.items {
            if a.is_folder() {
                for c in &a.children {
                    self.available.extend(c.categories.iter().cloned());
                }
            } else {
                self.available.extend(a.categories.iter().cloned());
            }
        }
        if self.category != "Favorites" && !self.available.contains(&self.category) {
            self.category = "All".into();
        }
    }
}
pub trait LaunchActions {
    fn command(&self, argv: &[String], directory: &str, id: &str);
    fn open_bundle(&self, path: &str);
}
impl LaunchActions for ApplicationLauncher {
    fn command(&self, a: &[String], d: &str, id: &str) {
        self.launch_command(a, d, id, |_| {});
    }
    fn open_bundle(&self, path: &str) {
        ApplicationLauncher::open_in_file_manager(path);
    }
}
pub struct LaunchpadModel {
    apps: Rc<dyn Applications>,
    launcher: Rc<dyn LaunchActions>,
    path: PathBuf,
    state: RefCell<ModelState>,
    rows: SyncedList<LaunchpadItem>,
    timer: Rc<Timer>,
    load: RefCell<Option<Job>>,
    subscription: RefCell<Option<Subscription>>,
    pub catalog_changed: Signal<()>,
    pub application_launched: Signal<()>,
}
impl LaunchpadModel {
    pub const SAVE_DELAY: Duration = Duration::from_millis(1000);
    pub fn new(
        ev: &Rc<EventLoop>,
        apps: Rc<dyn Applications>,
        launcher: Rc<dyn LaunchActions>,
        path: PathBuf,
    ) -> Rc<Self> {
        let this = Rc::new(Self {
            apps,
            launcher,
            path,
            state: RefCell::new(ModelState {
                category: "All".into(),
                available: BTreeSet::from(["All".into()]),
                ..Default::default()
            }),
            rows: Default::default(),
            timer: Timer::new(ev),
            load: Default::default(),
            subscription: Default::default(),
            catalog_changed: Default::default(),
            application_launched: Default::default(),
        });
        let weak = Rc::downgrade(&this);
        this.timer.set_single_shot(true);
        this.timer.on_timeout(move |_| {
            if let Some(m) = weak.upgrade() {
                m.save();
            }
        });
        let weak = Rc::downgrade(&this);
        this.subscription
            .replace(Some(this.apps.changed().connect(move |_| {
                if let Some(m) = weak.upgrade() {
                    m.on_applications_changed();
                }
            })));
        let path = this.path.clone();
        let weak = Rc::downgrade(&this);
        let job = run_on_file_thread(
            ev,
            move || Stored::load(&path),
            move |stored| {
                if let Some(m) = weak.upgrade() {
                    m.finish_load(stored);
                }
            },
        );
        this.load.replace(Some(job));
        this
    }
    fn finish_load(&self, stored: Stored) {
        let mut s = self.state.borrow_mut();
        s.first = !stored.valid;
        s.items = stored.items;
        s.favorites = stored.favorites;
        s.loaded = true;
        drop(s);
        self.on_applications_changed();
    }
    pub fn signals(&self) -> &ListModelSignals {
        &self.rows.signals
    }
    pub fn rows(&self) -> Vec<LaunchpadItem> {
        self.rows.rows()
    }
    pub fn count(&self) -> i32 {
        self.rows.rows().len() as i32
    }
    pub fn all_items(&self) -> Vec<LaunchpadItem> {
        self.state.borrow().items.clone()
    }
    pub fn category(&self) -> String {
        self.state.borrow().category.clone()
    }
    pub fn available_categories(&self) -> BTreeSet<String> {
        self.state.borrow().available.clone()
    }
    pub fn is_filtered(&self) -> bool {
        self.state.borrow().filtered()
    }
    pub fn item(&self, id: &str) -> Option<LaunchpadItem> {
        self.state.borrow().item(id).cloned()
    }
    pub fn folder_of(&self, id: &str) -> String {
        self.state.borrow().folder_of(id)
    }
    pub fn find_by_id(&self, id: &str) -> i32 {
        let canonical = self
            .apps
            .by_path(Path::new(id))
            .map(|e| e.id.clone())
            .unwrap_or(id.into());
        self.state
            .borrow()
            .top_index(&canonical)
            .map_or(-1, |n| n as i32)
    }
    pub fn is_favorite(&self, id: &str) -> bool {
        self.state.borrow().favorites.iter().any(|a| a == id)
    }
    pub fn set_category(&self, id: &str) {
        let mut s = self.state.borrow_mut();
        let next = if id == "Favorites" || s.available.contains(id) {
            id
        } else {
            "All"
        };
        if next == s.category {
            return;
        }
        s.category = next.into();
        drop(s);
        self.update_rows();
    }
    pub fn search(&self, key: &str) {
        let key = key.trim_matches(|c: char| c == ' ' || ('\t'..='\r').contains(&c));
        let mut s = self.state.borrow_mut();
        if key == s.search {
            return;
        }
        s.search = key.into();
        drop(s);
        self.update_rows();
    }
    pub fn set_favorite(&self, id: &str, value: bool) {
        let mut s = self.state.borrow_mut();
        if !s.loaded
            || id.is_empty()
            || LaunchpadItem::is_folder_id(id)
            || s.favorites.iter().any(|a| a == id) == value
        {
            return;
        }
        if value {
            if s.item(id).is_none() {
                return;
            }
            s.favorites.push(id.into());
        } else {
            s.favorites.retain(|a| a != id);
        }
        let update = s.category == "Favorites" && s.search.is_empty();
        drop(s);
        if update {
            self.update_rows();
        }
        self.delay_save();
    }
    fn update_rows(&self) {
        let s = self.state.borrow();
        let mut results = vec![];
        if !s.filtered() {
            results = s.items.clone();
        } else if s.search.is_empty() && s.category == "Favorites" {
            results = s
                .favorites
                .iter()
                .filter_map(|id| s.item(id).cloned())
                .collect();
        } else {
            let include = |a: &LaunchpadItem| {
                if s.search.is_empty() {
                    a.categories.contains(&s.category)
                } else {
                    [&a.name, &a.generic_name, &a.comment, &a.id]
                        .into_iter()
                        .any(|v| contains_ignoring_case(v, &s.search))
                }
            };
            for a in &s.items {
                if !a.is_folder() && include(a) {
                    results.push(a.clone());
                }
                for c in &a.children {
                    if include(c) {
                        results.push(c.clone());
                    }
                }
            }
            if s.search.is_empty() {
                let locale = Locale::system();
                results.sort_unstable_by(|a, b| {
                    locale
                        .compare(&a.name, &b.name)
                        .then_with(|| a.id.cmp(&b.id))
                });
            }
        }
        drop(s);
        self.rows.sync(&results, |x| &x.id, same_content);
    }
    fn reconcile(&self) -> bool {
        if !self.state.borrow().loaded || self.apps.is_loading() {
            return false;
        }
        self.state.borrow_mut().reconcile(self.apps.applications());
        self.catalog_changed.emit(());
        true
    }
    fn on_applications_changed(&self) {
        if self.reconcile() {
            self.update_rows();
            self.delay_save();
        }
    }
    fn delay_save(&self) {
        let mut s = self.state.borrow_mut();
        if s.reorder.is_some() {
            s.save_pending = true;
            return;
        }
        drop(s);
        let _ = self.timer.start_with(Self::SAVE_DELAY);
    }
    pub fn save(&self) {
        let s = self.state.borrow();
        if !s.loaded || s.first {
            return;
        }
        self.timer.stop();
        let items = s.items_with_absent();
        let favorites = s.favorites.clone();
        drop(s);
        write_settings(self.path.clone(), move |settings| {
            let order: Vec<_> = items.iter().map(|a| a.id.clone()).collect();
            let new: Vec<_> = items
                .iter()
                .flat_map(|a| {
                    if a.is_folder() {
                        a.children.iter().collect::<Vec<_>>()
                    } else {
                        vec![a]
                    }
                })
                .filter(|a| a.new_installed)
                .map(|a| a.id.clone())
                .collect();
            settings.remove("Launchpad");
            settings.set_string_list("Launchpad/order", &order);
            settings.set_string_list("Launchpad/newAppIds", &new);
            settings.set_string_list("Launchpad/favoriteIds", &favorites);
            for a in items.iter().filter(|a| a.is_folder()) {
                let group = format!("Launchpad/Folder{}", a.number());
                settings.set_value(&format!("{group}/name"), &a.name);
                let children: Vec<_> = a.children.iter().map(|c| c.id.clone()).collect();
                settings.set_string_list(&format!("{group}/apps"), &children);
            }
        });
    }
    fn changed(&self) {
        self.state.borrow_mut().update_badges();
        self.update_rows();
        self.delay_save();
    }
    pub fn clear_new_installed(&self, ids: &[String]) {
        let mut s = self.state.borrow_mut();
        let mut changed = false;
        for id in ids {
            let canonical = self
                .apps
                .by_path(Path::new(id))
                .map(|e| e.id.clone())
                .unwrap_or(id.clone());
            if let Some(a) = (!LaunchpadItem::is_folder_id(&canonical))
                .then(|| s.item_mut(&canonical))
                .flatten()
            {
                if a.new_installed {
                    a.new_installed = false;
                    changed = true;
                }
            } else {
                s.opened_unknown.insert(id.clone());
            }
        }
        drop(s);
        if changed {
            self.changed();
        }
    }
    pub fn move_item(&self, from: i32, to: i32) {
        let mut s = self.state.borrow_mut();
        if from == to
            || s.filtered()
            || from < 0
            || to < 0
            || from as usize >= s.items.len()
            || to as usize >= s.items.len()
        {
            return;
        }
        let item = s.items.remove(from as usize);
        s.items.insert(to as usize, item);
        drop(s);
        self.update_rows();
        self.delay_save();
    }
    pub fn begin_reorder(&self) {
        let mut s = self.state.borrow_mut();
        s.reorder = Some(s.items.clone());
        s.save_due_before = self.timer.is_active();
        self.timer.stop();
        s.save_pending = false;
    }
    pub fn end_reorder(&self, keep: bool) {
        let mut s = self.state.borrow_mut();
        let Some(mut base) = s.reorder.take() else {
            return;
        };
        let mut save = std::mem::take(&mut s.save_due_before);
        let pending = std::mem::take(&mut s.save_pending);
        if keep {
            save |= pending;
            drop(s);
        } else {
            let before = base.clone();
            let mut new = BTreeMap::new();
            for a in &s.items {
                new.insert(a.id.clone(), a.new_installed);
                for c in &a.children {
                    new.insert(c.id.clone(), c.new_installed);
                }
            }
            let mut seen = BTreeSet::new();
            for a in &mut base {
                for c in &mut a.children {
                    if let Some(n) = new.get(&c.id) {
                        c.new_installed = *n;
                    }
                    seen.insert(c.id.clone());
                }
                if !a.is_folder()
                    && let Some(n) = new.get(&a.id)
                {
                    a.new_installed = *n;
                }
                seen.insert(a.id.clone());
            }
            base.extend(
                s.items
                    .iter()
                    .filter(|a| !a.is_folder() && !seen.contains(&a.id))
                    .cloned(),
            );
            s.items = base;
            drop(s);
            self.reconcile();
            self.update_rows();
            save |= self.state.borrow().items != before;
        }
        if save {
            self.delay_save();
        }
    }
    pub fn create_folder(&self, id: &str, name: &str) -> String {
        let i = self.find_by_id(id);
        let mut s = self.state.borrow_mut();
        if i < 0 || s.filtered() || s.items[i as usize].is_folder() {
            return String::new();
        }
        let folder = s.new_folder_id();
        let a = std::mem::take(&mut s.items[i as usize]);
        s.items[i as usize] = LaunchpadItem {
            id: folder.clone(),
            name: name.into(),
            children: vec![a],
            ..Default::default()
        };
        drop(s);
        self.changed();
        folder
    }
    pub fn merge(&self, id: &str, target: &str, name: &str) -> String {
        let target = self
            .apps
            .by_path(Path::new(target))
            .map(|e| e.id.clone())
            .unwrap_or(target.into());
        let mut s = self.state.borrow_mut();
        if s.filtered()
            || id == target
            || LaunchpadItem::is_folder_id(id)
            || s.top_index(&target).is_none()
            || s.folder_of(id) == target
        {
            return String::new();
        }
        let Some(app) = s.take(id) else {
            return String::new();
        };
        let Some(index) = s.top_index(&target) else {
            unreachable!("source target survived move")
        };
        if !s.items[index].is_folder() {
            let folder = s.new_folder_id();
            let a = std::mem::take(&mut s.items[index]);
            s.items[index] = LaunchpadItem {
                id: folder,
                name: name.into(),
                children: vec![a],
                ..Default::default()
            };
        }
        s.items[index].children.push(app);
        let id = s.items[index].id.clone();
        drop(s);
        self.changed();
        id
    }
    pub fn remove_from_folder(&self, id: &str) {
        let mut s = self.state.borrow_mut();
        let folder = s.folder_of(id);
        if s.filtered() || folder.is_empty() {
            return;
        }
        let index = s.top_index(&folder).unwrap();
        let count = s.items.len();
        let app = s.take(id).unwrap();
        let stays = s.items.len() == count;
        s.items.insert(index + usize::from(stays), app);
        drop(s);
        self.changed();
    }
    pub fn move_in_folder(&self, folder: &str, from: i32, to: i32) {
        let mut s = self.state.borrow_mut();
        if s.filtered() || from == to || from < 0 || to < 0 {
            return;
        }
        let Some(i) = s.top_index(folder) else {
            return;
        };
        let c = &mut s.items[i].children;
        if from as usize >= c.len() || to as usize >= c.len() {
            return;
        }
        let a = c.remove(from as usize);
        c.insert(to as usize, a);
        drop(s);
        self.changed();
    }
    pub fn rename_folder(&self, folder: &str, name: &str) {
        let mut s = self.state.borrow_mut();
        let Some(i) = s.top_index(folder) else {
            return;
        };
        let a = &mut s.items[i];
        if !a.is_folder() || a.name == name {
            return;
        }
        a.name = name.into();
        drop(s);
        self.changed();
    }
    pub fn ungroup_folder(&self, folder: &str) {
        let mut s = self.state.borrow_mut();
        let Some(i) = s.top_index(folder) else {
            return;
        };
        if s.filtered() || !s.items[i].is_folder() {
            return;
        }
        let a = s.items.remove(i);
        s.items.splice(i..i, a.children);
        drop(s);
        self.changed();
    }
    pub fn launch_row(&self, row: i32) -> bool {
        if row < 0 {
            return false;
        }
        self.rows()
            .get(row as usize)
            .is_some_and(|a| self.launch(&a.id))
    }
    fn entry(&self, id: &str) -> Option<DesktopEntryPtr> {
        self.apps
            .by_id(id)
            .or_else(|| self.apps.by_path(Path::new(id)))
    }
    pub fn launch(&self, id: &str) -> bool {
        let Some(e) = self.entry(id) else {
            return false;
        };
        self.clear_new_installed(&[e.id.clone()]);
        if e.bundle && e.exec.is_empty() {
            self.launcher.open_bundle(&e.path);
        } else {
            let cmd = e.command();
            if cmd.is_empty() {
                return false;
            }
            self.launcher.command(&cmd, &e.working_directory, &e.id);
        }
        self.application_launched.emit(());
        true
    }
    /// Explicit desktop directory from the host, no hidden test interaction with the user's desktop.
    pub fn send_to_desktop(&self, id: &str, desktop: PathBuf) {
        let Some(e) = self.entry(id) else {
            return;
        };
        let source = e.path.clone();
        file_thread().post(move || {
            let Some(name) = Path::new(&source).file_name() else {
                return;
            };
            let _ = std::os::unix::fs::symlink(&source, desktop.join(name));
        });
    }
}
impl Drop for LaunchpadModel {
    fn drop(&mut self) {
        self.save();
        wait_for_file_thread();
    }
}
pub struct LaunchpadPageModel {
    source: Rc<LaunchpadModel>,
    rows: SyncedList<String>,
    start: Cell<i32>,
    limit: Cell<i32>,
    subscriptions: RefCell<Vec<Subscription>>,
}
impl LaunchpadPageModel {
    pub fn new(source: Rc<LaunchpadModel>) -> Rc<Self> {
        let p = Rc::new(Self {
            source,
            rows: Default::default(),
            start: Default::default(),
            limit: Default::default(),
            subscriptions: Default::default(),
        });
        let mut sub = p.subscriptions.borrow_mut();
        let signals = p.source.signals();
        for signal in [
            &signals.rows_inserted,
            &signals.rows_removed,
            &signals.row_moved,
        ] {
            let w = Rc::downgrade(&p);
            sub.push(signal.connect(move |_| {
                if let Some(p) = w.upgrade() {
                    p.sync();
                }
            }));
        }
        let w = Rc::downgrade(&p);
        sub.push(signals.model_reset.connect(move |_| {
            if let Some(p) = w.upgrade() {
                p.sync();
            }
        }));
        let w = Rc::downgrade(&p);
        sub.push(signals.data_changed.connect(move |(first, last)| {
            if let Some(p) = w.upgrade() {
                for row in 0..p.count() {
                    let s = p.source_row(row);
                    if s >= first && s <= last {
                        p.rows.signals.data_changed.emit((row, row));
                    }
                }
            }
        }));
        drop(sub);
        p.sync();
        p
    }
    pub fn signals(&self) -> &ListModelSignals {
        &self.rows.signals
    }
    pub fn count(&self) -> i32 {
        self.rows.rows().len() as i32
    }
    pub fn start_index(&self) -> i32 {
        self.start.get()
    }
    pub fn limit_count(&self) -> i32 {
        self.limit.get()
    }
    pub fn set_start_index(&self, v: i32) {
        if self.start.replace(v) != v {
            self.sync();
        }
    }
    pub fn set_limit_count(&self, v: i32) {
        if self.limit.replace(v) != v {
            self.sync();
        }
    }
    fn range(&self, size: usize) -> std::ops::Range<usize> {
        let first = self.start.get().max(0) as usize;
        let end = self.start.get().saturating_add(self.limit.get()).max(0) as usize;
        first.min(size)..end.min(size).max(first.min(size))
    }
    fn sync(&self) {
        let source = self.source.rows();
        let ids: Vec<_> = source[self.range(source.len())]
            .iter()
            .map(|a| a.id.clone())
            .collect();
        self.rows.sync(&ids, |s| s.as_str(), |_, _| true);
    }
    pub fn source_row(&self, row: i32) -> i32 {
        if row < 0 {
            return -1;
        }
        let ids = self.rows.rows();
        let Some(id) = ids.get(row as usize) else {
            return -1;
        };
        let source = self.source.rows();
        self.range(source.len())
            .find(|&i| source[i].id == *id)
            .map_or(-1, |i| i as i32)
    }
    pub fn item(&self, row: i32) -> Option<LaunchpadItem> {
        let i = self.source_row(row);
        if i < 0 {
            None
        } else {
            self.source.rows().get(i as usize).cloned()
        }
    }
}
