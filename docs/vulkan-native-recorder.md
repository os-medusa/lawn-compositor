# Native Vulkan recording adapter

This source tranche connects the shared Vulkan SDR draw recorder directly to the
existing typed native scanout slot. No WSI, EGL swap, intermediate CPU
readback, new KMS owner, physical presentation claim, or default-backend change.

- The exact target `VkFormat` selects a real Vulkan graphics pipeline. Both
  R8G8B8A8 and B8G8R8A8 UNORM are supported. The latter corresponds to native
  XRGB/ARGB DMA-BUF formats; the same graphics path has a real local target
  readback fixture, which cannot qualify DMA-BUF or physical KMS.
- The unique `RecordingSlot` supplies its actual image, layout origin and
  attachment view. A full dynamic-rendering pass clears the whole target,
  records existing SDR scene operations, acquires and releases FOREIGN
  ownership, then transfers the actual command and all dependencies into
  `RecordingSlot::submit`. Only the scanout pool may issue the command and
  prepare a primary framebuffer. No renderer-local fence is substituted for
  KMS presentation.
- The native importer requires the exact authorized DRM/Vulkan adapter, a
  real sampled format/modifier query, and exact per-buffer import validation.
  It accepts packed single-plane SDR formats only. Every external draw must
  retain an actual applied `PreparedSample` and its client storage lease.
  The device-scoped exclusive gate uses validated DMA-BUF kernel device/inode
  identity across outputs, not FD numbers or wl_buffer IDs; distinct VkImage
  aliases to the same storage in one batch are rejected.
- Require all applied commit acquire and strict WRITE reservation dependencies
  positively signaled before issuing. FOREIGN exclusive image transitions
  may modify metadata even when logically sampling, so a READ fence alone is
  insufficient. Source commit claims, external images and exclusive storage
  gates remain in actual GPU submission retention until the precise VkFence
  completion. The wire pool publishes the same sealed completion WRITE to
  every sampled source reservation and target; any attachment failure denies
  asynchronous handoff until positive GPU proof. A failed/unknown GPU proof
  quarantines resources, not successful release.
- A genuinely pending dependency is a typed unsubmitted NotReady result with
  its actual fence reference. The owner must register those exact readiness
  sources and all outstanding pool fences before retry, not spin or pretend
  success. The scene host may reject a failed frame before target finish, so
  collect readiness even after such an early rejection. Distinct image aliases
  in one frame, unsupported effects and failed acquire are terminal, not retry.

The [experimental native entry](vulkan-native.md) requires the coordinator
to prove one trusted logical device across the complete native route,
prevents direct/overlay promotion and competing external readers/writers
(including capture) while Vulkan owns storage, and retains/reaps every
live and retired output pool. Physical GPU/KMS qualification, full effects,
all capture and reliable resume remain separate gates.
Linux reservation export/submit/import is not atomic against independent
foreign consumers; the Wayland per-commit storage contract and exclusion of
compositor-managed competing accesses are mandatory. Multi-GPU native
activation needs a shared cross-device authority, not these device-local
claims alone. Ordinary native EGL/GLES stays unchanged.
