# Transactional local Vulkan texture uploads

The existing applied SHM transaction still copies bytes synchronously
inside the validated client access guard, including padded stride, source
channel order and opaque RGBX alpha. No mmap pointer, mutable client
storage or client release/acquire authority escapes that guard. This stage
preserves the existing Vulkan **full-copy** update semantics; it does not
claim partial damage uploads.

The private canonical RGBA payload belongs to the exact local VkImage
version rather than an output's unsubmitted frame. A draw snapshots that
version; a later update replaces it when any recorded draw or actual
submission still owns it. Only wholly unobserved compatible storage may
coalesce/reuse in place. A canceled, pre-submit-rejected or hidden draw
does not discard the already-applied CPU texture data. The next real
sample may be recorded on a different output on the same logical device.

Before recording any attachment drawing, the root command traverses its
actual ordered draws, nested children, backdrop filter passes and
privacy-isolated capture children, deduplicating exact immutable pending
image versions. It packs host-visible transfer buffers (normally up to
32 MiB each, with larger individual textures in their own allocation),
then records real transfer and shader-read dependencies into the **same**
GPU command. Unused textures do not enter the transfer. The actual issuing
submission retains both image and staging owners through positive VkFence
completion. Merely recording/canceling an operation consumes neither the
CPU intent nor the tracked layout. Actual queue acceptance updates the
local layout and removes the CPU pending payload. A later same-device
submission can sample that version through queue ordering without a host
wait or duplicate upload. Queue acceptance is not GPU completion,
permission to publish captured pixels, or physical presentation proof.
Native acceptance bookkeeping occurs only after the scanning slot has
retained its actual issuing submission, independently of a subsequent
SYNC_FD export failure.

The logical device shares a **512 MiB pending CPU pixel payload limit**
across its outputs and private textures. Charges follow immutable payloads
until their last owner drops; same-size uniquely owned coalescing retains
the existing charge. In exceptional budget pressure, the renderer uses an
actual checked one-copy submission and bounded wait on a distinct
replacement image (the former per-texture cadence), before publishing
that replacement. It never persistently retains an uncharged CPU version
or mutates a previously observed image. If the distinct unpublished
pressure submission fails or has unknown execution status, its uncharged
CPU payload is discarded; the actual command/GPU storage remains
quarantined by the existing owner and no layout is published. This is a
payload budget, not a
cap on all process RAM, local GPU image memory or in-flight staging
storage. Temporary source-copy memory remains limited by the existing
per-image range; issuing GPU storage follows the existing frame ledger.
There is no new idle polling, separate timing thread or changed
DMA-BUF/FOREIGN ownership policy.

## Qualification

Five actual software-Vulkan source tests exercise real guarded applied
memfd SHM, canceled and late-unsubmitted commands, exact same-device
cross-output version ordering and COW, nested/private source deduplication
and failed capture rollback, positive GPU resource retention, the shared
budget and synchronous pressure boundary, and a synthetic frame-active
24-texture full-copy comparison. The latter renders identical pixels
under the old one-copy/submit/wait cadence and the new ordinary batched
cadence, counting actual accepted vkQueueSubmit2 and actual host
vkWaitForFences calls, not inferred work. The normal compositor's renderer
does not gain a benchmark wait or a fake presentation path.

One isolated Mesa llvmpipe/Vulkan run with the validation layer measured
6,291,456 source RGBA bytes, 24 textures of 256×256 each. Separate-copy
preparation performed 24 actual queue submissions and 24 actual host waits;
ordinary staging preparation performed zero of either. The complete test
frame (including its explicit local readback) used 25 submissions/waits
versus one. The observed preparation times were 110,870 and 79,422 µs;
total times were 114,348 and 110,925 µs. Timing is a single software sample,
not a passing speed threshold. The actual pixel equality and exact
submission/wait counts are the regression criteria.

This local software benchmark does not establish laptop GPU energy,
physical swap latency or a battery percentage. The separate complete
WindowAnimation/Overview and independent actual GLES effect qualification
remain mandatory. Native physical interop and controlled workload power
measurements remain distinct gates.
