# Lawn Compositor

A Linux/Rust port of the Cutefish compositor for Medusa OS. Lawn is the
desktop shell; the compositor preserves Cutefish's in-process shell,
Wayland interfaces, window-management decisions, and EGL/GLES effects.

Source baseline: [os-medusa/cutefish-compositor at e6f5c43](https://github.com/os-medusa/cutefish-compositor/tree/e6f5c43e3d4bf772a574af28801e6d5046f64766).
The exact original license files remain in this repository, including the
Chromium, sommelier and APSL notices that apply to their corresponding
source modules.

This is an incremental port, **not a runnable compositor yet**. Checked
modules implement the embedded-window frame queue, buffer and fence
lifetimes, native Linux SHM, surface mapping and commit state, sub-surface
hierarchy, presentation tracking, Toolkit event-loop fence watches, original
glass/damage parameters, parent-owned scene nodes and surface-to-scene
texture updates, per-output damage and presentation occlusion. Smithay 0.7.1
([MIT license](LICENSE.smithay), default features disabled) supplies the
recognized DMA-BUF plane ownership and DRM FourCC types. Smithay's
wayland-rs transport (pinned 0.31.11; [MIT license](LICENSE.wayland-rs))
provides the native server and client lifetime. Production
GPU rendering, EGL import, native GPUI host and live Wayland backend
remain incomplete; reuse Smithay components where they preserve the original
behavior.

## Check the current slice

The crate depends on the private Lawn Toolkit repository at revision
`6e6d8d84eb244cd2f2b67abc627f556a378a10b1` with GUI features disabled.
Configure access to the private repository using your normal Git credentials.
The Linux native dependencies include DRM/GBM, EGL/GLES, Wayland, xkbcommon,
udev, libseat, libinput and fontconfig. Install the corresponding development packages
for your distribution (for Debian, libdrm-dev, libgbm-dev, libegl-dev,
libgles-dev, libwayland-dev, libxkbcommon-dev, libudev-dev, libseat-dev, libinput-dev,
and libfontconfig1-dev). The libseat descriptor tests select the noop backend
in an isolated subprocess, not the user's graphical seat.

```sh
cargo test --locked
cargo fmt --check
cargo check --locked
```

See [port status](docs/port-status.md) and the [source inventory](docs/source-inventory.tsv).
