// Copyright 2016 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/viz/service/display/overlay_strategy_fullscreen.cc
//           chromium/src/components/viz/service/display/overlay_strategy_single_on_top.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Source tests with real buffer ownership and scene nodes. The recording
//! importer does not establish native framebuffer or GPU support.
use lawn_compositor::{
    compositor::dmabuf_buffer::DmaBufBuffer,
    render::{
        dmabuf::{DmaBufAttributes, DmaBufDevice, DmaBufFormats, DmaBufPlane},
        glass::{BackdropItem, GlassParams},
        renderer::{Color, set_opaque_backdrop},
        sync_fence::SyncFence,
        texture::{Texture, TextureMetadata},
    },
    scene::{
        node::{Node, NodeRef, NodeView},
        node_behavior::{ColorNode, NodeBehavior},
        overlay_candidate::{OverlayPlan, propose_overlays, propose_overlays_in_viewport},
        scene::Scene,
        surface_node::{Blur, SubsurfaceBlur, SurfaceNode},
    },
};
use lawn_toolkit::base::{
    geometry::{Rect, RectF, Size},
    region::Region,
    transform::AffineTransform,
};
use smithay::backend::allocator::Fourcc;
use std::{
    cell::Cell,
    os::unix::net::UnixStream,
    rc::Rc,
    sync::{Mutex, MutexGuard},
};

const OUTPUT: Size = Size::new(1920, 1080);
static LOCK: Mutex<()> = Mutex::new(());
fn lock() -> MutexGuard<'static, ()> {
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}
struct TestTexture(Size, TextureMetadata);
impl Texture for TestTexture {
    fn metadata(&self) -> &TextureMetadata {
        &self.1
    }
    fn size(&self) -> Size {
        self.0
    }
}
#[derive(Default)]
struct Device(DmaBufFormats);
impl DmaBufDevice for Device {
    fn dma_buf_formats(&self) -> &DmaBufFormats {
        &self.0
    }
    fn dma_buf_main_device(&self) -> libc::dev_t {
        0
    }
    fn import_dma_buf(&mut self, attrs: &DmaBufAttributes) -> Option<Box<dyn Texture>> {
        Some(Box::new(TestTexture(
            attrs.size(),
            TextureMetadata::default(),
        )))
    }
}
fn buffer(pixels: Size, invert: bool) -> Rc<DmaBufBuffer> {
    let (fd, _peer) = UnixStream::pair().unwrap();
    let attrs = DmaBufAttributes::new(
        pixels,
        Fourcc::Xrgb8888 as u32,
        0,
        invert,
        vec![DmaBufPlane {
            fd: fd.into(),
            offset: 0,
            stride: pixels.width as u32 * 4,
        }],
    );
    Rc::new(DmaBufBuffer::create(Some(&mut Device::default()), attrs).unwrap())
}
fn install_buffer(node: &NodeView, pixels: Size, invert: bool) {
    let buffer = buffer(pixels, invert);
    node.behavior::<SurfaceNode>()
        .unwrap()
        .commit_buffer(Some(buffer));
}
fn add_surface(root: &NodeView, geometry: Rect, opaque: bool) -> NodeRef {
    let node = SurfaceNode::create("surface");
    node.set_geometry(geometry);
    install_buffer(&node, geometry.size(), false);
    SurfaceNode::set_opaque(&node, opaque);
    root.add_child(node).unwrap()
}
fn color(root: &NodeView, bounds: Rect, alpha: f32) -> NodeRef {
    let node = ColorNode::create(
        Color {
            r: 1.,
            g: 1.,
            b: 1.,
            a: alpha,
        },
        "color",
    );
    node.set_geometry(bounds);
    root.add_child(node).unwrap()
}
fn scene() -> Scene {
    let scene = Scene::default();
    scene.set_size(OUTPUT);
    scene
}
fn propose(scene: &Scene) -> OverlayPlan {
    propose_overlays(scene.root(), OUTPUT, 2, 1.)
}
fn change_buffer(node: &NodeRef, pixels: Size, invert: bool) {
    node.with(|n| install_buffer(n, pixels, invert)).unwrap();
}
fn r(x: i32, y: i32, w: i32, h: i32) -> Rect {
    Rect::new(x, y, w, h)
}

#[test]
fn fullscreen_primary_holds_same_buffer_and_weak_node_and_duplicates_fence() {
    let _lock = lock();
    let scene = scene();
    let surface = add_surface(scene.root(), Rect::from(OUTPUT), true);
    let (fd, _peer) = UnixStream::pair().unwrap();
    let original = surface
        .with(|n| {
            let s = n.behavior::<SurfaceNode>().unwrap();
            let buffer = s.scanout_buffer().unwrap();
            buffer.buffer().set_acquire_fence(SyncFence::new(fd.into()));
            s.commit_buffer(Some(buffer.clone()));
            let view = s.scanout_view().unwrap();
            // A subsequent attachment of the same wl_buffer must not retarget
            // the first surface's candidate fence.
            buffer.buffer().set_acquire_fence(SyncFence::default());
            view
        })
        .unwrap();
    let plan = propose(&scene);
    assert!(plan.has_direct_scanout());
    assert!(plan.overlays.is_empty());
    let p = plan.primary.unwrap();
    assert_eq!(p.node, surface);
    assert_eq!(p.z_order, 0);
    assert!(p.opaque);
    assert_eq!(p.display_rect, Rect::from(OUTPUT));
    assert_eq!(p.source_rect, Rect::from(OUTPUT));
    assert!(Rc::ptr_eq(&p.buffer, &original.0));
    assert!(p.acquire_fence.is_valid());
    assert_ne!(p.acquire_fence.get(), original.1.get());
    drop(scene.root().remove_child(&surface));
    drop(original);
    assert!(!p.node.is_alive());
    assert_eq!(p.buffer.scanout_attributes().unwrap().size(), OUTPUT);
}

#[test]
fn fullscreen_translucent_faded_and_above_one_reject() {
    let _lock = lock();
    let scene = scene();
    let s = add_surface(scene.root(), Rect::from(OUTPUT), false);
    assert!(propose(&scene).is_empty());
    s.with(|n| SurfaceNode::set_opaque(n, true));
    for alpha in [0.5, 0.0, 1.5] {
        s.with(|n| SurfaceNode::set_alpha(n, alpha));
        assert!(propose(&scene).is_empty());
    }
    s.with(|n| SurfaceNode::set_alpha(n, 1.));
    assert!(propose(&scene).has_direct_scanout());
}

#[test]
fn scaled_clipped_inverted_missing_hidden_and_shaped_buffers_reject() {
    let _lock = lock();
    let scene = scene();
    let s = add_surface(scene.root(), Rect::from(OUTPUT), true);
    change_buffer(&s, Size::new(960, 540), false);
    assert!(propose(&scene).is_empty());
    change_buffer(&s, OUTPUT, false);
    s.with(|n| n.set_geometry(r(-10, 0, 1920, 1080)));
    assert!(propose(&scene).is_empty());
    s.with(|n| n.set_geometry(Rect::from(OUTPUT)));
    change_buffer(&s, OUTPUT, true);
    assert!(propose(&scene).is_empty());
    change_buffer(&s, OUTPUT, false);
    s.with(|n| n.behavior::<SurfaceNode>().unwrap().commit_buffer(None));
    assert!(propose(&scene).is_empty());
    change_buffer(&s, OUTPUT, false);
    s.with(|n| n.set_visible(false));
    assert!(propose(&scene).is_empty());
    s.with(|n| n.set_visible(true));
    s.with(|n| SurfaceNode::set_content_shape(n, Some(Region::from(r(0, 0, 100, 100)))));
    assert!(propose(&scene).is_empty());
    s.with(|n| SurfaceNode::set_content_shape(n, None));
    assert!(propose(&scene).has_direct_scanout());
}

#[test]
fn notifications_block_fullscreen_and_removal_restores_it() {
    let _lock = lock();
    let scene = scene();
    let s = add_surface(scene.root(), Rect::from(OUTPUT), true);
    assert!(propose(&scene).has_direct_scanout());
    let notification = color(scene.root(), r(0, 0, 300, 80), 1.);
    assert!(propose(&scene).is_empty());
    scene.root().remove_child(&notification);
    assert_eq!(propose(&scene).primary.unwrap().node, s);
}

#[test]
fn overlay_over_background_and_occluding_content() {
    let _lock = lock();
    let scene = scene();
    color(scene.root(), Rect::from(OUTPUT), 1.);
    let video = add_surface(scene.root(), r(200, 200, 640, 480), true);
    let plan = propose(&scene);
    assert!(!plan.has_direct_scanout());
    assert_eq!(plan.overlays.len(), 1);
    assert_eq!(plan.overlays[0].node, video);
    assert_eq!(plan.overlays[0].display_rect, r(200, 200, 640, 480));
    assert_eq!(plan.overlays[0].z_order, 1);
    color(scene.root(), r(400, 400, 100, 100), 0.5);
    assert!(propose(&scene).is_empty());
}

#[test]
fn overlay_cap_and_ascending_order() {
    let _lock = lock();
    let scene = scene();
    let a = add_surface(scene.root(), r(0, 0, 100, 100), true);
    let b = add_surface(scene.root(), r(200, 0, 100, 100), true);
    let c = add_surface(scene.root(), r(400, 0, 100, 100), true);
    assert!(propose_overlays(scene.root(), OUTPUT, 0, 1.).is_empty());
    assert_eq!(
        propose_overlays(scene.root(), OUTPUT, 1, 1.).overlays[0].node,
        c
    );
    let plan = propose_overlays(scene.root(), OUTPUT, 3, 1.);
    assert_eq!(
        plan.overlays
            .iter()
            .map(|c| c.node.clone())
            .collect::<Vec<_>>(),
        vec![a, b, c]
    );
    assert_eq!(
        plan.overlays.iter().map(|c| c.z_order).collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
}

fn blur(node: &NodeRef, rect: Rect, glass: GlassParams) {
    node.with(|n| {
        SurfaceNode::set_background_blur(
            n,
            Blur {
                rect,
                radius: 12,
                glass,
                ..Default::default()
            },
        )
    });
}

#[test]
fn background_blur_and_opaque_backdrop_exemption() {
    let _lock = lock();
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            set_opaque_backdrop(None);
        }
    }
    let _reset = Reset;
    let scene = scene();
    let video = add_surface(scene.root(), r(0, 0, 640, 480), true);
    let window = add_surface(scene.root(), r(660, 100, 300, 200), false);
    blur(&window, r(0, 0, 300, 200), GlassParams::default());
    assert!(propose(&scene).is_empty());
    set_opaque_backdrop(Some(Color {
        r: 0.9,
        g: 0.9,
        b: 0.9,
        a: 1.,
    }));
    let plan = propose(&scene);
    assert_eq!(plan.overlays.len(), 1);
    assert_eq!(plan.overlays[0].node, video);
    blur(
        &window,
        r(0, 0, 300, 200),
        GlassParams {
            enabled: true,
            ignores_opaque_backdrop: true,
            ..Default::default()
        },
    );
    assert!(propose(&scene).is_empty());
}

#[test]
fn disjoint_blur_and_clamped_halo() {
    let _lock = lock();
    let scene = scene();
    let video = add_surface(scene.root(), r(100, 60, 640, 360), true);
    let dock = add_surface(scene.root(), r(0, 920, 1920, 160), false);
    blur(
        &dock,
        r(400, 80, 1120, 72),
        GlassParams {
            enabled: true,
            ignores_opaque_backdrop: true,
            ..Default::default()
        },
    );
    assert_eq!(propose(&scene).overlays[0].node, video);
    video.with(|n| n.set_geometry(r(400, 560, 640, 360)));
    assert!(propose(&scene).is_empty());
    dock.with(|n| n.set_visible(false));
    assert_eq!(propose(&scene).overlays[0].node, video);
}

#[test]
fn crop_rotation_and_scale_fallback_then_reset() {
    let _lock = lock();
    let scene = scene();
    let s = add_surface(scene.root(), Rect::from(OUTPUT), true);
    for mapping in [
        AffineTransform::new(0.5, 0., 0., 0.5, 0.25, 0.25),
        AffineTransform::new(0., -1., 1., 0., 0., 1.),
    ] {
        s.with(|n| SurfaceNode::set_texture_mapping(n, mapping));
        assert!(propose(&scene).is_empty());
    }
    s.with(|n| SurfaceNode::set_texture_mapping(n, AffineTransform::default()));
    for scale in [1., 1.25, 1.5, 1.75, 2., 1.] {
        let plan = propose_overlays(scene.root(), OUTPUT, 2, scale);
        assert_eq!(plan.has_direct_scanout(), scale == 1.);
        assert!(plan.overlays.is_empty());
    }
}

#[test]
fn fractional_fullscreen_mode_size() {
    let _lock = lock();
    let scene = scene();
    let pixels = Size::new(2160, 1440);
    let logical = Size::new(1440, 960);
    scene.set_size(logical);
    let s = add_surface(scene.root(), Rect::from(logical), true);
    change_buffer(&s, pixels, false);
    let plan = propose_overlays(scene.root(), pixels, 2, 1.5);
    assert_eq!(plan.primary.unwrap().display_rect, Rect::from(pixels));
    change_buffer(&s, logical, false);
    assert!(propose_overlays(scene.root(), pixels, 2, 1.5).is_empty());
    change_buffer(&s, pixels, false);
    s.with(|n| n.set_geometry(r(0, 0, 1440, 900)));
    assert!(propose_overlays(scene.root(), pixels, 2, 1.5).is_empty());
}

#[test]
fn integer_and_fractional_overlay_placement_and_independent_rounding() {
    let _lock = lock();
    let scene = scene();
    let bg = add_surface(scene.root(), Rect::from(OUTPUT), true);
    let video = add_surface(scene.root(), r(100, 50, 400, 300), true);
    change_buffer(&video, Size::new(800, 600), false);
    let plan = propose_overlays(scene.root(), Size::new(3840, 2160), 2, 2.);
    assert_eq!(plan.overlays[0].display_rect, r(200, 100, 800, 600));
    let pixels = Size::new(2560, 1664);
    let logical = Size::new(1536, 999);
    let scale = 200. / 120.;
    scene.set_size(logical);
    bg.with(|n| n.set_geometry(Rect::from(logical)));
    change_buffer(&bg, logical, false);
    video.with(|n| n.set_geometry(r(100, 50, 960, 540)));
    change_buffer(&video, Size::new(1600, 900), false);
    let plan = propose_overlays(scene.root(), pixels, 1, scale);
    assert_eq!(plan.overlays.len(), 1);
    assert_eq!(plan.overlays[0].display_rect, r(167, 83, 1600, 900));
    assert_eq!(plan.overlays[0].source_rect, r(0, 0, 1600, 900));
    change_buffer(&video, Size::new(960, 540), false);
    assert!(propose_overlays(scene.root(), pixels, 1, scale).is_empty());
    video.with(|n| n.set_geometry(r(0, 459, 960, 540)));
    change_buffer(&video, Size::new(1600, 900), false);
    assert!(propose_overlays(scene.root(), pixels, 1, scale).is_empty());
    change_buffer(&video, Size::new(1602, 900), false);
    for (x, device_x) in [(100, 167), (101, 168)] {
        video.with(|n| n.set_geometry(r(x, 50, 961, 540)));
        let plan = propose_overlays(scene.root(), pixels, 1, scale);
        assert_eq!(plan.overlays[0].display_rect, r(device_x, 83, 1602, 900));
    }
}

#[test]
fn fractional_composition_edge_pixel_and_native_density_edge_pixel() {
    let _lock = lock();
    let scene = scene();
    scene.set_size(Size::new(1536, 999));
    let v = add_surface(scene.root(), r(100, 50, 960, 540), true);
    change_buffer(&v, Size::new(1600, 900), false);
    let strip = color(scene.root(), r(100, 0, 960, 50), 0.5);
    assert!(propose_overlays(scene.root(), Size::new(2560, 1664), 1, 200. / 120.).is_empty());
    change_buffer(&v, Size::new(1920, 1080), false);
    let plan = propose_overlays(scene.root(), Size::new(3072, 1998), 1, 2.);
    assert_eq!(plan.overlays[0].display_rect, r(200, 100, 1920, 1080));
    scene.root().remove_child(&strip);
    scene.set_size(Size::new(1600, 1000));
    v.with(|n| n.set_geometry(r(200, 100, 400, 300)));
    change_buffer(&v, Size::new(600, 450), false);
    add_surface(scene.root(), r(101, 100, 99, 300), false);
    assert!(propose_overlays(scene.root(), Size::new(2400, 1500), 1, 1.5).is_empty());
}

#[test]
fn original_subtree_and_animation_hooks_distinguish_visual_effect_from_active_animation() {
    let _lock = lock();
    // Test only the original classification contract; WindowAnimation and
    // WindowVisualNode actual rendering are not implemented yet.
    struct Effect {
        animation: bool,
        active: Cell<bool>,
    }
    impl NodeBehavior for Effect {
        // When inactive this particular test role only uses default rendering.
        fn sparse_repaint_safe(&self) -> bool {
            !self.active.get()
        }
        fn is_window_animation(&self) -> bool {
            self.animation
        }
        fn paints_subtree(&self) -> bool {
            self.active.get()
        }
        fn paints_when_hidden(&self) -> bool {
            self.animation && self.active.get()
        }
    }
    let scene = scene();
    let active = Rc::new(Effect {
        animation: true,
        active: Cell::new(true),
    });
    let anim = Node::with_behavior("animation hook", active.clone());
    anim.set_geometry(r(100, 100, 400, 300));
    anim.set_visible(false);
    scene.root().add_child(anim).unwrap();
    let surface = add_surface(scene.root(), Rect::from(OUTPUT), true);
    assert!(propose(&scene).is_empty());
    active.active.set(false);
    assert_eq!(propose(&scene).primary.unwrap().node, surface);
    let effect = Rc::new(Effect {
        animation: false,
        active: Cell::new(true),
    });
    let visual = Node::with_behavior("visual hook", effect.clone());
    visual.set_geometry(Rect::from(OUTPUT));
    let inner = add_surface(&visual, Rect::from(OUTPUT), true);
    scene.root().add_child(visual).unwrap();
    assert!(propose(&scene).is_empty());
    let other = add_surface(scene.root(), r(40, 40, 200, 100), true);
    assert_eq!(propose(&scene).overlays[0].node, other);
    other.with(|n| n.set_visible(false));
    effect.active.set(false);
    assert_eq!(propose(&scene).primary.unwrap().node, inner);
}

#[test]
fn children_below_parent_match_draw_order_and_overlay_visibility() {
    let _lock = lock();
    let scene = scene();
    let parent = add_surface(scene.root(), r(0, 0, 640, 480), true);
    let child = parent
        .with(|n| add_surface(n, r(0, 0, 640, 480), true))
        .unwrap();
    assert_eq!(propose(&scene).overlays[0].node, child);
    parent.with(|n| n.set_children_below_parent(1));
    assert_eq!(propose(&scene).overlays[0].node, parent);
    parent.with(|n| n.set_promoted_to_overlay(true));
    assert!(parent.with(NodeView::is_promoted_to_overlay).unwrap());
}

#[test]
fn subsurface_and_content_glass_sampling_keep_nearby_surface_composited() {
    let _lock = lock();
    let scene = scene();
    let video = add_surface(scene.root(), r(0, 0, 640, 480), true);
    let window = add_surface(scene.root(), r(660, 100, 300, 200), false);
    assert_eq!(propose(&scene).overlays[0].node, video);
    window.with(|n| {
        SurfaceNode::set_subsurface_blur(
            n,
            SubsurfaceBlur {
                rect: r(0, 0, 300, 200),
                radius: 12,
                ..Default::default()
            },
        )
    });
    assert!(propose(&scene).is_empty());
    window.with(|n| SurfaceNode::set_subsurface_blur(n, SubsurfaceBlur::default()));
    assert_eq!(propose(&scene).overlays[0].node, video);
    window.with(|n| {
        SurfaceNode::set_content_glass(
            n,
            &[BackdropItem {
                rect: RectF::new(0., 0., 300., 200.),
                ..Default::default()
            }],
            GlassParams::default(),
        )
    });
    assert!(propose(&scene).is_empty());
    window.with(|n| SurfaceNode::set_content_glass(n, &[], GlassParams::default()));
    assert_eq!(propose(&scene).overlays[0].node, video);
}

#[test]
fn empty_output_and_invalid_scale_propose_no_planes() {
    let _lock = lock();
    let scene = scene();
    add_surface(scene.root(), Rect::from(OUTPUT), true);
    assert!(propose_overlays(scene.root(), Size::new(0, 0), 2, 1.).is_empty());
    for scale in [0., -1., f64::NAN, f64::INFINITY] {
        assert!(propose_overlays(scene.root(), OUTPUT, 2, scale).is_empty());
    }
}

#[test]
fn source_visible_shadow_blocks_overlay_behind_even_without_window_overlap() {
    use lawn_compositor::{
        decoration::{decoration_theme::Theme, raster::Corners, shadow_node::ShadowNode},
        wm::shadow_types::ShadowElevation,
    };
    use lawn_toolkit::ui::path::Path;
    let _lock = lock();
    let scene = scene();
    let behind = add_surface(scene.root(), r(0, 0, 400, 300), true);
    let theme = Rc::new(Theme::default());
    let shadow = ShadowNode::create(&theme);
    ShadowNode::update(
        &shadow,
        r(0, 0, 200, 200),
        ShadowElevation::Active,
        Corners::all(),
        theme.metrics().corner_radius,
        Path::new(),
    );
    let window = r(430, 100, 200, 200);
    shadow.set_geometry(shadow.geometry().translated(window.x(), window.y()));
    let native = scene.root().add_child(shadow).unwrap();
    assert!(
        native
            .with(|n| n.absolute_geometry())
            .unwrap()
            .intersects(behind.with(|n| n.absolute_geometry()).unwrap())
    );
    assert!(!window.intersects(behind.with(|n| n.absolute_geometry()).unwrap()));
    assert!(propose(&scene).overlays.is_empty());
    native.with(|n| {
        ShadowNode::update(
            n,
            r(0, 0, 200, 200),
            ShadowElevation::None,
            Corners::all(),
            theme.metrics().corner_radius,
            Path::new(),
        )
    });
    assert_eq!(propose(&scene).overlays.len(), 1);
}

#[test]
fn source_display_runtime_scanout_eligibility_and_native_scene_plan() {
    use lawn_compositor::{
        compositor::output::{Output, OutputTransform},
        display::{
            display_types::{AppliedConfiguration, DisplayId, LogicalDisplay},
            native_scene_output::propose_output_overlays,
            output_frame_binding::OutputRenderColor,
        },
        render::color_description::{ColorDescription, ColorTransfer},
    };
    use lawn_toolkit::base::geometry::Point;
    let _lock = lock();
    let scene = scene();
    let node = add_surface(scene.root(), Rect::from(OUTPUT), true);
    let model = Output {
        display_id: "one".into(),
        pixel_size: OUTPUT,
        ..Default::default()
    };
    let mut applied = AppliedConfiguration {
        logical_displays: vec![LogicalDisplay {
            destinations: vec![DisplayId::new("one")],
            bounds: Rect::from(OUTPUT),
            ..Default::default()
        }],
        ..Default::default()
    };
    let color = OutputRenderColor::default();
    let plan = |model: &Output, applied: Option<&AppliedConfiguration>, color, capture| {
        propose_output_overlays(&scene, model, applied, color, capture, OUTPUT, 2)
    };
    assert!(plan(&model, Some(&applied), color, false).has_direct_scanout());
    assert!(!plan(&model, None, color, false).has_direct_scanout());
    assert!(!plan(&model, Some(&applied), color, true).has_direct_scanout());
    assert!(
        !plan(
            &model,
            Some(&applied),
            OutputRenderColor {
                hdr_active: true,
                ..color
            },
            false
        )
        .has_direct_scanout()
    );

    let mut changed = model.clone();
    changed.display_id = "removed-head".into();
    assert!(plan(&changed, Some(&applied), color, false).is_empty());
    changed = model.clone();
    changed.native_content_rect = Rect::new(30, 0, 1800, 1080);
    assert!(plan(&changed, Some(&applied), color, false).is_empty());
    changed = model.clone();
    changed.position = Point::new(1, 0);
    assert!(!plan(&changed, Some(&applied), color, false).has_direct_scanout());
    changed = model.clone();
    changed.transform = OutputTransform::Rotate180;
    assert!(!plan(&changed, Some(&applied), color, false).has_direct_scanout());
    changed = model.clone();
    changed.render_scale = 1.25;
    assert!(!plan(&changed, Some(&applied), color, false).has_direct_scanout());

    applied.logical_displays[0]
        .destinations
        .push(DisplayId::new("mirror"));
    assert!(!plan(&model, Some(&applied), color, false).has_direct_scanout());
    applied.logical_displays[0].destinations.pop();
    applied.logical_displays.push(LogicalDisplay {
        destinations: vec![DisplayId::new("two")],
        bounds: Rect::new(OUTPUT.width, 0, OUTPUT.width, OUTPUT.height),
        ..Default::default()
    });
    assert!(plan(&model, Some(&applied), color, false).has_direct_scanout());
    // A second independent head can scan out its own fullscreen content.
    let second = Output {
        display_id: "two".into(),
        position: Point::new(OUTPUT.width, 0),
        ..model.clone()
    };
    let second_node = add_surface(scene.root(), second.logical_bounds(), true);
    assert!(plan(&second, Some(&applied), color, false).has_direct_scanout());
    // Ambiguous physical destination and mirrored routes remain invalid.
    applied.logical_displays[1]
        .destinations
        .push(DisplayId::new("one"));
    assert!(plan(&model, Some(&applied), color, false).is_empty());
    assert!(plan(&second, Some(&applied), color, false).is_empty());
    applied.logical_displays.pop();
    drop(second_node);

    node.with(|node| {
        SurfaceNode::set_color_description(
            node,
            ColorDescription {
                transfer: ColorTransfer::Pq,
                ..Default::default()
            },
        )
    });
    assert!(scene.has_color_managed_content(model.logical_bounds()));
    assert!(
        !plan(
            &model,
            Some(&applied),
            OutputRenderColor {
                experimental_hdr_enabled: true,
                ..color
            },
            false
        )
        .has_direct_scanout()
    );
    // Source color-management gate is experimental; a tagged node falls
    // back when it is active, even if the CRTC itself remains SDR.
    assert!(plan(&model, Some(&applied), color, false).has_direct_scanout());
}

#[test]
fn unprepared_shm_occludes_and_null_attach_unblocks_without_upload() {
    use lawn_compositor::{
        compositor::{shm_pool::ShmPool, sub_surface::SurfaceHierarchy, surface::SurfaceBuffer},
        render::texture::PixelFormat,
    };
    use lawn_toolkit::base::geometry::Point;
    let _lock = lock();
    let scene = scene();
    let primary = add_surface(scene.root(), Rect::from(OUTPUT), true);
    assert!(
        primary
            .with(|n| n.behavior::<SurfaceNode>().unwrap().texture().is_none())
            .unwrap()
    );
    assert_eq!(propose(&scene).primary.unwrap().node, primary);
    let mut hierarchy = SurfaceHierarchy::with_surface_container(scene.root());
    let id = hierarchy.create_surface();
    let file = std::fs::File::from(
        rustix::fs::memfd_create("overlay-shm", rustix::fs::MemfdFlags::CLOEXEC).unwrap(),
    );
    file.set_len(64 * 64 * 4).unwrap();
    let pool = ShmPool::create(file.into(), 64 * 64 * 4).unwrap();
    let buffer: Rc<dyn SurfaceBuffer> = Rc::new(
        pool.create_buffer(Size::new(64, 64), 0, 64 * 4, PixelFormat::Bgra8888)
            .unwrap(),
    );
    hierarchy
        .surface_mut(id)
        .unwrap()
        .attach(Some(&buffer), Point::default());
    hierarchy.commit(id);
    assert!(!propose(&scene).has_direct_scanout());
    assert!(!buffer.buffer().is_released());
    hierarchy
        .surface_mut(id)
        .unwrap()
        .attach(None, Point::default());
    hierarchy.commit(id);
    assert!(buffer.buffer().is_released());
    assert_eq!(propose(&scene).primary.unwrap().node, primary);
}

fn constant_white_backdrop() -> impl Drop {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            set_opaque_backdrop(None);
        }
    }
    set_opaque_backdrop(Some(Color {
        r: 1.,
        g: 1.,
        b: 1.,
        a: 1.,
    }));
    Reset
}

#[test]
fn unbuffered_effect_writes_block_scanout_without_a_backdrop_read() {
    use lawn_compositor::compositor::sub_surface::SurfaceHierarchy;
    let _lock = lock();
    let _reset = constant_white_backdrop();

    let scene = scene();
    let full = add_surface(scene.root(), Rect::from(OUTPUT), true);
    let panel = SurfaceNode::create("effect without a body");
    panel.set_geometry(r(100, 50, 320, 160));
    let panel = scene.root().add_child(panel).unwrap();
    assert_eq!(propose(&scene).primary.unwrap().node, full);
    let set_opacity = |opacity| {
        panel.with(|n| {
            let s = n.behavior::<SurfaceNode>().unwrap();
            SurfaceNode::set_subsurface_blur(
                n,
                SubsurfaceBlur {
                    rect: r(60, 20, 64, 40),
                    radius: 4,
                    glass: GlassParams {
                        opacity,
                        ..Default::default()
                    },
                    ..Default::default()
                },
            );
            assert!(!s.reads_subsurface_blur() && s.texture().is_none());
        });
    };
    set_opacity(0.);
    assert_eq!(propose(&scene).primary.unwrap().node, full);
    set_opacity(1.);
    assert!(
        propose(&scene).is_empty(),
        "fullscreen plane would hide the glass"
    );
    set_opacity(f32::NAN);
    assert!(
        propose(&scene).is_empty(),
        "unknown opacity is not a proof of absence"
    );
    set_opacity(1.);
    panel.with(|n| n.set_visible(false));
    assert_eq!(propose(&scene).primary.unwrap().node, full);
    // Unattached protocol surfaces are unmapped, not visible effect-only nodes.
    let mut hierarchy = SurfaceHierarchy::with_surface_container(scene.root());
    let id = hierarchy.create_surface();
    hierarchy
        .surface_mut(id)
        .unwrap()
        .set_subsurface_blur(r(0, 0, 64, 40), 4);
    hierarchy.commit(id);
    assert!(!hierarchy.is_mapped(id));
    assert_eq!(propose(&scene).primary.unwrap().node, full);
}

#[test]
fn unbuffered_constant_glass_blocks_only_lower_planes_in_its_written_area() {
    let _lock = lock();
    let _reset = constant_white_backdrop();
    let scene = scene();
    let viewport = r(-200, 50, 240, 160);
    let pixels = Size::new(300, 200);
    let panel = SurfaceNode::create("unbuffered effect with children on either side");
    panel.set_geometry(viewport);
    // In panel-local units, the two sibling planes fall on opposite sides
    // of the write's left edge. The third plane paints AFTER the effect.
    let safe = add_surface(&panel, r(0, 8, 60, 32), true);
    let behind = add_surface(&panel, r(72, 8, 48, 32), true);
    let above = add_surface(&panel, r(140, 8, 48, 32), true);
    for n in [&safe, &behind, &above] {
        let logical = n.with(|n| n.geometry().size()).unwrap();
        change_buffer(
            n,
            Size::new(logical.width * 5 / 4, logical.height * 5 / 4),
            false,
        );
    }
    panel.set_children_below_parent(2);
    let panel = scene.root().add_child(panel).unwrap();
    let set_opacity = |opacity| {
        panel.with(|n| {
            SurfaceNode::set_subsurface_blur(
                n,
                SubsurfaceBlur {
                    rect: r(64, 0, 144, 60),
                    glass: GlassParams {
                        opacity,
                        enabled: true,
                        ..Default::default()
                    },
                    ..Default::default()
                },
            );
        });
    };
    let promoted = || {
        let plan = propose_overlays_in_viewport(scene.root(), viewport, pixels, 3, 1.25);
        assert!(plan.primary.is_none());
        plan.overlays
            .into_iter()
            .map(|p| p.node)
            .collect::<Vec<_>>()
    };
    set_opacity(0.);
    assert_eq!(promoted(), [safe.clone(), behind, above.clone()]);
    set_opacity(0.5);
    assert_eq!(promoted(), [safe, above]);
}

#[test]
fn unbuffered_glass_fractional_origin_covers_the_touching_device_pixel() {
    let _lock = lock();
    let _reset = constant_white_backdrop();
    let scene = scene();
    let viewport = r(-202, -202, 240, 160);
    let pixels = Size::new(300, 200);
    let panel = SurfaceNode::create("fractional pixel boundary");
    panel.set_geometry(viewport);
    SurfaceNode::set_subsurface_blur(
        &panel,
        SubsurfaceBlur {
            rect: r(64, 64, 64, 64),
            ..Default::default()
        },
    );
    let left = add_surface(&panel, r(0, 72, 64, 32), true);
    let top = add_surface(&panel, r(72, 0, 32, 64), true);
    let right = add_surface(&panel, r(128, 72, 32, 32), true);
    let bottom = add_surface(&panel, r(72, 128, 32, 24), true);
    change_buffer(&left, Size::new(80, 40), false);
    change_buffer(&top, Size::new(40, 80), false);
    change_buffer(&right, Size::new(40, 40), false);
    change_buffer(&bottom, Size::new(40, 30), false);
    panel.set_children_below_parent(4);
    scene.root().add_child(panel).unwrap();
    let promoted = || {
        let plan = propose_overlays_in_viewport(scene.root(), viewport, pixels, 4, 1.25);
        assert!(plan.primary.is_none());
        plan.overlays
            .into_iter()
            .map(|p| p.node)
            .collect::<Vec<_>>()
    };
    // The renderer floors/ceils the lens in global pixels, THEN translates
    // by the exact output origin (-252.5,-252.5). Its quad begins at
    // local (79.5,79.5) and ends at (160.5,160.5). The EGL witness
    // demonstrates blended pixels on the left and bottom. Do not rely on
    // implementation-specific raster ties to exclude the other edges.
    assert!(promoted().is_empty());
    left.with(|n| n.set_geometry(r(0, 72, 63, 32)));
    change_buffer(&left, Size::new(79, 40), false);
    top.with(|n| n.set_geometry(r(72, 0, 32, 63)));
    change_buffer(&top, Size::new(40, 79), false);
    right.with(|n| n.set_geometry(r(129, 72, 32, 32)));
    bottom.with(|n| n.set_geometry(r(72, 129, 32, 24)));
    assert_eq!(promoted(), [left, top, right, bottom]);
}

#[test]
fn buffered_effect_write_fringe_obeys_its_actual_paint_phase() {
    let _lock = lock();
    let _reset = constant_white_backdrop();
    let scene = scene();
    let viewport = r(-202, -202, 240, 160);
    let pixels = Size::new(300, 200);
    let panel = SurfaceNode::create("buffered fractional effect");
    panel.set_geometry(r(-138, -138, 64, 64));
    let video = add_surface(&panel, r(0, 64, 64, 24), true);
    change_buffer(&video, Size::new(80, 30), false);
    panel.set_children_below_parent(1);
    let panel = scene.root().add_child(panel).unwrap();
    let promoted = || {
        propose_overlays_in_viewport(scene.root(), viewport, pixels, 1, 1.25)
            .overlays
            .into_iter()
            .map(|p| p.node)
            .collect::<Vec<_>>()
    };
    let set_effect = |subsurface, opacity| {
        panel.with(|n| {
            let glass = GlassParams {
                opacity,
                ..Default::default()
            };
            SurfaceNode::set_subsurface_blur(
                n,
                if subsurface {
                    SubsurfaceBlur {
                        rect: r(0, 0, 64, 64),
                        glass,
                        ..Default::default()
                    }
                } else {
                    SubsurfaceBlur::default()
                },
            );
            SurfaceNode::set_background_blur(
                n,
                if !subsurface {
                    Blur {
                        rect: r(0, 0, 64, 64),
                        glass,
                        ..Default::default()
                    }
                } else {
                    Blur::default()
                },
            );
        });
    };
    // Background has no sample or committed body to paint yet. Once there
    // is one, a below-parent child still paints AFTER the background.
    set_effect(false, 1.);
    assert_eq!(promoted(), [video.clone()]);
    change_buffer(&panel, Size::new(80, 80), false);
    assert_eq!(promoted(), [video.clone()]);
    // The subsurface effect follows the below-parent child, so the fringe
    // at y160 can no longer be replaced by that child's hardware plane.
    set_effect(true, 1.);
    assert!(promoted().is_empty());
    set_effect(true, 0.);
    assert_eq!(promoted(), [video.clone()]);
    set_effect(true, 1.);
    panel.with(|n| n.set_children_below_parent(0));
    assert_eq!(promoted(), [video.clone()]);
    panel.with(|n| n.set_children_below_parent(1));
    video.with(|n| n.set_geometry(r(0, 65, 64, 24)));
    assert_eq!(promoted(), [video]);
}

#[test]
fn buffered_background_glass_writes_beyond_body_above_an_earlier_sibling() {
    let _lock = lock();
    let _reset = constant_white_backdrop();
    let scene = scene();
    let viewport = r(-202, -202, 240, 160);
    let pixels = Size::new(300, 200);
    let video = add_surface(scene.root(), r(-138, -74, 64, 24), true);
    change_buffer(&video, Size::new(80, 30), false);
    let panel = SurfaceNode::create("background fractional effect");
    panel.set_geometry(r(-138, -138, 64, 64));
    let panel = scene.root().add_child(panel).unwrap();
    let promoted = || {
        propose_overlays_in_viewport(scene.root(), viewport, pixels, 1, 1.25)
            .overlays
            .into_iter()
            .map(|p| p.node)
            .collect::<Vec<_>>()
    };
    let set_opacity = |opacity| {
        panel.with(|n| {
            SurfaceNode::set_background_blur(
                n,
                Blur {
                    rect: r(0, 0, 64, 64),
                    glass: GlassParams {
                        opacity,
                        ..Default::default()
                    },
                    ..Default::default()
                },
            )
        });
    };
    set_opacity(1.);
    assert_eq!(promoted(), [video.clone()]); // no body sample, no background draw
    change_buffer(&panel, Size::new(80, 80), false);
    assert!(promoted().is_empty());
    set_opacity(0.);
    assert_eq!(promoted(), [video.clone()]);
    set_opacity(1.);
    video.with(|n| n.set_geometry(r(-138, -73, 64, 24)));
    assert_eq!(promoted(), [video]);
}

#[test]
fn buffered_item_glass_may_write_outside_its_capture_rect_but_not_its_item_clip() {
    let _lock = lock();
    let _reset = constant_white_backdrop();
    let scene = scene();
    let viewport = r(-202, -202, 240, 160);
    let pixels = Size::new(300, 200);
    let video = add_surface(scene.root(), r(-138, -74, 64, 24), true);
    change_buffer(&video, Size::new(80, 30), false);
    let panel = add_surface(scene.root(), r(-138, -138, 64, 64), false);
    change_buffer(&panel, Size::new(80, 80), false);
    let promoted = || {
        propose_overlays_in_viewport(scene.root(), viewport, pixels, 1, 1.25)
            .overlays
            .into_iter()
            .map(|p| p.node)
            .collect::<Vec<_>>()
    };
    let set_items = |clip| {
        panel.with(|n| {
            SurfaceNode::set_background_blur(
                n,
                Blur {
                    rect: r(8, 8, 16, 16),
                    items: vec![BackdropItem {
                        rect: RectF::new(0., 0., 64., 64.5),
                        clip,
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            )
        });
    };
    set_items(RectF::new(8., 8., 16., 16.));
    assert_eq!(promoted(), [video.clone()]); // actual item is clipped well inside the body
    set_items(RectF::default());
    assert!(promoted().is_empty());
    // Opaque substitution skips CONTENT glass rather than drawing a
    // constant backdrop there. Do not invent a write for that phase.
    panel.with(|n| {
        SurfaceNode::set_background_blur(n, Blur::default());
        SurfaceNode::set_content_glass(
            n,
            &[BackdropItem {
                rect: RectF::new(0., 0., 64., 64.5),
                ..Default::default()
            }],
            GlassParams::default(),
        );
    });
    assert_eq!(promoted(), [video]);
}

#[test]
fn fullscreen_planes_cannot_bypass_their_own_shell_compositing_effects() {
    let _lock = lock();
    let scene = scene();
    let s = add_surface(scene.root(), Rect::from(OUTPUT), true);
    s.with(|n| {
        SurfaceNode::set_subsurface_blur(
            n,
            SubsurfaceBlur {
                rect: r(4, 4, 60, 32),
                radius: 12,
                ..Default::default()
            },
        )
    });
    assert!(propose(&scene).is_empty());
    s.with(|n| {
        SurfaceNode::set_subsurface_blur(n, SubsurfaceBlur::default());
        SurfaceNode::set_content_glass(
            n,
            &[BackdropItem {
                rect: RectF::new(0., 0., 20., 20.),
                ..Default::default()
            }],
            GlassParams::default(),
        );
    });
    assert!(propose(&scene).is_empty());
    s.with(|n| SurfaceNode::set_content_glass(n, &[], GlassParams::default()));
    assert!(propose(&scene).has_direct_scanout());
}

#[test]
fn independent_outputs_have_local_fullscreen_planes_and_local_animation_guards() {
    let _lock = lock();
    struct Anim;
    impl NodeBehavior for Anim {
        fn is_window_animation(&self) -> bool {
            true
        }
        fn paints_subtree(&self) -> bool {
            true
        }
        fn paints_when_hidden(&self) -> bool {
            true
        }
    }
    let scene = Scene::default();
    scene.set_size(Size::new(3840, 1080));
    let left = r(-1920, 0, 1920, 1080);
    let right = r(0, 0, 1920, 1080);
    let a = add_surface(scene.root(), left, true);
    let b = add_surface(scene.root(), right, true);
    let propose = |viewport| propose_overlays_in_viewport(scene.root(), viewport, OUTPUT, 2, 1.);
    let pa = propose(left).primary.unwrap();
    let pb = propose(right).primary.unwrap();
    assert_eq!(pa.node, a);
    assert_eq!(pb.node, b);
    assert_eq!(pa.display_rect, Rect::from(OUTPUT));
    assert_eq!(pb.display_rect, Rect::from(OUTPUT));
    let anim = Node::with_behavior("other-output animation", Rc::new(Anim));
    anim.set_geometry(r(-1800, 100, 400, 400));
    anim.set_visible(false);
    let anim = scene.root().add_child(anim).unwrap();
    assert!(propose(left).is_empty());
    assert_eq!(propose(right).primary.unwrap().node, b);
    anim.with(|node| node.set_geometry(r(-200, 100, 400, 400)));
    assert!(propose(right).is_empty()); // animation actually crosses heads
}

#[test]
fn output_local_fractional_overlay_and_blur_preserve_native_coordinates() {
    let _lock = lock();
    let scene = Scene::default();
    scene.set_size(Size::new(3200, 1440));
    let view = r(1920, -90, 1280, 720);
    let other = r(640, -90, 1280, 720);
    let pixels = Size::new(1920, 1080);
    color(scene.root(), view, 1.);
    let video = add_surface(scene.root(), r(2020, -30, 400, 300), true);
    change_buffer(&video, Size::new(600, 450), false);
    // Blur on a different independent output never intersects this head.
    let glass = add_surface(scene.root(), other, false);
    blur(&glass, r(0, 0, 1280, 720), GlassParams::default());
    let propose = || propose_overlays_in_viewport(scene.root(), view, pixels, 1, 1.5);
    let plan = propose();
    assert_eq!(plan.overlays.len(), 1);
    assert_eq!(plan.overlays[0].node, video);
    assert_eq!(plan.overlays[0].display_rect, r(150, 90, 600, 450));
    assert_eq!(plan.overlays[0].source_rect, r(0, 0, 600, 450));
    glass.with(|node| node.set_geometry(r(2200, 270, 300, 100)));
    blur(&glass, r(0, 0, 300, 100), GlassParams::default());
    assert!(propose().is_empty()); // same-output halo reaches the video
    glass.with(|node| node.set_visible(false));
    video.with(|node| node.set_geometry(r(1900, -30, 400, 300)));
    assert!(propose().is_empty()); // clipped cross-output video cannot promote
}

#[test]
fn undeclared_backdrop_reader_blocks_lower_planes_but_not_a_later_plane() {
    use lawn_compositor::{render::renderer::Renderer, scene::node::Content};
    use lawn_toolkit::ui::path::Path;
    let _lock = lock();
    // Same paint operation as a switcher panel, outside SurfaceNode's three known reads.
    struct CustomGlass;
    impl NodeBehavior for CustomGlass {
        fn content(&self) -> Content {
            Content::Translucent
        }
        fn paint(&self, _: &NodeView, r: &mut dyn Renderer, rect: Rect) {
            r.draw_background_blur(rect, 0, rect, &GlassParams::default(), &Path::default(), 0);
        }
    }
    let s = scene();
    let lower = add_surface(s.root(), r(260, 60, 32, 32), true);
    let glass = Node::with_behavior("custom glass", Rc::new(CustomGlass));
    glass.set_geometry(r(292, 60, 32, 32)); // disjoint writes, unknown reads
    let glass = s.root().add_child(glass).unwrap();
    let upper = add_surface(s.root(), r(420, 60, 32, 32), true);
    let promoted = || {
        propose(&s)
            .overlays
            .into_iter()
            .map(|p| p.node)
            .collect::<Vec<_>>()
    };
    assert_eq!(promoted(), [upper.clone()]);
    // No proof bounds this custom role's reads by its own geometry.
    glass.with(|n| n.set_geometry(r(2100, 60, 32, 32)));
    assert_eq!(promoted(), [upper.clone()]);
    glass.with(|n| n.set_visible(false));
    assert_eq!(promoted(), [lower, upper]);
}

#[test]
fn offscreen_outline_is_not_a_clip_or_read_bound_for_its_children() {
    use lawn_compositor::{
        render::rounded_shape::RoundedShape,
        scene::window_visual_node::{WindowVisualNode, WindowVisualState},
    };
    let _lock = lock();
    let s = scene();
    let lower = add_surface(s.root(), r(260, 60, 32, 32), true);
    let wrapper = WindowVisualNode::create();
    WindowVisualNode::set_state(
        &wrapper,
        WindowVisualState {
            shape: RoundedShape {
                bounds: RectF::new(2100., 40., 90., 90.),
                ..Default::default()
            },
            draw_outline: true,
            clip_content: false,
            ..Default::default()
        },
    );
    assert!(wrapper.paints_subtree());
    assert!(!wrapper.absolute_paint_bounds().is_empty());
    assert!(
        !wrapper
            .absolute_paint_bounds()
            .intersects(Rect::from(OUTPUT))
    );
    let glass = add_surface(&wrapper, r(292, 60, 32, 32), false);
    blur(&glass, r(0, 0, 32, 32), GlassParams::default());
    assert_eq!(
        glass.with(NodeView::absolute_geometry),
        Some(r(292, 60, 32, 32))
    );
    let wrapper = s.root().add_child(wrapper).unwrap();
    let upper = add_surface(s.root(), r(420, 60, 32, 32), true);
    let promoted = || {
        propose(&s)
            .overlays
            .into_iter()
            .map(|p| p.node)
            .collect::<Vec<_>>()
    };
    assert_eq!(promoted(), [upper.clone()]);
    wrapper.with(|n| n.set_visible(false));
    assert_eq!(promoted(), [lower, upper]);
}
