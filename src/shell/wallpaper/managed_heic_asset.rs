// SPDX-License-Identifier: BSD-3-Clause
//! Faithful Rust port of the user-owned Medusa Core shared selector
//! cutefish-services/appearance/include/medusa/wallpaper/heic_asset.h
//! (215bb9d1428812b260df332c0f0659846a905a07, blob 76b78dc811167118f0f576134c07a74db43c3a77).
//! The registered cover remains the selection; this reads only the existing
//! managed JPEG stills/sidecar. No HEIC import, network location or persistence.
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::Read,
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Component, Path, PathBuf},
};
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SolarAnchor {
    pub altitude: f64,
    pub azimuth: f64,
    pub index: i32,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Asset {
    pub name: Vec<u8>,
    pub cover: PathBuf,
    pub primary: i32,
    pub posters: BTreeMap<i32, PathBuf>,
    pub times: Vec<(f64, i32)>,
    pub solar: Vec<SolarAnchor>,
    pub light: Option<i32>,
    pub dark: Option<i32>,
}
fn digest(id: &[u8]) -> bool {
    id.len() == 64
        && id
            .iter()
            .all(|c| c.is_ascii_digit() || matches!(*c, b'a'..=b'f'))
}
fn managed_cover(file: &Path, root: &Path) -> bool {
    if !root.is_absolute()
        || !file.is_absolute()
        || file.components().any(|c| matches!(c, Component::ParentDir))
    {
        return false;
    }
    let normalized: PathBuf = file.components().collect();
    let Some(dir) = file.parent() else {
        return false;
    };
    normalized.as_os_str().as_bytes() == file.as_os_str().as_bytes()
        && file.file_name().is_some_and(|n| n == "cover.jpg")
        && dir.parent() == Some(root)
        && dir.file_name().is_some_and(|n| digest(n.as_bytes()))
}
fn regular(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|st| st.is_file() && st.len() > 0)
}
fn small_file(path: &Path, limit: usize) -> Option<Vec<u8>> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)
        .ok()?;
    let st = file.metadata().ok()?;
    if !st.is_file() || st.len() == 0 || st.len() > limit as u64 {
        return None;
    }
    let mut bytes = vec![0u8; st.len() as usize];
    file.read_exact(&mut bytes).ok()?;
    Some(bytes)
}
fn number<T: std::str::FromStr>(s: &[u8]) -> Option<T> {
    if s.is_empty() || s[0] == b'+' {
        return None;
    }
    std::str::from_utf8(s).ok()?.parse().ok()
}
fn still(i: i32) -> String {
    format!("still-{i:04}.jpg")
}
fn title(s: &[u8]) -> bool {
    !s.is_empty()
        && s.len() <= 255
        && s != b"."
        && s != b".."
        && !s
            .iter()
            .any(|c| *c < 32 || *c == 127 || *c == b'/' || *c == b'\\')
}
type Vec3 = [f64; 3];
const RAD: f64 = std::f64::consts::PI / 180.;
fn direction(alt: f64, az: f64) -> Vec3 {
    let h = alt * RAD;
    let a = az * RAD;
    [h.cos() * a.sin(), h.cos() * a.cos(), h.sin()]
}
fn remainder(x: f64, y: f64) -> f64 {
    x - (x / y).round_ties_even() * y
}
fn sun(now: i64, latitude: f64, longitude: f64) -> Vec3 {
    let d = now as f64 / 86400. - 10957.5;
    let g = remainder(357.528 + 0.9856003 * d, 360.) * RAD;
    let lam = remainder(
        280.460 + 0.9856474 * d + 1.915 * g.sin() + 0.020 * (2. * g).sin(),
        360.,
    ) * RAD;
    let eps = (23.439 - 0.0000004 * d) * RAD;
    let phi = latitude * RAD;
    let dec = (eps.sin() * lam.sin()).asin();
    let ra = (eps.cos() * lam.sin()).atan2(lam.cos());
    let h = remainder(280.46061837 + 360.98564736629 * d + longitude, 360.) * RAD - ra;
    [
        -dec.cos() * h.sin(),
        dec.sin() * phi.cos() - dec.cos() * h.cos() * phi.sin(),
        dec.sin() * phi.sin() + dec.cos() * h.cos() * phi.cos(),
    ]
}
#[allow(unsafe_code)]
fn local_phase(now: i64) -> Option<f64> {
    let time = libc::time_t::try_from(now).ok()?;
    let mut local = std::mem::MaybeUninit::<libc::tm>::uninit();
    // SAFETY: localtime_r writes the supplied tm on success, and both pointers
    // are live for the complete call; no global locale mutation is performed.
    if unsafe { libc::localtime_r(&time, local.as_mut_ptr()) }.is_null() {
        return None;
    }
    // SAFETY: a non-null result means tm is initialized by localtime_r.
    let local = unsafe { local.assume_init() };
    Some(
        (f64::from(local.tm_hour) * 3600.
            + f64::from(local.tm_min) * 60.
            + f64::from(local.tm_sec))
            / 86400.,
    )
}
impl Asset {
    pub fn load(selected: &Path, managed_root: &Path) -> Option<Self> {
        if !managed_cover(selected, managed_root) {
            return None;
        }
        let dir = selected.parent()?;
        if !fs::symlink_metadata(managed_root).ok()?.is_dir() {
            return None;
        }
        let st = fs::symlink_metadata(dir).ok()?;
        if !st.is_dir() || st.uid() != rustix::process::getuid().as_raw() || !regular(selected) {
            return None;
        }
        let tag = small_file(&dir.join(".medusa-heic-v1"), 65)?;
        let mut expected = dir.file_name()?.as_bytes().to_vec();
        expected.push(b'\n');
        if tag != expected {
            return None;
        }
        let bytes = small_file(&dir.join("asset.tsv"), 256 * 1024)?;
        if bytes.contains(&0) {
            return None;
        }
        let mut a = Self {
            name: vec![],
            cover: selected.to_path_buf(),
            primary: -1,
            posters: BTreeMap::new(),
            times: vec![],
            solar: vec![],
            light: None,
            dark: None,
        };
        for (index, line) in bytes.split(|c| *c == b'\n').enumerate() {
            if index == 0 {
                if line != b"MEDUSA_HEIC\t1" {
                    return None;
                }
                continue;
            }
            if line.is_empty() {
                continue;
            }
            if index + 1 > 2600 || line.len() > 520 {
                return None;
            }
            let fields: Vec<_> = line.split(|c| *c == b'\t').collect();
            match fields.as_slice() {
                [b"n", name] if a.name.is_empty() && title(name) => a.name = name.to_vec(),
                [b"v", idx, file] if a.posters.len() < 512 => {
                    let idx = number::<i32>(idx)?;
                    if !(0..=9999).contains(&idx) || *file != still(idx).as_bytes() {
                        return None;
                    }
                    if a.posters.insert(idx, dir.join(still(idx))).is_some() {
                        return None;
                    }
                }
                [b"d", primary] if a.primary < 0 => {
                    a.primary = number(primary)?;
                    if a.primary < 0 {
                        return None;
                    }
                }
                [b"t", phase, idx] if a.times.len() < 1024 => {
                    let phase = number::<f64>(phase)?;
                    if !(0.0..=1.0).contains(&phase) {
                        return None;
                    }
                    a.times
                        .push((if phase == 1. { 0. } else { phase }, number(idx)?));
                }
                [b"s", alt, az, idx] if a.solar.len() < 1024 => {
                    let altitude = number::<f64>(alt)?;
                    let azimuth = number::<f64>(az)?;
                    if !(-90.0..=90.0).contains(&altitude) || !(-360.0..=360.0).contains(&azimuth) {
                        return None;
                    }
                    a.solar.push(SolarAnchor {
                        altitude,
                        azimuth,
                        index: number(idx)?,
                    });
                }
                [b"a", theme, idx] if *theme == b"light" || *theme == b"dark" => {
                    let slot = if *theme == b"light" {
                        &mut a.light
                    } else {
                        &mut a.dark
                    };
                    if slot.is_some() {
                        return None;
                    }
                    *slot = Some(number(idx)?);
                }
                _ => return None,
            }
        }
        let has = |idx| a.posters.contains_key(&idx);
        if !has(a.primary)
            || a.light.is_some_and(|idx| !has(idx))
            || a.dark.is_some_and(|idx| !has(idx))
            || a.times.iter().any(|(_, idx)| !has(*idx))
            || a.solar.iter().any(|anchor| !has(anchor.index))
        {
            return None;
        }
        a.times.sort_by(|x, y| x.0.partial_cmp(&y.0).unwrap());
        if a.name.is_empty() {
            a.name = b"HEIC".to_vec();
        }
        Some(a)
    }
    pub fn needs_clock(&self) -> bool {
        !self.times.is_empty() || !self.solar.is_empty()
    }
    pub fn select(&self, now: i64, is_dark: bool, coords: Option<(f64, f64)>) -> PathBuf {
        self.select_at_phase(
            now,
            is_dark,
            coords,
            if self.times.is_empty() {
                None
            } else {
                local_phase(now)
            },
        )
    }
    fn select_at_phase(
        &self,
        now: i64,
        is_dark: bool,
        coords: Option<(f64, f64)>,
        phase: Option<f64>,
    ) -> PathBuf {
        let mut idx = (if is_dark { self.dark } else { self.light }).unwrap_or(self.primary);
        if !self.times.is_empty() {
            if let Some(phase) = phase {
                let next = self.times.partition_point(|entry| entry.0 <= phase);
                idx = if next == 0 {
                    self.times.last().unwrap().1
                } else {
                    self.times[next - 1].1
                };
            }
        }
        if !self.solar.is_empty() {
            if let Some((lat, lon)) =
                coords.filter(|(lat, lon)| lat.abs() <= 90. && lon.abs() <= 180.)
            {
                let v = sun(now, lat, lon);
                let mut best = -2.;
                for anchor in &self.solar {
                    let w = direction(anchor.altitude, anchor.azimuth);
                    let d = v[0] * w[0] + v[1] * w[1] + v[2] * w[2];
                    if d > best {
                        best = d;
                        idx = anchor.index;
                    }
                }
            }
        }
        self.posters
            .get(&idx)
            .filter(|path| regular(path))
            .cloned()
            .unwrap_or_else(|| self.cover.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    struct Fixture {
        root: PathBuf,
        dir: PathBuf,
        cover: PathBuf,
    }
    impl Fixture {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!(
                "lawn-managed-heic-{}",
                lawn_toolkit::base::uuid::Uuid::generate()
            ));
            let id = "a".repeat(64);
            let dir = root.join(&id);
            fs::create_dir_all(&dir).unwrap();
            let cover = dir.join("cover.jpg");
            fs::write(&cover, b"registered cover").unwrap();
            fs::write(dir.join(".medusa-heic-v1"), format!("{id}\n")).unwrap();
            for idx in 0..3 {
                fs::write(dir.join(still(idx)), format!("managed still {idx}")).unwrap();
            }
            Self { root, dir, cover }
        }
        fn write(&self, tail: &str) {
            fs::write(self.dir.join("asset.tsv"),format!("MEDUSA_HEIC\t1\nn\tManaged wallpaper\nv\t0\tstill-0000.jpg\nv\t1\tstill-0001.jpg\nv\t2\tstill-0002.jpg\nd\t0\n{tail}")).unwrap();
        }
        fn load(&self) -> Option<Asset> {
            Asset::load(&self.cover, &self.root)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }
    #[test]
    fn source_managed_cover_theme_civil_time_solar_and_missing_still() {
        let f = Fixture::new();
        f.write("a\tlight\t1\na\tdark\t2\n");
        let a = f.load().unwrap();
        assert!(!a.needs_clock());
        assert_eq!(a.cover, f.cover);
        assert_eq!(a.name, b"Managed wallpaper");
        assert_eq!(a.select(0, false, None), f.dir.join("still-0001.jpg"));
        assert_eq!(a.select(0, true, None), f.dir.join("still-0002.jpg"));
        f.write("a\tdark\t2\nt\t0.75\t2\nt\t0.25\t1\n");
        let a = f.load().unwrap();
        assert!(a.needs_clock());
        assert_eq!(
            a.select_at_phase(0, false, None, Some(0.1)),
            f.dir.join("still-0002.jpg")
        );
        assert_eq!(
            a.select_at_phase(0, true, None, Some(0.25)),
            f.dir.join("still-0001.jpg")
        );
        assert_eq!(
            a.select_at_phase(0, false, None, Some(0.8)),
            f.dir.join("still-0002.jpg")
        );
        f.write("t\t0.25\t0\ns\t90\t0\t1\ns\t-90\t0\t2\n");
        let a = f.load().unwrap();
        assert_eq!(
            a.select_at_phase(43_200, false, Some((0., 0.)), Some(0.5)),
            f.dir.join("still-0001.jpg")
        );
        assert_eq!(
            a.select_at_phase(0, false, Some((0., 0.)), Some(0.5)),
            f.dir.join("still-0002.jpg")
        );
        assert_eq!(
            a.select_at_phase(0, false, Some((999., 0.)), Some(0.5)),
            f.dir.join("still-0000.jpg")
        );
        let selected = f.dir.join("still-0002.jpg");
        fs::remove_file(&selected).unwrap();
        symlink(&f.cover, &selected).unwrap();
        assert_eq!(
            a.select_at_phase(0, false, Some((0., 0.)), Some(0.5)),
            f.cover
        );
    }
    #[test]
    fn source_managed_asset_rejects_unregistered_and_malformed_manifest() {
        let f = Fixture::new();
        f.write("");
        assert!(f.load().is_some());
        assert!(Asset::load(&f.dir.join("./cover.jpg"), &f.root).is_none());
        assert!(Asset::load(&f.cover, &f.root.join("wrong-root")).is_none());
        for invalid in [
            "d\t1\n",
            "v\t0\tstill-0000.jpg\n",
            "a\tlight\t999\n",
            "t\tNaN\t1\n",
            "t\t0.1\t+1\n",
            "s\t91\t0\t1\n",
            "n\t../oops\n",
        ] {
            f.write(invalid);
            assert!(f.load().is_none(), "{invalid:?}");
        }
        f.write("");
        fs::write(f.dir.join(".medusa-heic-v1"), b"not registered").unwrap();
        assert!(f.load().is_none());
    }
}
