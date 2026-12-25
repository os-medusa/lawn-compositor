// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    core::preferences::{preferences_directory, preferences_file, set_config_home_for_testing},
    input::input_method_settings::{
        InputMethodSettings, find_input_method_providers, parse_desktop_exec,
    },
};
use std::{
    cell::Cell,
    fs,
    path::{Path, PathBuf},
    rc::Rc,
    sync::atomic::{AtomicUsize, Ordering},
};
struct TemporaryDirectory(PathBuf);
impl TemporaryDirectory {
    fn new() -> Self {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "lawn-ime-settings-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn write(&self, relative: &str, text: &str) -> PathBuf {
        let target = self.0.join(relative);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, text).unwrap();
        target
    }
}
impl Drop for TemporaryDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn provider(exec: &str, extra: &str) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName=IME\nName[de]=Eingabe\nExec={exec}\nX-KDE-Wayland-VirtualKeyboard=true\n{extra}[Desktop Action x]\nExec=no\n"
    )
}
#[test]
fn parses_source_desktop_exec() {
    assert_eq!(
        parse_desktop_exec("/usr/libexec/fcitx5-wayland-launcher --reopen"),
        ["/usr/libexec/fcitx5-wayland-launcher", "--reopen"]
    );
    assert_eq!(
        parse_desktop_exec(r#""/opt/My IME/ime" --x %U "a\\"b" 100%%"#),
        ["/opt/My IME/ime", "--x", "a\"b", "100%"]
    );
    assert_eq!(parse_desktop_exec(r#"ime "a\sb""#), ["ime", "a b"]);
    assert!(parse_desktop_exec(r#""unterminated"#).is_empty());
    assert_eq!(
        parse_desktop_exec(r#"ime "" %f %% %%% 'one two'"#),
        ["ime", "", "%", "%%", "'one", "two'"]
    );
}
#[test]
fn finds_providers_with_xdg_precedence() {
    let user = TemporaryDirectory::new();
    let system = TemporaryDirectory::new();
    system.write("fcitx.desktop", &provider("sh --flag %f", ""));
    let nested = system.write("vendor/ime.desktop", &provider("/bin/sh", ""));
    system.write("shadowed.desktop", &provider("sh", ""));
    user.write(
        "shadowed.desktop",
        "[Desktop Entry]\nType=Application\nExec=sh\n",
    );
    system.write("hidden.desktop", &provider("sh", "Hidden=true\n"));
    system.write("tryexec.desktop", &provider("sh", "TryExec=/no/such/ime\n"));
    system.write("missing.desktop", &provider("/no/such/ime", ""));
    system.write(
        "plain.desktop",
        "[Desktop Entry]\nType=Application\nExec=sh\n",
    );
    system.write(".private.desktop", &provider("sh", ""));
    system.write(".hidden/ime.desktop", &provider("sh", ""));
    let providers = find_input_method_providers(&[user.0.clone(), system.0.clone()]);
    assert_eq!(providers.len(), 2);
    assert_eq!(providers[0].id, "fcitx.desktop");
    assert_eq!(
        Path::new(&providers[0].command[0]),
        lawn_toolkit::base::paths::find_executable("sh").unwrap()
    );
    assert_eq!(providers[0].command[1..], ["--flag"]);
    assert_eq!(providers[1].id, "vendor-ime.desktop");
    assert_eq!(providers[1].path, nested);
}
#[test]
fn persists_only_valid_selection_and_reselection_restarts() {
    let directory = TemporaryDirectory::new();
    let apps = TemporaryDirectory::new();
    let entry = apps.write("ime.desktop", &provider("/bin/sh -c true", ""));
    let file = directory.0.join("compositor.conf");
    {
        let settings = InputMethodSettings::new(Some(file.clone()), vec![apps.0.clone()]);
        assert!(settings.input_method().is_empty());
        assert!(settings.command().is_empty());
        assert_eq!(settings.available_input_methods(), ["ime.desktop"]);
        let changed = Rc::new(Cell::new(0));
        let command = Rc::new(Cell::new(0));
        let running = Rc::new(Cell::new(0));
        let _a = settings.input_method_changed.connect({
            let c = changed.clone();
            move |_| c.set(c.get() + 1)
        });
        let _b = settings.command_changed.connect({
            let c = command.clone();
            move |_| c.set(c.get() + 1)
        });
        let _c = settings.running_changed.connect({
            let c = running.clone();
            move |_| c.set(c.get() + 1)
        });
        assert!(!settings.set_input_method("other.desktop"));
        assert!(settings.set_input_method("ime.desktop"));
        assert!(settings.set_input_method("ime.desktop"));
        assert_eq!(changed.get(), 1);
        assert_eq!(command.get(), 2);
        assert_eq!(settings.command(), ["/bin/sh", "-c", "true"]);
        settings.set_running(true);
        settings.set_running(true);
        assert_eq!(running.get(), 1);
        assert!(settings.running());
        settings.override_input_method("missing.desktop");
        assert!(settings.input_method().is_empty());
        assert_eq!(changed.get(), 2);
        assert_eq!(command.get(), 3);
    }
    let restored = InputMethodSettings::new(Some(file.clone()), vec![apps.0.clone()]);
    assert_eq!(restored.input_method(), "ime.desktop");
    fs::remove_file(entry).unwrap();
    assert!(restored.input_method().is_empty());
    assert!(restored.set_input_method(""));
}
#[test]
fn source_preferences_directory_and_override() {
    let config = TemporaryDirectory::new();
    set_config_home_for_testing(config.0.clone());
    assert_eq!(preferences_directory(), config.0.join("cutefish"));
    assert_eq!(
        preferences_file("compositor"),
        config.0.join("cutefish/compositor.conf")
    );
    set_config_home_for_testing(PathBuf::new());
    assert_eq!(
        preferences_directory(),
        lawn_toolkit::base::paths::config_home().join("cutefish")
    );
}
