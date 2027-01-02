//! Native protocol adapter state. Wayland resources carry only stable
//! identities; the actual non-Send compositor buffers and scene live on
//! the same compositor thread as the existing SurfaceDispatcher.
pub mod application_menu;
pub mod color_management;
pub mod cursor_shape;
pub mod cutefish_shell;
pub mod data_control;
pub mod dbus_address;
pub mod display_instance;
pub mod dmabuf_feedback_manager;
pub mod dmabuf_scanout_policy;
pub mod ext_background_effect;
pub mod foreign_toplevel_list;
pub mod global_menu;
pub mod gtk_shell;
pub mod idle_notify;
pub mod image_capture;
pub mod layer_overview;
pub mod layer_shell;
pub mod linux_dmabuf;
pub mod linux_drm_syncobj;
pub mod main_menu;
pub mod panel_appearance;
pub mod primary_selection;
pub mod shell_geometry_observer;
mod shell_surface_policy;
pub mod status_host;
pub mod status_item;
pub mod surface_blur;
pub mod unified_shell_role;
mod wayland_keyboard_delegate;
mod wayland_pointer_delegate;
mod wayland_touch_delegate;
pub mod window_hints;
pub mod window_placement;
pub mod wl_compositor;
pub mod wl_data_device_manager;
pub mod wl_output;
pub mod wl_seat;
pub mod wl_shm;
pub mod wl_subcompositor;
pub mod wp_fractional_scale;
pub mod wp_presentation;
pub mod wp_viewporter;
pub mod xdg_activation;
pub mod xdg_decoration;
pub mod xdg_dialog;
pub mod xdg_foreign;
pub mod xdg_positioner;
pub mod xdg_shell;
pub mod xdg_toplevel_drag;
pub mod zwp_idle_inhibit_manager;
pub mod zwp_keyboard_shortcuts_inhibit_manager;
pub mod zwp_pointer_constraints;
pub mod zwp_pointer_gestures;
pub mod zwp_relative_pointer_manager;

use crate::{
    compositor::{
        fence_watch::SurfaceDispatcher, sub_surface::SurfaceHierarchy, surface::SurfaceBuffer,
    },
    wayland::{resource_reference::ResourceReference, server::Server},
};
use std::{
    cell::RefCell,
    collections::HashMap,
    io,
    rc::{Rc, Weak},
};
use wayland_server::{Resource, backend::ObjectId, protocol::wl_buffer::WlBuffer};

struct BufferBinding {
    reference: ResourceReference,
    buffer: Rc<dyn SurfaceBuffer>,
}
pub struct ProtocolState {
    client_cu_limit: std::num::NonZeroUsize,
    pub(crate) xwayland_grabs: crate::xwayland::xwayland_keyboard_grab::Registry,
    pub(crate) xwayland_shells: Vec<Weak<crate::xwayland::xwayland_shell::XwaylandShell>>,
    native_virtual_keyboards: HashMap<ObjectId, Rc<RefCell<virtual_keyboard::VirtualKeyboard>>>,
    native_input_methods: HashMap<ObjectId, Rc<input_method_relay::NativeMethod>>,
    native_input_popups: HashMap<ObjectId, Rc<input_method_popup::Popup>>,
    next_text_input_manager: u64,
    text_input_managers: HashMap<u64, Rc<input_method_relay::InputMethodManager>>,
    native_text_input_v3: HashMap<ObjectId, Rc<native_text_input_v3::NativeTextInputV3>>,
    native_text_input_v1: HashMap<ObjectId, Rc<native_text_input_v1::NativeTextInputV1>>,
    pub surfaces: SurfaceDispatcher,
    pub surface_resources: wl_compositor::SurfaceResources,
    pub outputs: wl_output::OutputRegistry,
    color_surfaces: HashMap<ObjectId, crate::compositor::sub_surface::SurfaceId>,
    color_outputs: HashMap<ObjectId, color_management::ColorOutput>,
    color_feedback: HashMap<ObjectId, Rc<color_management::Feedback>>,
    color_params: HashMap<ObjectId, color_management::Params>,
    color_descriptions: HashMap<ObjectId, color_management::Description>,
    pub window_hints: window_hints::WindowHintsRegistry,
    pub(crate) capture_registry: image_capture::CaptureRegistry,
    next_foreign_toplevel_list: u64,
    foreign_toplevel_lists: HashMap<u64, Weak<foreign_toplevel_list::ForeignToplevelList>>,
    panel_appearance: Weak<panel_appearance::PanelAppearanceRuntime>,
    idle_globals: Option<Rc<idle_notify::IdleGlobals>>,
    idle_notifications: HashMap<ObjectId, Rc<idle_notify::Notification>>,
    idle_inhibitors: HashMap<ObjectId, Rc<zwp_idle_inhibit_manager::IdleInhibitor>>,
    global_menu: Weak<global_menu::GlobalMenuRuntime>,
    gtk_menu_surfaces: HashMap<ObjectId, gtk_shell::GtkSurface>,
    application_menu_surfaces: HashMap<ObjectId, application_menu::MenuSurface>,
    next_placement_global: u64,
    placement_globals: HashMap<u64, Rc<window_placement::Placement>>,
    next_activation_global: u64,
    activation_globals: HashMap<u64, Rc<xdg_activation::XdgActivation>>,
    activation_bindings: HashMap<ObjectId, Rc<xdg_activation::XdgActivation>>,
    activation_tokens: HashMap<ObjectId, xdg_activation::TokenRequest>,
    xdg_decorations: HashMap<ObjectId, xdg_decoration::Decoration>,
    xdg_dialogs: HashMap<ObjectId, xdg_dialog::Dialog>,
    xdg_foreign_handles: HashMap<String, ObjectId>,
    xdg_foreign_exports: HashMap<ObjectId, xdg_foreign::Exported>,
    xdg_foreign_imports: HashMap<ObjectId, xdg_foreign::Imported>,
    next_status_item_global: u64,
    status_item_globals: HashMap<u64, Weak<crate::wm::status_items::StatusItems>>,
    status_item_bindings: HashMap<ObjectId, Rc<crate::wm::status_items::StatusItem>>,
    pub(crate) status_host_global: Option<Rc<status_host::StatusHostRegistry>>,
    status_host_bindings: HashMap<ObjectId, Rc<status_host::StatusHost>>,
    next_toplevel_drag_global: u64,
    toplevel_drag_globals: HashMap<u64, Weak<crate::wm::window_manager::WindowManager>>,
    toplevel_drags: HashMap<ObjectId, Rc<crate::wm::toplevel_drag::ToplevelDrag>>,
    next_xdg_global: u64,
    xdg_globals: HashMap<u64, xdg_shell::Global>,
    xdg_bases: HashMap<ObjectId, Rc<xdg_shell::WmBase>>,
    xdg_surfaces: HashMap<ObjectId, Rc<xdg_shell::XdgSurface>>,
    xdg_toplevels: HashMap<ObjectId, Weak<xdg_shell::XdgSurface>>,
    xdg_popups: HashMap<ObjectId, Rc<xdg_shell::Popup>>,
    xdg_positioners: HashMap<ObjectId, xdg_positioner::WaylandPositioner>,
    next_shell_global: u64,
    shell_globals: HashMap<u64, cutefish_shell::ShellGlobal>,
    shell_surfaces: HashMap<ObjectId, Rc<cutefish_shell::ShellSurface>>,
    next_layer_shell_global: u64,
    layer_shell_globals: HashMap<u64, Rc<layer_shell::LayerRegistry>>,
    layer_surfaces: HashMap<ObjectId, Rc<layer_shell::LayerSurface>>,
    surface_error: RefCell<Option<io::Error>>,
    seats: HashMap<wl_seat::SeatId, Rc<wl_seat::WaylandSeat>>,
    next_seat: u64,
    next_syncobj_device: u64,
    syncobj_devices: HashMap<
        linux_drm_syncobj::SyncobjDeviceId,
        Rc<dyn crate::render::drm_syncobj::SyncobjDevice>,
    >,
    syncobj_surfaces:
        HashMap<crate::compositor::sub_surface::SurfaceId, linux_drm_syncobj::SyncobjSurface>,
    syncobj_timelines: HashMap<ObjectId, Rc<dyn crate::render::drm_syncobj::SyncobjTimeline>>,
    next_dmabuf_manager: u64,
    dmabuf_managers:
        HashMap<linux_dmabuf::ManagerId, Weak<dmabuf_feedback_manager::DmaBufFeedbackManager>>,
    dmabuf_bindings: HashMap<ObjectId, Rc<dmabuf_feedback_manager::DmaBufFeedbackManager>>,
    dmabuf_params: HashMap<ObjectId, linux_dmabuf::LinuxBufferParams>,
    dmabuf_feedback: HashMap<ObjectId, Rc<dmabuf_feedback_manager::SurfaceFeedback>>,
    background_effects: HashMap<ObjectId, Rc<ext_background_effect::BackgroundEffect>>,
    pointer_constraints: HashMap<ObjectId, Rc<zwp_pointer_constraints::ConstraintWire>>,
    shortcuts_inhibitors:
        HashMap<ObjectId, Rc<zwp_keyboard_shortcuts_inhibit_manager::InhibitorWire>>,
    relative_pointers: HashMap<ObjectId, Rc<zwp_relative_pointer_manager::RelativeWire>>,
    pointer_gestures: HashMap<ObjectId, Rc<zwp_pointer_gestures::GestureWire>>,
    cursor_shape_devices: HashMap<ObjectId, cursor_shape::ShapeDevice>,
    menu_registry: Rc<main_menu::MenuRegistry>,
    native_menus: HashMap<ObjectId, Rc<main_menu::MenuObject>>,
    native_menu_items: HashMap<ObjectId, Rc<main_menu::ItemObject>>,
    control_sources: HashMap<ObjectId, data_control::SourceBinding>,
    next_control_device: u64,
    control_devices: HashMap<data_control::DeviceId, Rc<data_control::Device>>,
    primary_sources: HashMap<ObjectId, primary_selection::PrimarySource>,
    primary_devices: HashMap<primary_selection::DeviceId, Rc<primary_selection::PrimaryDevice>>,
    next_primary_device: u64,
    data_sources: HashMap<ObjectId, Rc<wl_data_device_manager::SourceBinding>>,
    data_devices: HashMap<ObjectId, Rc<wl_data_device_manager::DeviceBinding>>,
    data_offers: wl_data_device_manager::Offers,
    server: Weak<Server<Self>>,
    packed_rgb10_shm: bool,
    buffers: HashMap<ObjectId, BufferBinding>,
    shm_pools: HashMap<ObjectId, wl_shm::PoolBinding>,
    viewports: HashMap<ObjectId, Rc<wp_viewporter::ViewportBinding>>,
    fractional_scales: HashMap<ObjectId, Rc<wp_fractional_scale::FractionalBinding>>,
}
impl ProtocolState {
    /// Called by the restricted global owner only after native clients are
    /// disconnected. Drop window placement observers with their source owner.
    pub(crate) fn release_restricted_globals(&mut self) {
        self.placement_globals.clear();
        self.shell_globals.clear();
    }
    pub(crate) fn idle_inhibition(
        &self,
    ) -> Option<Rc<crate::wayland::idle_inhibition::IdleInhibition>> {
        self.idle_globals
            .as_ref()
            .map(|globals| globals.inhibition.clone())
    }
    pub fn create_server(
        surfaces: SurfaceDispatcher,
        packed_rgb10_shm: bool,
    ) -> io::Result<Rc<Server<Self>>> {
        Self::create_server_with_cu_limit(
            surfaces,
            packed_rgb10_shm,
            crate::compositor::sub_surface::DEFAULT_CLIENT_CU_LIMIT,
        )
    }

    /// Limit the number of simultaneous live native commit units per connection,
    /// across all of its surfaces. This does not change the ordering of admitted work.
    pub fn create_server_with_cu_limit(
        surfaces: SurfaceDispatcher,
        packed_rgb10_shm: bool,
        client_cu_limit: std::num::NonZeroUsize,
    ) -> io::Result<Rc<Server<Self>>> {
        let guard_surfaces = surfaces.clone();
        let server = Server::new(Self {
            client_cu_limit,
            xwayland_grabs: Default::default(),
            xwayland_shells: Vec::new(),
            native_virtual_keyboards: HashMap::new(),
            native_input_methods: HashMap::new(),
            native_input_popups: HashMap::new(),
            next_text_input_manager: 0,
            text_input_managers: HashMap::new(),
            native_text_input_v3: HashMap::new(),
            native_text_input_v1: HashMap::new(),
            surfaces,
            surface_resources: wl_compositor::SurfaceResources::default(),
            outputs: wl_output::OutputRegistry::default(),
            color_surfaces: HashMap::new(),
            color_outputs: HashMap::new(),
            color_feedback: HashMap::new(),
            color_params: HashMap::new(),
            color_descriptions: HashMap::new(),
            window_hints: window_hints::WindowHintsRegistry::default(),
            capture_registry: Default::default(),
            next_foreign_toplevel_list: 0,
            foreign_toplevel_lists: HashMap::new(),
            panel_appearance: Weak::new(),
            idle_globals: None,
            idle_notifications: HashMap::new(),
            idle_inhibitors: HashMap::new(),
            global_menu: Weak::new(),
            gtk_menu_surfaces: HashMap::new(),
            application_menu_surfaces: HashMap::new(),
            next_placement_global: 0,
            placement_globals: HashMap::new(),
            next_activation_global: 0,
            activation_globals: HashMap::new(),
            activation_bindings: HashMap::new(),
            activation_tokens: HashMap::new(),
            xdg_decorations: HashMap::new(),
            xdg_dialogs: HashMap::new(),
            xdg_foreign_handles: HashMap::new(),
            xdg_foreign_exports: HashMap::new(),
            xdg_foreign_imports: HashMap::new(),
            next_status_item_global: 0,
            status_item_globals: HashMap::new(),
            status_item_bindings: HashMap::new(),
            status_host_global: None,
            status_host_bindings: HashMap::new(),
            next_toplevel_drag_global: 0,
            toplevel_drag_globals: HashMap::new(),
            toplevel_drags: HashMap::new(),
            next_xdg_global: 0,
            xdg_globals: HashMap::new(),
            xdg_bases: HashMap::new(),
            xdg_surfaces: HashMap::new(),
            xdg_toplevels: HashMap::new(),
            xdg_popups: HashMap::new(),
            xdg_positioners: HashMap::new(),
            next_shell_global: 0,
            shell_globals: HashMap::new(),
            shell_surfaces: HashMap::new(),
            next_layer_shell_global: 0,
            layer_shell_globals: HashMap::new(),
            layer_surfaces: HashMap::new(),
            surface_error: RefCell::default(),
            seats: HashMap::new(),
            next_seat: 0,
            next_syncobj_device: 0,
            syncobj_devices: HashMap::new(),
            syncobj_surfaces: HashMap::new(),
            syncobj_timelines: HashMap::new(),
            next_dmabuf_manager: 0,
            dmabuf_managers: HashMap::new(),
            dmabuf_bindings: HashMap::new(),
            dmabuf_params: HashMap::new(),
            dmabuf_feedback: HashMap::new(),
            background_effects: HashMap::new(),
            pointer_constraints: HashMap::new(),
            shortcuts_inhibitors: HashMap::new(),
            relative_pointers: HashMap::new(),
            pointer_gestures: HashMap::new(),
            cursor_shape_devices: HashMap::new(),
            menu_registry: Rc::default(),
            native_menus: HashMap::new(),
            native_menu_items: HashMap::new(),
            control_sources: HashMap::new(),
            next_control_device: 0,
            control_devices: HashMap::new(),
            primary_sources: HashMap::new(),
            primary_devices: HashMap::new(),
            next_primary_device: 0,
            data_sources: HashMap::new(),
            data_devices: HashMap::new(),
            data_offers: Default::default(),
            server: Weak::new(),
            packed_rgb10_shm,
            buffers: HashMap::new(),
            shm_pools: HashMap::new(),
            viewports: HashMap::new(),
            fractional_scales: HashMap::new(),
        })?;
        server.with_state_mut(|state| state.server = Rc::downgrade(&server))?;
        server.set_dispatch_guard(move || guard_surfaces.can_mutate_now());
        Ok(server)
    }
    /// Preserve results of performed mutations even if native fence watch
    /// synchronization fails afterward. An unperformed edit is None; expose
    /// the actual dispatcher error to the compositor instead of hiding it.
    pub fn mutate_surfaces<R>(&self, edit: impl FnOnce(&mut SurfaceHierarchy) -> R) -> Option<R> {
        let mut result = None;
        if let Err(error) = self.surfaces.mutate(|tree| result = Some(edit(tree))) {
            *self.surface_error.borrow_mut() = Some(error);
        }
        result
    }
    pub fn take_surface_error(&self) -> Option<io::Error> {
        self.surface_error.borrow_mut().take()
    }
    pub fn server(&self) -> Option<Rc<Server<Self>>> {
        self.server.upgrade()
    }
    pub fn set_packed_rgb10_shm(&mut self, enabled: bool) {
        self.packed_rgb10_shm = enabled;
    }
    pub fn packed_rgb10_shm_enabled(&self) -> bool {
        cfg!(target_endian = "little") && self.packed_rgb10_shm
    }
    pub fn buffer_from_resource(&self, resource: &WlBuffer) -> Option<Rc<dyn SurfaceBuffer>> {
        let binding = self.buffers.get(&resource.id())?;
        binding
            .reference
            .identifies(resource)
            .then(|| binding.buffer.clone())
    }
    pub fn buffers(&self) -> Vec<(ObjectId, Rc<dyn SurfaceBuffer>)> {
        self.buffers
            .iter()
            .filter(|(_, binding)| binding.reference.get().is_some())
            .map(|(id, b)| (id.clone(), b.buffer.clone()))
            .collect()
    }
    pub fn shm_pool_count(&self) -> usize {
        self.shm_pools.len()
    }
    /// All native wl_buffer implementations share this one resource owner.
    pub fn set_buffer_implementation(
        &mut self,
        resource: &WlBuffer,
        buffer: Rc<dyn SurfaceBuffer>,
    ) {
        let weak = resource.downgrade();
        let server = self.server.clone();
        buffer.buffer().set_release_callback(move || {
            let (Ok(resource), Some(server)) = (weak.upgrade(), server.upgrade()) else {
                return;
            };
            let Some(client) = resource.client() else {
                return;
            };
            if server.is_client_destroyed(&client.id()) {
                return;
            }
            resource.release();
            let _ = server.flush_client(&client.id());
        });
        self.buffers.insert(
            resource.id(),
            BufferBinding {
                reference: ResourceReference::new(resource),
                buffer,
            },
        );
    }
    pub(super) fn remove_buffer(&mut self, resource: &WlBuffer) {
        if let Some(binding) = self.buffers.remove(&resource.id()) {
            binding.buffer.buffer().clear_release_callback();
            binding.buffer.buffer().clear_fault_callback();
        }
    }
}

impl Drop for ProtocolState {
    fn drop(&mut self) {
        self.outputs.clear(); // cancel removed-output timers even if host retained registry
    }
}

pub mod input_method;
pub mod text_input;
pub mod text_input_v3;
pub mod zwp_text_input_v1;

pub mod input_method_relay;
pub mod native_text_input_v1;
pub mod native_text_input_v3;

mod forwarded_keys;
mod input_method_popup;
mod keyboard_grab;
pub mod native_input_method_v2;

pub mod virtual_keyboard;
