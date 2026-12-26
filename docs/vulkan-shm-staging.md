# Transactional local Vulkan texture uploads

The existing applied SHM transaction copies bytes synchronously inside
the validated client access guard, including padded stride, source channel
order and opaque RGBX alpha. No mmap pointer, mutable client storage or
client release/acquire authority escapes that guard. Creation copies the
whole texture. Updates validate the declared source span, clip the common
damage region to the texture, then copy only selected pixel bytes (all four
individual guarded bytes per selected pixel, including ignored X).
Owned CPU texture updates use the same sparse payload. Rectangles are
disjoint; no bounding expansion exposes undeclared source pixels.

The private canonical RGBA payload belongs to the exact local VkImage
version rather than an output's unsubmitted frame. A draw snapshots that
version; a later update replaces it when any recorded draw or actual
submission still owns it. Only wholly unobserved compatible storage may
coalesce/reuse in place. An unobserved pending whole upload is patched in
its original owned allocation; pending sparse updates merge disjoint
rectangles and adjust the exact CPU byte charge. If a partial update has
a pinned old image, it gets a distinct local image, seeded from the
immutable old image with a Vulkan device-local full copy and then patched
with sparse staging transfers. An already accepted, unique old image
uses only sparse transfers, without the seed copy. Earlier readers and
undamaged pixels retain their exact old content. A canceled,
pre-submit-rejected or hidden draw does not discard the already-applied
CPU texture data. The next real sample may be recorded on a different
output on the same logical device.

Before recording any attachment drawing, the root command traverses its
actual ordered draws, nested children, backdrop filter passes and
privacy-isolated capture children, deduplicating exact immutable pending
image versions. A pending copy source is ordered before any version that
depends on it, even if the old image is not independently drawn. Ordinary
independent uploads pack host-visible transfer buffers (normally up to
32 MiB each, with larger individual textures in their own allocation).
Each dependent upload explicitly restores the source to shader-read
layout after its seed copy and orders seed writes before sparse writes to
the destination. All transfers and shader-read dependencies are in the
**same** actual graphics queue command. Unused textures do not enter the
transfer, except as exact required copy sources. The issuing submission
retains image, copied source and staging owners through positive VkFence
completion. Merely recording/canceling consumes neither CPU intent nor
tracked layout. Actual queue acceptance updates layouts of all produced
versions and removes their CPU payloads. Subsequent same-device draws
sample through queue ordering without a host wait or duplicate upload.
Queue acceptance is not GPU completion, permission to publish captured
pixels or physical presentation proof.
Native acceptance bookkeeping occurs only after the scanning slot has
retained its actual issuing submission, independently of a subsequent
SYNC_FD export failure.

The logical device shares a **512 MiB pending CPU pixel payload limit**
across its outputs and private textures. Charges follow immutable payloads
until their last owner drops; same-size uniquely owned coalescing retains
the existing charge. In exceptional CPU budget pressure or a chain of
32 pending copy bases, the renderer uses the existing actual checked
submission and bounded wait on a distinct replacement image, before
publishing that replacement. All required pending base producers travel
with the same command and the dependency chain is bounded. It never
persistently retains an uncharged CPU version or mutates a previously
observed image. If the distinct unpublished pressure submission fails
or has unknown execution status, its CPU payload is discarded; actual
command/GPU storage remains quarantined by the existing owner and no
unaccepted layout is published. This is a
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

Stage 2 sparse-upload acceptance adds tests for actual guarded four-format
SHM updates with a one-pixel declaration and intentionally changed
undamaged bytes, accepted-base COW across in-flight outputs, aborted
copy/patch recording, overlapping pending edit coalescing, clipped
rectangles, actual staging allocation bytes, a physically truncated
undamaged SHM byte (not read), and the dependent pressure boundary.
Native swapchain-style slot repair remains a separate task: passing these
texture tests does not establish per-slot output buffer-age/content proof,
nor authorize skipping full native target repaint without that proof.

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
