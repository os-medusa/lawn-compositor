//! Shared private identity of a requested wallpaper source and extent.
//! Observe only at selection, request, file-event and completion boundaries,
//! never while sampling a retained scene picture.
use lawn_toolkit::base::geometry::Size;
use std::{
    ffi::OsString,
    fs,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
};

/// A practical observation of one regular file, not a content digest,
/// permission grant, immutable file descriptor, or security proof.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct SourceRevision {
    canonical_path: PathBuf,
    device: u64,
    inode: u64,
    bytes: u64,
    modified_s: i64,
    modified_ns: i64,
    changed_s: i64,
    changed_ns: i64,
}
impl SourceRevision {
    pub(super) fn observe(path: &Path) -> Option<Self> {
        let canonical_path = fs::canonicalize(path).ok()?;
        let metadata = canonical_path.metadata().ok()?;
        if !metadata.is_file() {
            return None;
        }
        Some(Self {
            canonical_path,
            device: metadata.dev(),
            inode: metadata.ino(),
            bytes: metadata.size(),
            modified_s: metadata.mtime(),
            modified_ns: metadata.mtime_nsec(),
            changed_s: metadata.ctime(),
            changed_ns: metadata.ctime_nsec(),
        })
    }

    fn matches_at(&self, path: &Path) -> bool {
        Self::observe(path).as_ref() == Some(self)
    }
}

/// All decoded pictures, including the local on-disk cache payload, are
/// identified by one captured source observation, original decoder path and
/// exact device extent. Distinct selected names can imply distinct decoders.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(in crate::shell) struct PictureKey {
    source: SourceRevision,
    // OsString equality preserves exactly the bytes encoded on disk.
    selected_path: OsString,
    width: i32,
    height: i32,
}
impl PictureKey {
    pub(super) fn new(source: SourceRevision, selected_path: &Path, size: Size) -> Option<Self> {
        if size.is_empty() {
            return None;
        }
        Some(Self {
            source,
            selected_path: selected_path.as_os_str().to_os_string(),
            width: size.width,
            height: size.height,
        })
    }

    pub(in crate::shell) fn observe(path: &Path, size: Size) -> Option<Self> {
        Self::new(SourceRevision::observe(path)?, path, size)
    }

    pub(in crate::shell) fn size(&self) -> Size {
        Size::new(self.width, self.height)
    }

    /// Local cache key derived from the captured observation only. A
    /// displayed/pending key must never change if the path later changes.
    /// Length-prefix the native path bytes (including non-UTF8/newlines);
    /// fixed-width numbers make the format independent of delimiters.
    pub(super) fn disk_key(&self, format_version: u32) -> Vec<u8> {
        let source = &self.source;
        let path = source.canonical_path.as_os_str().as_bytes();
        let mut key = b"LAWN-WALLPAPER-REVISION\0".to_vec();
        key.extend_from_slice(&format_version.to_le_bytes());
        key.extend_from_slice(&(path.len() as u64).to_le_bytes());
        key.extend_from_slice(path);
        let selected = self.selected_path.as_os_str().as_bytes();
        key.extend_from_slice(&(selected.len() as u64).to_le_bytes());
        key.extend_from_slice(selected);
        key.extend_from_slice(&source.device.to_le_bytes());
        key.extend_from_slice(&source.inode.to_le_bytes());
        key.extend_from_slice(&source.bytes.to_le_bytes());
        key.extend_from_slice(&source.modified_s.to_le_bytes());
        key.extend_from_slice(&source.modified_ns.to_le_bytes());
        key.extend_from_slice(&source.changed_s.to_le_bytes());
        key.extend_from_slice(&source.changed_ns.to_le_bytes());
        key.extend_from_slice(&self.width.to_le_bytes());
        key.extend_from_slice(&self.height.to_le_bytes());
        key
    }

    /// Decode/load a cached payload only for the requested revision. Both
    /// observations are worker/request boundaries, never a render-frame
    /// probe. A changed source cannot acquire a result under the old key.
    pub(super) fn read_current<T>(&self, read: impl FnOnce(&Path, Size) -> T) -> Option<T> {
        // Keep the existing decoder's extension/path semantics. In
        // particular, a selected .svg alias can name an extensionless file.
        let path = Path::new(&self.selected_path);
        if !self.source.matches_at(path) {
            return None;
        }
        let value = read(path, self.size());
        self.source.matches_at(path).then_some(value)
    }

    pub(in crate::shell) fn is_current(&self) -> bool {
        self.source.matches_at(Path::new(&self.selected_path))
    }

    /// The owner still checks its existing selection generation and
    /// exact latest requested key; at adoption it can also re-observe the
    /// selected name (rather than reconstruct the shown key from a path).
    pub(in crate::shell) fn matches_selection(&self, selected: &Path, size: Size) -> bool {
        self.size() == size
            && self.selected_path.as_os_str() == selected.as_os_str()
            && self.source.matches_at(selected)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::wallpaper::wallpaper_cache_files::{cached_or_decode, decode};
    use lawn_toolkit::{
        base::file,
        ui::bitmap::{Bitmap, Format},
    };
    use std::{
        cell::Cell,
        fs::{FileTimes, OpenOptions},
        os::unix::fs::symlink,
    };

    const EXTENT: Size = Size::new(16, 16);
    const C1: u32 = 0xff204060;
    const C2: u32 = 0xff805020;

    #[test]
    fn revision_distinguishes_same_path_same_size_and_preserved_mtime() {
        let tmp = file::temporary_directory(&std::env::temp_dir(), "wallpaper-revision-").unwrap();
        let selected = tmp.path().join("ordinary");
        let replacement = tmp.path().join("replacement");
        fs::write(&selected, b"old pixels").unwrap();
        fs::write(&replacement, b"new pixels").unwrap();
        let old_times = selected.metadata().unwrap();
        OpenOptions::new()
            .write(true)
            .open(&replacement)
            .unwrap()
            .set_times(FileTimes::new().set_modified(old_times.modified().unwrap()))
            .unwrap();
        let before = PictureKey::observe(&selected, EXTENT).unwrap();
        let shown_disk_key = before.disk_key(2);
        assert_eq!(PictureKey::observe(&selected, EXTENT), Some(before.clone()));

        // Both files exist before the rename, so their distinct inodes
        // cannot be explained by immediate reuse after removing the old one.
        fs::rename(&replacement, &selected).unwrap();
        let after = PictureKey::observe(&selected, EXTENT).unwrap();
        assert_eq!(before.source.canonical_path, after.source.canonical_path);
        assert_eq!(before.source.bytes, after.source.bytes);
        assert_eq!(
            (before.source.modified_s, before.source.modified_ns),
            (after.source.modified_s, after.source.modified_ns)
        );
        assert_ne!(before.source.inode, after.source.inode);
        assert_ne!(before, after);
        assert_ne!(shown_disk_key, after.disk_key(2));
        assert_eq!(
            before.disk_key(2),
            shown_disk_key,
            "shown identity did not re-stat"
        );
        assert!(!before.matches_selection(&selected, EXTENT));
        assert!(after.matches_selection(&selected, EXTENT));
    }

    #[test]
    fn submillisecond_and_change_time_fields_are_part_of_the_local_key() {
        let tmp =
            file::temporary_directory(&std::env::temp_dir(), "wallpaper-key-fields-").unwrap();
        let path = tmp.path().join("file");
        fs::write(&path, b"synthetic").unwrap();
        let mut old = PictureKey::observe(&path, EXTENT).unwrap();
        // Deterministic model independent of the fixture filesystem's
        // timestamp precision. Keep both mtime values in the same ms.
        old.source.modified_ns = 100;
        old.source.changed_ns = 200;
        let mut modified = old.clone();
        modified.source.modified_ns += 1;
        let mut changed = old.clone();
        changed.source.changed_ns += 1;
        assert_ne!(old, modified);
        assert_ne!(old, changed);
        assert_ne!(old.disk_key(2), modified.disk_key(2));
        assert_ne!(old.disk_key(2), changed.disk_key(2));
    }

    #[test]
    fn alias_extent_and_unavailable_observations_do_not_invent_a_picture_key() {
        let tmp = file::temporary_directory(&std::env::temp_dir(), "wallpaper-alias-").unwrap();
        let selected = tmp.path().join("selected\nname");
        let alias = tmp.path().join("alias");
        let other = tmp.path().join("other");
        fs::write(&selected, b"one").unwrap();
        fs::write(&other, b"two").unwrap();
        symlink(&selected, &alias).unwrap();
        let old = PictureKey::observe(&selected, EXTENT).unwrap();
        let aliased = PictureKey::observe(&alias, EXTENT).unwrap();
        assert_eq!(aliased.source, old.source);
        assert_ne!(aliased, old, "selected decoder paths must not alias keys");
        assert_ne!(aliased.disk_key(2), old.disk_key(2));
        assert!(!old.matches_selection(&alias, EXTENT));
        assert!(aliased.matches_selection(&alias, EXTENT));
        let mut alternate_spelling = tmp.path().as_os_str().to_os_string();
        alternate_spelling.push("//selected\nname");
        let alternate = PictureKey::observe(Path::new(&alternate_spelling), EXTENT).unwrap();
        assert_eq!(alternate.source, old.source);
        assert_ne!(alternate, old, "key equality must match raw disk-key bytes");
        assert_ne!(alternate.disk_key(2), old.disk_key(2));
        let larger = PictureKey::observe(&selected, Size::new(32, 16)).unwrap();
        assert_ne!(old, larger);
        assert_ne!(old.disk_key(2), larger.disk_key(2));
        assert_ne!(old.disk_key(2), old.disk_key(3), "separate disk format");
        assert!(PictureKey::observe(tmp.path(), EXTENT).is_none());
        assert!(PictureKey::observe(&selected, Size::default()).is_none());

        fs::remove_file(&alias).unwrap();
        assert!(PictureKey::observe(&alias, EXTENT).is_none());
        assert!(!aliased.is_current());
        symlink(&other, &alias).unwrap();
        let changed = PictureKey::observe(&alias, EXTENT).unwrap();
        assert_ne!(changed, old);
        assert_ne!(changed, aliased);
        assert!(!aliased.is_current());
        assert!(changed.matches_selection(&alias, EXTENT));
        assert!(!old.matches_selection(&alias, EXTENT));
        assert!(old.matches_selection(&selected, EXTENT));
    }

    #[test]
    fn original_svg_alias_decoder_path_survives_observation_and_retarget() {
        let tmp = file::temporary_directory(&std::env::temp_dir(), "wallpaper-svg-alias-").unwrap();
        let first = tmp.path().join("extensionless-first");
        let second = tmp.path().join("extensionless-second");
        let alias = tmp.path().join("selected.svg");
        let svg = |color: &str| {
            format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="16" height="16" fill="{color}"/></svg>"#
            )
        };
        fs::write(&first, svg("#204060")).unwrap();
        fs::write(&second, svg("#805020")).unwrap();
        symlink(&first, &alias).unwrap();
        let selected = PictureKey::observe(&alias, EXTENT).unwrap();
        let canonical = PictureKey::observe(&first, EXTENT).unwrap();
        assert_eq!(selected.source, canonical.source);
        assert_ne!(selected, canonical);
        let disk_key = selected.disk_key(2);
        assert_ne!(disk_key, canonical.disk_key(2));
        assert!(canonical.read_current(decode).unwrap().is_null());
        assert_eq!(selected.read_current(decode).unwrap().pixel(8, 8), C1);
        assert_eq!(
            cached_or_decode(&alias, EXTENT, Path::new("")).pixel(8, 8),
            C1
        );

        // Change only the selected name's target during the worker read.
        // The old canonical file still exists unchanged, so it cannot be
        // used as a substitute for rechecking the actual requested name.
        assert!(
            selected
                .read_current(|path, size| {
                    assert_eq!(path, alias.as_path());
                    let pixels = decode(path, size);
                    assert_eq!(pixels.pixel(8, 8), C1);
                    fs::remove_file(&alias).unwrap();
                    symlink(&second, &alias).unwrap();
                    pixels
                })
                .is_none()
        );
        assert!(canonical.is_current());
        assert!(!selected.is_current());
        assert!(selected.read_current(decode).is_none());
        let current = PictureKey::observe(&alias, EXTENT).unwrap();
        assert_ne!(current, selected);
        assert_eq!(current.read_current(decode).unwrap().pixel(8, 8), C2);
        assert_eq!(
            cached_or_decode(&alias, EXTENT, Path::new("")).pixel(8, 8),
            C2
        );
        assert!(current.matches_selection(&alias, EXTENT));
        assert_eq!(selected.disk_key(2), disk_key);
    }

    fn write_png(path: &Path, color: u32) {
        let mut image = Bitmap::new(EXTENT.width, EXTENT.height, Format::Argb32Premultiplied);
        image.fill(color);
        assert!(image.save_png(path));
    }

    #[test]
    fn worker_rejects_before_and_after_decode_and_owner_rejects_stale_adoption() {
        let tmp = file::temporary_directory(&std::env::temp_dir(), "wallpaper-worker-").unwrap();
        let selected = tmp.path().join("A.png");
        let replacement = tmp.path().join("B.png");
        write_png(&selected, C1);
        write_png(&replacement, C2);
        let old = PictureKey::observe(&selected, EXTENT).unwrap();
        let ready = old.read_current(decode).unwrap();
        assert_eq!(ready.pixel(8, 8), C1);
        assert!(old.matches_selection(&selected, EXTENT));

        // The real existing decoder is called, then the name is replaced
        // before the worker's post-decode validation.
        let read_calls = Cell::new(0);
        let stale = old.read_current(|path, size| {
            let decoded = decode(path, size);
            assert_eq!(decoded.pixel(8, 8), C1);
            read_calls.set(read_calls.get() + 1);
            fs::rename(&replacement, &selected).unwrap();
            decoded
        });
        assert!(stale.is_none());
        assert_eq!(read_calls.get(), 1);
        assert!(
            !old.matches_selection(&selected, EXTENT),
            "the earlier ready result is stale"
        );
        assert!(
            old.read_current(|_, _| {
                read_calls.set(read_calls.get() + 1);
                ready
            })
            .is_none()
        );
        assert_eq!(read_calls.get(), 1, "stale pre-check prevented decode");
        let new = PictureKey::observe(&selected, EXTENT).unwrap();
        assert_ne!(new, old);
        assert_eq!(new.read_current(decode).unwrap().pixel(8, 8), C2);
        assert!(new.matches_selection(&selected, EXTENT));
        assert_eq!(PictureKey::observe(&selected, EXTENT), Some(new));
    }

    #[test]
    fn removed_and_recreated_selected_file_keeps_old_key_immutable() {
        let tmp = file::temporary_directory(&std::env::temp_dir(), "wallpaper-missing-").unwrap();
        let selected = tmp.path().join("selected.png");
        let replacement = tmp.path().join("replacement.png");
        write_png(&selected, C1);
        write_png(&replacement, C2);
        let old = PictureKey::observe(&selected, EXTENT).unwrap();
        let disk = old.disk_key(2);
        fs::remove_file(&selected).unwrap();
        assert!(PictureKey::observe(&selected, EXTENT).is_none());
        assert!(!old.matches_selection(&selected, EXTENT));
        assert_eq!(old.disk_key(2), disk);
        fs::rename(&replacement, &selected).unwrap();
        let new = PictureKey::observe(&selected, EXTENT).unwrap();
        assert_ne!(new, old);
        assert_eq!(new.read_current(decode).unwrap().pixel(8, 8), C2);
        assert_eq!(old.disk_key(2), disk);
    }
}
