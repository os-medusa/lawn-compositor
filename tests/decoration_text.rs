// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
// Source tests/text_test.cpp (same native font/ICU/HarfBuzz pipeline).
use lawn_compositor::{decoration::text::TextRenderer, render::renderer::Color};
use lawn_toolkit::base::geometry::Size;
const WHITE: Color = Color {
    r: 1.,
    g: 1.,
    b: 1.,
    a: 1.,
};
fn pixels(r: &TextRenderer, s: &str) -> Vec<u8> {
    r.render_text(s, 14, WHITE, 1.).bits().to_vec()
}
#[test]
fn empty_and_invalid_safe_without_gui() {
    let r = TextRenderer::new();
    assert!(r.available());
    for s in [(" ", 0), ("", 14), ("Title", -1), ("Title", 129)] {
        assert!(r.text_size(s.0, s.1).is_empty());
    }
    assert!(r.elide_text("Title", 14, 0).is_empty());
}
#[test]
fn independent_font_lifetimes_and_size_changes() {
    let r = TextRenderer::new();
    let title = "Editor — 中文 — العربية";
    let expected = pixels(&r, title);
    assert!(!expected.is_empty());
    for _ in 0..3 {
        let temp = TextRenderer::new();
        assert_eq!(temp.text_size(title, 14), r.text_size(title, 14));
        assert!(!temp.render_text(title, 18, WHITE, 1.).size().is_empty());
        assert_eq!(temp.text_size(title, 14), r.text_size(title, 14));
        assert_eq!(pixels(&r, title), expected);
    }
}
#[test]
fn proportional_glyphs_and_premultiplied_coverage() {
    let r = TextRenderer::new();
    assert!(r.text_size("WWW", 14).width > r.text_size("iii", 14).width);
    let img = r.render_text(
        "Title",
        14,
        Color {
            r: 1.,
            g: 0.5,
            b: 0.25,
            a: 0.5,
        },
        1.,
    );
    assert_eq!(img.size(), r.text_size("Title", 14));
    assert!(img.bits().chunks_exact(4).any(|p| p[3] > 0 && p[3] < 120));
    assert!(
        img.bits()
            .chunks_exact(4)
            .all(|p| p[..3].iter().all(|&v| v <= p[3]) && p[3] <= 128)
    );
}
#[test]
fn unicode_scripts_shape_and_format_controls_have_no_metrics() {
    let r = TextRenderer::new();
    assert_ne!(pixels(&r, "中文"), pixels(&r, "标题"));
    assert_eq!(pixels(&r, "é"), pixels(&r, "e\u{301}"));
    assert_ne!(pixels(&r, "سلام"), pixels(&r, "س ل ا م"));
    assert_ne!(pixels(&r, "אבג"), pixels(&r, "גבא"));
    assert_eq!(pixels(&r, "אבג"), pixels(&r, "\u{202d}גבא\u{202c}"));
    for s in [
        "\u{202d}\u{202c}",
        "\u{2066}\u{2069}",
        "\u{200e}\u{200f}\u{061c}",
    ] {
        assert!(r.text_size(s, 14).is_empty());
        assert!(pixels(&r, s).is_empty());
    }
    let isolated = "\u{2067}אבג\u{2069}";
    assert_eq!(r.text_size("אבג", 14), r.text_size(isolated, 14));
    assert_eq!(pixels(&r, "אבג"), pixels(&r, isolated));
    assert!(
        pixels(&r, "Editor — 中文 — العربية — 😀")
            .iter()
            .any(|&v| v != 0)
    );
}
#[test]
fn grapheme_elision_and_bounded_single_line() {
    let r = TextRenderer::new();
    let s = "A e\u{301} 中文 👩‍💻 العربية document title";
    let boundaries = [
        "",
        "A",
        "A ",
        "A e\u{301}",
        "A e\u{301} ",
        "A e\u{301} 中",
        "A e\u{301} 中文",
        "A e\u{301} 中文 ",
        "A e\u{301} 中文 👩‍💻",
    ];
    for w in 1..r.text_size(s, 14).width {
        let t = r.elide_text(s, 14, w);
        assert!(r.text_size(&t, 14).width <= w);
        if let Some((prefix, _)) = t.split_once('…') {
            assert!(s.starts_with(prefix));
            if prefix.len() <= boundaries.last().unwrap().len() {
                assert!(boundaries.contains(&prefix));
            }
        } else {
            assert!(t.is_empty());
        }
    }
    assert_eq!(r.elide_text(s, 14, 1000), s);
    assert_eq!(r.elide_text(s, 14, r.text_size("…", 14).width), "…");
    assert_eq!(
        pixels(&r, "a\nb\rc\td\u{2028}e\u{2029}f"),
        pixels(&r, "a b c d e f")
    );
    assert_eq!(
        r.text_size(&"a".repeat(100000), 14),
        r.text_size(&"a".repeat(4096), 14)
    );
}
#[test]
fn colored_bitmap_strikes_and_fractional_density() {
    let r = TextRenderer::new();
    let i = r.render_text("😀👩‍💻", 14, WHITE, 1.);
    assert!(!i.size().is_empty());
    assert!(i.size().height < 30);
    assert!(
        i.bits()
            .chunks_exact(4)
            .any(|p| p[0] != p[1] || p[1] != p[2])
    );
    assert!(
        i.bits()
            .chunks_exact(4)
            .all(|p| p[..3].iter().all(|&v| v <= p[3]))
    );
    for s in ["Fractional title", "العربية 中文", "😀👩‍💻"] {
        let elided = r.elide_text(s, 14, 70);
        let logical = r.text_size(&elided, 14);
        for d in [1., 2., 3., 4., 1.25, 1.5, 1.75, 1.] {
            let img = r.render_text(&elided, 14, WHITE, d);
            assert_eq!(
                img.size(),
                Size::new(
                    (logical.width as f64 * d).ceil() as i32,
                    (logical.height as f64 * d).ceil() as i32
                )
            );
            assert!(img.bits().chunks_exact(4).any(|p| p[3] > 0));
            assert_eq!(r.text_size(&elided, 14), logical);
        }
    }
}
