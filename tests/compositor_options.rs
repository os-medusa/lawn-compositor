// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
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
    assert_eq!(o.display_config_service, "org.cutefish.DisplayConfig");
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
