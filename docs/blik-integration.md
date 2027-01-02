# Blik integration: output and existing scene boundary

Blik remains a separate, toolkit-independent graphics runtime. Lawn owns the
scene, Wayland surfaces, session authority, DRM/KMS framebuffer allocation,
atomic commits and page-flip/consumer retirement. The optional Linux adapter
is the only Blik-specific DMA-BUF/SYNC_FD boundary. No Vulkan code was moved
into Lawn's GLES path. The existing Vulkan renderer remains the runtime
selected by `--renderer=vulkan`; the `blik` feature currently builds the
qualified integration slice without changing startup or package selection.

## Implemented

- Dependency on the separate Blik Linux adapter branch, with a resolved
  revision in Cargo.lock. Core and adapter resolve to the same Git tree;
  this avoids two independent core device/resource identities.
- `BlikOutputRenderer` consumes the caller's existing DRM FD for exact
  physical-device selection. It owns one dimension-free renderer and no
  ordinary root images, never opens a DRM node or takes KMS master.
- Format/modifier intersection uses Lawn's existing packed FourCC mapping
  (ARGB/XRGB → BGRA8, ABGR/XBGR → RGBA8) plus explicit plane modifier
  lists and Blik's queried per-usage capabilities. No implicit modifier,
  multi-plane guess, or unrelated GPU fallback; capability intersection
  alone is not proof of atomic scanout.
- Import takes a trusted, compositor-owned non-Vulkan backing descriptor.
  Combined native producer/consumer and DMA-BUF reservation dependencies
  authorize an exclusive full output write. The actual Blik queue
  submission exports exactly one SYNC_FD. GPU retirement and the external
  consumer's later retirement are separate; they cannot be interchanged.
- `BlikSceneRecorder` implements the existing `Renderer` and
  `TextureUploader` contracts for an unrotated, integral-scale SDR slice:
  integer-edge solid rectangles, rectangular clipping, ordered texture
  draws, basic integer source rectangles, immutable premultiplied SHM
  copies using the existing volatile guarded byte conversion. No second
  scene graph and no duplicate Vulkan shader, command or allocation
  implementation in these modules.
- The slice does not grant any presentation/secure authority. Missing
  effects, invalid source/geometry or unsupported states latch failure
  for the whole recording; a later clear cannot conceal that failure.

## Limitations / activation gates

1. Shared client-buffer imports need a real per-frame acquired-sample
   lifetime and release fences on the **same** Blik device/queue. The
   core's already-acquired texture wrapper is not a DMA-BUF acquisition
   protocol. Normal Wayland buffers must not be passed directly to the
   trusted-output importer.
2. Port the real effect and geometry semantics, including exact fractional
   sampling, output transforms, continuous corners, masks, nested passes,
   backdrop, shadows, animation and private capture. Move uploads into
   bounded asynchronous frame preparation (current full immutable SHM
   creation can wait and does not implement partial updates).
3. Reuse the existing native output frame ledger and KMS framebuffer
   importer with a Blik-backed allocation pool. Require exact FB/BO
   ownership, real atomic admission, separate GPU and display retirement,
   native readiness scheduling, topology/seat/device-loss handling and the
   existing secure/lock/capture constraints. Do not add a duplicate
   compositor or a second independent KMS owner.
4. Validate native installed desktop on the actual hardware, including
   concurrent clients, common modifiers and multiple outputs, and compare
   frame timing/allocation pressure with GLES. No fabricated fallback or
   intermediate partial runtime selection.

## Reproduction

```sh
cargo check --locked --workspace --all-targets --features blik
cargo test --locked --lib --features blik render::blik_output::tests
BLIK_TEST_RENDER_NODE=/dev/dri/renderD128 \
  cargo test --locked --lib --features blik \
  render::blik_output::tests::actual_packed_output_handoff_and_reuse \
  -- --ignored --exact --nocapture --test-threads=1
```

The hardware test uses a real GBM render node, imports the actual packed
single-plane linear BO, paints and samples a real immutable GPU texture,
exports real SYNC_FD completion, verifies every pixel using the native BO
mapping after the fence, and independently unmaps before reuse. It also
renders the existing Lawn scene with an applied SHM surface through the
same output boundary. The supplied format table is a render-only fixture;
the test does not take DRM master or change the running user's display,
and it proves neither KMS presentation nor live client DMA-BUF sampling.

On the tested Arch machine ICU 78.3's `icu-i18n.pc` lists ICU UC as private;
the existing Toolkit native-locale crate calls UC symbols directly but only
probes `icu-i18n`. The resulting baseline linker error is not a Blik error.
For this machine the test binary can be linked without changing project
or system configuration by adding the actual installed direct dependency:
`CARGO_PROFILE_TEST_DEBUG=0 cargo rustc --locked --profile test --lib --features blik -- -C link-arg=-licuuc`.
Then run the resulting lib test executable with the same test filter
and `BLIK_TEST_RENDER_NODE` environment.

### Radeon 890M observation (2027-01-02)

Adapter `b05e4d8b4dbd75641c97f5c57ebbc7f0b883eb80`, RADV STRIX1,
Mesa 26.3.3-arch3.1, Vulkan 1.4.363, real render node 226:128.
The native test passed all four ARGB/XRGB/ABGR/XBGR BO formats: 12 successive
display lists and one applied Lawn SHM scene per format (52 frames,
638,976 checked pixel positions; at least 48 actual release sync-file FDs).
Alpha is checked for A formats; the X byte is undefined by XRGB/XBGR and
not used as an alpha claim. Earlier ARGB standalone adapter test also
passed 12 frames with 12 real release sync files. No KMS master, page flip,
or Vulkan validation-layer claim.
