// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Original TrashMonitor::look, with byte-preserving Linux mount paths.
use rustix::{
    fs::{Access, AtFlags, CWD, accessat},
    process::getuid,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs,
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::MetadataExt,
    },
    path::{Path, PathBuf},
};
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrashState {
    pub empty: bool,
    pub paths: Vec<PathBuf>,
    pub entries: BTreeMap<PathBuf, Vec<OsString>>,
}
impl Default for TrashState {
    fn default() -> Self {
        Self {
            empty: true,
            paths: Vec::new(),
            entries: BTreeMap::new(),
        }
    }
}
fn holds_no_trash(point: &Path, kind: &[u8]) -> bool {
    let raw = point.as_os_str().as_bytes();
    for system in [b"/proc".as_slice(), b"/sys", b"/dev", b"/run"] {
        if raw == system || (raw.starts_with(system) && raw.get(system.len()) == Some(&b'/')) {
            return !raw.starts_with(b"/run/media/");
        }
    }
    matches!(
        kind,
        b"proc"
            | b"sysfs"
            | b"devtmpfs"
            | b"devpts"
            | b"cgroup"
            | b"cgroup2"
            | b"debugfs"
            | b"tracefs"
            | b"securityfs"
            | b"bpf"
            | b"pstore"
            | b"autofs"
            | b"mqueue"
            | b"hugetlbfs"
            | b"configfs"
            | b"fusectl"
            | b"efivarfs"
            | b"nsfs"
            | b"binfmt_misc"
            | b"rpc_pipefs"
            | b"fuse.portal"
            | b"fuse.gvfsd-fuse"
            | b"fuse.cutefish-mountd"
            | b"tmpfs"
            | b"ramfs"
            | b"nfs"
            | b"nfs4"
            | b"cifs"
            | b"smb3"
            | b"smbfs"
            | b"ncpfs"
            | b"afs"
            | b"ceph"
            | b"9p"
            | b"glusterfs"
            | b"coda"
            | b"davfs"
            | b"fuse.sshfs"
            | b"fuse.rclone"
            | b"fuse.davfs2"
    )
}
pub fn unescape_mount_point(field: &[u8]) -> PathBuf {
    let mut result = Vec::with_capacity(field.len());
    let mut i = 0;
    while i < field.len() {
        if field[i] == b'\\'
            && i + 3 < field.len()
            && field[i + 1..i + 4]
                .iter()
                .all(|c| (b'0'..=b'7').contains(c))
        {
            result.push(
                (u16::from(field[i + 1] - b'0') * 64
                    + u16::from(field[i + 2] - b'0') * 8
                    + u16::from(field[i + 3] - b'0')) as u8,
            );
            i += 4;
        } else {
            result.push(field[i]);
            i += 1;
        }
    }
    PathBuf::from(OsString::from_vec(result))
}
pub fn mount_points(table: &[u8]) -> Vec<PathBuf> {
    let mut mounts: Vec<(PathBuf, Vec<u8>)> = Vec::new();
    for line in table.split(|b| *b == b'\n') {
        let fields: Vec<_> = line.split(|b| *b == b' ').collect();
        if fields.len() < 5 {
            continue;
        }
        let Some(separator) = fields
            .iter()
            .enumerate()
            .skip(6)
            .find_map(|(i, field)| (*field == b"-").then_some(i))
        else {
            continue;
        };
        let Some(kind) = fields.get(separator + 1) else {
            continue;
        };
        let point = unescape_mount_point(fields[4]);
        if !point.is_absolute() {
            continue;
        }
        if let Some(existing) = mounts.iter_mut().find(|(p, _)| *p == point) {
            existing.1 = kind.to_vec();
        } else {
            mounts.push((point, kind.to_vec()));
        }
    }
    mounts
        .into_iter()
        .filter_map(|(point, kind)| {
            (!holds_no_trash(&point, &kind)
                && accessat(CWD, &point, Access::EXEC_OK, AtFlags::empty()).is_ok())
            .then_some(point)
        })
        .collect()
}
pub fn look(mount_table: &Path, home_trash: &Path) -> TrashState {
    let uid = getuid().as_raw();
    let uid_name = uid.to_string();
    let private = format!(".Trash-{uid}");
    let mut trashes = vec![home_trash.to_path_buf()];
    let mut seen = BTreeSet::new();
    if let Ok(st) = fs::metadata(home_trash) {
        seen.insert((st.dev(), st.ino()));
    }
    let points = fs::read(mount_table).map_or_else(|_| Vec::new(), |table| mount_points(&table));
    for point in &points {
        let shared = point.join(".Trash");
        let shared_usable =
            fs::symlink_metadata(&shared).is_ok_and(|st| st.is_dir() && st.mode() & 0o1000 != 0);
        for path in [
            shared_usable.then(|| shared.join(&uid_name)),
            Some(point.join(&private)),
        ]
        .into_iter()
        .flatten()
        {
            if let Ok(st) = fs::symlink_metadata(&path) {
                if st.is_dir() && st.uid() == uid && seen.insert((st.dev(), st.ino())) {
                    trashes.push(path);
                }
            }
        }
    }
    let mut result = TrashState::default();
    for trash in trashes {
        let files = trash.join("files");
        if files.is_dir() {
            if result.empty
                && fs::read_dir(&files)
                    .is_ok_and(|mut it| it.next().is_some_and(|entry| entry.is_ok()))
            {
                result.empty = false;
            }
            result.paths.push(files);
        } else {
            result
                .entries
                .entry(trash.clone())
                .or_default()
                .push("files".into());
        }
        if let (Some(parent), Some(name)) = (trash.parent(), trash.file_name()) {
            result
                .entries
                .entry(parent.to_path_buf())
                .or_default()
                .push(name.into());
        }
    }
    for point in points {
        if accessat(CWD, &point, Access::WRITE_OK, AtFlags::empty()).is_ok() {
            let names = result.entries.entry(point.clone()).or_default();
            names.push(".Trash".into());
            names.push(private.clone().into());
        }
        let shared = point.join(".Trash");
        if shared.is_dir() {
            result
                .entries
                .entry(shared)
                .or_default()
                .push(uid_name.clone().into());
        }
    }
    result
}
