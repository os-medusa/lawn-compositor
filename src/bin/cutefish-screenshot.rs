// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::tools::screenshot::{self, Command};
use lawn_toolkit::base::dbus::{Bus, Connection};
use std::process::ExitCode;

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().collect();
    match screenshot::parse(&args)? {
        Command::Help(help) => {
            print!("{help}");
            Ok(())
        }
        Command::List => {
            let connection = wayland_client::Connection::connect_to_env()
                .map_err(|_| "Cannot connect to Wayland display".to_owned())?;
            screenshot::list_outputs(&connection, std::io::stdout())
        }
        Command::Capture {
            output,
            cursor,
            destination,
        } => async_io::block_on(async {
            let bus = Connection::open(Bus::Session)
                .await
                .map_err(|_| "Cannot connect to the session bus".to_owned())?;
            screenshot::capture_output(&bus, &output, cursor, &destination).await
        }),
    }
}
fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}
