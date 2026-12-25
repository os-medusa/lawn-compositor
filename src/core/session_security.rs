// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Executable allowlists and input-method launch policy from initWayland.
use super::compositor_options::CompositorOptions;
use crate::wayland::security_delegate::ExecutableSecurityDelegate;
use std::{
    io,
    path::{Path, PathBuf},
};

fn with_executables(built_in: PathBuf, added: &[String]) -> Vec<PathBuf> {
    std::iter::once(built_in)
        .chain(added.iter().map(PathBuf::from))
        .collect()
}

/// The C++ build supplies absolute CUTEFISH_DEPENDENCY_BINDIR and
/// CUTEFISH_PORTAL_BACKEND. A Rust host supplies those same installed paths
/// rather than trusting search-path names or the client's claimed app ID.
pub fn executable_security_from_options(
    options: &CompositorOptions,
    dependency_bindir: &Path,
    portal_backend: &Path,
) -> io::Result<ExecutableSecurityDelegate> {
    if !dependency_bindir.is_absolute() || !portal_backend.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "source dependency and portal paths must be absolute",
        ));
    }
    Ok(ExecutableSecurityDelegate::new(
        &with_executables(
            dependency_bindir.join("cutefish-services"),
            &options.clipboard_clients,
        ),
        &with_executables(portal_backend.to_owned(), &options.capture_clients),
        &[
            dependency_bindir.join("cutefish-services"),
            dependency_bindir.join("cutefish-polkit-agent"),
        ],
        !options.no_drm,
        &with_executables(
            dependency_bindir.join("cutefish-computer-use"),
            &options.computer_control_clients,
        ),
        &with_executables(
            dependency_bindir.join("reef"),
            &options.window_placement_clients,
        ),
    ))
}

pub fn launch_input_method(options: &CompositorOptions) -> bool {
    !options.input_method_id.is_empty() || (!options.no_drm && !options.login)
}
