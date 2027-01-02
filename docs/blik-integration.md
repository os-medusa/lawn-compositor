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
- The trusted sampled-input qualification now reuses the existing
  `DmaBufBuffer`, `PreparedSample`, `SampledBufferLease`, and
  `ForeignStorageClaims` instead of adding a Wayland release path. Duplicate
  attachments of one imported backing share one sampled ownership
  transaction while retaining independent client claims. Entirely clipped
  samples and cancelled recordings roll back before submission. A competing
  graphics acquisition of known aliased storage rejects; unknown submitted
  completion withdraws the current foreign owner and quarantines leases.
  Alpha interpretation shares the renderer's packed-format mapping; XRGB
  and XBGR use the adapter's separate sampled alpha-ONE view. The
  `BlikRecordedFrame` moves the display list and its actual sample owners
  together; the existing output receipt retains the host reader claims
  until the exact GPU fence and sample receipts retire. There is no
  synthetic buffer-release event.
- Native allocation/ownership boundary: `BlikNativePoolCoordinator`
  consumes the existing authorized native DRM loan and uses GBM only for
  allocations on that same file, without EGL. It chooses a homogeneous
  explicit modifier from the exact primary-plane intersection, requires
  IN_FENCE_FD and the selected CRTC, checks actual BO metadata and uses
  the existing `DrmFramebufferImporter::for_buffer`. The existing
  `scanout_slot_ledger` and strong native pool registry are shared with
  legacy Vulkan; no second DRM event/commit implementation. The actual
  Blik issuing receipt and independent `SubmittedFrame` storage guard
  own separate GPU/display claims. All-head reaping and retired-pool
  retention prevent another output from reusing unretired storage.
  A frame must match the exact device/extent and a current reservation;
  unknown issue/export/completion withdraws the owner. The resulting
  `FrameFinish` is an ordinary candidate only, not a commit or secure
  presentation grant. The pool is still not selected by native startup.
- The slice does not grant any presentation/secure authority. Missing
  effects, invalid source/geometry or unsupported states latch failure
  for the whole recording; a later clear cannot conceal that failure.

## Limitations / activation gates

1. The trusted non-Vulkan producer path now has a real per-frame
   sampled acquire/release on the same Blik device/queue. General Wayland
   admission is still gated on actually establishing producer provenance,
   format/layout and aliases (including positive per-file GEM proof where
   appropriate). Do not interpret successful trusted render-node fixtures
   as arbitrary Vulkan/EGL client interoperability. Current scene
   qualification requires positively signaled producer and reservation
   dependencies, and does not yet install native readiness retry scheduling.
   A second concurrent FOREIGN acquisition of the same backing is not
   admitted.
2. Port the real effect and geometry semantics, including exact fractional
   sampling, output transforms, continuous corners, masks, nested passes,
   backdrop, shadows, animation and private capture. Move uploads into
   bounded asynchronous frame preparation (current full immutable SHM
   creation can wait and does not implement partial updates).
3. The native Blik-backed primary pool now uses the shared slot ledger,
   frame storage guard and same-file GBM framebuffer importer. Connect it
   to the existing `NativeFrameRenderer` / `CompositedTarget` / native
   display-owner routes with exact native output/session/frame identities.
   Prove actual atomic admission, readiness scheduling, topology/seat loss,
   device-loss, and existing secure/lock/capture constraints. No duplicate
   compositor, renderer fallback, or second independent KMS owner.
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

### Trusted sampled scene observation (2027-01-02)

The adapter now resolves to `5c49d0af9f04e731a782f73180deb353292e3980`,
including core `5e167c40cf27c0faf19caa7bf7f2b9b01838aea5`. Its standalone
real GBM qualification sampled ARGB/XRGB/ABGR/XBGR in one target command:
12 frames, 147,456 checked pixels, 60 actual release descriptors;
the X channels were zero and opaque sampling retained full opacity;
A-format samples used real premultiplied translucency. Source CPU access
had ended before the imported sync-file; pending external GPU producers
remain unqualified.

The compositor's render-node test
`render::blik_output::tests::actual_trusted_lawn_imported_scene_and_independent_reader_retirement`
uses an actual trusted XRGB BO (X=0), the existing Lawn applied
surface buffer and two attachments, the shared scene and one sampled
binding. Its pre-submit cancellation and competing claim exercise the
same host path. After both attachments detach, the buffer remains held
until exact GPU retirement, not just observation of the target sync file.
It compares all 12,288 output pixels, then separately exercises the shared
reader ledger's out-of-order logical retirement. These are not two
simultaneous FOREIGN acquisitions or active Wayland server/KMS tests.

No new renderer selection is enabled. Native KMS output ownership and
retirement, full scene/effect and input producer qualification remain
activation gates.


### Primary pool observation (render-only qualification)

`backend::drm::blik_native_pool::tests::real_pool_render_and_simulated_existing_kms_retirement`
allocates four real GBM BOs with SCANOUT+RENDERING flags on the accessible
Radeon render node, imports them through the actual Blik implementation,
renders three GPU frames over two pool objects, waits actual release files
and compares 36,864 output pixel positions. Only FB registration IDs
and KMS accepted/replacing/dark events are simulated; they feed the
existing SubmittedFrame/OutputFrames ownership ledger. The test proves
GPU retirement alone cannot recycle a displayed buffer; dropping the
candidate before GPU retirement cannot recycle it either. A stale
recording cannot issue after pool retirement and an incorrect target
extent rejects before entering the issuing ledger.

The real native constructor is compiled and uses the existing
DrmFramebufferImporter and the libseat loan. No actual framebuffer
registration or atomic KMS operation on the running user's primary device
is performed by this qualification. Hardware scanout, existing native
host startup and secure activation remain separate.

### Typed ordinary native host boundary

`BlikSceneRecorder` implements the existing `NativeFrameRenderer` and
`BlikNativeCompositedTarget` implements the existing
`CompositedTarget<BlikSceneRecorder>`. The ordinary native attempt may
refine the local scheduler token to the actual global OutputFrameBinding
token *before* painting; a later change of token, geometry or color fails
the recording. Ordinary attribution uses the shared RenderState viewport
helper; the existing SceneOutputDrawHost and SubmittedFrame remain the
only native acceptance/presentation owners. The adapter returns actual
completion/readiness, releases cancelled recording slots, and reports
actual pending acquire dependencies for a native retry rather than
guessing GPU completion. A missing effect or failed native issue is
terminal for this proposed route.

Secure candidate finish explicitly rejects/cancels before GPU submission.
It is not a substitute lock cover, credential UI or secure-fence proof.
The real GBM render-node test exercises the typed ordinary native
entrypoint and this rejection while keeping all KMS events simulated.
This does not mean the full SceneOutputDrawHost session/startup, native
physical presentation, or arbitrary client protocol has been qualified.

### Quarter-turn geometry and whole-image sampling

Blik core `31794cb473c494699a76663b8909028afa4abd82` adds a
role-neutral device-space rectangular clip to affine image brushes.
The Linux adapter integrates it at `557e7944b40158fb743dd5717a6c2ccd436f1873`.
Lawn maps logical scene coordinates into target-local physical pixels
using the same four quarter-turn conventions as the existing renderer.
Output scale may be fractional when the viewport exactly matches the
physical extent and all painted and clip edges are integral physical
pixels. The texture path now maps continuous source texels through an
affine brush, rather than an integer sprite tile clamped to the crop.
Orthogonal flips, quarter-turn mappings and fractional texel crops
retain full-image linear filtering and the same imported sample owners.

The real offscreen Vulkan differential test compares 48 frames at
scales 1 and 1.5, all four output rotations, negative/nonzero viewport
origin and six full/cropped/rotated/mirrored texture mappings against
the existing Vulkan renderer. All 20,736 pixels matched byte-for-byte
on RADV. All six Blik compositor tests and 35 existing Vulkan renderer
tests also passed, including the real GBM sampled scene and pool.
The generic brush tests and Linux adapter tests passed (5 and 13).
This is not general fractional physical-edge fidelity: sample-center
ties, rounded/excluded clips, arbitrary geometry, letterboxed native
content and non-exact viewport extents remain unqualified.

### Fractional hard-edged raster and mapped texture alignment

Blik core `aa374ca590918de7490b9a8fd138eedf9e84715e` exposes the
physical rasterizer's subpixel precision, without exporting a queue
or imposing a compositor policy. Linux adapter `3723daaf264ba09dbb51011797225ba2e73dd40a`
includes it. Lawn selects the covered integer pixel cells for
axis-aligned hard primitives from the existing f32 NDC and raster-grid
convention, including the source's bottom-inclusive horizontal tie.
An expanded/clipped image brush retains the original affine UV plane
and whole-image Pad filtering. Mapped target alignment is shared with
the existing Vulkan renderer via RenderState.

On Radeon, 224 independent solid-edge frames (96,768 pixels) matched
byte-for-byte at both scales and all rotations, including near-half
subpixel ties, tiny and fractional extents. A further 288 textured
frames (124,416 pixels) used cropped/reflected/rotated mappings, exact
and fractional targets, and partial offscreen coverage; maximum tested
channel difference was one 8-bit quantization step. Existing sample
and output lifetime tests still pass. This does not qualify general
rotated/sheared geometry, rounded clip AA, native extent rounding or
the scene's nested effect passes.

### Analytic nested shape masks

Blik `20757481d5fd15c11f2eec751fb3d56de0980afc` exposes a generic
analytic mask policy independent of the compositor: ellipse or cubic
superellipse, inside/outside/outline coverage. The previous elliptical
per-corner distance mode remains the default for existing clients. The
clip graph retains the policy through painter-range rebase and child
append without creating intermediate textures or changing the existing
48-byte record stride. Linux adapter `f59c04e9042a4862649ab480510fc88cee8e4f33`
contains the updated core. 165 core library tests (including real GPU
tests), three real rounded-mask tests and 13 adapter tests pass.

Lawn converts its existing RoundedShape stack to physical coordinates
and coalesces adjacent draws sharing the same stack into painter runs.
The renderer supports nested included/excluded analytic masks, including
fractional bounds and unequal X/Y radius scales. The eight real offscreen
comparisons (3,456 pixel positions) matched the legacy renderer exactly
for the current cubic-corner policy, scales 1 and 1.5 and all output
rotations. Eight Blik compositor and 35 existing Vulkan renderer tests
passed. The generic outline policy is available, but the existing Lawn
rounded-outline draw remains unqualified until its fringe geometry
and compositing are independently compared. Nested private effects,
arbitrary transformed/mesh surfaces and secure frame admission remain
activation gates; no session or physical KMS state was changed.

### Analytic window outlines

The existing disjoint fringe-strip geometry now comes from a shared
renderer-neutral shape helper. The Blik scene recorder attaches an
analytic outline mask to the same ordered draw-run machinery as nested
inside/outside clips; no mask texture, extra render pass or separate
pipeline is necessary. 72 offscreen comparisons across three radii,
three widths, all output rotations and both scales, with a nested
excluded mask and translucent color, matched all 31,104 pixels exactly
on Radeon. Nine Blik tests and 35 legacy Vulkan tests passed.

### Textured triangle meshes and deformation

Core Blik `a434f2a9603e20c020e09627ba179770b2cd62bd` provides
painter-ordered textured triangles using a lazy mesh pipeline sharing
the existing sprite descriptor and fragment/clip code. Bounded vertex
uploads are retained by the owning pipeline slot and reused only after
its exact fence. The mesh has no dependency on a compositor or Wayland.
The existing Linux adapter includes this core at
`abecae56d3dadbccdd2461f6d944b5c9c838ebee`. All 165 GPU/CPU library
tests, three dedicated mesh tests and 13 adapter tests passed. The real
external sample test now reads two externally produced images in the
same graph using both mesh and sprite draws with exact wait/release ownership.

Lawn factors the source raster geometry and shared-vertex tie handling
out of the legacy renderer into a common, device-independent helper.
Arbitrary affine transforms, non-axis UV mappings and valid deformed
grid draws now use real mesh draws and the existing sampled-buffer
owners. The texture brush remains the optimized axis-aligned path.
The 24 differential frames exercised skew, rotation, reflection,
non-affine grids, arbitrary UVs, opacity and analytic clips on all output
rotations at both scales; all 10,368 pixel positions matched exactly.
Ten Blik tests and 35 legacy Vulkan tests passed. This does not yet
qualify private render-to-texture, crossfade, backdrop, capture or native
session activation.

### Retained nested texture passes and partial repaint

Core Blik `26f6ba6353b36087a0cd99b22ddec7d232fcc999` introduces an
explicit retained write-once layer: the exact successful graphics fence
publishes only opted-in layer images, not private backdrop intermediates,
and an external consumer's release observation is insufficient.
`b077508aa8a1fceeda8bc3263b78abe11268549b` stages these allocations
directly from TextureFactory without creating an auxiliary renderer.
Linux adapter `0904a650e1a4ab79f0cce991f1bc958cb3c8d115` contains both.
165 library tests, the dedicated real retained-layer test and 13 adapter
tests passed, including combined external-sample/target retirement.

The Lawn child painter shares logical rendering-state snapshot and exact
fractional texture allocation geometry with the legacy implementation.
It retains one renderer identity, restores parent state and painter list
on scope exit/unwind, and submits nested children through a single frame
graph. A partial repaint copies the four non-overlapping unchanged
rectangles via exact nearest image sampling into a cleared new backing;
only the repair scissor receives new paint. This is copy-on-write, never
an in-place mutation of an in-flight image. Cache reuse requires its exact
renderer owner and ready GPU texture or the precise current graph's
producer. Sample leases are deduplicated for actual root and child draws;
overwritten unused claims roll back.

The 16 offscreen differential frames exercised nested children, full and
partial repair, all rotations, scales 1/1.5 and fractional backing content;
all 6,912 pixels matched the previous Vulkan renderer exactly. Tests
also rejected a canceled producer and a different live recorder even
on the same Vulkan device. Eleven Blik tests and 35 legacy Vulkan tests
passed. Real GBM root graph with nested children remains a separate
qualification from the offscreen differential and existing real native
single-list and core external graph tests. Secure output, readback,
backdrop/blur and activation remain gated.

The native render-node follow-up used the actual trusted XRGB source
attached to two Lawn surfaces in a retained nested scene. The root was
cleared after child recording, then sampled only the child. Both source
reader claims survived detachment and consumer-fence observation until
the issuing graph fence. A second actual GBM submission reused the
retained image through another nested graph without an external sample;
24,576 checked pixel positions matched exactly across both frames.
No real KMS or display-state change was performed.

### Physical shadow caster and Gaussian lobes

Blik core `dec2a088ac6be531b49aa864a8432589cbceb8ce` and Linux
adapter `faf8e57b1ba6d9ebddc7db712a313157fe31e281` stage Gaussian
materials and private graph layers directly on the texture factory.
No extra renderer or auxiliary command slot is created. Lawn shares
the source lobe reduction plan with legacy Vulkan, renders the actual
caster in an isolated physical-pixel paint scope, preserves the exact
odd-extent downsample mapping, and uses the existing separable Gaussian
material and destination-out composition. Identity lobes skip redundant
blur copies. Only the final shadow is retained; temporary caster and
Gaussian images stay private to the frame graph.

Eight real offscreen frames covered odd dimensions, small and
downsampled Gaussian radii, an identity lobe, parent/child clip
isolation, both scales and every output rotation: 3,456 compared
pixels, maximum channel delta one 8-bit step. The tested graph uses
seven intermediate passes (one caster, one reduction, four Gaussian
axes and one final mask). Twelve Blik tests and 35 prior Vulkan tests
passed. Backdrop and native session activation remain separate.
