# Same-submit actual Vulkan private capture

Supersedes the bounded first private-readback native SHM/internal-only path
when the real native output recording admits an authorized capture. Layer on
actual ordered source-stack rendering, exact selected modifier interop, and
the independent accepted-slot GPU proof accessor. The shared capture manager
remains the unique authority; this doesn't grant ordinary clients the right
to capture. The same-submit source graph now also supports a deferred,
capability-gated native GPU destination write as described below.

- The privacy-filtered typed painter records a private independent local
  attachment graph at an exact position in the same native output command.
  Source capture stack has **no parent output ancestors** (copy_output_frame
  remains false); approved scene sources are re-rendered, not a copied
  potentially protected output. Other private passes/backdrops stay inside
  this separate root. The parent rendering is suspended/STORE then resumed
  LOAD with actual barriers. Real transfer copies private pixels to private
  host-visible GPU readback for SHM/internal capture; a client DMA-BUF
  request instead retains the private GPU source in TRANSFER_SRC layout.
  The output command never acquires or writes a client capture destination.
- Native foreign sources use exactly the same committed PreparedSample and
  validated same-device native imports/alias gate as ordinary drawing.
  Move the parent actual ForeignRead ledger into this isolated recording;
  on success merge the exact additional sample claims back. On failed
  painter, truncate only newly created ForeignRead entries and newly added
  prepared sample claims to original lengths, preserve the original
  committed parent claims/readiness/failure state. No unsubmitted private
  GPU command can hold a lease after rollback. Parent output draw is not
  a failed screenshot. Successful children charge the **aggregate native
  parent** draw/pass/image+readback byte budget, never reset per capture
  session; failed capture rolls back original budget.
- Existing native root command acquires/releases ALL exact foreign samples
  around the complete scene/capture graph, validates commit acquire and
  strict WRITE reservation proof before and immediately before actual
  submit, and the slot attaches the same sealed completion WRITE to every
  source/target. Capture adds no second logical GPU or independent
  foreign ownership operation; no direct/overlay mixed foreign access
  permitted. Producer checks, GPU resource retention and KMS lease remain
  exact. No separate capture command competing with parent FOREIGN scope.
- Actual VulkanFenceProof is reference-counted identity of the positively
  accepted submission's VkFence, not queue acceptance or a KMS event. It
  may be observed by the actual VulkanSubmission owner and private
  readback. Positive fence observation shared; only submission owner
  retires retained GPU storage. Missing/error/unknown proof quarantines
  command, resources, actual fence and device; no fake release.
- The revocable private capture handle contains a buffer and a proof that
  is bound only once actual root submission+export acceptance succeeds.
  Root command retains the buffer independently even if a capture is
  revoked/dropped before issue. If parent is canceled, GPU submit/export
  fails, or matching actual presentation is discarded, no capture pixels
  may be delivered. Unbound handle returns null. Authorized delivery
  waits at most250ms on the exact shared VkFence; timeout yields no pixels,
  leaves actual owner/resource tracker intact. A valid private CPU map
  returns actual top-down RGBA readback once. Local qualification keeps
  its original separately proven private submission.

The shared protocol manager retains existing exact matching actual output
frame generation and current topology/session/seat/credential checks, plus
immediate post-proof authorization/epoch/finished recheck before client SHM
write/internal screenshot delivery. No arbitrary caller right, no default
copy of parent output, no capture activity during blocked/inactive session.
## Deferred native client DMA-BUF destination

The restricted SDR destination route advertises only actual matched native
Vulkan device/modifier support for packed non-inverted ABGR8888 with combined
SAMPLED and TRANSFER_DST import usage. This is the exact private RGBA target
format; no guessed conversion, padding alpha, implicit modifier or device
identity. Normal valid sampled-only imports remain available if combined
usage cannot be imported. A destination must have the exact existing
imported VkImage and positive canonical same-file GEM receipt; no second
aliased VkImage is created for the write.

The manager retains the private GPU source receipt until the exact matching
presented output token and original privacy epoch, not output drawing or
queue acceptance. The source's actual VkFence must prove completion. Reap
positively completed GPU owners through the existing pool coordinator; a
withdrawn/reentrant/faulted owner may not issue. Because different inode or
GEM handles alone do not prove disjoint physical storage, a destructive
client capture takes the existing foreign arbiter exclusively (including
unproved different active aliases), plus the exact buffer write lease and
ready canonical/actual implicit reservation dependencies. A busy or
unproved destination fails safely; SHM remains unchanged.

Revalidate session, topology, generation and authorization immediately before
the actual separate destination queue submit. Transfer exact full private
pixels using FOREIGN acquire to TRANSFER_DST and matching release to
FOREIGN/GENERAL; publish actual WRITE completion into both canonical and
alias reservation objects. Bounded real VkFence proof is needed before
success or lease retirement. A rejected bridge after actual proof fails the
capture; unknown issue/completion quarantines the real destination,
reservation, command and device, never manufacturing a terminal ready or
release event. This does not enable native direct/overlay plane promotion,
or sampling the currently KMS-owned source.

Software qualification can exercise exact same-submit private pixels,
producer/transfer proof, authorization before any issued destination work,
and the actual exclusive arbiter on a local GPU receiving image. Actual
external DMA-BUF modifier/import, native reservation and KMS hardware still
require physical qualification; non-native software devices advertise no
DMA-BUF capture capability.

The actual software qualification passed all seven private capture tests
(including independent local paints, same-command parent and capture pixel
proof, pre- and post-issue revoke, unbound aborted capture, aggregate
rollback and lost-claim cancellation), four shared device/storage tests
(including actual accepted VkFence proof ownership), the targeted post-proof
manager epoch/revocation test and all eight isolated capture protocol tests.
The 20 real Vulkan renderer tests and 13 mandatory independent GLES source
effect vectors also passed with no unexpected Khronos validation errors.
Generic failed-claim rollback is an ownership test, not a physical DMA-BUF
import. Genuine native foreign storage capture must still be qualified on
a DRM-matched hardware driver.
