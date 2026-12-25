// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
use lawn_compositor::{
    decoration::{
        decoration_theme::Theme,
        overview_window_frame::{configure_overview, overview_text_painter, overview_window_frame},
        raster::Corners,
        shadow_node::ShadowNode,
    },
    render::{
        egl_context::EglContext,
        egl_render_target::EglRenderTarget,
        egl_renderer::EglRenderer,
        output_render_context::OutputRenderContext,
        renderer::{Color, Renderer},
        rounded_shape::RoundedShape,
    },
    scene::{
        node::NodeView,
        overview_node::{OverviewNode, desk_bar::OverviewDeskBarNode},
        scene::Scene,
        window_animation::WindowAnimation,
    },
    wm::shadow_types::ShadowElevation,
};
use lawn_toolkit::base::geometry::{Rect, RectF, Size};
use std::{cell::RefCell, rc::Rc};
const S: Size = Size {
    width: 320,
    height: 240,
};
const WHITE: Color = Color {
    r: 1.,
    g: 1.,
    b: 1.,
    a: 1.,
};
#[test]
fn frame_uses_real_theme_shadow_outline_and_label_pixels_on_mesa() {
    let theme = Rc::new(Theme::default());
    let scene = Scene::default();
    let win = scene
        .root()
        .add_child(WindowAnimation::create(None))
        .unwrap();
    let shadow = win
        .with(|n| n.add_child(ShadowNode::create(&theme)).unwrap())
        .unwrap();
    let rect = Rect::new(0, 0, 126, 74);
    let rad = theme.visual_style().radius;
    let set = |e| {
        shadow
            .with(|n| ShadowNode::update(n, rect, e, Corners::all(), rad, Default::default()))
            .unwrap()
    };
    set(ShadowElevation::Active);
    let frame = overview_window_frame(&theme);
    assert_eq!(frame.radius, rad as f64);
    let body = RoundedShape {
        bounds: RectF::new(90.25, 80.25, 126.5, 74.5),
        radius: rad as f64,
        ..Default::default()
    };
    let ctx = EglContext::create_surfaceless(8).unwrap();
    let target = Rc::new(RefCell::new(
        EglRenderTarget::create_pbuffer(&ctx, S).unwrap(),
    ));
    let mut renderer = EglRenderer::new(ctx);
    renderer.set_output_context(OutputRenderContext {
        logical_viewport: Rect::from(S),
        native_target_size: S,
        ..Default::default()
    });
    assert!(renderer.begin_frame(target));
    let render = |r: &mut EglRenderer, u: f64, moving: bool, outline: bool| {
        r.render_to_image(S, |r: &mut EglRenderer| {
            r.clear(WHITE);
            win.with(|n: &NodeView| frame.shadow.as_ref().unwrap()(r, n, body, u, 1., moving));
            if outline {
                frame.outline.as_ref().unwrap()(r, body, 1.);
            }
        })
    };
    let active = render(&mut renderer, 0., true, false);
    let selected = render(&mut renderer, 1., true, false);
    assert_eq!(
        active.bits(),
        selected.bits(),
        "own active radius must not blend or double-darken"
    );
    assert_eq!(
        active.pixel(150, 115),
        0xffffffff,
        "caster aperture remains untouched"
    );
    assert_ne!(
        active.pixel(150, 158),
        0xffffffff,
        "native drop shadow extends below body"
    );
    set(ShadowElevation::Inactive);
    let inactive = render(&mut renderer, 0., true, false);
    assert_ne!(inactive.bits(), active.bits());
    let mixed = render(&mut renderer, 0.5, true, false);
    assert_ne!(mixed.bits(), active.bits());
    assert_ne!(mixed.bits(), inactive.bits());
    let outlined = render(&mut renderer, 1., true, true);
    assert_ne!(outlined.bits(), selected.bits());
    let label = overview_text_painter(&theme);
    let image = label("العربية 中文", 14, WHITE, 1.5, 85);
    assert!(!image.is_null());
    assert!(image.bits().chunks_exact(4).any(|p| p[3] > 0));
    assert!(image.width() <= 128);
    let o = scene.root().add_child(OverviewNode::create(None)).unwrap();
    let bar = scene
        .root()
        .add_child(OverviewDeskBarNode::create(o.clone()))
        .unwrap();
    configure_overview(&theme, &o, Some(&bar));
}
