// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
pub struct Category {
    pub id: &'static str,
    pub label: &'static str,
    pub glyph: &'static str,
}
pub const FAVORITES: Category = Category {
    id: "Favorites",
    label: "Favorites",
    glyph: "launchpad-nav-Favorites",
};
macro_rules! categories { ($(($id:literal,$label:literal)),*)=>{[$(Category{id:$id,label:$label,glyph:concat!("launchpad-nav-",$id)}),*]};}
pub const CATEGORIES: [Category; 14] = categories!(
    ("All", "All applications"),
    ("AudioVideo", "Multimedia"),
    ("Development", "Development"),
    ("Education", "Education"),
    ("Game", "Games"),
    ("Graphics", "Graphics"),
    ("Network", "Internet"),
    ("Office", "Office"),
    ("Science", "Science"),
    ("HealthFitness", "Health and fitness"),
    ("Settings", "Settings"),
    ("System", "System"),
    ("Utility", "Utilities"),
    ("Other", "Other")
);
pub fn launchpad_categories(tags: &[String]) -> Vec<String> {
    let mut out: Vec<String> = CATEGORIES
        .iter()
        .filter(|c| {
            !matches!(c.id, "All" | "Other")
                && tags.iter().any(|t| {
                    t == c.id || (c.id == "AudioVideo" && matches!(t.as_str(), "Audio" | "Video"))
                })
        })
        .map(|c| c.id.into())
        .collect();
    if out.is_empty() {
        out.push("Other".into());
    }
    out
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn main_categories_are_fixed_and_aliases_and_vendor_tags_match_source() {
        assert_eq!(
            launchpad_categories(&[
                "Video".into(),
                "Audio".into(),
                "Utility".into(),
                "X-KDE".into(),
                "Other".into()
            ]),
            ["AudioVideo", "Utility"]
        );
        assert_eq!(
            launchpad_categories(&["All".into(), "Favorites".into()]),
            ["Other"]
        );
    }
}
