// SPDX-FileCopyrightText: 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause

use lawn_compositor::compositor::output_scale::OutputScale;
use lawn_toolkit::base::geometry::{PointF, Rect, RectF, Size};

#[test]
fn parsing_canonical_values_and_limits() {
    for (text, numerator) in [
        ("1.0", 120),
        ("1.25", 150),
        ("1.5", 180),
        ("1.75", 210),
        ("2.0", 240),
        ("4", 480),
    ] {
        let scale = OutputScale::parse(text).unwrap();
        assert_eq!(scale.numerator(), numerator);
        assert_eq!(scale.value(), f64::from(numerator) / 120.);
        assert_eq!(scale.integer_scale(), numerator.div_ceil(120) as i32);
    }
    for text in [
        "",
        "nan",
        "inf",
        "-1",
        "0",
        "0.99",
        "4.01",
        "1e0",
        "1.5x",
        " 1",
        "1.",
        "+1",
        "99999999999999999999999999",
        "1.5\n\n",
    ] {
        assert!(OutputScale::parse(text).is_none(), "{text:?}");
    }
    assert_eq!(OutputScale::parse("1.5001"), OutputScale::parse("1.5"));
    assert_eq!(OutputScale::parse("1.5\n"), OutputScale::parse("1.5"));
    assert!(OutputScale::from_numerator(0).is_none());
    assert!(OutputScale::from_numerator(u32::MAX).is_none());
}

#[test]
fn output_rounding_and_conservative_device_coverage() {
    let scale = OutputScale::parse("1.5").unwrap();
    assert_eq!(
        scale.logical_size(Size::new(1920, 1080)),
        Size::new(1280, 720)
    );
    assert_eq!(
        scale.logical_size(Size::new(1512, 817)),
        Size::new(1008, 545)
    );
    assert_eq!(
        scale.logical_size(Size::new(1513, 819)),
        Size::new(1009, 546)
    );
    assert_eq!(
        scale.device_coverage(RectF::new(100., 50., 800., 600.)),
        Rect::new(150, 75, 1200, 900)
    );
    assert_eq!(
        scale.device_coverage(RectF::new(0.25, 0.25, 1., 1.)),
        Rect::new(0, 0, 2, 2)
    );
    for numerator in [120, 150, 180, 210, 240] {
        let value = OutputScale::from_numerator(numerator).unwrap();
        for native in [
            Size::new(1920, 1080),
            Size::new(1512, 817),
            Size::new(1513, 819),
        ] {
            let logical = value.logical_size(native);
            let coverage = value.device_coverage(RectF::new(
                0.,
                0.,
                f64::from(logical.width),
                f64::from(logical.height),
            ));
            assert!(coverage.contains_rect(Rect::new(0, 0, native.width, native.height)));
            assert!(f64::from(coverage.width() - native.width) < value.value().ceil() + 1.);
        }
    }
    assert_eq!(
        scale.to_device(PointF::new(300., 200.)),
        PointF::new(450., 300.)
    );
}
