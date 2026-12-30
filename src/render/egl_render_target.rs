// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Original EGL target damage history, partial update, damage swap fallback,
//! and single-use GBM swap/lock ownership. Native EGL calls use khronos-egl.
#![allow(unsafe_code)]
use super::{
    damage::{BufferDamageHistory, cover_samples_physical, physical_damage_region},
    egl_context::{EglContext, EglError, EglSurface},
    output_render_context::OutputRenderContext,
};
use crate::backend::drm::{
    composited_buffer::{CompositedBuffer, CompositedTransferState},
    drm_framebuffer::DrmFramebufferImporter,
    drm_multi_device_planner::CrossGpuTransfer,
    gbm_surface::DrmGbmSurface,
    primary_damage::PrimaryDamage,
};
use khronos_egl as egl;
use lawn_toolkit::base::{
    geometry::{Rect, Size},
    region::Region,
};
use std::{ffi::c_void, os::fd::AsFd, rc::Rc};

const BUFFER_AGE_EXT: i32 = 0x313d;
type DamageFn = unsafe extern "system" fn(*mut c_void, *mut c_void, *const i32, i32) -> u32;

#[derive(Default)]
pub struct EglSwapState {
    damage_failed: bool,
}
impl EglSwapState {
    pub fn damage_enabled(&self) -> bool {
        !self.damage_failed
    }
    pub fn damage_failed(&mut self) {
        self.damage_failed = true;
    }
}

#[derive(Default)]
struct TargetDamage {
    frame_damage: Region,
    prepared: bool,
    history: BufferDamageHistory,
    context: OutputRenderContext,
    valid: bool,
    damage_domain: Rc<()>,
}
fn damage_rect(rect: Rect, size: Size) -> [i32; 4] {
    [
        rect.x(),
        size.height - rect.y() - rect.height(),
        rect.width(),
        rect.height(),
    ]
}
/// Both EGL damage extensions interpret zero rectangles as full damage.
/// Preserve a genuinely empty frame as a single zero-area rectangle. Bound
/// pathological native rectangle counts conservatively without changing
/// the scene ledger or buffer-age history.
fn swap_damage_rects(region: &Region, size: Size) -> Vec<i32> {
    const MAX_NATIVE_RECTS: usize = 512;
    let rects = region.rects();
    if rects.is_empty() {
        return vec![0, 0, 0, 0];
    }
    if rects.len() > MAX_NATIVE_RECTS {
        return damage_rect(region.bounding_rect(), size).to_vec();
    }
    rects.iter().flat_map(|&r| damage_rect(r, size)).collect()
}

impl TargetDamage {
    fn begin_frame(&mut self) {
        self.prepared = false;
    }
    fn invalidate(&mut self) {
        self.history.reset();
        self.valid = false;
        self.damage_domain = Rc::new(());
    }
    fn present_damage(&self, framebuffer: u32) -> Option<PrimaryDamage> {
        (self.valid && self.prepared && self.context.frame != 0).then(|| {
            PrimaryDamage::from_swap(
                self.damage_domain.clone(),
                framebuffer,
                self.context.clone(),
                &self.frame_damage,
            )
        })
    }
    #[cfg(test)]
    fn prepare(
        &mut self,
        size: Size,
        damage: &Region,
        samples: &[Rect],
        context: &OutputRenderContext,
        age: i32,
        set_region: Option<impl FnOnce([i32; 4]) -> bool>,
    ) -> Rect {
        self.prepare_region(
            size,
            damage,
            samples,
            context,
            age,
            false,
            set_region.map(|set| {
                move |rects: &[i32]| {
                    set(rects
                        .try_into()
                        .expect("single conservative EGL damage rectangle"))
                }
            }),
        )
        .bounding_rect()
    }
    fn prepare_region(
        &mut self,
        size: Size,
        damage: &Region,
        samples: &[Rect],
        context: &OutputRenderContext,
        mut age: i32,
        allow_sparse: bool,
        set_region: Option<impl FnOnce(&[i32]) -> bool>,
    ) -> Region {
        self.prepared = true;
        let full = Rect::from(size);
        let old = &self.context;
        if old.logical_viewport != context.logical_viewport
            || old.scale != context.scale
            || old.transform != context.transform
            || old.native_content_rect != context.native_content_rect
            || old.color_mode != context.color_mode
            || old.has_hdr_content != context.has_hdr_content
            || old.reference_white != context.reference_white
            || old.peak_luminance != context.peak_luminance
        {
            self.invalidate();
        }
        self.context = context.clone();
        self.frame_damage = physical_damage_region(damage, context, size);
        if !self.valid {
            age = 0;
            self.frame_damage = Region::from(full);
        }
        // Repairing an old back buffer must not turn unchanged content into
        // future damage. The repaint and newly changed pixels stay separate.
        let repair = self.history.repair_region(&self.frame_damage, age, full);
        // Only ordinary independent draws opt into sparse scissors. Blur,
        // managed color and expensive fragmented repairs use the existing
        // conservative single rectangle (including every sampled pixel).
        const MAX_SCISSORS: usize = 4;
        let bounds = repair.bounding_rect();
        let area = |r: Rect| i64::from(r.width()) * i64::from(r.height());
        let sparse = allow_sparse
            && samples.is_empty()
            && (2..=MAX_SCISSORS).contains(&repair.rects().len())
            && repair.rects().iter().copied().map(area).sum::<i64>() < area(bounds) / 2;
        let mut repaint = if sparse {
            repair
        } else {
            Region::from(cover_samples_physical(bounds, samples, context, size))
        };
        if let Some(set_region) = set_region {
            if !set_region(&swap_damage_rects(&repaint, size)) {
                repaint = Region::from(full);
                self.frame_damage = Region::from(full);
            }
        }
        repaint
    }
    fn swap(
        &mut self,
        size: Size,
        state: &mut EglSwapState,
        damage_swap: Option<impl FnOnce(&[i32]) -> bool>,
        ordinary_swap: impl FnOnce() -> bool,
    ) -> bool {
        let ok = if let Some(swap) = damage_swap.filter(|_| self.prepared && state.damage_enabled())
        {
            if swap(&swap_damage_rects(&self.frame_damage, size)) {
                true
            } else {
                state.damage_failed();
                ordinary_swap()
            }
        } else {
            ordinary_swap()
        };
        if ok {
            self.history.presented_region(if self.prepared {
                self.frame_damage.clone()
            } else {
                Region::from(Rect::from(size))
            });
            self.valid = true;
        } else {
            self.invalidate();
        }
        ok
    }
}

/// EGL surface with original damage history. No automatic surface recreation
/// or post-failure success: caller owns the source's retry policy.
pub struct EglRenderTarget {
    surface: EglSurface,
    damage: TargetDamage,
    buffer_age: bool,
    set_damage_region: Option<DamageFn>,
    swap_with_damage: Option<DamageFn>,
}
impl EglRenderTarget {
    fn new(context: &EglContext, surface: EglSurface) -> Self {
        let partial = context.supports("EGL_KHR_partial_update");
        let buffer_age = partial || context.supports("EGL_EXT_buffer_age");
        let swap_name = if context.supports("EGL_KHR_swap_buffers_with_damage") {
            Some("eglSwapBuffersWithDamageKHR")
        } else if context.supports("EGL_EXT_swap_buffers_with_damage") {
            Some("eglSwapBuffersWithDamageEXT")
        } else {
            None
        };
        let lookup = |name| {
            surface.api().get_proc_address(name).map(|proc| {
                // SAFETY: both official EGL functions use the same native signature.
                unsafe { std::mem::transmute::<extern "system" fn(), DamageFn>(proc) }
            })
        };
        let set_damage_region = partial.then(|| lookup("eglSetDamageRegionKHR")).flatten();
        let swap_with_damage = swap_name.and_then(lookup);
        Self {
            surface,
            damage: TargetDamage::default(),
            buffer_age,
            set_damage_region,
            swap_with_damage,
        }
    }
    pub fn create_pbuffer(context: &EglContext, size: Size) -> Result<Self, EglError> {
        Ok(Self::new(context, context.create_pbuffer(size)?))
    }
    pub fn surface(&self) -> &EglSurface {
        &self.surface
    }
    pub fn size(&self) -> Size {
        self.surface.size()
    }
    pub fn has_ten_bit_color(&self) -> bool {
        self.surface.ten_bit_color()
    }
    pub fn begin_frame(&mut self, context: &EglContext) -> Result<(), EglError> {
        context.make_current(Some(&self.surface))?;
        self.damage.begin_frame();
        Ok(())
    }
    pub fn damage_prepared(&self) -> bool {
        self.damage.prepared
    }
    pub fn prepare_damage(
        &mut self,
        damage: &Region,
        samples: &[Rect],
        context: &OutputRenderContext,
    ) -> Rect {
        self.prepare_damage_region(damage, samples, context, false)
            .bounding_rect()
    }
    pub(super) fn prepare_damage_region(
        &mut self,
        damage: &Region,
        samples: &[Rect],
        context: &OutputRenderContext,
        allow_sparse: bool,
    ) -> Region {
        let size = self.size();
        let surface = &self.surface;
        let age = if self.buffer_age {
            surface
                .api()
                .query_surface(surface.display(), surface.raw(), BUFFER_AGE_EXT)
                .unwrap_or(0)
        } else {
            0
        };
        self.damage.prepare_region(
            size,
            damage,
            samples,
            context,
            age,
            allow_sparse,
            self.set_damage_region.map(|set| {
                move |rects: &[i32]| {
                    // SAFETY: native surface is alive and every four EGL coordinates
                    // describe one rectangle in the exact output write region.
                    unsafe {
                        set(
                            surface.display().as_ptr(),
                            surface.raw().as_ptr(),
                            rects.as_ptr(),
                            (rects.len() / 4) as i32,
                        ) == egl::TRUE
                    }
                }
            }),
        )
    }
    pub fn swap(&mut self, context: &EglContext, state: &mut EglSwapState) -> bool {
        if !context.is_current_on(&self.surface) || !context.flush() {
            self.invalidate();
            return false;
        }
        let size = self.size();
        let surface = &self.surface;
        self.damage.swap(
            size,
            state,
            self.swap_with_damage.map(|swap| {
                move |rects: &[i32]| {
                    // SAFETY: live current EGL surface and exactly four
                    // integers per rectangle, bounded by swap_damage_rects.
                    let ok = unsafe {
                        swap(
                            surface.display().as_ptr(),
                            surface.raw().as_ptr(),
                            rects.as_ptr(),
                            (rects.len() / 4) as i32,
                        ) == egl::TRUE
                    };
                    if !ok {
                        context.observe_egl_error();
                    }
                    ok
                }
            }),
            || {
                !context.observed_loss()
                    && context
                        .observe_egl_result(
                            surface.api().swap_buffers(surface.display(), surface.raw()),
                        )
                        .is_ok()
            },
        )
    }
    pub fn invalidate(&mut self) {
        self.damage.invalidate();
    }
    /// A real software-pbuffer swap can exercise the same changed-pixels
    /// certificate against recording KMS. Not available to production code.
    #[cfg(test)]
    pub(crate) fn recording_present_damage(&self, framebuffer: u32) -> Option<PrimaryDamage> {
        self.damage.present_damage(framebuffer)
    }
}

/// Window EGL target backed by the actual GBM surface. The successful swap
/// returns a non-cloneable token, so the subsequent front-buffer lock is
/// exactly once and can follow the source renderer's end-frame cleanup.
pub struct EglGbmTarget<D: AsFd + 'static> {
    target: EglRenderTarget,
    gbm: Rc<DrmGbmSurface<D>>,
    swap_pending: bool,
    damage_clips: bool,
}
impl<D: AsFd + 'static> EglGbmTarget<D> {
    pub fn create(context: &EglContext, gbm: Rc<DrmGbmSurface<D>>) -> Result<Self, EglError> {
        let surface = context.create_window(gbm.clone())?;
        context.make_current(Some(&surface))?;
        context.set_swap_interval(1);
        Ok(Self {
            target: EglRenderTarget::new(context, surface),
            gbm,
            swap_pending: false,
            damage_clips: std::env::var_os("LAWN_FB_DAMAGE_CLIPS")
                .is_some_and(|value| value == "1"),
        })
    }
    pub(super) fn make_current_for_probe(&self, context: &EglContext) -> bool {
        context.make_current(Some(self.target.surface())).is_ok()
    }
    pub fn size(&self) -> Size {
        self.target.size()
    }
    pub fn has_ten_bit_color(&self) -> bool {
        self.target.has_ten_bit_color()
    }
    pub fn has_free_buffers(&self) -> bool {
        self.gbm.has_free_buffers()
    }
    pub fn begin_frame(&mut self, context: &EglContext) -> Result<(), EglError> {
        if self.swap_pending {
            return Err(EglError::UnconsumedSwap);
        }
        self.target.begin_frame(context)
    }
    pub fn damage_prepared(&self) -> bool {
        self.target.damage_prepared()
    }
    pub fn prepare_damage(
        &mut self,
        damage: &Region,
        samples: &[Rect],
        context: &OutputRenderContext,
    ) -> Rect {
        self.target.prepare_damage(damage, samples, context)
    }
    pub(super) fn prepare_damage_region(
        &mut self,
        damage: &Region,
        samples: &[Rect],
        context: &OutputRenderContext,
        allow_sparse: bool,
    ) -> Region {
        self.target
            .prepare_damage_region(damage, samples, context, allow_sparse)
    }
    pub fn invalidate(&mut self) {
        self.target.invalidate();
    }
    pub fn swap<'a>(
        &'a mut self,
        context: &'a EglContext,
        state: &mut EglSwapState,
    ) -> Option<SwappedGbmFrame<'a, D>> {
        // A forgotten token cannot bypass the exact once swap/lock
        // contract. Refuse further swaps instead of relying on Drop alone.
        if self.swap_pending || !self.target.swap(context, state) {
            return None;
        }
        self.swap_pending = true;
        Some(SwappedGbmFrame {
            target: self,
            context,
            used: false,
        })
    }
}

/// A successful swap may be acquired or discarded. Holding the token prevents
/// another swap of this target; Drop releases an unused front buffer.
pub struct SwappedGbmFrame<'a, D: AsFd + 'static> {
    target: &'a mut EglGbmTarget<D>,
    context: &'a EglContext,
    used: bool,
}
impl<D: AsFd + 'static> SwappedGbmFrame<'_, D> {
    pub fn acquire(
        mut self,
        importer: &DrmFramebufferImporter,
        primary_plane: u32,
        state: &mut CompositedTransferState,
    ) -> Option<CompositedBuffer> {
        if !self.context.is_current_on(self.target.target.surface()) {
            return None;
        }
        self.used = true;
        // SAFETY: token only exists after a successful swap and is consumed
        // exactly once; current context is checked for CPU fallback finish.
        let result = unsafe {
            self.target
                .gbm
                .acquire_after_swap(importer, primary_plane, state, || self.context.finish())
        };
        self.target.swap_pending = false;
        result.map(|mut buffer| {
            if self.target.damage_clips && state.last_route() == Some(CrossGpuTransfer::Direct) {
                buffer.primary.primary_damage = self
                    .target
                    .target
                    .damage
                    .present_damage(buffer.primary.framebuffer_id);
            }
            buffer
        })
    }
}
impl<D: AsFd + 'static> Drop for SwappedGbmFrame<'_, D> {
    fn drop(&mut self) {
        if !self.used {
            // SAFETY: successful swap represented by this unused token.
            unsafe {
                self.target.gbm.discard_after_swap();
            }
            self.target.swap_pending = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    const SIZE: Size = Size::new(100, 100);
    fn context() -> OutputRenderContext {
        OutputRenderContext {
            logical_viewport: Rect::from(SIZE),
            native_target_size: SIZE,
            ..Default::default()
        }
    }
    fn prepared(
        damage: &mut TargetDamage,
        rect: Rect,
        context: &OutputRenderContext,
        age: i32,
    ) -> Rect {
        damage.begin_frame();
        damage.prepare(
            SIZE,
            &Region::from(rect),
            &[],
            context,
            age,
            None::<fn([i32; 4]) -> bool>,
        )
    }
    fn presented(damage: &mut TargetDamage, state: &mut EglSwapState) {
        assert!(damage.swap(SIZE, state, None::<fn(&[i32]) -> bool>, || true));
    }
    #[test]
    fn exported_native_damage_does_not_include_age_only_repair() {
        use crate::scene::scene::StagedDisplayDamage;
        let a = Rect::new(8, 9, 3, 4);
        let b = Rect::new(20, 21, 5, 6);
        let mut ctx = context();
        let mut damage = TargetDamage::default();
        let mut state = EglSwapState::default();
        ctx.frame = 19;
        prepared(&mut damage, a, &ctx, 1);
        presented(&mut damage, &mut state);
        ctx.frame = 20;
        prepared(&mut damage, a, &ctx, 1);
        presented(&mut damage, &mut state);
        ctx.frame = 21;
        assert_eq!(prepared(&mut damage, b, &ctx, 2), a.united(b));
        presented(&mut damage, &mut state);
        let proof = |rect| StagedDisplayDamage {
            token: 21,
            scope: 2,
            presented: 20,
            damage: Region::from(rect),
        };
        assert!(
            damage
                .present_damage(88)
                .unwrap()
                .certify(proof(b), &ctx)
                .is_some()
        );
        assert!(
            damage
                .present_damage(88)
                .unwrap()
                .certify(proof(a.united(b)), &ctx)
                .is_none()
        );
    }
    #[test]
    fn repair_history_does_not_promote_old_buffer_damage_to_new_damage() {
        let full = Rect::from(SIZE);
        let (a, b, c) = (
            Rect::new(8, 9, 3, 4),
            Rect::new(20, 21, 5, 6),
            Rect::new(45, 46, 9, 10),
        );
        let ctx = context();
        let mut damage = TargetDamage::default();
        let mut state = EglSwapState::default();
        assert_eq!(prepared(&mut damage, a, &ctx, 1), full);
        presented(&mut damage, &mut state);
        assert_eq!(prepared(&mut damage, a, &ctx, 1), a);
        presented(&mut damage, &mut state);
        assert_eq!(prepared(&mut damage, b, &ctx, 2), a.united(b));
        assert_eq!(damage.frame_damage, Region::from(b));
        // The swap payload is only new damage, not the repair.
        assert!(damage.swap(
            SIZE,
            &mut state,
            Some(|rect: &[i32]| {
                assert_eq!(rect, &[20, 73, 5, 6]);
                true
            }),
            || panic!("damage swap works")
        ));
        assert_eq!(prepared(&mut damage, c, &ctx, 2), b.united(c));
    }
    #[test]
    fn partial_update_region_is_repair_in_egl_coordinates_and_failure_forces_full() {
        let mut damage = TargetDamage::default();
        let mut state = EglSwapState::default();
        let ctx = context();
        let a = Rect::new(10, 20, 4, 5);
        prepared(&mut damage, a, &ctx, 0);
        presented(&mut damage, &mut state);
        damage.begin_frame();
        // A sample extends the repaint but does not change the source damage.
        let sample = Rect::new(12, 22, 9, 10);
        let repaint = damage.prepare(
            SIZE,
            &Region::from(a),
            &[sample],
            &ctx,
            1,
            Some(|rect| {
                assert_eq!(rect, [10, 68, 11, 12]);
                true
            }),
        );
        assert_eq!(repaint, a.united(sample));
        assert_eq!(damage.frame_damage, Region::from(a));
        damage.begin_frame();
        assert_eq!(
            damage.prepare(SIZE, &Region::from(a), &[], &ctx, 1, Some(|_| false)),
            Rect::from(SIZE)
        );
        assert_eq!(damage.frame_damage, Region::from(Rect::from(SIZE)));
    }
    #[test]
    fn damage_swap_failure_disables_renderer_wide_extension_and_fallback_result_is_real() {
        let mut state = EglSwapState::default();
        let mut a = TargetDamage::default();
        let mut b = TargetDamage::default();
        let rect = Rect::new(3, 5, 1, 1);
        let ctx = context();
        let calls = RefCell::new(Vec::new());
        prepared(&mut a, rect, &ctx, 1);
        assert!(a.swap(
            SIZE,
            &mut state,
            Some(|_: &[i32]| {
                calls.borrow_mut().push("damage");
                false
            }),
            || {
                calls.borrow_mut().push("ordinary");
                true
            }
        ));
        assert!(!state.damage_enabled());
        prepared(&mut b, rect, &ctx, 1);
        assert!(!b.swap(
            SIZE,
            &mut state,
            Some(|_: &[i32]| panic!("disabled for all targets")),
            || {
                calls.borrow_mut().push("failed");
                false
            }
        ));
        assert_eq!(*calls.borrow(), ["damage", "ordinary", "failed"]);
        assert_eq!(prepared(&mut b, rect, &ctx, 1), Rect::from(SIZE));
    }
    #[test]
    fn sparse_output_declares_actual_disjoint_scissors_and_preserves_debt() {
        let mut state = EglSwapState::default();
        let mut damage = TargetDamage::default();
        let ctx = context();
        let a = Rect::new(2, 3, 4, 5);
        let b = Rect::new(90, 90, 3, 4);
        let exact = Region::from(a).united(&Region::from(b));
        prepared(&mut damage, a, &ctx, 1);
        presented(&mut damage, &mut state);
        damage.begin_frame();
        let repaint = damage.prepare_region(
            SIZE,
            &exact,
            &[],
            &ctx,
            1,
            true,
            Some(|native: &[i32]| {
                assert_eq!(native, &[2, 92, 4, 5, 90, 6, 3, 4]);
                true
            }),
        );
        assert_eq!(repaint, exact);
        assert_eq!(damage.frame_damage, exact);
        presented(&mut damage, &mut state);
        // Age two includes both older rectangles without charging the repair
        // debt to the latest frame's swap payload.
        damage.begin_frame();
        assert_eq!(
            damage.prepare_region(
                SIZE,
                &Region::from(a),
                &[],
                &ctx,
                2,
                true,
                None::<fn(&[i32]) -> bool>
            ),
            exact
        );
        assert_eq!(damage.frame_damage, Region::from(a));
        // One sampled backdrop means the actual write declaration is the
        // conservative single scissor, even for far-apart source damage.
        damage.begin_frame();
        let sample = Rect::new(1, 1, 7, 9);
        let repaint = damage.prepare_region(
            SIZE,
            &exact,
            &[sample],
            &ctx,
            1,
            true,
            Some(|native: &[i32]| {
                assert_eq!(native.len(), 4);
                true
            }),
        );
        assert_eq!(repaint, Region::from(exact.bounding_rect().united(sample)));
        damage.begin_frame();
        assert_eq!(
            damage.prepare_region(SIZE, &exact, &[], &ctx, 1, true, Some(|_: &[i32]| false)),
            Region::from(Rect::from(SIZE))
        );
    }
    #[test]
    fn separate_swap_damage_rectangles_keep_exact_buffer_history_but_safe_scissor() {
        let mut state = EglSwapState::default();
        let mut damage = TargetDamage::default();
        let ctx = context();
        let a = Rect::new(2, 3, 4, 5);
        let b = Rect::new(90, 90, 3, 4);
        prepared(&mut damage, a, &ctx, 1);
        presented(&mut damage, &mut state);
        let exact = Region::from(a).united(&Region::from(b));
        damage.begin_frame();
        assert_eq!(
            damage.prepare(SIZE, &exact, &[], &ctx, 1, None::<fn([i32; 4]) -> bool>),
            exact.bounding_rect()
        );
        assert_eq!(damage.frame_damage, exact);
        assert!(damage.swap(
            SIZE,
            &mut state,
            Some(|rects: &[i32]| {
                let chunks: Vec<_> = rects.chunks_exact(4).collect();
                assert_eq!(chunks.len(), 2);
                assert!(chunks.contains(&&damage_rect(a, SIZE)[..]));
                assert!(chunks.contains(&&damage_rect(b, SIZE)[..]));
                true
            }),
            || panic!("damage swap supported")
        ));
        assert_eq!(
            damage
                .history
                .repair_region(&Region::default(), 2, Rect::from(SIZE)),
            exact
        );
        assert_eq!(
            swap_damage_rects(&Region::default(), SIZE),
            vec![0, 0, 0, 0]
        );
    }

    #[test]
    fn target_context_invalidation_ignores_output_id_and_frame_but_resets_color_transform() {
        let mut state = EglSwapState::default();
        let mut damage = TargetDamage::default();
        let rect = Rect::new(5, 5, 2, 2);
        let mut ctx = context();
        prepared(&mut damage, rect, &ctx, 1);
        presented(&mut damage, &mut state);
        ctx.output_id = "other".into();
        ctx.frame = 8;
        assert_eq!(prepared(&mut damage, rect, &ctx, 1), rect);
        presented(&mut damage, &mut state);
        ctx.reference_white = 120.;
        assert_eq!(prepared(&mut damage, rect, &ctx, 1), Rect::from(SIZE));
        presented(&mut damage, &mut state);
        ctx.transform = 1;
        assert_eq!(prepared(&mut damage, rect, &ctx, 1), Rect::from(SIZE));
    }
}
