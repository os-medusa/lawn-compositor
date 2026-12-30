// SPDX-License-Identifier: BSD-3-Clause
//! Private launcher lifecycle endpoint. No Wayland objects or privileges are
//! transferred here: only the listening socket survives a worker generation.
use rustix::net::{self, AddressFamily, SocketAddrUnix, SocketFlags, SocketType, sockopt};
use std::{
    fs,
    io::{self, Read, Write},
    os::fd::AsRawFd,
    os::unix::{
        fs::MetadataExt,
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    time::Duration,
};

pub const SESSION_SOCKET: &str = "lawn-0";
pub const REPLACE_SOCKET: &str = "lawn-0.replace";
const ACCEPTED: u8 = b'R';
const BUSY: u8 = b'B';

pub fn validate_runtime_dir(path: &Path, uid: u32) -> io::Result<()> {
    if !path.is_absolute() {
        return Err(io::Error::other("XDG_RUNTIME_DIR must be absolute"));
    }
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o777 != 0o700 {
        return Err(io::Error::other(
            "XDG_RUNTIME_DIR must be a private 0700 directory owned by this user",
        ));
    }
    Ok(())
}

/// One connection to the dedicated endpoint is one replace request. There
/// is no command parser, user-supplied PID, arbitrary signal, or action data.
/// The acknowledgement means accepted, not that the next worker is ready.
pub struct ReplaceListener {
    socket: UnixListener,
    path: PathBuf,
}
impl ReplaceListener {
    pub fn bind(runtime: &Path) -> io::Result<Self> {
        validate_runtime_dir(runtime, rustix::process::getuid().as_raw())?;
        let path = runtime.join(REPLACE_SOCKET);
        // UnixListener::bind fails rather than deleting an existing endpoint.
        let socket = UnixListener::bind(&path)?;
        let owner = Self { socket, path };
        owner.socket.set_nonblocking(true)?;
        Ok(owner)
    }
    pub fn raw_fd(&self) -> i32 {
        self.socket.as_raw_fd()
    }
    pub fn accept(&self, available: bool) -> io::Result<bool> {
        let (mut stream, _) = match self.socket.accept() {
            Ok(connection) => connection,
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                return Ok(false);
            }
            Err(error) => return Err(error),
        };
        if !sockopt::socket_peercred(&stream)
            .is_ok_and(|peer| peer.uid == rustix::process::getuid())
            || stream.set_nonblocking(true).is_err()
        {
            return Ok(false);
        }
        // A client that has gone away has not successfully requested a restart.
        let acknowledged = stream
            .write_all(&[if available { ACCEPTED } else { BUSY }])
            .is_ok();
        Ok(available && acknowledged)
    }
}
impl Drop for ReplaceListener {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Connect only to the current user's supervised Lawn session. Fail promptly
/// on a missing endpoint, an overloaded listener or a still-starting worker.
pub fn request_replace(runtime: &Path) -> io::Result<()> {
    validate_runtime_dir(runtime, rustix::process::getuid().as_raw())?;
    let fd = net::socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
        None,
    )?;
    net::connect(&fd, &SocketAddrUnix::new(runtime.join(REPLACE_SOCKET))?)?;
    let mut stream = UnixStream::from(fd);
    if sockopt::socket_peercred(&stream)?.uid != rustix::process::getuid() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    let mut answer = [0];
    stream.read_exact(&mut answer)?;
    match answer[0] {
        ACCEPTED => Ok(()),
        BUSY => Err(io::ErrorKind::WouldBlock.into()),
        _ => Err(io::Error::other("invalid launcher acknowledgement")),
    }
}

/// Verify an inherited socket before it is registered with the Wayland
/// event loop. The caller owns the descriptor; this never binds or unlinks.
pub fn validate_listener(socket: &UnixListener, expected_path: &Path) -> io::Result<()> {
    if sockopt::socket_domain(socket)? != AddressFamily::UNIX
        || sockopt::socket_type(socket)? != SocketType::STREAM
        || !sockopt::socket_acceptconn(socket)?
        || socket.local_addr()?.as_pathname() != Some(expected_path)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid session listener",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn inherited_fd_must_be_listening_not_connected() {
        use std::os::fd::OwnedFd;
        let (stream, _peer) = UnixStream::pair().unwrap();
        let listener = UnixListener::from(OwnedFd::from(stream));
        assert_eq!(
            validate_listener(&listener, Path::new("/not-a-session"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
    }
}
