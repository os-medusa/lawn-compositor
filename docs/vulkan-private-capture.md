# Private actual Vulkan capture renderer (bounded first stage)

Layer on the native, ordered-effects and root-prefix backdrop recorder. The
existing capture manager remains the sole authority for session/seat/topology
epochs, source visibility and final client/file/clipboard delivery. This
renderer API is crate-private; it does not authorize anyone or advertise
DMA-BUF capture destinations. The ordinary default EGL path is unchanged.

capture_owned_image_later(output,size,explicit,paint) accepts the existing
typed privacy-filtered compositor painter. It records a wholly independent
private local Vulkan target with exact requested scale/transform/content
geometry and explicit capture flag. It never reads the parent output
attachment: copy_output_frame must remain false in the shared CaptureRenderer
adapter so the authorized painter re-renders only permitted scene content.
Retain actual local texture versions and separate nested passes inside
this independent graph. The shared [ordered backdrop source stack](vulkan-backdrop-source-stack.md)
starts at this private target, never at an ordinary output ancestor.

Initial scope: local SHM/internal textures only. An external DMA-BUF source
needs its own or shared actual issuing foreign ownership and WRITE reservation
completion proof; this first independent capture graph has no such grant.
Unsupported/incomplete source is a null capture, not a partial screenshot
or failure of the ordinary safe parent frame. The private capture owner
must advertise no DMA-BUF destination formats and reject such
capture_to_buffer requests, not write external memory without proof.

The actual private graphics/copy submission is completed before a revocable
private readback handle escapes: native active-frame demand wait <=250ms,
isolated software qualification <=5s. Later authorized delivery maps its
already-proven private transfer buffer, once. Dropping a revoked handle
therefore doesn't poison a healthy device just because GPU resources were
still in flight. Truly unproved completion remains quarantined by the
existing device submission ownership and never delivers pixels. No idle
polling or fabricated completion. Future fully nonblocking production
capture requires renderer-owned pending submission retirement independent
of revocable protocol handles, with exact GPU completion wake integration.

Parent render/output state, auth_ui_painted, presentation submission,
external claim graph, pending acquire state and budget are restored; actual
global device poison remains global. Explicit capture clears clips as the
source contract requires; ordinary output capture preserves the caller's
clips. Failure of a capture painter cannot make the parent publish captured
pixels or falsely mark authentication painted.

Actual tests (coordinated compiler/runtime pending) use only a synthetic
isolated actual Vulkan target: distinct private scene with nonzero logical
viewport offset and partial native content, top-down pixels, parent render
continues, readback cache; dropping proved private capture before delivery
and rejecting a failed capture painter leave the parent actual output valid.
These do not claim live screen capture, physical KMS or authorized foreign
client destination writes.
