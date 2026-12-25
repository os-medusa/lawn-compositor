// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! Original sidebar glyphs and dropdown presentation; registers exact source SVG
//! masks with the existing Toolkit icon registry.
use lawn_toolkit::{base::geometry::RectF, ui::icon::Icon};
use std::sync::Once;
use xkbcommon::xkb::keysyms;
const GLYPHS: &[(&str, &str)] = &[
    (
        "Favorites",
        r#"<path d="m12 3 2.7 5.5 6.1.9-4.4 4.3 1 6.1-5.4-2.9-5.4 2.9 1-6.1-4.4-4.3 6.1-.9z"/>"#,
    ),
    (
        "All",
        r#"<path d="M4 4h6v6H4zM14 4h6v6h-6zM4 14h6v6H4zM14 14h6v6h-6z"/>"#,
    ),
    (
        "AudioVideo",
        r#"<path d="M9 17V6l10-2v11M9 8l10-2"/><ellipse cx="6.5" cy="17" rx="2.5" ry="2"/><ellipse cx="16.5" cy="15" rx="2.5" ry="2"/>"#,
    ),
    (
        "Development",
        r#"<path d="m7.5 7-5 5 5 5m9-10 5 5-5 5m-3-13-3 16"/>"#,
    ),
    (
        "Education",
        r#"<path d="m2 9 10-5 10 5-10 5zM6 11v5q6 5 12 0v-5m3-1v7"/>"#,
    ),
    (
        "Game",
        r#"<path d="M8 7h8q3 0 4 4l1 5q1 5-3 3l-4-3h-4l-4 3q-4 2-3-3l1-5q1-4 4-4zM6 11.5h4m-2-2v4m7-2h.15m2.5 2h.15"/>"#,
    ),
    (
        "Graphics",
        r#"<rect x="3" y="4" width="18" height="16" rx="2"/><path d="m4 18 6-7 4 4 2-2 4 4"/><circle cx="16" cy="9" r="1"/>"#,
    ),
    (
        "Network",
        r#"<circle cx="12" cy="12" r="9"/><ellipse cx="12" cy="12" rx="4" ry="9"/><path d="M3 12h18"/>"#,
    ),
    (
        "Office",
        r#"<path d="M6 3h8l4 4v14H6zM14 3v5h4M9 12h6m-6 4h6"/>"#,
    ),
    (
        "Science",
        r#"<path d="M9 3h6m-5 0v6L4.2 18q-1.3 3 1.5 3h12.6q2.8 0 1.5-3L14 9V3M7 15h10"/>"#,
    ),
    (
        "HealthFitness",
        r#"<path d="M12 20 4 12q-4-5 0-8 4-3 8 2 4-5 8-2 4 3 0 8zM7 11h3l1-2 2 5 1-3h3"/>"#,
    ),
    (
        "Settings",
        r#"<path d="M4 7h5m5 0h6M4 17h9m5 0h2"/><circle cx="11.5" cy="7" r="2.5"/><circle cx="15.5" cy="17" r="2.5"/>"#,
    ),
    (
        "System",
        r#"<rect x="3" y="4" width="18" height="13" rx="2"/><path d="M8 21h8m-4-4v4m-7-10h4l2-3 2.5 6 2-3h3.5"/>"#,
    ),
    (
        "Utility",
        r#"<path d="M20 4a5 5 0 0 1-6.4 6.6l-7.9 8q-2.6 2.5-4.1-.1-1-1.5.8-3.3l8.1-7.4A5 5 0 0 1 17 2.5l-3 3 2.7 2.1z"/>"#,
    ),
    (
        "Other",
        r#"<rect x="3" y="5" width="18" height="14" rx="3"/><path d="M7.5 12h.2m4.2 0h.2m4.2 0h.2"/>"#,
    ),
];
pub fn register_launchpad_glyphs() {
    static REGISTERED: Once = Once::new();
    REGISTERED.call_once(||{
    for (name,drawing) in GLYPHS{let svg=format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24"><g fill="none" stroke="black" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">{drawing}</g></svg>"#);Icon::register_glyph(format!("launchpad-nav-{name}"),svg.into_bytes());}
});
}
#[derive(Default)]
pub struct CategoryPicker {
    names: Vec<String>,
    glyphs: Vec<String>,
    index: i32,
    open: bool,
}
impl CategoryPicker {
    pub fn new() -> Self {
        Self {
            index: -1,
            ..Default::default()
        }
    }
    pub fn set_items(&mut self, names: Vec<String>, glyphs: Vec<String>) {
        if self.names == names && self.glyphs == glyphs {
            return;
        }
        self.close();
        self.names = names;
        self.glyphs = glyphs;
        self.set_current_index(0);
    }
    pub fn set_current_index(&mut self, i: i32) {
        self.index = if self.names.is_empty() {
            -1
        } else {
            i.clamp(0, self.names.len() as i32 - 1)
        };
    }
    pub fn index(&self) -> i32 {
        self.index
    }
    pub fn is_open(&self) -> bool {
        self.open
    }
    pub fn close(&mut self) {
        self.open = false;
    }
    pub fn toggle(&mut self, has_window: bool) {
        if self.open {
            self.close();
        } else if has_window && !self.names.is_empty() {
            self.open = true;
        }
    }
    pub fn key(&mut self, sym: u32, no_modifiers: bool, has_window: bool) -> bool {
        if !no_modifiers
            || !matches!(
                sym,
                keysyms::KEY_Up
                    | keysyms::KEY_Down
                    | keysyms::KEY_space
                    | keysyms::KEY_Return
                    | keysyms::KEY_KP_Enter
                    | keysyms::KEY_F4
            )
        {
            return false;
        }
        self.toggle(has_window);
        true
    }
    pub fn rows(&self) -> impl Iterator<Item = (&str, &str, bool)> {
        self.names.iter().enumerate().map(|(i, n)| {
            (
                n.as_str(),
                self.glyphs.get(i).map_or("", String::as_str),
                i as i32 == self.index,
            )
        })
    }
    pub fn geometry(w: f64, h: f64, label_h: f64) -> (RectF, RectF, RectF) {
        let label = h.min(label_h.ceil());
        (
            RectF::new(7., ((h - 18.) / 2.).round(), 18., 18.),
            RectF::new(w - 19., ((h - 12.) / 2.).round(), 12., 12.),
            RectF::new(31., ((h - label) / 2.).round(), (w - 53.).max(0.), label),
        )
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn all_source_glyphs_registered_and_picker_matches_source_geometry() {
        register_launchpad_glyphs();
        for (name, drawing) in GLYPHS {
            let r = lawn_toolkit::ui::icon::with_glyph_data(
                &format!("launchpad-nav-{name}"),
                18.,
                |data| String::from_utf8(data.to_vec()).unwrap(),
            )
            .unwrap();
            assert!(r.contains(drawing));
            assert!(r.contains("stroke-width=\"1.8\""));
        }
        let mut p = CategoryPicker::new();
        p.set_items(
            vec!["All".into(), "Games".into()],
            vec!["all".into(), "game".into()],
        );
        assert_eq!(p.index(), 0);
        p.set_current_index(9);
        assert_eq!(p.index(), 1);
        assert!(p.rows().last().unwrap().2);
        assert!(p.key(keysyms::KEY_F4, true, true));
        assert!(p.is_open());
        p.toggle(true);
        assert!(!p.is_open());
        assert_eq!(
            CategoryPicker::geometry(100., 32., 14.).2,
            RectF::new(31., 9., 47., 14.)
        );
    }
}
