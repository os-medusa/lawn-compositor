// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! Non-rendering state of LaunchpadView from launchpad_view.{h,cpp}. Native
//! embedded layout/painting and actual touch/drag dispatch remain host work.
use super::{
    launchpad::Launchpad,
    launchpad_category::{CATEGORIES, Category, FAVORITES},
    launchpad_drag::LaunchpadDrag,
    launchpad_folder_view::FolderView,
    launchpad_menu::{self, Action, Entry},
    launchpad_metrics::{Direction, LaunchpadMetrics, move_launchpad_selection},
    launchpad_model::{LaunchpadItem, LaunchpadModel},
    launchpad_navigation::register_launchpad_glyphs,
    launchpad_search_field::SearchField,
};
use crate::shell::common::file_theme_icon::FileIconCache;
use lawn_toolkit::base::{
    event_loop::EventLoop, geometry::Size, signal::Subscription, timer::Timer,
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::{Duration, Instant},
};
#[derive(Clone)]
struct IconPreload {
    cache: Rc<FileIconCache>,
    theme: String,
    scale: f64,
    repaint: Rc<dyn Fn()>,
    lifetime: Rc<()>,
}
pub struct LaunchpadView {
    controller: Rc<Launchpad>,
    drag: Rc<LaunchpadDrag>,
    model: Rc<LaunchpadModel>,
    metrics: RefCell<LaunchpadMetrics>,
    shown: Cell<bool>,
    page: Cell<i32>,
    home: Cell<i32>,
    before_search: Cell<i32>,
    selected: Cell<i32>,
    search: RefCell<String>,
    field: RefCell<SearchField>,
    folder: RefCell<FolderView>,
    search_timer: Rc<Timer>,
    wheel_timer: Rc<Timer>,
    preload_timer: Rc<Timer>,
    icons: RefCell<Option<IconPreload>>,
    preloaded_names: RefCell<Vec<String>>,
    preloaded_key: RefCell<String>,
    alive: Rc<()>,
    wheel: Cell<f64>,
    settle_until: Cell<Option<Instant>>,
    menu: Cell<bool>,
    subscriptions: RefCell<Vec<Subscription>>,
}
impl LaunchpadView {
    pub fn new(ev: &Rc<EventLoop>, controller: Rc<Launchpad>, size: Size) -> Rc<Self> {
        register_launchpad_glyphs();
        let drag = LaunchpadDrag::new(ev, controller.clone());
        let a = Rc::new(Self {
            drag,
            model: controller.applications().clone(),
            controller,
            metrics: LaunchpadMetrics::compute(size).into(),
            shown: Default::default(),
            page: (-1).into(),
            home: 0.into(),
            before_search: (-1).into(),
            selected: (-1).into(),
            search: Default::default(),
            field: Default::default(),
            folder: Default::default(),
            search_timer: Timer::new(ev),
            wheel_timer: Timer::new(ev),
            preload_timer: Timer::new(ev),
            icons: Default::default(),
            preloaded_names: Default::default(),
            preloaded_key: Default::default(),
            alive: Rc::new(()),
            wheel: 0.0.into(),
            settle_until: Default::default(),
            menu: Default::default(),
            subscriptions: Default::default(),
        });
        let w = Rc::downgrade(&a);
        a.search_timer.set_single_shot(true);
        a.search_timer.on_timeout(move |_| {
            if let Some(a) = w.upgrade() {
                let t = a.search.borrow().clone();
                a.apply_search(&t);
            }
        });
        let w = Rc::downgrade(&a);
        a.wheel_timer.set_single_shot(true);
        a.wheel_timer.on_timeout(move |_| {
            if let Some(a) = w.upgrade() {
                a.wheel.set(0.);
            }
        });
        let w = Rc::downgrade(&a);
        a.preload_timer.set_single_shot(true);
        a.preload_timer.set_interval(Duration::ZERO);
        a.preload_timer.on_timeout(move |_| {
            if let Some(a) = w.upgrade() {
                a.preload_icons();
            }
        });
        let mut s = a.subscriptions.borrow_mut();
        for signal in [
            &a.model.signals().rows_inserted,
            &a.model.signals().rows_removed,
            &a.model.signals().row_moved,
            &a.model.signals().data_changed,
        ] {
            let w = Rc::downgrade(&a);
            s.push(signal.connect(move |_| {
                if let Some(a) = w.upgrade() {
                    a.sync();
                }
            }));
        }
        let w = Rc::downgrade(&a);
        s.push(a.model.signals().model_reset.connect(move |_| {
            if let Some(a) = w.upgrade() {
                a.sync();
            }
        }));
        let w = Rc::downgrade(&a);
        s.push(a.controller.show_window.connect(move |_| {
            if let Some(a) = w.upgrade() {
                a.set_shown(true);
            }
        }));
        let w = Rc::downgrade(&a);
        s.push(a.controller.hide_window.connect(move |_| {
            if let Some(a) = w.upgrade() {
                a.set_shown(false);
            }
        }));
        let w = Rc::downgrade(&a);
        s.push(a.model.application_launched.connect(move |_| {
            if let Some(a) = w.upgrade() {
                a.controller.hide();
            }
        }));
        let w = Rc::downgrade(&a);
        s.push(a.drag.edge_turn.connect(move |delta| {
            if let Some(a) = w.upgrade() {
                let page = a
                    .folder
                    .borrow()
                    .is_open()
                    .then(|| a.folder.borrow().page());
                if let Some(page) = page {
                    a.folder_go_to_page(page + delta);
                } else {
                    a.go_to_page(a.current_page().max(0) + delta);
                }
            }
        }));
        drop(s);
        a.model
            .clear_new_installed(&a.controller.take_opened_applications());
        a.sync();
        a
    }
    pub fn drag_controller(&self) -> &Rc<LaunchpadDrag> {
        &self.drag
    }
    pub fn begin_cell_drag(&self, id: &str, native_started: bool) -> bool {
        let folder = self.folder.borrow().folder().to_owned();
        self.drag
            .start(id, &folder, self.is_searching(), native_started)
    }
    pub fn context_entries(&self, id: &str) -> Vec<Entry> {
        launchpad_menu::entries(&self.controller, id, self.is_searching())
    }
    pub fn set_menu_open(&self, open: bool) {
        self.menu.set(open);
    }
    pub fn is_menu_open(&self) -> bool {
        self.menu.get()
    }
    pub fn context_action(
        &self,
        id: &str,
        action: Action,
        desktop: Option<std::path::PathBuf>,
    ) -> bool {
        let rows = self.context_entries(id);
        if !launchpad_menu::allows(&rows, &action) {
            return false;
        }
        self.menu.set(false);
        match action {
            Action::Open => {
                if LaunchpadItem::is_folder_id(id) {
                    self.open_folder(id, false);
                } else {
                    self.model.launch(id);
                }
            }
            Action::Rename => {
                self.open_folder(id, true);
            }
            Action::Ungroup => self.model.ungroup_folder(id),
            Action::NewFolder => {
                let created = self
                    .model
                    .create_folder(id, &launchpad_menu::new_folder_name(&self.model));
                if !created.is_empty() {
                    self.open_folder(&created, true);
                }
            }
            Action::RemoveFromFolder => self.model.remove_from_folder(id),
            Action::MoveToFolder(target) => {
                self.model
                    .merge(id, &target, &launchpad_menu::new_folder_name(&self.model));
            }
            Action::SendToDesktop => {
                let Some(path) = desktop else {
                    return false;
                };
                self.model.send_to_desktop(id, path);
            }
            Action::SendToDock => self.controller.send_to_dock(id),
            Action::RemoveFromDock => self.controller.remove_from_dock(id),
            Action::SetFavorite(value) => self.model.set_favorite(id, value),
        }
        true
    }
    pub fn metrics(&self) -> LaunchpadMetrics {
        self.metrics.borrow().clone()
    }
    pub fn set_size(&self, size: Size) {
        self.metrics.replace(LaunchpadMetrics::compute(size));
        self.sync();
    }
    pub fn page_total(&self) -> i32 {
        self.metrics.borrow().pages_for(self.model.count())
    }
    pub fn current_page(&self) -> i32 {
        self.page.get()
    }
    pub fn selected_index(&self) -> i32 {
        self.selected.get()
    }
    pub fn is_searching(&self) -> bool {
        !self
            .search
            .borrow()
            .trim_matches(|c: char| c == ' ' || ('\t'..='\r').contains(&c))
            .is_empty()
    }
    pub fn categories(&self) -> Vec<&'static Category> {
        let available = self.model.available_categories();
        std::iter::once(&FAVORITES)
            .chain(CATEGORIES.iter().filter(|g| available.contains(g.id)))
            .collect()
    }
    pub fn display_category(&self) -> String {
        if self.is_searching() {
            "All".into()
        } else {
            self.model.category()
        }
    }
    pub fn grid_title(&self) -> &'static str {
        if self.is_searching() {
            return "Search results";
        }
        let id = self.model.category();
        if id == "All" {
            "My apps"
        } else if id == "Favorites" {
            "Favorites"
        } else {
            CATEGORIES
                .iter()
                .find(|c| c.id == id)
                .map_or("My apps", |c| c.label)
        }
    }
    pub fn empty_favorites(&self) -> bool {
        self.model.count() == 0 && !self.is_searching() && self.model.category() == "Favorites"
    }
    pub fn not_found(&self) -> bool {
        self.model.count() == 0 && self.is_searching()
    }
    /// The actual embedded content host supplies its one shared native
    /// icon raster cache, current theme/scale and paint invalidation callback.
    /// No ambient theme lookup or extra renderer is introduced in this view.
    pub fn follow_icon_cache(
        &self,
        cache: Rc<FileIconCache>,
        theme: String,
        scale: f64,
        repaint: Rc<dyn Fn()>,
    ) {
        self.icons.replace(Some(IconPreload {
            cache,
            theme,
            scale,
            repaint,
            lifetime: Rc::new(()),
        }));
        self.preloaded_names.borrow_mut().clear();
        self.preloaded_key.borrow_mut().clear();
        if self.shown.get() {
            self.preload_icons();
        } else {
            let _ = self.preload_timer.start();
        }
    }
    pub fn icon_environment_changed(&self, theme: String, scale: f64) {
        if let Some(context) = self.icons.borrow_mut().as_mut() {
            context.theme = theme;
            context.scale = scale;
            let _ = self.preload_timer.start();
        }
    }
    pub fn clear_icon_cache(&self) {
        self.preload_timer.stop();
        self.icons.borrow_mut().take();
        self.preloaded_names.borrow_mut().clear();
        self.preloaded_key.borrow_mut().clear();
    }
    // Source LaunchpadView::preloadIcons. All items (not just current filtered
    // page) and folder children are sorted/deduplicated before the pool warms.
    pub fn preload_icons(&self) {
        self.preload_timer.stop();
        let Some(context) = self.icons.borrow().clone() else {
            return;
        };
        let metrics = self.metrics();
        if metrics.width <= 0 {
            return;
        }
        let mut names = vec![];
        let name = |item: &LaunchpadItem| {
            if item.icon_name.is_empty() {
                "application-x-desktop".into()
            } else {
                item.icon_name.clone()
            }
        };
        for item in self.model.all_items() {
            if !item.is_folder() {
                names.push(name(&item));
            }
            for child in &item.children {
                names.push(name(child));
            }
        }
        names.sort();
        names.dedup();
        // C++ std::to_string(double) used the six-decimal scale for this key.
        let key = format!(
            "{}/{}@{:.6}",
            context.theme, metrics.icon_size, context.scale
        );
        if names.is_empty()
            || (*self.preloaded_names.borrow() == names && *self.preloaded_key.borrow() == key)
        {
            return;
        }
        self.preloaded_names.replace(names.clone());
        self.preloaded_key.replace(key);
        let alive = Rc::downgrade(&self.alive);
        let attached = Rc::downgrade(&context.lifetime);
        let repaint = context.repaint.clone();
        context.cache.preload(
            &context.theme,
            names,
            metrics.icon_size,
            context.scale,
            Some(Box::new(move || {
                if alive.upgrade().is_some() && attached.upgrade().is_some() {
                    repaint();
                }
            })),
        );
    }
    fn sync(&self) {
        if self.icons.borrow().is_some() {
            let _ = self.preload_timer.start();
        }
        let total = self.page_total();
        self.page.set(if total == 0 {
            -1
        } else {
            self.page.get().clamp(0, total - 1)
        });
        self.selected
            .set(self.selected.get().min(self.model.count() - 1));
        self.folder
            .borrow_mut()
            .sync(&self.model, &self.metrics.borrow());
    }
    pub fn jump_to_page(&self, page: i32) {
        let n = self.page_total();
        if n > 0 {
            self.page.set(page.clamp(0, n - 1));
        }
        self.settle_until.set(None);
    }
    pub fn go_to_page(&self, page: i32) {
        if page >= 0 && page < self.page_total() && page != self.page.get() {
            self.page.set(page);
            let until = Instant::now() + Duration::from_millis(300);
            self.settle_until.set(Some(until));
            self.drag.content_settling(until);
        }
    }
    pub fn set_shown(&self, shown: bool) {
        if self.shown.replace(shown) == shown {
            return;
        }
        self.field.borrow_mut().set_animated(shown);
        if shown {
            self.preload_icons();
            return;
        }
        self.field.borrow_mut().focus_changed(false);
        self.field.borrow_mut().update_placeholder("", "");
        self.menu.set(false);
        self.settle_until.set(None);
        self.search_timer.stop();
        self.search.replace(String::new());
        self.apply_search("");
        if self.model.category() != "All" {
            self.select_category("All");
        }
        self.selected.set(-1);
        self.folder.borrow_mut().close();
        self.drag.finish(false);
    }
    pub fn select_category(&self, id: &str) {
        self.folder.borrow_mut().close();
        self.field.borrow_mut().focus_changed(false);
        self.search_timer.stop();
        if !self.search.borrow().is_empty() {
            self.search.replace(String::new());
            self.field.borrow_mut().update_placeholder("", "");
            self.apply_search("");
        }
        if id != self.model.category() {
            if self.model.category() == "All" {
                self.home.set(self.page.get().max(0));
            }
            self.model.set_category(id);
            self.jump_to_page(if self.model.category() == "All" {
                self.home.get()
            } else {
                0
            });
            self.selected.set(-1);
        }
    }
    fn apply_search(&self, text: &str) {
        let text = text.trim_matches(|c: char| c == ' ' || ('\t'..='\r').contains(&c));
        if !text.is_empty() {
            self.folder.borrow_mut().close();
            if self.before_search.get() < 0 {
                self.before_search.set(self.page.get().max(0));
            }
        }
        self.model.search(text);
        if !text.is_empty() {
            self.jump_to_page(0);
        } else if self.before_search.get() >= 0 {
            self.jump_to_page(self.before_search.replace(-1));
        }
        self.selected
            .set(if !text.is_empty() && self.model.count() > 0 {
                0
            } else {
                -1
            });
    }
    pub fn search_field_state(&self) -> SearchField {
        *self.field.borrow()
    }
    pub fn update_preedit(&self, preedit: &str) {
        self.field
            .borrow_mut()
            .update_placeholder(&self.search.borrow(), preedit);
    }
    pub fn set_search_focused(&self, focused: bool) {
        self.field.borrow_mut().focus_changed(focused);
    }
    pub fn tick_search_field(&self, ms: f64) {
        self.field.borrow_mut().tick(ms);
    }
    pub fn set_search_text(&self, text: &str) {
        self.search.replace(text.into());
        self.field.borrow_mut().update_placeholder(text, "");
        if self.is_searching() {
            let _ = self.search_timer.start_with(Duration::from_millis(150));
        } else {
            self.search_timer.stop();
            self.apply_search("");
        }
    }
    pub fn flush_search(&self) {
        if self.search_timer.is_active() {
            self.search_timer.stop();
            let text = self.search.borrow().clone();
            self.apply_search(&text);
        }
    }
    pub fn move_selection(&self, d: Direction) {
        let m = self.metrics.borrow().clone();
        if self.folder.borrow().is_open() {
            self.folder.borrow_mut().move_selection(&self.model, &m, d);
            return;
        }
        let n = move_launchpad_selection(
            self.selected.get(),
            self.page.get(),
            self.model.count(),
            m.columns,
            m.page_count,
            d,
        );
        if n >= 0 {
            self.selected.set(n);
            self.go_to_page(n / m.page_count);
        }
    }
    pub fn launch_selected(&self) {
        self.flush_search();
        if self.folder.borrow().is_open() {
            let id = self
                .folder
                .borrow()
                .selected_for_launch(&self.model, &self.metrics.borrow());
            if let Some(id) = id {
                self.model.launch(&id);
            }
            return;
        }
        let index = self.selected.get();
        if index >= 0 {
            if let Some(a) = self.model.rows().get(index as usize) {
                if a.is_folder() {
                    self.open_folder(&a.id, false);
                } else {
                    self.model.launch_row(index);
                }
            }
        } else if self.is_searching() && self.model.count() > 0 {
            self.model.launch_row(0);
        }
    }
    pub fn open_folder(&self, id: &str, edit_name: bool) -> bool {
        if self.is_searching() {
            return false;
        }
        self.menu.set(false);
        self.folder.borrow_mut().open(&self.model, id, edit_name)
    }
    pub fn folder_snapshot(&self) -> FolderView {
        self.folder.borrow().clone()
    }
    pub fn close_folder(&self) {
        self.folder.borrow_mut().close();
    }
    pub fn folder_go_to_page(&self, page: i32) {
        self.folder
            .borrow_mut()
            .go_to_page(page, &self.model, &self.metrics.borrow());
    }
    pub fn key(&self, sym: u32, text: &str, nonshift_modifiers: bool, search_field: bool) -> bool {
        use xkbcommon::xkb::keysyms;
        if self.folder.borrow().is_open() && sym == keysyms::KEY_Tab && !nonshift_modifiers {
            let mut f = self.folder.borrow_mut();
            let v = f.name_focus();
            f.set_name_focus(!v);
            return true;
        }
        match sym {
            keysyms::KEY_Escape => {
                if self.folder.borrow().is_open() {
                    self.close_folder();
                } else {
                    self.controller.hide();
                }
                true
            }
            keysyms::KEY_Left | keysyms::KEY_Right | keysyms::KEY_Up | keysyms::KEY_Down => {
                if search_field {
                    self.flush_search();
                    if matches!(sym, keysyms::KEY_Left | keysyms::KEY_Right)
                        && self.model.count() == 0
                    {
                        return false;
                    }
                }
                self.move_selection(match sym {
                    keysyms::KEY_Left => Direction::Left,
                    keysyms::KEY_Right => Direction::Right,
                    keysyms::KEY_Up => Direction::Up,
                    _ => Direction::Down,
                });
                true
            }
            keysyms::KEY_Return | keysyms::KEY_KP_Enter => {
                self.launch_selected();
                true
            }
            _ => {
                if !nonshift_modifiers
                    && text
                        .as_bytes()
                        .first()
                        .is_some_and(|&c| c >= 0x20 && c != 0x7f)
                {
                    self.close_folder();
                    self.set_search_focused(true);
                    self.set_search_text(text);
                    true
                } else {
                    false
                }
            }
        }
    }
    pub fn wheel(&self, value120x: f64, value120y: f64) {
        let delta = if value120y != 0. {
            -value120y
        } else {
            -value120x
        };
        if delta == 0. {
            return;
        }
        let _ = self.wheel_timer.start_with(Duration::from_millis(250));
        if self.settle_until.get().is_some_and(|t| Instant::now() < t) {
            self.wheel.set(0.);
            return;
        }
        if (self.wheel.get() > 0.) != (delta > 0.) {
            self.wheel.set(0.);
        }
        let accum = self.wheel.get() + delta;
        self.wheel.set(accum);
        if accum.abs() >= 120. {
            self.wheel.set(0.);
            self.go_to_page(self.page.get().max(0) + if delta > 0. { -1 } else { 1 });
        }
    }
}
