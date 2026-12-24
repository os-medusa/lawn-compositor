// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

#![allow(unsafe_code)]
use glow::HasContext;
use lawn_compositor::render::{
    egl_context::{EglContext, EglError, has_extension},
    egl_render_target::{EglRenderTarget, EglSwapState},
    output_render_context::OutputRenderContext,
};
use lawn_toolkit::base::{
    geometry::{Rect, Size},
    region::Region,
};

#[test]
fn extension_match_is_source_token_exact() {
    assert!(has_extension(
        "A EGL_EXT_buffer_age B",
        "EGL_EXT_buffer_age"
    ));
    assert!(has_extension("EGL_EXT_buffer_age", "EGL_EXT_buffer_age"));
    for list in [
        "EGL_EXT_buffer_age_suffix",
        "prefixEGL_EXT_buffer_age",
        "A\tEGL_EXT_buffer_age",
        "EGL_EXT_buffer_age\tB",
        "",
    ] {
        assert!(!has_extension(list, "EGL_EXT_buffer_age"), "{list:?}");
    }
    assert!(!has_extension("A B", ""));
}

#[test]
fn native_surfaceless_context_selects_exact_alpha_and_real_glow_pixels() {
    let context = EglContext::create_surfaceless(8).expect("native Mesa EGL surfaceless");
    assert!(context.is_current());
    assert!(!context.egl_vendor.is_empty());
    assert!(context.info().version.contains("OpenGL ES"));
    let size = Size::new(8, 4);
    let surface = context.create_pbuffer(size).unwrap();
    assert_eq!(surface.alpha_bits(), Some(8));
    assert_eq!(surface.size(), size);
    context.make_current(Some(&surface)).unwrap();
    assert!(context.is_current_on(&surface));
    let gl = context.gl().unwrap();
    let mut pixels = [0u8; 8 * 4 * 4];
    // SAFETY: a current native GLES context and sufficient pixel storage.
    unsafe {
        gl.viewport(0, 0, size.width, size.height);
        gl.clear_color(0.0, 1.0, 0.0, 0.0);
        gl.clear(glow::COLOR_BUFFER_BIT);
        gl.read_pixels(
            0,
            0,
            size.width,
            size.height,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelPackData::Slice(Some(&mut pixels)),
        );
        assert_eq!(gl.get_error(), glow::NO_ERROR);
    }
    assert!(pixels.chunks_exact(4).all(|p| p == [0, 255, 0, 0]));
    assert!(context.finish());
    let no_alpha = EglContext::create_surfaceless(0).unwrap();
    assert_eq!(no_alpha.create_pbuffer(size).unwrap().alpha_bits(), Some(0));
    assert!(matches!(
        context.create_pbuffer(Size::new(0, 2)),
        Err(EglError::InvalidSize)
    ));
}

#[test]
fn native_shared_display_and_scoped_context_restore_previous_draw_and_read() {
    let a = EglContext::create_surfaceless(8).unwrap();
    let b = EglContext::create_surfaceless(8).unwrap();
    let surface_b = b.create_pbuffer(Size::new(4, 4)).unwrap();
    b.make_current(Some(&surface_b)).unwrap();
    assert!(b.is_current_on(&surface_b));
    {
        let _scope = a.scoped_current().unwrap();
        assert!(a.is_current());
        assert!(!b.is_current());
        assert!(a.gl().is_some());
        assert!(b.gl().is_none());
        {
            let _nested = a.scoped_current().unwrap();
            assert!(a.is_current());
        }
        assert!(a.is_current());
    }
    assert!(b.is_current_on(&surface_b));
    drop(a); // cannot terminate EGL while b and its surface still exist
    assert!(b.is_current_on(&surface_b));
    assert!(b.finish());
    let survivor = b.create_pbuffer(Size::new(2, 2)).unwrap();
    b.make_current(Some(&survivor)).unwrap();
    assert!(b.is_current_on(&survivor));
}

#[test]
fn native_pbuffer_render_target_swaps_and_retains_exact_pixels() {
    let context = EglContext::create_surfaceless(8).unwrap();
    let size = Size::new(8, 8);
    let viewport = Rect::from(size);
    let output = OutputRenderContext {
        logical_viewport: viewport,
        native_target_size: size,
        ..Default::default()
    };
    let mut target = EglRenderTarget::create_pbuffer(&context, size).unwrap();
    let mut swap_state = EglSwapState::default();
    let damage = Region::from(Rect::new(2, 3, 2, 1));
    target.begin_frame(&context).unwrap();
    assert!(!target.damage_prepared());
    assert_eq!(target.prepare_damage(&damage, &[], &output), viewport); // invalid history
    assert!(target.damage_prepared());
    let gl = context.gl().unwrap();
    unsafe {
        gl.clear_color(1., 0., 1., 1.);
        gl.clear(glow::COLOR_BUFFER_BIT);
    }
    assert!(target.swap(&context, &mut swap_state));
    let mut pixels = [0u8; 4];
    unsafe {
        gl.read_pixels(
            2,
            2,
            1,
            1,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelPackData::Slice(Some(&mut pixels)),
        );
    }
    assert_eq!(pixels, [255, 0, 255, 255]);
    target.invalidate();
    target.begin_frame(&context).unwrap();
    assert_eq!(target.prepare_damage(&damage, &[], &output), viewport);
}

#[test]
fn native_current_surface_drop_detaches_before_destruction() {
    let context = EglContext::create_surfaceless(8).unwrap();
    let surface = context.create_pbuffer(Size::new(4, 4)).unwrap();
    context.make_current(Some(&surface)).unwrap();
    assert!(context.is_current_on(&surface));
    // Source releaseTarget detaches from the old surface first. The Rust
    // owner also enforces this if an explicit release call is omitted.
    drop(surface);
    let fresh = context.create_pbuffer(Size::new(2, 2)).unwrap();
    context.make_current(Some(&fresh)).unwrap();
    assert!(context.is_current_on(&fresh));
    assert!(context.flush());
}
