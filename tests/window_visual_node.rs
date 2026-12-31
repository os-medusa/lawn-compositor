#![allow(unsafe_code)]
use glow::HasContext;
use lawn_compositor::{
    decoration::window_visual_style::WindowVisualStyle,
    render::{
        egl_context::EglContext,
        egl_render_target::EglRenderTarget,
        egl_renderer::EglRenderer,
        output_render_context::OutputRenderContext,
        renderer::{Color, Renderer, WindowCorners},
        rounded_shape::RoundedShape,
    },
    scene::{
        node::Node,
        node_behavior::ColorNode,
        window_animation::WindowAnimation,
        window_visual_node::{
            WindowVisualMode, WindowVisualNode, WindowVisualState, client_body_snap,
            paint_shape_outline,
        },
    },
    wm::{
        shadow_types::ShadowElevation,
        types::{Insets, InsetsExt, ResizeEdge, WindowRole, WindowStateType, center_pixel},
    },
};
use lawn_toolkit::base::{
    geometry::{Point, PointF, Rect, RectF, Size, SizeF},
    transform::AffineTransform,
};
use std::{cell::RefCell, rc::Rc};
const WHITE: Color = Color {
    r: 1.,
    g: 1.,
    b: 1.,
    a: 1.,
};
const BLACK: Color = Color {
    r: 0.,
    g: 0.,
    b: 0.,
    a: 1.,
};
const RED: Color = Color {
    r: 1.,
    g: 0.,
    b: 0.,
    a: 1.,
};
struct Frame {
    context: Rc<EglContext>,
    renderer: EglRenderer,
    size: Size,
}
impl Frame {
    fn new(size: Size) -> Self {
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
        Self {
            context,
            renderer,
            size,
        }
    }
    fn rgba(&self, x: i32, y: i32) -> [u8; 4] {
        let mut pixel = [0; 4];
        let gl = self.context.gl().unwrap();
        unsafe {
            gl.read_pixels(
                x,
                self.size.height - y - 1,
                1,
                1,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut pixel)),
            );
            assert_eq!(gl.get_error(), glow::NO_ERROR);
        }
        pixel
    }
}
#[test]
fn original_wm_types_frame_geometry_and_visual_tunables() {
    assert!(
        WindowStateType::PrimarySnapped.is_snapped()
            && WindowStateType::SecondarySnapped.is_rounded()
    );
    assert!(WindowStateType::Maximized.is_rounded() && !WindowStateType::Fullscreen.is_rounded());
    assert_eq!(WindowStateType::PrimarySnapped.as_str(), "primary-snapped");
    assert_eq!(WindowRole::Capture.as_str(), "capture");
    assert_eq!(ShadowElevation::MenuOrTooltip.as_str(), "menu");
    assert!(ResizeEdge::BottomRight.changes_width() && ResizeEdge::BottomRight.changes_height());
    assert!(ResizeEdge::Top.is_top() && !ResizeEdge::Top.changes_width());
    let inset = Insets::new(2, 36, 2, 2);
    assert_eq!(
        inset.inset_rect(Rect::new(10, 20, 104, 138)),
        Rect::new(12, 56, 100, 100)
    );
    assert_eq!(inset.outset_size(Size::new(100, 100)), Size::new(104, 138));
    assert_eq!(inset.inset_size(Size::new(104, 138)), Size::new(100, 100));
    assert_eq!(inset.top_left(), Point::new(2, 36));
    assert_eq!(center_pixel(Rect::new(10, 20, 4, 6)), Point::new(11, 22));
    assert_eq!(WindowVisualStyle::radius_for(Size::new(18, 10)), 5);
    assert_eq!(WindowVisualStyle::radius_for(Size::new(100, 4)), 2);
    assert_eq!(WindowVisualStyle::radius_for(Size::new(-1, -3)), 0);
    let light = WindowVisualStyle::default();
    let dark = WindowVisualStyle::new(true, 0);
    assert_eq!(light.radius, dark.radius);
    assert_eq!(light.outline_width_px, 1.);
    assert!(
        dark.active_outline.a > light.active_outline.a
            && dark.dock_outline.a > light.dock_outline.a
    );
    assert_eq!(dark.active_outline.r, light.active_outline.r);
    assert_eq!(
        light.snap_preview_fill,
        WindowVisualStyle::new(false, -1).snap_preview_fill
    );
    assert_eq!(
        WindowVisualStyle::new(false, 99).snap_preview_fill,
        light.snap_preview_fill
    );
    assert_eq!(WindowVisualStyle::new(false, 1).snap_preview_fill.r, 1.);
}
fn state(bounds: RectF) -> WindowVisualState {
    let style = WindowVisualStyle::default();
    WindowVisualState {
        mode: WindowVisualMode::ServerFrame,
        shape: RoundedShape {
            bounds,
            radius: 14.,
            ..Default::default()
        },
        outline_color: style.active_outline,
        highlight_color: style.highlight,
        outline_width_px: style.outline_width_px,
        clip_content: true,
        draw_outline: true,
        ..Default::default()
    }
}
#[test]
fn source_reapplying_same_state_does_not_damage_node() {
    let node = WindowVisualNode::create();
    let state = state(RectF::new(10., 20., 400., 300.));
    assert!(WindowVisualNode::set_state(&node, state.clone()));
    let revision = node.revision();
    assert!(!WindowVisualNode::set_state(&node, state.clone()));
    assert_eq!(node.revision(), revision);
    let mut moved = state;
    moved.shape.bounds = moved.shape.bounds.translated(10., 0.);
    assert!(WindowVisualNode::set_state(&node, moved));
    assert_ne!(node.revision(), revision);
    assert_eq!(node.position(), Point::default());
    assert_eq!(node.absolute_paint_bounds(), Rect::new(19, 19, 402, 302));
    assert!(node.paints_subtree() && !node.requires_full_repaint());
}
#[test]
fn native_visual_node_clip_dim_animation_and_one_shot_window_corners() {
    let mut f = Frame::new(Size::new(180, 160));
    let parent = Node::new("window");
    parent.set_geometry(Rect::new(20, 20, 100, 100));
    let visual = WindowVisualNode::create();
    let mut visual_state = state(RectF::new(0., 0., 100., 100.));
    visual_state.draw_outline = false;
    visual_state.dim_opacity = 0.4;
    WindowVisualNode::set_state(&visual, visual_state.clone());
    let content = ColorNode::create(WHITE, "content");
    content.set_geometry(Rect::new(0, 0, 100, 100));
    visual.add_child(content).unwrap();
    let visual = parent.add_child(visual).unwrap();
    for (time, expected) in [(10., 255), (110., 204), (210., 153)] {
        f.renderer.state_mut().frame_time = time;
        f.renderer.clear(RED);
        parent.render(&mut f.renderer);
        assert_eq!(f.rgba(20, 20), [255, 0, 0, 255]);
        let color = f.rgba(70, 70);
        assert!((color[0] as i32 - expected).abs() <= 1 && (color[1] as i32 - expected).abs() <= 1);
        assert!(f.renderer.state().rounded_clips().is_empty());
    }
    visual_state.dim_opacity = 0.;
    visual.with(|n| WindowVisualNode::set_state(n, visual_state.clone()));
    f.renderer.state_mut().frame_time = -1.;
    f.renderer.state_mut().window_corners = Some(WindowCorners {
        radius: 0.,
        radius_scale: SizeF::new(1., 1.),
    });
    f.renderer.clear(RED);
    parent.render(&mut f.renderer);
    assert_eq!(f.rgba(20, 20), [255, 255, 255, 255]);
    assert!(f.renderer.state().window_corners.is_none());
    f.renderer.clear(RED);
    parent.render(&mut f.renderer);
    assert_eq!(f.rgba(20, 20), [255, 0, 0, 255]);
    assert_eq!(f.rgba(70, 70), [255, 255, 255, 255]);
}
#[test]
fn dim_fade_retargets_from_latest_output_sample_without_changing_older_output_pixels() {
    let size = Size::new(100, 100);
    let mut f = Frame::new(size);
    let visual = WindowVisualNode::create();
    let mut visual_state = state(RectF::new(0., 0., 100., 100.));
    visual_state.draw_outline = false;
    visual_state.dim_opacity = 0.4;
    WindowVisualNode::set_state(&visual, visual_state.clone());
    let content = ColorNode::create(WHITE, "content");
    content.set_geometry(Rect::from(size));
    visual.add_child(content).unwrap();

    let mut draw = |output: &str, time: f64, dim: f32| {
        f.renderer.set_output_context(OutputRenderContext {
            output_id: output.into(),
            logical_viewport: Rect::from(size),
            native_target_size: size,
            ..Default::default()
        });
        f.renderer.state_mut().frame_time = time;
        f.renderer.clear(RED);
        visual.render(&mut f.renderer);
        let expected = (255. * (1. - dim)).round() as i32;
        let pixel = f.rgba(50, 50);
        assert!(
            pixel[..3]
                .iter()
                .all(|&v| (i32::from(v) - expected).abs() <= 1),
            "{output}, {time} ms: {pixel:?}, expected {expected}"
        );
    };
    draw("fast", 1000., 0.);
    draw("fast", 1150., 0.3);
    draw("slow", 1100., 0.2);

    // The modal closes. Its fade must start at .3, not the slow head's .2.
    visual_state.dim_opacity = 0.;
    WindowVisualNode::set_state(&visual, visual_state.clone());
    draw("slow", 1125., 0.3);
    draw("fast", 1160., 0.3);
    draw("fast", 1260., 0.15);
    draw("slow", 1210., 0.225);

    // Reopening the modal reverses the direction; the last shared sample
    // remains the latest one, not the brightest or darkest value.
    visual_state.dim_opacity = 0.4;
    WindowVisualNode::set_state(&visual, visual_state.clone());
    draw("fast", 1270., 0.15);
    draw("fast", 1370., 0.275);
    draw("slow", 1320., 0.2125);
    draw("fast", 1470., 0.4);
    draw("fast", 2000., 0.4);
    visual_state.dim_opacity = 0.;
    WindowVisualNode::set_state(&visual, visual_state);
    draw("slow", 1990., 0.4);
    draw("fast", 2010., 0.4);
    draw("fast", 2210., 0.);
}
#[test]
fn capture_dim_is_read_only_when_window_uses_retained_snapshot() {
    let size = Size::new(100, 100);
    let mut f = Frame::new(size);
    let window = WindowAnimation::create(None);
    window.set_geometry(Rect::from(size));
    let visual = WindowVisualNode::create();
    let mut visual_state = WindowVisualState {
        shape: RoundedShape {
            bounds: RectF::from(Rect::from(size)),
            ..Default::default()
        },
        dim_opacity: 0.4,
        ..Default::default()
    };
    WindowVisualNode::set_state(&visual, visual_state.clone());
    let body = ColorNode::create(WHITE, "snapshot body");
    body.set_geometry(Rect::from(size));
    visual.add_child(body).unwrap();
    let visual = window.add_child(visual).unwrap();
    WindowAnimation::finish(&window);

    // A plain colored body deliberately doesn't qualify for the window's
    // opaque-surface shortcut; this exercises the actual retained GL image.
    let draw = |f: &mut Frame, time: f64, dim: f32| {
        f.renderer.state_mut().frame_time = time;
        f.renderer.clear(RED);
        window.render(&mut f.renderer);
        let expected = (255. * (1. - dim)).round() as i32;
        assert!(
            f.rgba(50, 50)[..3]
                .iter()
                .all(|&v| (i32::from(v) - expected).abs() <= 1),
            "display {time} ms, expected {expected}"
        );
    };
    let capture = |f: &mut Frame, time: f64, dim: f32| {
        f.renderer.state_mut().frame_time = time;
        let revision = visual.with(|n| n.revision()).unwrap();
        let image = f.renderer.capture_frame(|r| window.render(r));
        let pixel = image.pixel(50, 50);
        let expected = (255. * (1. - dim)).round() as i32;
        assert!(
            [0, 8, 16]
                .into_iter()
                .all(|shift| (((pixel >> shift) & 255) as i32 - expected).abs() <= 1),
            "capture {time} ms: {pixel:08x}, expected {expected}"
        );
        assert_eq!(visual.with(|n| n.revision()).unwrap(), revision);
    };

    draw(&mut f, 1000., 0.);
    draw(&mut f, 1150., 0.3);
    capture(&mut f, 1300., 0.4);
    capture(&mut f, 1100., 0.2);
    capture(&mut f, -1., 0.4);
    draw(&mut f, 1160., 0.32);

    // Retarget from the latest normal draw, never the capture's future value.
    visual_state.dim_opacity = 0.;
    visual.with(|n| WindowVisualNode::set_state(n, visual_state));
    capture(&mut f, 1700., 0.32); // pending fade: capture does not start it
    capture(&mut f, -1., 0.);
    draw(&mut f, 1170., 0.32);
    draw(&mut f, 1270., 0.16);
    draw(&mut f, 1370., 0.);
    assert_eq!(visual.with(|n| n.paints_subtree()), Some(false));
    capture(&mut f, 1400., 0.);
    draw(&mut f, 1410., 0.);
}

#[test]
fn source_outline_blends_once_with_client_color_at_five_scales() {
    let mut f = Frame::new(Size::new(900, 650));
    let color = WindowVisualStyle::default().active_outline;
    for scale in [1., 1.25, 1.5, 1.75, 2.] {
        f.renderer.state_mut().set_raster_scale(scale);
        let shape = RoundedShape {
            bounds: RectF::new(40., 40., 160., 120.),
            radius: 14.,
            ..Default::default()
        };
        for client in [0., 1.] {
            for stroke in [0.5, 1.] {
                f.renderer.clear(Color {
                    r: client,
                    g: client,
                    b: client,
                    a: 1.,
                });
                f.renderer.draw_rounded_outline(shape, color, stroke);
                let coverage = color.a as f64 * stroke;
                let expected = (255.
                    * (color.r as f64 * coverage + client as f64 * (1. - coverage)))
                    .round() as i32;
                for (x, y) in [
                    ((40. * scale).round() as i32, (100. * scale).round() as i32),
                    (
                        (200. * scale).round() as i32 - 1,
                        (100. * scale).round() as i32,
                    ),
                    ((120. * scale).round() as i32, (40. * scale).round() as i32),
                    (
                        (120. * scale).round() as i32,
                        (160. * scale).round() as i32 - 1,
                    ),
                ] {
                    assert!(
                        (f.rgba(x, y)[0] as i32 - expected).abs() <= 1,
                        "scale {scale} client {client} stroke {stroke}"
                    );
                }
            }
        }
    }
}
#[test]
fn native_visual_shape_outline_cache_and_client_snap_at_fractional_scale() {
    let mut f = Frame::new(Size::new(256, 256));
    f.renderer.state_mut().set_raster_scale(1.25);
    let mut state = state(RectF::new(10., 20., 80., 60.));
    state.surface_origin = Point::new(3, 5);
    let pos = PointF::new(81., 83.);
    let snap = client_body_snap(&f.renderer, &state, pos);
    assert_eq!(
        pos + PointF::new(3., 5.) + snap,
        f.renderer.state().pixel_aligned(pos + PointF::new(3., 5.))
    );
    state
        .outline_path
        .add_rect(lawn_toolkit::ui::geometry::RectF {
            x: 20.,
            y: 20.,
            width: 60.,
            height: 40.,
        });
    state.outline_color = RED;
    state.highlight_color = Color { a: 0., ..BLACK };
    f.renderer.clear(BLACK);

    f.renderer.state_mut().paint_clip = Some(Rect::new(18, 18, 65, 45));
    let translated = AffineTransform::from_translate(120., 0.);
    paint_shape_outline(&mut f.renderer, &state, &translated, 1.);
    assert_eq!(f.renderer.state().texture_cache_misses(), 0);
    f.renderer.state_mut().paint_clip = None;

    paint_shape_outline(&mut f.renderer, &state, &AffineTransform::default(), 1.);
    assert_eq!(f.renderer.state().texture_cache_misses(), 1);
    let first = f.rgba(24, 50);
    assert!(first[0] > 0);
    f.renderer.clear(BLACK);
    paint_shape_outline(&mut f.renderer, &state, &AffineTransform::default(), 1.);
    assert_eq!(f.renderer.state().texture_cache_misses(), 1);
    assert_eq!(f.rgba(24, 50), first);
    assert_eq!(f.rgba(50, 50), [0, 0, 0, 255]);
}

use lawn_compositor::{
    decoration::{
        decoration_theme::{Metrics, Theme, ThemeObserver},
        raster::Corners,
        shadow_node::ShadowNode,
    },
    render::{
        gl_texture::GlTexture,
        renderer::{opaque_backdrop, set_opaque_backdrop},
    },
    scene::{node::Content, scene::Scene},
};
use lawn_toolkit::ui::{
    bitmap::{Bitmap, Format},
    path::Path,
};
use std::{cell::Cell, sync::Mutex};
static THEME_LOCK: Mutex<()> = Mutex::new(());
#[test]
fn source_theme_dark_palette_reduce_transparency_and_observer_notifications() {
    let _lock = THEME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            set_opaque_backdrop(None);
        }
    }
    let _reset = Reset;
    struct Observer(Cell<usize>);
    impl ThemeObserver for Observer {
        fn on_theme_changed(&self) {
            self.0.set(self.0.get() + 1);
        }
    }
    let theme = Theme::default();
    let observer = Rc::new(Observer(Cell::new(0)));
    let dyn_observer: Rc<dyn ThemeObserver> = observer.clone();
    theme.add_observer(&dyn_observer);
    theme.add_observer(&dyn_observer);
    assert_eq!(theme.palette().title_bar, WHITE);
    assert_eq!(theme.metrics().text_pixel_size, 12);
    theme.set_dark_mode(true);
    assert_eq!(theme.palette().title_bar.r, 44. / 255.);
    assert_eq!(observer.0.get(), 1);
    theme.set_dark_mode(true);
    assert_eq!(observer.0.get(), 1);
    theme.set_reduce_transparency(true);
    assert_eq!(opaque_backdrop(), Some(theme.palette().opaque_backdrop));
    theme.set_dark_mode(false);
    assert_eq!(opaque_backdrop(), Some(theme.palette().opaque_backdrop));
    assert_eq!(theme.palette().opaque_backdrop.r, 245. / 255.);
    theme.set_reduce_transparency(false);
    assert_eq!(opaque_backdrop(), None);
    theme.set_caption_point_size(12.);
    assert_eq!(theme.metrics().text_pixel_size, 16);
    theme.set_colored_window_controls(true);
    assert_eq!(theme.metrics().button_spacing, 1);
    theme.set_accent_color(2);
    assert_eq!(theme.visual_style(), WindowVisualStyle::new(false, 2));
    assert_eq!(observer.0.get(), 7);
    theme.remove_observer(&dyn_observer);
    theme.set_accent_color(3);
    assert_eq!(observer.0.get(), 7);
    let metrics = Metrics::default();
    let active = metrics.shadow(true);
    let inactive = metrics.shadow(false);
    for (a, b) in active.iter().zip(inactive) {
        assert_eq!(a.sigma, b.sigma);
        assert_eq!(a.offset, b.offset);
        assert!(a.opacity > b.opacity);
    }
    assert_eq!(metrics.shadow_for(ShadowElevation::Dock)[2].opacity, 0.);
    assert_eq!(metrics.insets(), Insets::new(0, 36, 0, 0));
}
#[test]
fn native_theme_texture_cache_retires_native_names_and_different_renderer() {
    let _lock = THEME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut first = Frame::new(Size::new(32, 32));
    let theme = Theme::default();
    let make = || Bitmap::new(4, 4, Format::Rgba8888Premultiplied);
    let texture = theme.texture(&mut first.renderer, "asset", make).unwrap();
    let name = texture.downcast_ref::<GlTexture>().unwrap().name();
    let cached = theme
        .texture(&mut first.renderer, "asset", || panic!("cache miss"))
        .unwrap();
    assert!(Rc::ptr_eq(&texture, &cached));
    drop(texture);
    drop(cached);
    assert!(unsafe { first.context.gl().unwrap().is_texture(name) });
    theme.set_dark_mode(true);
    assert!(!unsafe { first.context.gl().unwrap().is_texture(name) });
    let replacement = theme.texture(&mut first.renderer, "asset", make).unwrap();
    let mut second = Frame::new(Size::new(32, 32));
    let other = theme.texture(&mut second.renderer, "asset", make).unwrap();
    assert!(!Rc::ptr_eq(&replacement, &other));
    assert!(Rc::ptr_eq(
        other.downcast_ref::<GlTexture>().unwrap().context(),
        &second.context
    ));
    theme.clear_textures();
    drop(other);
    drop(replacement);
}
#[test]
fn source_shadow_node_update_visibility_content_and_revision() {
    let theme = Rc::new(Theme::default());
    let node = ShadowNode::create(&theme);
    let bounds = Rect::new(4, 6, 302, 231);
    assert!(ShadowNode::update(
        &node,
        bounds,
        ShadowElevation::Active,
        Corners::all(),
        14,
        Path::new()
    ));
    assert!(node.is_visible());
    assert_eq!(node.content(), Content::Translucent);
    let shadow = node.behavior::<ShadowNode>().unwrap();
    assert_eq!(shadow.elevation(), ShadowElevation::Active);
    let margins = shadow.margins();
    assert_eq!(node.geometry(), bounds.margins_added(margins));
    let revision = node.revision();
    assert!(!ShadowNode::update(
        &node,
        bounds,
        ShadowElevation::Active,
        Corners::all(),
        14,
        Path::new()
    ));
    assert_eq!(node.revision(), revision);
    ShadowNode::set_opacity(&node, 0.5);
    assert_eq!(shadow.opacity(), 0.5);
    assert_ne!(node.revision(), revision);
    assert!(ShadowNode::update(
        &node,
        bounds,
        ShadowElevation::Inactive,
        Corners::all(),
        14,
        Path::new()
    ));
    assert_eq!(shadow.margins(), margins);
    assert!(ShadowNode::update(
        &node,
        Rect::new(4, 6, 2, 2),
        ShadowElevation::Active,
        Corners::all(),
        14,
        Path::new()
    ));
    assert!(!node.is_visible());
    assert_eq!(node.content(), Content::None);
    assert_eq!(shadow.margins(), Insets::default());
}
#[test]
fn native_scene_shadow_follows_move_hide_and_remove_and_preserves_translucent_body() {
    let theme = Rc::new(Theme::default());
    let mut f = Frame::new(Size::new(900, 650));
    let mut scene = Scene::default();
    scene.set_size(f.size);
    scene.set_background(WHITE);
    let window = Node::new("window");
    window.set_geometry(Rect::new(100, 100, 302, 231));
    let shadow = ShadowNode::create(&theme);
    ShadowNode::update(
        &shadow,
        Rect::new(0, 0, 302, 231),
        ShadowElevation::Active,
        Corners::all(),
        14,
        Path::new(),
    );
    window.add_child(shadow).unwrap();
    let content = ColorNode::create(Color { a: 0.5, ..RED }, "client");
    content.set_geometry(Rect::new(1, 30, 300, 200));
    window.add_child(content).unwrap();
    let window = scene.root().add_child(window).unwrap();
    let paint = |f: &mut Frame| scene.render(&mut f.renderer);
    paint(&mut f);
    assert!(f.rgba(250, 341)[0] < 250);
    assert_eq!(f.rgba(250, 200)[0], 255);
    assert!((f.rgba(250, 200)[1] as i32 - 127).abs() <= 1);
    window.with(|n| n.set_position(Point::new(500, 100)));
    paint(&mut f);
    assert_eq!(f.rgba(250, 341)[0], 255);
    assert!(f.rgba(650, 341)[0] < 250);
    window.with(|n| n.set_visible(false));
    paint(&mut f);
    assert_eq!(f.rgba(650, 341)[0], 255);
    window.with(|n| n.set_visible(true));
    paint(&mut f);
    assert!(f.rgba(650, 341)[0] < 250);
    let _removed = scene.root().remove_child(&window);
    paint(&mut f);
    assert_eq!(f.rgba(650, 341)[0], 255);
}
