# Compositor

A Rust Wayland compositor for Lawn on Medusa OS, ported from Cutefish.
It owns windows, input, retained scene state and display hardware. The optional Lawn
dock and panel run as separate Wayland clients.

Source baseline: [os-medusa/cutefish-compositor at e6f5c43](https://github.com/os-medusa/cutefish-compositor/tree/e6f5c43e3d4bf772a574af28801e6d5046f64766).
The Compositor distribution is licensed under **GPL-3.0-only**,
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
provides the native server and client lifetime. Native EGL/GLES rendering and grouped DRM state have software and controlled-KMS coverage; these checks do not qualify a physical desktop. Reuse Smithay components where they preserve the original behavior.

## System and process ownership

The following diagram describes the **current native desktop session**. The
[`lawn-session`](crates/lawn-session/Cargo.toml) launcher is a separate
Cargo workspace package and executable, shipped in the same installed
`compositor` system package. It supervises the compositor session, not a
second window manager or renderer. [`SessionRuntime`](src/core/session_runtime.rs)
is the owner inside the compositor process, not the launcher executable.

```mermaid
flowchart TD
    login["Lawn Wayland session entry"] --> launcher["lawn-session: session supervisor"]
    launcher --> runtime
    subgraph compositor["compositor process"]
        runtime["SessionRuntime"] --> wm["Wayland, WM, input and output owners"]
        wm --> scene["Retained scene and output frame planning"]
        wallpaper["WallpaperRuntime: selected source and shared picture cache"] --> scene
        runtime --> wallpaper
        runtime --> services["SessionServicesRuntime: external shell supervision"]
    end
    services --> dock["Optional lawn-dock process"]
    services --> panel["Optional lawn-panel process"]
    dock -->|Wayland| wm
    panel -->|Wayland| wm
    scene --> hardware["EGL/GLES and DRM/KMS outputs"]
    future["Planned unified Lawn Shell: one external process"] -.->|Future integration| wm
```

The separate Dock and Panel are the current implementation; a single external
Lawn Shell is the intended direction, not an existing unified runtime.
Wallpaper selection, its shared picture cache and retained scene stay in the
compositor. See the [ordinary wallpaper revision contract](docs/ordinary-wallpaper-revision-contract.md),
[external shell contract](docs/external-shell-contract.md), and
[package migration](docs/packaging.md#project-and-package-migration).
This diagram does not establish boot/greeter-to-desktop handoff, real
login/lock continuity or physical display qualification.

## How a frame reaches an output

The executable selects a backend, not a second window manager: both the native
and `--no-drm` paths use the same [session owner](src/core/session_runtime.rs).
Lawn Dock and Panel are optional Wayland processes in the native user session.
The compositor owns stacking, work areas, input routing and lock policy. Only
[verified, supervised shell components](src/core/external_shell.rs) receive
their role-specific private connection.

```mermaid
flowchart TD
    apps["Wayland apps and optional XWayland"] --> runtime["SessionRuntime: protocols, WM, input and session state"]
    shell["External lawn-panel and lawn-dock"] --> runtime
    runtime --> surfaces["SurfaceHierarchy: ordered commits and acquire dependencies"]
    surfaces --> scene["Retained scene and per-output damage"]
    scene --> plan["Native: OutputFrameBinding and FramePlan"]
    runtime --> virtual["No DRM: virtual outputs and callback clock"]
    plan -->|Idle, callbacks or copies| noflip["No display commit"]
    plan -->|Present| route{"Eligible hardware planes?"}
    route -->|Direct scanout, when permitted| kms["DRM atomic commit"]
    route -->|Composition needed| gpu["EGL/GLES and GBM, optionally with overlays"]
    gpu --> kms
    kms -->|Matching flip| complete["Resolve presentation and output damage"]
    kms -->|Failure or missing flip| recover["Preserve damage and retain unproven buffers"]
    recover -.->|Repaint after recovery| plan
```

1. A [surface commit](src/compositor/sub_surface.rs) snapshots pending buffer,
   role and layout changes. Synchronized subsurfaces latch as a group when
   dependencies permit. Applied state updates the retained scene; the
   [pending-upload index](src/compositor/texture_upload.rs) tracks storage work,
   not which pixels have reached a display.
2. On a native output's clock, [OutputFrameBinding](src/display/output_frame_binding.rs)
   evaluates damage in its viewport, callbacks, copies, feedback, producer and
   capture demand. [FramePlan](src/backend/drm/frame_plan.rs) distinguishes idle,
   callbacks-only, copies-only and present. A callback can pace a client without
   drawing pixels or claiming a presentation.
3. For a present, the [draw host](src/backend/drm/scene_output_host.rs) tries
   eligible direct scanout before acquiring an EGL target, subject to the
   current topology and native validation. Otherwise it prepares
   a composited primary, optionally with validated hardware overlays.
   [DrmOutputFrames](src/backend/drm/drm_output_frames.rs) submits the selected
   planes via the scanout controller. Grouped display configuration has a
   [separate atomic coordinator](src/backend/drm/drm_commit_coordinator.rs).
4. A queue reservation is not a presentation. [OutputFrames](src/backend/drm/submitted_frame.rs)
   owns scanout buffers; the [presentation tracker](src/backend/drm/presentation_tracker.rs)
   matches feedback to submissions. If a flip goes missing, feedback is
   discarded, [unpaid output damage](src/scene/damage_tracker.rs) survives, and
   storage that may still be scanned out is retained or quarantined. Proving
   that a route was replaced or disabled allows retirement; it does not supply
   a presentation timestamp.

In [headless mode](src/backend/headless/headless_backend.rs), virtual outputs
pace callbacks without DRM scanout or a rendered desktop. A headless protocol
pass is not evidence about physical presentation, power use or display quality.

## Renderer policy

The main branch is EGL/OpenGL ES only. The experimental Vulkan backend, its
session entry, dependencies, shaders and dedicated qualification workflows are
preserved in the [vulkan development branch](https://github.com/os-medusa/lawn-compositor/tree/vulkan).
Shared DRM/KMS, Wayland, damage tracking and output scheduling remain in main.
Historical port documents may describe the deferred Vulkan implementation.

## Experimental no-DRM entry point

Build and use the headless source startup on a normal Linux host:

```sh
./scripts/build-stock --bin compositor
target/debug/compositor --no-drm --socket lawn-test --headless-outputs 1
```

The original headless backend provides virtual outputs, XDG toplevels, SHM,
and frame callbacks, not a rendered desktop. The integrated owner is tested
through real inherited Wayland client sockets; the named runtime socket
and physical display checks are separate [validation gates](docs/validation.md).
Native startup uses the existing libseat/DRM/GBM/EGL/KMS backend and must
complete initial output configuration before publishing socket readiness.
Native greeter mode requires a native input backend, a configured display and
an authentication owner; it does not open an ordinary application socket.
A normal native session can run without lock support if the trusted lock owner
is unavailable. Demo and trusted shell-control startup are unsupported. See [transactional core](docs/architecture/transactional-core.md) for the architecture and remaining verification gates.

The locked dependency metadata requires at least Rust 1.89. The verified
build uses Rust 1.101.0; the exact minimum supported compiler has not been
measured and is not advertised.

## Project and package identity

The project, Cargo/Arch package and default executable are named
`compositor`. Its declared Medusa OS system ID is
`ru.medusium.compositor` (Cargo package metadata, not a new D-Bus name).
The repository URL is unchanged. Existing Lawn components keep their
IPC, Wayland protocol and settings identities; the Rust library target
remains `lawn_compositor`. The installed legacy command
`/usr/bin/lawn-compositor` is a compatibility link to
`/usr/bin/compositor`, not another worker or session. See
[package migration](docs/packaging.md#project-and-package-migration).

## Session restart

For a desktop started via `lawn-session`, request compositor replacement
with `compositor --replace`. The supervisor retains the Wayland
listener and replacement starts locked; client recovery depends on client
support. See [session restart architecture and qualification](docs/architecture/session-restart.md).

## Validation status

Historical virtual-DRM baseline: the [locked Linux validation](https://github.com/os-medusa/lawn-compositor/actions/runs/52135417930)
and [virtual-seat qualification](https://github.com/os-medusa/lawn-compositor/actions/runs/52136789292)
passed on commit `8585ca3`: a clean Debian guest booted the native Wayland
entry point over virtual DRM, accepted SHM client frames and observed KMS
completions. This is not a physical-GPU or full desktop qualification. Later
source changes require their own exact validation; see [validation gates](docs/validation.md).
The current compositor-side [shell contracts](docs/external-shell-contract.md)
and [independent desktop acceptance](docs/native-shell-qualification.md)
are separate from this historical baseline.

## Check the current slice

The crate depends on the public Lawn Toolkit and Lawn Launcher Selection
repositories' `main` branches, with Toolkit GUI features disabled by default.
`Cargo.lock` records exact source commits. For ordinary online development,
`./scripts/build-stock` refreshes only these two declared main-branch dependencies
only if their remote main revisions moved, then builds with the resulting lockfile.
Review and commit any lock changes.
The helper requires Bash, Python 3.11+ (`tomllib`) and Cargo with
`--target host-tuple` support; use the verified Rust 1.101.0 toolchain.
For offline development or exact reproduction, pass `--offline` or `--locked`
to the helper, or call Cargo directly. Release packaging and CI keep their
existing strictly locked builds.
The Linux native dependencies include DRM/GBM, EGL/GLES, Wayland, xkbcommon,
udev, libseat, libinput and fontconfig. Install the corresponding development packages
for your distribution (for Debian, libdrm-dev, libgbm-dev, libegl-dev,
libgles-dev, libwayland-dev, libxkbcommon-dev, libudev-dev, libseat-dev, libinput-dev,
and libfontconfig1-dev and libicu-dev for the pinned Toolkit native locale). The libseat descriptor tests select the noop backend
in an isolated subprocess, not the user's graphical seat.

```sh
cargo test --locked --workspace
cargo fmt --all --check
cargo check --locked --workspace
```

GPU clock management is left to the driver (default dynamic frequency/voltage
scaling); Lawn has no forced AMDGPU PEAK mode or clock-release worker. VRR,
frame pacing, damage tracking and the secure sleep barrier are independent of
that policy. Hardware animation/power measurements use this default-clock
baseline.

See the historical [port status](docs/port-status.md) and [source inventory](docs/source-inventory.tsv); the pointer acceleration entries are superseded by the [licensing migration](docs/licensing.md).

### Application launcher shortcut
In the native user session the application-launcher shortcut uses the same
Classic/FullScreen preference as Lawn Dock (Lawn Settings → Dock & Desktop).
The provider opens an ordinary Wayland window, not a privileged compositor
overlay. Outstanding activation is rechecked against the lock, seat, sleep
and session generation. An explicitly chosen provider is never replaced with
the old Launchpad. With no saved preference and no Classic activation service,
the compositor can still toggle an already-owned legacy Launchpad service.
