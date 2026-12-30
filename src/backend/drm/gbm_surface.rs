// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Original DrmOutput::createSurface. Mesa/GBM allocation and front buffer
//! release are provided by Smithay's pinned gbm crate, not another buffer pool.
use super::{
    composited_buffer::{
        CompositedBuffer, CompositedBufferOrigin, CompositedTransferState, copy_mapped_gbm,
    },
    drm_framebuffer::{DrmFramebuffer, DrmFramebufferImporter},
    drm_output_discovery::NativeOutputConfig,
    renderer_bo::GbmAllocationLayout,
    submitted_frame::CompositedFrameStorage,
};
use lawn_toolkit::base::geometry::Size;
use smithay::{
    backend::allocator::{Fourcc, Modifier},
    reexports::gbm::{self, AsRaw, BufferObjectFlags},
};
use std::{cell::Cell, io, os::fd::AsFd, rc::Rc};

#[derive(Clone, Copy, Debug, Default)]
pub struct GbmSurfaceOptions {
    pub foreign_renderer: bool,
    pub linear_buffers: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Attempt<'a> {
    Implicit(BufferObjectFlags),
    Explicit(&'a [u64]),
}

fn create_with<T>(
    options: GbmSurfaceOptions,
    modifiers: &[u64],
    mut allocate: impl FnMut(Attempt<'_>) -> io::Result<T>,
) -> io::Result<(T, GbmAllocationLayout)> {
    let scanout = BufferObjectFlags::SCANOUT | BufferObjectFlags::RENDERING;
    let flags = if options.linear_buffers || options.foreign_renderer {
        scanout | BufferObjectFlags::LINEAR
    } else {
        scanout
    };
    let first = allocate(Attempt::Implicit(flags));
    if first.is_ok() || options.linear_buffers {
        return first.map(|surface| (surface, GbmAllocationLayout::Implicit));
    }
    if options.foreign_renderer {
        if let Ok(surface) = allocate(Attempt::Implicit(scanout)) {
            return Ok((surface, GbmAllocationLayout::Implicit));
        }
    }
    if !modifiers.is_empty() {
        if let Ok(surface) = allocate(Attempt::Explicit(modifiers)) {
            let layout = if modifiers.contains(&u64::from(Modifier::Invalid)) {
                GbmAllocationLayout::ExplicitOrImplicit
            } else {
                GbmAllocationLayout::Explicit
            };
            return Ok((surface, layout));
        }
    }
    if let Ok(surface) = allocate(Attempt::Implicit(BufferObjectFlags::RENDERING)) {
        return Ok((surface, GbmAllocationLayout::Implicit));
    }
    allocate(Attempt::Implicit(BufferObjectFlags::empty()))
        .map(|surface| (surface, GbmAllocationLayout::Implicit))
}

/// Native output GBM surface with the underlying DRM descriptor retained.
/// The locked BO may outlive this owner (e.g. an in-flight scanout on resize).
pub struct DrmGbmSurface<D: AsFd + 'static> {
    surface: gbm::Surface<DrmFramebuffer>,
    device: Rc<gbm::Device<D>>,
    size: Size,
    format: Fourcc,
    foreign_renderer: bool,
    allocation_layout: GbmAllocationLayout,
    window_attached: Cell<bool>,
}
impl<D: AsFd + 'static> DrmGbmSurface<D> {
    /// Source format zero means the selected backend format. Explicit
    /// modifiers come only from the actual selected primary plane.
    pub fn for_output(
        device: &Rc<gbm::Device<D>>,
        output: &NativeOutputConfig,
        backend_format: u32,
        requested_format: u32,
        options: GbmSurfaceOptions,
    ) -> io::Result<Self> {
        let format = if requested_format == 0 {
            backend_format
        } else {
            requested_format
        };
        let modifiers = output
            .scanout
            .planes
            .iter()
            .find(|p| p.id == output.primary_plane_id)
            .and_then(|p| p.formats.get(&format))
            .map_or(&[][..], Vec::as_slice);
        let (width, height) = output.mode.size();
        Self::new(
            device,
            Size::new(i32::from(width), i32::from(height)),
            format,
            modifiers,
            options,
        )
    }
    pub fn new(
        device: &Rc<gbm::Device<D>>,
        size: Size,
        format: u32,
        modifiers: &[u64],
        options: GbmSurfaceOptions,
    ) -> io::Result<Self> {
        if size.is_empty() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        // All original selected SDR/HDR target formats are in drm-fourcc.
        // Unlike client DMA-BUFs, arbitrary unknown formats are not selected
        // as output targets by the original backend.
        let format = Fourcc::try_from(format).map_err(|_| io::ErrorKind::InvalidInput)?;
        let width = size.width as u32;
        let height = size.height as u32;
        let (surface, allocation_layout) =
            create_with(options, modifiers, |attempt| match attempt {
                Attempt::Implicit(flags) => device.create_surface(width, height, format, flags),
                Attempt::Explicit(modifiers) => device.create_surface_with_modifiers(
                    width,
                    height,
                    format,
                    modifiers.iter().copied().map(Modifier::from),
                ),
            })?;
        Ok(Self {
            surface,
            device: device.clone(),
            size,
            format,
            foreign_renderer: options.foreign_renderer,
            allocation_layout,
            window_attached: Cell::new(false),
        })
    }
    pub fn size(&self) -> Size {
        self.size
    }
    pub fn format(&self) -> Fourcc {
        self.format
    }
    /// Native window handle to create the EGL target. Caller must retain this
    /// owner while the target exists.
    /// Single EGL window surface lease. Keep the original native window
    /// live and prevent two safe target owners from swapping the same GBM pool.
    pub(crate) fn claim_window(self: &Rc<Self>) -> Option<GbmWindowLease<D>> {
        if self.window_attached.replace(true) {
            return None;
        }
        Some(GbmWindowLease(self.clone()))
    }
    pub(crate) fn native_device(&self) -> *const gbm_sys::gbm_device {
        self.device.as_raw()
    }
    pub fn native_window(&self) -> *const gbm_sys::gbm_surface {
        self.surface.as_raw()
    }
    pub fn has_free_buffers(&self) -> bool {
        self.surface.has_free_buffers()
    }
    /// Lock the newly swapped front buffer; Drop releases the lock, even on
    /// failed import or commit. This boundary will be called by the EGL swap
    /// owner, never from an arbitrary scheduler tick.
    ///
    /// # Safety
    /// Exactly one successful EGL swap of this surface must precede each call,
    /// and this may not be called twice for that swap.
    #[allow(unsafe_code)]
    unsafe fn lock_after_swap(&self) -> Result<LockedGbmBuffer<D>, gbm::FrontBufferError> {
        // SAFETY: caller guarantees the exact swap/lock pairing.
        let bo = unsafe { self.surface.lock_front_buffer() }?;
        Ok(LockedGbmBuffer {
            bo,
            _device: self.device.clone(),
        })
    }
    /// Release an unconsumed successful swap without importing it.
    ///
    /// # Safety
    /// The caller owns the unique, unconsumed swap token.
    #[allow(unsafe_code)]
    pub(crate) unsafe fn discard_after_swap(&self) {
        // SAFETY: the caller guarantees the exact successful swap pairing.
        drop(unsafe { self.lock_after_swap() });
    }
    /// Source DrmOutput::acquireComposited. The finish callback must prove
    /// current-context GPU completion before any fallback CPU read.
    ///
    /// # Safety
    /// Same exact successful swap/lock pairing as lock_after_swap. The
    /// rendering context must be current for the finish callback.
    #[allow(unsafe_code)]
    pub unsafe fn acquire_after_swap(
        &self,
        importer: &DrmFramebufferImporter,
        primary_plane: u32,
        transfer: &mut CompositedTransferState,
        finish_gpu: impl FnOnce() -> bool,
    ) -> Option<CompositedBuffer> {
        transfer.begin_acquisition();
        // SAFETY: caller guarantees the swap/lock pairing.
        let mut buffer = unsafe { self.lock_after_swap() }.ok()?;
        let mut unproven = false;
        let primary = transfer.transfer(
            &mut buffer.bo,
            importer,
            primary_plane,
            if self.foreign_renderer {
                CompositedBufferOrigin::Foreign
            } else {
                CompositedBufferOrigin::Local(self.allocation_layout)
            },
            |bo, importer| {
                copy_after_finish(
                    || {
                        let ready = finish_gpu();
                        unproven = !ready;
                        ready
                    },
                    || copy_mapped_gbm(bo, importer),
                )
            },
        );
        if unproven {
            // An unproved GPU writer must not return this GBM lock to the
            // pool, even though no CPU mapping or KMS commit occurred.
            eprintln!("Unproved GPU completion before CPU transfer; quarantining GBM front buffer");
            std::mem::forget(buffer);
            return None;
        }
        Some(CompositedBuffer {
            primary: primary?,
            storage: Box::new(buffer),
        })
    }
}

fn copy_after_finish<T>(
    finish_gpu: impl FnOnce() -> bool,
    copy: impl FnOnce() -> Option<T>,
) -> Option<T> {
    if !finish_gpu() {
        return None;
    }
    copy()
}

pub(crate) struct GbmWindowLease<D: AsFd + 'static>(Rc<DrmGbmSurface<D>>);
impl<D: AsFd + 'static> Drop for GbmWindowLease<D> {
    fn drop(&mut self) {
        self.0.window_attached.set(false);
    }
}

/// The GBM crate's BO holds the native surface alive until release; the
/// shared original device owner keeps the exact fd alive too. Drop order
/// releases the BO before dropping the device.
struct LockedGbmBuffer<D: AsFd + 'static> {
    bo: gbm::BufferObject<DrmFramebuffer>,
    _device: Rc<gbm::Device<D>>,
}
impl<D: AsFd + 'static> CompositedFrameStorage for LockedGbmBuffer<D> {}

#[cfg(test)]
mod tests {
    #[test]
    fn foreign_cpu_copy_never_maps_until_current_context_completion() {
        assert_eq!(
            copy_after_finish(
                || false,
                || -> Option<u32> { panic!("unproven GPU writes must not be read by CPU") }
            ),
            None
        );
        assert_eq!(copy_after_finish(|| true, || Some(42)), Some(42));
    }

    use super::*;
    fn attempts(
        options: GbmSurfaceOptions,
        modifiers: &[u64],
        success: usize,
    ) -> (Vec<(u32, Vec<u64>)>, bool) {
        let mut seen = Vec::new();
        let result = create_with(options, modifiers, |attempt| {
            seen.push(match attempt {
                Attempt::Implicit(flags) => (flags.bits(), Vec::new()),
                Attempt::Explicit(modifiers) => (u32::MAX, modifiers.to_vec()),
            });
            if seen.len() == success {
                Ok(())
            } else {
                Err(io::ErrorKind::Unsupported.into())
            }
        });
        (seen, result.is_ok())
    }
    #[test]
    fn successful_surface_request_carries_layout_permission() {
        use GbmAllocationLayout::{Explicit, ExplicitOrImplicit, Implicit};
        let invalid = u64::from(Modifier::Invalid);
        for (modifiers, attempt_number, expected) in [
            (vec![0], 1, Implicit),
            (vec![0], 2, Explicit),
            (vec![0, invalid], 2, ExplicitOrImplicit),
            (vec![0], 3, Implicit),
            (vec![0], 4, Implicit),
        ] {
            let mut calls = 0;
            let (_, layout) = create_with(GbmSurfaceOptions::default(), &modifiers, |_| {
                calls += 1;
                if calls == attempt_number {
                    Ok(())
                } else {
                    Err(io::ErrorKind::Unsupported.into())
                }
            })
            .unwrap();
            assert_eq!(layout, expected);
        }
    }

    #[test]
    fn original_local_surface_fallback_order_and_modifier_payload() {
        let scanout = (BufferObjectFlags::SCANOUT | BufferObjectFlags::RENDERING).bits();
        let rendering = BufferObjectFlags::RENDERING.bits();
        let mods = [0, 0xcafe_babe_f001, 0x0100_0000_0000_0001];
        let (calls, ok) = attempts(GbmSurfaceOptions::default(), &mods, 4);
        assert!(ok);
        assert_eq!(
            calls,
            vec![
                (scanout, vec![]),
                (u32::MAX, mods.to_vec()),
                (rendering, vec![]),
                (0, vec![])
            ]
        );
        let (calls, ok) = attempts(GbmSurfaceOptions::default(), &[], 9);
        assert!(!ok);
        assert_eq!(
            calls,
            vec![(scanout, vec![]), (rendering, vec![]), (0, vec![])]
        );
    }
    #[test]
    fn original_foreign_renderer_prefers_linear_then_scanout() {
        let scanout = BufferObjectFlags::SCANOUT | BufferObjectFlags::RENDERING;
        let options = GbmSurfaceOptions {
            foreign_renderer: true,
            linear_buffers: false,
        };
        let (calls, ok) = attempts(options, &[7], 2);
        assert!(ok);
        assert_eq!(
            calls,
            vec![
                ((scanout | BufferObjectFlags::LINEAR).bits(), vec![]),
                (scanout.bits(), vec![])
            ]
        );
        let (calls, ok) = attempts(options, &[7], 3);
        assert!(ok);
        assert_eq!(calls[2], (u32::MAX, vec![7]));
    }
    #[test]
    fn original_forced_linear_never_falls_back_even_on_foreign_gpu() {
        for foreign_renderer in [false, true] {
            let (calls, ok) = attempts(
                GbmSurfaceOptions {
                    foreign_renderer,
                    linear_buffers: true,
                },
                &[7],
                2,
            );
            assert!(!ok);
            assert_eq!(
                calls,
                vec![(
                    (BufferObjectFlags::SCANOUT
                        | BufferObjectFlags::RENDERING
                        | BufferObjectFlags::LINEAR)
                        .bits(),
                    vec![]
                )]
            );
        }
    }
}
