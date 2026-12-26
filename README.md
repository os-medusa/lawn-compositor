# Lawn Compositor

A Linux/Rust port of the Cutefish compositor for Medusa OS. Lawn is the
desktop shell; the compositor preserves Cutefish's in-process shell,
Wayland interfaces, window-management decisions, and EGL/GLES effects.

Source baseline: [os-medusa/cutefish-compositor at e6f5c43](https://github.com/os-medusa/cutefish-compositor/tree/e6f5c43e3d4bf772a574af28801e6d5046f64766).
The Lawn Compositor distribution is licensed under **GPL-3.0-only**,
with the original permissive notices retained for third-party material.
See [LICENSE](LICENSE) and [licensing and source notices](docs/licensing.md).
The former Apple APSL-covered pointer acceleration implementation has been
removed from this revision in favor of libinput's standard profiles.

This is a development port with a common runtime and **experimental native DRM startup**, not yet a qualified complete desktop compositor. Checked
modules implement the embedded-window frame queue, buffer and fence
lifetimes, native Linux SHM, surface mapping and commit state, sub-surface
hierarchy, presentation tracking, Toolkit event-loop fence watches, original
glass/damage parameters, parent-owned scene nodes and surface-to-scene
texture updates, per-output damage and presentation occlusion. Smithay 0.7.1
([MIT license](LICENSE.smithay), default features disabled) supplies the
recognized DMA-BUF plane ownership and DRM FourCC types. Smithay's
wayland-rs transport (pinned 0.31.11; [MIT license](LICENSE.wayland-rs))
provides the native server and client lifetime. Native EGL/GLES rendering and grouped DRM state are exercised with Mesa software and controlled KMS; physical GPU, live named-socket startup and the embedded GPUI shell remain unverified or incomplete. Reuse Smithay components where they preserve the original behavior.

## Renderer policy

The main branch is EGL/OpenGL ES only. The experimental Vulkan backend, its
session entry, dependencies, shaders and dedicated qualification workflows are
preserved in the [vulkan development branch](https://github.com/os-medusa/lawn-compositor/tree/vulkan).
Shared DRM/KMS, Wayland, damage tracking and output scheduling remain in main.
Historical port documents may describe the deferred Vulkan implementation.

## Experimental no-DRM entry point

Build and use the headless source startup on a normal Linux host:

```sh
cargo build --locked --bin lawn-compositor
target/debug/lawn-compositor --no-drm --socket lawn-test --headless-outputs 1
```

The original headless backend provides virtual outputs, XDG toplevels, SHM,
and frame callbacks, not a rendered desktop. The integrated owner is tested
through real inherited Wayland client sockets; the named runtime socket
and physical display session have not been tested in the cloud environment.
Native startup uses the existing libseat/DRM/GBM/EGL/KMS backend and must
complete initial output configuration before publishing socket readiness.
It is not yet tested on physical DRM hardware; login, demo and trusted
shell-control modes remain unavailable. Lock is not advertised without
authentication readiness. See [transactional core](docs/architecture/transactional-core.md) for the architecture and remaining verification gates.

The locked dependency metadata requires at least Rust 1.89. The verified
build uses Rust 1.101.0; the exact minimum supported compiler has not been
measured and is not advertised.

## Check the current slice

The crate depends on the public Lawn Toolkit repository at revision
`6e6d8d84eb244cd2f2b67abc627f556a378a10b1` with GUI features disabled.
The Linux native dependencies include DRM/GBM, EGL/GLES, Wayland, xkbcommon,
udev, libseat, libinput and fontconfig. Install the corresponding development packages
for your distribution (for Debian, libdrm-dev, libgbm-dev, libegl-dev,
libgles-dev, libwayland-dev, libxkbcommon-dev, libudev-dev, libseat-dev, libinput-dev,
and libfontconfig1-dev and libicu-dev for the pinned Toolkit native locale). The libseat descriptor tests select the noop backend
in an isolated subprocess, not the user's graphical seat.

```sh
cargo test --locked
cargo fmt --check
cargo check --locked
```

See the historical [port status](docs/port-status.md) and [source inventory](docs/source-inventory.tsv); the pointer acceleration entries are superseded by the [licensing migration](docs/licensing.md).

### Application launcher shortcut
In the native user session the application-launcher shortcut uses the same
Classic/FullScreen preference as Lawn Dock (Lawn Settings → Dock & Desktop).
The provider opens an ordinary Wayland window, not a privileged compositor
overlay. Outstanding activation is rechecked against the lock, seat, sleep
and session generation. An explicitly chosen provider is never replaced with
the old Launchpad. With no saved preference and no Classic activation service,
the compositor can still toggle an already-owned legacy Launchpad service.
