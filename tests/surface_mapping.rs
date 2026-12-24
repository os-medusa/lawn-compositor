// Copyright 2026 Reion Wong <reionwong@gmail.com>
// BSD-3-Clause; the original surface_test.cpp notices are preserved.
// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
// Upstream: chromium/src/components/exo/surface_unittest.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

use lawn_compositor::compositor::surface_mapping::{
    NO_SIZE, SurfaceMapping, Transform, ViewportError, clamp_damage,
};
use lawn_toolkit::base::{
    geometry::{PointF, Rect, RectF, Size},
    region::Region,
};

// Transferred from tests/surface_test.cpp and tests/viewporter_test.cpp.
// This tests their coordinate calculations, not the as-yet-unported Surface roles.
const TRANSFORMS: [Transform; 8] = [
    Transform::Normal,
    Transform::Rotate90,
    Transform::Rotate180,
    Transform::Rotate270,
    Transform::Flipped,
    Transform::FlippedRotate90,
    Transform::FlippedRotate180,
    Transform::FlippedRotate270,
];

#[test]
fn buffer_damage_is_mapped_through_scale() {
    let mut mapping = SurfaceMapping::default();
    mapping.buffer_scale = 2;
    let size = Size::new(64, 64);
    assert_eq!(mapping.content_size(size), Size::new(32, 32));
    assert_eq!(
        mapping.buffer_rect_to_surface(size, Rect::new(8, 16, 16, 32)),
        Rect::new(4, 8, 8, 16)
    );
}

#[test]
fn a_client_scale_acts_as_an_implicit_viewport() {
    let mut mapping = SurfaceMapping::default();
    mapping.set_client_scale(1.5);
    let size = Size::new(300, 150);
    assert_eq!(mapping.content_size(size), Size::new(200, 100));
    assert_eq!(
        mapping.buffer_rect_to_surface(size, Rect::new(30, 15, 60, 30)),
        Rect::new(20, 10, 40, 20)
    );
    mapping.crop = Some(RectF::new(0., 0., 150., 75.));
    assert_eq!(mapping.content_size(size), Size::new(100, 50));
    mapping.viewport = Some(Size::new(120, 60));
    assert_eq!(mapping.content_size(size), Size::new(120, 60));
    mapping.set_client_scale(-1.);
    assert_eq!(mapping.client_scale(), 1.);
}

#[test]
fn buffer_damage_is_mapped_through_transform() {
    let mut mapping = SurfaceMapping::default();
    mapping.buffer_transform = Transform::Rotate90;
    let size = Size::new(40, 20);
    assert_eq!(mapping.content_size(size), Size::new(20, 40));
    assert_eq!(
        mapping.buffer_rect_to_surface(size, Rect::new(0, 0, 10, 5)),
        Rect::new(0, 30, 5, 10)
    );
}

#[test]
fn damage_with_an_unbounded_rect_does_not_collapse() {
    let rect = clamp_damage(Rect::new(0, 0, i32::MAX, i32::MAX));
    assert_eq!(rect, Rect::new(0, 0, 0x3fff_ffff, 0x3fff_ffff));
    let mapping = SurfaceMapping::default();
    let damage = mapping.damage_region(NO_SIZE, &Region::from(rect), &Region::default());
    assert!(!damage.is_empty());
}

#[test]
fn set_viewport_and_crop_content_size() {
    let mut mapping = SurfaceMapping::default();
    let size = Size::new(1, 1);
    mapping.viewport = Some(Size::new(256, 256));
    assert_eq!(mapping.content_size(NO_SIZE), NO_SIZE);
    assert_eq!(mapping.content_size(size), Size::new(256, 256));
    mapping.viewport = Some(Size::new(512, 512));
    assert_eq!(mapping.content_size(size), Size::new(512, 512));
    assert_eq!(mapping.content_size(NO_SIZE), NO_SIZE);
    mapping.viewport = None;
    mapping.crop = Some(RectF::new(2., 2., 12., 12.));
    assert_eq!(mapping.content_size(Size::new(16, 16)), Size::new(12, 12));
}

#[test]
fn set_crop_and_buffer_transform() {
    let expected = [
        RectF::new(0.03125, 0.1875, 0.40625, 0.0625),
        RectF::new(0.875, 0.0625, 0.03125, 0.8125),
        RectF::new(0.5625, 0.75, 0.40625, 0.0625),
        RectF::new(0.09375, 0.125, 0.03125, 0.8125),
        RectF::new(0.5625, 0.1875, 0.40625, 0.0625),
        RectF::new(0.09375, 0.0625, 0.03125, 0.8125),
        RectF::new(0.03125, 0.75, 0.40625, 0.0625),
        RectF::new(0.875, 0.125, 0.03125, 0.8125),
    ];
    let size = Size::new(128, 64);
    let mut mapping = SurfaceMapping::default();
    for viewport in [false, true] {
        for scale in [1, 2] {
            let s = f64::from(scale);
            mapping.crop = Some(RectF::new(4. / s, 12. / s, 52. / s, 4. / s));
            mapping.buffer_scale = scale;
            mapping.viewport = viewport.then_some(Size::new(128, 64));
            for (transform, expected) in TRANSFORMS.into_iter().zip(expected) {
                mapping.buffer_transform = transform;
                assert_eq!(
                    mapping
                        .texture_mapping(size)
                        .map_rect_f(RectF::new(0., 0., 1., 1.)),
                    expected,
                    "{transform:?} scale {scale} viewport {viewport}"
                );
                assert_eq!(
                    mapping.content_size(size),
                    if viewport {
                        Size::new(128, 64)
                    } else {
                        Size::new(52 / scale, 4 / scale)
                    }
                );
            }
        }
    }
}

#[test]
fn hand_verifiable_mapping_and_damage() {
    let mut mapping = SurfaceMapping::default();
    let size = Size::new(400, 200);
    mapping.buffer_scale = 2;
    mapping.crop = Some(RectF::new(25., 10., 100., 50.));
    mapping.viewport = Some(Size::new(200, 100));
    assert_eq!(mapping.content_size(size), Size::new(200, 100));
    let transform = mapping.surface_to_buffer(size);
    assert_eq!(
        transform.map_rect_f(RectF::new(0., 0., 200., 100.)),
        RectF::new(50., 20., 200., 100.)
    );
    assert_eq!(
        transform.map(PointF::new(100., 50.)),
        PointF::new(150., 70.)
    );
    assert_eq!(
        mapping.buffer_rect_to_surface(size, Rect::new(45, 15, 15, 15)),
        Rect::new(0, 0, 10, 10)
    );
    mapping.crop = Some(RectF::new(25.25, 10.5, 100., 50.));
    assert_eq!(
        mapping.surface_to_buffer(size).map(PointF::default()),
        PointF::new(50.5, 21.)
    );
    assert_eq!(
        mapping.surface_rect_to_buffer(size, Rect::new(0, 0, 1, 1)),
        Rect::new(50, 21, 2, 1)
    );
    mapping.crop = None;
    mapping.viewport = None;
    assert_eq!(mapping.content_size(size), Size::new(200, 100));
    assert!(mapping.texture_mapping(size).is_identity());
}

#[test]
fn conservative_fractional_damage_for_all_transforms() {
    let size = Size::new(128, 64);
    let mut mapping = SurfaceMapping::default();
    mapping.buffer_scale = 2;
    mapping.crop = Some(RectF::new(2.25, 6.25, 26.5, 2.5));
    mapping.viewport = Some(Size::new(79, 11));
    for transform in TRANSFORMS {
        mapping.buffer_transform = transform;
        assert_eq!(
            mapping.buffer_rect_to_surface(size, Rect::new(0, 0, 128, 64)),
            Rect::new(0, 0, 79, 11),
            "{transform:?}"
        );
    }
}

#[test]
fn extreme_valid_scaling_does_not_lose_buffer_damage() {
    let mut mapping = SurfaceMapping::default();
    mapping.crop = Some(RectF::new(25., 10., 1., 1.));
    mapping.viewport = Some(Size::new(10_000_000, 10_000_000));
    assert_eq!(
        mapping.buffer_rect_to_surface(Size::new(400, 200), Rect::new(25, 10, 1, 1)),
        Rect::new(0, 0, 10_000_000, 10_000_000)
    );
}

#[test]
fn cached_viewport_validation_uses_committed_size_and_rotated_scale() {
    let mut mapping = SurfaceMapping::default();
    let size = Size::new(128, 64);
    mapping.crop = Some(RectF::new(2., 2., 12.5, 12.));
    assert_eq!(mapping.viewport_error(None, size), ViewportError::BadSize);
    mapping.viewport = Some(Size::new(12, 12));
    assert_eq!(mapping.viewport_error(None, size), ViewportError::None);
    mapping.buffer_transform = Transform::Rotate90;
    mapping.buffer_scale = 2;
    mapping.crop = Some(RectF::new(30., 4., 3., 4.));
    assert_eq!(
        mapping.viewport_error(None, size),
        ViewportError::OutOfBuffer
    );
    assert_eq!(
        mapping.viewport_error(Some(NO_SIZE), size),
        ViewportError::None
    );
    assert_eq!(
        mapping.viewport_error(Some(Size::new(128, 128)), size),
        ViewportError::None
    );
}

#[test]
fn buffer_damage_is_united_with_surface_damage() {
    let mut mapping = SurfaceMapping::default();
    mapping.buffer_scale = 2;
    let size = Size::new(64, 64);
    let a = Region::from(Rect::new(0, 0, 4, 4));
    let b = Region::from(Rect::new(8, 8, 8, 8));
    assert_eq!(
        mapping.damage_region(size, &a, &b),
        a + Region::from(Rect::new(4, 4, 4, 4))
    );
}
