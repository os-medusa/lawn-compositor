//! Shared launcher/compositor contracts without a dependency on compositor
//! scene, display, rendering, input or authentication implementations.

pub mod session_supervision;
pub mod vrr_output_keys;

/// Shared historical Xwayland runtime-directory naming contract.
pub const XWAYLAND_RUNTIME_DIRECTORY_PREFIX: &str = "cutefish-xwayland-";
