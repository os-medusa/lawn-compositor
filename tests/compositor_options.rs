use lawn_compositor::core::{
    compositor_options::{CompositorOptions, RendererBackend},
    logging::{self, LogLevel},
};
use std::os::fd::{AsFd, AsRawFd};
fn parse(args: &[&str]) -> Option<CompositorOptions> {
    let argv = std::iter::once("cutefish-compositor")
        .chain(args.iter().copied())
        .collect::<Vec<_>>();
    CompositorOptions::parse(&argv, true)
}
#[test]
fn source_defaults_and_optional_xwayland() {
    let o = parse(&[]).unwrap();
    assert!(o.socket_name.is_empty());
    assert!(!o.no_drm);
    assert_eq!(o.renderer, RendererBackend::Gles);
    assert_eq!(o.headless_outputs, 1);
    assert_eq!(o.ready_fd, -1);
    assert_eq!(o.scale.numerator(), 120);
    assert_eq!(o.display_config_service, "ru.medusium.lawn.DisplayConfig");
    assert!(o.clipboard_clients.is_empty());
    assert!(o.log_rules.is_empty());
    assert!(o.xwayland);
    assert!(
        !CompositorOptions::parse(&["cutefish-compositor"], false)
            .unwrap()
            .xwayland
    );
}
#[test]
fn source_values_repeats_and_capture_paths() {
    let o = parse(&[
        "--socket",
        "wayland-9",
        "--no-drm",
        "--headless-outputs=3",
        "--scale",
        "1.5",
        "--capture-client",
        "/a",
        "--capture-client=/b",
        "--login",
        "--input-method",
        "fcitx5",
        "--log-rules",
        "cutefish.drm.debug=true",
    ])
    .unwrap();
    assert_eq!(o.socket_name, "wayland-9");
    assert!(o.no_drm);
    assert_eq!(o.headless_outputs, 3);
    assert_eq!(o.scale.numerator(), 180);
    assert_eq!(o.capture_clients, ["/a", "/b"]);
    assert!(o.login);
    assert_eq!(o.input_method_id, "fcitx5");
    assert_eq!(o.log_rules, "cutefish.drm.debug=true");
    let portal = "/usr/libexec/xdg-desktop-portal-cutefish";
    assert_eq!(parse(&[]).unwrap().capture_executables(portal), [portal]);
    assert_eq!(o.capture_executables(portal), [portal, "/a", "/b"]);
    let o = parse(&[
        "--xwayland",
        "--no-xwayland",
        "--xwayland-shm",
        "--wm-demo-script",
    ])
    .unwrap();
    assert!(!o.xwayland);
    assert!(o.xwayland_software);
    assert!(o.demo_enabled());
}
#[test]
fn source_backdrop_scratch_cap_option_is_bounded_and_opt_in() {
    assert_eq!(parse(&[]).unwrap().backdrop_scratch_cache_cap_bytes, 0);
    for mib in [0u64, 1, 32, 4096] {
        let arg = format!("--backdrop-scratch-cache-mib={mib}");
        assert_eq!(
            parse(&[&arg]).unwrap().backdrop_scratch_cache_cap_bytes,
            mib << 20,
        );
    }
    for invalid in ["-1", "4097", "1.5", "invalid", "18446744073709551616"] {
        let arg = format!("--backdrop-scratch-cache-mib={invalid}");
        assert!(parse(&[&arg]).is_none());
    }
}
#[test]
fn source_rejects_invalid_options() {
    for args in [
        &["--scale", "5"][..],
        &["--scale", "1,5"],
        &["--no-drm", "--headless-outputs", "0"],
        &["--no-drm", "--headless-outputs", "17"],
        &["--ready-fd", "2"],
        &["--ready-fd", "x"],
        &["--animation-duration-scale", "0"],
        &["--renderer", "auto"],
    ] {
        assert!(parse(args).is_none());
    }
    assert!(parse(&["--headless-outputs", "0"]).is_some());
}
#[test]
fn exact_vrr_output_options_follow_persistent_physical_identity() {
    use lawn_compositor::display::{
        display_identity::DisplayIdentity,
        display_types::{DisplayConnectionType, DisplayMode, DisplaySnapshot, HardwareSnapshot},
    };
    use lawn_toolkit::base::geometry::Size;
    let digest = "ab".repeat(32);
    let edid = format!("edid:{digest}");
    let port = "port:/sys/devices/pci0000:00/0000:00:02.0/DP-2";
    let qualified = format!("{edid}@/sys/devices/pci0000:00/0000:00:02.0/DP-1");
    assert!(parse(&[]).unwrap().vrr_outputs.is_empty());
    let args = format!("--vrr-output={edid}");
    let selected = parse(&["--vrr-output", port, &args, "--vrr-output", port])
        .unwrap()
        .vrr_outputs;
    assert_eq!(selected.keys().len(), 2);
    assert!(selected.keys().contains(&edid));
    assert!(selected.keys().contains(port));
    for invalid in [
        "",
        "all",
        "auto",
        "DP-1",
        "output-6c689a47-013f-4f20-8054-88f48b0fb7f8",
        "virtual:card0/DP-1",
        "edid:bad",
        "port:",
        "port:DP-1",
        "port:*/DP-1",
        " port:/dev/dri/card0/DP-1",
    ] {
        assert!(parse(&["--vrr-output", invalid]).is_none());
    }
    for mode in ["--no-drm", "--login"] {
        assert!(parse(&[mode, "--vrr-output", &edid]).is_none());
    }

    // Use the source identity allocator, not invented stable session IDs.
    let display = |port_key: &str, edid_key: &str| {
        let mode = DisplayMode {
            pixel_size: Size::new(1920, 1080),
            refresh_millihz: 60_000,
            horizontal_total: 2200,
            vertical_total: 1125,
            ..Default::default()
        };
        DisplaySnapshot {
            port_key: port_key.into(),
            edid_key: edid_key.into(),
            connector_name: port_key.rsplit('/').next().unwrap().into(),
            device_path: "/dev/dri/card0".into(),
            physical_size_mm: Size::new(600, 340),
            connection_type: DisplayConnectionType::External,
            modes: vec![mode.clone()],
            current_mode: Some(mode),
            ..Default::default()
        }
    };
    let dp1 = "/sys/devices/pci0000:00/0000:00:02.0/DP-1";
    let dp2 = "/sys/devices/pci0000:00/0000:00:02.0/DP-2";
    let dp3 = "/sys/devices/pci0000:00/0000:00:02.0/DP-3";
    let snapshot = |mut displays: Vec<DisplaySnapshot>| {
        DisplayIdentity::default().assign(&mut displays);
        HardwareSnapshot {
            compositor_instance_id: "instance".into(),
            seat_id: "seat0".into(),
            topology_generation: 1,
            displays,
        }
    };
    let first = snapshot(vec![display(dp1, &digest), display(dp2, "")]);
    let second = snapshot(vec![
        display(dp1, &digest),
        display(dp2, ""),
        display(dp3, ""),
    ]);
    assert!(first.is_valid() && second.is_valid());
    let old_id = first.displays[0].session_id.clone();
    let current = second
        .displays
        .iter()
        .find(|d| d.persistent_key == edid)
        .unwrap();
    let current_id = current.session_id.clone();
    assert_ne!(old_id, current_id);
    assert!(selected.matches(&second, &current_id));
    assert!(!selected.matches(&second, &old_id));
    assert!(selected.matches(&second, &second.displays[1].session_id));
    assert!(!selected.matches(&second, &second.displays[2].session_id));

    let single = parse(&["--vrr-output", &edid]).unwrap().vrr_outputs;
    let unplugged = snapshot(vec![display(dp2, "")]);
    assert!(!single.matches(&unplugged, &unplugged.displays[0].session_id));

    let duplicates = snapshot(vec![display(dp1, &digest), display(dp2, &digest)]);
    assert!(duplicates.is_valid());
    assert!(
        duplicates
            .displays
            .iter()
            .all(|d| !single.matches(&duplicates, &d.session_id))
    );
    let one_port = parse(&["--vrr-output", &qualified]).unwrap().vrr_outputs;
    assert!(one_port.matches(&duplicates, &duplicates.displays[0].session_id));
    assert!(!one_port.matches(&duplicates, &duplicates.displays[1].session_id));

    // Fail closed even if a supplied snapshot has duplicate persistent
    // keys but otherwise distinct valid port/session identities.
    let mut ambiguous = second.clone();
    ambiguous.displays[1].persistent_key = edid.clone();
    assert!(ambiguous.is_valid());
    assert!(!single.matches(&ambiguous, &current_id));
    let mut virtualized = second;
    virtualized.displays[0].connection_type = DisplayConnectionType::Virtual;
    assert!(!single.matches(&virtualized, &current_id));
}
#[test]
fn source_ready_descriptor_sets_cloexec_without_taking_it() {
    let (_r, w) = rustix::pipe::pipe().unwrap();
    let fd = w.as_raw_fd();
    assert!(fd >= 3);
    let o = parse(&["--ready-fd", &fd.to_string()]).unwrap();
    assert_eq!(o.ready_fd, fd);
    assert!(
        rustix::io::fcntl_getfd(w.as_fd())
            .unwrap()
            .contains(rustix::io::FdFlags::CLOEXEC)
    );
    assert_eq!(rustix::io::write(&w, b"x").unwrap(), 1);
}
#[test]
fn source_logging_categories_and_rules() {
    let drm = logging::cf_drm();
    let scene = logging::cf_scene();
    assert!(drm.is_enabled(LogLevel::Info));
    assert!(!drm.is_enabled(LogLevel::Debug));
    logging::set_logging_rules("cutefish.drm.debug=true;cutefish.scene=false");
    assert!(drm.is_enabled(LogLevel::Debug));
    assert!(!scene.is_enabled(LogLevel::Warning));
    logging::set_logging_rules("");
    assert!(!drm.is_enabled(LogLevel::Debug));
    assert!(scene.is_enabled(LogLevel::Warning));
    use lawn_toolkit::base::logging as toolkit_log;
    use std::sync::{Arc, Mutex};
    let lines = Arc::new(Mutex::new(Vec::new()));
    toolkit_log::set_handler(Some(Arc::new({
        let lines = lines.clone();
        move |category, level, message| {
            if category.name() == "cutefish.wayland" {
                lines
                    .lock()
                    .unwrap()
                    .push(toolkit_log::format_line(category, level, message));
            }
        }
    })));
    logging::cf_wayland().log(LogLevel::Info, |s| {
        s.append("started").append(3);
    });
    toolkit_log::set_handler(None);
    assert_eq!(*lines.lock().unwrap(), ["cutefish.wayland: started 3"]);
}

#[test]
fn explicit_renderer_admission_does_not_silently_select_another_backend() {
    let gles = parse(&["--renderer=gles"]).unwrap();
    assert_eq!(gles.renderer, RendererBackend::Gles);
    assert!(gles.validate_renderer().is_ok());
    let native = parse(&["--renderer=vulkan"]).unwrap();
    assert_eq!(native.renderer, RendererBackend::Vulkan);
    assert_eq!(native.validate_renderer().is_ok(), cfg!(feature = "vulkan"));
    let unavailable = parse(&[
        "--renderer=vulkan",
        "--drm-device",
        "/nonexistent/lawn-card",
    ])
    .unwrap();
    assert!(unavailable.validate_renderer().is_err());
    let native_login = parse(&["--renderer=vulkan", "--login"]).unwrap();
    assert!(
        native_login
            .validate_renderer()
            .unwrap_err()
            .to_string()
            .contains("secure login")
    );
    let login = parse(&["--no-drm", "--renderer=vulkan", "--login"]).unwrap();
    assert!(
        login
            .validate_renderer()
            .unwrap_err()
            .to_string()
            .contains("secure login")
    );
    let offscreen = parse(&["--no-drm", "--renderer=vulkan"]).unwrap();
    assert_eq!(
        offscreen.validate_renderer().is_ok(),
        cfg!(feature = "vulkan")
    );
}
