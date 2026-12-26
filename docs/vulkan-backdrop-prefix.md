# Actual root-prefix Vulkan backdrop pass (source tranche)

Layer on the native + ordered-effects recorder, exact compiled mask/glass
shader supplement (first eight modules), and wire selected-modifier linear
blit source receipt. This source tranche is not production native activation
or physical KMS qualification.

- Actual operation stream inserts a Prefix marker exactly after the previous
  draws and before material/foreground draws. End dynamic rendering with
  STORE, transition its already-owned attachment to TRANSFER_SRC, real
  vkCmdBlitImage into independent private sampled RGBA storage, transition
  that image to shader-read, transition parent back to attachment, run
  actual ordered GPU blur H/V and optional four-pass frost, then resume the
  original target with LOAD. Existing native FOREIGN acquire/release and
  sampled storage proofs span all operations; no feedback from active
  attachment, intermediate CPU pixels, EGL or new presentation authority.
- Local optimal targets require actual format feature support. Native
  modifiers require the wire importer's exact per-image
  supports_linear_blit_source receipt (TRANSFER_SRC usage, selected modifier
  transfer/blit/linear flags). Native XRGB capture samples alpha-one as the
  original RGB framebuffer; ARGB/local captures retain alpha. Scratch
  padding is cleared, plain source reduced allocation rounded to 64,
  sample valid rectangle converted to canonical top-left exactly once.
- Source backdrop_quality/support, snapped device geometry, fractional
  coverage, actual GaussianKernel scaled sigma, clamp and ordered frost
  prefilter/residual parameters. Source opaque_backdrop policy alone may
  use actual solid color; no fabricated backdrop. Actual Toolkit source
  custom shape rasterization provides the mask (not CPU backdrop).
- Exact source blur-mask/glass shader UBOs, sample rectangle/coverage,
  rounded clips, custom shape alpha, material bevel/depth/eta/profile,
  displacement/chroma/light/specular/ambient/saturation/rim/tint/opacity,
  multi-item clip/opacity/circular override, per-item glass parameters,
  bounded aura regions and joined aura, actual frosted item sampling.
- Fresh complete capture on every requested frame, no falsely reported
  kept/cache reuse. No idle invalidation or fabricated kept backdrop.
  Nested backdrop currently fails closed: original nested source captures
  ancestor framebuffer prefix stack, not just child attachment. Rotated
  output backdrop similarly fails closed pending actual upright ancestor
  transform. Those are concrete remaining parity obligations before
  general Vulkan native opt-in; ordinary EGL/GLES remains default.
- Managed/HDR still separate unsupported renderer stage. Original source
  skips backdrop in its actual managed color path; do not infer working
  HDR or screenshot/capture permission from these SDR shader modules.

Actual targeted source test fixtures (coordinated compile/runtime pending):
32x24 root-prefix plain blur (11x8 reduced in 64x64 allocated scratch),
default glass, two real item/frost/aura effects (16x12 frost result), custom
path coverage and nested unsupported fail-closed. Independent real GLES
prefix oracle includes exact source draw order and post-effect magenta
foreground, actual glBlitFramebuffer, original GaussianKernel, canonical
shaders; compare_effect asserts maximum observable channel delta <=1 and
writes synthetic raw evidence before asserting. No test tolerance waiver or
physical native claim.
