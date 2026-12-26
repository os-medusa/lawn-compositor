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
    let size = Size::new(32, 24);
    let (mut renderer, target) = setup(size);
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
    renderer.enable_trilinear_filtering(texture.as_ref()); // unported required mipmaps
    assert!(renderer.frame_failed());
    assert!(renderer.finish_frame().is_err());
    assert!(renderer.frame_failed());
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
