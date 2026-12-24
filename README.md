# Lawn Compositor

A Linux/Rust port of the Cutefish compositor for Medusa OS. Lawn is the
desktop shell; the compositor preserves Cutefish's in-process shell,
Wayland interfaces, window-management decisions, and EGL/GLES effects.

Source baseline: [os-medusa/cutefish-compositor at e6f5c43](https://github.com/os-medusa/cutefish-compositor/tree/e6f5c43e3d4bf772a574af28801e6d5046f64766).
The exact original license files remain in this repository, including the
Chromium, sommelier and APSL notices that apply to their corresponding
source modules.

This is an incremental port, **not a runnable compositor yet**. Checked modules implement the embedded-window frame queue, buffer and fence
lifetimes, native Linux SHM, surface mapping and commit state, sub-surface
hierarchy, presentation tracking and native Toolkit event-loop fence watches.
Production scene, EGL renderer, native GPUI host and live Wayland backend
remain incomplete. Smithay is not a dependency yet; use its compatible
low-level components selectively without replacing the original architecture.

## Check the current slice

The crate depends on the private Lawn Toolkit repository at revision
`6e6d8d84eb244cd2f2b67abc627f556a378a10b1` with GUI features disabled.
Configure access to the private repository using your normal Git credentials.

```sh
cargo test --locked
cargo fmt --check
cargo check --locked
```

See [port status](docs/port-status.md) and the [source inventory](docs/source-inventory.tsv).
