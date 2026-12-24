// SPDX-License-Identifier: BSD-3-Clause
pub mod activation;
pub mod anchored_placement;
pub mod mru_window_tracker;
pub mod overview;
pub mod placement;
pub mod resize_cursor;
pub mod resize_handles;
pub mod shadow_types;
pub mod shell_surface;
mod shell_surface_configure;
mod shell_surface_geometry;
pub mod stacking;
pub mod transient_manager;
pub mod types;
pub mod window;
pub mod window_frame;
pub mod window_modality_controller;
pub mod window_observer;
pub mod window_snap;
pub mod window_state;
pub mod window_visual_controller;
pub mod wm_event;
pub mod work_area;

pub mod window_manager;
pub mod window_manager_observer;
mod window_manager_stacking;
pub mod window_positioner;
