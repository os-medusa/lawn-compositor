//! The actual launcher readiness-pipe constructor, shared with the
//! cross-package startup argument contract test.
use std::{
    io,
    os::fd::{FromRawFd, OwnedFd},
};

#[allow(unsafe_code)]
pub fn ready_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [-1; 2];
    // SAFETY: two writable descriptor slots are supplied; on success the
    // process owns both returned descriptors.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}
