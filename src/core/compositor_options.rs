use crate::{
    compositor::output_scale::OutputScale, display::vrr_output_selection::VrrOutputSelection,
    ipc::display_config_service::SERVICE,
};
use lawn_toolkit::base::{
    command_line::{CommandLineOption, CommandLineParser},
    logging::{LogCategory, LogLevel},
    strings::{to_double, to_number},
};
/// Explicit render backend request. The established GLES path remains the
/// default; an unavailable opt-in must never silently acquire another backend.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RendererBackend {
    #[default]
    Gles,
    Vulkan,
}

#[derive(Clone, Debug)]
pub struct CompositorOptions {
    pub socket_name: String,
    pub drm_device: String,
    pub no_drm: bool,
    pub renderer: RendererBackend,
    pub backdrop_scratch_cache_cap_bytes: u64,
    /// Explicit persistent physical output selection, not accepted KMS state.
    pub vrr_outputs: VrrOutputSelection,
    pub headless_outputs: i32,
    pub wm_demo: bool,
    pub wm_demo_script: bool,
    pub shell_control_socket: String,
    pub login: bool,
    pub ready_fd: i32,
    /// Session-owned listening descriptor; never used by direct startup.
    pub wayland_fd: i32,
    pub recovery: bool,
    pub clipboard_clients: Vec<String>,
    pub capture_clients: Vec<String>,
    pub computer_control_clients: Vec<String>,
    pub window_placement_clients: Vec<String>,
    pub input_method_id: String,
    pub scale: OutputScale,
    pub animation_duration_scale: f64,
    pub display_config_service: String,
    pub xwayland: bool,
    pub xwayland_software: bool,
    pub xwayland_ready_file: String,
    pub log_rules: String,
}
impl CompositorOptions {
    /// The host passes whether the original optional XWayland frontend is
    /// compiled in. Do not advertise unavailable frontend options.
    pub fn parse<S: AsRef<str>>(arguments: &[S], xwayland_supported: bool) -> Option<Self> {
        let mut parser = CommandLineParser::default();
        parser.set_application_description("Medusa OS Wayland compositor");
        parser.set_application_version("1.0");
        parser.add_help_option();
        parser.add_version_option();
        let mut add = |name, description, value, default| {
            parser.add_option(CommandLineOption::new([name], description, value, default))
        };
        add("socket", "Wayland socket name to listen on.", "name", "");
        add(
            "replace",
            "Restart the running supervised session compositor.",
            "",
            "",
        );
        add(
            "wayland-fd",
            "Inherited session Wayland listening descriptor.",
            "fd",
            "",
        );
        add("recovery", "Start a replacement generation locked.", "", "");
        add(
            "drm-device",
            "DRM device to drive, e.g. /dev/dri/card0.",
            "path",
            "",
        );
        add(
            "no-drm",
            "Run the Wayland server only, without acquiring a display.",
            "",
            "",
        );
        add(
            "renderer",
            "Render backend: gles (default), vulkan (experimental; native requires exact DRM/driver support, no DRM uses offscreen qualification).",
            "backend",
            "gles",
        );
        add(
            "backdrop-scratch-cache-mib",
            "Soft cap on historical backdrop scratch textures in MiB (0 disables).",
            "mib",
            "0",
        );
        add(
            "vrr-output",
            "Request experimental VRR for an exact persistent physical display key (repeatable, default fixed refresh).",
            "persistent-display-key",
            "",
        );
        add(
            "headless-outputs",
            "Number of deterministic virtual outputs in --no-drm mode.",
            "count",
            "1",
        );
        add(
            "wm-demo",
            "Enable development-only F1–F9 WM shortcuts.",
            "",
            "",
        );
        add(
            "wm-demo-script",
            "Development only: drive the window manager through a timed sequence instead of waiting for the demo keys.",
            "",
            "",
        );
        add(
            "shell-control-socket",
            "Path of the control socket the session passes trusted shell connections over.",
            "path",
            "",
        );
        add(
            "login",
            "Start the internal login screen for greetd session handoff.",
            "",
            "",
        );
        add(
            "ready-fd",
            "Session startup notification file descriptor.",
            "fd",
            "",
        );
        add(
            "clipboard-client",
            "Executable permitted to manage clipboard contents; may be repeated.",
            "path",
            "",
        );
        add(
            "capture-client",
            "Allow this executable to capture outputs (repeatable).",
            "path",
            "",
        );
        add(
            "computer-control-client",
            "Allow this executable to ask for control of the computer (repeatable).",
            "path",
            "",
        );
        add(
            "window-placement-client",
            "Allow this executable to place its own windows (repeatable).",
            "path",
            "",
        );
        add(
            "input-method",
            "Development only: run this input-method desktop file id instead of the saved selection, also without a display.",
            "id",
            "",
        );
        add(
            "scale",
            "Output scale, a decimal from 1.0 through 4.0.",
            "factor",
            "1.0",
        );
        add(
            "display-config-service",
            "Session D-Bus name for native display configuration.",
            "name",
            SERVICE,
        );
        if xwayland_supported {
            add(
                "xwayland",
                "Enable the X11 frontend (enabled by default).",
                "",
                "",
            );
            add(
                "no-xwayland",
                "Disable the X11 frontend; overrides --xwayland.",
                "",
                "",
            );
            add(
                "xwayland-shm",
                "Use Xwayland software buffers for diagnostics.",
                "",
                "",
            );
        }
        add(
            "xwayland-ready-file",
            "Publish DISPLAY/XAUTHORITY as JSON when available.",
            "path",
            "",
        );
        add(
            "animation-duration-scale",
            "Stretch every animation by this factor, to judge motion slowly.",
            "factor",
            "1",
        );
        add(
            "log-rules",
            "Logging rules, e.g. \"cutefish.compositor.debug=true;cutefish.drm=true\".",
            "rules",
            "",
        );
        parser.process(arguments);
        fn invalid(message: &str) -> Option<CompositorOptions> {
            LogCategory::default_category().log(LogLevel::Critical, |s| {
                s.append(message);
            });
            None
        }
        let vrr_outputs = match VrrOutputSelection::from_keys(parser.values("vrr-output")) {
            Ok(selection) => selection,
            Err(message) => return invalid(message),
        };
        if !vrr_outputs.is_empty() && (parser.is_set("no-drm") || parser.is_set("login")) {
            return invalid("--vrr-output requires a native non-login desktop session");
        }
        let Some(scale) = OutputScale::parse(parser.value("scale")) else {
            return invalid("Invalid output scale; expected a decimal from 1.0 through 4.0");
        };
        let Some(animation_duration_scale) =
            to_double(parser.value("animation-duration-scale")).filter(|value| *value > 0.)
        else {
            return invalid("Invalid --animation-duration-scale; expected a positive number");
        };
        let mut ready_fd = -1;
        if parser.is_set("ready-fd") {
            let Some(fd) = to_number::<i32>(parser.value("ready-fd"), 10)
                .filter(|fd| *fd >= 3 && set_ready_fd_cloexec(*fd))
            else {
                return invalid("Invalid session startup file descriptor");
            };
            ready_fd = fd;
        }
        if parser.is_set("replace") {
            return invalid("--replace must be used alone");
        }
        let mut wayland_fd = -1;
        if parser.is_set("wayland-fd") {
            let Some(fd) = to_number::<i32>(parser.value("wayland-fd"), 10)
                .filter(|fd| *fd >= 3 && *fd != ready_fd && set_ready_fd_cloexec(*fd))
            else {
                return invalid("Invalid inherited Wayland listener");
            };
            if parser.value("socket").is_empty() || parser.is_set("login") || ready_fd < 3 {
                return invalid("--wayland-fd requires a named supervised desktop and ready fd");
            }
            wayland_fd = fd;
        }
        let recovery = parser.is_set("recovery");
        if recovery && (wayland_fd < 3 || parser.is_set("no-drm")) {
            return invalid("--recovery requires a supervised native desktop");
        }
        let no_drm = parser.is_set("no-drm");
        let renderer = match parser.value("renderer") {
            "gles" => RendererBackend::Gles,
            "vulkan" => RendererBackend::Vulkan,
            _ => return invalid("Invalid --renderer; expected gles or vulkan"),
        };
        let Some(backdrop_scratch_cache_cap_mib) =
            to_number::<u64>(parser.value("backdrop-scratch-cache-mib"), 10)
                .filter(|mib| *mib <= 4096)
        else {
            return invalid("Invalid --backdrop-scratch-cache-mib; expected 0 through 4096");
        };
        let headless_outputs = if no_drm {
            let Some(count) = to_number::<i32>(parser.value("headless-outputs"), 10)
                .filter(|count| (1..=16).contains(count))
            else {
                return invalid("Invalid --headless-outputs count; expected 1 through 16");
            };
            count
        } else {
            1
        };
        let value = |name| parser.value(name).to_owned();
        let values = |name| parser.values(name).to_vec();
        let is_set = |name| parser.is_set(name);
        Some(Self {
            socket_name: value("socket"),
            drm_device: value("drm-device"),
            no_drm,
            renderer,
            backdrop_scratch_cache_cap_bytes: backdrop_scratch_cache_cap_mib << 20,
            vrr_outputs,
            headless_outputs,
            wm_demo: is_set("wm-demo"),
            wm_demo_script: is_set("wm-demo-script"),
            shell_control_socket: value("shell-control-socket"),
            login: is_set("login"),
            ready_fd,
            wayland_fd,
            recovery,
            clipboard_clients: values("clipboard-client"),
            capture_clients: values("capture-client"),
            computer_control_clients: values("computer-control-client"),
            window_placement_clients: values("window-placement-client"),
            input_method_id: value("input-method"),
            scale,
            animation_duration_scale,
            display_config_service: value("display-config-service"),
            xwayland: xwayland_supported && !is_set("no-xwayland"),
            xwayland_software: xwayland_supported && is_set("xwayland-shm"),
            xwayland_ready_file: value("xwayland-ready-file"),
            log_rules: value("log-rules"),
        })
    }
    /// Admission before a compositor runtime, native seat or listener exists.
    /// Native admission additionally requires the actual DRM-matched device,
    /// modifier pool, reservation synchronization and a lit KMS route before ready.
    /// Experimental Vulkan is never used for the privileged login session.
    pub fn validate_renderer(&self) -> std::io::Result<()> {
        use std::io::{Error, ErrorKind};
        if self.renderer != RendererBackend::Vulkan {
            return Ok(());
        }
        if self.login {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "Experimental Vulkan rendering cannot present a secure login screen",
            ));
        }
        if !cfg!(feature = "vulkan") {
            return Err(Error::new(
                ErrorKind::Unsupported,
                "Vulkan renderer was not compiled; rebuild with --features vulkan",
            ));
        }
        if !self.no_drm && !self.drm_device.is_empty() {
            use std::os::unix::fs::FileTypeExt;
            // An absent requested node is rejected before acquiring a seat or
            // constructing any session. Real admission uses the seat-loaned fd.
            if !std::fs::metadata(&self.drm_device)
                .is_ok_and(|meta| meta.file_type().is_char_device())
            {
                return Err(Error::new(
                    ErrorKind::NotFound,
                    "Native Vulkan requested DRM device is unavailable",
                ));
            }
        }
        Ok(())
    }
    pub fn demo_enabled(&self) -> bool {
        self.wm_demo || self.wm_demo_script
    }
    /// Original capture allowlist starts with the build's installed portal
    /// backend, never the screenshot or recorder executables.
    pub fn capture_executables(&self, portal_backend: &str) -> Vec<String> {
        std::iter::once(portal_backend.to_owned())
            .chain(self.capture_clients.iter().cloned())
            .collect()
    }
}
#[allow(unsafe_code)]
fn set_ready_fd_cloexec(fd: i32) -> bool {
    // SAFETY: the numeric descriptor is passed directly to an integer-only
    // fcntl command. Invalid/closed descriptors return EBADF; no borrowed
    // Rust FD is constructed before validation, and ownership is unchanged.
    unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) >= 0 }
}
