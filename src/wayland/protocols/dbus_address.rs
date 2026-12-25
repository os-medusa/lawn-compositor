// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
fn valid_elements(
    text: &str,
    separator: char,
    minimum: usize,
    valid: impl Fn(&str) -> bool,
) -> bool {
    let mut count = 0;
    for element in text.split(separator) {
        if element.is_empty() || !valid(element) {
            return false;
        }
        count += 1;
    }
    count >= minimum
}
pub fn valid_bus_name(name: &str) -> bool {
    if name.len() > 255 {
        return false;
    }
    let unique_char = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-');
    if let Some(unique) = name.strip_prefix(':') {
        valid_elements(unique, '.', 2, |element| element.bytes().all(unique_char))
    } else {
        valid_elements(name, '.', 2, |element| {
            !element.as_bytes()[0].is_ascii_digit() && element.bytes().all(unique_char)
        })
    }
}
pub fn valid_object_path(path: &str) -> bool {
    let Some(path) = path.strip_prefix('/') else {
        return false;
    };
    path.is_empty()
        || valid_elements(path, '/', 1, |element| {
            element
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_')
        })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn source_dbus_names_and_paths_only_allow_original_ascii_elements() {
        for name in [
            "org.example.Editor",
            ":1.42",
            ":_a.-b",
            "org.-service",
            "a.b_2",
        ] {
            assert!(valid_bus_name(name), "{name}");
        }
        for name in [
            "",
            "a",
            "a.",
            "a..b",
            ".a",
            "a.2b",
            "2a.b",
            ":a",
            ":.a",
            ":a.",
            ":1..2",
            "org.ménu",
            "org.x y",
            "org.x/b",
        ] {
            assert!(!valid_bus_name(name), "{name}");
        }
        assert!(valid_bus_name(&format!("a.{}", "b".repeat(253))));
        assert!(!valid_bus_name(&format!("a.{}", "b".repeat(254))));
        for path in ["/", "/a", "/1/path_2", "/org/example/Editor"] {
            assert!(valid_object_path(path), "{path}");
        }
        for path in [
            "",
            "a",
            "//",
            "/a/",
            "/a//b",
            "/menu bar",
            "/a-b",
            "/a.b",
            "/é",
        ] {
            assert!(!valid_object_path(path), "{path}");
        }
    }
}
