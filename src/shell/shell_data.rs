// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use crate::render::glass::GlassParams;
use std::{
    fs::File,
    io,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

fn configured_directory() -> &'static Path {
    Path::new(
        option_env!("CUTEFISH_SHELL_DATA_DIR")
            .unwrap_or("/usr/local/share/cutefish-compositor/shell"),
    )
}
fn directory() -> &'static Mutex<PathBuf> {
    static DIRECTORY: OnceLock<Mutex<PathBuf>> = OnceLock::new();
    DIRECTORY.get_or_init(|| Mutex::new(configured_directory().to_owned()))
}

/// The native packaged shell's source icon paths are used by dock rows and
/// OSD models. Reject an incomplete/unreadable installation before native
/// session readiness rather than shipping an unusable resource directory.
/// The package stage separately verifies every original asset's exact hash.
const REQUIRED_NATIVE_ICONS: &[&str] = &[
    "launchpad.svg",
    "application-missing.svg",
    "brightness.svg",
    "keyboard-brightness.svg",
    "microphone-muted.svg",
    "microphone.svg",
    "audio-volume-muted-symbolic.svg",
    "audio-volume-low-symbolic.svg",
    "audio-volume-medium-symbolic.svg",
    "audio-volume-high-symbolic.svg",
];
fn validate_resource_directory(root: &Path) -> io::Result<()> {
    if !root.is_absolute() || !root.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "Native shell data directory is unavailable: {}",
                root.display()
            ),
        ));
    }
    for name in REQUIRED_NATIVE_ICONS {
        let path = root.join(name);
        let file = File::open(&path).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("Native shell resource {}: {error}", path.display()),
            )
        })?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.len() == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "Native shell resource is not a nonempty file: {}",
                    path.display()
                ),
            ));
        }
    }
    Ok(())
}

/// Only an explicitly configured package promises its installed resource
/// root. Unpackaged source and headless protocol tests may run without a
/// system-wide asset installation; a native packaged session may not.
pub(crate) fn validate_packaged_native_assets() -> io::Result<()> {
    if option_env!("CUTEFISH_SHELL_DATA_DIR").is_some() {
        validate_resource_directory(configured_directory())?;
    }
    Ok(())
}
pub fn shell_data_file(name: &str) -> PathBuf {
    // Source appends a slash and the resource name, always relative to the
    // configured shell directory, even for a leading slash in the name.
    let mut path = directory().lock().unwrap().as_os_str().to_os_string();
    path.push("/");
    path.push(name);
    PathBuf::from(path)
}
pub fn set_shell_data_directory_for_testing(path: impl AsRef<Path>) {
    *directory().lock().unwrap() = path.as_ref().to_owned();
}
// Original shell quantizes every material field through 24.8 fixed point.
pub fn glass_fixed(value: f64) -> f32 {
    ((value * 256.).round() / 256.) as f32
}
fn color_component(value: f64) -> f64 {
    (value * 65535.).round() / 65535.
}
pub fn fishui_glass() -> GlassParams {
    GlassParams {
        enabled: true,
        blur_sigma: glass_fixed(1.2),
        bevel: glass_fixed(14.),
        depth: glass_fixed(16.),
        ior: glass_fixed(1.7),
        profile: glass_fixed(2.5),
        displacement: glass_fixed(36.),
        chroma: glass_fixed(0.05),
        light_angle: glass_fixed(50.),
        specular_intensity: 0.,
        shininess: glass_fixed(42.),
        sheen: 0.,
        ambient_occlusion: 0.,
        ambient_occlusion_radius: glass_fixed(4.),
        saturation: glass_fixed(1.),
        rim: 0.,
        tint_red: glass_fixed(1.),
        tint_green: glass_fixed(1.),
        tint_blue: glass_fixed(1.),
        tint_alpha: glass_fixed(color_component(0.12)),
        ..Default::default()
    }
}
pub fn popup_glass(red: f64, green: f64, blue: f64, alpha: f64) -> GlassParams {
    GlassParams {
        blur_sigma: glass_fixed(6.),
        displacement: glass_fixed(20.),
        chroma: glass_fixed(0.03),
        saturation: glass_fixed(1.2),
        tint_red: glass_fixed(color_component(red)),
        tint_green: glass_fixed(color_component(green)),
        tint_blue: glass_fixed(color_component(blue)),
        tint_alpha: glass_fixed(color_component(alpha)),
        ..fishui_glass()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Fixture(PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    #[test]
    fn native_resource_gate_rejects_missing_or_empty_source_assets() {
        let root = std::env::temp_dir().join(format!(
            "lawn-native-assets-{}",
            lawn_toolkit::base::uuid::Uuid::generate()
        ));
        let fixture = Fixture(root);
        assert!(validate_resource_directory(&fixture.0).is_err());
        std::fs::create_dir(&fixture.0).unwrap();
        assert!(validate_resource_directory(&fixture.0).is_err());
        for name in REQUIRED_NATIVE_ICONS {
            // Only checking resource availability/readability here. Pixel and
            // source-hash tests use actual artwork in their own lanes.
            std::fs::write(fixture.0.join(name), b"fixture resource").unwrap();
        }
        assert!(validate_resource_directory(&fixture.0).is_ok());
        std::fs::write(fixture.0.join("launchpad.svg"), b"").unwrap();
        assert_eq!(
            validate_resource_directory(&fixture.0).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        std::fs::remove_file(fixture.0.join("launchpad.svg")).unwrap();
        std::fs::create_dir(fixture.0.join("launchpad.svg")).unwrap();
        assert!(validate_resource_directory(&fixture.0).is_err());
    }
}
