// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! Metadata-only port of accountDisplayName, accountIcon, pictureStamp and
//! login_sessions discovery. The process that owns NSS and AccountsService
//! supplies snapshots. Never open shadow, authenticate, or infer login policy.
use super::{
    auth_controller::AccountSource,
    login_sessions::{self, LoginSession},
};
use lawn_toolkit::base::{locale::RegionalPreferences, settings::Settings};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    ffi::OsStr,
    fs,
    os::unix::fs::MetadataExt,
    path::{Component, Path, PathBuf},
};

#[derive(Clone, Debug, Default)]
pub struct AccountMetadata {
    pub uid: u32,
    pub login: String,
    pub gecos: String,
    pub home: PathBuf,
    pub shell: String,
}
pub struct CatalogPaths {
    pub defs: PathBuf,
    pub state: PathBuf,
    pub backgrounds: PathBuf,
    pub icons: PathBuf,
    pub sessions: Vec<PathBuf>,
}
impl Default for CatalogPaths {
    fn default() -> Self {
        Self {
            defs: "/etc/login.defs".into(),
            state: "/var/lib/cutefish-dm/state.conf".into(),
            backgrounds: "/var/lib/cutefish-dm/backgrounds".into(),
            icons: "/var/lib/AccountsService/icons".into(),
            sessions: login_sessions::login_session_directories().to_vec(),
        }
    }
}
pub struct LoginAccounts {
    local_user: String,
    entries: Vec<AccountMetadata>,
    service_icons: RefCell<BTreeMap<String, PathBuf>>,
    paths: CatalogPaths,
}
fn safe_name(s: &str) -> bool {
    matches!(Path::new(s).components().collect::<Vec<_>>().as_slice(),[Component::Normal(x)]if *x==OsStr::new(s))
}
impl LoginAccounts {
    pub fn new(current_user: String, entries: Vec<AccountMetadata>, paths: CatalogPaths) -> Self {
        Self {
            local_user: current_user,
            entries,
            service_icons: Default::default(),
            paths,
        }
    }
    /// Set the result of UserAccount::iconFileName(), then let the owner notify
    /// AuthController::account_changed so same-name replacement is detected.
    pub fn set_service_icon(&self, user: &str, icon: PathBuf) {
        let mut icons = self.service_icons.borrow_mut();
        if icon.as_os_str().is_empty() {
            icons.remove(user);
        } else {
            icons.insert(user.to_owned(), icon);
        }
    }
    fn entry(&self, user: &str) -> Option<&AccountMetadata> {
        self.entries.iter().find(|e| e.login == user)
    }
    pub fn last_login_user(&self) -> String {
        login_sessions::last_login_user(&Settings::new(&self.paths.state))
    }
    pub fn login_background_file(&self, user: &str) -> Option<PathBuf> {
        safe_name(user).then(|| self.paths.backgrounds.join(format!("{user}.conf")))
    }
    pub fn login_language_environment(&self, user: &str) -> Option<BTreeMap<String, String>> {
        login_sessions::login_language_environment(&Settings::new(
            self.login_background_file(user)?,
        ))
    }
    pub fn login_keyboard_layout(&self, user: &str) -> Option<String> {
        login_sessions::login_keyboard_layout(&Settings::new(self.login_background_file(user)?))
    }
    fn icon_path(&self, user: &str) -> Option<PathBuf> {
        if !safe_name(user) {
            return None;
        }
        if let Some(path) = self.service_icons.borrow().get(user) {
            return Some(path.clone());
        }
        let preferred = self.paths.icons.join(user);
        if fs::metadata(&preferred).is_ok() {
            return Some(preferred);
        }
        let home = &self.entry(user)?.home;
        if home.as_os_str().is_empty() {
            return None;
        }
        [".face", ".face.icon"]
            .into_iter()
            .map(|p| home.join(p))
            .find(|p| fs::metadata(p).is_ok())
    }
}
impl AccountSource for LoginAccounts {
    fn current_user(&self) -> String {
        self.local_user.clone()
    }
    fn users(&self) -> Vec<String> {
        let defs = fs::read_to_string(&self.paths.defs).unwrap_or_default();
        login_sessions::login_users(
            &defs,
            self.entries
                .iter()
                .map(|e| (e.uid, e.login.as_str(), e.shell.as_str())),
        )
    }
    fn sessions(&self) -> Vec<LoginSession> {
        login_sessions::find_login_sessions(&self.paths.sessions)
    }
    fn remembered_session(&self, user: &str) -> String {
        login_sessions::last_login_session(&Settings::new(&self.paths.state), user)
    }
    fn clock_format(&self, user: &str) -> Option<bool> {
        RegionalPreferences::read(self.login_background_file(user)?).twenty_four_hour
    }
    fn display_name(&self, user: &str) -> String {
        self.entry(user)
            .map(|e| {
                e.gecos
                    .split(',')
                    .next()
                    .unwrap_or("")
                    .trim_matches(|c: char| c == ' ' || ('\t'..='\r').contains(&c))
            })
            .filter(|s| !s.is_empty())
            .unwrap_or(user)
            .into()
    }
    fn icon(&self, user: &str) -> (String, String) {
        let Some(path) = self.icon_path(user) else {
            return Default::default();
        };
        let text = path.to_string_lossy().into_owned();
        let stamp = fs::metadata(path)
            .map(|m| {
                format!(
                    "{}|{}:{}:{}.{}",
                    text,
                    m.ino(),
                    m.size(),
                    m.mtime(),
                    m.mtime_nsec()
                )
            })
            .unwrap_or_else(|_| text.clone());
        (text, stamp)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    struct Dir(PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    #[test]
    fn synthetic_catalog_resolves_uid_session_locale_and_replaced_account_picture() {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let d = Dir(std::env::temp_dir().join(format!(
            "lawn-login-profile-fixture-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )));
        fs::create_dir(&d.0).unwrap();
        for n in ["icons", "backgrounds", "sessions", "home"] {
            fs::create_dir(d.0.join(n)).unwrap();
        }
        let paths = CatalogPaths {
            defs: d.0.join("defs"),
            state: d.0.join("state"),
            backgrounds: d.0.join("backgrounds"),
            icons: d.0.join("icons"),
            sessions: vec![d.0.join("sessions")],
        };
        fs::write(&paths.defs, "UID_MIN 2000\nUID_MAX 2000").unwrap();
        fs::write(&paths.state, "[Last]\nUser=alice\n[Sessions]\nalice=demo").unwrap();
        fs::write(
            paths.sessions[0].join("demo.desktop"),
            "[Desktop Entry]\nExec=fixture\nName=Demo",
        )
        .unwrap();
        fs::write(
            paths.backgrounds.join("alice.conf"),
            "[Keyboard]\nlayout=de\n[Language]\nLANG=de_DE.UTF-8\n[Region]\ntwentyFourHour=false",
        )
        .unwrap();
        let records = vec![
            AccountMetadata {
                uid: 2000,
                login: "alice".into(),
                gecos: "  Alice Q.  ,test".into(),
                home: d.0.join("home"),
                shell: "/bin/sh".into(),
            },
            AccountMetadata {
                uid: 1999,
                login: "xyz".into(),
                ..Default::default()
            },
        ];
        let a = LoginAccounts::new("alice".into(), records, paths);
        assert_eq!(a.current_user(), "alice");
        assert_eq!(a.users(), ["alice"]);
        assert_eq!(a.display_name("alice"), "Alice Q.");
        assert_eq!(a.display_name("xyz"), "xyz");
        assert_eq!(a.last_login_user(), "alice");
        assert_eq!(a.remembered_session("alice"), "demo");
        assert_eq!(a.sessions()[0].name, "Demo");
        assert_eq!(
            a.login_language_environment("alice").unwrap()["LANG"],
            "de_DE.UTF-8"
        );
        assert_eq!(a.login_keyboard_layout("alice").as_deref(), Some("de"));
        assert!(a.login_background_file("../outside").is_none());
        assert_eq!(a.clock_format("alice"), Some(false));
        assert_eq!(a.clock_format("missing"), None);
        assert_eq!(a.clock_format("../outside"), None);
        fs::write(d.0.join("home/.face.icon"), "fallback").unwrap();
        assert!(a.icon("alice").0.ends_with(".face.icon"));
        fs::write(d.0.join("home/.face"), "image").unwrap();
        assert!(a.icon("alice").0.ends_with(".face"));
        let path = d.0.join("icons/alice");
        fs::write(&path, "installed").unwrap();
        let (p, stamp) = a.icon("alice");
        assert_eq!(Path::new(&p), path);
        fs::write(&path, "changed length").unwrap();
        assert_ne!(a.icon("alice").1, stamp);
        let service = d.0.join("service-face");
        a.set_service_icon("alice", service.clone());
        assert_eq!(Path::new(&a.icon("alice").0), service);
        a.set_service_icon("alice", PathBuf::new());
        assert_eq!(a.icon("alice").0, p);
    }
}
