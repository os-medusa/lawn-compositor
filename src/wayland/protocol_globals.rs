// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! ProtocolGlobals::registerCoreGlobals, using the one native ProtocolState.
//! Privileged registration, input-method services and device-dependent globals
//! are separate source steps.
use super::{
    idle_inhibition::IdleInhibition,
    protocols::{
        ProtocolState,
        application_menu::create_application_menu_global,
        cursor_shape::create_cursor_shape_global,
        ext_background_effect::create_background_effect_global,
        gtk_shell::create_gtk_shell_global,
        idle_notify::create_idle_globals,
        layer_overview::create_layer_overview_global,
        layer_shell::create_layer_shell_global,
        main_menu::create_main_menu_global,
        primary_selection::create_primary_selection_global,
        status_item::create_status_item_global,
        surface_blur::create_surface_blur_global,
        window_hints::create_window_hints_global,
        wl_compositor::create_compositor_global,
        wl_data_device_manager::create_data_device_manager_global,
        wl_output::create_xdg_output_manager_global,
        wl_seat::create_seat_global,
        wl_shm::create_shm_global,
        wl_subcompositor::create_subcompositor_global,
        wp_fractional_scale::create_fractional_scale_global,
        wp_viewporter::create_viewporter_global,
        xdg_activation::{XdgActivation, create_xdg_activation_global},
        xdg_decoration::create_xdg_decoration_global,
        xdg_dialog::create_xdg_dialog_global,
        xdg_foreign::{create_xdg_exporter_global, create_xdg_importer_global},
        xdg_shell::create_xdg_shell_global,
        xdg_toplevel_drag::create_xdg_toplevel_drag_global,
        zwp_keyboard_shortcuts_inhibit_manager::create_keyboard_shortcuts_inhibit_manager_global,
        zwp_pointer_constraints::create_pointer_constraints_global,
        zwp_pointer_gestures::create_pointer_gestures_global,
        zwp_relative_pointer_manager::create_relative_pointer_manager_global,
    },
    server::Server,
};
use crate::{
    input::{input_manager::InputManager, seat::Seat},
    wm::window_manager::WindowManager,
};
use std::{io, rc::Rc, time::Duration};
use wayland_server::backend::GlobalId;

pub struct CoreGlobals {
    pub globals: Vec<GlobalId>,
    pub idle_inhibition: Rc<IdleInhibition>,
    pub xdg_activation: Rc<XdgActivation>,
}
/// Register the source unconditional core globals in source order, with the
/// external shell surface role inserted after XDG shell.
/// The host supplies a fresh server and the already existing compositor/seat/WM;
/// on an error startup must stop before it accepts clients.
pub fn register_core_globals(
    server: &Rc<Server<ProtocolState>>,
    seat: &Rc<Seat>,
    input: &InputManager,
    manager: &Rc<WindowManager>,
) -> io::Result<CoreGlobals> {
    let display = server.handle();
    let idle_inhibition = Rc::new(IdleInhibition::default());
    let mut globals = vec![
        create_compositor_global(&display),
        create_subcompositor_global(&display),
        create_shm_global(&display),
    ];
    let (notify, inhibit) = create_idle_globals(server, manager, input, idle_inhibition.clone())?;
    globals.extend([notify, inhibit]);
    globals.extend([
        create_seat_global(server, seat.clone())?,
        create_cursor_shape_global(&display),
        create_pointer_constraints_global(server, seat)?,
        create_relative_pointer_manager_global(&display),
        create_pointer_gestures_global(&display),
        create_keyboard_shortcuts_inhibit_manager_global(server, seat)?,
        create_primary_selection_global(server, seat)?,
        create_data_device_manager_global(server, seat)?,
    ]);
    let (activation, xdg_activation) = create_xdg_activation_global(server, manager, seat)?;
    globals.push(activation);
    globals.extend([
        create_xdg_shell_global(server, manager, Duration::from_millis(5000))?,
        create_layer_shell_global(server, manager)?,
        create_layer_overview_global(&display),
        create_xdg_decoration_global(&display),
        create_xdg_dialog_global(&display),
        create_xdg_exporter_global(&display),
        create_xdg_toplevel_drag_global(server, manager)?,
        create_xdg_importer_global(&display),
        create_surface_blur_global(&display),
        create_background_effect_global(&display),
        create_window_hints_global(server, Some(manager))?,
        create_application_menu_global(&display),
        create_gtk_shell_global(&display),
        create_main_menu_global(server, seat)?,
        create_fractional_scale_global(&display),
        create_xdg_output_manager_global(&display),
        create_viewporter_global(&display),
        create_status_item_global(server, manager.status_items())?,
    ]);
    Ok(CoreGlobals {
        globals,
        idle_inhibition,
        xdg_activation,
    })
}
