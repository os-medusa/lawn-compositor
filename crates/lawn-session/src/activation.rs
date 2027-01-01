//! Session activation environment and the existing private Xwayland
//! readiness consumer. The supervisor retains transport/process ownership.
use crate::{
    XWAYLAND_READY_FILE, XWAYLAND_RUNTIME_DIRECTORY_PREFIX as PREFIX,
    session_supervision::SESSION_SOCKET as SOCKET,
};
use lawn_toolkit::base::json::Value;
use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{self, Read},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Command,
};

const DESKTOP: &str = "Lawn:Cutefish";

pub fn session_environment(
    private_bin: &Path,
    private_share: &Path,
    old_path: Option<&OsStr>,
    old_data: Option<&OsStr>,
) -> io::Result<Vec<(&'static str, OsString)>> {
    let mut paths = vec![private_bin.to_owned()];
    if let Some(old_path) = old_path {
        // An empty PATH component means the current directory; never use it
        // when resolving compatibility commands from an ordinary app launcher.
        paths.extend(std::env::split_paths(old_path).filter(|p| p.is_absolute()));
    }
    if !paths.iter().any(|p| p == Path::new("/usr/bin")) {
        paths.push(PathBuf::from("/usr/bin"));
    }
    let path = std::env::join_paths(paths).map_err(io::Error::other)?;
    let mut data = vec![private_share.to_owned()];
    if let Some(old_data) = old_data {
        data.extend(std::env::split_paths(old_data).filter(|p| p.is_absolute()));
    }
    for fallback in ["/usr/local/share", "/usr/share"] {
        let fallback = PathBuf::from(fallback);
        if !data.contains(&fallback) {
            data.push(fallback);
        }
    }
    let data = std::env::join_paths(data).map_err(io::Error::other)?;

    Ok(vec![
        ("XDG_SESSION_TYPE", "wayland".into()),
        ("XDG_SESSION_DESKTOP", "Lawn".into()),
        ("DESKTOP_SESSION", "lawn".into()),
        ("XDG_CURRENT_DESKTOP", DESKTOP.into()),
        ("WAYLAND_DISPLAY", SOCKET.into()),
        ("QT_WAYLAND_RECONNECT", "1".into()),
        ("PATH", path),
        ("XDG_DATA_DIRS", data),
    ])
}
pub fn configure_child(child: &mut Command, variables: &[(&'static str, OsString)]) {
    child.envs(variables.iter().map(|(k, v)| (*k, v)));
    for key in [
        "DISPLAY",
        "XAUTHORITY",
        "WAYLAND_SOCKET",
        "XDG_ACTIVATION_TOKEN",
        "DESKTOP_STARTUP_ID",
        "GTK_IM_MODULE",
        "QT_IM_MODULE",
    ] {
        child.env_remove(key);
    }
}
/// The compositor publishes its lazy X11 listener and private cookie file
/// before sending the Wayland readiness byte. Only that exact local endpoint,
/// not the launcher's inherited DISPLAY, is valid for activation.
pub fn xwayland_endpoint(runtime: &Path, uid: u32) -> io::Result<Option<(String, PathBuf)>> {
    use rustix::fs::{Mode, OFlags, open};

    let fd = match open(
        runtime.join(XWAYLAND_READY_FILE),
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let file = fs::File::from(fd);
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.uid() != uid || metadata.mode() & 0o777 != 0o600 {
        return Err(io::Error::other("invalid Xwayland readiness file"));
    }
    // Bound the read even if another process changes the file after opening.
    const MAX_BYTES: u64 = 4096;
    let mut text = String::new();
    file.take(MAX_BYTES + 1).read_to_string(&mut text)?;
    if text.len() as u64 > MAX_BYTES {
        return Err(io::Error::other("oversized Xwayland readiness file"));
    }
    let json =
        Value::parse(&text).ok_or_else(|| io::Error::other("invalid Xwayland readiness JSON"))?;
    let display = json["DISPLAY"].as_str("");
    let number = display
        .strip_prefix(':')
        .and_then(|number| number.parse::<u16>().ok());
    if number.is_none_or(|number| display != format!(":{number}")) {
        return Err(io::Error::other("invalid local Xwayland display"));
    }
    let authority = PathBuf::from(json["XAUTHORITY"].as_str(""));
    let directory = authority
        .parent()
        .filter(|parent| parent.parent() == Some(runtime))
        .filter(|parent| {
            parent
                .file_name()
                .and_then(OsStr::to_str)
                .is_some_and(|name| {
                    name.strip_prefix(PREFIX).is_some_and(|suffix| {
                        suffix.len() == 6 && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
                    })
                })
        })
        .filter(|_| authority.file_name() == Some(OsStr::new("Xauthority")))
        .ok_or_else(|| io::Error::other("invalid Xwayland authority path"))?;
    let parent = fs::symlink_metadata(directory)?;
    let cookie = fs::symlink_metadata(&authority)?;
    if !parent.is_dir()
        || parent.uid() != uid
        || parent.mode() & 0o777 != 0o700
        || !cookie.is_file()
        || cookie.uid() != uid
        || cookie.mode() & 0o777 != 0o600
    {
        return Err(io::Error::other("nonprivate Xwayland authority"));
    }
    Ok(Some((display.to_owned(), authority)))
}

pub fn activation_command(
    variables: &[(&'static str, OsString)],
    runtime: &Path,
    x11: Option<&(String, PathBuf)>,
) -> Command {
    let mut command = Command::new("/usr/bin/dbus-update-activation-environment");
    // Don't overwrite user systemd's environment with PATH or other
    // arbitrary inherited values. Only the actual desktop/display.
    if runtime.join("systemd/private").exists() {
        command.arg("--systemd");
    }
    command.args([
        "WAYLAND_DISPLAY",
        "QT_WAYLAND_RECONNECT",
        "XDG_CURRENT_DESKTOP",
        "XDG_SESSION_TYPE",
        "XDG_SESSION_DESKTOP",
        "DESKTOP_SESSION",
        "XDG_DATA_DIRS",
        "DISPLAY",
        "XAUTHORITY",
    ]);
    configure_child(&mut command, variables);
    // dbus-update-activation-environment ignores unset variables. Replace
    // a previous session's X11 values explicitly, using empty values when
    // the optional frontend could not start.
    command.env("DISPLAY", x11.map_or("", |(display, _)| display.as_str()));
    command.env(
        "XAUTHORITY",
        x11.map_or(OsStr::new(""), |(_, authority)| authority.as_os_str()),
    );
    command
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_session_environment_does_not_inherit_other_display_or_relative_path() {
        let env = session_environment(
            Path::new("/usr/lib/lawn-compositor/bin"),
            Path::new("/usr/share/lawn-compositor"),
            Some(OsStr::new(":/usr/bin:.:/opt/bin")),
            Some(OsStr::new("/opt/share:.:/usr/share")),
        )
        .unwrap();
        assert_eq!(
            env.iter().find(|x| x.0 == "WAYLAND_DISPLAY").unwrap().1,
            SOCKET
        );
        assert_eq!(
            env.iter().find(|x| x.0 == "XDG_CURRENT_DESKTOP").unwrap().1,
            DESKTOP
        );
        assert_eq!(
            env.iter().find(|x| x.0 == "PATH").unwrap().1,
            "/usr/lib/lawn-compositor/bin:/usr/bin:/opt/bin"
        );
        assert_eq!(
            env.iter().find(|x| x.0 == "XDG_DATA_DIRS").unwrap().1,
            "/usr/share/lawn-compositor:/opt/share:/usr/share:/usr/local/share"
        );
    }
}
