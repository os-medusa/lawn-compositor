# Source-faithful port status

Original: os-medusa/cutefish-compositor, commit
`39267e80e1e7ae66e6cb761ec08a47013aee17a8`.

## Development rules

- Port the original classes, algorithms, protocol XML and tests; no new
  window-management policy or replacement desktop architecture.
- Keep shell components inside the compositor process. Reuse Lawn Toolkit
  and Lawn Framework rather than duplicating their geometry, services or UI.
  Use existing Rust bindings for Linux/Wayland/DRM where they preserve the
  original behavior. Keep existing GLSL effects.
- Preserve original licenses, attribution, protocol names, D-Bus IDs and
  executable identifiers. Do not publish private Lawn code in a public GPUI fork.
- Status is per original source file. Partial means the listed behavior
  passes a regression on a fixture but native integrations or other methods
  are not yet implemented. A test fixture is not a working compositor.
- Keep test runs isolated from a real user session. Native GBM/DRM tests
  require a real accessible render device and may not be counted as passed
  merely because the software test environment lacks one.
- Keep each tested slice in a separate commit.

## Stage 1 — embedded frame contract

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/shell/window_renderer.h/.cpp | src/shell/window_renderer.rs | Original queue, duplicate repaint requests, cancellation from pending/current/last pass, dynamic addition during rendering, one batch and output frame timestamp, viewport filtering. Rust uses stable identities with explicit owner cancellation instead of raw pointers. Registration/deregistration with the actual Compositor and native PanelBatch still pending. |
| src/compositor/compositor.h (ContentProducer) | src/compositor/content_producer.rs | Producer trait mapped; original compositor class, Surface and updateTextures are not implemented. |
| src/shell/shell_window.cpp (PanelBuffer, produceFrame, commit) | src/shell/shell_window_frame.rs | Original buffer replacement/reuse, frameStarting, producing guard, device damage on same-size attach, logical viewport and commit ordering, observer/callback, skip hidden/empty/null. Original show/hide/popup/WM/input and actual PanelTexture/Surface still pending. |
| tests/shell_test.cpp (frame tests) | tests/window_renderer.rs | Scheduling portions of the three original tests and cancellation/requeue regression fixtures. Texture values in these fixtures are not GPU output. |
| tests/shell_gpu_pixel_test.cpp | tests/shell_window_frame.rs | Only render-side buffer/resize/commit portions transferred; native pixels, real GPU damage tracking, shell and popup input not yet verified. |

Local validation: 10 tests passed (`cargo test --locked`). The core module
does not need a fake copy of Lawn Toolkit: host types provide the original
viewport intersection and texture and size operations. The full crate
dependency will use real toolkit source once its private checkout is available
to the build. Pin the upstream Toolkit/Framework revisions before introducing
their dependency; do not vendor their source here.

The independent GPUI fork draft PR
[fakelog/gpui#1](https://github.com/fakelog/gpui/pull/1) at
`168977082fab61ef1b6ff35a217612490bbe3b8d` proves 59 tests, including
same-WGPU-queue widget compositing and EGLImage transfer to a GLES context.
It is not a merged upstream GPUI feature and does not prove a production
embedded PlatformWindow, live damage, hardware GBM or Vulkan DMA-BUF.

## Next work

1. Port the original compositor core and scene/surface commit and damage model.
   Reuse real Lawn Toolkit geometry and Region. Bind ContentProducer to actual
   compositor updateTextures and surface buffer lifetime.
2. Port PanelTexture's host/texture and damage behavior using real GPUI and
   EGL/GLES tests. Preserve one batch per output frame, resizing within
   frameStarting, toolkit frame callbacks and exact capture tests.
3. Port low-level core/display/input/renderer/Wayland/window-manager modules
   in dependency order. Continue through the original shell components,
   session/auth, backend and native integration tests. Use source inventory,
   not a percentage estimate, to track every source.
4. Keep native WGPU-to-EGLImage path and Vulkan DMA-BUF path separate; a
   real DRM render node and valid external-memory/modifier/fence support are
   needed before claiming native Vulkan buffer sharing.

Source inventory includes all original `src/`, `tests/` and `protocols/`
files. The actual original build scripts and assets remain in the source
repository at the pinned commit; port them when their modules are integrated.
