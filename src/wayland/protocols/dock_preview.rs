//! Per-minimized-task snapshots, never a screen-capture source.
use super::*;
use crate::compositor::sub_surface::SurfaceId;
use crate::scene::preview_privacy;
use crate::wayland::protocols::layer_shell::LayerSurface;
use crate::wm::window::WindowHost;
use lawn_toolkit::ui::bitmap::{Bitmap, Format};
use rustix::fs::{MemfdFlags, SealFlags, fcntl_add_seals, memfd_create};
use std::{
    fs::File,
    io::{Seek, Write},
    os::fd::AsFd,
    time::{Duration, Instant},
};
use wayland_server::protocol::wl_surface;

#[allow(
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
pub(crate) mod wire {
    use wayland_protocols::ext::foreign_toplevel_list::v1::server::*;
    use wayland_server;
    use wayland_server::protocol::*;
    pub mod __interfaces {
        use wayland_protocols::ext::foreign_toplevel_list::v1::server::__interfaces::*;
        use wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/lawn-dock-preview-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_server_code!("protocols/lawn-dock-preview-v1.xml");
}
use wire::{lawn_dock_preview_manager_v1 as manager, lawn_dock_preview_v1 as preview};

struct Slot {
    proxy: WlWeak<preview::LawnDockPreviewV1>,
    handle: ObjectId,
    entry: Weak<Entry>,
    layer: SurfaceId,
    layer_binding: Weak<LayerSurface>,
    surface: WlWeak<wl_surface::WlSurface>,
    output: String,
    output_view_id: String,
    sent: Cell<bool>,
    last_frame: Cell<Option<Instant>>,
    redraw_scheduled: Cell<bool>,
}
#[derive(Default)]
pub(super) struct Previews {
    global: RefCell<Option<GlobalId>>,
    slots: RefCell<HashMap<ObjectId, Slot>>,
    budget: Cell<Option<(Instant, u32)>>,
}
impl Previews {
    pub(super) fn register(
        &self,
        server: &Server<ProtocolState>,
        id: u64,
        grant: Option<Authorize>,
    ) {
        if let Some(authorize) = grant {
            self.global.replace(Some(
                server
                    .handle()
                    .create_global::<ProtocolState, manager::LawnDockPreviewManagerV1, _>(
                        1,
                        GlobalData { id, authorize },
                    ),
            ));
        }
    }
    fn admit(&self) -> bool {
        let now = Instant::now();
        let (start, count) = self
            .budget
            .get()
            .filter(|(t, _)| now.duration_since(*t) < Duration::from_secs(1))
            .unwrap_or((now, 0));
        if count >= 32 {
            return false;
        }
        self.budget.set(Some((start, count + 1)));
        true
    }
    pub(super) fn stop(&self, owner: &ForeignToplevelList) {
        self.clear();
        if let Some(id) = self.global.take()
            && let Some(s) = owner.server.upgrade()
        {
            s.handle().remove_global::<ProtocolState>(id);
        }
    }
    pub(super) fn clear(&self) {
        self.retire(|_| true);
    }
    fn retire(&self, predicate: impl Fn(&Slot) -> bool) {
        self.slots.borrow_mut().retain(|_, slot| {
            if !predicate(slot) {
                return true;
            }
            if let Ok(p) = slot.proxy.upgrade() {
                p.closed();
            }
            false
        });
    }
    pub(super) fn revoke_unauthorized(&self, owner: &ForeignToplevelList) {
        self.retire(|s| {
            !s.proxy
                .upgrade()
                .ok()
                .and_then(|r| r.client())
                .is_some_and(|c| owner.dock_authorized(&c))
        });
    }
    pub(super) fn close_handle(&self, id: &ObjectId) {
        self.retire(|slot| &slot.handle == id);
    }
    pub(super) fn refresh(&self, owner: &ForeignToplevelList, tree: &SurfaceHierarchy) {
        self.retire(|s| !s.sync(owner, tree));
    }
}
impl Slot {
    fn sync(&self, owner: &ForeignToplevelList, tree: &SurfaceHierarchy) -> bool {
        let (Ok(r), Ok(layer_surface), Some(wm), Some(e)) = (
            self.proxy.upgrade(),
            self.surface.upgrade(),
            owner.manager.upgrade(),
            self.entry.upgrade(),
        ) else {
            return false;
        };
        let Some(client) = r.client().filter(|c| owner.dock_authorized(c)) else {
            return false;
        };
        if !layer_surface
            .client()
            .is_some_and(|c| c.id() == client.id())
            || !e.dock_listed.get()
            || !owner
                .handles
                .borrow()
                .get(&self.handle)
                .is_some_and(|h| h.ptr_eq(&self.entry))
            || !owner.tasks.has_handle(&self.handle)
            || self.output.is_empty()
            || *e.source.output_name.borrow() != self.output
            || e.output_view_id.borrow().as_deref() != Some(self.output_view_id.as_str())
        {
            return false;
        }
        let Some(w) = e.window.upgrade().filter(|w| {
            wm.has_window(w)
                && tasks::task_listable(tree, w)
                && w.state_type() == WindowStateType::Minimized
                && !w.is_hidden()
                && !w.is_desk_hidden()
        }) else {
            return false;
        };
        let Some(layer) = wm.window_for_surface(tree, self.layer).filter(|w| {
            w.role() == WindowRole::Layer
                && w.root_surface() == Some(self.layer)
                && w.is_visible()
                && !w.is_hidden()
                && !w.is_retired()
        }) else {
            return false;
        };
        // Read the same server-side layer binding selected for this slot,
        // not a replacement association inferred from the WM root alone.
        if !self
            .layer_binding
            .upgrade()
            .and_then(|binding| binding.current_mapped_window(self.layer))
            .is_some_and(|mapped| Rc::ptr_eq(&mapped, &layer))
        {
            return false;
        }
        // A mapped layer may remain in the logical layout while its head is
        // powered off. Only the slot's assigned, lit output is authority to
        // display its minimized thumbnail, not some other intersecting head.
        if !tree.lit_output_views().any(|out| {
            out.id == self.output_view_id
                && (if out.wayland_name.is_empty() {
                    &out.id
                } else {
                    &out.wayland_name
                }) == &self.output
                && out.bounds.intersects(layer.bounds())
                && out.bounds.intersects(w.bounds())
        }) {
            return false;
        }
        if wm.dock_hidden_for_preview(&layer) || layer.is_presentation_hidden() {
            if self.sent.replace(false) {
                r.withdrawn();
            }
            return true;
        }
        if !w
            .node()
            .is_some_and(|n| !crate::wayland::protocols::image_capture::window_capture_excluded(&n))
        {
            return false;
        }
        let epoch = preview_privacy::current();
        if epoch.is_none() || w.preview_epoch() != epoch {
            return !self.sent.get();
        }
        if !self.sent.get() {
            // A client cannot turn rapid WM hide/reveal into a continuous
            // image stream. Wake once for a pending, still-current role.
            const PERIOD: Duration = Duration::from_millis(250);
            if let Some(last) = self.last_frame.get()
                && last.elapsed() < PERIOD
            {
                if !self.redraw_scheduled.replace(true) {
                    let weak = owner.this.clone();
                    let key = r.id();
                    wm.run_later(
                        PERIOD.saturating_sub(last.elapsed()),
                        Box::new(move |tree| {
                            if let Some(owner) = weak.upgrade() {
                                let live = owner
                                    .previews
                                    .slots
                                    .borrow()
                                    .get(&key)
                                    .is_some_and(|slot| slot.redraw_scheduled.replace(false));
                                if live {
                                    owner.previews.refresh(&owner, tree);
                                }
                            }
                        }),
                    );
                }
                return true;
            }
            let bitmap = w.minimized_snapshot();
            if let Some((f, width, height)) = sealed_rgba(&bitmap) {
                r.image(f.as_fd(), width, height);
                self.sent.set(true);
                self.last_frame.set(Some(Instant::now()));
            }
        }
        true
    }
}
fn sealed_rgba(b: &Bitmap<'_>) -> Option<(File, u32, u32)> {
    let (w, h) = (b.width(), b.height());
    if !(1..=384).contains(&w) || !(1..=384).contains(&h) {
        return None;
    }
    let m = w.max(h).max(192);
    let (w, h) = ((w * 192 / m).max(1), (h * 192 / m).max(1));
    let rgba = b
        .scaled(w, h, true)
        .converted(Format::Rgba8888Premultiplied);
    if rgba.width() != w || rgba.height() != h || rgba.stride() < w as usize * 4 {
        return None;
    }
    let mut f = File::from(
        memfd_create(
            "lawn-dock-thumbnail",
            MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
        )
        .ok()?,
    );
    for y in 0..h as usize {
        let start = y.checked_mul(rgba.stride())?;
        f.write_all(rgba.bits().get(start..start + w as usize * 4)?)
            .ok()?;
    }
    f.rewind().ok()?;
    fcntl_add_seals(
        f.as_fd(),
        SealFlags::SEAL | SealFlags::SHRINK | SealFlags::GROW | SealFlags::WRITE,
    )
    .ok()?;
    Some((f, w as u32, h as u32))
}
fn owner(state: &ProtocolState, id: &u64) -> Option<Rc<ForeignToplevelList>> {
    state.foreign_toplevel_lists.get(id)?.upgrade()
}
impl GlobalDispatch<manager::LawnDockPreviewManagerV1, GlobalData> for ProtocolState {
    fn can_view(client: Client, d: &GlobalData) -> bool {
        (d.authorize)(&client)
    }
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        n: New<manager::LawnDockPreviewManagerV1>,
        d: &GlobalData,
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(n, d.id);
    }
}
// A Shell data scope does not grant access to client buffers. Keep its objects
// distinct from the legacy preview implementation, including during teardown.
struct NoPreview;

impl ProtocolState {
    pub(in crate::wayland::protocols) fn bind_unavailable_preview(
        id: New<manager::LawnDockPreviewManagerV1>,
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(id, NoPreview);
    }
}

impl Dispatch<manager::LawnDockPreviewManagerV1, NoPreview> for ProtocolState {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &manager::LawnDockPreviewManagerV1,
        request: manager::Request,
        _: &NoPreview,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let manager::Request::Show { id, .. } = request {
            init.init(id, NoPreview).closed();
        }
    }
}

impl Dispatch<preview::LawnDockPreviewV1, NoPreview> for ProtocolState {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &preview::LawnDockPreviewV1,
        _: preview::Request,
        _: &NoPreview,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
}

impl Dispatch<manager::LawnDockPreviewManagerV1, u64> for ProtocolState {
    fn request(
        s: &mut Self,
        c: &Client,
        _: &manager::LawnDockPreviewManagerV1,
        req: manager::Request,
        id: &u64,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let manager::Request::Show {
            id: new,
            handle,
            layer,
        } = req
        else {
            return;
        };
        let r = init.init(new, *id);
        let Some(o) = owner(s, id).filter(|o| o.dock_authorized(c) && o.previews.admit()) else {
            r.closed();
            return;
        };
        let pv = &o.previews;
        let Some((e, surface)) = o
            .handles
            .borrow()
            .get(&handle.id())
            .and_then(Weak::upgrade)
            .zip(s.surface_resources.surface_from_resource(&layer))
        else {
            r.closed();
            return;
        };
        if handle.data::<u64>() != Some(id)
            || !handle.client().is_some_and(|x| x.id() == c.id())
            || !layer.client().is_some_and(|x| x.id() == c.id())
            || pv.slots.borrow().len() >= 32
            || pv
                .slots
                .borrow()
                .values()
                .any(|s| s.handle == handle.id() && s.layer == surface)
        {
            r.closed();
            return;
        }
        let Some(output_view_id) = e.output_view_id.borrow().clone() else {
            r.closed();
            return;
        };
        let mut bindings = s
            .layer_surfaces
            .values()
            .filter(|binding| binding.is_root(surface));
        let Some(binding) = bindings.next() else {
            r.closed();
            return;
        };
        if bindings.next().is_some() {
            r.closed();
            return;
        }
        let slot = Slot {
            proxy: r.downgrade(),
            handle: handle.id(),
            entry: Rc::downgrade(&e),
            output: e.source.output_name.borrow().clone(),
            output_view_id,
            layer: surface,
            layer_binding: Rc::downgrade(binding),
            surface: layer.downgrade(),
            sent: Cell::new(false),
            last_frame: Default::default(),
            redraw_scheduled: Default::default(),
        };
        if !s.surfaces.read(|tree| slot.sync(&o, tree)) {
            r.closed();
            return;
        }
        pv.slots.borrow_mut().insert(r.id(), slot);
    }
}
impl Dispatch<preview::LawnDockPreviewV1, u64> for ProtocolState {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &preview::LawnDockPreviewV1,
        _: preview::Request,
        _: &u64,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
    fn destroyed(s: &mut Self, _: ClientId, r: &preview::LawnDockPreviewV1, id: &u64) {
        if let Some(o) = owner(s, id) {
            o.previews.slots.borrow_mut().remove(&r.id());
        }
    }
}
