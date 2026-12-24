// SPDX-FileCopyrightText: 2015 The Chromium Authors
// SPDX-License-Identifier: BSD-3-Clause
// See LICENSE.chromium.
// Upstream: chromium/src/components/exo/shared_memory.{h,cc}
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
//! Cutefish's shared-memory pool. The native mapping and SIGBUS guard retain
//! the original read-only mapping/anonymous-zero-page recovery. No reference
//! or Rust slice into mutable client shared memory is formed.

use super::buffer::ShmBuffer;
use crate::render::texture::PixelFormat;
use lawn_toolkit::base::geometry::Size;
use std::{
    fs::File,
    os::{fd::OwnedFd, unix::fs::FileExt},
    rc::Rc,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShmBufferError {
    InvalidFormat,
    InvalidStride,
}

pub struct ShmPool {
    file: File,
    mapping: native::Mapping,
}

impl ShmPool {
    /// Takes ownership of the fd in every case.
    pub fn create(fd: OwnedFd, size: i32) -> Option<Rc<Self>> {
        let file = File::from(fd);
        if size <= 0 || !file_backs(&file, size as usize) {
            return None;
        }
        let mapping = native::Mapping::new(&file, size as usize)?;
        Some(Rc::new(Self { file, mapping }))
    }

    pub fn size(&self) -> usize {
        self.mapping.size()
    }

    pub fn faulted(&self) -> bool {
        self.mapping.faulted()
    }

    pub fn resize(&self, new_size: i32) -> bool {
        if new_size <= 0 || (new_size as usize) < self.size() {
            return false;
        }
        if new_size as usize == self.size() {
            return true;
        }
        if self.faulted() || !file_backs(&self.file, new_size as usize) {
            return false;
        }
        self.mapping.resize(new_size as usize)
    }

    pub fn create_buffer(
        self: &Rc<Self>,
        size: Size,
        offset: i32,
        stride: i32,
        format: PixelFormat,
    ) -> Result<ShmBuffer, ShmBufferError> {
        let row = i64::from(size.width) * 4;
        if size.width <= 0
            || size.height <= 0
            || stride <= 0
            || offset < 0
            || i64::from(stride) < row
        {
            return Err(ShmBufferError::InvalidStride);
        }
        let last = i64::from(offset) + i64::from(stride) * (i64::from(size.height) - 1) + row;
        if last > self.size() as i64 {
            return Err(ShmBufferError::InvalidStride);
        }
        Ok(ShmBuffer::new(self.clone(), size, offset, stride, format))
    }

    /// Read-only mapped address valid for the callback only. Dereferencing
    /// this pointer requires unsafe code; never form a reference to client
    /// memory. Returns false if SIGBUS has faulted the pool (even previously).
    pub fn with_access<T>(&self, read: impl FnOnce(*const u8, usize) -> T) -> (T, bool) {
        self.mapping.with_access(read)
    }

    /// Safe copy into owned memory. None means invalid range, Some(false)
    /// means a mapped-file fault occurred.
    pub fn copy(&self, offset: usize, output: &mut [u8]) -> Option<bool> {
        if offset.checked_add(output.len())? > self.size() {
            return None;
        }
        Some(self.mapping.copy(offset, output))
    }

    fn file_covers(&self, offset: usize, length: usize) -> bool {
        offset.checked_add(length).is_some_and(|end| {
            end <= self.size()
                && self
                    .file
                    .metadata()
                    .is_ok_and(|meta| end as u64 <= meta.len())
        })
    }

    // Original pwritev is invoked with one vector at every call site.
    // FileExt::write_at uses pwrite and preserves partial-write/EINTR handling.
    fn write_range(&self, offset: usize, mut data: &[u8]) -> bool {
        let mut offset = offset as u64;
        loop {
            match self.file.write_at(data, offset) {
                Ok(0) => return false,
                Ok(n) => {
                    offset += n as u64;
                    data = &data[n..];
                    if data.is_empty() {
                        return true;
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => return false,
            }
        }
    }

    pub fn write(&self, offset: usize, data: &[u8]) -> bool {
        self.file_covers(offset, data.len()) && self.write_range(offset, data)
    }

    pub fn write_rows(
        &self,
        offset: usize,
        stride: usize,
        rows: usize,
        row_bytes: usize,
        data: &[u8],
        data_stride: usize,
    ) -> bool {
        if rows == 0 {
            return true;
        }
        if stride < row_bytes || data_stride < row_bytes {
            return false;
        }
        let Some(span) = (rows - 1)
            .checked_mul(stride)
            .and_then(|n| n.checked_add(row_bytes))
        else {
            return false;
        };
        let Some(source_span) = (rows - 1)
            .checked_mul(data_stride)
            .and_then(|n| n.checked_add(row_bytes))
        else {
            return false;
        };
        if source_span > data.len() || !self.file_covers(offset, span) {
            return false;
        }
        if stride == row_bytes && data_stride == row_bytes {
            return self.write_range(offset, &data[..span]);
        }
        // Padding belongs to the client.
        (0..rows).all(|row| {
            let start = row * data_stride;
            self.write_range(offset + row * stride, &data[start..start + row_bytes])
        })
    }
}

fn file_backs(file: &File, size: usize) -> bool {
    file.metadata()
        .is_ok_and(|meta| !meta.is_file() || meta.len() >= size as u64)
}

// Confining the original Linux mmap/mremap/SIGBUS machinery to this module.
// Pool ownership is single-threaded (Rc). The signal handler uses immutable
// access metadata, const native TLS without a destructor, and lock-free atomics.
#[allow(unsafe_code)]
mod native {
    use std::{
        cell::Cell,
        fs::File,
        os::fd::AsRawFd,
        ptr,
        sync::{
            Once, OnceLock,
            atomic::{AtomicBool, AtomicPtr, Ordering},
        },
    };

    struct Access {
        base: *mut libc::c_void,
        size: usize,
        faulted: *const AtomicBool,
    }

    thread_local! {
        static ACTIVE: AtomicPtr<Access> = const { AtomicPtr::new(ptr::null_mut()) };
    }
    static INSTALL: Once = Once::new();
    static PREVIOUS: OnceLock<libc::sigaction> = OnceLock::new();

    pub(super) struct Mapping {
        base: Cell<*mut libc::c_void>,
        size: Cell<usize>,
        faulted: AtomicBool,
    }

    impl Mapping {
        pub(super) fn new(file: &File, size: usize) -> Option<Self> {
            // SAFETY: fd is live, kernel validates length and maps read-only.
            let base = unsafe {
                libc::mmap(
                    ptr::null_mut(),
                    size,
                    libc::PROT_READ,
                    libc::MAP_SHARED,
                    file.as_raw_fd(),
                    0,
                )
            };
            if base == libc::MAP_FAILED {
                return None;
            }
            Some(Self {
                base: Cell::new(base),
                size: Cell::new(size),
                faulted: AtomicBool::new(false),
            })
        }

        pub(super) fn size(&self) -> usize {
            self.size.get()
        }
        pub(super) fn faulted(&self) -> bool {
            self.faulted.load(Ordering::Relaxed)
        }

        pub(super) fn resize(&self, size: usize) -> bool {
            // Unlike raw C++ pointers, safe Rust must prohibit remap during
            // a callback holding the current mapping's address.
            if ACTIVE.with(|slot| {
                let active = slot.load(Ordering::Acquire);
                !active.is_null() && unsafe { (*active).faulted == &self.faulted as *const _ }
            }) {
                return false;
            }
            // SAFETY: live mapping, owned by this pool, no active read.
            let base =
                unsafe { libc::mremap(self.base.get(), self.size(), size, libc::MREMAP_MAYMOVE) };
            if base == libc::MAP_FAILED {
                return false;
            }
            self.base.set(base);
            self.size.set(size);
            true
        }

        pub(super) fn with_access<T>(&self, read: impl FnOnce(*const u8, usize) -> T) -> (T, bool) {
            INSTALL.call_once(|| {
                // SAFETY: sigaction initializes a valid native struct; install
                // once before any mapped read, retaining previous disposition.
                unsafe {
                    let mut previous: libc::sigaction = std::mem::zeroed();
                    assert_eq!(libc::sigaction(libc::SIGBUS, ptr::null(), &mut previous), 0);
                    assert!(PREVIOUS.set(previous).is_ok());
                    let mut action: libc::sigaction = std::mem::zeroed();
                    action.sa_sigaction = handle_sigbus as *const () as usize;
                    action.sa_flags = libc::SA_SIGINFO | libc::SA_NODEFER;
                    libc::sigemptyset(&mut action.sa_mask);
                    assert_eq!(libc::sigaction(libc::SIGBUS, &action, ptr::null_mut()), 0);
                }
            });
            let access = Access {
                base: self.base.get(),
                size: self.size(),
                faulted: &self.faulted,
            };
            // The stack record remains in scope until Guard restores TLS.
            let previous = ACTIVE.with(|slot| {
                let previous = slot.load(Ordering::Acquire);
                assert!(
                    previous.is_null() || unsafe { (*previous).faulted == access.faulted },
                    "different shm pools nested"
                );
                slot.store(ptr::from_ref(&access).cast_mut(), Ordering::Release);
                previous
            });
            struct Guard(*mut Access);
            impl Drop for Guard {
                fn drop(&mut self) {
                    ACTIVE.with(|slot| slot.store(self.0, Ordering::Release));
                }
            }
            let guard = Guard(previous);
            let result = read(access.base.cast(), access.size);
            drop(guard);
            (result, !self.faulted())
        }

        pub(super) fn copy(&self, offset: usize, output: &mut [u8]) -> bool {
            self.with_access(|base, _| {
                if !output.is_empty() {
                    // SAFETY: caller validated the range; guard handles truncated
                    // file pages. No Rust references to mapped client bytes.
                    unsafe {
                        libc::memcpy(
                            output.as_mut_ptr().cast(),
                            base.wrapping_add(offset).cast(),
                            output.len(),
                        );
                    }
                }
            })
            .1
        }
    }

    impl Drop for Mapping {
        fn drop(&mut self) {
            // SAFETY: mapping is still owned, no access can outlive &self.
            unsafe {
                libc::munmap(self.base.get(), self.size());
            }
        }
    }

    // No allocation, locking or logging in this handler. Restore the previous
    // action and re-raise unrelated faults as in the pinned implementation.
    extern "C" fn handle_sigbus(_: libc::c_int, info: *mut libc::siginfo_t, _: *mut libc::c_void) {
        let active = ACTIVE.with(|slot| slot.load(Ordering::Acquire));
        // SAFETY: only the faulting thread accesses its live stack record;
        // SIGBUS supplies siginfo. MAP_FIXED replaces only that mapping.
        unsafe {
            if !active.is_null() && !info.is_null() {
                let state = &*active;
                let address = (*info).si_addr() as usize;
                if address.wrapping_sub(state.base as usize) < state.size
                    && libc::mmap(
                        state.base,
                        state.size,
                        libc::PROT_READ,
                        libc::MAP_PRIVATE | libc::MAP_FIXED | libc::MAP_ANONYMOUS,
                        -1,
                        0,
                    ) != libc::MAP_FAILED
                {
                    (*state.faulted).store(true, Ordering::Relaxed);
                    return;
                }
            }
            if let Some(previous) = PREVIOUS.get() {
                libc::sigaction(libc::SIGBUS, previous, ptr::null_mut());
            }
            libc::raise(libc::SIGBUS);
        }
    }
}
