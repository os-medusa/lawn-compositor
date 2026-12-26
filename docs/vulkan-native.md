# Experimental native Vulkan backend

This is an opt-in renderer on the existing native Wayland compositor,
not a replacement window manager or a second KMS event owner. EGL/GLES
remains the normal backend, and a build without the optional Vulkan feature
is unchanged. Native Vulkan selects one real DRM device; offscreen Vulkan
remains a separate qualification entry point.

```sh
cargo build --locked --features vulkan --bin lawn-compositor
# Ordinary active-seat desktop only, select the actual primary DRM node.
target/debug/lawn-compositor --renderer=vulkan --drm-device /dev/dri/cardN
# Existing stable backend:
target/debug/lawn-compositor --renderer=gles
# Isolated rendered virtual output, not native KMS:
target/debug/lawn-compositor --no-drm --renderer=vulkan --socket lawn-vulkan-test
```

Use only an ordinary user desktop session; the experimental backend does
not support the privileged login entry. No device permission or seat
ownership is bypassed. A failed explicit request never silently becomes
a different renderer, virtual desktop, or successful ready notification.

## Native admission and ownership

- The actual libseat-loaned DRM file, Vulkan physical-device DRM identity,
  unique graphics-capable Vulkan 1.3 logical device and queue, dynamic
  rendering and synchronization2, and required external-memory/modifier,
  FOREIGN queue family and binary SYNC_FD capabilities must agree.
- Each actual connected output has its own modifier-aware allocation pool.
  The selected primary plane must support the actual packed color modifier,
  the necessary framebuffer/blending and transfer/blit features, and an
  actual `IN_FENCE_FD` property. Fresh privately owned target allocations
  must pass the kernel DMA-BUF reservation sync-file export/import
  preflight and actual framebuffer import. An explicit LINEAR retry is a
  real modifier restriction, never a synthetic implicit-modifier receipt.
- The initial and grouped replacement framebuffer is truly painted black by
  Vulkan and positively GPU-complete before existing KMS TEST_ONLY/commit.
  Native readiness requires a configured lit route with actual composited
  framebuffer ownership, not just VkInstance creation or connector discovery.
- FramePlan, retained scene, per-output callbacks, grouped configuration,
  matching page-flip ledger, KMS cursor and output identities are the
  existing shared path. Each primary slot keeps independent GPU and display
  claims; known GPU completion is not a page flip. Retired pools and actual
  input storage claims survive until their corresponding proved retirement.
- Client DMA-BUF advertisement is explicit modifier only for the actual
  sampled format/usage, and imports revalidate the exact descriptor.
  Native Vulkan does not advertise mixed direct/overlay scanout. It uses
  a single logical device shared across outputs; automatic discovery with
  secondary GPU devices requires deliberate device selection instead of
  silently losing those outputs.
- Ordinary completion is asynchronous; actual pending fences wake the
  existing event loop and the shared pool coordinator reaps every head.
  [Transactional local upload staging](vulkan-shm-staging.md) batches dirty
  SHM and owned texture copies into their actual root command, rather than
  waiting separately on every texture. A bounded CPU staging budget has
  an exceptional checked synchronous pressure fallback.
  A failed or unknown completion cannot authorize reuse. Secure rendering
  requires the exact issuing command's positive GPU proof before KMS
  handoff, and the existing matching presentation ledger remains required.
  Seat loss or terminal renderer failure ends this experimental session;
  terminal state immediately denies normal/secure input, focus and activation
  while the existing session tears down. There is no live switch to EGL
  across unknown foreign ownership. A rejected atomic retirement during
  current output reprobe is likewise terminal for Vulkan: retain unproved KMS
  storage, withdraw sibling issue/auth/capture authority and stop the session.
  Borrowed/configuring routes and a stale/lost seat are distinct retry or
  existing seat-withdrawal cases. EGL/GLES retains the source reprobe retry.

## Qualification boundary

The included software Vulkan tests use a real Vulkan driver and graphics
commands. The real SHM scene, private readback, source GLES comparison,
wire format handling and shared output host/ownership tests are distinct
from the deliberately mocked KMS event stream. The private software Mesa
device cannot supply native DRM identity, explicit image modifiers or
binary SYNC_FD export. Those admission gates are not bypassed to turn a
mocked KMS test into a physical-native success claim.

This first experimental native route is SDR only. Native HDR and multi-GPU
foreign scanout are not admitted. Fixed refresh follows the source output
timing. Experimental per-output VRR is an explicit opt-in through the
same native DRM frame owner for both renderers; see
[hardware qualification](hardware-qualification.md) for actual cadence,
flicker and return-to-fixed tests. Software evidence is not physical VRR
qualification. Any unsupported scene operation returns a
real render failure rather than silently showing a partial frame. Private
capture is gated by the existing authorization and topology epochs, rechecked
after the exact private GPU proof, and does not advertise a client DMA-BUF
destination. Same-submit native source capture ownership is implemented,
with hardware-free local graph and protocol proof; physical foreign source
capture remains unqualified. See the renderer-specific
effect and capture notes for the precise supported paths. Do not treat the
software test results as a physical GPU, monitor, VRR, power or resume
qualification. The actual target GPU's explicit modifier, import/export
and matching KMS presentation are the final hardware qualification.
