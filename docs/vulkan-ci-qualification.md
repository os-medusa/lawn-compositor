# Vulkan qualification: software and native ownership seams

`Vulkan offscreen qualification` remains an actual isolated **software Vulkan** gate. It does not qualify a physical Vulkan/KMS session, power savings, a second GPU, HDR, or every compositor effect. The existing default GLES and packaged virtual DRM lanes remain independent. The VM uses the default renderer, not Venus.

The gate uses Debian Trixie Mesa llvmpipe, an explicit CPU ICD, a validation-layer logging canary, pinned Rust and locked Toolkit source, and a newly built feature-enabled compositor. All positive test logs reject unexpected Khronos validation errors; the intentionally invalid VkBuffer canary is kept separate. An exact binary manifest records the SHA-256 of each selected Cargo artifact. No physical device or ambient display/session bus is used.

* `ci/generate-vulkan-gles-effects.sh` compiles the original compositor GLSL through actual Mesa GLES, including the exact backend-free source `GaussianKernel`. Reference raw top-left RGBA8 vectors are regenerated in the job, never copied from a stored golden image. The standalone C fixtures cover nested fractional allocation/private readback, crossfade copy/source-over, odd shadow Gaussian passes, plain blur, glass and aura/frost prefix effects, real nested ancestor and rotated root backdrop source captures, horizontal raster tie and texture affine mapping, native SDR tint with and without rounded clipping. `ci/generate-vulkan-gles-grid.sh` additionally uses the exact locked build Toolkit artifact and original Genie geometry to generate actual source mesh/deformed/rotated/Genie frames. They save intermediate source textures as extra diagnostic evidence.
* `ci/verify-vulkan-effect-frames.py` compares all 29 mandatory source-effect/Vulkan pairs at exact dimensions with **max absolute difference <= 1 in each individual RGBA8 channel**. There is no resize, mask, tolerance by area, or criterion based only on average error. Missing or malformed raw buffers fail. The independent canonical SDR check remains mandatory.
* The typed native scene test really paints local Vulkan Scene/SHM pixels and feeds the resulting frame into existing recording/mock KMS admission, present and timeout-retirement owners. The test does not create a physical scanout DMA_BUF, native external semaphore, AddFB2 receipt or a real KMS commit. Native pool, alias, fd readiness, topology and explicit feedback tests qualify ownership/control invariants only.
* Actual Vulkan same-submit private capture tests include the accepted shared
  VkFence proof, private buffer retention across revoke, aborted/unbound
  capture rejection and exact aggregate ownership rollback. Separate post-proof
  authority/epoch tests and eight isolated real capture protocol tests must
  pass. These do not admit an external DMA-BUF destination or prove a physical
  foreign source.
* Source mipmap generators use actual GLES odd-size chain generation,
  ordered LOD/version snapshots, private rounded/square animation snapshots
  and fractional content mapping. Actual Vulkan renderer output and all five
  actual GPU mip levels are mandatory; the unit readback runs before the
  independent strict comparator. The separate 22 WindowAnimation and 17
  Overview tests exercise the real node behavior, complete local GPU frames
  and matching presentation receipt models, not texture primitives alone.
* Five actual [local staged-upload tests](vulkan-shm-staging.md) cover
  applied guarded SHM even after cancellation and late unissued command
  retirement, exact same-device cross-output image versions, nested/private
  deduplication and actual transfer storage retention, and shared CPU
  staging pressure. The frame-active full-copy comparison requires exact
  equal final pixels and the real 25-versus-one submission/wait cadence;
  wall times are recorded but are not a portable speed or energy gate.
* The actual named compositor socket test remains mandatory: a separate unprivileged layer-shell client creates and commits SHM storage, receives configure and matching frame callback, and the process retires. Missing DRM node, login and missing ICD requests must fail before publishing the socket or readiness. This is fail-closed admission, not positive native Vulkan proof.

The retained CI evidence contains actual source oracle raw bytes, actual renderer raw bytes, pixel comparison JSON with exact mismatches, executable hashes, separate logs for each test group, the validation canary and real wire trace. Failure evidence is preserved, and a zero-test or skipped-required-test result is never a passing qualification.

A physical native qualification requires an explicitly selected Vulkan-capable GPU matching the already owned DRM device, import/export for exact reported modifiers and plane formats, real read/write synchronization (`SYNC_FD` import and export), actual primary plane `IN_FORMATS`/`IN_FENCE_FD` and AddFB2/atomic commit and page-flip receipts. Software llvmpipe in this workflow lacks the native modifier/semaphore contract. Native capability absence is a tested negative. No automatic native fallback or physical success is inferred from a CPU device or mocked frame ledger.
