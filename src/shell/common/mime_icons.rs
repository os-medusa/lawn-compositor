// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! Source: src/shell/common/mime_icons.cpp. This is its deliberately small
//! subset of globs2, not a full MIME detector (that gives different icons).
use lawn_toolkit::base::{paths, strings};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    sync::OnceLock,
};
struct Glob {
    weight: i32,
    kind: String,
    pattern: String,
    case_sensitive: bool,
}
#[derive(Default)]
struct MimeData {
    globs: Vec<Glob>,
    icons: BTreeMap<String, String>,
}
impl MimeData {
    fn load(dirs: impl IntoIterator<Item = PathBuf>) -> Self {
        let mut data = Self::default();
        for dir in dirs {
            if let Ok(globs) = fs::read_to_string(dir.join("globs2")) {
                for s in globs
                    .lines()
                    .filter(|s| !s.is_empty() && !s.starts_with('#'))
                {
                    let fields: Vec<_> = s.split(':').collect();
                    if fields.len() < 3 {
                        continue;
                    }
                    data.globs.push(Glob {
                        weight: fields[0].parse().unwrap_or(50),
                        kind: fields[1].into(),
                        pattern: fields[2].into(),
                        case_sensitive: fields.get(3).is_some_and(|s| s.contains("cs")),
                    });
                }
            }
            if let Ok(icons) = fs::read_to_string(dir.join("icons")) {
                for (k, v) in icons.lines().filter_map(|s| s.split_once(':')) {
                    data.icons.entry(k.into()).or_insert_with(|| v.into());
                }
            }
        }
        data
    }
    fn icon_of(&self, t: &str) -> String {
        self.icons
            .get(t)
            .cloned()
            .unwrap_or_else(|| t.replace('/', "-"))
    }
    fn icon(&self, p: &Path) -> String {
        if p.is_dir() {
            return self.icon_of("inode/directory");
        }
        let name = p.file_name().unwrap_or_default().to_string_lossy();
        let mut best: Option<&Glob> = None;
        for g in &self.globs {
            let (n, pat) = if g.case_sensitive {
                (name.to_string(), g.pattern.clone())
            } else {
                (name.to_ascii_lowercase(), g.pattern.to_ascii_lowercase())
            };
            let matches = if let Some(suffix) = pat.strip_prefix('*') {
                !suffix.contains(['*', '?', '[']) && n.ends_with(suffix)
            } else {
                !pat.contains(['*', '?', '[']) && n == pat
            };
            if matches
                && best.is_none_or(|b| (g.weight, g.pattern.len()) > (b.weight, b.pattern.len()))
            {
                best = Some(g);
            }
        }
        if let Some(best) = best {
            return self.icon_of(&best.kind);
        }
        if let Ok(mut file) = File::open(p) {
            let mut data = Vec::new();
            let _ = Read::by_ref(&mut file).take(512).read_to_end(&mut data);
            if !data.contains(&0) && strings::is_valid_utf8(&data) {
                return self.icon_of("text/plain");
            }
        }
        self.icon_of("application/octet-stream")
    }
}
pub fn mime_icon_name_for_file(path: &Path) -> String {
    static DATA: OnceLock<MimeData> = OnceLock::new();
    DATA.get_or_init(|| {
        MimeData::load(
            std::iter::once(paths::data_home())
                .chain(paths::data_directories())
                .map(|d| d.join("mime")),
        )
    })
    .icon(path)
}
#[cfg(test)]
mod tests {
    use super::*;
    use lawn_toolkit::base::file::TemporaryDirectory;
    #[test]
    fn ordered_glob_weight_length_case_and_binary_fallback() {
        let tmp = TemporaryDirectory::new().unwrap();
        let d = tmp.path();
        let a = d.join("first");
        let b = d.join("second");
        fs::create_dir(&a).unwrap();
        fs::create_dir(&b).unwrap();
        fs::write(
            a.join("globs2"),
            "60:kind/archive:*.tar.Z:cs\n60:kind/short:*.Z\n50:kind/bad:*.??\n",
        )
        .unwrap();
        fs::write(b.join("globs2"), "60:kind/later:*.tar.Z:cs\n").unwrap();
        fs::write(a.join("icons"), "kind/archive:first\n").unwrap();
        fs::write(b.join("icons"), "kind/archive:later\n").unwrap();
        let data = MimeData::load([a, b]);
        assert_eq!(data.icon(&d.join("a.tar.Z")), "first");
        assert_eq!(data.icon(&d.join("a.TAR.z")), "kind-short");
        assert_eq!(data.icon(d), "inode-directory");
        fs::write(d.join("unknown"), b"x").unwrap();
        assert_eq!(data.icon(&d.join("unknown")), "text-plain");
        fs::write(d.join("unknown"), b"\0x").unwrap();
        assert_eq!(data.icon(&d.join("unknown")), "application-octet-stream");
    }
}
