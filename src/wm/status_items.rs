// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{
    shell_surface::{Role, ShellSurface},
    window::Window,
    window_manager::{ManagerObserverId, WindowManager},
    window_manager_observer::WindowManagerObserver,
};
use crate::compositor::{
    fence_watch::SurfaceDispatcher,
    sub_surface::{SubSurfaceId, SurfaceHierarchy, SurfaceId},
    surface_observer::{ObserverId, ReceivedCommit, SurfaceObserver},
};
use lawn_toolkit::base::{
    geometry::{Point, Rect, Size},
    signal::Signal,
};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, VecDeque},
    rc::{Rc, Weak},
};
const MAX_OUTSTANDING_CONFIGURES: usize = 128;
const MAX_REMEMBERED_PLACES: usize = 4096;
const MAX_ITEMS: usize = 1024;
const MAX_ITEMS_PER_OWNER: usize = 64;
pub const MAX_IDENTIFIER_BYTES: usize = 256;
// Untrusted rectangles must not overflow geometry helpers before containment.
fn bounded_area(area: Rect, size: Size) -> bool {
    !area.is_empty()
        && area.x() >= 0
        && area.y() >= 0
        && i64::from(area.x()) + i64::from(area.width()) <= i64::from(size.width)
        && i64::from(area.y()) + i64::from(area.height()) <= i64::from(size.height)
}

#[derive(Default)]
pub struct StatusItemClient {
    pub configure: Option<Rc<dyn Fn(i32, i32) -> u32>>,
    pub appearance: Option<Rc<dyn Fn(bool, u32)>>,
    pub highlight: Option<Rc<dyn Fn(bool)>>,
    pub placed: Option<Rc<dyn Fn(Rect)>>,
    pub unconfigured_buffer: Option<Rc<dyn Fn()>>,
}
pub struct StatusItem {
    this: Weak<Self>,
    items: RefCell<Weak<StatusItems>>,
    dispatcher: SurfaceDispatcher,
    surface: Cell<Option<SurfaceId>>,
    observer: Cell<Option<ObserverId>>,
    owner: String,
    client: StatusItemClient,
    identifier: RefCell<String>,
    subsurface: Cell<Option<SubSurfaceId>>,
    position: Cell<Point>,
    serials: RefCell<VecDeque<u32>>,
    configured: Cell<bool>,
    configure_deferred: Cell<bool>,
    width: Cell<i32>,
    content_height: Cell<i32>,
    highlight_requested: Cell<bool>,
    highlighted: Cell<bool>,
    highlight_sent: Cell<bool>,
    sent_rect: Cell<Option<Rect>>,
    retired: Cell<bool>,
}
impl StatusItem {
    pub fn new(
        t: &mut SurfaceHierarchy,
        items: &Rc<StatusItems>,
        surface: SurfaceId,
        owner: String,
        client: StatusItemClient,
    ) -> Option<Rc<Self>> {
        if items.retired.get()
            || t.surface(surface).is_none()
            || t.has_role(surface)
            || !items.can_add(&owner)
        {
            return None;
        }
        let this = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            items: RefCell::new(Rc::downgrade(items)),
            dispatcher: items.dispatcher.clone(),
            surface: Cell::new(Some(surface)),
            observer: Cell::new(None),
            owner,
            client,
            identifier: RefCell::default(),
            subsurface: Cell::new(None),
            position: Cell::default(),
            serials: RefCell::default(),
            configured: Cell::new(false),
            configure_deferred: Cell::new(false),
            width: Cell::new(0),
            content_height: Cell::new(0),
            highlight_requested: Cell::new(false),
            highlighted: Cell::new(false),
            highlight_sent: Cell::new(false),
            sent_rect: Cell::new(None),
            retired: Cell::new(false),
        });
        if !t.claim_status_role(surface) {
            return None;
        }
        let observer: Rc<dyn SurfaceObserver> = this.clone();
        this.observer
            .set(t.add_surface_observer(surface, &observer));
        items.add(&this);
        if items.bar_surface().is_some() {
            this.send_appearance();
            this.update_highlight();
            this.configure();
        }
        Some(this)
    }
    fn registry(&self) -> Option<Rc<StatusItems>> {
        self.items.borrow().upgrade()
    }
    pub fn surface(&self) -> Option<SurfaceId> {
        self.surface.get()
    }
    pub fn owner(&self) -> &str {
        &self.owner
    }
    pub fn identifier(&self) -> String {
        self.identifier.borrow().clone()
    }
    pub fn set_identifier(&self, value: String) {
        if value.len() > MAX_IDENTIFIER_BYTES || *self.identifier.borrow() == value {
            return;
        }
        self.identifier.replace(value);
        if let Some(items) = self.registry() {
            items.identifier_set(self);
        }
    }
    pub fn set_highlight_requested(&self, value: bool) {
        if self.highlight_requested.replace(value) != value {
            self.update_highlight();
        }
    }
    pub fn is_highlighted(&self) -> bool {
        self.highlighted.get()
    }
    pub fn update_highlight(&self) {
        let Some(items) = self.registry() else {
            return;
        };
        let popup_open = self.surface().is_some_and(|surface| {
            items.manager().is_some_and(|manager| {
                manager
                    .popup_grabs()
                    .iter()
                    .any(|p| p.popup_anchor_surface() == Some(surface))
            })
        });
        let highlighted = self.highlight_requested.get() || popup_open;
        if highlighted == self.highlighted.get() && self.highlight_sent.get() {
            return;
        }
        let changed = self.highlighted.replace(highlighted) != highlighted;
        self.highlight_sent.set(true);
        if let Some(callback) = &self.client.highlight {
            callback(highlighted);
        }
        if changed {
            items.item_changed();
        }
    }
    pub fn send_appearance(&self) {
        if let Some((items, callback)) = self.registry().zip(self.client.appearance.as_ref()) {
            callback(items.dark_appearance(), items.foreground());
        }
    }
    pub fn configure(&self) {
        let Some(items) = self.registry() else {
            return;
        };
        if self.surface().is_none() || items.height() <= 0 {
            return;
        }
        if self.serials.borrow().len() >= MAX_OUTSTANDING_CONFIGURES {
            self.configure_deferred.set(true);
            return;
        }
        self.configure_deferred.set(false);
        if let Some(callback) = &self.client.configure {
            let serial = callback(items.height(), items.max_width());
            if serial != 0 {
                self.serials.borrow_mut().push_back(serial);
            }
        }
    }
    pub fn acknowledge_configure(&self, serial: u32) -> bool {
        let mut serials = self.serials.borrow_mut();
        let Some(index) = serials.iter().position(|s| *s == serial) else {
            return false;
        };
        serials.drain(..=index);
        drop(serials);
        self.configured.set(true);
        if self.configure_deferred.get() {
            self.configure();
        }
        true
    }
    pub fn is_configured(&self) -> bool {
        self.configured.get()
    }
    pub fn width(&self) -> i32 {
        self.width.get()
    }
    pub fn is_shown(&self) -> bool {
        self.registry().is_some_and(|items| {
            self.surface().is_some()
                && self.is_configured()
                && self.width() > 0
                && self.content_height.get() == items.height()
                && self.width() <= items.max_width()
        })
    }
    pub fn popup_parent(&self) -> Option<Rc<ShellSurface>> {
        self.registry()?.bar_shell_surface()
    }
    pub fn adopt_popup(
        &self,
        t: &mut SurfaceHierarchy,
        popup: &Rc<ShellSurface>,
        bounds: Rect,
    ) -> bool {
        let Some((surface, parent)) = self.surface().zip(self.popup_parent()) else {
            return false;
        };
        if !self.is_placed() || !popup.set_popup(t, &parent, bounds) {
            return false;
        }
        popup.set_popup_anchor_surface(Some(surface));
        true
    }
    pub fn is_placed(&self) -> bool {
        self.subsurface.get().is_some()
    }
    pub fn position(&self) -> Point {
        self.position.get()
    }
    pub fn screen_rect(&self) -> Rect {
        let Some(items) = self
            .registry()
            .filter(|_| self.is_placed() && self.is_shown())
        else {
            return Rect::default();
        };
        let p = items.bar_origin() + self.position();
        Rect::new(p.x, p.y, self.width(), items.height())
    }
    pub fn send_placed(&self) {
        let rect = self.screen_rect();
        if self.sent_rect.replace(Some(rect)) == Some(rect) {
            return;
        }
        if let Some(callback) = &self.client.placed {
            callback(rect);
        }
    }
    pub fn place(&self, t: &mut SurfaceHierarchy, position: Point) {
        if !self.is_shown() {
            self.unplace(t);
            return;
        }
        let Some((surface, bar)) = self
            .surface()
            .zip(self.registry().and_then(|items| items.bar_surface()))
        else {
            return;
        };
        let slot = Rect::new(
            position.x,
            position.y,
            self.width(),
            self.content_height.get(),
        );
        let bar_size = t.surface(bar).map(|s| s.content_size()).unwrap_or_default();
        if !bounded_area(slot, bar_size)
            || self
                .registry()
                .and_then(|items| items.external_area.get())
                .is_some_and(|area| !area.contains_rect(slot))
        {
            self.unplace(t);
            return;
        }
        if let Some(role) = self.subsurface.get() {
            if t.role_parent(role) != Some(bar) {
                self.subsurface.set(None);
                t.destroy_subsurface(role);
            }
        }
        if self.subsurface.get().is_none() {
            let managed = self
                .registry()
                .is_some_and(|items| items.external_area.get().is_some());
            let Some(role) = t.create_status_subsurface(surface, bar, managed) else {
                return;
            };
            if !managed {
                t.set_commit_behavior(role, true);
            }
            self.subsurface.set(Some(role));
            self.position.set(Point::default());
        }
        let old = self.position.replace(position);
        let role = self.subsurface.get().unwrap();
        if self
            .registry()
            .is_some_and(|items| items.external_area.get().is_some())
        {
            if old != position {
                self.dismiss_popups(t, self.popup_parent());
            }
            if !t.apply_status_slot(role, position) {
                self.unplace(t);
                return;
            }
        } else if old != position {
            t.set_position(role, position);
        }
        self.send_placed();
    }
    pub fn unplace(&self, t: &mut SurfaceHierarchy) {
        let Some(role) = self.subsurface.get() else {
            return;
        };
        self.dismiss_popups(t, self.popup_parent());
        // The callback can have destroyed the item; only the live role is removed.
        if self.subsurface.get() == Some(role) {
            self.subsurface.set(None);
            t.destroy_subsurface(role);
        } else {
            return;
        }
        self.send_placed();
    }
    fn dismiss_popups(&self, t: &mut SurfaceHierarchy, parent: Option<Rc<ShellSurface>>) {
        if let Some((parent, surface)) = parent.zip(self.surface()) {
            dismiss_anchored_popups(t, &parent, surface);
        }
    }
    fn release_surface(&self, t: &mut SurfaceHierarchy, parent: Option<Rc<ShellSurface>>) {
        let Some(surface) = self.surface() else {
            return;
        };
        self.dismiss_popups(t, parent);
        if let Some(role) = self.subsurface.take() {
            t.destroy_subsurface(role);
        }
        // Source status role is permanent, even after destroying the item.
        if let Some(id) = self.observer.take() {
            t.remove_surface_observer(surface, id);
        }
        self.surface.set(None);
    }
    fn registry_gone(&self, t: &mut SurfaceHierarchy, parent: Option<Rc<ShellSurface>>) {
        self.release_surface(t, parent);
        self.items.replace(Weak::new());
    }
    pub fn shutdown(&self, t: &mut SurfaceHierarchy) {
        if self.retired.replace(true) {
            return;
        }
        self.release_surface(t, self.popup_parent());
        if let Some(items) = self.registry() {
            items.remove_identity(&self.this, &self.owner, &self.identifier());
        }
        self.items.replace(Weak::new());
    }
}
fn dismiss_anchored_popups(t: &mut SurfaceHierarchy, parent: &ShellSurface, surface: SurfaceId) {
    let popups: Vec<_> = parent
        .child_popups()
        .into_iter()
        .filter(|p| p.popup_anchor_surface() == Some(surface))
        .collect();
    for p in &popups {
        p.set_popup_anchor_surface(None);
    }
    for p in popups {
        if parent.child_popups().iter().any(|x| Rc::ptr_eq(x, &p)) {
            p.dismiss_popup(t);
        }
    }
}
impl SurfaceObserver for StatusItem {
    fn on_surface_destroying(&self, t: &mut SurfaceHierarchy, surface: SurfaceId) {
        if self.surface() != Some(surface) {
            return;
        }
        self.dismiss_popups(t, self.popup_parent());
        if let Some(role) = self.subsurface.take() {
            t.destroy_subsurface(role);
        }
        if let Some(id) = self.observer.take() {
            t.remove_surface_observer(surface, id);
        }
        self.surface.set(None);
        if let Some(items) = self.registry() {
            items.item_changed();
        }
    }
    fn on_surface_commit_requested(&self, _: &mut SurfaceHierarchy, commit: ReceivedCommit) {
        if self.surface() == Some(commit.surface) && !self.is_configured() && commit.attached_buffer
        {
            if let Some(callback) = &self.client.unconfigured_buffer {
                callback();
            }
        }
    }
    fn on_surface_commit(&self, t: &mut SurfaceHierarchy, surface: SurfaceId) {
        if let Some(size) = t.surface(surface).map(|s| s.content_size()) {
            self.observe_committed_size(t, surface, size, true);
        }
    }
    fn on_surface_cached_commit(&self, t: &mut SurfaceHierarchy, surface: SurfaceId) {
        if let Some(size) = t.surface(surface).map(|s| s.cached_content_size()) {
            self.observe_committed_size(t, surface, size, true);
        }
    }
    fn on_surface_cached_applied(&self, t: &mut SurfaceHierarchy, surface: SurfaceId) {
        if let Some(size) = t.surface(surface).map(|s| s.content_size()) {
            // Cache preparation already raised the parent's update request.
            // Refresh actual geometry, but do not emit the same request again.
            self.observe_committed_size(t, surface, size, false);
        }
    }
}
impl StatusItem {
    fn observe_committed_size(
        &self,
        t: &mut SurfaceHierarchy,
        surface: SurfaceId,
        size: Size,
        notify_content: bool,
    ) {
        if self.surface() != Some(surface) {
            return;
        }
        let width = if size.is_empty() { 0 } else { size.width };
        let height = if size.is_empty() { 0 } else { size.height };
        let width_changed = self.width.replace(width) != width;
        let height_changed = self.content_height.replace(height) != height;
        if self.is_placed()
            && (!self.is_shown()
                || (width_changed || height_changed)
                    && self
                        .registry()
                        .is_some_and(|items| items.external_area.get().is_some()))
        {
            self.unplace(t);
        }
        if width_changed || height_changed {
            if let Some(items) = self.registry() {
                items.item_changed();
            }
            self.send_placed();
        }
        if notify_content && self.is_placed() {
            if let Some(items) = self.registry() {
                items.content_committed();
            }
        }
    }
}
impl Drop for StatusItem {
    fn drop(&mut self) {
        if self.retired.get() {
            return;
        }
        let items = self.items.get_mut().clone();
        let surface = self.surface.take();
        let observer = self.observer.take();
        let role = self.subsurface.take();
        let identity = self.this.clone();
        let owner = self.owner.clone();
        let identifier = self.identifier.get_mut().clone();
        self.dispatcher.mutate_when_idle(move |t| {
            if let Some(surface) = surface {
                if let Some(parent) = items.upgrade().and_then(|r| r.bar_shell_surface()) {
                    dismiss_anchored_popups(t, &parent, surface);
                }
                if let Some(role) = role {
                    t.destroy_subsurface(role);
                }
                if let Some(id) = observer {
                    t.remove_surface_observer(surface, id);
                }
            }
            if let Some(items) = items.upgrade() {
                items.remove_identity(&identity, &owner, &identifier);
            }
        });
    }
}
pub struct StatusItems {
    this: Weak<Self>,
    manager: Weak<WindowManager>,
    dispatcher: SurfaceDispatcher,
    manager_observer: Cell<Option<ManagerObserverId>>,
    bar_observer: Cell<Option<ObserverId>>,
    items: RefCell<Vec<Weak<StatusItem>>>,
    remembered_places: RefCell<BTreeMap<(String, String), usize>>,
    bar_surface: Cell<Option<SurfaceId>>,
    bar_shell: RefCell<Weak<ShellSurface>>,
    bar_origin: Cell<Point>,
    // An exact mapped external layer can configure producers before slot
    // widths are known. Only external_area grants actual placement.
    external_host: Cell<Option<SurfaceId>>,
    external_area: Cell<Option<Rect>>,
    external_layout_pending: Cell<bool>,
    height: Cell<i32>,
    max_width: Cell<i32>,
    dark: Cell<bool>,
    foreground: Cell<u32>,
    retired: Cell<bool>,
    pub changed: Signal<()>,
    pub committed: Signal<()>,
    pub external_layout_changed: Signal<()>,
}
impl StatusItems {
    pub fn new(manager: &Rc<WindowManager>) -> Rc<Self> {
        let this = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            manager: Rc::downgrade(manager),
            dispatcher: manager.surface_dispatcher(),
            manager_observer: Cell::new(None),
            bar_observer: Cell::new(None),
            items: RefCell::default(),
            remembered_places: RefCell::default(),
            bar_surface: Cell::new(None),
            bar_shell: RefCell::default(),
            bar_origin: Cell::default(),
            external_host: Cell::new(None),
            external_area: Cell::new(None),
            external_layout_pending: Cell::new(false),
            height: Cell::new(0),
            max_width: Cell::new(0),
            dark: Cell::new(false),
            foreground: Cell::new(0xd9000000),
            retired: Cell::new(false),
            changed: Signal::default(),
            committed: Signal::default(),
            external_layout_changed: Signal::default(),
        });
        let observer: Rc<dyn WindowManagerObserver> = this.clone();
        this.manager_observer
            .set(Some(manager.add_observer(&observer)));
        this
    }
    pub fn manager(&self) -> Option<Rc<WindowManager>> {
        self.manager.upgrade()
    }
    pub fn items(&self) -> Vec<Rc<StatusItem>> {
        self.items
            .borrow()
            .iter()
            .filter_map(Weak::upgrade)
            .collect()
    }
    fn can_add(&self, owner: &str) -> bool {
        let items = self.items();
        items.len() < MAX_ITEMS
            && items.iter().filter(|item| item.owner() == owner).count() < MAX_ITEMS_PER_OWNER
    }
    fn add(&self, item: &Rc<StatusItem>) {
        self.items.borrow_mut().insert(0, Rc::downgrade(item));
        self.item_changed();
    }
    fn place_key(owner: &str, identifier: &str) -> (String, String) {
        (owner.to_owned(), identifier.to_owned())
    }
    fn remove_identity(&self, item: &Weak<StatusItem>, owner: &str, identifier: &str) {
        let mut items = self.items.borrow_mut();
        let Some(index) = items.iter().position(|i| i.ptr_eq(item)) else {
            return;
        };
        if !owner.is_empty() && !identifier.is_empty() {
            let key = Self::place_key(owner, identifier);
            let mut remembered = self.remembered_places.borrow_mut();
            // Existing identities retain their location. Bound new
            // persistent identities so an app cannot grow session memory.
            if remembered.contains_key(&key) || remembered.len() < MAX_REMEMBERED_PLACES {
                remembered.insert(key, items.len() - index - 1);
            }
        }
        items.remove(index);
        drop(items);
        self.item_changed();
    }
    fn identifier_set(&self, item: &StatusItem) {
        let identifier = item.identifier();
        if identifier.is_empty() {
            return;
        }
        let Some(from_right) = self
            .remembered_places
            .borrow()
            .get(&Self::place_key(item.owner(), &identifier))
            .copied()
        else {
            return;
        };
        let mut items = self.items.borrow_mut();
        let Some(index) = items.iter().position(|i| i.ptr_eq(&item.this)) else {
            return;
        };
        let item = items.remove(index);
        let index = items.len() - from_right.min(items.len());
        items.insert(index, item);
        drop(items);
        self.item_changed();
    }
    pub fn item_changed(&self) {
        self.changed.emit(());
        if self.external_area.get().is_some() && !self.external_layout_pending.replace(true) {
            let weak = self.this.clone();
            self.dispatcher.mutate_when_idle(move |t| {
                if let Some(items) = weak.upgrade() {
                    items.external_layout_pending.set(false);
                    items.layout_external_bar(t);
                }
            });
        }
    }
    pub fn content_committed(&self) {
        self.committed.emit(());
    }
    pub fn bar_surface(&self) -> Option<SurfaceId> {
        self.bar_surface.get()
    }
    pub fn bar_shell_surface(&self) -> Option<Rc<ShellSurface>> {
        self.bar_shell.borrow().upgrade()
    }
    pub fn set_bar(
        &self,
        t: &mut SurfaceHierarchy,
        surface: Option<SurfaceId>,
        shell: Option<&Rc<ShellSurface>>,
    ) {
        let next = shell.map(Rc::downgrade).unwrap_or_default();
        if surface == self.bar_surface() && self.bar_shell.borrow().ptr_eq(&next) {
            return;
        }
        for item in self.items() {
            item.unplace(t);
        }
        let was_external = self.external_area.take().is_some();
        if self
            .external_host
            .get()
            .is_some_and(|root| Some(root) != surface)
        {
            self.external_host.set(None);
        }

        if let Some((old, observer)) = self.bar_surface().zip(self.bar_observer.take()) {
            t.remove_surface_observer(old, observer);
        }
        let configure = self.bar_surface().is_none() && surface.is_some();
        self.bar_surface.set(surface);
        self.bar_shell.replace(next);
        if let Some((surface, this)) = surface.zip(self.this.upgrade()) {
            let observer: Rc<dyn SurfaceObserver> = this;
            self.bar_observer
                .set(t.add_surface_observer(surface, &observer));
        }
        if configure {
            for item in self.items() {
                item.send_appearance();
                item.update_highlight();
                item.configure();
            }
        }
        self.item_changed();
        if was_external {
            self.external_layout_changed.emit(());
        }
    }
    pub fn external_host_surface(&self) -> Option<SurfaceId> {
        self.external_host
            .get()
            .filter(|root| self.bar_surface() == Some(*root))
    }
    /// Configuration-only phase of a supervised external host. Producer
    /// configure receives the exact mapped layer extent; no external_area
    /// exists, no producer is attached or placed, and popups cannot be adopted.
    /// The authenticated layer object is validated by the protocol caller.
    pub fn prepare_external_host(
        &self,
        t: &mut SurfaceHierarchy,
        shell: &Rc<ShellSurface>,
    ) -> bool {
        let Some((root, window)) = shell.root_surface().zip(shell.window()) else {
            return false;
        };
        if self.retired.get()
            || shell.role() != Role::LayerHost
            || self.bar_surface().is_some()
            || self.external_host.get().is_some()
            || !t.is_mapped(root)
            || t.is_hidden(root)
        {
            return false;
        }
        let Some(extent) = t
            .surface(root)
            .map(|s| s.content_size())
            .filter(|s| !s.is_empty())
        else {
            return false;
        };
        self.set_bar_origin(window.bounds().top_left());
        self.set_limits(extent.height, extent.width);
        // Set the identity first: set_bar emits synchronous changed signals.
        self.external_host.set(Some(root));
        self.set_bar(t, Some(root), Some(shell));
        true
    }
    fn refresh_external_host(&self, t: &mut SurfaceHierarchy, root: SurfaceId) {
        if self.external_host_surface() != Some(root) || self.external_area.get().is_some() {
            return;
        }
        let extent = t
            .surface(root)
            .map(|s| s.content_size())
            .filter(|s| !s.is_empty());
        if !t.is_mapped(root) || t.is_hidden(root) || extent.is_none() {
            self.detach_external_bar(t, root);
            return;
        }
        let extent = extent.expect("validated mapped extent");
        self.set_limits(extent.height, extent.width);
    }

    pub fn external_bar_surface(&self) -> Option<SurfaceId> {
        self.external_area.get().and(self.bar_surface())
    }
    /// Internal, trusted shell-consumer boundary. The caller must first
    /// authenticate the panel's exact live resource/session; no namespace
    /// or app-id is trusted here. This does not add a public wire global.
    /// Layout is compositor-owned: a nonempty local area of an already
    /// mapped LayerHost, with simple status leaves packed from the right.
    pub fn bind_external_bar(
        &self,
        t: &mut SurfaceHierarchy,
        shell: &Rc<ShellSurface>,
        area: Rect,
    ) -> bool {
        let Some((root, window)) = shell.root_surface().zip(shell.window()) else {
            return false;
        };
        if self.retired.get()
            || shell.role() != Role::LayerHost
            || self.bar_surface().is_some_and(|old| old != root)
            || self.bar_surface().is_some()
                && self.external_area.get().is_none()
                && self.external_host_surface() != Some(root)
            || !t.is_mapped(root)
            || t.is_hidden(root)
            || area.is_empty()
            || !t
                .surface(root)
                .is_some_and(|s| bounded_area(area, s.content_size()))
        {
            return false;
        }
        self.set_bar_origin(window.bounds().top_left());
        self.set_limits(area.height(), area.width());
        self.external_host.set(Some(root));
        self.set_bar(t, Some(root), Some(shell));
        self.external_area.set(Some(area));
        self.layout_external_bar(t);
        true
    }
    /// Reject stale detach by surface identity. Window/resource retirement
    /// also clears the registry below, independent of panel cooperation.
    pub fn detach_external_bar(&self, t: &mut SurfaceHierarchy, root: SurfaceId) -> bool {
        if self.bar_surface() != Some(root)
            || self.external_area.get().is_none() && self.external_host_surface() != Some(root)
        {
            return false;
        }
        self.set_bar(t, None, None);
        self.set_limits(0, 0);
        true
    }
    fn layout_external_bar(&self, t: &mut SurfaceHierarchy) {
        let Some((area, root)) = self.external_area.get().zip(self.bar_surface()) else {
            return;
        };
        let Some(window) = self.bar_shell_surface().and_then(|shell| shell.window()) else {
            self.detach_external_bar(t, root);
            return;
        };
        if !t.is_mapped(root)
            || t.is_hidden(root)
            || !t
                .surface(root)
                .is_some_and(|s| bounded_area(area, s.content_size()))
        {
            self.detach_external_bar(t, root);
            return;
        }
        self.set_bar_origin(window.bounds().top_left());
        let mut x = area.right();
        // Existing newest-leftmost source order, stable right-side packing.
        // No overlapping slots and no placement beyond the negotiated area.
        for item in self.items().into_iter().rev() {
            let width = item.width();
            if item.is_shown()
                && width > 0
                && i64::from(x) - i64::from(width) >= i64::from(area.x())
            {
                x -= width;
                item.place(t, Point::new(x, area.y()));
            } else {
                item.unplace(t);
            }
        }
        self.external_layout_changed.emit(());
    }
    pub fn bar_origin(&self) -> Point {
        self.bar_origin.get()
    }
    pub fn set_bar_origin(&self, origin: Point) {
        if self.bar_origin.replace(origin) != origin {
            for item in self.items() {
                item.send_placed();
            }
        }
    }
    pub fn height(&self) -> i32 {
        self.height.get()
    }
    pub fn max_width(&self) -> i32 {
        self.max_width.get()
    }
    pub fn set_limits(&self, height: i32, max_width: i32) {
        let changed = self.height.replace(height) != height;
        let changed = self.max_width.replace(max_width) != max_width || changed;
        if !changed || self.bar_surface().is_none() {
            return;
        }
        for item in self.items() {
            item.configure();
        }
        self.item_changed();
    }
    pub fn dark_appearance(&self) -> bool {
        self.dark.get()
    }
    pub fn foreground(&self) -> u32 {
        self.foreground.get()
    }
    pub fn set_appearance(&self, dark: bool, foreground: u32) {
        let changed = self.dark.replace(dark) != dark;
        let changed = self.foreground.replace(foreground) != foreground || changed;
        if changed && self.bar_surface().is_some() {
            for item in self.items() {
                item.send_appearance();
            }
        }
    }
    pub fn shutdown(&self, t: &mut SurfaceHierarchy) {
        if self.retired.replace(true) {
            return;
        }
        let parent = self.bar_shell_surface();
        for item in self.items() {
            item.registry_gone(t, parent.clone());
        }
        self.items.borrow_mut().clear();
        self.external_host.set(None);
        self.external_area.set(None);
        if let Some((surface, id)) = self.bar_surface.take().zip(self.bar_observer.take()) {
            t.remove_surface_observer(surface, id);
        }
        self.bar_shell.replace(Weak::new());
        if let Some((manager, id)) = self.manager().zip(self.manager_observer.take()) {
            manager.remove_observer(id);
        }
    }
}
impl WindowManagerObserver for StatusItems {
    fn on_window_moved(&self, t: &mut SurfaceHierarchy, w: &Window) {
        if w.root_surface() == self.bar_surface() {
            self.layout_external_bar(t);
        }
    }
    fn on_window_removed(&self, t: &mut SurfaceHierarchy, w: &Window) {
        if let Some(root) = w.root_surface() {
            self.detach_external_bar(t, root);
        }
    }
    fn on_outputs_changed(&self, t: &mut SurfaceHierarchy) {
        self.layout_external_bar(t);
    }
    fn on_popup_grabs_changed(&self, _: &mut SurfaceHierarchy) {
        for item in self.items() {
            item.update_highlight();
        }
    }
}
impl SurfaceObserver for StatusItems {
    fn on_surface_commit(&self, t: &mut SurfaceHierarchy, surface: SurfaceId) {
        if self.bar_surface() == Some(surface) {
            if self.external_area.get().is_some() {
                self.layout_external_bar(t);
            } else {
                self.refresh_external_host(t, surface);
            }
        }
    }
    fn on_surface_destroying(&self, t: &mut SurfaceHierarchy, surface: SurfaceId) {
        if self.bar_surface() == Some(surface) {
            self.set_bar(t, None, None);
        }
    }
}
impl Drop for StatusItems {
    fn drop(&mut self) {
        if self.retired.get() {
            return;
        }
        let items: Vec<_> = self
            .items
            .get_mut()
            .iter()
            .filter_map(Weak::upgrade)
            .collect();
        let bar = self.bar_surface.take();
        let observer = self.bar_observer.take();
        let shell = self.bar_shell.get_mut().clone();
        let manager = self.manager.clone();
        let mid = self.manager_observer.take();
        self.dispatcher.mutate_when_idle(move |t| {
            let parent = shell.upgrade();
            for item in items {
                item.registry_gone(t, parent.clone());
            }
            if let Some((surface, observer)) = bar.zip(observer) {
                t.remove_surface_observer(surface, observer);
            }
            if let Some((manager, id)) = manager.upgrade().zip(mid) {
                manager.remove_observer(id);
            }
        });
    }
}
