// SPDX-FileCopyrightText: 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Actual opt-in renderer qualification. Requires a real Vulkan 1.3 ICD
//! (Mesa lavapipe is supported); does not open DRM/KMS or a user screen.
#![cfg(feature = "vulkan")]
use lawn_compositor::{
    render::{
        output_render_context::OutputRenderContext,
        renderer::{Color, Renderer},
        rounded_shape::{RoundedShape, set_continuous_corners},
        texture::PixelFormat,
        vulkan_device::VulkanDevice,
        vulkan_image::VulkanTarget,
        vulkan_renderer::VulkanRenderer,
    },
    scene::{node_behavior::ColorNode, scene::Scene},
};
use lawn_toolkit::{
    base::{
        geometry::{Rect, RectF, Size, SizeF},
        region::Region,
    },
    ui::bitmap::{Bitmap, Format},
};

fn color(r: f32, g: f32, b: f32, a: f32) -> Color {
    Color { r, g, b, a }
}
fn context(size: Size) -> OutputRenderContext {
    OutputRenderContext {
        logical_viewport: Rect::from(size),
        native_content_rect: Rect::from(size),
        native_target_size: size,
        ..Default::default()
    }
}
fn shape(x: i32, y: i32, w: i32, h: i32, radius: f64) -> RoundedShape {
    RoundedShape {
        bounds: RectF::from(Rect::new(x, y, w, h)),
        radius,
        radius_scale: SizeF::new(1., 1.),
        excluded: false,
    }
}
fn setup(size: Size) -> (VulkanRenderer, std::rc::Rc<VulkanTarget>) {
    let device =
        VulkanDevice::open_offscreen().expect("real Vulkan 1.3 ICD required to qualify feature");
    eprintln!(
        "actual Vulkan graphics device: {}",
        device.physical().name()
    );
    let target = VulkanTarget::new(&device, size).unwrap();
    let mut renderer = VulkanRenderer::new(device).unwrap();
    renderer.set_output_context(context(size));
    (renderer, target)
}
fn render_vector() -> Bitmap<'static> {
    render_vector_with_format(ash::vk::Format::R8G8B8A8_UNORM)
}
fn render_vector_with_format(format: ash::vk::Format) -> Bitmap<'static> {
    let size = Size::new(32, 24);
    let (mut renderer, _) = setup(size);
    let target = VulkanTarget::with_format(renderer.device(), size, format).unwrap();
    assert!(renderer.begin_frame(target));
    renderer.clear(color(16. / 255., 32. / 255., 64. / 255., 1.));
    renderer.fill_rect(Rect::new(2, 2, 12, 10), color(1., 0., 0., 1.));
    renderer.fill_rect(Rect::new(6, 5, 10, 8), color(0., 0., 1., 0.5));
    let texture = renderer
        .create_owned_texture(
            Size::new(2, 2),
            &[
                255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 128, 128, 0, 128,
            ],
            8,
            PixelFormat::Rgba8888,
        )
        .unwrap();
    renderer.draw_texture(texture.as_ref(), Rect::new(18, 2, 8, 8), 1.);
    // Drop the caller's texture before submit: the recorded frame must
    // retain actual sampling storage until GPU completion.
    drop(texture);
    set_continuous_corners(true);
    renderer.push_rounded_clip(shape(2, 14, 12, 8, 4.));
    renderer.push_excluded_rounded_clip(shape(6, 16, 4, 4, 2.));
    renderer.fill_rect(Rect::new(2, 14, 12, 8), color(0., 1., 0., 1.));
    renderer.pop_rounded_clip();
    renderer.pop_rounded_clip();
    assert!(!renderer.frame_failed());
    renderer.finish_frame_readback().unwrap()
}
#[test]
fn actual_vulkan_bgra_attachment_matches_rgba_pixels() {
    // Real dynamic-rendering pipeline with a B8G8R8A8 attachment (native
    // XRGB/ARGB DRM images use this VkFormat). This local optimal image
    // proves the graphics format independently of physical DMA-BUF/KMS.
    let rgba = render_vector().converted(Format::Rgba8888Premultiplied);
    let bgra = render_vector_with_format(ash::vk::Format::B8G8R8A8_UNORM)
        .converted(Format::Rgba8888Premultiplied);
    assert_eq!(rgba.size(), bgra.size());
    assert_eq!(rgba.bits(), bgra.bits());
}
#[test]
fn actual_vulkan_source_horizontal_raster_tie_and_texture_affine() {
    let size = Size::new(9, 9);
    let (mut renderer, target) = setup(size);
    let gradient = renderer
        .create_owned_texture(
            Size::new(2, 2),
            &[
                255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 255,
            ],
            8,
            PixelFormat::Rgba8888,
        )
        .unwrap();
    assert!(renderer.begin_frame(target));
    renderer.clear(color(0., 0., 0., 1.));
    renderer.fill_rect_f(RectF::new(0., 1.5, 4., 4.), color(1., 0., 0., 1.));
    renderer.draw_texture_f(gradient.as_ref(), RectF::new(5., 1.5, 4., 4.), 1.);
    renderer.fill_rect_f(RectF::new(0.2, 6.25, 4., 2.), color(0., 1., 1., 1.));
    let image = renderer.finish_frame_readback().unwrap();
    // Both bottom/top raster ties are resolved as source GLES, but the
    // affine UV plane at the original pixel centers is unchanged.
    assert_eq!(image.pixel(1, 1), 0xff000000);
    assert_eq!(image.pixel(1, 2), 0xffff0000);
    assert_eq!(image.pixel(1, 5), 0xffff0000);
    assert_eq!(image.pixel(5, 1), 0xff000000);
    assert_eq!(image.pixel(5, 2), 0xffff0000);
    assert_eq!(image.pixel(8, 2), 0xff00ff00);
    assert_eq!(image.pixel(5, 5), 0xff0000ff);
    assert_eq!(image.pixel(8, 5), 0xffffff00);
    assert_eq!(image.pixel(1, 6), 0xff00ffff);
    assert_eq!(image.pixel(1, 7), 0xff00ffff);
    assert_eq!(image.pixel(1, 8), 0xff000000);
    compare_effect("raster-tie", &image);
}
#[test]
fn actual_vulkan_rotated_negative_origin_shared_horizontal_edge() {
    let size = Size::new(8, 8);
    let (mut renderer, target) = setup(size);
    let mut context = OutputRenderContext {
        logical_viewport: Rect::new(-4, -3, 8, 8),
        native_target_size: size,
        native_content_rect: Rect::from(size),
        ..Default::default()
    };
    renderer.set_output_context(context.clone());
    assert!(renderer.begin_frame(target.clone()));
    renderer.clear(color(0., 0., 0., 1.));
    // Adjacent half-center horizontal edges, with alpha to detect both
    // overlapping draws and gaps. Negative logical origin is intentional.
    renderer.fill_rect_f(RectF::new(-3., -1.5, 4., 2.), color(1., 0., 0., 0.5));
    renderer.fill_rect_f(RectF::new(-3., 0.5, 4., 2.), color(0., 1., 0., 0.5));
    // Integral and non-center fractional edges must not be moved.
    renderer.fill_rect(Rect::new(2, -3, 2, 1), color(0., 1., 1., 1.));
    renderer.fill_rect_f(RectF::new(2., -0.75, 2., 2.), color(1., 1., 0., 1.));
    let image = renderer.finish_frame_readback().unwrap();
    let red = image.pixel(2, 2);
    let green = image.pixel(2, 4);
    assert!((127..=128).contains(&((red >> 16) & 255)) && red & 0xffff == 0 && red >> 24 == 255);
    assert!(
        (127..=128).contains(&((green >> 8) & 255)) && green & 0xff00ff == 0 && green >> 24 == 255
    );
    for x in 1..5 {
        assert_eq!(image.pixel(x, 1), 0xff000000);
        assert_eq!(image.pixel(x, 2), red);
        assert_eq!(
            image.pixel(x, 3),
            red,
            "source shared edge belongs to upper quad"
        );
        assert_eq!(image.pixel(x, 4), green);
        assert_eq!(image.pixel(x, 5), green);
        assert_eq!(image.pixel(x, 6), 0xff000000);
    }
    assert_eq!(image.pixel(6, 0), 0xff00ffff);
    assert_eq!(image.pixel(6, 1), 0xff000000);
    assert_eq!(image.pixel(6, 2), 0xffffff00);
    assert_eq!(image.pixel(6, 3), 0xffffff00);
    assert_eq!(image.pixel(6, 4), 0xff000000);
    // Rotate the actual native projection. Logical horizontal/vertical
    // axes now exchange: source physical horizontal edge ownership still
    // chooses lower sample center, without moving X or unrelated geometry.
    context.transform = 1;
    renderer.set_output_context(context);
    assert!(renderer.begin_frame(target));
    renderer.clear(color(0., 0., 0., 1.));
    renderer.fill_rect_f(RectF::new(-2.5, -2., 4., 3.), color(1., 1., 0., 1.));
    let image = renderer.finish_frame_readback().unwrap();
    for y in 0..8 {
        for x in 0..8 {
            let expected = if (1..4).contains(&x) && (3..7).contains(&y) {
                0xffffff00
            } else {
                0xff000000
            };
            assert_eq!(
                image.pixel(x, y),
                expected,
                "rotated source coverage at ({x},{y})"
            );
        }
    }
}

#[test]
fn actual_vulkan_source_sdr_geometry_premultiplied_texture_and_clips() {
    let image = render_vector();
    assert_eq!(image.size(), Size::new(32, 24));
    assert_eq!(image.pixel(0, 0), 0xff102040);
    assert_eq!(image.pixel(3, 3), 0xffff0000);
    let overlap = image.pixel(8, 6);
    let r = (overlap >> 16) & 255;
    let b = overlap & 255;
    assert!(
        (127..=128).contains(&r) && (127..=128).contains(&b),
        "{overlap:08x}"
    );
    assert_eq!(image.pixel(18, 2), 0xffff0000);
    assert_eq!(image.pixel(25, 2), 0xff00ff00);
    assert_eq!(image.pixel(18, 9), 0xff0000ff);
    // Nested exclusion restores the original clear color.
    assert_eq!(image.pixel(7, 17), 0xff102040);
    // Interior of outer clip, outside excluded region.
    assert_eq!(image.pixel(4, 18), 0xff00ff00);
    let rgba = image.converted(Format::Rgba8888Premultiplied);
    assert_eq!(rgba.bits().len(), 32 * 24 * 4);
    // Optional actual qualified GLES reference, exported by the independent
    // source-oracle fixture (not a CPU approximation).
    if let Some(path) = std::env::var_os("LAWN_VULKAN_GLES_ORACLE") {
        let expected = std::fs::read(path).unwrap();
        assert_eq!(expected.len(), rgba.bits().len());
        let max = expected
            .iter()
            .zip(rgba.bits())
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap();
        assert!(
            max <= 1,
            "actual GLES/Vulkan max observable channel difference {max}"
        );
        eprintln!("actual pixel comparison to canonical GLES: max={max}");
    }
    if let Some(path) = std::env::var_os("LAWN_VULKAN_EVIDENCE_DIR").map(std::path::PathBuf::from) {
        assert!(path.is_absolute());
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("vulkan-source-sdr.rgba"), rgba.bits()).unwrap();
        std::fs::write(
            path.join("vulkan-source-sdr.png"),
            image.encode_png().unwrap(),
        )
        .unwrap();
    }
}
#[test]
fn actual_vulkan_scene_node_and_target_completion_ownership() {
    let size = Size::new(12, 10);
    let (mut renderer, target) = setup(size);
    let scene = Scene::default();
    scene.set_size(size);
    let node = scene
        .root()
        .add_child(ColorNode::create(color(1., 0., 0., 1.), "real Vulkan node"))
        .unwrap();
    node.with(|n| n.set_geometry(Rect::new(3, 2, 5, 4)));
    assert!(renderer.begin_frame(target.clone()));
    renderer.clear(color(0., 0., 0., 1.));
    scene.root().render(&mut renderer);
    let mut pending = renderer.finish_frame().unwrap();
    // Even if the GPU has already physically finished, a previously
    // submitted target cannot be borrowed without checking its own proof.
    assert!(!renderer.begin_frame(target.clone()));
    pending.wait_for_completion().unwrap();
    assert!(renderer.begin_frame(target.clone()));
    // Dropping the *old completed handle* must never clear a later target's
    // busy claim. New recording is already active, then cancel safely.
    drop(pending);
    assert!(target.busy());
    renderer.clear(color(0., 0., 0., 1.));
    scene.root().render(&mut renderer);
    let pixels = renderer.finish_frame_readback().unwrap();
    assert!(!target.busy());
    assert_eq!(pixels.pixel(0, 0), 0xff000000);
    assert_eq!(pixels.pixel(4, 3), 0xffff0000);
}
#[test]
fn actual_vulkan_bgra_stride_and_unsupported_frame_fail_closed() {
    let size = Size::new(4, 2);
    let (mut renderer, target) = setup(size);
    assert!(renderer.begin_frame(target.clone()));
    renderer.clear(color(0., 0., 0., 1.));
    let texture = renderer
        .create_owned_texture(
            Size::new(2, 1),
            &[0, 0, 255, 0, 255, 0, 0, 0, 99, 88, 77, 66],
            12,
            PixelFormat::Bgrx8888,
        )
        .unwrap();
    renderer.draw_texture(texture.as_ref(), Rect::new(0, 0, 2, 1), 1.);
    let image = renderer.finish_frame_readback().unwrap();
    assert_eq!(image.pixel(0, 0), 0xffff0000);
    assert_eq!(image.pixel(1, 0), 0xff0000ff);
    assert!(renderer.begin_frame(target.clone()));
    renderer.clear(color(0., 0., 0., 1.));
    // Source GL preserves linear sampling if a texture cannot generate a
    // mip chain. Non-rendered uploads are outside the native mip admission,
    // so verify real unchanged fallback pixels rather than failing a frame.
    renderer.enable_trilinear_filtering(texture.as_ref());
    renderer.limit_mipmap_level(texture.as_ref(), 1);
    renderer.draw_texture(texture.as_ref(), Rect::new(0, 0, 2, 1), 1.);
    assert!(!renderer.frame_failed());
    let fallback = renderer.finish_frame_readback().unwrap();
    assert_eq!(fallback.bits(), image.bits());

    // A genuinely still unsupported operation must invalidate the whole
    // active frame, never publish a fake SDR interpretation of tagged HDR.
    use lawn_compositor::render::color_description::{
        ColorDescription, ColorPrimaries, ColorTransfer,
    };
    assert!(renderer.begin_frame(target.clone()));
    renderer
        .state_mut()
        .set_source_color_description(ColorDescription {
            primaries: ColorPrimaries::Bt2020,
            transfer: ColorTransfer::Pq,
            ..Default::default()
        });
    renderer.draw_texture(texture.as_ref(), Rect::new(0, 0, 2, 1), 1.);
    assert!(renderer.frame_failed());
    assert!(renderer.finish_frame().is_err());
    assert!(renderer.frame_failed());
    renderer
        .state_mut()
        .set_source_color_description(ColorDescription::default());
    assert!(renderer.begin_frame(target));
    renderer.clear(color(0., 1., 0., 1.));
    assert_eq!(
        renderer.finish_frame_readback().unwrap().pixel(0, 0),
        0xff00ff00
    );
}

#[test]
fn actual_vulkan_recorded_texture_versions_survive_update_and_inflight_submission() {
    let size = Size::new(4, 2);
    let (mut renderer, target) = setup(size);
    let texture = renderer
        .create_owned_texture(Size::new(1, 1), &[255, 0, 0, 255], 4, PixelFormat::Rgba8888)
        .unwrap();
    let damage = Region::from(Rect::from(Size::new(1, 1)));
    assert!(renderer.begin_frame(target.clone()));
    renderer.clear(color(0., 0., 0., 1.));
    renderer.draw_texture(texture.as_ref(), Rect::new(0, 0, 1, 1), 1.);
    assert!(renderer.update_owned_texture(
        texture.as_ref(),
        &[0, 0, 255, 255],
        4,
        PixelFormat::Rgba8888,
        &damage
    ));
    renderer.draw_texture(texture.as_ref(), Rect::new(1, 0, 1, 1), 1.);
    let image = renderer.finish_frame_readback().unwrap();
    assert_eq!(
        image.pixel(0, 0),
        0xffff0000,
        "first recorded draw preserves old pixels"
    );
    assert_eq!(
        image.pixel(1, 0),
        0xff0000ff,
        "later draw sees new texture version"
    );

    assert!(renderer.begin_frame(target.clone()));
    renderer.clear(color(0., 0., 0., 1.));
    renderer.draw_texture(texture.as_ref(), Rect::new(0, 0, 1, 1), 1.);
    let mut pending = renderer.finish_frame().unwrap();
    // Prior submission is still owned/unretired, regardless of how fast the
    // software GPU completes. A new upload cannot mutate its pinned image
    // or fabricate the old target's retirement.
    assert!(target.busy());
    assert!(renderer.update_owned_texture(
        texture.as_ref(),
        &[0, 255, 0, 255],
        4,
        PixelFormat::Rgba8888,
        &damage
    ));
    assert!(target.busy());
    pending.wait_for_completion().unwrap();
    assert!(!target.busy());
    assert!(renderer.begin_frame(target));
    renderer.clear(color(0., 0., 0., 1.));
    renderer.draw_texture(texture.as_ref(), Rect::new(0, 0, 1, 1), 1.);
    assert_eq!(
        renderer.finish_frame_readback().unwrap().pixel(0, 0),
        0xff00ff00
    );
}

#[test]
fn actual_vulkan_unproven_acquire_cannot_publish_partial_scene() {
    use lawn_compositor::render::sync_fence::SyncFence;
    let (mut renderer, target) = setup(Size::new(4, 4));
    assert!(renderer.begin_frame(target));
    assert!(renderer.wait_fence(&SyncFence::default()));
    renderer.clear(color(1., 0., 0., 1.));
    assert!(!renderer.wait_fence(&SyncFence::uncertain()));
    assert!(renderer.frame_failed());
    assert!(renderer.finish_frame().is_err());
}

#[test]
fn actual_vulkan_unsubmitted_pending_acquire_has_exact_retry_fence() {
    use lawn_compositor::render::sync_fence::SyncFence;
    let (mut renderer, target) = setup(Size::new(4, 4));
    let fd = rustix::event::eventfd(
        0,
        rustix::event::EventfdFlags::CLOEXEC | rustix::event::EventfdFlags::NONBLOCK,
    )
    .unwrap();
    let writer = fd.try_clone().unwrap();
    // The generic renderer wait contract also covers local timeline event
    // notifications. This fixture is not an external SYNC_FD import.
    let acquire = SyncFence::new(fd);
    assert!(renderer.begin_frame(target.clone()));
    renderer.clear(color(1., 0., 0., 1.));
    assert!(!renderer.wait_fence(&acquire));
    assert!(renderer.retryable_frame_failure());
    assert!(renderer.finish_frame().is_err());
    assert!(!target.busy());
    let pending = renderer.take_pending_acquires();
    assert_eq!(pending.len(), 1);
    assert!(!pending[0].is_signaled());
    assert_eq!(rustix::io::write(&writer, &1u64.to_ne_bytes()).unwrap(), 8);
    assert!(pending[0].is_signaled());
    assert!(renderer.begin_frame(target));
    assert!(renderer.wait_fence(&acquire));
    renderer.clear(color(0., 1., 0., 1.));
    let pixels = renderer.finish_frame_readback().unwrap();
    assert_eq!(pixels.pixel(2, 2), 0xff00ff00);
    assert!(!renderer.retryable_frame_failure());
    assert!(renderer.take_pending_acquires().is_empty());
}

#[test]
fn actual_vulkan_ordered_nested_versions_and_partial_repaint_preserve_pixels() {
    let size = Size::new(8, 4);
    let (mut renderer, target) = setup(size);
    let bounds = Rect::new(0, 0, 4, 4);
    let mut nested = None;
    assert!(renderer.begin_frame(target.clone()));
    renderer.clear(color(0., 0., 0., 1.));
    assert!(
        renderer.render_to_texture(&mut nested, bounds, Rect::default(), &mut |r| {
            r.fill_rect(bounds, color(1., 0., 0., 1.));
        })
    );
    assert!(renderer.can_reuse_texture(nested.as_deref().unwrap()));
    renderer.draw_texture(nested.as_deref().unwrap(), bounds, 1.);
    // Update a new texture version while the first draw still references
    // the original same-frame deferred GPU image. Outside partial scissor
    // the exact previous image is copied, not cleared or repainted.
    assert!(
        renderer.render_to_texture(&mut nested, bounds, Rect::new(1, 1, 2, 2), &mut |r| {
            r.fill_rect(bounds, color(0., 1., 0., 1.));
        })
    );
    renderer.draw_texture(nested.as_deref().unwrap(), Rect::new(4, 0, 4, 4), 1.);
    let image = renderer.finish_frame_readback().unwrap();
    for y in 0..4 {
        for x in 0..4 {
            assert_eq!(image.pixel(x, y), 0xffff0000);
            let expected = if (1..3).contains(&x) && (1..3).contains(&y) {
                0xff00ff00
            } else {
                0xffff0000
            };
            assert_eq!(image.pixel(x + 4, y), expected);
        }
    }
    // Prior GPU proof survives into another frame and a new partial version.
    assert!(renderer.begin_frame(target));
    assert!(
        renderer.render_to_texture(&mut nested, bounds, Rect::new(0, 0, 1, 1), &mut |r| {
            r.fill_rect(bounds, color(0., 0., 1., 1.));
        })
    );
    renderer.draw_texture(nested.as_deref().unwrap(), bounds, 1.);
    let image = renderer.finish_frame_readback().unwrap();
    assert_eq!(image.pixel(0, 0), 0xff0000ff);
    assert_eq!(image.pixel(1, 1), 0xff00ff00);
    assert_eq!(image.pixel(3, 3), 0xffff0000);
}
#[test]
fn actual_vulkan_fractional_nested_allocation_and_private_readback_restore_parent() {
    let size = Size::new(9, 9);
    let (mut renderer, target) = setup(size);
    let output = OutputRenderContext {
        logical_viewport: Rect::new(7, 11, 6, 6),
        native_target_size: size,
        native_content_rect: Rect::from(size),
        scale: 1.5,
        ..Default::default()
    };
    renderer.set_output_context(output.clone());
    assert!(renderer.begin_frame(target));
    renderer.clear(color(1., 0., 0., 1.));
    let mut texture = None;
    let bounds = Rect::new(8, 12, 3, 3);
    assert!(
        renderer.render_to_texture(&mut texture, bounds, Rect::default(), &mut |r| {
            assert_eq!(r.viewport_size(), Size::new(6, 6));
            r.fill_rect(bounds, color(0., 1., 0., 1.));
            // Private nested credential painting is intentionally not parent
            // visibility or presentation proof.
            r.state_mut().auth_ui_painted = true;
        })
    );
    assert_eq!(texture.as_deref().unwrap().size(), Size::new(6, 6));
    assert_eq!(renderer.state().output_context(), &output);
    assert!(!renderer.state().auth_ui_painted);
    let image = renderer.render_to_image(Size::new(3, 2), &mut |r| {
        r.fill_rect(Rect::new(0, 0, 3, 1), color(0., 0., 1., 1.));
        r.fill_rect(Rect::new(0, 1, 3, 1), color(1., 1., 0., 1.));
        r.state_mut().auth_ui_painted = true;
    });
    assert_eq!(image.size(), Size::new(3, 2));
    assert_eq!(image.pixel(1, 0), 0xff0000ff);
    assert_eq!(image.pixel(1, 1), 0xffffff00);
    compare_effect("fractional-nested-private-readback", &image);
    assert_eq!(renderer.state().output_context(), &output);
    assert!(!renderer.state().auth_ui_painted);
    renderer.draw_texture(texture.as_deref().unwrap(), bounds, 1.);
    let parent = renderer.finish_frame_readback().unwrap();
    assert_eq!(parent.pixel(0, 0), 0xffff0000);
    assert_eq!(parent.pixel(3, 3), 0xff00ff00);
    assert_eq!(parent.pixel(8, 8), 0xffff0000);
    compare_effect("fractional-nested", &parent);
}
#[test]
fn actual_vulkan_cancelled_nested_image_cannot_be_reused_or_published() {
    let (mut renderer, target) = setup(Size::new(4, 4));
    let bounds = Rect::new(0, 0, 4, 4);
    let mut texture = None;
    assert!(renderer.begin_frame(target.clone()));
    assert!(
        renderer.render_to_texture(&mut texture, bounds, Rect::default(), &mut |r| {
            r.fill_rect(bounds, color(1., 0., 0., 1.));
        })
    );
    renderer.cancel_frame();
    assert!(!renderer.can_reuse_texture(texture.as_deref().unwrap()));
    assert!(renderer.begin_frame(target.clone()));
    renderer.draw_texture(texture.as_deref().unwrap(), bounds, 1.);
    assert!(renderer.frame_failed());
    assert!(renderer.finish_frame().is_err());
    // Fresh actual pass, not a reused undefined stale version.
    assert!(renderer.begin_frame(target));
    assert!(
        renderer.render_to_texture(&mut texture, bounds, Rect::new(1, 1, 1, 1), &mut |r| {
            r.fill_rect(bounds, color(0., 1., 0., 1.));
        })
    );
    renderer.draw_texture(texture.as_deref().unwrap(), bounds, 1.);
    let image = renderer.finish_frame_readback().unwrap();
    assert_eq!(image.pixel(0, 0), 0xff00ff00);
    assert_eq!(image.pixel(3, 3), 0xff00ff00);
}
fn compare_effect(name: &str, image: &Bitmap<'static>) {
    let rgba = image.converted(Format::Rgba8888Premultiplied);
    if let Some(path) = std::env::var_os("LAWN_VULKAN_EVIDENCE_DIR").map(std::path::PathBuf::from) {
        assert!(path.is_absolute());
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join(format!("vulkan-{name}.rgba")), rgba.bits()).unwrap();
    }
    if let Some(path) =
        std::env::var_os("LAWN_VULKAN_GLES_EFFECTS_ORACLE_DIR").map(std::path::PathBuf::from)
    {
        let expected = std::fs::read(path.join(format!("{name}.rgba"))).unwrap();
        assert_eq!(expected.len(), rgba.bits().len());
        let max = expected
            .iter()
            .zip(rgba.bits())
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap();
        assert!(
            max <= 1,
            "{name}: actual GLES/Vulkan max observable channel difference {max}"
        );
        eprintln!("{name}: actual source GLES/Vulkan max={max}");
    }
}
#[test]
fn actual_vulkan_source_crossfade_two_premultiplied_images() {
    let (mut renderer, target) = setup(Size::new(32, 24));
    let from = renderer
        .create_owned_texture(
            Size::new(2, 2),
            &[255, 0, 0, 255, 0, 128, 0, 128, 0, 0, 255, 255, 0, 0, 0, 0],
            8,
            PixelFormat::Rgba8888,
        )
        .unwrap();
    let to = renderer
        .create_owned_texture(
            Size::new(2, 2),
            &[
                0, 0, 0, 0, 128, 0, 128, 128, 0, 255, 255, 255, 100, 100, 0, 128,
            ],
            8,
            PixelFormat::Rgba8888,
        )
        .unwrap();
    for (name, clear) in [
        (
            "crossfade-over",
            color(16. / 255., 32. / 255., 64. / 255., 1.),
        ),
        ("crossfade-copy", color(0., 0., 0., 0.)),
    ] {
        assert!(renderer.begin_frame(target.clone()));
        renderer.clear(clear);
        renderer.draw_cross_fade(
            from.as_ref(),
            RectF::new(3., 2., 14., 10.),
            to.as_ref(),
            RectF::new(11., 6., 15., 12.),
            0.4,
            0.75,
        );
        let image = renderer.finish_frame_readback().unwrap();
        let outside = if clear.a == 0. { 0 } else { 0xff102040 };
        assert_eq!(image.pixel(0, 0), outside);
        assert_ne!(image.pixel(4, 3), outside);
        assert_ne!(image.pixel(23, 16), outside);
        // Source-over on transparent is the same premultiplied color as
        // source copy; the independent GLES oracle uses an actual copy pass.
        compare_effect(name, &image);
    }
}
#[test]
fn actual_vulkan_source_shadow_odd_extent_gaussian_outer_subtraction() {
    use lawn_compositor::render::renderer::ShadowLobe;
    use lawn_toolkit::base::geometry::Point;
    let size = Size::new(13, 9);
    let (mut renderer, target) = setup(size);
    assert!(renderer.begin_frame(target));
    renderer.clear(color(0., 0., 0., 0.));
    let shadow = renderer
        .render_shadow(
            size,
            &[
                ShadowLobe {
                    sigma: 1.5,
                    offset: Point::new(-2, 1),
                    opacity: 0.6,
                },
                ShadowLobe {
                    sigma: 10.,
                    offset: Point::new(1, -2),
                    opacity: 0.4,
                },
            ],
            &mut |r| {
                for y in 1..6 {
                    for x in 3..9 {
                        if x == 3 && y == 1 {
                            continue;
                        }
                        let alpha = if x == 3 || y == 5 { 128. / 255. } else { 1. };
                        r.fill_rect(Rect::new(x, y, 1, 1), color(0., 0., 0., alpha));
                    }
                }
            },
        )
        .unwrap();
    assert_eq!(shadow.size(), size);
    renderer.draw_texture(shadow.as_ref(), Rect::from(size), 1.);
    let image = renderer.finish_frame_readback().unwrap();
    assert_eq!(image.pixel(5, 3), 0, "opaque caster subtraction");
    assert_ne!(image.pixel(2, 5), 0, "outer Gaussian shadow");
    let rgba = image.converted(Format::Rgba8888Premultiplied);
    assert!(rgba.bits().chunks_exact(4).all(|p| p[..3] == [0, 0, 0]));
    compare_effect("shadow-final", &image);
}

fn paint_prefix(renderer: &mut VulkanRenderer) {
    renderer.clear(color(16. / 255., 32. / 255., 64. / 255., 1.));
    renderer.fill_rect(Rect::new(0, 0, 13, 12), color(1., 0., 0., 1.));
    renderer.fill_rect(Rect::new(10, 8, 12, 10), color(0., 1., 0., 0.5));
    renderer.fill_rect(Rect::new(20, 0, 12, 8), color(0., 0., 1., 1.));
}
fn check_prefix_result(image: &Bitmap<'static>) {
    assert_eq!(image.size(), Size::new(32, 24));
    assert_eq!(image.pixel(0, 0), 0xffff0000);
    assert_eq!(image.pixel(31, 0), 0xff0000ff);
    assert_eq!(image.pixel(31, 23), 0xff102040);
    for y in 10..13 {
        for x in 12..15 {
            assert_eq!(image.pixel(x, y), 0xffff00ff);
        }
    }
    assert_eq!(image.pixel(4, 10), 0xffff0000);
}
#[test]
fn actual_vulkan_root_prefix_plain_blur_and_glass_store_load() {
    use lawn_compositor::render::glass::GlassParams;
    use lawn_toolkit::ui::path::Path;
    let size = Size::new(32, 24);
    let (mut renderer, target) = setup(size);
    let bounds = Rect::new(5, 4, 22, 16);
    let plain = GlassParams {
        plain_sigma: 3.,
        fill_tint: [0.08, 0.04, 0.02, 0.10],
        opacity: 0.8,
        ..Default::default()
    };
    let glass = GlassParams {
        enabled: true,
        opacity: 0.8,
        ..Default::default()
    };
    for (name, material) in [("prefix-plain-final", plain), ("prefix-glass-final", glass)] {
        assert!(renderer.begin_frame(target.clone()));
        paint_prefix(&mut renderer);
        renderer.draw_background_blur(bounds, 4, Rect::from(size), &material, &Path::new(), 0);
        // This foreground must not be present in the sampled source prefix.
        renderer.fill_rect(Rect::new(12, 10, 3, 3), color(1., 0., 1., 1.));
        let image = renderer.finish_frame_readback().unwrap();
        check_prefix_result(&image);
        assert_ne!(image.pixel(8, 8), 0xffff0000);
        compare_effect(name, &image);
    }
}
#[test]
fn actual_vulkan_root_prefix_items_aura_frost_and_foreground() {
    use lawn_compositor::render::glass::{BackdropItem, GlassParams};
    let size = Size::new(32, 24);
    let (mut renderer, target) = setup(size);
    let material = GlassParams {
        enabled: true,
        opacity: 0.8,
        aura_sigma: 7.,
        aura_spread: 3.,
        aura_tint: [0.3, 0.15, 0.1, 0.25],
        aura_opacity: 0.75,
        aura_joined: false,
        items_read_aura: true,
        ..Default::default()
    };
    let items = [
        BackdropItem {
            rect: RectF::new(7., 6., 8., 9.),
            radius: 3.,
            opacity: 0.9,
            ..Default::default()
        },
        BackdropItem {
            rect: RectF::new(16., 9., 8., 8.),
            radius: 4.,
            opacity: 0.55,
            circular: true,
            clip: RectF::new(17., 10., 6., 6.),
            ..Default::default()
        },
    ];
    assert!(renderer.begin_frame(target));
    paint_prefix(&mut renderer);
    renderer.draw_background_blur_items(
        Rect::new(5, 4, 22, 16),
        &items,
        Rect::from(size),
        &material,
        0,
    );
    renderer.fill_rect(Rect::new(12, 10, 3, 3), color(1., 0., 1., 1.));
    let image = renderer.finish_frame_readback().unwrap();
    check_prefix_result(&image);
    assert_ne!(image.pixel(9, 8), 0xffff0000);
    compare_effect("prefix-frost-final", &image);
}
#[test]
fn actual_vulkan_root_custom_backdrop_shape() {
    use lawn_compositor::render::glass::GlassParams;
    use lawn_toolkit::ui::path::Path;
    let size = Size::new(32, 24);
    let (mut renderer, target) = setup(size);
    let bounds = Rect::new(5, 4, 22, 16);
    let mut ellipse = Path::new();
    ellipse.add_ellipse(RectF::from(bounds).into());
    let material = GlassParams {
        plain_sigma: 3.,
        ..Default::default()
    };
    assert!(renderer.begin_frame(target.clone()));
    paint_prefix(&mut renderer);
    let original = renderer.finish_frame_readback().unwrap();
    assert!(renderer.begin_frame(target.clone()));
    paint_prefix(&mut renderer);
    renderer.draw_background_blur(bounds, 0, Rect::from(size), &material, &ellipse, 0);
    let image = renderer.finish_frame_readback().unwrap();
    // Corner outside the actual custom mask is unchanged; interior differs.
    assert_eq!(image.pixel(5, 4), original.pixel(5, 4));
    assert_ne!(image.pixel(10, 10), original.pixel(10, 10));
}

#[test]
fn actual_vulkan_sdr_tint_full_attachment_preserves_alpha_and_clips() {
    use lawn_compositor::render::color_transform::ColorTransform;
    let size = Size::new(9, 9);
    let gains = ColorTransform {
        red: 0.5,
        green: 0.75,
        blue: 0.25,
    };
    for clipped in [false, true] {
        let (mut renderer, target) = setup(size);
        // Inset native content for the un-clipped case demonstrates that
        // the tint also reaches pixels outside the logical viewport.
        if !clipped {
            renderer.set_output_context(OutputRenderContext {
                logical_viewport: Rect::new(0, 0, 7, 7),
                native_content_rect: Rect::new(1, 1, 7, 7),
                native_target_size: size,
                ..Default::default()
            });
        }
        assert!(renderer.begin_frame(target));
        renderer.clear(color(64. / 255., 128. / 255., 192. / 255., 0.5));
        renderer.fill_rect(
            if clipped {
                Rect::new(1, 1, 3, 3)
            } else {
                Rect::new(0, 0, 3, 3)
            },
            color(0.8, 0.4, 0.2, 1.),
        );
        set_continuous_corners(true);
        if clipped {
            renderer.push_rounded_clip(shape(1, 1, 7, 7, 2.));
        }
        renderer.tint_frame(gains);
        if clipped {
            renderer.pop_rounded_clip();
        }
        assert!(!renderer.frame_failed());
        let image = renderer.finish_frame_readback().unwrap();
        compare_effect(
            if clipped {
                "tint-clipped"
            } else {
                "tint-final"
            },
            &image,
        );
        let rgba = image.converted(Format::Rgba8888Premultiplied);
        let at = |x: usize, y: usize| &rgba.bits()[(y * 9 + x) * 4..(y * 9 + x + 1) * 4];
        assert_eq!(at(8, 8)[3], 128);
        assert_eq!(at(2, 2)[3], 255);
        assert_eq!(
            at(8, 8),
            if clipped {
                &[0, 0, 0, 128]
            } else {
                &[32, 96, 48, 128]
            }
        );
        assert!(
            at(2, 2)
                .iter()
                .zip([102_u8, 76, 13, 255])
                .all(|(a, b)| a.abs_diff(b) <= 1)
        );
    }
    // A subsequent ordinary draw must use the original content viewport,
    // not the full native viewport from the tint command.
    let (mut renderer, target) = setup(size);
    renderer.set_output_context(OutputRenderContext {
        logical_viewport: Rect::new(0, 0, 7, 7),
        native_content_rect: Rect::new(1, 1, 7, 7),
        native_target_size: size,
        ..Default::default()
    });
    assert!(renderer.begin_frame(target));
    renderer.clear(color(1., 1., 1., 1.));
    renderer.tint_frame(gains);
    renderer.fill_rect(Rect::new(0, 0, 1, 1), color(1., 0., 0., 1.));
    let image = renderer.finish_frame_readback().unwrap();
    assert_eq!(image.pixel(1, 1), 0xffff0000);
    assert_ne!(image.pixel(0, 0), 0xffff0000);
}

fn plain_prefix_material() -> lawn_compositor::render::glass::GlassParams {
    lawn_compositor::render::glass::GlassParams {
        plain_sigma: 3.,
        fill_tint: [0.08, 0.04, 0.02, 0.10],
        opacity: 0.8,
        ..Default::default()
    }
}
#[test]
fn actual_vulkan_nested_backdrop_reads_all_suspended_ancestor_prefixes() {
    use lawn_toolkit::ui::path::Path;
    let size = Size::new(32, 24);
    let (mut renderer, target) = setup(size);
    let bounds = Rect::new(5, 4, 22, 16);
    let glass = plain_prefix_material();
    let mut results = Vec::new();
    for depth in [1, 2] {
        assert!(renderer.begin_frame(target.clone()));
        paint_prefix(&mut renderer);
        let mut child = None;
        let mut paint_child = |r: &mut dyn Renderer| {
            r.fill_rect(Rect::new(8, 6, 7, 5), color(0., 0., 1., 0.5));
            r.draw_background_blur(bounds, 4, bounds, &glass, &Path::new(), 0);
        };
        assert!(
            renderer.render_to_texture(&mut child, bounds, Rect::default(), &mut |r| {
                if depth == 1 {
                    paint_child(r);
                } else {
                    // Add a transparent intermediate real ancestor; the root,
                    // outer and inner source prefixes must remain in order.
                    let mut inner = None;
                    assert!(r.render_to_texture(
                        &mut inner,
                        bounds,
                        Rect::default(),
                        &mut paint_child
                    ));
                    r.draw_texture(inner.as_deref().unwrap(), bounds, 1.);
                }
            })
        );
        renderer.draw_texture(child.as_deref().unwrap(), bounds, 1.);
        renderer.fill_rect(Rect::new(12, 10, 3, 3), color(1., 0., 1., 1.));
        let image = renderer.finish_frame_readback().unwrap();
        check_prefix_result(&image);
        compare_effect("prefix-nested-final", &image);
        results.push(image.converted(Format::Rgba8888Premultiplied));
    }
    assert_eq!(
        results[0].bits(),
        results[1].bits(),
        "transparent intermediate ancestor does not replace root prefix"
    );
}
#[test]
fn actual_vulkan_rotated_root_backdrop_upright_source_copy_and_material() {
    use lawn_toolkit::ui::path::Path;
    let size = Size::new(24, 32);
    let (mut renderer, target) = setup(size);
    let output = OutputRenderContext {
        transform: 1,
        logical_viewport: Rect::new(0, 0, 32, 24),
        native_target_size: size,
        native_content_rect: Rect::from(size),
        ..Default::default()
    };
    renderer.set_output_context(output);
    assert!(renderer.begin_frame(target));
    paint_prefix(&mut renderer);
    renderer.draw_background_blur(
        Rect::new(5, 4, 22, 16),
        4,
        Rect::new(0, 0, 32, 24),
        &plain_prefix_material(),
        &Path::new(),
        0,
    );
    renderer.fill_rect(Rect::new(12, 10, 3, 3), color(1., 0., 1., 1.));
    let image = renderer.finish_frame_readback().unwrap();
    assert_eq!(image.size(), size);
    assert_eq!(image.pixel(0, 31), 0xffff0000);
    assert_eq!(image.pixel(0, 0), 0xff0000ff);
    assert_eq!(image.pixel(23, 0), 0xff102040);
    for y in 17..20 {
        for x in 10..13 {
            assert_eq!(image.pixel(x, y), 0xffff00ff);
        }
    }
    compare_effect("prefix-rotated-final", &image);
}

#[test]
fn actual_vulkan_texture_mesh_deformation_rotation_and_source_genie() {
    use lawn_compositor::scene::genie::{GenieSetup, genie_frame};
    use lawn_toolkit::base::geometry::PointF;
    let texels = [
        255, 0, 0, 255, 0, 128, 0, 128, 0, 0, 255, 255, 255, 255, 0, 255, 0, 64, 64, 128, 160, 80,
        0, 200, 0, 0, 0, 0, 30, 80, 160, 200, 160, 0, 160, 160, 10, 30, 80, 100, 0, 180, 120, 200,
        255, 255, 255, 255,
    ];
    let points = [
        (2., 2.5),
        (10., 2.5),
        (18., 3.25),
        (28., 2.5),
        (3.5, 9.5),
        (12., 9.5),
        (19.5, 10.25),
        (26., 8.5),
        (8., 18.5),
        (14., 18.5),
        (20., 17.25),
        (23., 20.),
    ]
    .map(|(x, y)| PointF::new(x, y));
    let frame = genie_frame(
        &GenieSetup {
            frame: RectF::new(3., 2., 22., 14.),
            drawn: RectF::new(3., 2., 22., 14.),
            icon: RectF::new(18., 20., 4., 3.),
            screen: RectF::new(0., 0., 32., 24.),
            dock: RectF::new(0., 20., 32., 4.),
            duration_ms: 490.,
            grid_resolution: 4.,
            ..Default::default()
        },
        250.,
    );
    assert_eq!((frame.columns, frame.rows), (6, 4));
    for (name, turn) in [("grid-deformed", 0), ("grid-rotated", 1), ("grid-genie", 0)] {
        let size = if turn == 0 {
            Size::new(32, 24)
        } else {
            Size::new(24, 32)
        };
        let (mut renderer, target) = setup(size);
        renderer.set_output_context(OutputRenderContext {
            logical_viewport: Rect::new(0, 0, 32, 24),
            native_content_rect: Rect::from(size),
            native_target_size: size,
            transform: turn,
            ..Default::default()
        });
        assert!(renderer.begin_frame(target));
        renderer.clear(color(16. / 255., 32. / 255., 64. / 255., 1.));
        let texture = renderer
            .create_owned_texture(Size::new(4, 3), &texels, 16, PixelFormat::Rgba8888)
            .unwrap();
        set_continuous_corners(true);
        if name == "grid-genie" {
            renderer.push_rounded_clip(RoundedShape {
                bounds: frame.clip.unwrap(),
                ..Default::default()
            });
            renderer.draw_texture_grid(
                texture.as_ref(),
                &frame.points,
                frame.columns,
                frame.rows,
                0.7,
            );
        } else {
            renderer.push_rounded_clip(shape(2, 2, 27, 20, 3.));
            renderer.draw_texture_grid(texture.as_ref(), &points, 3, 2, 0.7);
        }
        renderer.pop_rounded_clip();
        drop(texture);
        assert!(!renderer.frame_failed());
        let image = renderer.finish_frame_readback().unwrap();
        assert_eq!(image.size(), size);
        assert_eq!(image.pixel(0, 0), 0xff102040);
        compare_effect(name, &image);
    }
    // Real maximum source Genie grid does not consume 16,384 draw descriptors.
    // The next quad must use the exact first/count after its variable vertices.
    let size = Size::new(32, 24);
    let (mut renderer, target) = setup(size);
    assert!(renderer.begin_frame(target));
    renderer.clear(color(0., 0., 0., 1.));
    let texture = renderer
        .create_owned_texture(Size::new(1, 1), &[255, 0, 0, 255], 4, PixelFormat::Rgba8888)
        .unwrap();
    let grid: Vec<_> = (0..=128)
        .flat_map(|r| (0..=128).map(move |c| PointF::new(c as f64 / 4., r as f64 * 24. / 128.)))
        .collect();
    renderer.draw_texture_grid(texture.as_ref(), &grid, 128, 128, 1.);
    renderer.fill_rect(Rect::new(1, 1, 3, 3), color(0., 1., 0., 1.));
    let image = renderer.finish_frame_readback().unwrap();
    assert_eq!(image.pixel(0, 0), 0xffff0000);
    assert_eq!(image.pixel(2, 2), 0xff00ff00);
}

// Exact independent source GLES mip oracle (RGBA premultiplied odd extent).
fn mip_pixels(rotated_channels: bool) -> Vec<u8> {
    let mut pixels = Vec::new();
    for y in 0..13_u32 {
        for x in 0..17_u32 {
            let a = 64 + (x * 17 + y * 29) % 192;
            let rgb = [
                ((x * 43 + y * 7) % 256) * a / 255,
                ((x * 11 + y * 53) % 256) * a / 255,
                if (x + y) % 2 != 0 { a } else { 20 * a / 255 },
            ];
            let rgb = if rotated_channels {
                [rgb[2], rgb[0], rgb[1]]
            } else {
                rgb
            };
            pixels.extend([rgb[0] as u8, rgb[1] as u8, rgb[2] as u8, a as u8]);
        }
    }
    pixels
}
fn mip_rendered_source(
    renderer: &mut VulkanRenderer,
    result: &mut Option<Box<dyn lawn_compositor::render::texture::Texture>>,
    bounds: Rect,
    rotated_channels: bool,
) {
    let pixels = mip_pixels(rotated_channels);
    let input = renderer
        .create_owned_texture(Size::new(17, 13), &pixels, 17 * 4, PixelFormat::Rgba8888)
        .unwrap();
    assert!(
        renderer.render_to_texture(result, bounds, Rect::default(), &mut |r| {
            r.draw_texture_f(input.as_ref(), RectF::from(bounds), 1.);
        })
    );
}
fn mip_clear(renderer: &mut VulkanRenderer) {
    renderer.clear(color(16. / 255., 32. / 255., 64. / 255., 1.));
}
fn mip_draw(
    renderer: &mut VulkanRenderer,
    texture: &dyn lawn_compositor::render::texture::Texture,
    x: i32,
    y: i32,
) {
    renderer.draw_texture_f(texture, RectF::from(Rect::new(x, y, 5, 4)), 0.8);
}
#[test]
fn actual_vulkan_odd_mipmap_lod_and_immutable_ordered_versions_and_private_snapshot() {
    use lawn_compositor::render::{
        presentation::{PresentationResult, PresentationSubmission},
        renderer::AnimationSnapshotRequest,
    };
    use std::{cell::RefCell, rc::Rc};
    let size = Size::new(32, 24);
    let bounds = Rect::new(0, 0, 17, 13);
    let (mut renderer, target) = setup(size);
    let mut texture = None;
    let mut values = Vec::new();
    for (name, level) in [
        ("mipmap-draw-linear", None),
        ("mipmap-draw-lod0", Some(0)),
        ("mipmap-draw-lod1", Some(1)),
        ("mipmap-draw-unlimited", Some(-1)),
    ] {
        assert!(renderer.begin_frame(target.clone()));
        mip_clear(&mut renderer);
        if texture.is_none() {
            mip_rendered_source(&mut renderer, &mut texture, bounds, false);
        }
        let texture = texture.as_deref().unwrap();
        if let Some(level) = level {
            renderer.enable_trilinear_filtering(texture);
            renderer.limit_mipmap_level(texture, level);
        }
        mip_draw(&mut renderer, texture, 2, 2);
        renderer.draw_texture_f(texture, RectF::from(Rect::new(9, 2, 17, 13)), 0.8);
        assert!(!renderer.frame_failed());
        let image = renderer.finish_frame_readback().unwrap();
        compare_effect(name, &image);
        values.push(image.converted(Format::Rgba8888Premultiplied));
    }
    assert_eq!(
        values[0].bits(),
        values[1].bits(),
        "source base-equivalent max LOD zero"
    );
    assert_ne!(
        values[1].bits(),
        values[2].bits(),
        "actual LOD1 changes minification"
    );
    assert_ne!(
        values[2].bits(),
        values[3].bits(),
        "actual unlimited trilinear selection differs"
    );

    // A fresh texture has a pending local base producer and pending mip chain
    // in this issuing graph. Distinct LODs must be snapshotted per draw, and
    // later wrapper replacement must not alter earlier recorded versions.
    assert!(renderer.begin_frame(target));
    mip_clear(&mut renderer);
    renderer.state_mut().presentation_submission = Some(PresentationSubmission::default());
    mip_rendered_source(&mut renderer, &mut texture, bounds, false);
    let old = texture.as_deref().unwrap();
    renderer.enable_trilinear_filtering(old);
    for (x, lod) in [(2, 0), (10, 1), (18, -1)] {
        renderer.limit_mipmap_level(old, lod);
        mip_draw(&mut renderer, old, x, 2);
    }
    renderer.limit_mipmap_level(old, 1);
    set_continuous_corners(true);
    let mut private = Vec::new();
    for (name, radius) in [
        ("mipmap-private-lod1", 1.),
        ("mipmap-private-lod1-square", 0.),
    ] {
        let result: Rc<RefCell<Option<Bitmap<'static>>>> = Rc::new(RefCell::new(None));
        let snapshot = renderer
            .snapshot_animation_texture(
                old,
                AnimationSnapshotRequest {
                    size: Size::new(5, 4),
                    target: RectF::from(Rect::new(0, 0, 5, 4)),
                    body: shape(0, 0, 5, 4, radius),
                    landing: false,
                },
                Rc::new({
                    let result = result.clone();
                    move |bitmap| {
                        assert!(result.borrow().is_none());
                        result.replace(Some(Bitmap::copy_of(
                            bitmap.bits(),
                            bitmap.width(),
                            bitmap.height(),
                            bitmap.stride(),
                            bitmap.format(),
                        )));
                        true
                    }
                }),
            )
            .expect("actual root-owned mip snapshot");
        assert!(snapshot.immediate.is_none() && snapshot.landing.is_none());
        private.push((name, result));
    }
    renderer.limit_mipmap_level(old, -1);
    mip_rendered_source(&mut renderer, &mut texture, bounds, true);
    let new = texture.as_deref().unwrap();
    mip_draw(&mut renderer, new, 2, 10); // newly rendered version is linear
    renderer.enable_trilinear_filtering(new);
    renderer.limit_mipmap_level(new, -1);
    mip_draw(&mut renderer, new, 10, 10);
    renderer.limit_mipmap_level(new, 0);
    mip_draw(&mut renderer, new, 18, 10);
    drop(texture);
    assert!(!renderer.frame_failed());
    let final_image = renderer.finish_frame_readback().unwrap();
    compare_effect("mipmap-ordered-versions", &final_image);
    assert!(private.iter().all(|(_, image)| image.borrow().is_none()));
    // Actual local GPU submission plus explicitly modeled presentation
    // acknowledgment, not a fake physical KMS event.
    renderer
        .state_mut()
        .presentation_submission
        .take()
        .unwrap()
        .complete(PresentationResult {
            presented: true,
            nanoseconds: 1,
            ..Default::default()
        });
    for (name, image) in private {
        let image = image.borrow();
        compare_effect(
            name,
            image.as_ref().expect("matching actual snapshot proof"),
        );
    }
}
#[test]
fn actual_vulkan_fractional_rendered_mipmap_content_mapping() {
    let size = Size::new(27, 21);
    let (mut renderer, target) = setup(size);
    renderer.set_output_context(OutputRenderContext {
        logical_viewport: Rect::new(0, 0, 18, 14),
        native_target_size: size,
        native_content_rect: Rect::from(size),
        scale: 1.5,
        ..Default::default()
    });
    assert!(renderer.begin_frame(target));
    mip_clear(&mut renderer);
    let mut source = None;
    mip_rendered_source(&mut renderer, &mut source, Rect::new(1, 1, 11, 8), false);
    let source = source.as_deref().unwrap();
    assert_eq!(source.size(), Size::new(18, 13));
    renderer.enable_trilinear_filtering(source);
    for (x, y, lod) in [(1, 1, 0), (7, 1, 1), (1, 7, -1)] {
        renderer.limit_mipmap_level(source, lod);
        mip_draw(&mut renderer, source, x, y);
    }
    assert!(!renderer.frame_failed());
    let image = renderer.finish_frame_readback().unwrap();
    compare_effect("mipmap-fractional-final", &image);
}

/// Actual production GLES renderer, not only its fragment program. These
/// parity cases run the same Renderer operations through both real backends.
#[allow(unsafe_code)]
fn visual_gles(
    output: &OutputRenderContext,
    paint: &impl Fn(&mut dyn Renderer),
) -> Bitmap<'static> {
    use glow::HasContext;
    use lawn_compositor::render::{
        egl_context::EglContext, egl_render_target::EglRenderTarget, egl_renderer::EglRenderer,
    };
    use std::{cell::RefCell, rc::Rc};
    let size = output.native_target_size;
    let context = EglContext::create_surfaceless(8).expect("actual GLES software source");
    let target = Rc::new(RefCell::new(
        EglRenderTarget::create_pbuffer(&context, size).unwrap(),
    ));
    let mut renderer = EglRenderer::new(context.clone());
    renderer.set_output_context(output.clone());
    assert!(renderer.begin_frame(target));
    paint(&mut renderer);
    assert!(!renderer.frame_failed(), "source GLES frame rejected");
    let mut result = Bitmap::new(size.width, size.height, Format::Rgba8888Premultiplied);
    let gl = context.gl().expect("live source GLES context");
    // SAFETY: active privately owned pbuffer, exact sized CPU bitmap.
    unsafe {
        gl.read_pixels(
            0,
            0,
            size.width,
            size.height,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelPackData::Slice(Some(result.bits_mut())),
        );
        assert_eq!(gl.get_error(), glow::NO_ERROR);
    }
    renderer.cancel_frame();
    result.mirrored(false, true)
}
fn visual_vulkan(
    output: &OutputRenderContext,
    paint: &impl Fn(&mut dyn Renderer),
) -> Bitmap<'static> {
    let (mut renderer, target) = setup(output.native_target_size);
    renderer.set_output_context(output.clone());
    assert!(renderer.begin_frame(target));
    paint(&mut renderer);
    assert!(!renderer.frame_failed(), "{:?}", renderer.failure());
    renderer
        .finish_frame_readback()
        .unwrap()
        .converted(Format::Rgba8888Premultiplied)
}
fn visual_compare(
    name: &str,
    output: &OutputRenderContext,
    baseline: &impl Fn(&mut dyn Renderer),
    effect: &impl Fn(&mut dyn Renderer),
) {
    let source = visual_gles(output, effect);
    let actual = visual_vulkan(output, effect);
    let before = visual_gles(output, baseline);
    // Preserve all three actual outputs before assessing effect coverage or
    // parity, including a silently omitted/blank/fallback effect.
    if let Some(path) = std::env::var_os("LAWN_VULKAN_EVIDENCE_DIR").map(std::path::PathBuf::from) {
        assert!(path.is_absolute());
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join(format!("gles-visual-{name}.rgba")), source.bits()).unwrap();
        std::fs::write(
            path.join(format!("vulkan-visual-{name}.rgba")),
            actual.bits(),
        )
        .unwrap();
        std::fs::write(
            path.join(format!("gles-baseline-visual-{name}.rgba")),
            before.bits(),
        )
        .unwrap();
    }
    assert_eq!(source.size(), output.native_target_size);
    assert_eq!(source.size(), actual.size());
    assert_eq!(source.size(), before.size());
    assert_eq!(source.bits().len(), actual.bits().len());
    assert_eq!(source.bits().len(), before.bits().len());
    // A blank/fallback or silently omitted effect is not a passing match.
    let changed = source
        .bits()
        .chunks_exact(4)
        .zip(before.bits().chunks_exact(4))
        .filter(|(a, b)| a != b)
        .count();
    assert!(
        changed > 40,
        "{name}: source effect changed only {changed} pixels"
    );
    let (at, worst) = source
        .bits()
        .iter()
        .zip(actual.bits())
        .enumerate()
        .map(|(i, (a, b))| (i, a.abs_diff(*b)))
        .max_by_key(|(_, diff)| *diff)
        .unwrap();
    let width = source.size().width as usize;
    assert!(
        worst <= 1,
        "{name}: source GLES/Vulkan max {worst} at ({},{}) channel {} (GLES {}, Vulkan {}), {changed} actual source changed pixels",
        (at / 4) % width,
        (at / 4) / width,
        at % 4,
        source.bits()[at],
        actual.bits()[at],
    );
    eprintln!("{name}: source GLES/Vulkan max={worst}, source changed={changed}");
}
fn visual_pattern(renderer: &mut dyn Renderer, viewport: Rect) {
    let origin = viewport.top_left();
    renderer.clear(color(16. / 255., 32. / 255., 64. / 255., 1.));
    for (geometry, rgba) in [
        (Rect::new(0, 0, 24, 18), color(0.9, 0.15, 0.2, 1.)),
        (Rect::new(18, 12, 26, 22), color(0.1, 0.85, 0.25, 0.6)),
        (Rect::new(35, 0, 29, 15), color(0.15, 0.2, 1., 1.)),
        (Rect::new(0, 31, 64, 17), color(0.8, 0.7, 0.1, 0.75)),
    ] {
        renderer.fill_rect(geometry.translated(origin.x, origin.y), rgba);
    }
}
#[test]
fn actual_vulkan_visual_reflective_glass_custom_shape_against_production_gles() {
    use lawn_compositor::render::glass::{GlassParams, GlassRim};
    use lawn_toolkit::ui::path::Path;
    set_continuous_corners(true);
    let output = context(Size::new(64, 48));
    let mut custom = Path::new();
    // A source-shaped material extends beyond its actual refracting lens;
    // the original path rasterization and separate lens coordinates matter.
    custom.add_ellipse(RectF::new(7., 7., 32., 25.).into());
    let material = GlassParams {
        enabled: true,
        blur_sigma: 1.2,
        bevel: 5.,
        depth: 8.,
        ior: 1.4,
        profile: 2.5,
        displacement: 6.,
        chroma: 0.1,
        light_angle: 110.,
        specular_intensity: 0.2,
        shininess: 12.,
        sheen: 0.15,
        ambient_occlusion: 0.15,
        ambient_occlusion_radius: 2.,
        saturation: 1.15,
        rim: 0.4,
        rim_style: GlassRim::Reflection,
        tint_red: 0.8,
        tint_green: 0.85,
        tint_blue: 0.92,
        tint_alpha: 0.25,
        opacity: 0.85,
        sample_reach: 12.,
        ..Default::default()
    };
    let baseline = |r: &mut dyn Renderer| visual_pattern(r, output.logical_viewport);
    let effect = |r: &mut dyn Renderer| {
        baseline(r);
        r.push_rounded_clip(shape(5, 5, 43, 33, 5.));
        r.draw_background_blur(
            Rect::new(9, 9, 26, 20),
            4,
            output.logical_viewport,
            &material,
            &custom,
            0,
        );
        r.pop_rounded_clip();
    };
    visual_compare("reflective-shaped-glass", &output, &baseline, &effect);
}
#[test]
fn actual_vulkan_visual_cropped_fractional_blur_reverse_rotations_against_production_gles() {
    use lawn_compositor::render::glass::GlassParams;
    use lawn_toolkit::ui::path::Path;
    set_continuous_corners(true);
    for (turn, size) in [(2, Size::new(96, 72)), (3, Size::new(72, 96))] {
        let output = OutputRenderContext {
            logical_viewport: Rect::new(-8, -6, 64, 48),
            native_content_rect: Rect::from(size),
            native_target_size: size,
            scale: 1.5,
            transform: turn,
            ..Default::default()
        };
        let baseline = |r: &mut dyn Renderer| visual_pattern(r, output.logical_viewport);
        let effect = |r: &mut dyn Renderer| {
            baseline(r);
            // Small asymmetric crop (not the full root capture) and a
            // fractional physical halo at a negative logical origin.
            r.draw_background_blur(
                Rect::new(13, 7, 15, 11),
                3,
                Rect::new(12, 6, 16, 13),
                &GlassParams {
                    plain_sigma: 3.,
                    fill_tint: [0.04, 0.08, 0.02, 0.12],
                    opacity: 0.83,
                    ..Default::default()
                },
                &Path::new(),
                0,
            );
        };
        visual_compare(
            if turn == 2 {
                "fractional-crop-turn2"
            } else {
                "fractional-crop-turn3"
            },
            &output,
            &baseline,
            &effect,
        );
    }
}
#[test]
fn actual_vulkan_visual_fractional_outline_excluded_ancestor_against_production_gles() {
    set_continuous_corners(true);
    let size = Size::new(96, 72);
    let output = OutputRenderContext {
        logical_viewport: Rect::new(-8, -6, 64, 48),
        native_content_rect: Rect::from(size),
        native_target_size: size,
        scale: 1.5,
        ..Default::default()
    };
    let baseline = |r: &mut dyn Renderer| visual_pattern(r, output.logical_viewport);
    let effect = |r: &mut dyn Renderer| {
        baseline(r);
        r.push_rounded_clip(shape(2, 0, 43, 34, 5.));
        r.push_excluded_rounded_clip(shape(22, 0, 5, 11, 2.));
        r.draw_rounded_outline(
            RoundedShape {
                bounds: RectF::new(6.25, 3.5, 31.5, 24.25),
                radius: 6.,
                radius_scale: SizeF::new(1., 0.65),
                excluded: false,
            },
            color(0.8, 0.9, 1., 0.75),
            2.5,
        );
        r.pop_rounded_clip();
        r.pop_rounded_clip();
    };
    visual_compare("fractional-outline", &output, &baseline, &effect);
}
#[test]
fn actual_vulkan_visual_joined_frost_and_individual_material_against_production_gles() {
    use lawn_compositor::render::glass::{BackdropItem, GlassParams, GlassRim};
    set_continuous_corners(true);
    let output = context(Size::new(64, 48));
    let material = GlassParams {
        enabled: true,
        blur_sigma: 1.2,
        opacity: 0.8,
        aura_sigma: 9.,
        aura_spread: 5.,
        aura_tint: [0.16, 0.25, 0.4, 0.3],
        aura_joined: true,
        aura_opacity: 0.7,
        items_read_aura: false,
        ..Default::default()
    };
    let items = [
        BackdropItem {
            rect: RectF::new(10., 8., 20., 17.),
            radius: 5.,
            opacity: 0.9,
            ..Default::default()
        },
        BackdropItem {
            rect: RectF::new(32., 13., 14., 14.),
            radius: 7.,
            opacity: 0.65,
            circular: true,
            clip: RectF::new(33., 14., 12., 11.),
            glass: Some(GlassParams {
                enabled: true,
                displacement: 4.,
                chroma: 0.15,
                rim: 0.3,
                rim_style: GlassRim::Reflection,
                tint_alpha: 0.2,
                ..Default::default()
            }),
        },
    ];
    let baseline = |r: &mut dyn Renderer| visual_pattern(r, output.logical_viewport);
    let effect = |r: &mut dyn Renderer| {
        baseline(r);
        r.draw_background_blur_items(
            Rect::new(5, 5, 49, 30),
            &items,
            output.logical_viewport,
            &material,
            0,
        );
    };
    visual_compare("joined-frost-items", &output, &baseline, &effect);
}
