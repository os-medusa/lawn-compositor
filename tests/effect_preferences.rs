// Copyright 2026 Jordi Gomez <gnugomez@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
// Source tests/effect_preferences_test.cpp; also actual WindowHost integration.
use lawn_compositor::{
    compositor::fence_watch::SurfaceDispatcher,
    core::{
        main_loop::MainLoop,
        preferences::{preferences_file, set_config_home_for_testing},
    },
    wm::{
        effect_preferences::effect_preferences, window::WindowHost, window_manager::WindowManager,
    },
};
use lawn_toolkit::base::uuid::Uuid;
use std::{
    fs,
    time::{Duration, SystemTime},
};
fn write(path: &std::path::Path, text: &str, modified: SystemTime) {
    let mut f = fs::File::create(path).unwrap();
    use std::io::Write;
    f.write_all(text.as_bytes()).unwrap();
    f.set_modified(modified).unwrap();
}
#[test]
fn read_only_new_mtime_and_actual_genie_host_limits() {
    let dir = std::env::temp_dir().join(format!("lawn-effects-{}", Uuid::generate()));
    set_config_home_for_testing(dir.clone());
    let path = preferences_file("compositor");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let early = SystemTime::now() - Duration::from_secs(10);
    write(&path, "[Effects]\nGenieDuration=700\n", early);
    assert_eq!(effect_preferences().genie_duration_ms, 700.);
    write(&path, "[Effects]\nGenieDuration=900\n", early);
    assert_eq!(effect_preferences().genie_duration_ms, 700.);
    write(&path, "[Effects]\nGenieDuration=900\n", SystemTime::now());
    assert_eq!(effect_preferences().genie_duration_ms, 900.);
    let main = MainLoop::new().unwrap();
    let t = SurfaceDispatcher::new(main.event_loop().clone());
    let wm = WindowManager::new(t, main.event_loop().clone(), None);
    assert_eq!(wm.genie_duration_ms(), 900);
    assert_eq!(wm.genie_grid_resolution(), 30);
    write(
        &path,
        "[Effects]\nGenieDuration=1\nGenieGridResolution=999\n",
        early,
    );
    assert_eq!(wm.genie_duration_ms(), 50);
    assert_eq!(wm.genie_grid_resolution(), 200);
    write(
        &path,
        "[Effects]\nGenieDuration=7000\nGenieGridResolution=0\n",
        SystemTime::now(),
    );
    assert_eq!(wm.genie_duration_ms(), 5000);
    assert_eq!(wm.genie_grid_resolution(), 4);
    fs::remove_file(path).unwrap();
    assert_eq!(wm.genie_duration_ms(), 490);
    assert_eq!(wm.genie_grid_resolution(), 30);
    set_config_home_for_testing(Default::default());
    fs::remove_dir_all(dir).unwrap();
}
