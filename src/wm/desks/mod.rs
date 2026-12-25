// SPDX-License-Identifier: BSD-3-Clause
pub mod desk;
pub mod desk_animation;
pub mod desk_preferences;
pub mod desks_controller;
pub use desk::Desk;
pub use desks_controller::{
    DesksController, DesksCreationRemovalSource, DesksObserver, DesksSwitchSource,
};
