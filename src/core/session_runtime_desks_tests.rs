// SPDX-License-Identifier: BSD-3-Clause
use super::{RuntimeDependencies, SessionRuntime};
use crate::{
    core::{compositor_options::CompositorOptions, main_loop::MainLoop},
    input::input_method_settings::InputMethodSettings,
    wm::desks::DesksCreationRemovalSource,
};
use lawn_toolkit::base::{settings::Settings, uuid::Uuid};
use std::{fs, os::unix::fs::DirBuilderExt, path::Path, process::Command, rc::Rc};

#[test]
fn native_session_owns_workspace_restore_and_persistence() {
    // Run the ordinary SessionRuntime construction in a child with private
    // HOME and unavailable buses. No listeners, children or DRM master start.
    const FIXTURE: &str = "LAWN_NATIVE_DESKS_FIXTURE";
    if std::env::var_os(FIXTURE).is_none() {
        let root = std::env::temp_dir().join(format!("lawn-desks-session-{}", Uuid::generate()));
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        let result = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "core::session_runtime::desks_tests::native_session_owns_workspace_restore_and_persistence",
                "--nocapture",
            ])
            .env(FIXTURE, &root)
            .env("HOME", &root)
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_DATA_HOME", root.join("data"))
            .env("XDG_CACHE_HOME", root.join("cache"))
            .env("XDG_RUNTIME_DIR", &root)
            .env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={}/absent-session", root.display()))
            .env("DBUS_SYSTEM_BUS_ADDRESS", format!("unix:path={}/absent-system", root.display()))
            .output()
            .unwrap();
        let completed = root.join("passed").is_file();
        fs::remove_dir_all(&root).unwrap();
        assert!(
            result.status.success() && completed,
            "{}{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        return;
    }
    let root = std::env::var_os(FIXTURE).unwrap();
    let root = Path::new(&root);
    let path = root.join("compositor.conf");
    let mut seed = Settings::new(&path);
    seed.set_int("Desks/Count", 3);
    seed.set_string_list("Desks/Names", &["", "", "Music"]);
    seed.set_int("Desks/Active", 2);
    seed.sync().unwrap();
    drop(seed);
    let make = |args: &[&str]| {
        let main = MainLoop::new().unwrap();
        let options = CompositorOptions::parse(args, false).unwrap();
        SessionRuntime::new(RuntimeDependencies {
            options: &options,
            event_loop: main.event_loop(),
            input_method_settings: Rc::new(InputMethodSettings::new(
                Some(path.clone()),
                vec![root.to_owned()],
            )),
            secure_settings: &root.join("services.conf"),
            compositor_settings: &path,
            keyboard_settings: &path,
            shell_settings: &root.join("shell.conf"),
            appearance_bus: None,
            dependency_bindir: root,
            portal_backend: &root.join("portal"),
            instance: "native-desks-test",
            persistent_keys: &[],
        })
        .unwrap()
    };
    {
        let session = make(&["lawn"]);
        let desks = session.windows.desks();
        assert_eq!(desks.desks().len(), 3);
        assert_eq!(desks.active_desk_index(), 2);
        assert_eq!(desks.active_desk().name(), "Music");
        desks.set_desk_name(&desks.active_desk(), "Studio");
        session.shutdown().unwrap();
        // A retired session or another outstanding WM reference cannot
        // persist post-shutdown mutations into the next login.
        desks.set_desk_name(&desks.active_desk(), "retired");
    }
    for args in [["lawn", "--no-drm"], ["lawn", "--login"]] {
        let session = make(&args);
        let desks = session.windows.desks();
        assert_eq!(desks.desks().len(), 1);
        assert_eq!(desks.active_desk_index(), 0);
        desks.new_desk(DesksCreationRemovalSource::Api, "temporary");
    }
    let restored = make(&["lawn"]);
    let desks = restored.windows.desks();
    assert_eq!(desks.desks().len(), 3);
    assert_eq!(desks.active_desk_index(), 2);
    assert_eq!(desks.active_desk().name(), "Studio");
    fs::write(root.join("passed"), []).unwrap();
}
