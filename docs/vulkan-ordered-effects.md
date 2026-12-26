# Ordered actual Vulkan nested effects (next source tranche)

Requires the native recorder source tranche and exact source-derived compiled
crossfade/blur shader supplement. This stage does not select a native backend
or authorize screenshot/capture/secure paths. EGL/GLES default unchanged.

- Existing Renderer::render_to_texture records a child local attachment and
  returns its exact image version and source fractional content rectangle.
  Preserve source ceil(scale*size)+fractional pixel allocation and logical
  coverage offset. For compatible partial repaint, allocate a new version,
  copy the old exact shader-readable image, load, clear/repaint only the
  physical scissor, and transition result to shader-readable. Earlier draws
  still pin their old version. No pixel-producing shader reads the attachment
  currently being written.
- Ordered child pass graph executes before independent enclosing draws in
  one true Vulkan command buffer. Each child may read only already accepted
  local image versions or preceding graph producers. Source foreign sample
  lease is shared across the whole native recording, with one exact FOREIGN
  acquisition/release around all child/root passes and the existing actual
  queue+KMS storage proofs. Materialize local version layouts only after an
  accepted submission; a canceled/failed graph's new image is not reusable.
  Parent render state, presentation submission, rounded clips and explicit
  authentication paint proof are restored on child retirement. A private
  child credential draw cannot certify the visible parent.
- render_to_image runs a genuinely separate private GPU graph and waits for
  actual copy/readback completion at the synchronous bitmap API boundary.
  Parent pending versions are not available to this independent graph;
  native route readback still requires the separate authorized capture owner.
- Crossfade uses the actual source two-input premultiplied shader and std140
  clip/layer ABI, texture content bounds, union geometry and per-layer
  orientation, with exact admitted sample claims for native packed images.
- Default shadow uses original GaussianKernel (including bilinear paired
  taps), ceil-halving levels, sigma<=8, source 3*sigma reach, separable actual
  horizontal+vertical GPU passes, source ordered lobe blend and caster alpha
  subtraction. Preserve odd downsample Y extent and top-left lobe placement
  after conversion from the source GLES bottom-origin framebuffer convention.
  No software shadow synthesis and no placeholder blur.

Limits: nested graph budget (16 nesting depth, 256 passes, 512 MiB image
allocation, 16384 draws) fails the frame without partial publication. Later
qualified source paths include [ordered enclosing backdrop](vulkan-backdrop-source-stack.md),
SDR output tint, [same-submit private native capture](vulkan-foreign-capture.md)
and [texture mesh/Genie](vulkan-grid.md) with its own aggregate vertex bound.
[Mipmap filtering](vulkan-mipmap.md) and [owned native animation readback](vulkan-animation-snapshot.md)
are qualified separately; managed/HDR resolve remains separate work. No
physical Vulkan/KMS proof follows from local
optimal-tiling tests.

Actual software-qualified tests: ordered same-frame old/new nested
texture version and partial repaint; retained previous proof across frames;
fractional allocation and independent top-down readback/parent state;
canceled nested images cannot publish; source crossfade 32x24 and odd shadow
13x9 actual pixels. Set LAWN_VULKAN_GLES_EFFECTS_ORACLE_DIR to the independent
source GLES fixture raw output directory to assert max per-channel difference
<=1 LSB, with analytic pixel assertions always enabled. Optional
LAWN_VULKAN_EVIDENCE_DIR saves synthetic test raw pixels only.
