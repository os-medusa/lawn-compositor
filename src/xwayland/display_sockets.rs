// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by the BSD license in LICENSE.
//! XwaylandServer::openSockets/closeListenWatches/closeSockets/arm.
//! Only the desktop owner calls open. Tests inject anonymous fd pairs and a
//! private inode hierarchy; they never probe or modify the host's X displays.
use lawn_toolkit::base::{event_loop::EventLoop, strings::to_number};
use rustix::{
    fd::OwnedFd,
    net::{self, AddressFamily, SocketAddrUnix, SocketFlags, SocketType},
};
use std::{
    cell::RefCell,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::AsFd,
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt},
        },
    },
    path::{Path, PathBuf},
    rc::Rc,
};
pub struct DisplaySockets {
    ev: Rc<EventLoop>,
    watches: RefCell<Vec<u64>>,
    fds: Vec<OwnedFd>,
    display: String,
    lock: PathBuf,
    socket: PathBuf,
}
fn listen_on(path: &Path, abstract_name: bool) -> io::Result<OwnedFd> {
    let name = path.as_os_str().as_bytes();
    // Linux sockaddr_un.sun_path has 108 bytes. Source always leaves one
    // for the pathname terminator or leading abstract zero.
    if name.len() >= 108 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let address = if abstract_name {
        SocketAddrUnix::new_abstract_name(name)?
    } else {
        SocketAddrUnix::new(path)?
    };
    let fd = net::socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC,
        None,
    )?;
    net::bind(&fd, &address)?;
    net::listen(&fd, 1)?;
    Ok(fd)
}
fn lock_owner(lock: &Path) -> Option<i64> {
    let mut bytes = vec![];
    File::open(lock)
        .ok()?
        .take(31)
        .read_to_end(&mut bytes)
        .ok()?;
    let n = bytes
        .iter()
        .position(|c| matches!(c, 0 | b'\n'))
        .unwrap_or(bytes.len());
    to_number(std::str::from_utf8(&bytes[..n]).ok()?, 10)
}
#[allow(unsafe_code)]
fn stale(owner: i64) -> bool {
    // Signal zero never delivers a signal; preserve the original Unix pid_t
    // conversion and only accept ESRCH, never EPERM, as proof of staleness.
    unsafe {
        libc::kill(owner as libc::pid_t, 0) < 0
            && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
    }
}
impl DisplaySockets {
    pub fn open(ev: Rc<EventLoop>) -> io::Result<Rc<Self>> {
        Self::open_with(ev, Path::new("/tmp"), listen_on, stale)
    }
    pub(super) fn open_with(
        ev: Rc<EventLoop>,
        parent: &Path,
        mut bind: impl FnMut(&Path, bool) -> io::Result<OwnedFd>,
        probe: impl Fn(i64) -> bool,
    ) -> io::Result<Rc<Self>> {
        let directory = parent.join(".X11-unix");
        let stat = fs::symlink_metadata(&directory)?;
        if !stat.is_dir()
            || (stat.uid() != 0 && stat.uid() != rustix::process::getuid().as_raw())
            || stat.mode() & 0o1000 == 0
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "cannot open X11 display sockets",
            ));
        }
        for display in 0..100 {
            let lock = parent.join(format!(".X{display}-lock"));
            let mut fd = None;
            for _ in 0..2 {
                match OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o444)
                    .open(&lock)
                {
                    Ok(file) => {
                        fd = Some(file);
                        break;
                    }
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                        if !lock_owner(&lock).is_some_and(|p| p > 0 && probe(p)) {
                            break;
                        }
                        let _ = fs::remove_file(&lock);
                    }
                    Err(_) => break,
                }
            }
            let Some(mut file) = fd else { continue };
            let pid = format!("{:>10}\n", std::process::id());
            let written = file.write(pid.as_bytes()).is_ok_and(|n| n == 11);
            drop(file);
            let path = directory.join(format!("X{display}"));
            let _ = fs::remove_file(&path);
            if written && let Ok(filesystem) = bind(&path, false) {
                if let Ok(anonymous) = bind(&path, true) {
                    return Ok(Rc::new(Self {
                        ev,
                        watches: Default::default(),
                        fds: vec![filesystem, anonymous],
                        display: format!(":{display}"),
                        lock,
                        socket: path,
                    }));
                }
                drop(filesystem);
                let _ = fs::remove_file(&path);
            }
            let _ = fs::remove_file(lock);
        }
        Err(io::Error::new(
            io::ErrorKind::AddrNotAvailable,
            "cannot open X11 display sockets",
        ))
    }
    pub fn display(&self) -> &str {
        &self.display
    }
    pub fn sockets(&self) -> &[OwnedFd] {
        &self.fds
    }
    pub fn close_listen_watches(&self) {
        for w in std::mem::take(&mut *self.watches.borrow_mut()) {
            self.ev.unwatch(w);
        }
    }
    /// Do not accept: Xwayland consumes the pending connection from these
    /// same fd numbers after exec and may keep accepting until it goes idle.
    pub fn arm(self: &Rc<Self>, launch: impl Fn() + 'static) -> io::Result<()> {
        if !self.watches.borrow().is_empty() {
            return Ok(());
        }
        let launch = Rc::new(launch);
        for fd in &self.fds {
            let w = Rc::downgrade(self);
            let call = launch.clone();
            match self
                .ev
                .watch(fd.as_fd(), libc::EPOLLIN as u32, move |_, _| {
                    if let Some(s) = w.upgrade()
                        && !s.watches.borrow().is_empty()
                    {
                        s.close_listen_watches();
                        call();
                    }
                }) {
                Ok(w) => self.watches.borrow_mut().push(w),
                Err(e) => {
                    self.close_listen_watches();
                    return Err(e);
                }
            }
        }
        Ok(())
    }
}
impl Drop for DisplaySockets {
    fn drop(&mut self) {
        self.close_listen_watches();
        self.fds.clear();
        let _ = fs::remove_file(&self.socket);
        let _ = fs::remove_file(&self.lock);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::Cell,
        os::unix::{
            fs::{PermissionsExt, symlink},
            net::UnixStream,
        },
        time::{Duration, Instant},
    };
    struct Folder(PathBuf);
    impl Folder {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!(
                "lawn-xdisplay-policy-{}",
                lawn_toolkit::base::uuid::Uuid::generate()
            ));
            fs::create_dir(&p).unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o700)).unwrap();
            Self(p)
        }
        fn dir(&self) -> PathBuf {
            self.0.join(".X11-unix")
        }
        fn setup(&self) {
            fs::create_dir(self.dir()).unwrap();
            fs::set_permissions(self.dir(), fs::Permissions::from_mode(0o1700)).unwrap();
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    #[test]
    fn source_private_lock_selection_cleanup_and_nonconsuming_arm() {
        let f = Folder::new();
        f.setup();
        fs::write(f.0.join(".X0-lock"), b"      1001\n").unwrap();
        fs::write(f.0.join(".X1-lock"), b"      1002\nignored").unwrap();
        fs::write(f.0.join(".X2-lock"), b"invalid\n").unwrap();
        let ev = EventLoop::new().unwrap();
        let mut peers = vec![];
        let probes = RefCell::new(vec![]);
        let sockets = DisplaySockets::open_with(
            ev.clone(),
            &f.0,
            |path, abstract_name| {
                if abstract_name && path == f.dir().join("X1") {
                    return Err(io::ErrorKind::AddrInUse.into());
                }
                if !abstract_name {
                    fs::write(path, b"synthetic pathname inode")?;
                }
                let (a, b) = UnixStream::pair()?;
                if path == f.dir().join("X3") {
                    peers.push(b);
                }
                Ok(a.into())
            },
            |p| {
                probes.borrow_mut().push(p);
                p == 1002
            },
        )
        .unwrap();
        assert_eq!(&*probes.borrow(), &[1001, 1002]);
        assert_eq!(sockets.display(), ":3");
        assert_eq!(sockets.sockets().len(), 2);
        assert_eq!(
            fs::read(f.0.join(".X3-lock")).unwrap(),
            format!("{:>10}\n", std::process::id()).as_bytes()
        );
        assert!(!f.0.join(".X1-lock").exists() && !f.dir().join("X1").exists());
        let calls = Rc::new(Cell::new(0));
        let mark = calls.clone();
        sockets.arm(move || mark.set(mark.get() + 1)).unwrap();
        sockets
            .arm(|| panic!("arming twice must not replace first callback"))
            .unwrap();
        peers[0].write_all(b"1").unwrap();
        peers[1].write_all(b"2").unwrap();
        let end = Instant::now() + Duration::from_secs(2);
        while calls.get() == 0 {
            ev.dispatch().unwrap();
            assert!(Instant::now() < end);
        }
        ev.dispatch().unwrap();
        assert_eq!(calls.get(), 1);
        for (fd, b) in sockets.sockets().iter().zip([b'1', b'2']) {
            let mut byte = [0];
            assert_eq!(rustix::io::read(fd, &mut byte[..]).unwrap(), 1);
            assert_eq!(byte[0], b);
        }
        let mark = calls.clone();
        sockets.arm(move || mark.set(mark.get() + 1)).unwrap();
        peers[1].write_all(b"3").unwrap();
        while calls.get() == 1 {
            ev.dispatch().unwrap();
            assert!(Instant::now() < end);
        }
        assert_eq!(calls.get(), 2);
        drop(sockets);
        assert!(!f.0.join(".X3-lock").exists() && !f.dir().join("X3").exists());
        assert!(f.0.join(".X0-lock").exists() && f.0.join(".X2-lock").exists());
    }
    #[test]
    fn unsafe_directory_or_all_occupied_never_attempts_bind() {
        let f = Folder::new();
        let ev = EventLoop::new().unwrap();
        let run = || {
            DisplaySockets::open_with(
                ev.clone(),
                &f.0,
                |_, _| panic!("must not invoke bind"),
                |_| false,
            )
        };
        assert!(run().is_err());
        fs::create_dir(f.dir()).unwrap();
        assert!(run().is_err());
        fs::remove_dir(f.dir()).unwrap();
        let target = f.0.join("elsewhere");
        fs::create_dir(&target).unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o1700)).unwrap();
        symlink(&target, f.dir()).unwrap();
        assert!(run().is_err());
        fs::remove_file(f.dir()).unwrap();
        f.setup();
        for n in 0..100 {
            fs::write(f.0.join(format!(".X{n}-lock")), b"0\n").unwrap();
        }
        assert_eq!(run().err().unwrap().kind(), io::ErrorKind::AddrNotAvailable);
    }
}
