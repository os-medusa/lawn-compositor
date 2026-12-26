// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{ProtocolState, wl_seat::SeatId};
use crate::{
    compositor::{
        fence_watch::SurfaceDispatcher,
        menu_model::{MenuItem, MenuModel, MenuRole, MenuSignals, MenuToggle},
        sub_surface::{SurfaceHierarchy, SurfaceId},
        surface_observer::{ObserverId, SurfaceObserver},
    },
    input::seat::Seat,
    wayland::{serial_tracker::EventType, server::Server},
};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    io,
    rc::{Rc, Weak},
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum,
    Weak as WlWeak,
    backend::{ClientId, GlobalId},
    protocol::wl_surface,
};
pub mod protocol {
    #![allow(
        dead_code,
        non_camel_case_types,
        unused_unsafe,
        unused_variables,
        non_upper_case_globals,
        non_snake_case,
        unused_imports,
        missing_docs,
        clippy::all
    )]
    use wayland_server;
    use wayland_server::protocol::*;
    pub mod __interfaces {
        use wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/cutefish-main-menu-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_server_code!("protocols/cutefish-main-menu-v1.xml");
}
use protocol::{
    cutefish_main_menu_manager_v1 as manager, cutefish_menu_item_v1 as item,
    cutefish_menu_v1 as menu,
};
const MAX_TITLE_BYTES: usize = 4096;
const MAX_MENU_ITEMS: usize = 4096;
#[derive(Default)]
pub(super) struct MenuRegistry {
    next_id: Cell<i32>,
    items: RefCell<BTreeMap<i32, Weak<ItemObject>>>,
}
impl MenuRegistry {
    fn allocate(&self) -> Option<i32> {
        let id = self.next_id.get().checked_add(1)?;
        self.next_id.set(id);
        Some(id)
    }
    fn item(&self, id: i32) -> Option<Rc<ItemObject>> {
        self.items.borrow().get(&id)?.upgrade()
    }
}
pub(super) struct ItemObject {
    resource: WlWeak<item::CutefishMenuItemV1>,
    server: Weak<Server<ProtocolState>>,
    seat: Weak<Seat>,
    registry: Weak<MenuRegistry>,
    data: RefCell<MenuItem>,
    menu: RefCell<Weak<MenuObject>>,
    submenu: RefCell<Weak<MenuObject>>,
}
impl ItemObject {
    fn id(&self) -> i32 {
        self.data.borrow().id
    }
    fn menu(&self) -> Option<Rc<MenuObject>> {
        self.menu.borrow().upgrade()
    }
    fn submenu(&self) -> Option<Rc<MenuObject>> {
        self.submenu.borrow().upgrade()
    }
    fn set_menu(&self, menu: Option<&Rc<MenuObject>>) {
        self.menu
            .replace(menu.map(Rc::downgrade).unwrap_or_default());
        self.update_structure();
    }
    fn set_submenu(self: &Rc<Self>, submenu: Option<&Rc<MenuObject>>) {
        if let Some(old) = self.submenu() {
            old.set_owner(None);
        }
        self.submenu
            .replace(submenu.map(Rc::downgrade).unwrap_or_default());
        if let Some(submenu) = submenu {
            submenu.set_owner(Some(self));
        }
        self.update_structure();
        self.changed();
    }
    fn update_structure(&self) {
        let parent = self
            .menu()
            .and_then(|m| m.owner())
            .map(|o| o.id())
            .unwrap_or(0);
        let submenu = self.submenu();
        let mut data = self.data.borrow_mut();
        data.parent = parent;
        data.has_submenu = submenu.is_some();
        data.children_loaded = data.has_submenu;
        data.role = submenu.as_ref().map(|m| m.role.get()).unwrap_or_default();
        data.children = submenu
            .map(|m| m.items().iter().map(|i| i.id()).collect())
            .unwrap_or_default();
    }
    fn changed(&self) {
        if let Some(menu) = self.menu() {
            for root in menu.roots() {
                root.signals.item_changed.emit(self.id());
            }
        }
    }
    fn edit(&self, f: impl FnOnce(&mut MenuItem)) {
        f(&mut self.data.borrow_mut());
        self.changed();
    }
    fn activate(&self) {
        let (Ok(r), Some(server)) = (self.resource.upgrade(), self.server.upgrade()) else {
            return;
        };
        let Some(client) = r.client().filter(|c| !server.is_client_destroyed(&c.id())) else {
            return;
        };
        let serial = if let Some(seat) = self.seat.upgrade() {
            let serial = server.serial_tracker().next_serial(EventType::OtherEvent);
            if let Some(recipient) = server.recipient(&client.id()) {
                seat.selection().record_serial(recipient, serial);
                seat.primary_selection().record_serial(recipient, serial);
            }
            serial
        } else {
            0
        };
        r.activated(serial);
        let _ = server.flush_client(&client.id());
    }
    fn destroy(self: &Rc<Self>) {
        if let Some(menu) = self.menu() {
            menu.remove(self);
        }
        if let Some(submenu) = self.submenu() {
            submenu.set_owner(None);
        }
        self.submenu.replace(Weak::new());
        if let Some(registry) = self.registry.upgrade() {
            registry.items.borrow_mut().remove(&self.id());
        }
    }
}
pub(super) struct MenuObject {
    resource: WlWeak<menu::CutefishMenuV1>,
    server: Weak<Server<ProtocolState>>,
    registry: Weak<MenuRegistry>,
    dispatcher: SurfaceDispatcher,
    items: RefCell<Vec<Weak<ItemObject>>>,
    owner: RefCell<Weak<ItemObject>>,
    role: Cell<MenuRole>,
    root: RefCell<Weak<RootModel>>,
    pending: RefCell<BTreeSet<u32>>,
}
impl MenuObject {
    fn items(&self) -> Vec<Rc<ItemObject>> {
        self.items
            .borrow()
            .iter()
            .filter_map(Weak::upgrade)
            .collect()
    }
    fn owner(&self) -> Option<Rc<ItemObject>> {
        self.owner.borrow().upgrade()
    }
    fn set_owner(&self, owner: Option<&Rc<ItemObject>>) {
        self.owner
            .replace(owner.map(Rc::downgrade).unwrap_or_default());
        for item in self.items() {
            item.update_structure();
        }
    }
    fn ancestor_contains(self: &Rc<Self>, candidate: &Rc<MenuObject>) -> bool {
        let mut current = Some(self.clone());
        while let Some(menu) = current {
            if Rc::ptr_eq(&menu, candidate) {
                return true;
            }
            current = menu.owner().and_then(|i| i.menu());
        }
        false
    }
    fn insert(self: &Rc<Self>, item: &Rc<ItemObject>, index: usize) {
        self.items.borrow_mut().insert(index, Rc::downgrade(item));
        item.set_menu(Some(self));
        self.structure_changed();
    }
    fn remove(self: &Rc<Self>, item: &Rc<ItemObject>) {
        self.items
            .borrow_mut()
            .retain(|i| i.upgrade().is_some_and(|i| !Rc::ptr_eq(&i, item)));
        item.set_menu(None);
        self.structure_changed();
    }
    fn set_role(&self, role: MenuRole) {
        if self.role.replace(role) != role {
            if let Some(owner) = self.owner() {
                owner.update_structure();
                owner.changed();
            }
        }
    }
    fn will_open(&self) {
        let (Ok(r), Some(server)) = (self.resource.upgrade(), self.server.upgrade()) else {
            return;
        };
        let Some(client) = r.client().filter(|c| !server.is_client_destroyed(&c.id())) else {
            return;
        };
        let serial = server.serial_tracker().next_serial(EventType::OtherEvent);
        let mut pending = self.pending.borrow_mut();
        if pending.len() >= 16 {
            return;
        } // An application may never acknowledge will_open.
        pending.insert(serial);
        drop(pending);
        r.will_open(serial);
        let _ = server.flush_client(&client.id());
    }
    fn ready(self: &Rc<Self>, serial: u32) -> bool {
        if !self.pending.borrow_mut().remove(&serial) {
            return false;
        }
        let id = self.model_id();
        for root in self.roots() {
            root.signals.menu_updated.emit(id);
        }
        true
    }
    fn closed(&self) {
        if let (Ok(r), Some(server)) = (self.resource.upgrade(), self.server.upgrade()) {
            if let Some(client) = r.client().filter(|c| !server.is_client_destroyed(&c.id())) {
                r.closed();
                let _ = server.flush_client(&client.id());
            }
        }
    }
    fn root_model(self: &Rc<Self>) -> Rc<RootModel> {
        if let Some(root) = self.root.borrow().upgrade() {
            return root;
        }
        let root = Rc::new(RootModel {
            menu: RefCell::new(Rc::downgrade(self)),
            registry: self.registry.clone(),
            root: RefCell::default(),
            surfaces: RefCell::default(),
            signals: MenuSignals::default(),
        });
        root.update_root();
        self.root.replace(Rc::downgrade(&root));
        root
    }
    fn roots(self: &Rc<Self>) -> Vec<Rc<RootModel>> {
        let mut roots = Vec::new();
        let mut current = Some(self.clone());
        while let Some(menu) = current {
            if let Some(root) = menu.root.borrow().upgrade() {
                roots.push(root);
            }
            current = menu.owner().and_then(|i| i.menu());
        }
        roots
    }
    fn model_id(&self) -> i32 {
        self.owner().map(|i| i.id()).unwrap_or(0)
    }
    fn structure_changed(self: &Rc<Self>) {
        if let Some(owner) = self.owner() {
            owner.update_structure();
        }
        let id = self.model_id();
        for root in self.roots() {
            if root
                .menu
                .borrow()
                .upgrade()
                .is_some_and(|m| Rc::ptr_eq(&m, self))
            {
                root.update_root();
            }
            root.signals.menu_updated.emit(id);
        }
    }
    fn destroy(self: &Rc<Self>) {
        let items = std::mem::take(&mut *self.items.borrow_mut());
        for item in items.into_iter().filter_map(|i| i.upgrade()) {
            item.set_menu(None);
        }
        if let Some(owner) = self.owner() {
            owner.set_submenu(None);
        }
        let root = self.root.replace(Weak::new()).upgrade();
        if let Some(root) = root {
            root.detach(&self.dispatcher);
        }
        self.pending.borrow_mut().clear();
    }
}
impl Drop for MenuObject {
    fn drop(&mut self) {
        // Fail-safe server owner shutdown: normal protocol destruction
        // already clears these links before the native resource disappears.
        for i in std::mem::take(self.items.get_mut())
            .into_iter()
            .filter_map(|i| i.upgrade())
        {
            i.set_menu(None);
        }
        if let Some(owner) = self.owner.get_mut().upgrade() {
            owner.set_submenu(None);
        }
        if let Some(root) = self.root.get_mut().upgrade() {
            root.detach(&self.dispatcher);
        }
    }
}
impl Drop for ItemObject {
    fn drop(&mut self) {
        if let Some(menu) = self.menu.get_mut().upgrade() {
            menu.items.borrow_mut().retain(|i| i.strong_count() != 0);
            menu.structure_changed();
        }
        if let Some(submenu) = self.submenu.get_mut().upgrade() {
            submenu.set_owner(None);
        }
        if let Some(registry) = self.registry.upgrade() {
            registry.items.borrow_mut().remove(&self.data.get_mut().id);
        }
    }
}
struct RootModel {
    menu: RefCell<Weak<MenuObject>>,
    registry: Weak<MenuRegistry>,
    root: RefCell<MenuItem>,
    surfaces: RefCell<BTreeMap<SurfaceId, ObserverId>>,
    signals: MenuSignals,
}
impl RootModel {
    fn update_root(&self) {
        let mut root = self.root.borrow_mut();
        root.id = 0;
        root.has_submenu = true;
        root.children_loaded = true;
        root.children = self
            .menu
            .borrow()
            .upgrade()
            .map(|m| m.items().iter().map(|i| i.id()).collect())
            .unwrap_or_default();
    }
    fn add_surface(self: &Rc<Self>, t: &mut SurfaceHierarchy, surface: SurfaceId) {
        if self.surfaces.borrow().contains_key(&surface) {
            return;
        }
        let observer: Rc<dyn SurfaceObserver> = self.clone();
        if let Some(id) = t.add_surface_observer(surface, &observer) {
            self.surfaces.borrow_mut().insert(surface, id);
        }
    }
    fn detach(self: &Rc<Self>, dispatcher: &SurfaceDispatcher) {
        self.menu.replace(Weak::new());
        self.update_root();
        let surfaces = std::mem::take(&mut *self.surfaces.borrow_mut());
        let this = self.clone();
        let model: Rc<dyn MenuModel> = this.clone();
        dispatcher.mutate_when_idle(move |t| {
            for (id, observer) in surfaces {
                t.remove_surface_observer(id, observer);
                let main = t
                    .surface(id)
                    .and_then(|s| s.main_menu())
                    .is_some_and(|m| Rc::ptr_eq(m, &model));
                let dock = t
                    .surface(id)
                    .and_then(|s| s.dock_menu())
                    .is_some_and(|m| Rc::ptr_eq(m, &model));
                if main {
                    t.set_main_menu(id, None);
                }
                if dock {
                    t.set_dock_menu(id, None);
                }
            }
            this.signals.menu_updated.emit(0);
        });
    }
    fn item_object(&self, id: i32) -> Option<Rc<ItemObject>> {
        self.registry.upgrade()?.item(id)
    }
    fn menu_for(&self, id: i32) -> Option<Rc<MenuObject>> {
        if id == 0 {
            self.menu.borrow().upgrade()
        } else {
            self.item_object(id)?.submenu()
        }
    }
}
impl SurfaceObserver for RootModel {
    fn on_surface_destroying(&self, t: &mut SurfaceHierarchy, id: SurfaceId) {
        if let Some(observer) = self.surfaces.borrow_mut().remove(&id) {
            t.remove_surface_observer(id, observer);
        }
    }
}
impl MenuModel for RootModel {
    fn item(&self, id: i32) -> Option<MenuItem> {
        if id == 0 {
            Some(self.root.borrow().clone())
        } else {
            self.item_object(id).map(|i| i.data.borrow().clone())
        }
    }
    fn refresh(&self, id: i32) {
        self.prepare(id);
    }
    fn prepare(&self, id: i32) {
        if let Some(menu) = self.menu_for(id) {
            menu.will_open();
        }
    }
    fn opened(&self, _: i32) {}
    fn closed(&self, id: i32) {
        if let Some(menu) = self.menu_for(id) {
            menu.closed();
        }
    }
    fn activate(&self, id: i32) {
        if id != 0 {
            if let Some(item) = self.item_object(id) {
                item.activate();
            }
        }
    }
    fn signals(&self) -> &MenuSignals {
        &self.signals
    }
}
impl Drop for RootModel {
    fn drop(&mut self) {
        let surfaces = std::mem::take(self.surfaces.get_mut());
        if let Some(menu) = self.menu.get_mut().upgrade() {
            menu.dispatcher.mutate_when_idle(move |t| {
                for (id, observer) in surfaces {
                    t.remove_surface_observer(id, observer);
                }
            });
        }
    }
}
fn escaped_title(title: &str) -> String {
    let mut end = title.len().min(MAX_TITLE_BYTES);
    while !title.is_char_boundary(end) {
        end -= 1;
    }
    title[..end].replace('_', "__")
}
pub fn create_main_menu_global(
    server: &Rc<Server<ProtocolState>>,
    seat: &Rc<Seat>,
) -> io::Result<GlobalId> {
    let seat = server
        .with_state(|s| {
            s.seats
                .iter()
                .find_map(|(id, b)| Rc::ptr_eq(b.seat(), seat).then_some(*id))
        })?
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "seat global not registered"))?;
    Ok(server
        .handle()
        .create_global::<ProtocolState, manager::CutefishMainMenuManagerV1, _>(2, seat))
}
impl GlobalDispatch<manager::CutefishMainMenuManagerV1, SeatId> for ProtocolState {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        r: New<manager::CutefishMainMenuManagerV1>,
        data: &SeatId,
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(r, *data);
    }
}
impl ProtocolState {
    fn attach_menu(
        &mut self,
        r: &manager::CutefishMainMenuManagerV1,
        surface: &wl_surface::WlSurface,
        menu: Option<menu::CutefishMenuV1>,
        dock: bool,
    ) {
        let Some(sender) = r.client() else {
            return;
        };
        if !surface
            .client()
            .is_some_and(|client| client.id() == sender.id())
            || menu
                .as_ref()
                .is_some_and(|m| !m.client().is_some_and(|client| client.id() == sender.id()))
        {
            r.post_error(
                manager::Error::InvalidSurface,
                "menu and surface must belong to the publisher",
            );
            return;
        }
        let id = self
            .surface_resources
            .surface_from_resource(surface)
            .filter(|_| self.toplevel_shell_surface_for_surface(surface).is_some());
        let Some(id) = id else {
            r.post_error(
                manager::Error::InvalidSurface,
                "the surface is not a toplevel",
            );
            return;
        };
        let menu = menu
            .and_then(|r| self.native_menus.get(&r.id()).cloned())
            .map(|m| m.root_model());
        self.mutate_surfaces(|t| {
            let model = menu.map(|m| {
                m.add_surface(t, id);
                let m: Rc<dyn MenuModel> = m;
                m
            });
            if dock {
                t.set_dock_menu(id, model);
            } else {
                t.set_main_menu(id, model);
            }
        });
    }
}
impl Dispatch<manager::CutefishMainMenuManagerV1, SeatId> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        r: &manager::CutefishMainMenuManagerV1,
        request: manager::Request,
        seat: &SeatId,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            manager::Request::CreateMenu { id } => {
                let native = init.init(id, ());
                let m = Rc::new(MenuObject {
                    resource: native.downgrade(),
                    server: state.server.clone(),
                    registry: Rc::downgrade(&state.menu_registry),
                    dispatcher: state.surfaces.clone(),
                    items: RefCell::default(),
                    owner: RefCell::default(),
                    role: Cell::default(),
                    root: RefCell::default(),
                    pending: RefCell::default(),
                });
                state.native_menus.insert(native.id(), m);
            }
            manager::Request::CreateItem { id, kind } => {
                let native = init.init(id, ());
                let Some(id) = state.menu_registry.allocate() else {
                    native.post_error(item::Error::InvalidValue, "menu item identity exhausted");
                    return;
                };
                let entry = Rc::new(ItemObject {
                    resource: native.downgrade(),
                    server: state.server.clone(),
                    registry: Rc::downgrade(&state.menu_registry),
                    seat: state
                        .seats
                        .get(seat)
                        .map(|b| Rc::downgrade(b.seat()))
                        .unwrap_or_default(),
                    data: RefCell::new(MenuItem {
                        id,
                        separator: kind == WEnum::Value(item::Kind::Separator),
                        ..Default::default()
                    }),
                    menu: RefCell::default(),
                    submenu: RefCell::default(),
                });
                state
                    .menu_registry
                    .items
                    .borrow_mut()
                    .insert(id, Rc::downgrade(&entry));
                state.native_menu_items.insert(native.id(), entry);
                if let WEnum::Unknown(_) = kind {
                    native.post_error(item::Error::InvalidValue, "unknown item kind");
                }
            }
            manager::Request::SetMainMenu { surface, menu } => {
                state.attach_menu(r, &surface, menu, false)
            }
            manager::Request::SetDockBadge { surface, count } => {
                if surface.client().map(|c| c.id()) != r.client().map(|c| c.id())
                    || state.toplevel_shell_surface_for_surface(&surface).is_none()
                {
                    r.post_error(
                        manager::Error::InvalidSurface,
                        "badge requires own toplevel",
                    );
                    return;
                }
                if let Some(id) = state.surface_resources.surface_from_resource(&surface) {
                    state.mutate_surfaces(|t| {
                        if let Some(s) = t.surface_mut(id) {
                            s.set_dock_badge(count);
                        }
                    });
                }
            }
            manager::Request::SetDockMenu { surface, menu } => {
                state.attach_menu(r, &surface, menu, true)
            }
            _ => {}
        }
    }
}
impl Dispatch<menu::CutefishMenuV1, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        r: &menu::CutefishMenuV1,
        request: menu::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let Some(m) = state.native_menus.get(&r.id()).cloned() else {
            return;
        };
        match request {
            menu::Request::InsertItem { item, index } => {
                let Some(i) = state.native_menu_items.get(&item.id()).cloned() else {
                    return;
                };
                if i.menu().is_some() {
                    r.post_error(menu::Error::ItemInUse, "the item is in a menu already");
                    return;
                }
                if index as usize > m.items.borrow().len() {
                    r.post_error(menu::Error::InvalidIndex, "index past end");
                    return;
                }
                if i.submenu()
                    .is_some_and(|submenu| m.ancestor_contains(&submenu))
                {
                    r.post_error(menu::Error::ItemInUse, "the item opens this menu");
                    return;
                }
                if m.items.borrow().len() >= MAX_MENU_ITEMS {
                    return;
                }
                m.insert(&i, index as usize);
            }
            menu::Request::RemoveItem { item } => {
                let Some(i) = state.native_menu_items.get(&item.id()).cloned() else {
                    return;
                };
                if !i.menu().is_some_and(|owner| Rc::ptr_eq(&owner, &m)) {
                    r.post_error(menu::Error::NotAnItem, "the item is not in this menu");
                    return;
                }
                m.remove(&i);
            }
            menu::Request::SetRole { role } => m.set_role(match role {
                WEnum::Value(menu::Role::None) => MenuRole::None,
                WEnum::Value(menu::Role::Application) => MenuRole::Application,
                WEnum::Value(menu::Role::Windows) => MenuRole::Windows,
                WEnum::Value(menu::Role::Help) => MenuRole::Help,
                WEnum::Value(menu::Role::Services) => MenuRole::Services,
                _ => {
                    r.post_error(menu::Error::InvalidValue, "unknown role");
                    return;
                }
            }),
            menu::Request::Ready { serial } => {
                if !m.ready(serial) {
                    r.post_error(menu::Error::InvalidSerial, "serial was not sent");
                }
            }
            _ => {}
        }
    }
    fn destroyed(state: &mut Self, _: ClientId, r: &menu::CutefishMenuV1, _: &()) {
        if let Some(m) = state.native_menus.remove(&r.id()) {
            m.destroy();
        }
    }
}
impl Dispatch<item::CutefishMenuItemV1, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        r: &item::CutefishMenuItemV1,
        request: item::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let Some(i) = state.native_menu_items.get(&r.id()).cloned() else {
            return;
        };
        match request {
            item::Request::SetTitle { title } => i.edit(|d| d.label = escaped_title(&title)),
            item::Request::SetEnabled { enabled } => {
                if enabled > 1 {
                    r.post_error(item::Error::InvalidValue, "enabled is 0 or 1");
                    return;
                }
                i.edit(|d| d.enabled = enabled != 0);
            }
            item::Request::SetHidden { hidden } => {
                if hidden > 1 {
                    r.post_error(item::Error::InvalidValue, "hidden is 0 or 1");
                    return;
                }
                i.edit(|d| d.visible = hidden == 0);
            }
            item::Request::SetState { state } => {
                let (toggle, value) = match state {
                    WEnum::Value(item::State::Off) => (MenuToggle::None, 0),
                    WEnum::Value(item::State::On) => (MenuToggle::Checkmark, 1),
                    WEnum::Value(item::State::Mixed) => (MenuToggle::Checkmark, -1),
                    _ => {
                        r.post_error(item::Error::InvalidValue, "unknown state");
                        return;
                    }
                };
                i.edit(|d| {
                    d.toggle = toggle;
                    d.toggle_state = value;
                });
            }
            item::Request::SetIconName { name } => i.edit(|d| {
                d.icon_name = if name.len() > MAX_TITLE_BYTES {
                    String::new()
                } else {
                    name
                }
            }),
            item::Request::SetKeyEquivalent { key, modifiers } => {
                let bits = match modifiers {
                    WEnum::Value(bits) => bits.bits(),
                    WEnum::Unknown(bits) => bits,
                };
                let known = item::Modifier::Shift
                    | item::Modifier::Control
                    | item::Modifier::Alt
                    | item::Modifier::Super;
                if bits & !known.bits() != 0 {
                    r.post_error(item::Error::InvalidValue, "unknown modifiers");
                    return;
                }
                i.edit(|d| {
                    d.shortcut.clear();
                    if !key.is_empty() && key.len() <= MAX_TITLE_BYTES {
                        let mut keys = Vec::new();
                        for (bit, name) in [
                            (item::Modifier::Control, "Control"),
                            (item::Modifier::Alt, "Alt"),
                            (item::Modifier::Shift, "Shift"),
                            (item::Modifier::Super, "Super"),
                        ] {
                            if bits & bit.bits() != 0 {
                                keys.push(name.into());
                            }
                        }
                        keys.push(key);
                        d.shortcut.push(keys);
                    }
                });
            }
            item::Request::SetSubmenu { menu } => {
                let submenu = menu.and_then(|native| state.native_menus.get(&native.id()).cloned());
                if match (&submenu, i.submenu()) {
                    (None, None) => true,
                    (Some(a), Some(b)) => Rc::ptr_eq(a, &b),
                    _ => false,
                } {
                    return;
                }
                if submenu.as_ref().is_some_and(|m| {
                    m.owner().is_some() || i.menu().is_some_and(|above| above.ancestor_contains(m))
                }) {
                    r.post_error(
                        item::Error::SubmenuInUse,
                        "the menu is another item's submenu or contains this item",
                    );
                    return;
                }
                i.set_submenu(submenu.as_ref());
                if let Some(parent) = i.menu() {
                    parent.structure_changed();
                }
            }
            _ => {}
        }
    }
    fn destroyed(state: &mut Self, _: ClientId, r: &item::CutefishMenuItemV1, _: &()) {
        if let Some(i) = state.native_menu_items.remove(&r.id()) {
            i.destroy();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::escaped_title;
    #[test]
    fn source_title_byte_limit_and_underscore_escaping_preserve_utf8() {
        assert_eq!(escaped_title("File_Edit"), "File__Edit");
        assert_eq!(escaped_title(&"x".repeat(4100)).len(), 4096);
        assert_eq!(escaped_title(&format!("{}é", "a".repeat(4095))).len(), 4095);
    }
}
