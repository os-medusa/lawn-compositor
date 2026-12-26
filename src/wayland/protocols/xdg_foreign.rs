// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::ProtocolState;
use crate::wm::shell_surface::ShellSurface;
use lawn_toolkit::base::uuid::Uuid;
use std::rc::Rc;
use wayland_protocols::xdg::foreign::zv2::server::{
    zxdg_exported_v2 as exported, zxdg_exporter_v2 as exporter, zxdg_imported_v2 as imported,
    zxdg_importer_v2 as importer,
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak,
    backend::{ClientId, GlobalId, ObjectId},
    protocol::wl_surface,
};
pub const XDG_FOREIGN_VERSION: u32 = 1;
pub(super) struct Exported {
    handle: String,
    surface: Option<Weak<wl_surface::WlSurface>>,
    imports: Vec<ObjectId>,
}
impl Exported {
    fn shell(&self, state: &ProtocolState) -> Option<Rc<ShellSurface>> {
        state.toplevel_shell_surface_for_surface(&self.surface.as_ref()?.upgrade().ok()?)
    }
}
pub(super) struct Imported {
    resource: Weak<imported::ZxdgImportedV2>,
    export: Option<ObjectId>,
    child: Option<Weak<wl_surface::WlSurface>>,
}
impl Imported {
    fn clear_parent(&mut self, state: &ProtocolState) {
        let Some(child) = self
            .child
            .take()
            .and_then(|s| s.upgrade().ok())
            .and_then(|s| state.toplevel_shell_surface_for_surface(&s))
        else {
            return;
        };
        state.surfaces.mutate_when_idle(move |t| {
            child.set_transient_parent(t, None);
        });
    }
    fn invalidate(&mut self, state: &ProtocolState) {
        self.clear_parent(state);
        self.export = None;
        if let Ok(resource) = self.resource.upgrade() {
            resource.destroyed();
        }
    }
}
fn invalidate_imports(state: &mut ProtocolState, imports: Vec<ObjectId>) {
    for id in imports {
        if let Some(mut binding) = state.xdg_foreign_imports.remove(&id) {
            binding.invalidate(state);
            state.xdg_foreign_imports.insert(id, binding);
        }
    }
}
impl ProtocolState {
    /// Exact resource identity rather than a raw surface pointer or wire id.
    /// The source keeps the export handle until the exported object dies.
    pub(super) fn foreign_surface_destroying(&mut self, resource: &wl_surface::WlSurface) {
        let id = resource.id();
        let mut imports = Vec::new();
        for e in self.xdg_foreign_exports.values_mut() {
            if e.surface.as_ref().is_some_and(|s| s.id() == id) {
                e.surface = None;
                imports.extend(std::mem::take(&mut e.imports));
            }
        }
        for i in self.xdg_foreign_imports.values_mut() {
            if i.child.as_ref().is_some_and(|s| s.id() == id) {
                i.child = None;
            }
        }
        invalidate_imports(self, imports);
    }
}
pub(crate) fn create_xdg_exporter_global(display: &DisplayHandle) -> GlobalId {
    display.create_global::<ProtocolState, exporter::ZxdgExporterV2, _>(XDG_FOREIGN_VERSION, ())
}
pub(crate) fn create_xdg_importer_global(display: &DisplayHandle) -> GlobalId {
    display.create_global::<ProtocolState, importer::ZxdgImporterV2, _>(XDG_FOREIGN_VERSION, ())
}
pub fn create_xdg_foreign_globals(display: &DisplayHandle) -> (GlobalId, GlobalId) {
    (
        create_xdg_exporter_global(display),
        create_xdg_importer_global(display),
    )
}
impl GlobalDispatch<exporter::ZxdgExporterV2, ()> for ProtocolState {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        r: New<exporter::ZxdgExporterV2>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(r, ());
    }
}
impl GlobalDispatch<importer::ZxdgImporterV2, ()> for ProtocolState {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        r: New<importer::ZxdgImporterV2>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(r, ());
    }
}
impl Dispatch<exporter::ZxdgExporterV2, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        r: &exporter::ZxdgExporterV2,
        request: exporter::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let exporter::Request::ExportToplevel { id, surface } = request {
            let native = init.init(id, ());
            if state.toplevel_shell_surface_for_surface(&surface).is_none() {
                r.post_error(
                    exporter::Error::InvalidSurface,
                    "the surface is not an xdg_toplevel",
                );
                return;
            }
            // The original opaque 32 hexadecimal digit handle, using the
            // existing native UUID v4 source for unguessable randomness.
            let handle = loop {
                let h = Uuid::generate().to_string().replace('-', "");
                if !state.xdg_foreign_handles.contains_key(&h) {
                    break h;
                }
            };
            state
                .xdg_foreign_handles
                .insert(handle.clone(), native.id());
            state.xdg_foreign_exports.insert(
                native.id(),
                Exported {
                    handle: handle.clone(),
                    surface: Some(surface.downgrade()),
                    imports: Vec::new(),
                },
            );
            native.handle(handle);
        }
    }
    fn destroyed(_: &mut Self, _: ClientId, _: &exporter::ZxdgExporterV2, _: &()) {}
}
impl Dispatch<exported::ZxdgExportedV2, ()> for ProtocolState {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &exported::ZxdgExportedV2,
        _: exported::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
    fn destroyed(state: &mut Self, _: ClientId, r: &exported::ZxdgExportedV2, _: &()) {
        if let Some(e) = state.xdg_foreign_exports.remove(&r.id()) {
            state.xdg_foreign_handles.remove(&e.handle);
            invalidate_imports(state, e.imports);
        }
    }
}
impl Dispatch<importer::ZxdgImporterV2, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &importer::ZxdgImporterV2,
        request: importer::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let importer::Request::ImportToplevel { id, handle } = request {
            let native = init.init(id, ());
            // The exported object reserves its handle until its own destroy,
            // but destruction of its wl_surface already revoked the handle.
            // A late import must immediately become inert, not join a dead
            // export waiting for an unrelated exported-object destructor.
            // Check the wl_surface lifetime, not its current toplevel role:
            // the source can resolve a recreated role on the same surface.
            let export = state
                .xdg_foreign_handles
                .get(&handle)
                .filter(|id| {
                    state
                        .xdg_foreign_exports
                        .get(*id)
                        .and_then(|export| export.surface.as_ref())
                        .is_some_and(|surface| surface.upgrade().is_ok())
                })
                .cloned();
            if let Some(e) = export
                .as_ref()
                .and_then(|id| state.xdg_foreign_exports.get_mut(id))
            {
                e.imports.push(native.id());
            }
            if export.is_none() {
                native.destroyed();
            }
            state.xdg_foreign_imports.insert(
                native.id(),
                Imported {
                    resource: native.downgrade(),
                    export,
                    child: None,
                },
            );
        }
    }
    fn destroyed(_: &mut Self, _: ClientId, _: &importer::ZxdgImporterV2, _: &()) {}
}
impl Dispatch<imported::ZxdgImportedV2, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        r: &imported::ZxdgImportedV2,
        request: imported::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let imported::Request::SetParentOf { surface } = request {
            let Some(child) = state.toplevel_shell_surface_for_surface(&surface) else {
                r.post_error(
                    imported::Error::InvalidSurface,
                    "the surface is not an xdg_toplevel",
                );
                return;
            };
            let Some(mut binding) = state.xdg_foreign_imports.remove(&r.id()) else {
                return;
            };
            let parent = binding
                .export
                .as_ref()
                .and_then(|id| state.xdg_foreign_exports.get(id))
                .and_then(|e| e.shell(state));
            if let Some(parent) = parent {
                binding.clear_parent(state);
                if state.mutate_surfaces(|t| child.set_transient_parent(t, Some(parent)))
                    == Some(true)
                {
                    binding.child = Some(surface.downgrade());
                }
            }
            state.xdg_foreign_imports.insert(r.id(), binding);
        }
    }
    fn destroyed(state: &mut Self, _: ClientId, r: &imported::ZxdgImportedV2, _: &()) {
        if let Some(mut binding) = state.xdg_foreign_imports.remove(&r.id()) {
            binding.clear_parent(state);
            if let Some(e) = binding
                .export
                .and_then(|id| state.xdg_foreign_exports.get_mut(&id))
            {
                e.imports.retain(|id| *id != r.id());
            }
        }
    }
}
