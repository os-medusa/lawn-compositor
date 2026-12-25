// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Port of src/xwayland/runtime_directory.{h,cpp}.

use rustix::fd::OwnedFd;
use rustix::fs::{FlockOperation, Mode, OFlags, flock, open};
use std::ffi::{CString, OsString};
use std::fs;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

pub const PREFIX: &str = "cutefish-xwayland-";

fn remove_leftovers(parent: &Path) {
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    for entry in entries.map_while(Result::ok) {
        if !entry.file_name().as_bytes().starts_with(PREFIX.as_bytes())
            || !entry.file_type().is_ok_and(|ty| ty.is_dir())
        {
            continue;
        }
        let path = entry.path();
        let Ok(fd) = open(
            &path,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        ) else {
            continue;
        };
        if flock(&fd, FlockOperation::NonBlockingLockExclusive).is_ok()
            && path.join("Xauthority").exists()
        {
            let _ = fs::remove_dir_all(&path);
        }
    }
}

#[allow(unsafe_code)]
fn mkdtemp(path: &Path) -> Option<PathBuf> {
    let mut bytes = CString::new(path.as_os_str().as_bytes())
        .ok()?
        .into_bytes_with_nul();
    // SAFETY: writable, NUL-terminated buffer ending in six X's. mkdtemp only
    // overwrites that suffix. Capture the path while its buffer still exists.
    if unsafe { libc::mkdtemp(bytes.as_mut_ptr().cast()) }.is_null() {
        return None;
    }
    bytes.pop();
    Some(OsString::from_vec(bytes).into())
}

#[derive(Debug, Default)]
pub struct RuntimeDirectory {
    path: PathBuf,
    lock: Option<OwnedFd>,
}

impl RuntimeDirectory {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn create(&mut self, parent: &Path) -> bool {
        self.remove();
        remove_leftovers(parent);
        // Preserve the C++ concatenation even for an empty parent.
        let mut pattern = parent.as_os_str().to_os_string();
        pattern.push("/");
        pattern.push(PREFIX);
        pattern.push("XXXXXX");
        let Some(path) = mkdtemp(Path::new(&pattern)) else {
            return false;
        };
        let fd = open(
            &path,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .and_then(|fd| {
            flock(&fd, FlockOperation::LockExclusive)?;
            Ok(fd)
        });
        match fd {
            Ok(fd) => {
                self.lock = Some(fd);
                self.path = path;
                true
            }
            Err(_) => {
                let _ = fs::remove_dir_all(path);
                false
            }
        }
    }

    pub fn remove(&mut self) {
        if !self.path.as_os_str().is_empty() {
            let _ = fs::remove_dir_all(&self.path);
            self.path.clear();
        }
        self.lock = None;
    }
}

impl Drop for RuntimeDirectory {
    fn drop(&mut self) {
        self.remove();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};
    struct Parent(PathBuf);
    impl Parent {
        fn new() -> Self {
            Self(mkdtemp(&std::env::temp_dir().join("lawn-xruntime-test-XXXXXX")).unwrap())
        }
        fn write(&self, name: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::create_dir_all(&path).unwrap();
            fs::write(path.join("Xauthority"), b"cookie").unwrap();
            path
        }
    }
    impl Drop for Parent {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    #[test]
    fn creates_locked_directory_and_removes_after_use() {
        let parent = Parent::new();
        let path = {
            let mut dir = RuntimeDirectory::default();
            assert!(dir.create(&parent.0));
            let path = dir.path().to_path_buf();
            assert!(
                path.file_name()
                    .unwrap()
                    .as_bytes()
                    .starts_with(PREFIX.as_bytes())
            );
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o700
            );
            path
        };
        assert!(!path.exists());
    }
    #[test]
    fn removes_leftovers_but_not_symlinks_or_unrelated_dirs() {
        let parent = Parent::new();
        let crashed = parent.write("cutefish-xwayland-crashed");
        let kept = parent.write("cutefish-session-x11-kept");
        let link = parent.0.join("cutefish-xwayland-link");
        symlink(&kept, &link).unwrap();
        let mut dir = RuntimeDirectory::default();
        assert!(dir.create(&parent.0));
        assert!(!crashed.exists());
        assert!(kept.join("Xauthority").exists());
        assert!(link.is_symlink());
    }
    #[test]
    fn keeps_directory_with_live_flock() {
        let parent = Parent::new();
        let mut running = RuntimeDirectory::default();
        assert!(running.create(&parent.0));
        fs::write(running.path().join("Xauthority"), b"cookie").unwrap();
        let mut next = RuntimeDirectory::default();
        assert!(next.create(&parent.0));
        assert!(running.path().join("Xauthority").exists());
        assert_ne!(next.path(), running.path());
    }
    #[test]
    fn keeps_not_yet_locked_directory_and_recreate_removes_old_directory() {
        let parent = Parent::new();
        let starting = parent.0.join("cutefish-xwayland-starting");
        fs::create_dir(&starting).unwrap();
        let mut dir = RuntimeDirectory::default();
        assert!(dir.create(&parent.0));
        assert!(starting.exists());
        let path = dir.path().to_owned();
        assert!(!dir.create(&parent.0.join("absent")));
        assert!(!path.exists());
        assert!(dir.path().as_os_str().is_empty());
    }
}
