// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Original DrmOutput::fillModesetBuffer: independent target rendering before
//! a native configuration transaction, including secure blackout and carry.
use super::{
    composited_buffer::CompositedBuffer, scene_output_host::CompositedTarget,
    submitted_frame::CompositedFrameStorage,
};
use crate::render::{
    color_description::OutputColorMode,
    dmabuf::{DmaBufAttributes, DmaBufDevice},
    egl_context::EglContext,
    egl_renderer::EglRenderer,
    output_render_context::OutputRenderContext,
    renderer::{Color, Renderer},
    texture::Texture,
};
use lawn_toolkit::base::geometry::{Rect, Size};
use std::rc::Rc;

#[derive(Clone, Copy, Debug)]
pub struct HdrModesetColor {
    pub peak_luminance: f32,
    pub reference_white: f32,
}
pub struct ModesetBufferOptions<'a> {
    pub output_id: &'a str,
    pub size: Size,
    pub copy_scanout: bool,
    pub secure_scanout: bool,
    pub carry_over_while_secure: bool,
    pub keep_carried_frame: bool,
    pub hdr: Option<HdrModesetColor>,
}
pub struct ModesetBuffer {
    pub buffer: CompositedBuffer,
    pub carried_frame: Option<Box<dyn Texture>>,
}
/// A DMA-BUF fd/export does not certify a previous GBM front-buffer lock.
/// A carry source must own a real independent scanout-storage lease until
/// any native GPU read of its imported pixels has been proved complete.
pub(crate) struct ModesetCarrySource {
    pub(crate) attributes: DmaBufAttributes,
    pub(crate) _storage: Rc<dyn CompositedFrameStorage>,
}
/// Source only carries an owned compatible SDR frame into a real unblanked
/// configuration; inherited/HDR signaling and TEST_ONLY always draw black.
pub fn copy_sdr_scanout(
    test_only: bool,
    blanked: bool,
    old_hdr: bool,
    inherited_hdr: bool,
) -> bool {
    !test_only && !blanked && !old_hdr && !inherited_hdr
}

/// Prepare a fresh modeset target without reading any previous scanout.
pub fn fill_black_modeset_buffer(
    renderer: &mut EglRenderer,
    target: &mut impl CompositedTarget,
    options: ModesetBufferOptions<'_>,
) -> Option<ModesetBuffer> {
    fill_modeset_buffer(renderer, target, options, || None)
}

pub(crate) fn fill_modeset_buffer(
    renderer: &mut EglRenderer,
    target: &mut impl CompositedTarget,
    options: ModesetBufferOptions<'_>,
    export: impl FnOnce() -> Option<ModesetCarrySource>,
) -> Option<ModesetBuffer> {
    fill_with(
        renderer,
        target,
        options,
        export,
        |renderer, attrs| renderer.import_dma_buf(attrs),
        EglContext::finish,
    )
}
fn fill_with(
    renderer: &mut EglRenderer,
    target: &mut impl CompositedTarget,
    options: ModesetBufferOptions<'_>,
    export: impl FnOnce() -> Option<ModesetCarrySource>,
    import: impl FnOnce(&mut EglRenderer, &DmaBufAttributes) -> Option<Box<dyn Texture>>,
    finish_copy: impl FnOnce(&EglContext) -> bool,
) -> Option<ModesetBuffer> {
    if options.size.is_empty() || (options.hdr.is_some() && !target.supports_hdr_output(renderer)) {
        return None;
    }
    let previous = renderer.state().output_context().clone();
    let viewport = Rect::from(options.size);
    let mut context = OutputRenderContext {
        output_id: options.output_id.into(),
        logical_viewport: viewport,
        native_target_size: options.size,
        ..Default::default()
    };
    if let Some(hdr) = options.hdr {
        context.color_mode = OutputColorMode::HdrPq;
        context.peak_luminance = hdr.peak_luminance;
        context.reference_white = hdr.reference_white.min(hdr.peak_luminance);
    }
    renderer.set_output_context(context);
    let mut copy =
        if options.copy_scanout && (!options.secure_scanout || options.carry_over_while_secure) {
            export().filter(|source| source.attributes.size() == options.size)
        } else {
            None
        };
    let result = (|| {
        if !target.begin(renderer) {
            return None;
        }
        renderer.clear(Color {
            r: 0.,
            g: 0.,
            b: 0.,
            a: 1.,
        });
        let texture = copy
            .as_ref()
            .and_then(|source| import(renderer, &source.attributes));
        let mut carried_frame = None;
        if let Some(texture) = texture.as_deref() {
            if options.keep_carried_frame {
                // The source copies into our texture, not a borrowed
                // scanout from a former master that can still be modified.
                if !Renderer::render_to_texture(
                    renderer,
                    &mut carried_frame,
                    viewport,
                    viewport,
                    &mut |renderer| renderer.draw_texture(texture, viewport, 1.),
                ) {
                    carried_frame = None;
                }
            }
            renderer.draw_texture(texture, viewport, 1.);
        }
        // Swap or a modeset is not a proof that asynchronous GL reads of the
        // previous CRTC buffer have completed. This rare transition may
        // synchronously finish; never let a failed finish retire the source
        // lock or return the partially prepared route to the transaction.
        if texture.is_some() && !finish_copy(renderer.context()) {
            eprintln!("Unproved modeset carry read; quarantining source storage");
            std::mem::forget((copy.take(), texture, carried_frame));
            return None;
        }
        let (_, buffer) = target.finish(renderer);
        // Keep the actual imported texture and GEM fd owners alive until
        // after the render pass ended and the target swap finished.
        drop(texture);
        buffer.map(|buffer| ModesetBuffer {
            buffer,
            carried_frame,
        })
    })();
    if result.is_none() && renderer.in_frame() {
        renderer.cancel_frame();
    }
    renderer.set_output_context(previous);
    result
}

#[cfg(test)]
#[allow(unsafe_code)]
mod tests {
    use super::*;
    use crate::{
        backend::drm::{scanout_controller::PlaneContent, submitted_frame::CompositedFrameStorage},
        render::{
            dmabuf::DmaBufPlane, egl_context::EglContext, egl_render_target::EglRenderTarget,
            texture::PixelFormat,
        },
    };
    use glow::HasContext;
    use smithay::backend::allocator::{Fourcc, Modifier};
    use std::{
        cell::{Cell, RefCell},
        os::unix::net::UnixStream,
        rc::Rc,
    };
    const SIZE: Size = Size::new(8, 8);
    struct Storage;
    impl CompositedFrameStorage for Storage {}
    struct Target {
        egl: Rc<EglContext>,
        target: Rc<RefCell<EglRenderTarget>>,
        pixel: Cell<[u8; 4]>,
        swaps: Cell<u32>,
    }
    impl CompositedTarget for Target {
        fn supports_hdr_output(&self, renderer: &mut EglRenderer) -> bool {
            renderer.supports_hdr_output(&self.target)
        }
        fn begin(&mut self, renderer: &mut EglRenderer) -> bool {
            renderer.begin_frame(self.target.clone())
        }
        fn finish(&mut self, renderer: &mut EglRenderer) -> (bool, Option<CompositedBuffer>) {
            // SAFETY: the real software EGL target is current and the RGBA
            // destination has the exact four bytes required.
            let mut pixel = [0u8; 4];
            let gl = self.egl.gl().unwrap();
            unsafe {
                gl.read_pixels(
                    2,
                    2,
                    1,
                    1,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelPackData::Slice(Some(&mut pixel)),
                );
                assert_eq!(gl.get_error(), glow::NO_ERROR);
            }
            self.pixel.set(pixel);
            let swapped = renderer.end_frame(&self.target);
            if swapped {
                self.swaps.set(self.swaps.get() + 1);
            }
            (
                swapped,
                swapped.then(|| CompositedBuffer {
                    primary: PlaneContent {
                        framebuffer_id: 1,
                        ..Default::default()
                    },
                    storage: Box::new(Storage),
                }),
            )
        }
    }
    fn setup() -> (EglRenderer, Target, OutputRenderContext) {
        let egl = EglContext::create_surfaceless(8).unwrap();
        let target = Target {
            target: Rc::new(RefCell::new(
                EglRenderTarget::create_pbuffer(&egl, SIZE).unwrap(),
            )),
            egl: egl.clone(),
            pixel: Cell::default(),
            swaps: Cell::new(0),
        };
        let mut renderer = EglRenderer::new(egl);
        let previous = OutputRenderContext {
            output_id: "previous".into(),
            frame: 42,
            ..Default::default()
        };
        renderer.set_output_context(previous.clone());
        (renderer, target, previous)
    }
    fn options() -> ModesetBufferOptions<'static> {
        ModesetBufferOptions {
            output_id: "next",
            size: SIZE,
            copy_scanout: true,
            secure_scanout: false,
            carry_over_while_secure: false,
            keep_carried_frame: true,
            hdr: None,
        }
    }
    fn attrs(size: Size) -> ModesetCarrySource {
        let fd = UnixStream::pair().unwrap().0.into();
        ModesetCarrySource {
            attributes: DmaBufAttributes::new(
                size,
                Fourcc::Xrgb8888 as u32,
                u64::from(Modifier::Invalid),
                false,
                vec![DmaBufPlane {
                    fd,
                    offset: 0,
                    stride: size.width as u32 * 4,
                }],
            ),
            _storage: Rc::new(Storage),
        }
    }

    #[test]
    fn source_secure_or_test_modeset_draws_black_restores_renderer_context_and_does_not_export() {
        let (mut renderer, mut target, previous) = setup();
        let mut options = options();
        options.secure_scanout = true;
        let result = fill_modeset_buffer(&mut renderer, &mut target, options, || {
            panic!("secure output must not export prior master")
        })
        .unwrap();
        assert_eq!(target.pixel.get(), [0, 0, 0, 255]);
        assert_eq!(target.swaps.get(), 1);
        assert!(result.carried_frame.is_none());
        assert_eq!(renderer.state().output_context(), &previous);
        assert!(copy_sdr_scanout(false, false, false, false));
        assert!(!copy_sdr_scanout(true, false, false, false));
        assert!(!copy_sdr_scanout(false, true, false, false));
        assert!(!copy_sdr_scanout(false, false, true, false));
        assert!(!copy_sdr_scanout(false, false, false, true));
    }

    #[test]
    fn source_modeset_carries_compatible_scanout_into_owned_texture_and_draws_real_pixels() {
        let (mut renderer, mut target, previous) = setup();
        let mut options = options();
        options.secure_scanout = true;
        options.carry_over_while_secure = true;
        let result = fill_with(
            &mut renderer,
            &mut target,
            options,
            || Some(attrs(SIZE)),
            |renderer, _| {
                // Controlled import boundary with real EGL owned texture. Physical
                // DMA-BUF import requires a native GPU, not a socket.
                renderer.create_owned_texture(
                    SIZE,
                    &[0u8, 0, 255, 255].repeat(64),
                    32,
                    PixelFormat::Bgra8888,
                )
            },
            EglContext::finish,
        )
        .unwrap();
        assert_eq!(target.pixel.get(), [255, 0, 0, 255]);
        assert_eq!(result.carried_frame.as_ref().unwrap().size(), SIZE);
        assert_eq!(renderer.state().output_context(), &previous);
    }

    #[test]
    fn modeset_without_a_storage_lease_uses_black_and_failed_carry_never_adopts() {
        let (mut renderer, mut target, _) = setup();
        let black = fill_with(
            &mut renderer,
            &mut target,
            options(),
            || None,
            |_, _| panic!("no independent previous storage owner"),
            |_| panic!("there was no borrowed scanout read"),
        )
        .unwrap();
        assert_eq!(target.pixel.get(), [0, 0, 0, 255]);
        assert!(black.carried_frame.is_none());
        let storage: Rc<dyn CompositedFrameStorage> = Rc::new(Storage);
        let alive = Rc::downgrade(&storage);
        let mut source = attrs(SIZE);
        source._storage = storage;
        let failed = fill_with(
            &mut renderer,
            &mut target,
            options(),
            || Some(source),
            |renderer, _| {
                renderer.create_owned_texture(
                    SIZE,
                    &[0u8, 0, 255, 255].repeat(64),
                    32,
                    PixelFormat::Bgra8888,
                )
            },
            |_| false, // an actual GL read with its completion proof deliberately withheld
        );
        assert!(failed.is_none());
        assert_eq!(target.swaps.get(), 1);
        assert_eq!(alive.strong_count(), 1, "unproved read pins old storage");
        assert!(!renderer.in_frame());
    }

    #[test]
    fn source_modeset_mismatched_scanout_and_eight_bit_hdr_target_cannot_carry() {
        let (mut renderer, mut target, previous) = setup();
        let result = fill_with(
            &mut renderer,
            &mut target,
            options(),
            || Some(attrs(Size::new(4, 4))),
            |_, _| panic!("incompatible source size"),
            EglContext::finish,
        )
        .unwrap();
        assert_eq!(target.pixel.get(), [0, 0, 0, 255]);
        assert!(result.carried_frame.is_none());
        let mut options = options();
        options.hdr = Some(HdrModesetColor {
            peak_luminance: 1000.,
            reference_white: 203.,
        });
        assert!(
            fill_modeset_buffer(&mut renderer, &mut target, options, || panic!(
                "actual 8-bit target must reject HDR"
            ))
            .is_none()
        );
        assert_eq!(target.swaps.get(), 1);
        assert_eq!(renderer.state().output_context(), &previous);
    }
}
