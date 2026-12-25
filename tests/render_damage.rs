// SPDX-FileCopyrightText: 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause

//! Geometry-only regressions from tests/damage_test.cpp and
//! tests/color_management_protocol_test.cpp. No scene or GPU is mocked.
use lawn_compositor::render::{
    color_description::{ColorDescription, ColorPrimaries, ColorTransfer, common_output_encoding},
    damage::*,
    glass::{BackdropItem, GlassParams, GlassRim, samples_alike},
    output_render_context::OutputRenderContext,
};
use lawn_toolkit::base::{
    geometry::{Point, Rect, RectF, Size},
    region::Region,
};

fn ctx(viewport: Rect, scale: f64) -> OutputRenderContext {
    OutputRenderContext {
        output_id: "test".into(),
        logical_viewport: viewport,
        scale,
        ..Default::default()
    }
}

fn physical(rect: Rect, context: &OutputRenderContext, target: Size) -> Rect {
    physical_damage(&Region::from(rect), context, target)
}

#[test]
fn backdrop_reach_follows_glass_sigma() {
    let dock = GlassParams {
        enabled: true,
        blur_sigma: 30.0,
        displacement: 0.0,
        chroma: 0.0,
        ..Default::default()
    };
    let dock_reach = backdrop_reach(&dock, 1.0);
    assert!(dock_reach.shown < 200);
    assert!(dock_reach.read < 300);
    let light = GlassParams {
        blur_sigma: 1.2,
        ..dock
    };
    let light_reach = backdrop_reach(&light, 1.0);
    assert!(light_reach.shown < 20);
    assert!(light_reach.read < 25);
    assert_eq!(backdrop_quality(&dock, 1.0), 0.125);
    assert_eq!(backdrop_quality(&light, 1.0), 1.0);
}

#[test]
fn reflecting_rim_shows_change_across_glass() {
    let mut glass = GlassParams {
        enabled: true,
        displacement: 0.0,
        chroma: 0.0,
        rim: 1.0,
        ..Default::default()
    };
    let line = backdrop_reach(&glass, 1.0);
    glass.rim_style = GlassRim::Reflection;
    let reflection = backdrop_reach(&glass, 1.0);
    assert!(reflection.shown >= K_RIM_REFLECTION_REACH);
    assert_eq!(line.shown + K_RIM_REFLECTION_REACH, reflection.shown);
    assert_eq!(line.read, reflection.read);
    glass.rim = 0.0;
    assert_eq!(line.shown, backdrop_reach(&glass, 1.0).shown);
}

#[test]
fn item_bend_and_aura_extend_only_shown_reach() {
    let mut glass = GlassParams {
        enabled: true,
        displacement: 0.0,
        chroma: 0.0,
        ..Default::default()
    };
    let base = backdrop_reach(&glass, 1.0);
    let own = GlassParams {
        displacement: 64.0,
        chroma: 0.8,
        blur_sigma: 30.0, // Per-item sigma doesn't change shared blur.
        ..glass
    };
    let items = [BackdropItem {
        glass: Some(own),
        ..Default::default()
    }];
    let expected = backdrop_reach(
        &GlassParams {
            blur_sigma: glass.blur_sigma,
            ..own
        },
        1.0,
    );
    let extended = backdrop_reach_with_items(&glass, &items, 1.0);
    assert_eq!(extended.shown, expected.shown.max(base.shown));
    assert_eq!(extended.read, base.read);
    glass.aura_spread = 1.0;
    glass.aura_sigma = 100.0;
    let aura = backdrop_reach_with_items(&glass, &[], 1.0);
    assert_eq!(aura.shown, 301);
    assert_eq!(aura.read, base.read);
    glass.enabled = false;
    assert_eq!(
        backdrop_reach_with_items(&glass, &items, 1.0),
        backdrop_reach(&glass, 1.0)
    );
}

#[test]
fn samples_alike_separates_material_draw_from_capture() {
    let glass = GlassParams {
        enabled: true,
        ..Default::default()
    };
    let changed = GlassParams {
        tint_alpha: 0.3,
        displacement: 12.0,
        opacity: 0.5,
        ..glass
    };
    assert_ne!(glass, changed);
    assert!(samples_alike(&glass, &changed));
    for changed in [
        GlassParams {
            enabled: false,
            ..glass
        },
        GlassParams {
            blur_sigma: 3.0,
            ..glass
        },
        GlassParams {
            plain_sigma: 2.0,
            ..glass
        },
        GlassParams {
            ignores_opaque_backdrop: true,
            ..glass
        },
        GlassParams {
            aura_spread: 2.0,
            ..glass
        },
        GlassParams {
            aura_sigma: 2.0,
            ..glass
        },
        GlassParams {
            sample_reach: 20.0,
            ..glass
        },
    ] {
        assert!(!samples_alike(&glass, &changed));
    }
    assert_eq!(backdrop_support(&glass), 90.0);
    assert_eq!(
        backdrop_support(&GlassParams {
            sample_reach: 20.0,
            ..glass
        }),
        20.0
    );
    assert_eq!(
        backdrop_support(&GlassParams {
            sample_reach: 150.0,
            ..glass
        }),
        90.0
    );
    assert_eq!(
        backdrop_support(&GlassParams {
            enabled: false,
            plain_sigma: 2.0,
            ..glass
        }),
        6.0
    );
    assert_eq!(BackdropItem::default().opacity, 1.0);
    assert_eq!(BackdropItem::default().rect, RectF::default());
}

#[test]
fn repaint_covers_every_blur_it_reaches() {
    let context = ctx(Rect::new(100, 0, 200, 100), 2.0);
    let target = Size::new(400, 200);
    // Reverse the intersecting pair to exercise fixed-point growth.
    let samples = [
        Rect::new(125, 25, 20, 20),
        Rect::new(110, 10, 20, 20),
        Rect::new(250, 60, 10, 10),
    ];
    for (start, expected) in [
        (Rect::new(300, 0, 10, 10), Rect::new(300, 0, 10, 10)),
        (Rect::default(), Rect::default()),
        (Rect::new(0, 0, 30, 30), Rect::new(0, 0, 90, 90)),
        (Rect::new(0, 0, 100, 100), Rect::new(0, 0, 100, 100)),
    ] {
        assert_eq!(
            cover_samples_physical(start, &samples, &context, target),
            expected
        );
    }
}

#[test]
fn fractional_translated_and_rotated_physical_coverage() {
    let mut context = ctx(Rect::new(-100, 50, 80, 60), 1.25);
    let d = Rect::new(-99, 51, 2, 2);
    for (transform, target, expected) in [
        (0, Size::new(100, 75), Rect::new(1, 1, 4, 4)),
        (1, Size::new(75, 100), Rect::new(1, 95, 4, 4)),
        (2, Size::new(100, 75), Rect::new(95, 70, 4, 4)),
        (3, Size::new(75, 100), Rect::new(70, 1, 4, 4)),
    ] {
        context.transform = transform;
        assert_eq!(physical(d, &context, target), expected);
    }
    context.transform = 0;
    context.native_content_rect = Rect::new(10, 20, 100, 75);
    let target = Size::new(120, 120);
    assert_eq!(physical(d, &context, target), Rect::new(11, 21, 4, 4));
    assert!(physical(Rect::new(500, 500, 1, 1), &context, target).is_empty());
}

#[test]
fn logical_repaint_takes_in_everything_that_reaches_repaint() {
    for scale in [1.0_f64, 1.25, 1.5, 1.75, 2.0] {
        for transform in 0..4 {
            for letterboxed in [false, true] {
                let mut context = ctx(Rect::new(-40, 30, 24, 20), scale);
                context.transform = transform;
                let mut content =
                    Size::new((24.0 * scale).ceil() as i32, (20.0 * scale).ceil() as i32);
                if transform % 2 != 0 {
                    content = content.transposed();
                }
                let mut target = content;
                if letterboxed {
                    context.native_content_rect = Rect::from_origin_size(Point::new(3, 5), content);
                    target = target + Size::new(7, 9);
                }
                for damage in [Rect::new(-37, 33, 1, 1), Rect::new(-30, 40, 5, 3)] {
                    let repaint = physical(damage, &context, target);
                    let clip = logical_repaint(repaint, &context, target).unwrap();
                    for y in 30..50 {
                        for x in -40..-16 {
                            let rect = Rect::new(x, y, 1, 1);
                            if physical(rect, &context, target).intersects(repaint) {
                                assert!(
                                    clip.intersects(rect),
                                    "{scale} {transform} {letterboxed} {x} {y}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }
    let mut context = ctx(Rect::new(0, 0, 10, 10), 1.0);
    context.transform = 4;
    let target = Size::new(10, 10);
    let repaint = Rect::new(0, 0, 2, 2);
    assert!(logical_repaint(repaint, &context, target).is_none());
    assert_eq!(physical(repaint, &context, target), Rect::from(target));
}

#[test]
fn buffer_age_repairs_missing_frames_and_resets() {
    let mut history = BufferDamageHistory::default();
    let full = Rect::new(0, 0, 100, 100);
    let (a, b, c) = (
        Rect::new(1, 1, 2, 2),
        Rect::new(20, 20, 3, 3),
        Rect::new(40, 40, 4, 4),
    );
    assert_eq!(history.repair(a, 0, full), full);
    assert_eq!(history.repair(a, 2, full), full);
    history.presented(a);
    history.presented(b);
    assert_eq!(history.repair(c, 1, full), c);
    assert_eq!(history.repair(c, 2, full), b.united(c));
    assert_eq!(history.repair(c, 3, full), a.united(b).united(c));
    assert_eq!(history.repair(c, 4, full), full);
    history.reset();
    assert_eq!(history.repair(c, 2, full), full);
    for i in 0..17 {
        history.presented(Rect::new(i, i, 1, 1));
    }
    assert_eq!(history.repair(c, 17, full), Rect::new(1, 1, 43, 43));
    assert_eq!(history.repair(c, 18, full), full);
}

#[test]
fn mirror_uses_common_hdr_encoding_and_lower_white() {
    let high = ColorDescription {
        primaries: ColorPrimaries::Bt2020,
        transfer: ColorTransfer::Pq,
        mastering_max: 650,
        reference_white: 300,
        ..Default::default()
    };
    let low = ColorDescription {
        reference_white: 140,
        mastering_max: 1000,
        ..high
    };
    let mirror = common_output_encoding(high, low);
    assert_eq!(mirror.mastering_max, 650);
    assert_eq!(mirror.reference_white, 140);
    assert_eq!(mirror, common_output_encoding(low, high));
    assert_eq!(
        common_output_encoding(high, ColorDescription::default()),
        ColorDescription::default()
    );
    let unspecified = ColorDescription {
        reference_white: 0,
        mastering_max: 0,
        ..high
    };
    assert_eq!(
        common_output_encoding(high, unspecified).reference_white,
        203
    );
    assert_eq!(common_output_encoding(high, unspecified).mastering_max, 650);
    assert_eq!(common_output_encoding(high, high), high);
}

#[test]
fn backdrop_formulas_match_original_cpp_oracle() {
    let mut count = 0;
    for line in include_str!("fixtures/backdrop_reach_cpp.tsv")
        .lines()
        .filter(|line| !line.starts_with('#'))
    {
        let values: Vec<_> = line.split_whitespace().collect();
        assert_eq!(values.len(), 9);
        let enabled = values[0] == "1";
        let sigma: f32 = values[1].parse().unwrap();
        let scale: f64 = values[2].parse().unwrap();
        let reflect = values[3] == "1";
        let support: f32 = values[4].parse().unwrap();
        let quality: f32 = values[5].parse().unwrap();
        let kernel: i32 = values[6].parse().unwrap();
        let shown: i32 = values[7].parse().unwrap();
        let read: i32 = values[8].parse().unwrap();
        let glass = GlassParams {
            enabled,
            blur_sigma: sigma,
            plain_sigma: sigma,
            rim: if reflect { 1.0 } else { 0.0 },
            rim_style: if reflect {
                GlassRim::Reflection
            } else {
                GlassRim::Line
            },
            ..Default::default()
        };
        assert_eq!(
            backdrop_support(&glass).to_bits(),
            support.to_bits(),
            "{line}"
        );
        assert_eq!(
            backdrop_quality(&glass, scale).to_bits(),
            quality.to_bits(),
            "{line}"
        );
        assert_eq!(backdrop_kernel_reach(&glass, scale), kernel, "{line}");
        assert_eq!(
            backdrop_reach(&glass, scale),
            BackdropReach { shown, read },
            "{line}"
        );
        count += 1;
    }
    assert_eq!(count, 140);
}

#[test]
fn separated_physical_damage_and_history_do_not_create_a_bridge() {
    use lawn_compositor::render::damage::{cover_samples_region, physical_damage_region};
    let size = Size::new(400, 300);
    let context = OutputRenderContext {
        logical_viewport: Rect::new(100, 200, 200, 150),
        native_target_size: size,
        scale: 2.0,
        ..Default::default()
    };
    let a = Rect::new(110, 210, 2, 3);
    let b = Rect::new(290, 340, 2, 3);
    let exact = Region::from(a).united(&Region::from(b));
    let physical = physical_damage_region(&exact, &context, size);
    let ap = Rect::new(20, 20, 4, 6);
    let bp = Rect::new(380, 280, 4, 6);
    assert_eq!(physical, Region::from(ap).united(&Region::from(bp)));
    let gap = Rect::new(150, 100, 40, 20);
    assert!(!physical.intersects_rect(gap));
    assert_eq!(cover_samples_region(physical.clone(), &[gap]), physical);
    let mut history = BufferDamageHistory::default();
    history.presented_region(Region::from(ap));
    let repaired = history.repair_region(&Region::from(bp), 2, Rect::from(size));
    assert_eq!(repaired, physical);
    assert!(!repaired.intersects_rect(gap));
}
