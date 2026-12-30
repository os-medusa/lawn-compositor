// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
use lawn_compositor::{
    ipc::display_config_service::SERVICE,
    tools::displayctl::{ask_to_keep, needs_terminal, run},
};
use lawn_toolkit::base::{
    command_line::{CommandLineOption, CommandLineParser},
    dbus::{Bus, Connection},
};
use std::{
    io::{IsTerminal, stderr, stdin, stdout},
    time::Duration,
};
fn main() {
    let mut parser = CommandLineParser::default();
    parser.add_help_option();
    parser.add_option(CommandLineOption::new(
        ["json"],
        "Emit versioned HDR output state as JSON",
        "",
        "",
    ));
    parser.add_option(CommandLineOption::new(
        ["service"],
        "D-Bus service name",
        "name",
        SERVICE,
    ));
    parser.add_positional_argument("command","list, test FILE, apply FILE (preview and confirm), set FILE (save immediately), power STATE [DISPLAY...], or hdr [ID [on|off]], hdr [ID] --json, hdr preview ID on|off|keep [WHITE_NITS]","");
    parser.add_positional_argument("arguments", "Command arguments", "[arguments...]");
    let argv: Vec<_> = std::env::args().collect();
    parser.process(&argv);
    let args = parser.positional_arguments();
    if args.is_empty() {
        parser.show_help(2);
    }
    let input = stdin();
    if needs_terminal(args) && !input.is_terminal() {
        eprintln!("Preview requires an interactive terminal for confirmation");
        std::process::exit(2)
    }
    let code = async_io::block_on(async {
        let Ok(bus) = Connection::open(Bus::Session).await else {
            eprintln!("Display configuration service is unavailable");
            return 1;
        };
        run(
            &bus,
            parser.value("service"),
            args,
            parser.is_set("json"),
            &mut stdout(),
            &mut stderr(),
            |deadline, err| ask_to_keep(&input, deadline, err),
            Duration::from_secs(15),
        )
        .await
    });
    std::process::exit(code);
}
