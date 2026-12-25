// Copyright 2026 Jordi Gomez <gnugomez@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    core::{
        look::{PresenceSpring, PresenceStyle},
        main_loop::MainLoop,
    },
    render::glass::{BackdropItem, GlassParams},
    shell::glass_presence::*,
};
use lawn_toolkit::{base::geometry::RectF, ui::frame_client::FrameClients};
use std::{cell::Cell, rc::Rc};
fn style() -> PresenceStyle {
    PresenceStyle {
        open: PresenceSpring {
            stiffness: 24.,
            duration: 400.,
        },
        close: PresenceSpring {
            stiffness: 30.,
            duration: 300.,
        },
        lens: 1.,
        tint: 2.,
        rim_open: 2.,
        rim_close: 1.5,
        swell: 0.02,
        rise: 2.,
    }
}
fn material() -> GlassParams {
    GlassParams {
        enabled: true,
        blur_sigma: 6.,
        bevel: 14.,
        depth: 16.,
        displacement: 36.,
        saturation: 1.4,
        rim: 0.5,
        tint_alpha: 0.6,
        ..Default::default()
    }
}
fn p(value: f64, opening: bool) -> GlassPresence {
    GlassPresence { value, opening }
}
fn near(x: f32, y: f32) {
    assert!((x - y).abs() < 1e-5, "{x} != {y}");
}
#[test]
fn source_spring_never_overshoots_and_ends_arrived() {
    assert_eq!(GlassPresence::spring(0., 24.), 0.);
    assert_eq!(GlassPresence::spring(-1., 24.), 0.);
    let mut previous = 0.;
    for step in 1..=200 {
        let value = GlassPresence::spring(f64::from(step) / 100., 24.);
        assert!(value >= previous && value <= 1.);
        previous = value;
    }
    assert!(GlassPresence::spring(0.05, 30.) > GlassPresence::spring(0.05, 24.));
    for spring in [
        PresenceSpring {
            stiffness: 24.,
            duration: 400.,
        },
        PresenceSpring {
            stiffness: 1.,
            duration: 50.,
        },
    ] {
        assert_eq!(GlassPresence::progress(&spring, 0.), 0.);
        assert_eq!(GlassPresence::progress(&spring, 1.), 1.);
        let mut gone = 0.;
        for step in 1..=100 {
            let next = GlassPresence::progress(&spring, f64::from(step) / 100.);
            assert!(next >= gone && next <= 1.);
            gone = next;
        }
        assert!((GlassPresence::progress(&spring, 0.999) - 1.).abs() < 0.01);
    }
}
#[test]
fn source_every_channel_follows_its_own_curve() {
    let look = style();
    for opening in [true, false] {
        let none = p(0., opening);
        for v in [
            none.blur(),
            none.lens(&look),
            none.tint(&look),
            none.rim(&look),
            none.glass_opacity(),
            none.content_opacity(),
            none.shadow_opacity(),
        ] {
            assert_eq!(v, 0.);
        }
        let whole = p(1., opening);
        for v in [
            whole.blur(),
            whole.lens(&look),
            whole.tint(&look),
            whole.rim(&look),
            whole.glass_opacity(),
            whole.content_opacity(),
            whole.shadow_opacity(),
        ] {
            assert_eq!(v, 1.);
        }
        assert!(whole.content_transform(&look).is_identity());
    }
    let coming = p(0.5, true);
    assert_eq!(coming.lens(&look), 0.5);
    assert_eq!(coming.tint(&look), 0.25);
    assert_eq!(coming.rim(&look), 0.25);
    assert_eq!(coming.content_opacity(), 0.5);
    assert_eq!(p(0.5, false).rim(&look), 0.5f64.powf(1.5));
    let t = coming.content_transform(&look);
    assert_eq!(t.scale, 1.01);
    assert_eq!(t.translation.y, -1.);
    assert_eq!(t.translation.x, 0.);
    let even = PresenceStyle::default();
    assert_eq!(p(0.3, true).lens(&even), 0.3);
    assert_eq!(p(0.3, true).tint(&even), 0.3);
    assert_eq!(p(0.3, false).rim(&even), 0.3);
    assert!(p(0.3, true).content_transform(&even).is_identity());
}
#[test]
fn source_blur_switch_and_last_fade() {
    for step in 1..100 {
        let value = f64::from(step) / 100.;
        assert_eq!(p(value, true).blur(), 1.);
        assert_eq!(p(value, true).glass_opacity(), 1.);
        assert_eq!(p(value, false).blur(), 0.);
    }
    assert_eq!(p(0.05, false).glass_opacity(), 1.);
    assert_eq!(p(0.02, false).glass_opacity(), 0.5);
}
#[test]
fn source_surface_whole_and_fading_material() {
    let look = style();
    let glass = material();
    assert_eq!(present_surface(glass, 16., &look, p(1., true)), glass);
    assert_eq!(present_surface(glass, 16., &look, p(1., false)), glass);
    let none = present_surface(glass, 16., &look, p(0., true));
    for v in [
        none.blur_sigma,
        none.opacity,
        none.depth,
        none.displacement,
        none.tint_alpha,
        none.rim,
    ] {
        assert_eq!(v, 0.);
    }
    assert_eq!(none.saturation, 1.);
    assert_eq!(none.bevel, 1.);
    let fading = present_surface(glass, 16., &look, p(0.6, false));
    assert_eq!(fading.blur_sigma, 0.);
    assert_eq!(fading.opacity, 1.);
    near(fading.bevel, 14. * 0.6);
    near(fading.depth, 16. * 0.6);
    near(fading.tint_alpha, 0.6 * 0.36);
    near(fading.saturation, 1. + 0.4 * 0.36);
    near(fading.rim, 0.5 * 0.6f32.powf(1.5));
    assert!(fading.displacement / fading.bevel > glass.displacement / glass.bevel);
    let rising = present_surface(glass, 16., &look, p(0.6, true));
    assert_eq!(rising.blur_sigma, glass.blur_sigma);
    near(rising.rim, 0.5 * 0.36);
    let cornered = GlassParams { bevel: 0., ..glass };
    assert_eq!(
        present_surface(cornered, 16., &look, p(0.5, true)).bevel,
        8.
    );
    assert_eq!(present_surface(cornered, 16., &look, p(1., true)).bevel, 0.);
}
#[test]
fn source_item_material_and_shared_backdrop() {
    let look = style();
    let glass = material();
    let piece = BackdropItem {
        rect: RectF::new(10., 20., 140., 64.),
        radius: 32.,
        opacity: 0.5,
        ..Default::default()
    };
    assert_eq!(
        present_item(piece.clone(), glass, &look, p(1., true)),
        BackdropItem {
            glass: Some(glass),
            ..piece.clone()
        }
    );
    let fading = present_item(piece.clone(), glass, &look, p(0.6, false));
    let expected = GlassParams {
        blur_sigma: glass.blur_sigma,
        ..present_surface(glass, 32., &look, p(0.6, false))
    };
    assert_eq!(fading.glass, Some(expected));
    assert_eq!(fading.rect, piece.rect);
    assert_eq!(fading.opacity, 0.5);
    let last = present_item(piece.clone(), glass, &look, p(0.02, false));
    near(last.opacity, 0.25);
    assert_eq!(last.glass.unwrap().opacity, 1.);
    assert_eq!(
        present_item(
            piece,
            GlassParams { bevel: 0., ..glass },
            &look,
            p(0.5, true)
        )
        .glass
        .unwrap()
        .bevel,
        16.
    );
    let backdrop = GlassParams {
        aura_spread: 100.,
        aura_opacity: 0.8,
        ..glass
    };
    assert_eq!(present_backdrop(backdrop, p(1., true)), backdrop);
    assert_eq!(present_backdrop(backdrop, p(0.1, true)), backdrop);
    let gone = present_backdrop(backdrop, p(0.9, false));
    assert_eq!(gone.blur_sigma, 0.);
    assert_eq!(gone.aura_opacity, 0.);
    assert_eq!(gone.tint_alpha, glass.tint_alpha);
    assert_eq!(present_backdrop(backdrop, p(0., true)).aura_opacity, 0.);
}
#[test]
fn real_toolkit_frame_clients_reverse_and_defer_gone() {
    let main = MainLoop::new().unwrap();
    let requests = Rc::new(Cell::new(0));
    let frames = FrameClients::new({
        let c = requests.clone();
        move || c.set(c.get() + 1)
    });
    let changes = Rc::new(Cell::new(0));
    let animator = GlassPresenceAnimator::new({
        let c = changes.clone();
        move || c.set(c.get() + 1)
    })
    .unwrap();
    let look = style();
    let gone = Rc::new(Cell::new(0));
    animator.set_none();
    assert_eq!(animator.state(), p(0., true));
    animator.show(&frames, look.open);
    assert!(frames.has_ticking_clients());
    assert!(requests.get() > 0);
    frames.tick(1_000_000);
    frames.tick(201_000_000);
    let partial = animator.state().value;
    assert!(partial > 0. && partial < 1.);
    animator.hide(
        &frames,
        look.close,
        Some(Box::new({
            let c = gone.clone();
            move || c.set(c.get() + 1)
        })),
    );
    frames.tick(201_000_000);
    assert_eq!(animator.state().value, partial);
    assert!(!animator.state().opening);
    frames.tick(501_000_000);
    assert_eq!(animator.state(), p(0., false));
    assert!(animator.is_hiding());
    assert_eq!(gone.get(), 0);
    assert!(!frames.has_ticking_clients());
    // A show before the posted gone must supersede the stale hide callback.
    animator.show(&frames, look.open);
    main.event_loop().dispatch().unwrap();
    assert_eq!(gone.get(), 0);
    frames.tick(501_000_000);
    frames.tick(901_000_000);
    assert!(animator.state().is_whole());
    assert!(!frames.has_ticking_clients());
    animator.hide(
        &frames,
        look.close,
        Some(Box::new({
            let c = gone.clone();
            move || c.set(c.get() + 1)
        })),
    );
    frames.tick(901_000_000);
    frames.tick(1_201_000_000);
    assert_eq!(gone.get(), 0);
    main.event_loop().dispatch().unwrap();
    assert_eq!(gone.get(), 1);
    assert!(!animator.is_hiding());
    assert!(changes.get() > 0);
    animator.show(&frames, look.open);
    assert!(frames.has_ticking_clients());
    drop(animator);
    assert!(!frames.has_ticking_clients());
}
