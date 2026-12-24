# Lawn Compositor

A Linux/Rust port of the Cutefish compositor for Medusa OS. Lawn is the
desktop shell; the compositor preserves Cutefish's in-process shell,
Wayland interfaces, window-management decisions, and EGL/GLES effects.

Source baseline: [os-medusa/cutefish-compositor at 39267e8](https://github.com/os-medusa/cutefish-compositor/tree/39267e80e1e7ae66e6cb761ec08a47013aee17a8).
The exact original license files remain in this repository, including the
Chromium, sommelier and APSL notices that apply to their corresponding
source modules.

This is an incremental port, **not a runnable compositor yet**. The first
checked modules implement the original embedded-window frame queue and the
render-side buffer/commit contract. Production scene, surface, EGL renderer,
native GPUI host and Wayland backend are not implemented here.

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
