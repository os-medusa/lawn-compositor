// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Port of XwaylandServer::launch's channel/argument setup and writeReadiness.
// Does not fork a child or open global X11 listen sockets.
use lawn_toolkit::base::json::Value;
use std::{
    ffi::{CString, OsString},
    fs::{self, File},
    io::{self, Write},
    os::{
        fd::{AsFd, AsRawFd, FromRawFd, IntoRawFd, OwnedFd},
        unix::{
            ffi::{OsStrExt, OsStringExt},
            net::UnixStream,
        },
    },
    path::{Path, PathBuf},
};

pub struct LaunchChannels {
    pub wayland: UnixStream,
    pub wayland_child: UnixStream,
    pub wm: UnixStream,
    pub wm_child: UnixStream,
    pub display_read: OwnedFd,
    pub display_write: OwnedFd,
}
impl LaunchChannels {
    pub fn new() -> io::Result<Self> {
        let (wayland, wayland_child) = UnixStream::pair()?;
        let (wm, wm_child) = UnixStream::pair()?;
        let (display_read, display_write) =
            rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC)?;
        rustix::fs::fcntl_setfl(&display_read, rustix::fs::OFlags::NONBLOCK)?;
        Ok(Self {
            wayland,
            wayland_child,
            wm,
            wm_child,
            display_read,
            display_write,
        })
    }
    pub fn arguments(
        &self,
        authority: &Path,
        display: &str,
        listen: &[impl AsFd],
        software: bool,
    ) -> Vec<OsString> {
        let mut args = vec![
            "-rootless".into(),
            "-terminate".into(),
            "-nolisten".into(),
            "tcp".into(),
            "-auth".into(),
            authority.into(),
            "-displayfd".into(),
            self.display_write.as_raw_fd().to_string().into(),
            "-wm".into(),
            self.wm_child.as_raw_fd().to_string().into(),
        ];
        if !display.is_empty() {
            args.push(display.into());
        }
        for socket in listen {
            args.push("-listenfd".into());
            args.push(socket.as_fd().as_raw_fd().to_string().into());
        }
        if software {
            args.push("-shm".into());
        }
        args
    }
    pub fn environment(&self) -> Vec<(OsString, OsString)> {
        let mut environment = crate::core::process_environment::child_environment();
        environment.retain(|(k, _)| k != "WAYLAND_SOCKET");
        environment.push((
            "WAYLAND_SOCKET".into(),
            self.wayland_child.as_raw_fd().to_string().into(),
        ));
        environment
    }
}

#[allow(unsafe_code)]
fn temporary(target: &Path) -> io::Result<(File, PathBuf)> {
    let mut path = target.as_os_str().to_os_string();
    path.push(".XXXXXX");
    let mut bytes = CString::new(path.as_bytes())?.into_bytes_with_nul();
    // SAFETY: mkostemp writes a fresh suffix into the terminal six X's of a
    // uniquely borrowed NUL-terminated buffer. A successful call owns the fd.
    let fd = unsafe { libc::mkostemp(bytes.as_mut_ptr().cast(), libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    bytes.pop();
    Ok((
        unsafe { File::from_raw_fd(fd) },
        OsString::from_vec(bytes).into(),
    ))
}
pub fn write_readiness(target: &Path, display: &str, authority: &str) -> Result<(), &'static str> {
    if target.as_os_str().is_empty() {
        return Ok(());
    }
    let (mut file, tmp) = temporary(target).map_err(|_| "cannot create readiness file")?;
    if rustix::fs::fchmod(&file, rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR).is_err() {
        drop(file);
        let _ = fs::remove_file(tmp);
        return Err("cannot create readiness file");
    }
    let json = Value::object(vec![
        ("DISPLAY".into(), Value::String(display.into())),
        ("XAUTHORITY".into(), Value::String(authority.into())),
    ])
    .serialize(true);
    let written = file.write_all(json.as_bytes()).is_ok() && file.sync_all().is_ok();
    // SAFETY: sole ownership of this Linux fd was transferred; never retry close.
    #[allow(unsafe_code)]
    let closed = unsafe { libc::close(file.into_raw_fd()) == 0 };
    if !closed || !written || fs::rename(&tmp, target).is_err() {
        let _ = fs::remove_file(tmp);
        return Err("cannot publish readiness file");
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn atomically_replaces_readiness_and_cleans_failed_publish() {
        use std::os::unix::fs::PermissionsExt;
        let parent = std::env::temp_dir().join(format!(
            "lawn-xready-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&parent).unwrap();
        let target = parent.join("environment");
        fs::write(&target, b"old").unwrap();
        write_readiness(&target, ":001", "/tmp/fish/\"authority").unwrap();
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let data = fs::read_to_string(&target).unwrap();
        assert_eq!(
            data,
            r#"{"DISPLAY":":001","XAUTHORITY":"/tmp/fish/\"authority"}"#
        );
        assert_eq!(
            write_readiness(&parent.join("missing/file"), "", ""),
            Err("cannot create readiness file")
        );
        let cannot_rename = parent.join("directory");
        fs::create_dir(&cannot_rename).unwrap();
        assert_eq!(
            write_readiness(&cannot_rename, "", ""),
            Err("cannot publish readiness file")
        );
        assert_eq!(fs::read_dir(&parent).unwrap().count(), 2);
        fs::remove_dir_all(parent).unwrap();
    }
    #[test]
    fn actual_channels_arguments_and_environment_match_launch() {
        let ch = LaunchChannels::new().unwrap();
        let (l, _) = UnixStream::pair().unwrap();
        let args = ch.arguments(Path::new("/private/Xauthority"), ":34", &[&l], true);
        assert_eq!(
            args,
            vec![
                OsString::from("-rootless"),
                "-terminate".into(),
                "-nolisten".into(),
                "tcp".into(),
                "-auth".into(),
                "/private/Xauthority".into(),
                "-displayfd".into(),
                ch.display_write.as_raw_fd().to_string().into(),
                "-wm".into(),
                ch.wm_child.as_raw_fd().to_string().into(),
                ":34".into(),
                "-listenfd".into(),
                l.as_raw_fd().to_string().into(),
                "-shm".into()
            ]
        );
        for (a, b) in [(&ch.wayland, &ch.wayland_child), (&ch.wm, &ch.wm_child)] {
            assert!(
                rustix::io::fcntl_getfd(a)
                    .unwrap()
                    .contains(rustix::io::FdFlags::CLOEXEC)
            );
            rustix::io::write(a, b"x").unwrap();
            let mut byte = [0u8];
            assert_eq!(rustix::io::read(b, &mut byte).unwrap(), 1);
            assert_eq!(&byte, b"x");
        }
        assert!(
            rustix::fs::fcntl_getfl(&ch.display_read)
                .unwrap()
                .contains(rustix::fs::OFlags::NONBLOCK)
        );
        let vars = ch
            .environment()
            .into_iter()
            .filter(|(k, _)| k == "WAYLAND_SOCKET")
            .collect::<Vec<_>>();
        assert_eq!(vars.len(), 1);
        assert_eq!(
            vars[0].1,
            OsString::from(ch.wayland_child.as_raw_fd().to_string())
        );
    }
}
