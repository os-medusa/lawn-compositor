//! The typed read-only Dock adapter. All bindings live in TaskRuntime's
//! original maps; the factory never sets edge policy or allows task actions.
use super::*;

impl TaskRuntime {
    pub(super) fn scoped_manager_current(
        &self,
        owner: &ForeignToplevelList,
        id: &ObjectId,
        client: &Client,
    ) -> Option<ObjectId> {
        let managers = self.managers.borrow();
        let binding = managers.get(id)?;
        let scope = binding.scope.as_ref()?;
        if !binding.available.get() || binding.resource.id() != *id {
            return None;
        }
        let resource = binding.resource.upgrade().ok()?;
        if !resource
            .client()
            .is_some_and(|actual| actual.id() == client.id())
            || resource.version() != 3
            || resource.data::<ScopedManagerData>().map(|data| data.0) != Some(owner.id)
        {
            return None;
        }
        let role = scope.role.upgrade()?;
        let list = owner.clients.borrow().get(&scope.list).cloned()?;
        let actual = list.scope.as_ref()?.role.upgrade()?;
        let actual_list = list.resource.upgrade().ok()?;
        if actual_list.id() != scope.list
            || actual_list.data::<u64>() != Some(&owner.id)
            || !Rc::ptr_eq(&role, &actual)
            || !owner.scoped_binding_current(&list, client)
        {
            return None;
        }
        Some(scope.list.clone())
    }
    fn attach_scoped_manager(
        &self,
        owner: &ForeignToplevelList,
        client: &Client,
        resource: &manager::LawnToplevelTaskManagerV1,
        role: &Rc<PassiveShellAssociation>,
    ) -> bool {
        if resource.version() != 3
            || resource.data::<ScopedManagerData>().map(|data| data.0) != Some(owner.id)
            || !resource
                .client()
                .is_some_and(|actual| actual.id() == client.id())
            || !self.enabled()
            || !owner.scoped_role_current(client, role)
        {
            return false;
        }
        let Some(list) = owner.current_scoped_list(client, role) else {
            return false;
        };
        let mut bindings = self.managers.borrow_mut();
        if bindings.values().any(|binding| {
            binding.scope.as_ref().is_some_and(|scope| {
                scope.list == list
                    || scope
                        .role
                        .upgrade()
                        .is_some_and(|other| Rc::ptr_eq(&other, role))
            })
        }) {
            return false;
        }
        bindings.insert(
            resource.id(),
            ManagerBinding {
                resource: resource.downgrade(),
                available: Cell::new(true),
                edge: Default::default(),
                scope: Some(ScopedManager {
                    role: Rc::downgrade(role),
                    list,
                }),
            },
        );
        resource.available(1);
        true
    }
    pub(super) fn retire_scoped_manager(&self, id: &ObjectId, notify: bool) {
        let retired = {
            let mut managers = self.managers.borrow_mut();
            if !managers
                .get(id)
                .is_some_and(|binding| binding.scope.is_some())
            {
                return;
            }
            managers.remove(id)
        };
        let Some(retired) = retired else {
            return;
        };
        retired.available.set(false);
        self.close_matching(|task| {
            task.scope
                .as_ref()
                .is_some_and(|scope| scope.manager == *id)
        });
        if notify && let Ok(resource) = retired.resource.upgrade() {
            resource.available(0);
        }
    }
    pub(in crate::wayland::protocols::foreign_toplevel_list) fn retire_scoped_list(
        &self,
        list: &ObjectId,
    ) {
        let managers: Vec<_> = self
            .managers
            .borrow()
            .iter()
            .filter(|(_, binding)| {
                binding
                    .scope
                    .as_ref()
                    .is_some_and(|scope| scope.list == *list)
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in managers {
            self.retire_scoped_manager(&id, true);
        }
    }
    pub(super) fn scoped_task_current(
        &self,
        owner: &ForeignToplevelList,
        binding: &TaskBinding,
        client: &Client,
    ) -> Option<Rc<Entry>> {
        let scope = binding.scope.as_ref()?;
        if self
            .scoped_manager_current(owner, &scope.manager, client)
            .as_ref()
            != Some(&scope.list)
        {
            return None;
        }
        let resource = binding.resource.upgrade().ok()?;
        if !resource
            .client()
            .is_some_and(|actual| actual.id() == client.id())
            || resource.version() != 3
            || resource.data::<ScopedTaskData>().map(|data| data.0) != Some(owner.id)
            || !self
                .tasks
                .borrow()
                .get(&resource.id())
                .is_some_and(|current| std::ptr::eq(current.as_ref(), binding))
        {
            return None;
        }
        let entry = owner.scoped_task_entry(client, &scope.list, &binding.handle)?;
        binding
            .entry
            .ptr_eq(&Rc::downgrade(&entry))
            .then_some(entry)
    }
}

impl ProtocolState {
    /// No new list is created here. A stale factory or missing current list
    /// yields an unavailable manager, never a live or complete empty roster.
    pub(in crate::wayland::protocols) fn bind_scoped_dock_task_manager(
        &mut self,
        client: &Client,
        role_id: Option<&ObjectId>,
        new: New<manager::LawnToplevelTaskManagerV1>,
        init: &mut DataInit<'_, Self>,
    ) {
        let candidate = role_id
            .and_then(|id| self.dock_inventory_role(id))
            .and_then(|role| {
                let mut owners = self
                    .foreign_toplevel_lists
                    .values()
                    .filter_map(Weak::upgrade)
                    .filter(|owner| owner.scoped_role_current(client, &role));
                let owner = owners.next()?;
                if owners.next().is_some() || owner.current_scoped_list(client, &role).is_none() {
                    return None;
                }
                Some((owner, role))
            });
        let owner_id = candidate.as_ref().map_or(0, |(owner, _)| owner.id);
        let resource = init.init(new, ScopedManagerData(owner_id));
        if !candidate.is_some_and(|(owner, role)| {
            owner
                .tasks
                .attach_scoped_manager(&owner, client, &resource, &role)
        }) {
            resource.available(0);
        }
    }
}

impl Dispatch<manager::LawnToplevelTaskManagerV1, ScopedManagerData> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        manager: &manager::LawnToplevelTaskManagerV1,
        request: manager::Request,
        data: &ScopedManagerData,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            manager::Request::SnapshotRoster { list, cookie } => {
                roster::observe_scoped(state, client, manager, data.0, &list, cookie);
            }
            manager::Request::GetTask { id, toplevel } => {
                let resource = init.init(id, ScopedTaskData(data.0));
                let Some(owner) = owner_from(state, &data.0) else {
                    resource.closed();
                    return;
                };
                let Some(list) = owner
                    .tasks
                    .scoped_manager_current(&owner, &manager.id(), client)
                else {
                    resource.closed();
                    return;
                };
                // Validate real current WM membership, the canonical handle
                // list and the one extension lineage within the same tree read.
                let created = state
                    .surfaces
                    .try_read(|tree| {
                        let Some(entry) = owner.scoped_task_entry(client, &list, &toplevel.id())
                        else {
                            return false;
                        };
                        if !entry
                            .window
                            .upgrade()
                            .is_some_and(|w| task_listable(tree, &w))
                            || owner
                                .tasks
                                .tasks
                                .borrow()
                                .values()
                                .any(|task| task.handle == toplevel.id())
                            || owner
                                .tasks
                                .scoped_manager_current(&owner, &manager.id(), client)
                                .as_ref()
                                != Some(&list)
                            || resource.version() != 3
                        {
                            return false;
                        }
                        let binding = Rc::new(TaskBinding {
                            scope: Some(ScopedTask {
                                manager: manager.id(),
                                list: list.clone(),
                            }),
                            identity_since: Cell::new(Instant::now()),
                            application: Default::default(),
                            resource: resource.downgrade(),
                            handle: toplevel.id(),
                            entry: Rc::downgrade(&entry),
                            last: Default::default(),
                        });
                        owner
                            .tasks
                            .tasks
                            .borrow_mut()
                            .insert(resource.id(), binding);
                        // The separate application-menu/badge owner's callbacks
                        // remain legacy-only until their exact scoped lifetime
                        // is implemented. Never manufacture application metadata.
                        owner.tasks.send_entry_in(&owner, &entry, tree);
                        true
                    })
                    .unwrap_or(false);
                if !created {
                    resource.closed();
                }
            }
            manager::Request::Destroy => {
                if let Some(owner) = owner_from(state, &data.0) {
                    owner.tasks.retire_scoped_manager(&manager.id(), false);
                }
            }
            // No edge placement, reservation or input permission.
            manager::Request::SetEdgePolicy { .. } => {}
            _ => {}
        }
    }
    fn destroyed(
        state: &mut Self,
        _: ClientId,
        resource: &manager::LawnToplevelTaskManagerV1,
        data: &ScopedManagerData,
    ) {
        if let Some(owner) = owner_from(state, &data.0) {
            owner.tasks.retire_scoped_manager(&resource.id(), false);
        }
    }
}

fn scoped_action_cookie(request: &task::Request) -> Option<u32> {
    match request {
        task::Request::Activate { cookie, .. }
        | task::Request::Minimize { cookie, .. }
        | task::Request::Restore { cookie, .. }
        | task::Request::Close { cookie, .. }
        | task::Request::CloseGroup { cookie, .. }
        | task::Request::ActivateMenu { cookie, .. }
        | task::Request::PrepareMenu { cookie, .. } => Some(*cookie),
        _ => None,
    }
}
impl Dispatch<task::LawnToplevelTaskV1, ScopedTaskData> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &task::LawnToplevelTaskV1,
        request: task::Request,
        data: &ScopedTaskData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let Some(owner) = owner_from(state, &data.0) else {
            return;
        };
        let Some(cookie) = scoped_action_cookie(&request) else {
            return;
        };
        let binding = owner.tasks.tasks.borrow().get(&resource.id()).cloned();
        let Some(binding) = binding else {
            return;
        };
        // Deny every action on this read-only lineage without consuming an
        // input serial or importing the legacy control path. Retired tasks
        // are inert; never emit a delayed result for another task lifetime.
        let _ = state.surfaces.try_read(|tree| {
            if owner
                .tasks
                .scoped_task_current(&owner, &binding, client)
                .is_some_and(|entry| {
                    entry
                        .window
                        .upgrade()
                        .is_some_and(|w| task_listable(tree, &w))
                })
            {
                resource.result(cookie, task::ActionResult::Denied);
            }
        });
    }
    fn destroyed(
        state: &mut Self,
        _: ClientId,
        resource: &task::LawnToplevelTaskV1,
        data: &ScopedTaskData,
    ) {
        if let Some(owner) = owner_from(state, &data.0) {
            let mut tasks = owner.tasks.tasks.borrow_mut();
            if tasks
                .get(&resource.id())
                .is_some_and(|binding| binding.scope.is_some())
            {
                tasks.remove(&resource.id());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scoped_actions_have_denial_cookie_but_destroy_has_no_action() {
        use task::Request::*;
        assert_eq!(scoped_action_cookie(&Destroy), None);
        for request in [
            Activate {
                serial: 0,
                cookie: 1,
            },
            Minimize {
                serial: 0,
                cookie: 1,
            },
            Restore {
                serial: 0,
                cookie: 1,
            },
            Close {
                serial: 0,
                cookie: 1,
            },
            CloseGroup {
                serial: 0,
                cookie: 1,
                members: vec![],
            },
            ActivateMenu {
                serial: 0,
                cookie: 1,
                revision: 0,
                item: 0,
            },
            PrepareMenu {
                serial: 0,
                cookie: 1,
            },
        ] {
            assert_eq!(scoped_action_cookie(&request), Some(1));
        }
    }
}
