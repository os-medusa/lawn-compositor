// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use crate::render::glass::GlassParams;
use std::{
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

fn directory() -> &'static Mutex<PathBuf> {
    static DIRECTORY: OnceLock<Mutex<PathBuf>> = OnceLock::new();
    DIRECTORY.get_or_init(|| {
        Mutex::new(PathBuf::from(
            option_env!("CUTEFISH_SHELL_DATA_DIR")
                .unwrap_or("/usr/local/share/cutefish-compositor/shell"),
        ))
    })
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
