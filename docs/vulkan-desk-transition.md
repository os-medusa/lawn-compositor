# Native Vulkan desk transition snapshots

The shared native desk switch and move-window screenshotter already verifies
the actual configured lit outputs and the seat/privacy epoch, then supplies
the existing private scene painter. Vulkan uses that same host/target seam
rather than its default unavailable transition capture. It takes an upright
local optimal-tiling GPU attachment with the source output's logical origin,
scale and oriented native content size. Physical scanout storage is neither
reserved nor read; no CPU image copy, external capture grant, KMS commit,
presentation or ready notification is produced. The returned compositor-owned
RGBA image is shader readable and uses the source NEAREST filter.

Keep the original shared renderer identity/cache and separate the root
recording, clips, capture, source description, presentation/auth state, and
budget/error state of the private snapshot. The source painter may update
applied client textures through the existing hierarchy. No active normal
recording is disrupted. The ordinary private capture/screenshot owner is
unchanged, and the existing desk authority rechecks all actual lit heads and
its privacy generation before admitting the whole snapshot batch.

When the painter reads an actual native imported DMA-BUF, this separate
command uses the existing same-device exclusive ForeignRead ledger and
validates the exact applied acquire and strict WRITE reservation dependencies
before recording and immediately before issuing. Only a real accepted
binary completion signal is exported and attached to every sampled
reservation. The actual Vulkan submission independently retains all sampled
storage, staging and render targets. A positive exact VkFence is required
before returning the private transition texture (the existing bounded
synchronous proof wait, up to five seconds). This exceptional input/desk
snapshot may block briefly: unlike an ordinarily submitted output frame,
there is no asynchronous scanout owner to retain its work after return.
The conservative timeout is not a native frame deadline or performance
target; actual cold software shader compilation can exceed 250 ms.
Failed bridge or paint, busy claims, stale/canceled route, or missing proof
deny the snapshot, keeping the source's no-animation fallback. Unknown GPU
execution quarantines actual resources through the existing poison path.
No hardware capability or protected-content gate is relaxed.

Software qualification disables the Mesa on-disk shader cache and exercises
real applied guarded SHM and private upright scene pixels, nearest filtering,
root-state cancellation and busy rejection. Physical foreign import/export must still be qualified on the
DRM-matched native device; this is not a physical KMS presentation test.
