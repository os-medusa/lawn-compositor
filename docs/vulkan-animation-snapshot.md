# Internal owned animation thumbnail and landing snapshot

The ordinary WindowAnimation minimize path needs its own already-rendered
compositor-owned window texture, not generic screenshot authority. Its source
calls trilinear filtering, chooses a texture LOD, paints the exact body into a
smaller image, and publishes a minimized-window thumbnail through the existing
WM owner. Native `render_to_image` remains unavailable for unscoped arbitrary
painters. The typed `snapshot_animation_texture` path accepts one existing
compositor-owned rendered texture, size/target/body geometry and a generation
callback; EGL and test mocks retain the original synchronous bitmap path. The
[actual mipmap filtering implementation](vulkan-mipmap.md) provides the
selected immutable trilinear sampler.

The native Vulkan recording uses the same root command's exact preceding local
texture version (including a pending version produced earlier in that command).
The fixed snapshot painter has no ancestor attachment stack, arbitrary scene
callback or foreign client read ownership. It draws the actual source texture,
body and selected per-draw sampler into its own private local image, copies that
actual GPU result to a private host-visible buffer, and binds only the original
accepted root VkFence. For a landing snapshot the local target transitions to
shader-read after the actual copy and becomes an exact ordered producer; it is
not round-tripped through CPU bitmap upload. Existing depth/draw/vertex/image
and readback budget is charged to the root, with exact isolated rollback.

The pending landing image can be used only during its issuing recording while
its exact producer is still present. Reuse by a later frame requires the actual
matching `PresentationSubmission` callback, positive issuing GPU fence/readback
and current animation receipt; discard, cancellation, failed GPU work, missing
proof or stale generation cannot approve. The actual KMS presentation owner is
unchanged. No physical-native claim follows from the local synthetic recording
fixture which explicitly models presentation acknowledgment.

Initial and final landing thumbnail callbacks carry an animation generation and
monotonic delivery rank. A newer minimize, canceled/destroyed animation, or a
later landing receipt invalidates older results, including a WM update already
posted to its event loop. The existing minimized-window identity/state check is
retained, with the receipt rechecked immediately before bitmap publication.
Capture/secure/incomplete frames cannot create a new unrestricted screenshot
path or publish a false landing proof.

Actual software qualification passed the two local Vulkan source/landing
and root pixel/ownership tests (including unissued, discarded and stale
results), the generation/rank receipt test and all 22 WindowAnimation tests,
including real Vulkan default/Genie minimize, initial and final thumbnail,
held landing, restore and canceled prior cache. All 17 Overview tests,
including actual Vulkan live reduced windows and nested DeskBar preview,
passed; inherited synchronous EGL tests remained green. The actual local
fixtures model matching presentation acknowledgment separately from real GPU
completion. These are not a physical-native minimize/Overview qualification.
