// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
use lawn_compositor::{
    shell::notification::notification_controls::close_button_glass,
    toolkit::{
        close_button_style::*,
        compositor_colors::{CompositorColor, provider, provider_for_mode},
    },
};
use lawn_toolkit::ui::{color_id::ColorId, color_provider::ColorProvider, theme::Theme};
#[test]
fn source_application_color_recipe_ids_and_all_bytes() {
    let light = Theme::default();
    let dark = Theme::dark();
    let l = provider(&light);
    let d = provider(&dark);
    let source_light = [
        0xd9000000, 0xff000000, 0x0a000000, 0x14000000, 0xffffffff, 0xffffffff, 0x2e000000,
        0x14000000, 0x1a000000, 0x14000000, 0x1f000000, 0xfffafafc, 0x1a000000, 0x80000000,
        0xd1f0f0f0, 0xccffffff, 0x73000000,
    ];
    let source_dark = [
        0xebffffff, 0xffffffff, 0x33000000, 0x4d000000, 0xff6c6c72, 0xff7c7c82, 0x59000000,
        0x4d000000, 0x66000000, 0x4d000000, 0x4d000000, 0xff242529, 0x1affffff, 0x8cffffff,
        0xa64d4d4d, 0x1affffff, 0x80ffffff,
    ];
    for (i, id) in CompositorColor::ALL.into_iter().enumerate() {
        assert_eq!(id as u16, ColorId::ApplicationFirst as u16 + i as u16);
        assert_eq!(l.get(id).argb(), source_light[i], "{id:?} light");
        assert_eq!(d.get(id).argb(), source_dark[i], "{id:?} dark");
    }
    assert_eq!(
        l.get(ColorId::Text),
        ColorProvider::new(&light).get(ColorId::Text)
    );
    assert_eq!(
        d.get(ColorId::Background),
        ColorProvider::new(&dark).get(ColorId::Background)
    );
    let overridden = provider_for_mode(&light, true);
    assert!(overridden.dark_mode());
    assert_eq!(
        overridden.get(CompositorColor::LevelTrackFill),
        d.get(CompositorColor::LevelTrackFill)
    );
}
#[test]
fn source_close_style_exact_double_values_and_raster_bytes() {
    for (dark, pressed, raised, want) in [
        (false, false, false, 0x4dffffff),
        (true, false, false, 0x1affffff),
        (false, false, true, 0x8cffffff),
        (true, false, true, 0x33ffffff),
        (false, true, false, 0x1a000000),
        (true, true, false, 0x2e000000),
        (false, true, true, 0x1a000000),
        (true, true, true, 0x2e000000),
    ] {
        assert_eq!(
            close_button_fill(dark, pressed, raised)
                .toolkit_color()
                .argb(),
            want
        );
    }
    assert_eq!(close_button_border(true).toolkit_color().argb(), 0x1fffffff);
    assert_eq!(
        close_button_border(false).toolkit_color().argb(),
        0x12000000
    );
    for dark in [false, true] {
        let glass = close_button_glass(dark);
        assert_eq!(glass.blur_sigma, CLOSE_BUTTON_BLUR_SIGMA as f32);
        assert_eq!(
            glass.tint_alpha,
            lawn_compositor::shell::shell_data::glass_fixed(CLOSE_BUTTON_GLASS_ALPHA)
        );
    }
}
