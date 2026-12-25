// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Source executable-based local client authorization.
use super::client_tracker::TrackedClientData;
use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Arc,
};
use wayland_server::Client;

pub type ClientAuthorizer = Arc<dyn Fn(&Client) -> bool + Send + Sync>;

pub trait SecurityDelegate: Send + Sync {
    fn can_manage_clipboard(&self, client: &Client) -> bool;
    fn can_capture_outputs(&self, client: &Client) -> bool;
    fn shows_system_dialogs(&self, pid: i64) -> bool;
    fn can_control_computer(&self, _: &Client) -> bool {
        false
    }
    fn can_place_windows(&self, _: &Client) -> bool {
        false
    }
    fn can_send_keys(&self, _: &Client) -> bool {
        false
    }
}

fn canonical_paths(paths: &[PathBuf]) -> Vec<PathBuf> {
    paths
        .iter()
        .filter_map(|path| fs::canonicalize(path).ok())
        .collect()
}

fn runs_one_of(pid: i64, executables: &[PathBuf]) -> bool {
    // Never reinterpret a negative or overflowing PID as an unrelated process.
    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    if pid <= 0 || executables.is_empty() {
        return false;
    }
    let process = Path::new("/proc").join(pid.to_string());
    let Ok(info) = fs::metadata(&process) else {
        return false;
    };
    if info.uid() != rustix::process::getuid().as_raw() {
        return false;
    }
    fs::canonicalize(process.join("exe")).is_ok_and(|executable| executables.contains(&executable))
}

fn client_runs_one_of(client: &Client, executables: &[PathBuf]) -> bool {
    let Some(credentials) = client
        .get_data::<TrackedClientData>()
        .and_then(TrackedClientData::credentials)
    else {
        return false;
    };
    credentials.uid == rustix::process::getuid()
        && runs_one_of(i64::from(credentials.pid.as_raw_pid()), executables)
}

pub struct ExecutableSecurityDelegate {
    clipboard_clients: Vec<PathBuf>,
    capture_clients: Vec<PathBuf>,
    system_dialog_clients: Vec<PathBuf>,
    computer_control_clients: Vec<PathBuf>,
    window_placement_clients: Vec<PathBuf>,
    capture_enabled: bool,
}
impl ExecutableSecurityDelegate {
    pub fn new(
        clipboard_clients: &[PathBuf],
        capture_clients: &[PathBuf],
        system_dialog_clients: &[PathBuf],
        capture_enabled: bool,
        computer_control_clients: &[PathBuf],
        window_placement_clients: &[PathBuf],
    ) -> Self {
        Self {
            clipboard_clients: canonical_paths(clipboard_clients),
            capture_clients: canonical_paths(capture_clients),
            system_dialog_clients: canonical_paths(system_dialog_clients),
            computer_control_clients: canonical_paths(computer_control_clients),
            window_placement_clients: canonical_paths(window_placement_clients),
            capture_enabled,
        }
    }
    /// Source uses the same executable group as window placement, and only
    /// the process' actual executable identity can select that key policy.
    pub fn binds_command_key(&self, pid: i64) -> bool {
        runs_one_of(pid, &self.window_placement_clients)
    }
}
impl SecurityDelegate for ExecutableSecurityDelegate {
    fn can_manage_clipboard(&self, client: &Client) -> bool {
        client_runs_one_of(client, &self.clipboard_clients)
    }
    fn can_capture_outputs(&self, client: &Client) -> bool {
        self.capture_enabled && client_runs_one_of(client, &self.capture_clients)
    }
    fn shows_system_dialogs(&self, pid: i64) -> bool {
        runs_one_of(pid, &self.system_dialog_clients)
    }
    fn can_control_computer(&self, client: &Client) -> bool {
        self.capture_enabled && client_runs_one_of(client, &self.computer_control_clients)
    }
    fn can_place_windows(&self, client: &Client) -> bool {
        client_runs_one_of(client, &self.window_placement_clients)
    }
    fn can_send_keys(&self, client: &Client) -> bool {
        self.can_place_windows(client)
    }
}
