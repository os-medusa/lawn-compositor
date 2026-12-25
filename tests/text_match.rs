// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::shell::common::text_match::{contains_ignoring_case, to_lower};
#[test]
fn source_icu_simple_casefold_matches_qt_cases() {
    assert!(contains_ignoring_case("Terminal", "TERM"));
    assert!(contains_ignoring_case("Écran", "éc"));
    assert!(contains_ignoring_case("Σε", "σ"));
    assert!(contains_ignoring_case("ς", "Σ"));
    assert!(contains_ignoring_case("anything", ""));
    assert!(!contains_ignoring_case("Files", "fz"));
    assert!(!contains_ignoring_case("Straße", "STRASSE")); // simple fold, not full expansion
}
#[test]
fn source_root_lowercase_context_and_utf16_expansion() {
    assert_eq!(to_lower("ΟΣ"), "ος");
    assert_eq!(to_lower("İ"), "i\u{307}");
    let text = "İ".repeat(100);
    assert_eq!(to_lower(&text), "i\u{307}".repeat(100)); // force second allocation
    assert_eq!(to_lower("ABC🦀"), "abc🦀");
    assert_eq!(to_lower(""), "");
}
