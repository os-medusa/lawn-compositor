# Experimental Vulkan renderer foundation

Opt-in build feature `vulkan`. Existing EGL/GLES remains the default, with
its established native renderer and KMS behavior unchanged. This is an
explicit offscreen qualification mode, not a complete native DRM compositor
backend. Base: `88fb23c4203a44a1c69e8eb64da31cc8e4befce3`.

## Design
- Use Smithay 0.7.1 `backend_vulkan` loader, instance and physical-device
  enumeration (already licensed MIT); its Vulkan allocator creates its own
  logical device, so this renderer uses one actual selected Ash 0.38 logical
  device, graphics queue and resource owners. Ash is MIT OR Apache-2.0.
- Require Vulkan 1.3 dynamic rendering and synchronization2. The local
  offscreen constructor may select software only for explicit qualification.
  Production native selection must match the authorized DRM primary/render fd
  and enable the exact DMA-BUF/modifier/FOREIGN queue and SYNC_FD extensions.
- Reuse existing `Renderer`, `TextureUploader` and `RenderState`. Source-derived
  checked SPIR-V implements real solid color, texture, rounded and excluded clips, with source premultiplied, copy and opaque-darkening blend
  modes. Local canonical R8G8B8A8 UNORM images and actual graphics pipeline
  execute on the GPU, not a CPU renderer.
- Layout transitions use Vulkan synchronization2. Frame resources, command
  buffers, descriptor pools, shader pipeline and owned images remain retained
  through real fence completion. Unproven/failed submissions quarantine them
  instead of freeing memory possibly still referenced by the GPU. An old
  completed handle must not withdraw a new target busy claim.
- Initial GPU uploads synchronously consumed private copied SHM data and
  actual checked transfer proof, never borrowing volatile client mmap bytes
  as a Rust slice. The later [transactional upload staging](vulkan-shm-staging.md)
  path takes owned CPU versions through the actual root GPU submission and
  asynchronous retirement, with a bounded exceptional pressure fallback.
  No per-frame idle polling or fake GPU completion.
- Full repaint only, no managed/HDR color, imported DMA-BUF sampling,
  multi-pass effects, mipmaps, nested capture/animation passes or native KMS
  target until their actual owners land. Unsupported drawing invalidates the
  frame instead of pretending success. Local graphics frame completion is
  not a DRM commit or physical presentation.
- Production authentication must not use arbitrary user ICD/layer injection;
  secure loading/trusted driver selection is a separate required native gate.

## Source-derived shader ABI
`src/render/vulkan_shaders.rs`: std140 fragment UBO 608 bytes at set0
binding0, combined sampled image set0 binding1, vec2 Vulkan NDC position
location0 and top-left texture uv location1; actual offline generated
SPIR-V arrays and reproducible compiler script. Vulkan positive-height viewport
maps top-left to (-1,-1), no duplicated y flip. Source rounded/excluded clip
math and 16-entry limit retained; more than 16 clips fail closed.

## Explicit offscreen compositor entry

Build with `cargo build --locked --features vulkan`. Run only in a private
virtual development session:

```sh
lawn-compositor --no-drm --renderer=vulkan --no-xwayland --socket lawn-vulkan-test
```

The actual existing scene and copied SHM textures are rendered into Vulkan
images. Initial render completion is required before the listener and ready
notification; subsequent virtual frame callbacks require a completed native
Vulkan fence. No physical output, native modeset, DMA-BUF advertisement or
private screenshot export is implied. This mode uses full repaint and a
bounded synchronous completion wait *only for the offscreen session*; do
not use its timings as GPU/power estimates for the native backend. A failed
or unsupported scene operation stops the virtual session rather than exposing
partial pixels or issuing synthetic success. In the initial offscreen-only tranche, native `--renderer=vulkan` was explicitly rejected.
See [native Vulkan](vulkan-native.md) for the later native route. Secure login and
a build without `vulkan` still fail explicitly before ownership;
`--renderer=gles` remains the default and native GLES behavior is unchanged.

## Tests (no host/KMS)
`cargo test --locked --features vulkan --test vulkan_renderer -- --test-threads=1`
requires a real Vulkan 1.3 ICD (isolated software Mesa approved). Optional
`LAWN_VULKAN_GLES_ORACLE` absolute raw RGBA8 path compares the actual 32x24
Vulkan pixel vector to the independently rendered, source-derived actual
GLES reference (<=1 channel unit). Optional absolute
`LAWN_VULKAN_EVIDENCE_DIR` writes only synthetic test pixels.

First qualification (private Linux SDK, actual Mesa lavapipe 25.0.7,
Vulkan API 1.4.305, Khronos validation and synchronization validation):

- Locked feature build succeeded with only `ash` 0.38.0+1.3.281 and
  `scopeguard` 1.2.0 added (no unrelated dependency version changes).
- 16 Vulkan/interop tests passed, including actual source rendering and
  texture version/ownership, a real applied SHM scene, a real Wayland
  layer-shell client frame callback after Vulkan completion, and native
  capability rejection on the software device. No validation errors.
- Actual independent source GLES and Vulkan 32×24 RGBA readbacks are
  bit-identical across all 3,072 channels, SHA-256
  `44b690dc90aa3a9e4ed43b1043a0f9646afb54a81d74d997f263dc47f10d223f`.
- 134 existing/related tests passed, including 121 mock/native DRM and
  software EGL regressions, native screenshot privacy/topology, options,
  headless behavior, and failed-render callback refusal. These are not
  physical DRM device tests.
- Actual feature binary refused native Vulkan, secure login and missing ICD
  before writing a ready byte or opening a listener. Local named UNIX
  socket creation is restricted; the separate hosted
  `Vulkan offscreen qualification` workflow must exercise the positive
  named entrypoint and an independent ordinary layer-shell SHM client.

The software device lacks DRM physical-device identity, explicit image
modifiers and SYNC_FD export. The later [experimental native Vulkan route](vulkan-native.md)
uses actual external-memory and KMS admission gates, not this software
device. The initial offscreen proof above is retained and does not establish
physical native scanout, HDR, or full desktop effects.

Primary specification and actual upstream source:
- https://docs.vulkan.org/guide/latest/extensions/external.html
- https://docs.vulkan.org/refpages/latest/refpages/source/VK_EXT_physical_device_drm.html
- https://docs.vulkan.org/refpages/latest/refpages/source/VK_EXT_image_drm_format_modifier.html
- https://docs.vulkan.org/spec/latest/chapters/synchronization.html
- https://docs.rs/smithay/0.7.1/smithay/backend/vulkan/
