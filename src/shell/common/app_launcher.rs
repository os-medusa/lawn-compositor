// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source ApplicationLauncher fallback while AppRuntime is unavailable.
use lawn_toolkit::base::{
    desktop_entry::DesktopEntry, event_loop::EventLoop, mime_apps, process::Process,
};
use std::{ffi::OsString, path::Path, rc::Rc};
pub type TokenSource = Rc<dyn Fn() -> String>;
pub struct ApplicationLauncher {
    ev: Rc<EventLoop>,
    create_token: Option<TokenSource>,
}
fn start_here(command: &[String], working_directory: &str, token: &str) -> bool {
    let Some(program) = command.first().filter(|p| !p.is_empty()) else {
        return false;
    };
    let env = if token.is_empty() {
        vec![]
    } else {
        vec![("XDG_ACTIVATION_TOKEN".into(), token.into())]
    };
    let dir = (!working_directory.is_empty()).then(|| Path::new(working_directory));
    Process::start_detached(program, &command[1..], dir, &env).is_ok_and(|pid| pid > 0)
}
impl ApplicationLauncher {
    // No session bus runtime in this build. Preserve the original direct fallback,
    // not an invented D-Bus service or unverified runtime success.
    pub fn new(ev: &Rc<EventLoop>, create_token: Option<TokenSource>) -> Self {
        Self {
            ev: ev.clone(),
            create_token,
        }
    }
    fn new_token(&self) -> String {
        self.create_token.as_ref().map_or_else(String::new, |f| f())
    }
    pub fn launch(&self, entry: &DesktopEntry, arguments: &[String], done: impl FnOnce(bool)) {
        let command = entry.command_for_arguments(arguments);
        self.launch_command(&command, &entry.working_directory, &entry.id, done);
    }
    pub fn launch_command(
        &self,
        command: &[String],
        working_directory: &str,
        _app_id: &str,
        done: impl FnOnce(bool),
    ) {
        if command.first().is_none_or(String::is_empty) {
            done(false);
            return;
        }
        done(start_here(command, working_directory, &self.new_token()));
    }
    pub fn open_uri(&self, uri: &str) {
        let token = self.new_token();
        let owned = uri.to_owned();
        let fallback = token.clone();
        mime_apps::open_uri(
            &self.ev,
            uri,
            &token,
            &mime_apps::list_paths(),
            move |started| {
                if !started {
                    start_here(&["xdg-open".into(), owned], "", &fallback);
                }
            },
        );
    }
    pub fn start_detached(program: &str, arguments: &[String], environment: &[String]) -> bool {
        let env: Vec<(OsString, OsString)> = environment
            .iter()
            .filter_map(|v| {
                v.split_once('=')
                    .map(|(name, value)| (name.into(), value.into()))
            })
            .collect();
        Process::start_detached(program, arguments, None, &env).is_ok_and(|pid| pid > 0)
    }
    // No valid AppRuntime/FileManager proxy in the headless build; the original
    // invalid-bus path sends nothing. These return false rather than fake success.
    pub fn quit_application(&self, _app_id: &str) -> bool {
        false
    }
    pub fn open_in_file_manager(_path: &str) -> bool {
        false
    }
}
