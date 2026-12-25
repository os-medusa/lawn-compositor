// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
use lawn_compositor::{
    cursor::theme::{self, load, read_xcursor, valid_theme_name},
    input::cursor_shape::CursorShape,
};
use lawn_toolkit::base::{
    geometry::{Point, Size},
    uuid::Uuid,
};
use std::{
    fs,
    path::{Path, PathBuf},
};
struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("lawn-cursor-theme-{}", Uuid::generate()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn write(&self, name: &str, bytes: impl AsRef<[u8]>) {
        let path = self.0.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn words(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|n| n.to_le_bytes()).collect()
}
fn cursor_file() -> Vec<u8> {
    words(&[
        0x72756358, 16, 1, 1, 0xfffd0002, 24, 28, 36, 0xfffd0002, 24, 1, 2, 1, 1, 0, 37,
        0xff123456, 0xffabcdef,
    ])
}
fn load_at(dir: &Directory, shape: CursorShape, size: i32, name: &str) -> theme::LoadedCursor {
    theme::load_in_paths(shape, size, name, std::slice::from_ref(&dir.0))
}
#[test]
fn source_pixels_hotspot_delay_and_nominal() {
    let loaded = read_xcursor(&cursor_file(), 24);
    assert_eq!(loaded.nominal, Some(24));
    assert_eq!(loaded.frames.len(), 1);
    let frame = &loaded.frames[0];
    assert_eq!(frame.image.size(), Size::new(2, 1));
    assert_eq!(frame.image.pixel(0, 0), 0xff123456);
    assert_eq!(frame.image.pixel(1, 0), 0xffabcdef);
    assert_eq!(frame.hotspot, Point::new(1, 0));
    assert_eq!(frame.delay_ms, 37);
    assert_eq!(read_xcursor(&cursor_file(), 30).nominal, Some(24));
}
#[test]
fn source_rejects_every_truncation_and_invalid_size() {
    let bytes = cursor_file();
    for len in 0..bytes.len() {
        assert!(read_xcursor(&bytes[..len], 24).frames.is_empty(), "{len}");
    }
    let mut corrupt = bytes.clone();
    corrupt[12] = 0xff;
    corrupt[13] = 0xff;
    assert!(read_xcursor(&corrupt, 24).frames.is_empty());
    let mut corrupt = bytes.clone();
    corrupt[45] = 0xff;
    assert!(read_xcursor(&corrupt, 24).frames.is_empty());
    // xhot == width is invalid (not merely greater than width).
    let mut corrupt = bytes.clone();
    corrupt[52..56].copy_from_slice(&2u32.to_le_bytes());
    assert!(read_xcursor(&corrupt, 24).frames.is_empty());
}
#[test]
fn source_prefers_larger_on_tie_and_only_parses_selected_chunks() {
    let mut data = words(&[
        0x72756358,
        16,
        1,
        3,
        0xfffd0002,
        16,
        u32::MAX,
        0xfffd0002,
        32,
        52,
        0xfffd0002,
        32,
        92,
    ]);
    data.extend(words(&[36, 0xfffd0002, 32, 9, 1, 1, 0, 0, 0, 0xff000001]));
    data.extend(words(&[
        36, 0xfffd0002, 32, 10, 1, 1, 0, 0, 100000, 0xff000002,
    ]));
    let loaded = read_xcursor(&data, 24);
    assert_eq!(loaded.nominal, Some(32));
    assert_eq!(loaded.frames.len(), 2);
    assert_eq!(loaded.frames[0].delay_ms, 1);
    assert_eq!(loaded.frames[1].delay_ms, 60000);
    assert_eq!(loaded.frames[1].image.pixel(0, 0), 0xff000002);
    assert!(read_xcursor(&data, 16).frames.is_empty());
}
#[test]
fn source_accepts_extended_chunk_header_with_version_ignored() {
    let bytes = words(&[
        0x72756358, 20, 7, 1, 0xab, 0xfffd0002, 24, 32, 40, 0xfffd0002, 24, 99, 1, 1, 0, 0, 50,
        0xab, 0xff123456,
    ]);
    let loaded = read_xcursor(&bytes, 24);
    assert_eq!(loaded.frames.len(), 1);
    assert_eq!(loaded.frames[0].image.pixel(0, 0), 0xff123456);
}
#[test]
fn source_bounded_total_pixels_and_toc() {
    // 257 table entries reference one 256x256 frame. Reject the 257th frame
    // regardless of repeated offset, before exceeding the source's budget.
    let count = 257u32;
    let offset = 16 + 12 * count;
    let mut bytes = words(&[0x72756358, 16, 1, count]);
    for _ in 0..count {
        bytes.extend(words(&[0xfffd0002, 24, offset]));
    }
    bytes.extend(words(&[36, 0xfffd0002, 24, 1, 256, 256, 0, 0, 1]));
    bytes.resize(bytes.len() + 256 * 256 * 4, 0);
    assert!(read_xcursor(&bytes, 24).frames.is_empty());
}
#[test]
fn source_adwaita_fallback_to_pointer_and_hidden() {
    let dir = Directory::new();
    dir.write("Adwaita/cursors/left_ptr", cursor_file());
    let loaded = load_at(&dir, CursorShape::Wait, 24, "default");
    assert_eq!(loaded.frames.len(), 1);
    assert_eq!(loaded.frames[0].image.pixel(0, 0), 0xff123456);
    assert_eq!(loaded.provider.as_deref(), Some("Adwaita"));
    assert!(
        load_at(&dir, CursorShape::Hidden, 24, "default")
            .frames
            .is_empty()
    );
}
#[test]
fn source_missing_theme_keeps_pointer_visible() {
    let dir = Directory::new();
    let loaded = load_at(&dir, CursorShape::Default, 24, "default");
    assert_eq!(loaded.frames.len(), 1);
    assert_eq!(loaded.nominal, Some(24));
    assert!(loaded.provider.is_none());
    let frame = &loaded.frames[0];
    assert_eq!(frame.image.size(), Size::new(24, 24));
    assert!(!frame.image.is_null());
    assert_eq!(frame.hotspot, Point::new(1, 1));
}
#[test]
fn source_inheritance_and_legacy_shape_aliases() {
    let dir = Directory::new();
    dir.write("Child/index.theme", "[Icon Theme]\nInherits=Parent\n");
    dir.write("Parent/cursors/hand2", cursor_file());
    let loaded = load_at(&dir, CursorShape::Pointer, 24, "Child");
    assert_eq!(loaded.frames.len(), 1);
    assert_eq!(loaded.provider.as_deref(), Some("Parent"));
    assert_eq!(loaded.frames[0].image.pixel(0, 0), 0xff123456);
}
#[test]
fn source_cycles_and_invalid_names_fall_back() {
    let dir = Directory::new();
    dir.write("Loop/index.theme", "[Icon Theme]\nInherits=Loop\n");
    assert!(
        !load_at(&dir, CursorShape::Default, 24, "Loop")
            .frames
            .is_empty()
    );
    for name in ["../escape", "/absolute", "..", ".", "a\\b", "\0", ""] {
        assert!(!valid_theme_name(name));
        assert!(
            !load_at(&dir, CursorShape::Default, 24, name)
                .frames
                .is_empty()
        );
    }
    assert!(valid_theme_name(&"é".repeat(255)));
    assert!(!valid_theme_name(&"🦀".repeat(128)));
}
#[test]
fn source_every_standard_shape_has_visible_premultiplied_fallback() {
    use CursorShape::*;
    let dir = Directory::new();
    let shapes = [
        Default,
        ContextMenu,
        Help,
        Pointer,
        Progress,
        Wait,
        Cell,
        Crosshair,
        Text,
        VerticalText,
        Alias,
        Copy,
        Move,
        NoDrop,
        NotAllowed,
        Grab,
        Grabbing,
        EResize,
        NResize,
        NeResize,
        NwResize,
        SResize,
        SeResize,
        SwResize,
        WResize,
        EwResize,
        NsResize,
        NeswResize,
        NwseResize,
        ColResize,
        RowResize,
        AllScroll,
        ZoomIn,
        ZoomOut,
    ];
    for shape in shapes {
        for size in [24, 32, 48, 64] {
            let loaded = load_at(&dir, shape, size, "default");
            assert!(!loaded.frames.is_empty(), "{shape:?} {size}");
            for frame in loaded.frames {
                assert!(!frame.image.is_null());
                assert!(frame.image.rect().contains(frame.hotspot));
                let mut visible = false;
                for bytes in frame.image.bits().chunks_exact(4) {
                    assert!(bytes[..3].iter().all(|v| *v <= bytes[3]));
                    visible |= bytes[3] != 0;
                }
                assert!(visible);
            }
        }
    }
}
#[test]
fn source_path_expansion_deduplication_and_search_order() {
    let first = Directory::new();
    let second = Directory::new();
    first.write("Theme/cursors/hand2", cursor_file());
    let mut canonical = cursor_file();
    let end = canonical.len() - 8;
    canonical[end..end + 4].copy_from_slice(&0xff010203u32.to_le_bytes());
    second.write("Theme/cursors/pointer", canonical);
    theme::set_theme_paths_for_testing(vec![
        first.0.clone(),
        first.0.clone(),
        second.0.clone(),
        PathBuf::from("~/custom-icons"),
    ]);
    let paths = theme::theme_paths();
    assert_eq!(&paths[..2], &[first.0.clone(), second.0.clone()]);
    assert!(paths[2].ends_with(Path::new("custom-icons")));
    let loaded = load(CursorShape::Pointer, 24, "Theme");
    assert_eq!(loaded.provider.as_deref(), Some("Theme"));
    assert_eq!(loaded.frames[0].image.pixel(0, 0), 0xff010203);
    theme::set_theme_paths_for_testing(vec![]);
}
