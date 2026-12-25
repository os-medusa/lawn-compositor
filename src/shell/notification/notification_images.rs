// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_toolkit::{
    base::{
        geometry::{Rect, Size},
        paths,
        uuid::Uuid,
    },
    ui::bitmap::{Bitmap, Format, Scaling, scaled_size},
};
use std::{
    collections::BTreeSet,
    fs,
    os::unix::fs::PermissionsExt,
    path::{Component, Path, PathBuf},
};
pub const THUMBNAIL_PIXELS: i32 = 132;
pub type ImageData = (i32, i32, i32, bool, i32, i32, Vec<u8>);
#[derive(Clone, Default)]
pub struct ImageHint {
    width: i32,
    height: i32,
    row_stride: i32,
    has_alpha: bool,
    pixels: Vec<u8>,
}
impl ImageHint {
    pub fn from_data(
        (width, height, row_stride, has_alpha, bits, channels, pixels): ImageData,
    ) -> Option<Self> {
        if width <= 0
            || height <= 0
            || width > 4096
            || height > 4096
            || bits != 8
            || channels != if has_alpha { 4 } else { 3 }
            || row_stride < width * channels
            || (pixels.len() as i64)
                < i64::from(row_stride) * i64::from(height - 1)
                    + i64::from(width) * i64::from(channels)
        {
            return None;
        }
        Some(Self {
            width,
            height,
            row_stride,
            has_alpha,
            pixels,
        })
    }
    pub fn from_variant(v: &zbus::zvariant::OwnedValue) -> Option<Self> {
        Self::from_data(ImageData::try_from(v.try_clone().ok()?).ok()?)
    }
    pub fn to_bitmap(&self) -> Bitmap<'static> {
        let mut b = Bitmap::new(self.width, self.height, Format::Argb32Premultiplied);
        if b.is_null() {
            return b;
        }
        let n = if self.has_alpha { 4 } else { 3 };
        for y in 0..self.height {
            for x in 0..self.width {
                let offset = y as usize * self.row_stride as usize + x as usize * n;
                let data = &self.pixels[offset..offset + n];
                let a = if self.has_alpha {
                    u32::from(data[3])
                } else {
                    255
                };
                let premul = |v: u8| (u32::from(v) * a + 127) / 255;
                b.set_pixel(
                    x,
                    y,
                    (a << 24) | (premul(data[0]) << 16) | (premul(data[1]) << 8) | premul(data[2]),
                );
            }
        }
        b
    }
}
pub fn default_directory() -> PathBuf {
    paths::cache_home().join("cutefish/notification-images")
}
pub fn save(directory: &Path, b: &Bitmap) -> String {
    if b.is_null() {
        return String::new();
    }
    let _ = fs::create_dir_all(directory);
    if fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).is_err() {
        return String::new();
    }
    let thumbnail = if b.width() > THUMBNAIL_PIXELS && b.height() > THUMBNAIL_PIXELS {
        let s = scaled_size(
            b.size(),
            Size::new(THUMBNAIL_PIXELS, THUMBNAIL_PIXELS),
            Scaling::Cover,
        );
        b.scaled(s.width, s.height, true)
    } else {
        b.clone()
    };
    let side = thumbnail.width().min(thumbnail.height());
    let thumbnail = thumbnail.copy(Rect::new(
        (thumbnail.width() - side) / 2,
        (thumbnail.height() - side) / 2,
        side,
        side,
    ));
    let path = directory.join(format!("{}.png", Uuid::generate()));
    if thumbnail.save_png(&path) {
        path.to_string_lossy().into_owned()
    } else {
        String::new()
    }
}
fn clean(p: &Path) -> PathBuf {
    let mut res = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if res.file_name().is_some_and(|x| x != "..") {
                    res.pop();
                } else if !res.has_root() {
                    res.push("..");
                }
            }
            _ => res.push(c.as_os_str()),
        }
    }
    res
}
pub fn remove(directory: &Path, path: &str) {
    if path.is_empty() {
        return;
    }
    let p = clean(Path::new(path));
    if p.parent() == Some(clean(directory).as_path()) {
        let _ = fs::remove_file(p);
    }
}
pub fn prune(directory: &Path, keep: &[String]) {
    let kept: BTreeSet<_> = keep.iter().collect();
    if let Ok(rows) = fs::read_dir(directory) {
        for row in rows.flatten() {
            if !row.path().is_file() {
                continue;
            }
            let name = row.file_name();
            let name = name.to_string_lossy();
            if name.len() != 40
                || !name.ends_with(".png")
                || name.get(..36).is_none_or(|x| Uuid::parse(x).is_none())
            {
                continue;
            }
            if !kept.contains(&row.path().to_string_lossy().into_owned()) {
                let _ = fs::remove_file(row.path());
            }
        }
    }
}
