// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Source DrmBackend::open/closeDevice, with the actual libseat file loan
//! retained by the native DRM/GBM owners instead of a borrowed integer fd.
use super::{
    amdgpu_boost::AmdgpuBoost,
    drm_device_api::{DrmCursorDevice, DrmFramebufferDevice, NativeDrmDevice},
    drm_framebuffer::DrmFramebufferImporter,
    drm_output_discovery::{
        DrmDiscoveryResult, PreviousOutput, discover_outputs, read_drm_snapshot,
    },
    drm_selection::{DrmDeviceCandidate, order_display_devices},
    page_flip_events::{CrtcReporting, DrmPageFlipSource},
};
use crate::backend::session::session::{DeviceId, Session};
use lawn_toolkit::base::event_loop::EventLoop;
use smithay::reexports::{
    drm::{self, ClientCapability, Device as _, DriverCapability, control::Device as _},
    gbm,
};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    io,
    os::fd::{AsFd, BorrowedFd, OwnedFd},
    path::{Path, PathBuf},
    rc::Rc,
};

struct SeatFile {
    session: Rc<dyn Session>,
    id: DeviceId,
    fd: Option<OwnedFd>,
}
impl Drop for SeatFile {
    fn drop(&mut self) {
        if let Some(fd) = self.fd.take() {
            self.session.close_device_owned(self.id, fd);
        }
    }
}

/// Retain the exact source libseat loan through every DRM/GBM owner.
/// All clones share the single descriptor; the native token is returned
/// exactly once, after the last page-flip/import/GBM object drops.
#[derive(Clone)]
pub struct SessionDrmFd(Rc<SeatFile>);
impl SessionDrmFd {
    pub fn open(session: Rc<dyn Session>, path: &Path) -> io::Result<Self> {
        let (id, fd) = session
            .open_device_owned(path)
            .map_err(io::Error::from_raw_os_error)?;
        Ok(Self(Rc::new(SeatFile {
            session,
            id,
            fd: Some(fd),
        })))
    }
    pub fn session_active(&self) -> bool {
        self.0.session.is_active()
    }
}
impl AsFd for SessionDrmFd {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.fd.as_ref().expect("live seat file").as_fd()
    }
}
impl drm::Device for SessionDrmFd {}
impl drm::control::Device for SessionDrmFd {}

fn enable_atomic(fd: &SessionDrmFd) -> io::Result<()> {
    fd.set_client_capability(ClientCapability::UniversalPlanes, true)?;
    fd.set_client_capability(ClientCapability::Atomic, true)
}
fn driver_name(fd: &SessionDrmFd) -> String {
    fd.get_driver()
        .map(|driver| driver.name().to_string_lossy().into_owned())
        .unwrap_or_default()
}
/// Source environment flag allows managed-color probing, never enables HDR.
pub fn managed_color_allowed(value: Option<&OsStr>) -> bool {
    value.is_none_or(|value| value == OsStr::new("1"))
}
fn boot_vga(sysfs: &Path, path: &Path) -> bool {
    path.file_name().is_some_and(|name| {
        std::fs::read_to_string(sysfs.join(name).join("device/boot_vga"))
            .is_ok_and(|value| value.trim() == "1")
    })
}
struct OpenCandidate {
    fd: SessionDrmFd,
    path: PathBuf,
    drives_displays: bool,
}
struct DeviceProbe {
    drives_displays: bool,
    driver: String,
    boot_vga: bool,
}
fn select_device(
    session: Rc<dyn Session>,
    paths: Vec<PathBuf>,
    mut probe: impl FnMut(&SessionDrmFd, &Path) -> Option<DeviceProbe>,
) -> io::Result<OpenCandidate> {
    let mut opened = BTreeMap::new();
    let mut displays = Vec::new();
    let mut others = Vec::new();
    for path in paths {
        let Ok(fd) = SessionDrmFd::open(session.clone(), &path) else {
            continue;
        };
        let Some(info) = probe(&fd, &path) else {
            continue;
        };
        let key = path.to_string_lossy().into_owned();
        let preference = DrmDeviceCandidate {
            path: key.clone(),
            driver: info.driver.clone(),
            boot_vga: info.boot_vga,
        };
        if info.drives_displays {
            displays.push(preference);
        } else {
            others.push(preference);
        }
        opened.insert(
            key,
            OpenCandidate {
                fd,
                path,
                drives_displays: info.drives_displays,
            },
        );
    }
    let preferred = order_display_devices(if displays.is_empty() {
        &others
    } else {
        &displays
    });
    let selected = preferred
        .first()
        .and_then(|path| opened.remove(path))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no usable atomic DRM device"))?;
    // Source closes all unselected native seat devices before using winner.
    drop(opened);
    Ok(selected)
}

/// Actual device members shared by every output of one source DRM backend.
/// Destroy page-flip/GBM/import owners before returning the seat descriptor.
pub struct NativeBackendDevice {
    boost: Option<Rc<AmdgpuBoost>>,
    pub page_flips: Rc<DrmPageFlipSource>,
    pub importer: DrmFramebufferImporter,
    pub cursor_device: Rc<dyn DrmCursorDevice>,
    pub gbm: Option<Rc<gbm::Device<SessionDrmFd>>>,
    pub path: PathBuf,
    pub driver: String,
    pub drives_displays: bool,
    pub monotonic_presentation_clock: bool,
    fd: SessionDrmFd,
}
impl NativeBackendDevice {
    /// Empty path is source automatic discovery. A foreign scanout device
    /// passes renderer_device=false: it owns KMS and a page-flip reader, never
    /// a second renderer GBM device or AMDGPU worker.
    pub fn open(
        session: Rc<dyn Session>,
        requested: Option<&Path>,
        renderer_device: bool,
        event_loop: Rc<EventLoop>,
    ) -> io::Result<Self> {
        let paths = if let Some(path) = requested.filter(|p| !p.as_os_str().is_empty()) {
            vec![path.to_owned()]
        } else {
            primary_node_paths()?
        };
        let selected = select_device(session, paths, |fd, path| {
            enable_atomic(fd).ok()?;
            Some(DeviceProbe {
                drives_displays: fd
                    .resource_handles()
                    .is_ok_and(|resources| !resources.crtcs().is_empty()),
                driver: driver_name(fd),
                boot_vga: boot_vga(Path::new("/sys/class/drm"), path),
            })
        })?;
        let fd = selected.fd;
        let monotonic_presentation_clock = fd
            .get_driver_capability(DriverCapability::MonotonicTimestamp)
            .ok()
            == Some(1);
        // Preserve source's final capability recheck on the selected file.
        enable_atomic(&fd)?;
        let driver = driver_name(&fd);
        let gbm = if renderer_device {
            Some(Rc::new(gbm::Device::new(fd.clone())?))
        } else {
            None
        };
        let (framebuffer, cursor_device): (Rc<dyn DrmFramebufferDevice>, Rc<dyn DrmCursorDevice>) =
            if let Some(gbm) = &gbm {
                let device = Rc::new(NativeDrmDevice::new_shared_gbm((**gbm).clone()));
                (device.clone(), device)
            } else {
                let device = Rc::new(NativeDrmDevice::new_unshared(fd.clone()));
                (device.clone(), device)
            };
        let crtc_reporting = CrtcReporting::from_capability(
            fd.get_driver_capability(DriverCapability::CRTCInVBlankEvent),
        );
        let page_flips = Rc::new(DrmPageFlipSource::with_crtc_reporting(
            event_loop.clone(),
            Rc::new(fd.clone()),
            crtc_reporting,
        )?);
        let boost = if renderer_device && driver == "amdgpu" {
            AmdgpuBoost::create(&event_loop, fd.as_fd())
        } else {
            None
        };
        Ok(Self {
            boost,
            page_flips,
            importer: DrmFramebufferImporter::new(framebuffer),
            cursor_device,
            gbm,
            path: selected.path,
            driver,
            drives_displays: selected.drives_displays,
            monotonic_presentation_clock,
            fd,
        })
    }
    pub(crate) fn boost_handle(&self) -> Option<&Rc<AmdgpuBoost>> {
        self.boost.as_ref()
    }
    pub fn boost(&self) -> Option<&AmdgpuBoost> {
        self.boost.as_deref()
    }
    pub fn fd(&self) -> &SessionDrmFd {
        &self.fd
    }
    /// Source HDCP/Content Protection hotplug filtering. Query the
    /// existing libseat loan only; opening a fresh primary fd could
    /// accidentally become DRM master during a VT switch.
    pub fn is_content_protection_property(&self, id: u32) -> bool {
        let Some(handle) = drm::control::from_u32::<drm::control::property::Handle>(id) else {
            return false;
        };
        self.fd
            .get_property(handle)
            .is_ok_and(|property| property.name().to_bytes() == b"Content Protection")
    }
    pub fn query_outputs(
        &self,
        previous: &[PreviousOutput],
        format: u32,
        alternative: i32,
        allow_hdr: bool,
    ) -> io::Result<DrmDiscoveryResult> {
        // Retirement belongs to the native DRM file, not the card path.
        // In particular route-alternative retries cannot probe a stopped
        // reader's device while a failed reprobe still owns its storage.
        if self.page_flips.is_removed() {
            return Err(io::Error::from(io::ErrorKind::NotConnected));
        }
        let snapshot = read_drm_snapshot(&self.fd)?;
        Ok(discover_outputs(
            &snapshot,
            previous,
            format,
            alternative,
            allow_hdr
                && self.gbm.is_some()
                && managed_color_allowed(std::env::var_os("CUTEFISH_EXPERIMENTAL_HDR").as_deref()),
        ))
    }
}

/// Original libdrm enumeration, limited to the same first sixteen devices.
/// drm-rs implements the native ioctl API but does not expose drmGetDevices2.
pub fn primary_node_paths() -> io::Result<Vec<PathBuf>> {
    native::primary_node_paths()
}
#[allow(unsafe_code)]
mod native {
    use std::{
        ffi::{CStr, c_char, c_int, c_uint},
        io,
        os::unix::ffi::OsStrExt,
        path::PathBuf,
        ptr,
    };
    /// Public xf86drm.h drmDevice prefix; the remaining bus/device unions
    /// are not read. libdrm allocates/frees the entire object.
    #[repr(C)]
    struct Device {
        nodes: *mut *mut c_char,
        available_nodes: c_int,
    }
    type GetDevices = unsafe extern "C" fn(c_uint, *mut *mut Device, c_int) -> c_int;
    type FreeDevices = unsafe extern "C" fn(*mut *mut Device, c_int);
    pub(super) fn primary_node_paths() -> io::Result<Vec<PathBuf>> {
        // SAFETY: exact published libdrm ABI; initialized null pointers and
        // an array of 16 writable device slots borrowed for the call.
        let library =
            unsafe { libloading::Library::new("libdrm.so.2") }.map_err(io::Error::other)?;
        let get =
            unsafe { library.get::<GetDevices>(b"drmGetDevices2\0") }.map_err(io::Error::other)?;
        let free =
            unsafe { library.get::<FreeDevices>(b"drmFreeDevices\0") }.map_err(io::Error::other)?;
        let mut devices = [ptr::null_mut(); 16];
        let count = unsafe { get(0, devices.as_mut_ptr(), devices.len() as c_int) };
        if count < 0 {
            return Err(io::Error::from_raw_os_error(-count));
        }
        let count = count.min(devices.len() as c_int);
        let mut result = Vec::new();
        for &device in &devices[..count as usize] {
            // SAFETY: libdrm returned owned device pointers and, when the
            // primary bit is set, index zero is its NUL-terminated path.
            let Some(device) = (unsafe { device.as_ref() }) else {
                continue;
            };
            if device.available_nodes & 1 == 0 || device.nodes.is_null() {
                continue;
            }
            let node = unsafe { *device.nodes };
            if !node.is_null() {
                let path = unsafe { CStr::from_ptr(node) }.to_bytes();
                result.push(PathBuf::from(std::ffi::OsStr::from_bytes(path)));
            }
        }
        unsafe { free(devices.as_mut_ptr(), count) };
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lawn_toolkit::base::{event_loop::EventLoop, signal::Signal};
    use std::{
        cell::{Cell, RefCell},
        os::{
            fd::{AsRawFd, RawFd},
            unix::net::UnixStream,
        },
    };
    #[derive(Default)]
    struct FakeSession {
        next: Cell<u64>,
        opened: RefCell<BTreeMap<DeviceId, (PathBuf, RawFd)>>,
        closed: RefCell<Vec<PathBuf>>,
        peers: RefCell<Vec<UnixStream>>,
        changes: Signal<bool>,
    }
    impl Session for FakeSession {
        fn seat_name(&self) -> String {
            "seat0".into()
        }
        fn is_active(&self) -> bool {
            true
        }
        fn open_device(&self, _: &Path) -> Option<crate::backend::session::session::OpenedDevice> {
            panic!("DRM must use the owned seat descriptor")
        }
        fn close_device(&self, _: DeviceId) {
            panic!("DRM must return the owned seat descriptor")
        }
        fn open_device_owned(&self, path: &Path) -> Result<(DeviceId, OwnedFd), i32> {
            if path == Path::new("/dev/dri/denied") {
                return Err(libc::EACCES);
            }
            let (fd, peer) = UnixStream::pair().unwrap();
            let id = DeviceId(self.next.get());
            self.next.set(id.0 + 1);
            self.opened
                .borrow_mut()
                .insert(id, (path.to_owned(), fd.as_raw_fd()));
            self.peers.borrow_mut().push(peer);
            Ok((id, fd.into()))
        }
        fn close_device_owned(&self, id: DeviceId, fd: OwnedFd) {
            let (path, raw) = self
                .opened
                .borrow_mut()
                .remove(&id)
                .expect("native token returned exactly once");
            assert_eq!(fd.as_raw_fd(), raw);
            assert!(rustix::fs::fstat(&fd).is_ok());
            self.closed.borrow_mut().push(path);
        }
        fn with_device_fd(&self, _: DeviceId, _: &mut dyn FnMut(BorrowedFd<'_>)) -> bool {
            false
        }
        fn switch_session(&self, _: i32) {}
        fn active_changed(&self) -> &Signal<bool> {
            &self.changes
        }
    }
    fn paths(names: &[&str]) -> Vec<PathBuf> {
        names
            .iter()
            .map(|name| Path::new("/dev/dri").join(name))
            .collect()
    }
    fn probe(_: &SessionDrmFd, path: &Path) -> Option<DeviceProbe> {
        let name = path.file_name()?.to_str()?;
        let (drives_displays, driver, boot_vga) = match name {
            "card0" => (false, "i915", true),
            "card1" => (true, "amdgpu", true),
            "card2" => (true, "i915", false),
            "card3" => return None,
            "card4" => (false, "amdgpu", false),
            _ => return None,
        };
        Some(DeviceProbe {
            drives_displays,
            driver: driver.into(),
            boot_vga,
        })
    }

    #[test]
    fn source_device_selection_closes_rejected_and_unselected_loans_before_winner() {
        let session = Rc::new(FakeSession::default());
        let selected = select_device(
            session.clone(),
            paths(&["card0", "card1", "card2", "card3", "denied"]),
            probe,
        )
        .unwrap();
        assert_eq!(selected.path, Path::new("/dev/dri/card1"));
        assert!(selected.drives_displays);
        assert_eq!(
            *session.closed.borrow(),
            paths(&["card3", "card0", "card2"])
        );
        assert_eq!(session.opened.borrow().len(), 1);
        let fd = selected.fd.clone();
        let actual = fd.as_fd().as_raw_fd();
        drop(selected);
        assert_eq!(fd.as_fd().as_raw_fd(), actual);
        assert_eq!(session.opened.borrow().len(), 1);

        // Same live file owner for the real native DRM importer and epoll
        // event-source, without duplicating or opening another master file.
        let device = Rc::new(NativeDrmDevice::new_unshared(fd.clone()));
        let importer = DrmFramebufferImporter::new(device);
        let event_loop = EventLoop::new().unwrap();
        let source = DrmPageFlipSource::new(event_loop.clone(), Rc::new(fd.clone())).unwrap();
        drop(fd);
        drop(importer);
        assert_eq!(session.opened.borrow().len(), 1);
        drop(source);
        assert!(session.opened.borrow().is_empty());
        assert_eq!(
            *session.closed.borrow(),
            paths(&["card3", "card0", "card2", "card1"])
        );
    }

    #[test]
    fn source_device_selection_falls_back_to_non_display_devices_and_refuses_all_failed() {
        let session = Rc::new(FakeSession::default());
        let selected = select_device(session.clone(), paths(&["card4", "card0"]), probe).unwrap();
        assert_eq!(selected.path, Path::new("/dev/dri/card0"));
        assert!(!selected.drives_displays);
        assert_eq!(*session.closed.borrow(), paths(&["card4"]));
        drop(selected);
        assert_eq!(*session.closed.borrow(), paths(&["card4", "card0"]));
        assert!(select_device(session.clone(), paths(&["card3", "denied"]), probe).is_err());
        assert!(session.opened.borrow().is_empty());
    }

    #[test]
    fn source_native_open_rejected_ioctl_returns_the_exact_seat_loan() {
        let session = Rc::new(FakeSession::default());
        let event_loop = EventLoop::new().unwrap();
        // Real drm-rs UniversalPlanes ioctl on a socket fails, so no GBM
        // or second open/event reader is attempted.
        let result = NativeBackendDevice::open(
            session.clone(),
            Some(Path::new("/dev/dri/card0")),
            false,
            event_loop,
        );
        assert!(result.is_err());
        assert!(session.opened.borrow().is_empty());
        assert_eq!(*session.closed.borrow(), paths(&["card0"]));
    }

    #[test]
    fn source_libdrm_primary_enumeration_and_managed_color_probe_flag() {
        // Exercise the actual system libdrm even when no DRM device exists.
        match primary_node_paths() {
            Ok(paths) => {
                assert!(paths.len() <= 16);
                assert!(paths.iter().all(|path| path.is_absolute()));
            }
            Err(error) => assert!(error.raw_os_error().is_some(), "{error}"),
        }
        assert!(managed_color_allowed(None));
        assert!(managed_color_allowed(Some(OsStr::new("1"))));
        for value in ["", "0", "true", " 1"] {
            assert!(!managed_color_allowed(Some(OsStr::new(value))));
        }
    }

    #[test]
    fn source_boot_vga_reads_the_exact_sysfs_device_file() {
        struct TempDir(PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let directory = TempDir(std::env::temp_dir().join(format!(
            "lawn-drm-boot-vga-{}",
            lawn_toolkit::base::uuid::Uuid::generate()
        )));
        let device = directory.0.join("card8/device");
        std::fs::create_dir_all(&device).unwrap();
        std::fs::write(device.join("boot_vga"), " 1\n").unwrap();
        assert!(boot_vga(&directory.0, Path::new("/dev/dri/card8")));
        std::fs::write(device.join("boot_vga"), "0\n").unwrap();
        assert!(!boot_vga(&directory.0, Path::new("/dev/dri/card8")));
        assert!(!boot_vga(&directory.0, Path::new("/dev/dri/card9")));
    }
}
