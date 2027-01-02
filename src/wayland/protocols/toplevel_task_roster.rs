//! One-shot observation of the existing foreign inventory and armed tasks.
//! No second roster owner, subscription, task creation or action grant.
use super::*;

const MAX_ROW_WIRE_BYTES: usize = 4096;

// Header, five uint/object words and five string length words. A row is
// deliberately bounded to one fixed-4KiB receive buffer, independently of
// the compositor's larger outbound buffer and Wayland's header size limit.
pub(super) fn row_fits_wire(strings: [&str; 5]) -> bool {
    let mut size = 48usize;
    for value in strings {
        if value.as_bytes().contains(&0) {
            return false;
        }
        let Some(padded) = value.len().checked_add(4).map(|n| n & !3) else {
            return false;
        };
        let Some(total) = size.checked_add(padded) else {
            return false;
        };
        size = total;
    }
    size <= MAX_ROW_WIRE_BYTES
}

#[derive(Clone, Copy)]
enum RosterScope<'a> {
    Legacy,
    Scoped(&'a ObjectId),
}
impl RosterScope<'_> {
    fn matches_task(self, binding: &TaskBinding, list: &ObjectId) -> bool {
        match (self, binding.scope.as_ref()) {
            (Self::Legacy, None) => true,
            (Self::Scoped(manager), Some(scope)) => {
                scope.manager == *manager && scope.list == *list
            }
            _ => false,
        }
    }
    fn scoped(self) -> bool {
        matches!(self, Self::Scoped(_))
    }
}

struct Row {
    toplevel: handle::ExtForeignToplevelHandleV1,
    task: task::LawnToplevelTaskV1,
    identifier: String,
    title: String,
    app_id: String,
    snapshot: Snapshot,
}

// This is a request-local join, not a retained roster. Check both directions:
// every eligible current WM window has exactly one handle from this list,
// and every live announced handle from this list is eligible and canonical.
fn collect_rows(
    owner: &ForeignToplevelList,
    tree: &SurfaceHierarchy,
    client: &Client,
    list_id: &ObjectId,
    scope: RosterScope<'_>,
) -> Option<Vec<Row>> {
    let wm = owner.manager.upgrade()?;
    if !wm.surface_dispatcher().owns_hierarchy(tree) {
        return None;
    }
    let mut current = BTreeMap::new();
    for window in wm.windows().into_iter().filter(|w| task_listable(tree, w)) {
        if current.insert(window.id(), window).is_some() {
            return None;
        }
    }

    let mut selected = Vec::new();
    let entries = owner.entries.borrow();
    let canonical = owner.handles.borrow();
    for (window_id, entry) in entries.iter() {
        let issued = entry.handles.borrow();
        let mut listed = issued
            .iter()
            .filter(|h| &h.list_id == list_id)
            .filter_map(|h| Some((h.scoped, h.resource.upgrade().ok()?)));
        let Some((scoped, toplevel)) = listed.next() else {
            continue;
        };
        let window = current.get(window_id)?;
        if scoped != scope.scoped()
            || listed.next().is_some()
            || !entry.dock_listed.get()
            || !entry.window.ptr_eq(&Rc::downgrade(window))
            || toplevel.data::<u64>() != Some(&owner.id)
            || !toplevel.client().is_some_and(|c| c.id() == client.id())
            || !canonical
                .get(&toplevel.id())
                .is_some_and(|e| e.ptr_eq(&Rc::downgrade(entry)))
        {
            return None;
        }
        selected.push((entry.clone(), window.clone(), toplevel));
    }
    if selected.len() != current.len() {
        return None;
    }
    drop(canonical);
    drop(entries);

    // The exact existing task map remains the only task lifetime owner.
    // Index this request's selected handles once, rather than rescan all
    // active task bindings per toplevel. A duplicate extension is ambiguous.
    let expected: HashMap<_, _> = selected
        .iter()
        .map(|(entry, _, toplevel)| (toplevel.id(), entry))
        .collect();
    if expected.len() != selected.len() {
        return None;
    }
    let mut armed = HashMap::new();
    for (id, binding) in owner.tasks.tasks.borrow().iter() {
        let Some(entry) = expected.get(&binding.handle) else {
            continue;
        };
        let Ok(task) = binding.resource.upgrade() else {
            continue;
        };
        let wire_owner = match scope {
            RosterScope::Scoped(_) => task.data::<ScopedTaskData>().map(|data| data.0),
            RosterScope::Legacy => task.data::<u64>().copied(),
        };
        if id != &task.id()
            || wire_owner != Some(owner.id)
            || !scope.matches_task(binding, list_id)
            || !task.client().is_some_and(|c| c.id() == client.id())
            || !binding.entry.ptr_eq(&Rc::downgrade(entry))
            || armed.contains_key(&binding.handle)
        {
            return None;
        }
        let snapshot = current_snapshot(owner, entry)?;
        // A live extension must have already emitted this exact state.
        // Its cached state proves observation freshness, never permission
        // to perform an action on behalf of the client.
        if binding.last.borrow().as_ref() != Some(&snapshot) {
            return None;
        }
        armed.insert(binding.handle.clone(), (task, snapshot));
    }
    drop(expected);

    selected
        .into_iter()
        .map(|(entry, window, toplevel)| {
            let (task, snapshot) = armed.remove(&toplevel.id())?;
            let identifier = entry.identifier.clone();
            let title = window.title();
            let app_id = window.application_id();
            if !row_fits_wire([&identifier, &title, &app_id, &snapshot.output, ""]) {
                return None;
            }
            Some(Row {
                toplevel,
                task,
                identifier,
                title,
                app_id,
                snapshot,
            })
        })
        .collect()
}

fn active_list(
    owner: &ForeignToplevelList,
    client: &Client,
    manager: &manager::LawnToplevelTaskManagerV1,
    list: &list::ExtForeignToplevelListV1,
    scope: RosterScope<'_>,
) -> bool {
    // Reuse the existing session/Dock admission. Do not mutate privileges,
    // refresh observers, or treat an observation as a task-action token.
    if owner.global.borrow().is_none()
        || owner.manager.upgrade().is_none()
        || !manager.client().is_some_and(|c| c.id() == client.id())
        || list.data::<u64>() != Some(&owner.id)
        || !list.client().is_some_and(|c| c.id() == client.id())
    {
        return false;
    }
    if let RosterScope::Scoped(id) = scope {
        return id == &manager.id()
            && owner
                .tasks
                .scoped_manager_current(owner, id, client)
                .as_ref()
                == Some(&list.id());
    }
    if !owner.dock_authorized(client) || manager.data::<u64>() != Some(&owner.id) {
        return false;
    }
    let manager_active = owner
        .tasks
        .managers
        .borrow()
        .get(&manager.id())
        .is_some_and(|b| b.scope.is_none() && b.available.get() && b.resource.id() == manager.id());
    manager_active
        && owner
            .clients
            .borrow()
            .get(&list.id())
            .is_some_and(|b| b.scope.is_none() && !b.stopped.get() && b.resource.id() == list.id())
}

fn failed(
    manager: &manager::LawnToplevelTaskManagerV1,
    cookie: u32,
    status: manager::RosterStatus,
) {
    manager.roster_done(cookie, 0, 0, status);
}

pub(super) fn observe(
    state: &ProtocolState,
    client: &Client,
    manager: &manager::LawnToplevelTaskManagerV1,
    id: &u64,
    list: &list::ExtForeignToplevelListV1,
    cookie: u32,
) {
    observe_inner(
        state,
        client,
        manager,
        id,
        list,
        cookie,
        RosterScope::Legacy,
    )
}

pub(super) fn observe_scoped(
    state: &ProtocolState,
    client: &Client,
    manager: &manager::LawnToplevelTaskManagerV1,
    id: u64,
    list: &list::ExtForeignToplevelListV1,
    cookie: u32,
) {
    observe_inner(
        state,
        client,
        manager,
        &id,
        list,
        cookie,
        RosterScope::Scoped(&manager.id()),
    )
}

fn observe_inner(
    state: &ProtocolState,
    client: &Client,
    manager: &manager::LawnToplevelTaskManagerV1,
    id: &u64,
    list: &list::ExtForeignToplevelListV1,
    cookie: u32,
    scope: RosterScope<'_>,
) {
    use manager::RosterStatus::{Complete, Incomplete, Retired};
    let Some(owner) =
        owner_from(state, id).filter(|o| active_list(o, client, manager, list, scope))
    else {
        failed(manager, cookie, Retired);
        return;
    };
    // The immutable hierarchy read drains deferred work only on return.
    // Assemble/validate *all* rows, then emit inside this same read boundary
    // so deferred changes cannot precede a stale "complete" response.
    let result = state.surfaces.try_read(|tree| {
        let rows = collect_rows(&owner, tree, client, &list.id(), scope);
        if !active_list(&owner, client, manager, list, scope) {
            failed(manager, cookie, Retired);
            return;
        }
        let Some(rows) = rows else {
            failed(manager, cookie, Incomplete);
            return;
        };
        let (Ok(count), Some(revision)) = (
            u32::try_from(rows.len()),
            owner.tasks.roster_revision.get().checked_add(1),
        ) else {
            failed(manager, cookie, Incomplete);
            return;
        };
        owner.tasks.roster_revision.set(revision);
        let (hi, lo) = ((revision >> 32) as u32, revision as u32);
        manager.roster_begin(cookie, hi, lo, count);
        for row in rows {
            manager.roster_row(
                cookie,
                &row.toplevel,
                &row.task,
                row.identifier,
                row.title,
                row.app_id,
                task::State::from_bits_truncate(row.snapshot.flags),
                row.snapshot.desk,
                row.snapshot.output,
                // There is no proven installed-app attribution in this
                // owner. Do not upgrade declared app IDs into identity.
                String::new(),
            );
        }
        manager.roster_done(cookie, hi, lo, Complete);
    });
    if result.is_err() {
        let status = if active_list(&owner, client, manager, list, scope) {
            Incomplete
        } else {
            Retired
        };
        failed(manager, cookie, status);
    }
}
