// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::shell::common::process_info::*;
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};
#[test]
fn source_script_interpreter_and_plain_command() {
    let cases: [(&[u8], &str, &str); 5] = [
        (b"/usr/bin/editor\0--new\0", "/usr/bin/editor", "editor"),
        (
            b"/usr/bin/python3.12\0-u\0/home/user/a.py\0arg\0",
            "/home/user/a.py",
            "a.py",
        ),
        (b"/bin/bash\0./script.sh\0", "./script.sh", "script.sh"),
        (b"node\0--watch\0app.js\0", "app.js", "app.js"),
        (b"python-foo\0arg\0", "python-foo", "python-foo"),
    ];
    for (cmd, program, name) in cases {
        assert_eq!(
            parse_process_command(cmd),
            ProcessCommand {
                program: program.into(),
                name: name.into()
            }
        );
    }
    for cmd in [
        b"".as_slice(),
        b"\0arg",
        b"python3\0-c\0print()",
        b"node\0-e\0code",
        b"python3\0-m\0module",
        b"bash\0--login\0",
    ] {
        assert_eq!(parse_process_command(cmd), ProcessCommand::default());
    }
}
#[test]
fn source_parent_pid_is_after_last_closing_parenthesis() {
    assert_eq!(parse_parent_process(b"42 (a weird ) name) S 101 42 0"), 101);
    assert_eq!(parse_parent_process(b"42 (a) S 0 42"), 0);
    assert_eq!(parse_parent_process(b"42 (a"), 0);
    assert_eq!(parse_parent_process(b"42 (a) S bad"), 0);
}
#[test]
fn source_proc_file_reads_use_pid_paths_and_missing_default() {
    struct Fixture(PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let f = Fixture(std::env::temp_dir().join(format!(
        "lawn-process-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    )));
    fs::create_dir_all(f.0.join("42")).unwrap();
    fs::write(f.0.join("42/cmdline"), b"/usr/bin/perl\0/tmp/example.pl\0").unwrap();
    fs::write(f.0.join("42/stat"), b"42 (example) S 7 1").unwrap();
    assert_eq!(process_command_at(&f.0, 42).name, "example.pl");
    assert_eq!(parent_process_at(&f.0, 42), 7);
    assert_eq!(process_command_at(&f.0, 0), ProcessCommand::default());
    assert_eq!(process_command_at(&f.0, 99), ProcessCommand::default());
    assert_eq!(parent_process_at(&f.0, 99), 0);
}
