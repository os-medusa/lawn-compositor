//! Typed launcher startup options and canonical child/re-exec arguments.
//! Neither parsing nor constructing a Command grants native device authority.
use crate::{
    XWAYLAND_READY_FILE, session_supervision::SESSION_SOCKET as SOCKET,
    vrr_output_keys::VrrOutputKeys,
};
use std::{
    ffi::OsString,
    fs, io,
    os::unix::fs::FileTypeExt,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum SessionRenderer {
    #[default]
    Gles,
    Vulkan,
}
impl SessionRenderer {
    fn argument(self) -> &'static str {
        match self {
            Self::Gles => "--renderer=gles",
            Self::Vulkan => "--renderer=vulkan",
        }
    }
}

/// The launcher owns the socket, readiness fd and activation environment.
/// Only these typed choices can cross either re-exec into the compositor.
/// The VRR selection is the same exact persistent-key type as the native
/// compositor; it grants no KMS capability or session authority.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SessionOptions {
    renderer: SessionRenderer,
    drm_device: Option<PathBuf>,
    vrr_outputs: VrrOutputKeys,
}
#[derive(Debug, Eq, PartialEq)]
pub enum LauncherAction {
    Help,
    Launch(SessionOptions),
}
fn invalid_option(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

/// Only primary DRM card nodes are selectable here. Render nodes, device
/// aliases, relative/arbitrary paths and option-shaped values cannot reach
/// the child. The native backend still independently validates the seat-
/// loaned FD and the actual renderer/physical device.
fn primary_drm_path(value: &str) -> Option<PathBuf> {
    let card = value.strip_prefix("/dev/dri/card")?;
    if card.is_empty()
        || !card.bytes().all(|byte| byte.is_ascii_digit())
        || (card.len() > 1 && card.starts_with('0'))
        || card.parse::<u32>().is_err()
    {
        return None;
    }
    Some(PathBuf::from(value))
}

pub fn parse_launcher_args(args: impl IntoIterator<Item = OsString>) -> io::Result<LauncherAction> {
    let mut args = args.into_iter().peekable();
    if args.peek().is_some_and(|arg| arg == "--help") {
        args.next();
        return if args.next().is_none() {
            Ok(LauncherAction::Help)
        } else {
            Err(invalid_option("--help must be used on its own"))
        };
    }
    let mut renderer = None;
    let mut drm_device = None;
    let mut vrr_keys = Vec::new();
    while let Some(arg) = args.next() {
        let arg = arg
            .to_str()
            .ok_or_else(|| invalid_option("invalid launcher argument encoding"))?;
        let (option, value) = match arg.split_once('=') {
            Some((option, value)) => (option, OsString::from(value)),
            None if matches!(arg, "--renderer" | "--drm-device" | "--vrr-output") => (
                arg,
                args.next()
                    .ok_or_else(|| invalid_option("missing launcher option value"))?,
            ),
            _ => {
                return Err(invalid_option(
                    "unsupported launcher option; only renderer, primary DRM device and exact VRR output keys are configurable",
                ));
            }
        };
        let value = value
            .to_str()
            .ok_or_else(|| invalid_option("invalid launcher option value encoding"))?;
        match option {
            "--renderer" if renderer.is_none() => {
                renderer = Some(match value {
                    "gles" => SessionRenderer::Gles,
                    "vulkan" => SessionRenderer::Vulkan,
                    _ => return Err(invalid_option("renderer must be gles or vulkan")),
                });
            }
            "--drm-device" if drm_device.is_none() => {
                drm_device = Some(primary_drm_path(value).ok_or_else(|| {
                    invalid_option("DRM device must be a primary /dev/dri/cardN node")
                })?);
            }
            "--vrr-output" => vrr_keys.push(value.to_owned()),
            "--renderer" | "--drm-device" => {
                return Err(invalid_option("duplicate launcher option"));
            }
            _ => {
                return Err(invalid_option(
                    "unsupported launcher option; only renderer, primary DRM device and exact VRR output keys are configurable",
                ));
            }
        }
    }
    Ok(LauncherAction::Launch(SessionOptions {
        renderer: renderer.unwrap_or_default(),
        drm_device,
        vrr_outputs: VrrOutputKeys::from_keys(&vrr_keys).map_err(invalid_option)?,
    }))
}
impl SessionOptions {
    /// Read the exact validated persistent identities without granting VRR.
    pub fn vrr_outputs(&self) -> &VrrOutputKeys {
        &self.vrr_outputs
    }
    /// Canonical, typed arguments only; no original argv is retained.
    pub fn arguments(&self) -> Vec<OsString> {
        let mut args = vec![self.renderer.argument().into()];
        if let Some(device) = &self.drm_device {
            let mut arg = OsString::from("--drm-device=");
            arg.push(device);
            args.push(arg);
        }
        // Each exact validated key stays one argv value, including across
        // dbus-run-session. No user string becomes another option or shell.
        for key in self.vrr_outputs.keys() {
            let mut arg = OsString::from("--vrr-output=");
            arg.push(key);
            args.push(arg);
        }
        args
    }

    pub fn validate_renderer(&self) -> io::Result<()> {
        if self.renderer == SessionRenderer::Vulkan && !cfg!(feature = "vulkan") {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Vulkan renderer was not compiled; rebuild with --features vulkan",
            ));
        }
        Ok(())
    }

    pub fn validate_device(&self) -> io::Result<()> {
        if let Some(device) = &self.drm_device
            && !fs::metadata(device).is_ok_and(|meta| meta.file_type().is_char_device())
        {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "requested primary DRM device is unavailable",
            ));
        }
        Ok(())
    }
}

pub fn launcher_reexec(
    launcher: &Path,
    options: &SessionOptions,
    existing_bus: Option<OsString>,
) -> Command {
    let mut command = if let Some(bus) = existing_bus {
        let mut command = Command::new(launcher);
        command.env("DBUS_SESSION_BUS_ADDRESS", bus);
        command
    } else {
        let mut command = Command::new("/usr/bin/dbus-run-session");
        command.arg("--").arg(launcher);
        command
    };
    command.args(options.arguments());
    command
}

pub fn compositor_command(
    bin: &Path,
    runtime: &Path,
    ready_fd: i32,
    options: &SessionOptions,
) -> Command {
    let mut command = Command::new(bin.join("compositor"));
    command
        .args(options.arguments())
        .args([
            "--socket",
            SOCKET,
            "--ready-fd",
            &ready_fd.to_string(),
            "--xwayland-ready-file",
        ])
        .arg(runtime.join(XWAYLAND_READY_FILE));
    command
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    fn parse(args: &[&str]) -> io::Result<LauncherAction> {
        parse_launcher_args(args.iter().map(OsString::from))
    }
    fn values(command: &Command) -> Vec<OsString> {
        command.get_args().map(OsStr::to_owned).collect()
    }

    #[test]
    fn renderer_is_explicitly_typed_and_default_is_gles() {
        let default = LauncherAction::Launch(SessionOptions::default());
        assert_eq!(parse(&[]).unwrap(), default);
        assert_eq!(parse(&["--renderer=gles"]).unwrap(), default);
        assert_eq!(parse(&["--renderer", "gles"]).unwrap(), default);
        assert_eq!(parse(&["--help"]).unwrap(), LauncherAction::Help);
        let expected = LauncherAction::Launch(SessionOptions {
            renderer: SessionRenderer::Gles,
            drm_device: Some(PathBuf::from("/dev/dri/card12")),
            ..Default::default()
        });
        assert_eq!(
            parse(&["--renderer=gles", "--drm-device=/dev/dri/card12"]).unwrap(),
            expected
        );
        assert_eq!(
            parse(&["--drm-device", "/dev/dri/card12", "--renderer", "gles"]).unwrap(),
            expected
        );
    }

    #[test]
    fn compiled_renderer_gate_preserves_gles_and_rejects_deferred_backend() {
        assert!(SessionOptions::default().validate_renderer().is_ok());
        let LauncherAction::Launch(options) = parse(&["--renderer=vulkan"]).unwrap() else {
            panic!("expected launch");
        };
        assert_eq!(
            options.validate_renderer().is_ok(),
            cfg!(feature = "vulkan")
        );
        assert_eq!(options.arguments(), [OsString::from("--renderer=vulkan")]);
    }

    #[test]
    fn no_compositor_authority_or_ambiguous_arguments_can_pass_through() {
        for args in [
            vec!["--login"],
            vec!["--no-drm"],
            vec!["--ready-fd=4"],
            vec!["--socket", "attacker"],
            vec!["--xwayland-ready-file=/tmp/forged"],
            vec!["--capture-client=/tmp/client"],
            vec!["--clipboard-client=anything"],
            vec!["--computer-control-client=anything"],
            vec!["--shell-control-socket=anything"],
            vec!["--display-config-service=anything"],
            vec!["--renderer=vulkan", "--"],
            vec!["--renderer=vulkan", "--renderer=gles"],
            vec![
                "--drm-device=/dev/dri/card0",
                "--drm-device",
                "/dev/dri/card1",
            ],
            vec!["--renderer"],
            vec!["--renderer="],
            vec!["--renderer=software"],
            vec!["--renderer", "--login"],
            vec!["--drm-device"],
            vec!["--drm-device", "--login"],
            vec!["--help", "--renderer=vulkan"],
            vec!["--renderer=vulkan", "--help"],
            vec!["gles"],
        ] {
            assert!(parse(&args).is_err(), "unexpectedly accepted {args:?}");
        }
        use std::os::unix::ffi::OsStringExt;
        assert!(parse_launcher_args([OsString::from_vec(b"--renderer=\xff".to_vec())]).is_err());
    }

    #[test]
    fn only_canonical_primary_drm_nodes_are_selectable_without_accessing_devices() {
        for value in [
            "",
            "card0",
            "./dev/dri/card0",
            "/tmp/card0",
            "/dev/null",
            "/dev/dri/renderD128",
            "/dev/dri/controlD64",
            "/dev/dri/card",
            "/dev/dri/card00",
            "/dev/dri/card-1",
            "/dev/dri/card4294967296",
            "/dev/dri/by-path/pci-card",
            "/dev/dri/../card0",
            "/dev/dri/card0/../card1",
            "/dev/dri/card0=--login",
        ] {
            assert!(parse(&["--drm-device", value]).is_err(), "{value}");
        }
        for value in ["/dev/dri/card0", "/dev/dri/card1", "/dev/dri/card123"] {
            assert!(parse(&["--drm-device", value]).is_ok(), "{value}");
        }
    }

    #[test]
    fn both_dbus_reexec_routes_and_the_compositor_receive_same_canonical_choices() {
        let LauncherAction::Launch(options) =
            parse(&["--drm-device", "/dev/dri/card2", "--renderer", "gles"]).unwrap()
        else {
            panic!("expected launch options");
        };
        let launcher = Path::new("/usr/bin/lawn-session");
        let runtime = Path::new("/run/user/1000");
        let typed = [
            OsString::from("--renderer=gles"),
            OsString::from("--drm-device=/dev/dri/card2"),
        ];
        let existing = launcher_reexec(
            launcher,
            &options,
            Some("unix:path=/run/user/1000/bus".into()),
        );
        assert_eq!(existing.get_program(), launcher);
        assert_eq!(values(&existing), typed);
        assert!(existing.get_envs().any(|(key, value)| {
            key == "DBUS_SESSION_BUS_ADDRESS"
                && value == Some(OsStr::new("unix:path=/run/user/1000/bus"))
        }));
        let private = launcher_reexec(launcher, &options, None);
        assert_eq!(private.get_program(), "/usr/bin/dbus-run-session");
        assert_eq!(
            values(&private),
            [
                OsString::from("--"),
                launcher.as_os_str().to_owned(),
                typed[0].clone(),
                typed[1].clone()
            ]
        );
        // Reparse precisely what the re-exec will receive, not the user argv.
        assert_eq!(
            parse_launcher_args(values(&existing)).unwrap(),
            LauncherAction::Launch(options.clone())
        );
        assert_eq!(
            parse_launcher_args(values(&private).into_iter().skip(2)).unwrap(),
            LauncherAction::Launch(options.clone())
        );
        let compositor = compositor_command(Path::new("/usr/bin"), runtime, 19, &options);
        assert_eq!(compositor.get_program(), "/usr/bin/compositor");
        assert_eq!(
            values(&compositor),
            [
                "--renderer=gles",
                "--drm-device=/dev/dri/card2",
                "--socket",
                "lawn-0",
                "--ready-fd",
                "19",
                "--xwayland-ready-file",
                "/run/user/1000/lawn-xwayland.json"
            ]
            .map(OsString::from)
        );
        let default = compositor_command(
            Path::new("/usr/bin"),
            runtime,
            20,
            &SessionOptions::default(),
        );
        assert_eq!(
            values(&default),
            [
                "--renderer=gles",
                "--socket",
                "lawn-0",
                "--ready-fd",
                "20",
                "--xwayland-ready-file",
                "/run/user/1000/lawn-xwayland.json"
            ]
            .map(OsString::from)
        );
    }
}
