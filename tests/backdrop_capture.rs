// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
#![allow(unsafe_code)]
use glow::HasContext;
use lawn_compositor::render::{
    backdrop_capture::BackdropCapture,
    egl_context::EglContext,
    egl_render_target::EglRenderTarget,
    egl_renderer::EglRenderer,
    output_render_context::OutputRenderContext,
    renderer::{Color, Renderer},
    texture::Texture,
};
use lawn_toolkit::base::geometry::{Rect, Size};
use std::{cell::RefCell, rc::Rc};
const RED: Color = Color {
    r: 1.,
    g: 0.,
    b: 0.,
    a: 1.,
};
const BLUE: Color = Color {
    r: 0.,
    g: 0.,
    b: 1.,
    a: 1.,
};
const GREEN: Color = Color {
    r: 0.,
    g: 1.,
    b: 0.,
    a: 1.,
};
#[test]
fn native_backdrop_capture_is_upright_from_all_rotations_and_rgb_output() {
    let size = Size::new(24, 16);
    for alpha in [8, 0] {
        let context = EglContext::create_surfaceless(alpha).unwrap();
        let target = Rc::new(RefCell::new(
            EglRenderTarget::create_pbuffer(&context, size).unwrap(),
        ));
        let mut renderer = EglRenderer::new(context.clone());
        let mut capture = BackdropCapture::default();
        for transform in 0..4 {
            let logical = if transform % 2 == 1 {
                size.transposed()
            } else {
                size
            };
            let output = OutputRenderContext {
                logical_viewport: Rect::from(logical),
                native_target_size: size,
                transform,
                ..Default::default()
            };
            renderer.set_output_context(output.clone());
            assert!(renderer.begin_frame(target.clone()));
            renderer.clear(BLUE);
            renderer.fill_rect(Rect::new(0, 0, 5, 4), RED);
            renderer.fill_rect(
                Rect::new(logical.width - 4, logical.height - 5, 4, 5),
                GREEN,
            );
            let sources = renderer.backdrop_sources();
            assert_eq!(sources.len(), 1);
            assert!(
                capture.capture_backdrop(
                    &mut renderer,
                    &sources,
                    Rect::from(logical),
                    logical,
                    Rect::from(logical),
                    Rect::default()
                ),
                "transform {transform}, alpha {alpha}"
            );
            let texture = capture.source.as_deref().unwrap();
            let image = renderer.render_to_image(logical, |r| {
                r.draw_texture(texture, Rect::from(logical), 1.)
            });
            assert_eq!(
                image.pixel(1, 1),
                0xffff0000,
                "transform {transform} alpha {alpha}"
            );
            assert_eq!(
                image.pixel(logical.width - 2, logical.height - 2),
                0xff00ff00
            );
            assert_eq!(
                image.pixel(logical.width / 2, logical.height / 2),
                0xff0000ff
            );
            assert_eq!(renderer.state().output_context(), &output);
            assert_eq!(unsafe { context.gl().unwrap().get_error() }, glow::NO_ERROR);
            renderer.cancel_frame();
        }
    }
}
#[test]
fn native_backdrop_capture_composites_parent_and_transparent_nested_texture() {
    let size = Size::new(24, 16);
    let context = EglContext::create_surfaceless(0).unwrap();
    let target = Rc::new(RefCell::new(
        EglRenderTarget::create_pbuffer(&context, size).unwrap(),
    ));
    let mut renderer = EglRenderer::new(context.clone());
    renderer.set_output_context(OutputRenderContext {
        logical_viewport: Rect::from(size),
        native_target_size: size,
        ..Default::default()
    });
    assert!(renderer.begin_frame(target));
    renderer.clear(RED);
    let mut capture = BackdropCapture::default();
    let mut nested: Option<Box<dyn Texture>> = None;
    assert!(renderer.render_to_texture(
        &mut nested,
        Rect::new(4, 3, 12, 9),
        Rect::default(),
        |r| {
            r.fill_rect(Rect::new(6, 5, 4, 4), Color { a: 0.5, ..GREEN });
            let sources = r.backdrop_sources();
            assert_eq!(sources.len(), 2);
            assert!(sources[1].texture.is_some());
            assert!(capture.capture_backdrop(
                r,
                &sources,
                Rect::from(size),
                size,
                Rect::from(size),
                Rect::default()
            ));
        }
    ));
    let image = renderer.render_to_image(size, |r| {
        r.draw_texture(capture.source.as_deref().unwrap(), Rect::from(size), 1.)
    });
    assert_eq!(image.pixel(1, 1), 0xffff0000);
    assert_eq!(image.pixel(5, 4), 0xffff0000);
    let mixed = image.pixel(7, 6);
    assert_eq!(mixed >> 24, 255);
    assert!(((mixed >> 16 & 255) as i32 - 127).abs() <= 1);
    assert!(((mixed >> 8 & 255) as i32 - 128).abs() <= 1);
    assert_eq!(mixed & 255, 0);
    assert_eq!(image.pixel(20, 12), 0xffff0000);
}
#[test]
fn native_partial_backdrop_capture_keeps_pixels_outside_sampled_texels() {
    let size = Size::new(16, 16);
    let context = EglContext::create_surfaceless(8).unwrap();
    let target = Rc::new(RefCell::new(
        EglRenderTarget::create_pbuffer(&context, size).unwrap(),
    ));
    let mut renderer = EglRenderer::new(context.clone());
    renderer.set_output_context(OutputRenderContext {
        logical_viewport: Rect::from(size),
        native_target_size: size,
        ..Default::default()
    });
    assert!(renderer.begin_frame(target));
    let mut capture = BackdropCapture::default();
    renderer.clear(RED);
    let sources = renderer.backdrop_sources();
    assert!(capture.capture_backdrop(
        &mut renderer,
        &sources,
        Rect::from(size),
        size,
        Rect::from(size),
        Rect::default()
    ));
    renderer.clear(BLUE);
    let sources = renderer.backdrop_sources();
    assert!(capture.capture_backdrop(
        &mut renderer,
        &sources,
        Rect::from(size),
        size,
        Rect::from(size),
        Rect::new(3, 4, 5, 6)
    ));
    let image = renderer.render_to_image(size, |r| {
        r.draw_texture(capture.source.as_deref().unwrap(), Rect::from(size), 1.)
    });
    for y in 0..size.height {
        for x in 0..size.width {
            let want = if (3..8).contains(&x) && (4..10).contains(&y) {
                0xff0000ff
            } else {
                0xffff0000
            };
            assert_eq!(image.pixel(x, y), want, "{x},{y}");
        }
    }
}
