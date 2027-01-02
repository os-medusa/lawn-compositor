//! Supervised Dock view of app-owned native menu surfaces. No D-Bus address
//! or desktop-entry name is accepted as an authority for any action.
use super::*;
use crate::compositor::menu_model::{MenuModel, MenuToggle, plain_menu_label};
use lawn_toolkit::base::signal::Subscription;
use std::collections::BTreeSet;

#[derive(Default)]
pub(super) struct ApplicationBinding {
    surface_subscription: RefCell<Option<Subscription>>,
    menu_subscriptions: RefCell<Vec<Subscription>>,
    model: RefCell<Option<Weak<dyn MenuModel>>>,
    badge: Cell<u32>,
    owner_tag: Cell<u64>,
    surface: Cell<Option<crate::compositor::sub_surface::SurfaceId>>,
    revision: Cell<u32>,
    last: RefCell<Option<(bool, u32, Vec<u8>)>>,
}

fn safe_label(s: &str) -> String {
    let mut text = String::new();
    for c in plain_menu_label(s).chars() {
        if text.len() + c.len_utf8() > 160 {
            break;
        }
        if !c.is_control()
            && !matches!(c,'\u{061c}'|'\u{200e}'|'\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
        {
            text.push(c);
        }
    }
    text
}
struct Snapshot {
    data: Vec<u8>,
    enabled: BTreeSet<i32>,
    seen: BTreeSet<i32>,
    rows: usize,
    visited: usize,
}
impl Snapshot {
    fn new(menu: &dyn MenuModel) -> Self {
        let mut s = Self {
            data: vec![],
            enabled: Default::default(),
            seen: Default::default(),
            rows: 0,
            visited: 0,
        };
        s.add(menu, 0, 0, true);
        s
    }
    fn add(&mut self, menu: &dyn MenuModel, parent: i32, depth: usize, enabled: bool) {
        if depth >= 4 {
            return;
        }
        let Some(root) = menu.item(parent) else {
            return;
        };
        for id in root.children.into_iter().take(128) {
            if self.rows >= 32 || self.visited >= 128 {
                break;
            }
            self.visited += 1;
            if id <= 0 || !self.seen.insert(id) {
                continue;
            }
            let Some(item) = menu.item(id) else {
                continue;
            };
            if !item.visible || item.id != id || item.parent != parent {
                continue;
            }
            let text = safe_label(&item.label);
            let selectable = enabled && item.enabled;
            let flags = u8::from(selectable)
                | (u8::from(item.toggle != MenuToggle::None && item.toggle_state == 1) << 1)
                | (u8::from(item.separator) << 2)
                | (u8::from(item.has_submenu) << 3);
            if self.data.len() + 11 + text.len() > 3000 {
                break;
            }
            self.rows += 1;
            self.data.extend(id.to_le_bytes());
            self.data.extend(parent.to_le_bytes());
            self.data.push(flags);
            self.data.extend((text.len() as u16).to_le_bytes());
            self.data.extend(text.as_bytes());
            if item.has_submenu {
                self.add(menu, id, depth + 1, selectable);
            } else if selectable && !item.separator {
                self.enabled.insert(id);
            }
        }
    }
}
fn publish(owner: &ForeignToplevelList, b: &TaskBinding) {
    let Ok(r) = b.resource.upgrade() else { return };
    if b.scope.is_some()
        || r.version() < 2
        || !r.client().is_some_and(|c| owner.dock_authorized(&c))
        || !b.entry.upgrade().is_some_and(|e| {
            e.dock_listed.get()
                && e.window.upgrade().is_some_and(|w| {
                    !protected_family(&w) && w.root_surface() == b.application.surface.get()
                })
        })
    {
        return;
    }
    let a = &b.application;
    let model = a.model.borrow().as_ref().and_then(Weak::upgrade);
    let rows = model
        .as_deref()
        .map(Snapshot::new)
        .map(|s| s.data)
        .unwrap_or_default();
    let next = (model.is_some(), a.badge.get(), rows);
    if a.last.borrow().as_ref() == Some(&next) {
        return;
    }
    // Saturated revisions can never authorize another action on this binding.
    let rev = a.revision.get().saturating_add(1);
    a.revision.set(rev);
    let tag = a.owner_tag.get();
    r.application(
        (tag >> 32) as u32,
        tag as u32,
        next.1,
        rev,
        u32::from(next.0),
        next.2.clone(),
    );
    a.last.replace(Some(next));
}
fn watch_menu(
    owner: &Rc<ForeignToplevelList>,
    b: &Rc<TaskBinding>,
    model: Option<Rc<dyn MenuModel>>,
    count: u32,
) {
    let a = &b.application;
    let old = a.model.borrow().as_ref().and_then(Weak::upgrade);
    if !matches!((&old,&model),(Some(x),Some(y)) if Rc::ptr_eq(x,y))
        && !(old.is_none() && model.is_none())
    {
        a.menu_subscriptions.borrow_mut().clear();
        a.model.replace(model.as_ref().map(Rc::downgrade));
        a.last.take();
        if let Some(m) = &model {
            for signal in [&m.signals().menu_updated, &m.signals().item_changed] {
                let (owner, b) = (Rc::downgrade(owner), Rc::downgrade(b));
                let sub = signal.connect(move |_| {
                    if let (Some(owner), Some(b)) = (owner.upgrade(), b.upgrade()) {
                        publish(&owner, &b);
                    }
                });
                a.menu_subscriptions.borrow_mut().push(sub);
            }
        }
    }
    a.badge.set(count);
    publish(owner, b);
}
pub(super) fn attach(
    s: &ProtocolState,
    owner: &Rc<ForeignToplevelList>,
    b: &Rc<TaskBinding>,
    e: &Entry,
) {
    if b.scope.is_some() || !b.resource.upgrade().is_ok_and(|r| r.version() >= 2) {
        return;
    }
    let Some(root) = e.window.upgrade().and_then(|w| w.root_surface()) else {
        return;
    };
    let Some(server) = owner.server.upgrade() else {
        return;
    };
    let Some(client) = s
        .surface_resources
        .resource_for_surface(root)
        .and_then(|r| r.client())
    else {
        return;
    };
    let Some(tag) = server.recipient(&client.id()) else {
        return;
    };
    b.application.owner_tag.set(tag.0.get());
    b.application.surface.set(Some(root));
    s.surfaces.read(|t| {
        let Some(surface) = t.surface(root) else {
            return;
        };
        let weak_owner = Rc::downgrade(owner);
        let weak_b = Rc::downgrade(b);
        let sub = surface.dock_metadata_changed.connect(move |(m, count)| {
            if let (Some(owner), Some(b)) = (weak_owner.upgrade(), weak_b.upgrade()) {
                watch_menu(&owner, &b, m, count);
            }
        });
        b.application.surface_subscription.replace(Some(sub));
        watch_menu(owner, b, surface.dock_menu().cloned(), surface.dock_badge());
    });
}
pub(super) fn menu_action(
    b: &TaskBinding,
    w: &Window,
    t: &SurfaceHierarchy,
    revision: Option<(u32, i32)>,
) -> bool {
    if b.scope.is_some() {
        return false;
    }
    let Some(m) = w
        .root_surface()
        .and_then(|root| t.surface(root))
        .and_then(|s| s.dock_menu())
        .cloned()
    else {
        return false;
    };
    if !b
        .application
        .model
        .borrow()
        .as_ref()
        .and_then(Weak::upgrade)
        .is_some_and(|live| Rc::ptr_eq(&live, &m))
    {
        return false;
    }
    if let Some((rev, item)) = revision {
        if rev == 0
            || rev == u32::MAX
            || rev != b.application.revision.get()
            || !Snapshot::new(m.as_ref()).enabled.contains(&item)
        {
            return false;
        }
        m.activate(item);
    } else {
        m.prepare(0);
    }
    true
}
pub(super) fn close_group(
    s: &ProtocolState,
    owner: &ForeignToplevelList,
    client: &Client,
    w: &Window,
    t: &SurfaceHierarchy,
    members: &[u8],
    serial: u32,
) -> bool {
    if !(8..=256).contains(&members.len())
        || members.len() % 4 != 0
        || w.application_id().is_empty()
    {
        return false;
    }
    let ids = members
        .chunks_exact(4)
        .map(|p| u32::from_le_bytes([p[0], p[1], p[2], p[3]]))
        .collect::<BTreeSet<_>>();
    if ids.len() * 4 != members.len() {
        return false;
    }
    let actual_owner = |w: &Window| {
        w.root_surface()
            .and_then(|i| s.surface_resources.resource_for_surface(i))
            .and_then(|r| r.client())
            .map(|c| c.id())
    };
    let Some(app_owner) = actual_owner(w) else {
        return false;
    };
    let wanted = w.application_id();
    let Some(server) = owner.server.upgrade() else {
        return false;
    };
    let tracker = server.serial_tracker();
    let bindings = owner.tasks.tasks.borrow();
    let mut selected = BTreeSet::new();
    for b in bindings.values().filter(|binding| binding.scope.is_none()) {
        let Ok(r) = b.resource.upgrade() else {
            continue;
        };
        if !r.client().is_some_and(|c| c.id() == client.id())
            || !ids.contains(&r.id().protocol_id())
        {
            continue;
        }
        let Some(e) = b.entry.upgrade().filter(|e| e.dock_listed.get()) else {
            return false;
        };
        let Some(win) = e.window.upgrade() else {
            return false;
        };
        // A task created or renamed since the press cannot inherit that press
        // even when libwayland has reused a destroyed object's numeric ID.
        if tracker
            .task_interaction_since(serial, client, b.identity_since.get())
            .is_none()
        {
            return false;
        }
        if !selected.insert(win.id()) {
            return false;
        }
    }
    drop(bindings);
    if selected.len() != ids.len() || !selected.contains(&w.id()) {
        return false;
    }
    let entries: Vec<_> = owner.entries.borrow().values().cloned().collect();
    let mut targets = vec![];
    for e in entries {
        let Some(win) = e.window.upgrade() else {
            continue;
        };
        if !e.dock_listed.get() || win.application_id() != wanted {
            continue;
        }
        if actual_owner(&win).as_ref() != Some(&app_owner)
            || !selected.contains(&win.id())
            || !task_listable(t, &win)
            || !win.can_gracefully_close()
        {
            return false;
        }
        targets.push(win);
    }
    if targets.len() != selected.len() {
        return false;
    }
    // No client dispatch between validation and the graceful protocol requests.
    targets
        .into_iter()
        .fold(true, |ok, win| win.request_graceful_close() && ok)
}
