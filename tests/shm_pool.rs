// SPDX-FileCopyrightText: 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
// Adapted from tests/shm_pool_test.cpp and tests/shm_test_util.h.
// Original itself adapted from Chromium exo, revision
// 7acd40ddefff49c9d36144999aafdbb674dbd07a.
use lawn_compositor::{
    compositor::{
        buffer::ShmBuffer,
        shm_pool::{ShmBufferError, ShmPool},
    },
    render::texture::PixelFormat,
};
use lawn_toolkit::base::geometry::Size;
use std::{cell::Cell, fs::File, rc::Rc};

const FORMAT: PixelFormat = PixelFormat::Bgra8888;

#[allow(unsafe_code)]
fn memfd(size: usize) -> File {
    use std::os::fd::FromRawFd;
    // SAFETY: valid static C string; successful new descriptor becomes File.
    let fd = unsafe { libc::memfd_create(c"lawn-shm-test".as_ptr(), libc::MFD_CLOEXEC) };
    assert!(fd >= 0);
    let file = unsafe { File::from_raw_fd(fd) };
    file.set_len(size as u64).unwrap();
    file
}

fn pool(size: usize) -> Rc<ShmPool> {
    ShmPool::create(memfd(size).into(), size as i32).unwrap()
}

fn with_file(size: usize) -> (Rc<ShmPool>, File) {
    let file = memfd(size);
    let pool = ShmPool::create(file.try_clone().unwrap().into(), size as i32).unwrap();
    (pool, file)
}

fn create(
    pool: &Rc<ShmPool>,
    w: i32,
    h: i32,
    offset: i32,
    stride: i32,
) -> Result<ShmBuffer, ShmBufferError> {
    pool.create_buffer(Size::new(w, h), offset, stride, FORMAT)
}

fn read(pool: &ShmPool, size: usize) -> Vec<u8> {
    let mut out = vec![0; size];
    assert_eq!(pool.copy(0, &mut out), Some(true));
    out
}

#[test]
fn rejects_nonpositive_pool_sizes() {
    assert!(ShmPool::create(memfd(4096).into(), 0).is_none());
    assert!(ShmPool::create(memfd(4096).into(), -1).is_none());
}

#[test]
fn valid_buffer_and_offset_padded_stride() {
    let p = pool(256 * 256 * 4);
    let b = create(&p, 256, 256, 0, 1024).unwrap();
    assert_eq!(b.size(), Size::new(256, 256));
    assert_eq!(b.stride(), 1024);
    assert_eq!(b.format(), FORMAT);
    assert!(!b.buffer().retains_client_storage());
    let (base, ok) = p.with_access(|ptr, _| ptr as usize);
    assert!(ok);
    assert_eq!(b.with_pixel_access(|ptr, _| ptr as usize), (base, true));
    let b = create(&p, 16, 16, 1024, 96).unwrap();
    assert_eq!(
        b.with_pixel_access(|ptr, _| ptr as usize),
        (base + 1024, true)
    );
}

#[test]
fn rejects_negative_offset_dimensions_stride_and_out_of_pool_geometry() {
    let p = pool(256 * 256 * 4);
    for (w, h, offset, stride) in [
        (16, 16, -4, 64),
        (0, 16, 0, 64),
        (16, 0, 0, 64),
        (-1, 16, 0, 64),
        (16, -1, 0, 64),
        (16, 16, 0, 63),
        (16, 16, 0, 0),
        (16, 16, 0, -4),
        (256, 256, 4, 1024),
        (256, 257, 0, 1024),
    ] {
        assert!(matches!(
            create(&p, w, h, offset, stride),
            Err(ShmBufferError::InvalidStride)
        ));
    }
}

#[test]
fn rejects_integer_overflow_geometry() {
    let p = pool(256 * 256 * 4);
    let k = i32::MAX;
    for (w, h, offset, stride) in [
        (k, k, 0, k),
        (k / 4 + 1, 2, 0, k),
        (16, 16, k, 64),
        (1, k, 0, 4),
    ] {
        assert!(create(&p, w, h, offset, stride).is_err());
    }
}

#[test]
fn last_row_needs_only_pixels() {
    let p = pool(3 * 40 + 32);
    assert_eq!(create(&p, 8, 4, 0, 40).unwrap().span(), 3 * 40 + 32);
    assert!(create(&p, 9, 4, 0, 40).is_err());
}

#[test]
fn grows_only_as_far_as_file_and_never_shrinks() {
    let (p, file) = with_file(4096);
    assert_eq!(p.size(), 4096);
    assert!(create(&p, 64, 32, 0, 256).is_err());
    assert!(!p.resize(8192));
    file.set_len(8192).unwrap();
    assert!(p.resize(8192));
    assert!(create(&p, 64, 32, 0, 256).is_ok());
    assert!(!p.resize(4096));
    assert!(!p.resize(0));
    assert!(!p.resize(-1));
    assert_eq!(p.size(), 8192);
    assert!(p.resize(8192));
}

#[test]
fn rejects_pool_larger_than_file() {
    assert!(ShmPool::create(memfd(4096).into(), 8192).is_none());
    assert!(ShmPool::create(memfd(8192).into(), 4096).is_some());
}

#[test]
fn nested_read_intact_file() {
    let p = pool(8192);
    let out = vec![7; 8192];
    assert!(p.write(0, &out));
    let (copy, ok) = p.with_access(|_, _| read(&p, 8192));
    assert_eq!(copy, out);
    assert!(ok);
    assert!(!p.faulted());
}

#[test]
fn survives_file_shrink_under_real_mapped_read() {
    let (p, file) = with_file(8192);
    let other = pool(4096);
    assert!(p.write(0, &vec![0xaa; 8192]));
    file.set_len(4096).unwrap();
    let mut copy = vec![0xff; 8192];
    assert_eq!(p.copy(0, &mut copy), Some(false));
    assert!(p.faulted());
    assert_eq!(copy[4096], 0);
    assert_eq!(copy[8191], 0);
    assert_eq!(p.copy(0, &mut copy), Some(false));
    assert!(copy.iter().all(|v| *v == 0));
    file.set_len(16384).unwrap();
    assert!(!p.resize(16384));
    assert_eq!(other.copy(0, &mut copy[..4096]), Some(true));
    assert!(!other.faulted());
}

#[test]
fn faulted_buffer_reports_once() {
    let (p, file) = with_file(8192);
    let b = create(&p, 32, 64, 0, 128).unwrap();
    let faults = Rc::new(Cell::new(0));
    b.buffer().set_fault_callback({
        let faults = faults.clone();
        move || faults.set(faults.get() + 1)
    });
    let mut out = vec![0; 8192];
    assert!(b.copy_pixels(&mut out));
    assert_eq!(faults.get(), 0);
    file.set_len(4096).unwrap();
    assert!(!b.copy_pixels(&mut out));
    assert_eq!(faults.get(), 1);
    assert!(!b.clone().copy_pixels(&mut out));
    assert_eq!(faults.get(), 1);
}

#[test]
fn writes_tight_rows_in_one_range() {
    let p = pool(4096);
    let source: Vec<u8> = (0..512).map(|i| i as u8).collect();
    assert!(p.write_rows(256, 64, 8, 64, &source, 64));
    let copy = read(&p, 4096);
    assert_eq!(&copy[256..768], &source);
    assert_eq!(copy[255], 0);
    assert_eq!(copy[768], 0);
}

#[test]
fn writes_padded_rows_without_touching_gaps() {
    let p = pool(8192);
    assert!(p.write(0, &vec![0xaa; 8192]));
    let (row_bytes, stride, data_stride) = (40, 64, 48);
    let mut data = vec![0x11; data_stride * 6];
    for row in 0..6 {
        data[row * data_stride..row * data_stride + row_bytes].fill((row + 1) as u8);
    }
    assert!(p.write_rows(64, stride, 6, row_bytes, &data, data_stride));
    let copy = read(&p, 8192);
    for row in 0..6 {
        let start = 64 + row * stride;
        assert!(
            copy[start..start + row_bytes]
                .iter()
                .all(|v| *v == (row + 1) as u8)
        );
        assert!(
            copy[start + row_bytes..start + stride]
                .iter()
                .all(|v| *v == 0xaa)
        );
    }
    assert_eq!(copy[63], 0xaa);
}

#[test]
fn copies_large_tight_frame() {
    let (row_bytes, rows) = (1920 * 4, 1080);
    let p = pool(row_bytes * rows);
    let data: Vec<u8> = (0..row_bytes * rows).map(|i| (i * 7) as u8).collect();
    assert!(p.write_rows(0, row_bytes, rows, row_bytes, &data, row_bytes));
    assert_eq!(read(&p, data.len()), data);
}

#[test]
fn writes_last_rows_pixels_only() {
    let p = pool(3 * 40 + 32);
    let data = vec![0x5a; 4 * 32];
    assert!(p.write_rows(0, 40, 4, 32, &data, 32));
    assert!(!p.write_rows(0, 40, 4, 36, &vec![0; 4 * 36], 36));
    assert!(!p.write_rows(4, 40, 4, 32, &data, 32));
}

#[test]
fn rejects_bad_layouts_and_shrunken_file() {
    let (p, file) = with_file(8192);
    let data = vec![0; 8192];
    assert!(p.write_rows(0, 64, 0, 64, &data, 64));
    assert!(!p.write_rows(0, 60, 4, 64, &data, 64));
    assert!(!p.write_rows(0, 64, 4, 64, &data, 60));
    assert!(!p.write_rows(0, usize::MAX / 2, 4, 64, &data, 64));
    assert!(!p.write_rows(0, 64, 4, 64, &data, usize::MAX / 2));
    assert!(!p.write_rows(0, 64, 4, 64, &data[..100], 64));
    file.set_len(4096).unwrap();
    assert!(p.write_rows(0, 64, 64, 64, &data, 64));
    assert!(!p.write_rows(0, 64, 65, 64, &data, 64));
    assert!(!p.write(4096, &data[..1]));
}

#[test]
fn buffers_keep_pool_alive_after_pool_resource_is_dropped() {
    let p = pool(4096);
    let weak = Rc::downgrade(&p);
    let b = create(&p, 16, 16, 0, 64).unwrap();
    drop(p);
    assert!(weak.upgrade().is_some());
    assert!(b.copy_pixels(&mut vec![0; 1024]));
    drop(b);
    assert!(weak.upgrade().is_none());
}

#[test]
fn existing_buffer_tracks_remap_and_reads_real_file_updates() {
    use std::os::unix::fs::FileExt;
    let (p, file) = with_file(4096);
    let b = create(&p, 16, 16, 128, 64).unwrap();
    file.set_len(16384).unwrap();
    assert!(p.resize(16384));
    let data = vec![0x42; 1024];
    file.write_all_at(&data, 128).unwrap();
    let mut copy = vec![0; 1024];
    assert!(b.copy_pixels(&mut copy));
    assert_eq!(copy, data);
}

#[test]
fn resize_is_prohibited_during_guard_and_unwind_restores_tls() {
    let (p, file) = with_file(4096);
    file.set_len(8192).unwrap();
    assert_eq!(p.with_access(|_, _| p.resize(8192)), (false, true));
    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        p.with_access(|_, _| panic!("drop guard while unwinding"));
    }));
    assert!(panic.is_err());
    assert!(p.resize(8192));
    assert_eq!(pool(4096).copy(0, &mut [0; 4]), Some(true));
}

#[test]
fn original_pixel_format_alpha_and_bgr() {
    use PixelFormat::*;
    for format in [Rgba8888, Rgbx8888, Bgra8888, Bgrx8888, Xrgb2101010] {
        assert_eq!(format.has_alpha(), matches!(format, Rgba8888 | Bgra8888));
        assert_eq!(
            format.is_bgr(),
            matches!(format, Bgra8888 | Bgrx8888 | Xrgb2101010)
        );
    }
}

// Global signal disposition requires a fresh process for this regression;
// do not change other tests' handler or the cloud session.
#[test]
#[allow(unsafe_code)]
fn unrelated_sigbus_is_forwarded_to_previous_handler() {
    const CHILD: &str = "LAWN_SHM_UNRELATED_SIGBUS_TEST";
    if std::env::var_os(CHILD).is_some() {
        use std::sync::atomic::{AtomicBool, Ordering};
        static RECEIVED: AtomicBool = AtomicBool::new(false);
        extern "C" fn previous(_: libc::c_int) {
            RECEIVED.store(true, Ordering::Relaxed);
        }
        // SAFETY: child owns the signal disposition; installed before pool read.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = previous as *const () as usize;
            libc::sigemptyset(&mut action.sa_mask);
            assert_eq!(
                libc::sigaction(libc::SIGBUS, &action, std::ptr::null_mut()),
                0
            );
        }
        let p = pool(4096);
        assert_eq!(p.copy(0, &mut [0; 4]), Some(true));
        // An unrelated SIGBUS is forwarded, not interpreted as a file fault.
        assert_eq!(unsafe { libc::raise(libc::SIGBUS) }, 0);
        assert!(RECEIVED.load(Ordering::Relaxed));
        assert!(!p.faulted());
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "unrelated_sigbus_is_forwarded_to_previous_handler",
        ])
        .env(CHILD, "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn nested_fault_marks_both_accesses_and_other_pool_is_unaffected() {
    let (p, file) = with_file(8192);
    file.set_len(4096).unwrap();
    let mut out = vec![0xff; 8192];
    let (inner, outer) = p.with_access(|_, _| p.copy(0, &mut out));
    assert_eq!(inner, Some(false));
    assert!(!outer);
    assert_eq!(out[8191], 0);
    assert_eq!(pool(4096).copy(0, &mut [0; 4]), Some(true));
}
