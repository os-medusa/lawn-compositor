// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::shell::dock::trash_scan::*;
use std::{
    fs,
    os::unix::{
        ffi::OsStrExt,
        fs::{PermissionsExt, symlink},
    },
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};
struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let p = std::env::temp_dir().join(format!(
            "lawn-trash-scan-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&p).unwrap();
        Self(p)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn line(point: &Path, kind: &str) -> String {
    format!(
        "36 35 98:0 / {} rw - {kind} /dev/sda1 rw\n",
        point.to_string_lossy().replace(' ', "\\040")
    )
}
#[test]
fn source_mount_escape_and_visible_trashes() {
    assert_eq!(
        unescape_mount_point(b"/a\\040b\\011c\\012d\\134e")
            .as_os_str()
            .as_bytes(),
        b"/a b\tc\nd\\e"
    );
    assert_eq!(
        unescape_mount_point(b"/non-utf8-\\377")
            .as_os_str()
            .as_bytes(),
        b"/non-utf8-\xff"
    );
    let f = Fixture::new();
    let volume = f.0.join("my volume");
    fs::create_dir(&volume).unwrap();
    let mount = f.0.join("mountinfo");
    fs::write(&mount, line(&volume, "ext4")).unwrap();
    let home = f.0.join("Trash");
    let uid = rustix::process::getuid().as_raw();
    let state = look(&mount, &home);
    assert!(state.empty);
    assert!(state.entries[&volume].contains(&format!(".Trash-{uid}").into()));
    let files = volume.join(format!(".Trash-{uid}/files"));
    fs::create_dir_all(&files).unwrap();
    fs::write(files.join("note.txt"), "x").unwrap();
    let state = look(&mount, &home);
    assert!(!state.empty);
    assert!(state.paths.contains(&files));
    fs::remove_file(files.join("note.txt")).unwrap();
    assert!(look(&mount, &home).empty);
    fs::create_dir_all(home.join("files")).unwrap();
    fs::write(home.join("files/old.txt"), "x").unwrap();
    assert!(!look(&mount, &home).empty);
}
#[test]
fn source_mount_type_filter_latest_overmount_and_shared_sticky_requirements() {
    let f = Fixture::new();
    let memory = f.0.join("tmp");
    let removable = f.0.join("media");
    let network = f.0.join("remote");
    let replaced = f.0.join("overmount");
    for p in [&memory, &removable, &network, &replaced] {
        fs::create_dir(p).unwrap();
    }
    let mount = f.0.join("mountinfo");
    let table = [
        line(&memory, "tmpfs"),
        line(&removable, "vfat"),
        line(&network, "nfs"),
        line(&replaced, "ext4"),
        line(&replaced, "ramfs"),
    ]
    .concat();
    fs::write(&mount, &table).unwrap();
    assert_eq!(mount_points(table.as_bytes()), vec![removable.clone()]);
    let uid = rustix::process::getuid().as_raw();
    let shared = removable.join(".Trash");
    let files = shared.join(format!("{uid}/files"));
    fs::create_dir_all(&files).unwrap();
    fs::write(files.join("note"), "x").unwrap();
    let home = f.0.join("Trash");
    assert!(look(&mount, &home).empty);
    fs::set_permissions(&shared, fs::Permissions::from_mode(0o1777)).unwrap();
    assert!(!look(&mount, &home).empty);
    let target = f.0.join("shared-real");
    fs::rename(&shared, &target).unwrap();
    symlink(&target, &shared).unwrap();
    assert!(look(&mount, &home).empty);
    symlink(
        target.join(uid.to_string()),
        removable.join(format!(".Trash-{uid}")),
    )
    .unwrap();
    assert!(look(&mount, &home).empty);
}
