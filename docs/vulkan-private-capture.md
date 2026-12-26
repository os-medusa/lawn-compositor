# Private actual Vulkan capture renderer (bounded first stage)

Layer on the native, ordered-effects and root-prefix backdrop recorder. The
existing capture manager remains the sole authority for session/seat/topology
epochs, source visibility and final client/file/clipboard delivery. This
renderer API is crate-private; it does not authorize anyone or itself
advertise DMA-BUF capture destinations. The separate restricted native
destination path is described in [same-submit private capture](vulkan-foreign-capture.md).
The ordinary default EGL path is unchanged.

capture_owned_image_later(output,size,explicit,paint) accepts the existing
typed privacy-filtered compositor painter. It records a wholly independent
private local Vulkan target with exact requested scale/transform/content
geometry and explicit capture flag. It never reads the parent output
attachment: copy_output_frame must remain false in the shared CaptureRenderer
adapter so the authorized painter re-renders only permitted scene content.
Retain actual local texture versions and separate nested passes inside
this independent graph. The shared [ordered backdrop source stack](vulkan-backdrop-source-stack.md)
starts at this private target, never at an ordinary output ancestor.

The initial separate local path admits SHM/internal textures only. Real
native output recording now uses [same-submit private capture](vulkan-foreign-capture.md),
sharing the exact parent foreign source ownership and WRITE completion
ledger without copying the ordinary parent output attachment. Unsupported
or incomplete source is a null capture, not a partial screenshot or failure
of the ordinary safe parent frame. Local and SHM/internal readback paths
do not advertise DMA-BUF destination formats or write external memory;
only the separate capable native deferred destination route can do so.

A separate local graphics/copy submission is completed before its revocable
private handle escapes (isolated software qualification <=5s). Native
same-submit capture binds the private handle to the actual accepted root
VkFence, with a bounded <=250ms wait only at authorized matching-frame
delivery; the root submission owns its resources independently. Dropping
a revoked handle therefore cannot force retirement or poison a healthy
submission. Unproved completion never delivers pixels and remains subject
to the actual submission owner's quarantine policy. No idle polling or
fabricated completion.

Parent render/output state, auth_ui_painted, presentation submission,
external claim graph, pending acquire state and budget are restored; actual
global device poison remains global. Explicit capture clears clips as the
source contract requires; ordinary output capture preserves the caller's
clips. Failure of a capture painter cannot make the parent publish captured
pixels or falsely mark authentication painted.

Actual first-stage tests use only a synthetic
isolated actual Vulkan target: distinct private scene with nonzero logical
viewport offset and partial native content, top-down pixels, parent render
continues, readback cache; dropping proved private capture before delivery
and rejecting a failed capture painter leave the parent actual output valid.
These do not claim live screen capture, physical KMS or authorized foreign
client destination writes.
