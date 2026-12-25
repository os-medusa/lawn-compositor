// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::shell::{
    menubar::menu_bar_backdrop::MenuBarBackdrop, wallpaper::bar_backdrop::*,
};
use lawn_toolkit::ui::{
    bitmap::{Bitmap, Format},
    geometry::Color,
};
use std::{cell::Cell, rc::Rc};
#[test]
fn source_bar_picture_samples_top_strip_and_exact_style_thresholds() {
    let mut sample = sample_color(Color::rgb(0x141414));
    assert!(style_for_sample(sample).use_light_foreground);
    assert!(!style_for_sample(sample).gradient_visible);
    sample = sample_color(Color::rgb(0xaaaaaa));
    let style = style_for_sample(sample);
    assert!(!style.use_light_foreground && style.gradient_visible);
    assert_eq!(
        style.gradient_color,
        Color {
            r: 255,
            g: 255,
            b: 255,
            a: 115
        }
    );
    sample = sample_color(Color::rgb(0x969696));
    sample.detail = 9.;
    let style = style_for_sample(sample);
    assert!(style.use_light_foreground && style.gradient_visible);
    assert_eq!(
        style.gradient_color,
        Color {
            r: 0,
            g: 0,
            b: 0,
            a: 77
        }
    );
    let mut stripes = Bitmap::new(512, 64, Format::Argb32Premultiplied);
    for y in 0..64 {
        for x in 0..512 {
            stripes.set_pixel(x, y, if y < 32 { 0xff102030 } else { 0xffffffff });
        }
    }
    let flat = sample_image(&stripes, 32);
    assert!(flat.valid);
    assert_eq!(
        (flat.red, flat.green, flat.blue, flat.detail),
        (16., 32., 48., 0.)
    );
    let kept = strip(&stripes, 32);
    assert_eq!((kept.width(), kept.height()), (256, 16));
    assert_eq!(sample_strip(&kept), flat);
    assert_eq!(strip(&stripes, 0).height(), 1);
    assert_eq!(sample_strip(&Bitmap::default()), Sample::default());
    let mut checker = Bitmap::new(2, 2, Format::Argb32Premultiplied);
    checker.set_pixel(0, 0, 0xff000000);
    checker.set_pixel(1, 0, 0xffffffff);
    checker.set_pixel(0, 1, 0xffffffff);
    checker.set_pixel(1, 1, 0xff000000);
    let sample = sample_strip(&checker);
    assert_eq!(
        (sample.red, sample.green, sample.blue, sample.detail),
        (127.5, 127.5, 127.5, 255.)
    );
    assert_eq!(style_for_sample(sample).mean_color, Color::rgb(0x808080));
    assert_eq!(GRADIENT_HEIGHT, 96);
}
#[test]
fn source_menu_bar_backdrop_reports_only_changed_verdict_and_color() {
    let backdrop = MenuBarBackdrop::default();
    let changes = Rc::new(Cell::new(0));
    let _s = backdrop.changed.connect({
        let changes = changes.clone();
        move |_| changes.set(changes.get() + 1)
    });
    assert!(!backdrop.is_valid());
    backdrop.set_color(Color::rgb(0x101820));
    assert!(backdrop.is_valid() && backdrop.use_light_foreground());
    assert_eq!(backdrop.mean_color(), Color::rgb(0x101820));
    backdrop.set_color(Color::rgb(0x101820));
    assert_eq!(changes.get(), 1);
    backdrop.set_color(Color::rgb(0xaaaaaa));
    assert!(!backdrop.use_light_foreground() && backdrop.style().gradient_visible);
    assert_eq!(changes.get(), 2);
    backdrop.set_unavailable();
    backdrop.set_unavailable();
    assert!(!backdrop.is_valid());
    assert_eq!(changes.get(), 3);
}
