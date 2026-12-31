//! Original EGL native fence wait/release. The Linux fd lifetime stays in
//! the existing SyncFence type; EGL consumes only a successful duplicate.
//! Missing native-fence support uses the original bounded CPU wait.
#![allow(unsafe_code)]
use super::{
    egl_context::EglContext,
    sync_fence::{FenceStatus, SyncFence},
};
use std::{
    ffi::c_void,
    os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd},
    ptr::NonNull,
    rc::Rc,
};
const SYNC_NATIVE_FENCE_ANDROID: u32 = 0x3144;
const SYNC_NATIVE_FENCE_FD_ANDROID: i32 = 0x3145;
const EGL_NONE: i32 = 0x3038;
type Create = unsafe extern "system" fn(*mut c_void, u32, *const i32) -> *mut c_void;
type Destroy = unsafe extern "system" fn(*mut c_void, *mut c_void) -> u32;
type Dup = unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32;
type Wait = unsafe extern "system" fn(*mut c_void, *mut c_void, i32) -> i32;
#[derive(Clone, Copy)]
struct FenceFunctions {
    create: Create,
    destroy: Destroy,
    dup: Dup,
    wait: Wait,
}
impl FenceFunctions {
    fn load(context: &EglContext) -> Option<Self> {
        if !context.supports("EGL_KHR_fence_sync")
            || !context.supports("EGL_ANDROID_native_fence_sync")
        {
            return None;
        }
        // SAFETY: official KHR/ANDROID EGL signatures from native proc loader.
        Some(unsafe {
            Self {
                create: std::mem::transmute::<extern "system" fn(), Create>(
                    context.proc_address("eglCreateSyncKHR")?,
                ),
                destroy: std::mem::transmute::<extern "system" fn(), Destroy>(
                    context.proc_address("eglDestroySyncKHR")?,
                ),
                dup: std::mem::transmute::<extern "system" fn(), Dup>(
                    context.proc_address("eglDupNativeFenceFDANDROID")?,
                ),
                wait: std::mem::transmute::<extern "system" fn(), Wait>(
                    context.proc_address("eglWaitSyncKHR")?,
                ),
            }
        })
    }
}
struct ScopedEglSync {
    display: *mut c_void,
    sync: NonNull<c_void>,
    destroy: Destroy,
}
impl ScopedEglSync {
    fn new(display: *mut c_void, functions: FenceFunctions, attrs: &[i32]) -> Option<Self> {
        // SAFETY: live display, exact terminated EGL attribute list.
        let sync = NonNull::new(unsafe {
            (functions.create)(display, SYNC_NATIVE_FENCE_ANDROID, attrs.as_ptr())
        })?;
        Some(Self {
            display,
            sync,
            destroy: functions.destroy,
        })
    }
}
impl Drop for ScopedEglSync {
    fn drop(&mut self) {
        // SAFETY: unique native sync reference owned by this scope.
        unsafe {
            (self.destroy)(self.display, self.sync.as_ptr());
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FenceWait {
    NoFence,
    Server,
    Cpu(bool),
}
pub struct EglFence {
    context: Rc<EglContext>,
    functions: Option<FenceFunctions>,
}
impl EglFence {
    pub fn new(context: Rc<EglContext>) -> Self {
        let functions = FenceFunctions::load(&context);
        Self { context, functions }
    }
    pub fn native_available(&self) -> bool {
        self.functions.is_some()
    }
    pub fn wait(&self, fence: &SyncFence, in_frame: bool, timeout_ms: i32) -> FenceWait {
        if self.context.observed_loss() {
            return FenceWait::Cpu(false);
        }
        if fence.is_empty() {
            return FenceWait::NoFence;
        }
        match fence.status() {
            FenceStatus::Signaled => return FenceWait::Cpu(true),
            FenceStatus::Failed => return FenceWait::Cpu(false),
            FenceStatus::Pending => {}
        }
        if let Some(functions) = self
            .functions
            .filter(|_| in_frame && self.context.is_current())
        {
            if let Ok(duplicate) = fence.try_clone_fd() {
                let attrs = [
                    SYNC_NATIVE_FENCE_FD_ANDROID,
                    duplicate.as_raw_fd(),
                    EGL_NONE,
                ];
                let display = self.context.native_display();
                if let Some(sync) = ScopedEglSync::new(display, functions, &attrs) {
                    // EGL owns only this independent fd, after successful create.
                    let _ = duplicate.into_raw_fd();
                    let waited = unsafe { (functions.wait)(display, sync.sync.as_ptr(), 0) };
                    if waited != 0 {
                        return FenceWait::Server;
                    }
                    self.context.observe_egl_error();
                } else {
                    self.context.observe_egl_error();
                }
            }
        }
        FenceWait::Cpu(!self.context.observed_loss() && fence.wait(timeout_ms))
    }
    pub fn release(&self, in_frame: bool) -> SyncFence {
        if !in_frame {
            return SyncFence::default();
        }
        let Some(functions) = self
            .functions
            .filter(|_| self.context.is_current() && !self.context.observed_loss())
        else {
            // No native proof. Do not silently complete outstanding GPU work.
            return SyncFence::uncertain();
        };
        let display = self.context.native_display();
        let Some(sync) = ScopedEglSync::new(display, functions, &[EGL_NONE]) else {
            self.context.observe_egl_error();
            return SyncFence::uncertain();
        };
        if !self.context.flush() {
            return SyncFence::uncertain();
        }
        let fd = unsafe { (functions.dup)(display, sync.sync.as_ptr()) };
        if fd < 0 {
            self.context.observe_egl_error();
            return SyncFence::uncertain();
        }
        // SAFETY: successful EGL dup transfers a new owned Linux descriptor.
        SyncFence::new(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::Cell,
        os::fd::{AsRawFd, IntoRawFd},
        os::unix::net::UnixStream,
    };
    thread_local! {
        static FAIL:Cell<bool>=const{Cell::new(false)};
        static FAIL_WAIT:Cell<bool>=const{Cell::new(false)};
        static IMPORTS:Cell<u32>=const{Cell::new(0)};
        static WAITS:Cell<u32>=const{Cell::new(0)};
        static DESTROYED:Cell<u32>=const{Cell::new(0)};
        static DUP_FD:Cell<i32>=const{Cell::new(-1)};
    }
    unsafe extern "system" fn create(_: *mut c_void, kind: u32, attrs: *const i32) -> *mut c_void {
        assert_eq!(kind, SYNC_NATIVE_FENCE_ANDROID);
        if unsafe { *attrs } == SYNC_NATIVE_FENCE_FD_ANDROID {
            let fd = unsafe { *attrs.add(1) };
            DUP_FD.set(fd);
            IMPORTS.set(IMPORTS.get() + 1);
            if FAIL.get() {
                return std::ptr::null_mut();
            }
            // Emulate EGL consuming the duplicate on success.
            unsafe {
                libc::close(fd);
            }
        } else if FAIL.get() {
            return std::ptr::null_mut();
        }
        NonNull::<u8>::dangling().as_ptr().cast()
    }
    unsafe extern "system" fn destroy(_: *mut c_void, _: *mut c_void) -> u32 {
        DESTROYED.set(DESTROYED.get() + 1);
        1
    }
    unsafe extern "system" fn wait(_: *mut c_void, _: *mut c_void, flags: i32) -> i32 {
        assert_eq!(flags, 0);
        WAITS.set(WAITS.get() + 1);
        i32::from(!FAIL_WAIT.get())
    }
    unsafe extern "system" fn dup(_: *mut c_void, _: *mut c_void) -> i32 {
        unsafe { libc::eventfd(1, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) }
    }
    fn recording() -> EglFence {
        let context = EglContext::create_surfaceless(8).unwrap();
        EglFence {
            context,
            functions: Some(FenceFunctions {
                create,
                destroy,
                dup,
                wait,
            }),
        }
    }
    fn signal() -> SyncFence {
        let fd = unsafe { libc::eventfd(1, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        assert!(fd >= 0);
        SyncFence::new(unsafe { OwnedFd::from_raw_fd(fd) })
    }
    #[test]
    fn actual_mesa_extension_gate_and_cpu_fallback_outside_frame() {
        let context = EglContext::create_surfaceless(8).unwrap();
        let fences = EglFence::new(context.clone());
        if !context.supports("EGL_ANDROID_native_fence_sync") {
            assert!(!fences.native_available());
        }
        assert_eq!(
            fences.wait(&SyncFence::default(), true, 0),
            FenceWait::NoFence
        );
        let (reader, _writer) = UnixStream::pair().unwrap();
        let pending = SyncFence::new(reader.into());
        assert_eq!(fences.wait(&pending, false, 0), FenceWait::Cpu(false));
        assert_eq!(fences.wait(&signal(), false, 0), FenceWait::Cpu(true));
        assert!(!fences.release(false).is_valid());
        if !fences.native_available() {
            let release = fences.release(true);
            assert!(!release.is_valid());
            assert_eq!(release.status(), FenceStatus::Failed);
            assert_eq!(fences.wait(&pending, true, 0), FenceWait::Cpu(false));
            assert_eq!(fences.wait(&signal(), true, 0), FenceWait::Cpu(true));
        }
    }
    #[test]
    fn native_import_duplicate_ownership_and_failed_create_cpu_fallback() {
        let fences = recording();
        use std::io::Write;
        let (reader, mut writer) = UnixStream::pair().unwrap();
        let fence = SyncFence::new(reader.into());
        assert_eq!(fences.wait(&fence, true, 0), FenceWait::Server);
        assert_eq!(IMPORTS.get(), 1);
        assert_eq!(WAITS.get(), 1);
        assert_eq!(DESTROYED.get(), 1);
        assert_ne!(DUP_FD.get(), fence.get());
        assert_eq!(fence.status(), FenceStatus::Pending);
        FAIL.set(true);
        assert_eq!(fences.wait(&fence, true, 0), FenceWait::Cpu(false));
        assert_eq!(IMPORTS.get(), 2);
        assert_eq!(WAITS.get(), 1);
        assert_eq!(DESTROYED.get(), 1);
        writer.write_all(&[1]).unwrap();
        assert!(fence.is_signaled());
    }
    #[test]
    fn completed_acquire_needs_no_egl_sync_on_repeated_paints() {
        let fences = recording();
        let fence = signal();
        for _ in 0..2 {
            assert_ne!(fences.wait(&fence, true, 0), FenceWait::Cpu(false));
        }
        assert_eq!((IMPORTS.get(), WAITS.get(), DESTROYED.get()), (0, 0, 0));
        assert!(fence.is_signaled());
    }
    #[test]
    fn native_release_sync_owns_exported_fd_and_destroys_sync_once() {
        let fences = recording();
        assert!(!fences.release(false).is_valid());
        let fence = fences.release(true);
        assert!(fence.is_valid());
        assert!(fence.is_signaled());
        assert_eq!(DESTROYED.get(), 1);
        let borrowed = fence.fd().unwrap();
        assert_ne!(
            unsafe { libc::fcntl(borrowed.as_raw_fd(), libc::F_GETFD) } & libc::FD_CLOEXEC,
            0
        );
        let duplicate = fence.duplicate();
        drop(fence);
        assert!(duplicate.is_signaled());
        // Explicit release remains the existing owned-fd API.
        let raw = duplicate
            .fd()
            .unwrap()
            .try_clone_to_owned()
            .unwrap()
            .into_raw_fd();
        unsafe {
            libc::close(raw);
        }
        FAIL.set(true);
        let release = fences.release(true);
        assert!(!release.is_valid());
        assert_eq!(release.status(), FenceStatus::Failed);
        assert_eq!(DESTROYED.get(), 1);
    }
    #[test]
    fn failed_native_wait_is_not_gpu_wait_completion() {
        let fences = recording();
        let (reader, _writer) = UnixStream::pair().unwrap();
        let fence = SyncFence::new(reader.into());
        FAIL_WAIT.set(true);
        assert_eq!(fences.wait(&fence, true, 0), FenceWait::Cpu(false));
        assert_eq!(
            fences.wait(&SyncFence::uncertain(), true, 0),
            FenceWait::Cpu(false)
        );
        assert_eq!(WAITS.get(), 1);
        assert_eq!(DESTROYED.get(), 1);
    }
}
