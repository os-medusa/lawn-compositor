// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_toolkit::base::{paths, settings::Settings};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LoginSession {
    pub id: String,
    pub name: String,
    pub command: Vec<String>,
    pub environment: Vec<String>,
}
pub fn login_session_directories() -> [PathBuf; 2] {
    [
        "/usr/local/share/wayland-sessions".into(),
        "/usr/share/wayland-sessions".into(),
    ]
}
fn space(c: char) -> bool {
    c == ' ' || ('\t'..='\r').contains(&c)
}
fn trim(s: &str) -> &str {
    s.trim_matches(space)
}
pub fn split_command(command: &str) -> Vec<String> {
    let (mut args, mut arg, mut quotes, mut in_quote) = (vec![], String::new(), 0, false);
    for c in command.chars() {
        if c == '"' {
            quotes += 1;
            if quotes == 3 {
                quotes = 0;
                arg.push(c);
            }
            continue;
        }
        if quotes != 0 {
            if quotes == 1 {
                in_quote = !in_quote;
            }
            quotes = 0;
        }
        if !in_quote && space(c) {
            if !arg.is_empty() {
                args.push(std::mem::take(&mut arg));
            }
        } else {
            arg.push(c);
        }
    }
    if !arg.is_empty() {
        args.push(arg);
    }
    args
}
fn unescape(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            out.push(match chars.next() {
                Some('s') => ' ',
                Some('t') => '\t',
                Some('n') => '\n',
                Some(c) => c,
                None => '\\',
            });
        } else {
            out.push(c);
        }
    }
    out
}
fn read_entry(file: &Path, id: &str) -> Option<LoginSession> {
    let text = fs::read_to_string(file).ok()?;
    let mut keys = BTreeMap::new();
    let mut entry = false;
    for line in text.lines().map(trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            entry = line == "[Desktop Entry]";
            continue;
        }
        if entry
            && let Some((k, v)) = line.split_once('=')
            && !k.is_empty()
        {
            keys.entry(trim(k)).or_insert(trim(v));
        }
    }
    if ["Hidden", "NoDisplay"]
        .iter()
        .any(|k| keys.get(k) == Some(&"true"))
    {
        return None;
    }
    let try_exec = unescape(keys.get("TryExec").copied().unwrap_or(""));
    if !try_exec.is_empty() {
        let exists = if try_exec.starts_with('/') {
            fs::metadata(&try_exec).is_ok()
                && rustix::fs::access(try_exec.as_str(), rustix::fs::Access::EXEC_OK).is_ok()
        } else {
            paths::find_executable(&try_exec).is_some()
        };
        if !exists {
            return None;
        }
    }
    let command = split_command(&unescape(keys.get("Exec").copied().unwrap_or("")))
        .into_iter()
        .filter(|a| !(a.len() == 2 && a.starts_with('%')))
        .collect::<Vec<_>>();
    if command.is_empty() {
        return None;
    }
    let names: Vec<_> = keys
        .get("DesktopNames")
        .copied()
        .unwrap_or("")
        .split(';')
        .map(trim)
        .filter(|s| !s.is_empty())
        .collect();
    let mut environment = vec![
        "XDG_SESSION_TYPE=wayland".into(),
        format!("DESKTOP_SESSION={id}"),
        format!(
            "XDG_SESSION_DESKTOP={}",
            names.first().copied().unwrap_or(id)
        ),
    ];
    if !names.is_empty() {
        environment.push(format!("XDG_CURRENT_DESKTOP={}", names.join(":")));
    }
    Some(LoginSession {
        id: id.into(),
        name: unescape(keys.get("Name").copied().unwrap_or(id)),
        command,
        environment,
    })
}
pub fn find_login_sessions(directories: &[PathBuf]) -> Vec<LoginSession> {
    let mut seen = BTreeSet::new();
    let mut result = Vec::new();
    for dir in directories {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        let mut files: Vec<_> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file())
            .collect();
        files.sort();
        for file in files {
            let Some(name) = file.file_name().and_then(|x| x.to_str()) else {
                continue;
            };
            let Some(id) = name
                .strip_suffix(".desktop")
                .filter(|_| !name.starts_with('.'))
            else {
                continue;
            };
            if seen.insert(id.to_string())
                && let Some(s) = read_entry(&file, id)
            {
                result.push(s);
            }
        }
    }
    result
}
/// UID and shell filter from findLoginUsers. NSS enumeration is supplied by
/// the host; never parses shadow or accepts passwords.
pub fn login_users<'a>(
    defs: &str,
    passwd: impl IntoIterator<Item = (u32, &'a str, &'a str)>,
) -> Vec<String> {
    let (mut min, mut max) = (1000, 60000);
    for line in defs.lines() {
        let f: Vec<_> = line.split_ascii_whitespace().collect();
        if let [k, v] = f[..] {
            match k {
                "UID_MIN" => min = v.parse().unwrap_or(0),
                "UID_MAX" => max = v.parse().unwrap_or(0),
                _ => (),
            }
        }
    }
    let mut accounts: Vec<_> = passwd
        .into_iter()
        .filter(|(u, _, s)| {
            *u >= min && *u <= max && !s.ends_with("/false") && !s.ends_with("/nologin")
        })
        .map(|(u, n, _)| (u, n))
        .collect();
    accounts.sort_unstable();
    accounts.into_iter().map(|(_, s)| s.to_owned()).collect()
}
pub fn last_login_user(state: &Settings) -> String {
    state.string_value("Last/User", "")
}
pub fn last_login_session(state: &Settings, user: &str) -> String {
    state.string_value(&format!("Sessions/{user}"), "")
}
const LANGUAGE_KEYS: [&str; 14] = [
    "LANG",
    "LANGUAGE",
    "LC_CTYPE",
    "LC_NUMERIC",
    "LC_TIME",
    "LC_COLLATE",
    "LC_MONETARY",
    "LC_MESSAGES",
    "LC_PAPER",
    "LC_NAME",
    "LC_ADDRESS",
    "LC_TELEPHONE",
    "LC_MEASUREMENT",
    "LC_IDENTIFICATION",
];
pub fn login_language_environment(background: &Settings) -> Option<BTreeMap<String, String>> {
    let mut vars: BTreeMap<String, String> = LANGUAGE_KEYS
        .into_iter()
        .map(|k| {
            (
                k.to_owned(),
                background.string_value(&format!("Language/{k}"), ""),
            )
        })
        .collect();
    if vars.values().all(String::is_empty) {
        return None;
    }
    vars.insert("LC_ALL".into(), String::new());
    Some(vars)
}
pub fn current_language_environment() -> BTreeMap<String, String> {
    LANGUAGE_KEYS
        .into_iter()
        .chain(["LC_ALL"])
        .map(|k| (k.into(), std::env::var(k).unwrap_or_default()))
        .collect()
}
pub fn login_keyboard_layout(background: &Settings) -> Option<String> {
    let layout = background.string_value("Keyboard/layout", "");
    (!layout.is_empty()).then_some(layout)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Dir(PathBuf);
    impl Dir {
        fn new() -> Self {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let root = std::env::temp_dir().join(format!(
                "lawn-auth-test-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&root).unwrap();
            Self(root)
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    #[test]
    fn splits_on_whitespace_and_quotes() {
        assert_eq!(split_command("  a  b\tc "), ["a", "b", "c"]);
        assert_eq!(
            split_command("run \"two words\" x"),
            ["run", "two words", "x"]
        );
        assert_eq!(
            split_command("say \"\"\"quoted\"\"\""),
            ["say", "\"quoted\""]
        );
        assert_eq!(split_command("a\"b c\"d"), ["ab cd"]);
        assert!(split_command("").is_empty());
    }
    #[test]
    fn login_sessions_follow_wayland_sessions_and_all_desktop_names_reach_environment() {
        let a = Dir::new();
        let b = Dir::new();
        let write = |dir: &Dir, name: &str, body: &str| {
            fs::write(dir.0.join(name), format!("[Desktop Entry]\n{body}")).unwrap()
        };
        write(
            &a,
            "plasma.desktop",
            "Name=Plasma\nName=Ignored\nExec=/fake/start %u\nDesktopNames=KDE; Second ; ;",
        );
        write(&a, "hidden.desktop", "Hidden=true\nExec=first");
        write(&b, "hidden.desktop", "Exec=second");
        write(
            &a,
            "gone.desktop",
            "Exec=foo\nTryExec=/missing-lawn-synthetic/none",
        );
        write(&a, ".skip.desktop", "Exec=skip");
        write(&b, "z.desktop", "Exec=echo \"two words\" %% %u rest");
        let s = find_login_sessions(&[a.0.clone(), b.0.clone()]);
        assert_eq!(s.len(), 2);
        assert_eq!((s[0].id.as_str(), s[0].name.as_str()), ("plasma", "Plasma"));
        assert_eq!(s[0].command, ["/fake/start"]);
        assert_eq!(
            s[0].environment,
            [
                "XDG_SESSION_TYPE=wayland",
                "DESKTOP_SESSION=plasma",
                "XDG_SESSION_DESKTOP=KDE",
                "XDG_CURRENT_DESKTOP=KDE:Second"
            ]
        );
        assert_eq!(s[1].command, ["echo", "two words", "rest"]);
        assert_eq!(s[1].environment[2], "XDG_SESSION_DESKTOP=z");
    }
    #[test]
    fn uid_range_shell_and_uid_order() {
        assert_eq!(
            login_users(
                "UID_MIN 1400\nUID_MAX 1405",
                [
                    (1401, "b", "/bin/sh"),
                    (1400, "a", "/bin/fish"),
                    (1500, "x", "/bin/sh"),
                    (1400, "y", "/usr/sbin/nologin"),
                    (1404, "z", "/bin/false")
                ]
            ),
            ["a", "b"]
        );
    }
    #[test]
    fn locale_and_keyboard_are_picked_from_synthetic_settings_only() {
        let a = Dir::new();
        let path = a.0.join("test.conf");
        fs::write(&path,"[Language]\nLANG=uk_UA.UTF-8\nLC_ALL=overridden\n[Keyboard]\nlayout=ua\n[Last]\nUser=synthetic\n[Sessions]\nsynthetic=test-session\n").unwrap();
        let settings = Settings::new(path);
        let vars = login_language_environment(&settings).unwrap();
        assert_eq!(vars["LC_ALL"], "");
        assert_eq!(vars["LANG"], "uk_UA.UTF-8");
        assert_eq!(vars.len(), 15);
        assert_eq!(login_keyboard_layout(&settings).as_deref(), Some("ua"));
        assert_eq!(last_login_user(&settings), "synthetic");
        assert_eq!(last_login_session(&settings, "synthetic"), "test-session");
        assert!(login_language_environment(&Settings::new(a.0.join("missing"))).is_none());
    }
}
