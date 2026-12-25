// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use std::{fs, path::Path};
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProcessCommand {
    pub program: String,
    pub name: String,
}
fn is_script_interpreter(name: &str) -> bool {
    ["python", "perl", "ruby", "lua"].iter().any(|prefix| {
        name.strip_prefix(prefix)
            .is_some_and(|s| s.bytes().all(|b| b.is_ascii_digit() || b == b'.'))
    }) || matches!(name, "node" | "nodejs" | "gjs" | "sh" | "bash" | "dash")
}
fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or("")
}
pub fn parse_process_command(cmdline: &[u8]) -> ProcessCommand {
    if cmdline.first().is_none_or(|b| *b == 0) {
        return ProcessCommand::default();
    }
    let mut args = cmdline.split(|b| *b == 0);
    let mut program = String::from_utf8_lossy(args.next().unwrap_or_default()).into_owned();
    if is_script_interpreter(file_name(&program)) {
        program.clear();
        for argument in args {
            if argument.is_empty() || matches!(argument, b"-c" | b"-e" | b"-m") {
                break;
            }
            if argument.starts_with(b"-") {
                continue;
            }
            program = String::from_utf8_lossy(argument).into_owned();
            break;
        }
        if program.is_empty() {
            return ProcessCommand::default();
        }
    }
    ProcessCommand {
        name: file_name(&program).into(),
        program,
    }
}
pub fn parse_parent_process(stat: &[u8]) -> i64 {
    let Some(close) = stat.iter().rposition(|b| *b == b')') else {
        return 0;
    };
    let Some(rest) = stat.get(close + 2..) else {
        return 0;
    };
    let mut fields = rest.split(|b| *b == b' ');
    let _ = fields.next();
    fields
        .next()
        .and_then(|field| std::str::from_utf8(field).ok())
        .and_then(|field| field.parse::<i64>().ok())
        .unwrap_or(0)
}
pub fn process_command_at(proc_root: &Path, pid: i64) -> ProcessCommand {
    if pid <= 0 {
        return ProcessCommand::default();
    }
    fs::read(proc_root.join(pid.to_string()).join("cmdline")).map_or_else(
        |_| ProcessCommand::default(),
        |cmdline| parse_process_command(&cmdline),
    )
}
pub fn parent_process_at(proc_root: &Path, pid: i64) -> i64 {
    fs::read(proc_root.join(pid.to_string()).join("stat"))
        .map_or(0, |stat| parse_parent_process(&stat))
}
pub fn process_command(pid: i64) -> ProcessCommand {
    process_command_at(Path::new("/proc"), pid)
}
pub fn parent_process(pid: i64) -> i64 {
    parent_process_at(Path::new("/proc"), pid)
}
