// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Port of private server files, displayfd readiness, restart policy in xwayland_server.cpp.
// These pieces do not launch or publish an X server by themselves.
use super::{runtime_directory::RuntimeDirectory, surface_association::LIMIT};
use std::{
    collections::VecDeque,
    fs::{File, OpenOptions},
    io::Write,
    os::{
        fd::{AsFd, IntoRawFd},
        unix::fs::OpenOptionsExt,
    },
    path::{Path, PathBuf},
};

#[derive(Clone)]
pub struct Options {
    pub executable: PathBuf,
    pub readiness_file: PathBuf,
    pub software: bool,
    pub timeout_ms: i32,
    pub restart_limit: i32,
    pub ping_timeout_ms: i32,
    pub window_limit: usize,
    pub lazy: bool,
    pub idle_exit_ms: i32,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            executable: "/usr/bin/Xwayland".into(),
            readiness_file: Default::default(),
            software: false,
            timeout_ms: 10_000,
            restart_limit: 3,
            ping_timeout_ms: 5_000,
            window_limit: LIMIT,
            lazy: false,
            idle_exit_ms: 0,
        }
    }
}

#[allow(unsafe_code)]
fn close_file(file: File) -> bool {
    // SAFETY: into_raw_fd transfers the only ownership; Linux close is never retried.
    unsafe { libc::close(file.into_raw_fd()) == 0 }
}
struct AuthEntry([u8; 44]);
impl AuthEntry {
    #[allow(unsafe_code)]
    fn wipe(&mut self) {
        // SAFETY: the whole initialized record is owned and exclusively borrowed.
        unsafe { libc::explicit_bzero(self.0.as_mut_ptr().cast(), self.0.len()) };
    }
}
impl Drop for AuthEntry {
    fn drop(&mut self) {
        self.wipe();
    }
}
impl AuthEntry {
    #[allow(unsafe_code)]
    fn generate(&mut self) -> Result<(), &'static str> {
        // [FamilyWild, address len=0, number len=0, name len=18], then the
        // name, data length and 16 random bytes, in Xauthority's network order.
        self.0[..8].copy_from_slice(&[255, 255, 0, 0, 0, 0, 0, 18]);
        self.0[8..26].copy_from_slice(b"MIT-MAGIC-COOKIE-1");
        self.0[26..28].copy_from_slice(&16u16.to_be_bytes());
        let cookie = &mut self.0[28..];
        // SAFETY: Linux fills at most the length of the 16-byte mutable slice.
        if unsafe { libc::getrandom(cookie.as_mut_ptr().cast(), cookie.len(), 0) }
            != cookie.len() as isize
        {
            return Err("cannot generate authentication cookie");
        }
        Ok(())
    }
}
pub struct SessionFiles {
    directory: RuntimeDirectory,
    authority: PathBuf,
}
impl SessionFiles {
    pub fn create(parent: &Path) -> Result<Self, &'static str> {
        let mut directory = RuntimeDirectory::default();
        if !directory.create(parent) {
            return Err("cannot create private runtime directory");
        }
        let authority = directory.path().join("Xauthority");
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&authority)
            .map_err(|_| "cannot create Xauthority")?;
        let mut entry = AuthEntry([0; 44]);
        entry.generate()?;
        let written = file.write_all(&entry.0).is_ok();
        // Wipe in place even before reporting errors from close().
        entry.wipe();
        if !close_file(file) || !written {
            return Err("cannot write Xauthority");
        }
        Ok(Self {
            directory,
            authority,
        })
    }
    pub fn authority(&self) -> &Path {
        &self.authority
    }
    pub fn directory(&self) -> &Path {
        self.directory.path()
    }
}
#[derive(Default)]
pub struct RestartHistory(VecDeque<i64>);
impl RestartHistory {
    pub fn may_restart(&mut self, now_ms: i64, limit: i32) -> bool {
        while self
            .0
            .front()
            .is_some_and(|&first| i128::from(now_ms) - i128::from(first) > 60_000)
        {
            self.0.pop_front();
        }
        if limit <= 0 || self.0.len() >= limit as usize {
            return false;
        }
        self.0.push_back(now_ms);
        true
    }
}
#[derive(Default)]
pub struct DisplayReadiness {
    pending: Vec<u8>,
}
impl DisplayReadiness {
    /// Read the original nonblocking displayfd. None means a fragmented
    /// response; only a full line on the same display can advance publication.
    pub fn read_display(
        &mut self,
        fd: impl AsFd,
        previous: &str,
    ) -> Result<Option<String>, &'static str> {
        let mut buf = [0; 32];
        loop {
            match rustix::io::read(&fd, &mut buf[..]) {
                Ok(n) if n > 0 => {
                    self.pending.extend_from_slice(&buf[..n]);
                    if self.pending.len() > 12 {
                        return Err("oversized displayfd response");
                    }
                }
                Err(rustix::io::Errno::INTR) => continue,
                Err(rustix::io::Errno::AGAIN) => break,
                _ => {
                    if !self.pending.ends_with(b"\n") {
                        return Err("displayfd closed before readiness");
                    }
                    break;
                }
            }
        }
        if !self.pending.contains(&b'\n') {
            return Ok(None);
        }
        let Some(value) = self.pending.strip_suffix(b"\n") else {
            return Err("malformed displayfd response");
        };
        if value.is_empty() || !value.iter().all(u8::is_ascii_digit) {
            return Err("malformed displayfd response");
        }
        let num = std::str::from_utf8(value)
            .ok()
            .and_then(|s| s.parse::<u32>().ok())
            .filter(|&n| n <= 65535)
            .ok_or("malformed displayfd response")?;
        let display = format!(":{num}");
        if !previous.is_empty() && previous != display {
            return Err("restarted on another display");
        }
        Ok(Some(display))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};
    #[test]
    fn private_real_xauthority_is_familywild_with_16_byte_random_cookie() {
        let parent = std::env::temp_dir().join(format!(
            "lawn-sessionfiles-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&parent).unwrap();
        let first = SessionFiles::create(&parent).unwrap();
        let second = SessionFiles::create(&parent).unwrap();
        let bytes = fs::read(first.authority()).unwrap();
        assert_eq!(bytes.len(), 44);
        assert_eq!(&bytes[..8], &[255, 255, 0, 0, 0, 0, 0, 18]);
        assert_eq!(&bytes[8..26], b"MIT-MAGIC-COOKIE-1");
        assert_eq!(&bytes[26..28], &[0, 16]);
        assert_ne!(&bytes[28..], &fs::read(second.authority()).unwrap()[28..]);
        assert_eq!(
            fs::metadata(first.authority())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        let dir = first.directory().to_owned();
        drop(first);
        assert!(!dir.exists());
        drop(second);
        fs::remove_dir(parent).unwrap();
    }
    #[test]
    fn fragmented_nonblocking_read_and_same_display() {
        use rustix::pipe::{PipeFlags, pipe_with};
        let (r, w) = pipe_with(PipeFlags::NONBLOCK).unwrap();
        let mut read = DisplayReadiness::default();
        assert_eq!(read.read_display(&r, "").unwrap(), None);
        rustix::io::write(&w, b"0002").unwrap();
        assert_eq!(read.read_display(&r, "").unwrap(), None);
        rustix::io::write(&w, b"\n").unwrap();
        drop(w);
        assert_eq!(read.read_display(r, ":2").unwrap().as_deref(), Some(":2"));
    }
    #[test]
    fn invalid_or_wrong_display_and_closed_pipe() {
        for (bytes, display, error) in [
            (b"0".as_slice(), "", "displayfd closed before readiness"),
            (b"100000000000\n", "", "oversized displayfd response"),
            (b"65536\n", "", "malformed displayfd response"),
            (b"2\n3\n", "", "malformed displayfd response"),
            (b"\n", "", "malformed displayfd response"),
            (b"2\n", ":3", "restarted on another display"),
        ] {
            let (r, w) = rustix::pipe::pipe().unwrap();
            rustix::io::write(&w, bytes).unwrap();
            drop(w);
            assert_eq!(
                DisplayReadiness::default().read_display(r, display),
                Err(error)
            );
        }
    }
    #[test]
    fn restarts_use_strict_sixty_second_boundary() {
        let mut history = RestartHistory::default();
        assert!(history.may_restart(0, 2));
        assert!(history.may_restart(1, 2));
        assert!(!history.may_restart(60_000, 2));
        assert!(history.may_restart(60_001, 2));
        assert!(!history.may_restart(60_001, 2));
        assert!(!history.may_restart(300_000, 0));
    }
}
