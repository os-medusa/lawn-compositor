// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! Fixed trusted subprocess boundary from pam_backend.cpp. This is *not*
//! another implementation of PAM: the existing installed C helper still
//! owns the conversation, PAM_DISALLOW_NULL_AUTHTOK and pam_acct_mgmt.
//! Neither construction nor module import reads NSS or starts a process.
use super::{HelperExit, PamHelper, PasswordAttempt};
use crate::auth::secret::{Secret, wipe};
use lawn_toolkit::base::file::write_without_sigpipe;
use std::{
    ffi::{CStr, OsStr},
    io,
    os::unix::{fs::MetadataExt, process::ExitStatusExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};

#[derive(Default)]
pub struct NativePasswordHelper;
impl NativePasswordHelper {
    pub fn verified() -> io::Result<Self> {
        trusted_helper()?;
        if current_real_login().is_none_or(|name| name.is_empty()) {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "Current real UID has no login",
            ));
        }
        Ok(Self)
    }
}
/// Root-controlled fixed executable and service policy. A user-writable
/// directory would allow replacing the verifier between checking and exec.
fn protected_file(path: &Path, executable: bool) -> io::Result<PathBuf> {
    if !path.is_absolute() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let canonical = std::fs::canonicalize(path)?;
    let metadata = std::fs::metadata(&canonical)?;
    if !metadata.is_file()
        || metadata.uid() != 0
        || metadata.mode() & 0o022 != 0
        || (executable && metadata.mode() & 0o111 == 0)
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Untrusted auth dependency",
        ));
    }
    // Check both the original path and the canonical target's parent chain.
    for name in [path, canonical.as_path()] {
        for parent in name.ancestors().skip(1) {
            let metadata = std::fs::metadata(parent)?;
            if !metadata.is_dir() || metadata.uid() != 0 || metadata.mode() & 0o022 != 0 {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "Untrusted auth directory",
                ));
            }
        }
    }
    Ok(canonical)
}
fn trusted_helper() -> io::Result<PathBuf> {
    let path = Path::new(
        option_env!("CUTEFISH_AUTH_HELPER").unwrap_or("/usr/libexec/cutefish-auth-helper"),
    );
    if path.file_name() != Some(OsStr::new("cutefish-auth-helper")) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let service = option_env!("LAWN_PAM_SERVICE").unwrap_or("cutefish-auth");
    let policy = match service {
        "cutefish-auth" => "/etc/pam.d/cutefish-auth",
        "lawn-auth" => "/etc/pam.d/lawn-auth",
        _ => return Err(io::ErrorKind::InvalidInput.into()),
    };
    protected_file(Path::new(policy), false)?;
    protected_file(path, true)
}
impl PamHelper for NativePasswordHelper {
    fn current_user(&self) -> String {
        current_real_login().unwrap_or_default()
    }
    fn password(&self, input: Secret) -> io::Result<Box<dyn PasswordAttempt>> {
        start_helper(&trusted_helper()?, input)
    }
}
/// NSS public account-name lookup only. Never opens shadow or reads pw_passwd.
#[allow(unsafe_code)]
pub(super) fn current_real_login() -> Option<String> {
    let uid = rustix::process::getuid().as_raw();
    let mut buffer = vec![0u8; 1024];
    loop {
        let mut entry = std::mem::MaybeUninit::<libc::passwd>::uninit();
        let mut result = std::ptr::null_mut();
        // SAFETY: libc initializes entry and result on success. buffer is
        // writable and stable throughout each call. No references to it escape.
        let ret = unsafe {
            libc::getpwuid_r(
                uid,
                entry.as_mut_ptr(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                &mut result,
            )
        };
        if ret == libc::ERANGE && buffer.len() < 1024 * 1024 {
            wipe(&mut buffer);
            buffer.resize(buffer.len() * 2, 0);
            continue;
        }
        let login = if ret == 0 && !result.is_null() {
            // SAFETY: POSIX getpwuid_r returns result pointing to entry; its
            // non-null pw_name is a NUL-terminated string valid in buffer.
            unsafe {
                let p = (*result).pw_name;
                (!p.is_null())
                    .then(|| CStr::from_ptr(p).to_str().ok().map(str::to_owned))
                    .flatten()
            }
        } else {
            None
        };
        wipe(&mut buffer);
        return login;
    }
}
struct ProcessAttempt {
    child: Option<Child>,
}
impl PasswordAttempt for ProcessAttempt {
    fn try_wait(&mut self) -> io::Result<Option<HelperExit>> {
        let child = self.child.as_mut().ok_or(io::ErrorKind::NotConnected)?;
        let Some(status) = child.try_wait()? else {
            return Ok(None);
        };
        self.child.take();
        Ok(Some(match (status.signal(), status.code()) {
            (None, Some(code)) => HelperExit::Exited(code),
            _ => HelperExit::Crashed,
        }))
    }
    fn stop_and_reap(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            loop {
                match child.wait() {
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    _ => break,
                }
            }
        }
    }
}
impl Drop for ProcessAttempt {
    fn drop(&mut self) {
        self.stop_and_reap();
    }
}
fn start_helper(path: &Path, input: Secret) -> io::Result<Box<dyn PasswordAttempt>> {
    // Fail before a process is launched even if a caller reaches the adapter
    // directly rather than through PamBackend. No PATH lookup, username,
    // password, service selection or flags from untrusted input.
    if !path.is_absolute() || input.is_empty() || input.len() > 4096 || input.bytes().contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut child = Command::new(path)
        // No inherited loader overrides, fake PAM configuration, or user
        // command path can change the trusted verifier.
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let pipe = child.stdin.take();
    // The guard kills/reaps on any early pipe failure, before returning.
    let guard = ProcessAttempt { child: Some(child) };
    let pipe = pipe.ok_or(io::ErrorKind::BrokenPipe)?;
    let mut data = input.bytes();
    while !data.is_empty() {
        match write_without_sigpipe(&pipe, data) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => data = &data[n..],
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    drop(pipe);
    drop(input);
    Ok(Box::new(guard))
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        io::Write,
        os::unix::fs::{DirBuilderExt, OpenOptionsExt},
        path::PathBuf,
        sync::atomic::{AtomicU32, Ordering},
        time::{Duration, Instant},
    };
    struct Dir(PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn fixture(body: &str) -> (Dir, PathBuf) {
        static SEQ: AtomicU32 = AtomicU32::new(0);
        let d = Dir(std::env::temp_dir().join(format!(
            "lawn-auth-child-fixture-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        )));
        fs::DirBuilder::new().mode(0o700).create(&d.0).unwrap();
        let path = d.0.join("synthetic-child");
        let mut f = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o700)
            .open(&path)
            .unwrap();
        f.write_all(body.as_bytes()).unwrap();
        drop(f);
        (d, path)
    }
    fn wait(c: &mut dyn PasswordAttempt) -> HelperExit {
        let end = Instant::now() + Duration::from_secs(3);
        loop {
            if let Some(exit) = c.try_wait().unwrap() {
                return exit;
            }
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    #[test]
    fn inherited_private_stdin_only_no_args_no_real_pam_or_user_lookup() {
        let (_d, file) = fixture(
            "#!/bin/sh\n[ \"$#\" -eq 0 ] || exit 7\nIFS= read -r test_value || :\n[ \"$test_value\" = 'synthetic-only' ] || exit 1\nexit 0\n",
        );
        for (input, expected) in [("synthetic-only", 0), ("fixture-other", 1)] {
            let mut child = start_helper(&file, Secret::take(input.into())).unwrap();
            assert!(matches!(wait(&mut *child),HelperExit::Exited(n) if n==expected));
        }
        assert!(start_helper(&file, Secret::default()).is_err());
        assert!(
            start_helper(
                Path::new("non-absolute"),
                Secret::take("synthetic-only".into())
            )
            .is_err()
        );
    }
    #[test]
    fn fixture_crash_is_not_a_verdict_and_cancel_reaps_child() {
        let (_d, file) = fixture("#!/bin/sh\nIFS= read -r ignored || :\nkill -TERM $$\n");
        let mut child = start_helper(&file, Secret::take("synthetic-only".into())).unwrap();
        assert!(matches!(wait(&mut *child), HelperExit::Crashed));
        let (_d, file) = fixture("#!/bin/sh\nexec /bin/sleep 10\n");
        let mut child = start_helper(&file, Secret::take("synthetic-only".into())).unwrap();
        child.stop_and_reap();
        assert!(child.try_wait().is_err());
    }
}
