# Source-faithful port status

Original: os-medusa/cutefish-compositor, commit
`e6f5c43e3d4bf772a574af28801e6d5046f64766`.
Stages 1–9 were validated against the previous baseline
`39267e80e1e7ae66e6cb761ec08a47013aee17a8`.

## External shell ownership update

Panel and Dock presentation now belongs to the separately supervised native
Wayland clients. The old in-process presentation adapters (menu bar runtime,
status/tray/app-menu views, backdrop follower, and Dock icon/layout/
magnification/material/controller/tooltip presentation) are retired. Earlier
stage entries below document historical source-port work, not current compiled
modules. Client-specific behavior must be qualified in the client repositories;
this removal does not establish complete visual parity or real hardware support.

Compositor owners for external status placement, application menus, appearance
policy, work areas, window identity, input serials and private connection leases
remain intact. So do the legacy non-presentation services and Dock model used
by the still-unqualified external Launcher transition. No renderer, GPU/KMS,
settings schema, protocol XML or session startup change is part of this cleanup.

## Development rules

- Port the original classes, algorithms, protocol XML and tests; no new
  window-management policy or replacement desktop architecture.
- Keep scene, window management, secure presentation, input and output
  scheduling in the compositor. Native Lawn Panel and Dock are separate,
  optional layer-shell clients; do not also start their former embedded
  counterparts. Reuse Lawn Toolkit and Lawn Framework rather than duplicating
  geometry, services or UI. Retain source Linux/Wayland/DRM and GLSL behavior.
- Preserve original licenses, attribution, protocol names, D-Bus IDs and
  executable identifiers. Do not publish private Lawn code in a public GPUI fork.
- Status is per original source file. Partial means the listed behavior
  passes a regression on a fixture but native integrations or other methods
  are not yet implemented. A test fixture is not a working compositor.
- Keep test runs isolated from a real user session. Native GBM/DRM tests
  require a real accessible render device and may not be counted as passed
  merely because the software test environment lacks one.
- Keep each tested slice in a separate commit.

## Stage 1 — embedded frame contract

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/shell/window_renderer.h/.cpp | src/shell/window_renderer.rs | Original queue, duplicate repaint requests, cancellation from pending/current/last pass, dynamic addition during rendering, one batch and output frame timestamp, viewport filtering. Rust uses stable identities with explicit owner cancellation instead of raw pointers. Registration/deregistration with the actual Compositor and native PanelBatch still pending. |
| src/compositor/compositor.h (ContentProducer) | src/compositor/content_producer.rs | Producer trait mapped; original compositor class, Surface and updateTextures are not implemented. |
| src/shell/shell_window.cpp (PanelBuffer, produceFrame, commit) | src/shell/shell_window_frame.rs | Original buffer replacement/reuse, frameStarting, producing guard, device damage on same-size attach, logical viewport and commit ordering, observer/callback, skip hidden/empty/null. Original show/hide/popup/WM/input and actual PanelTexture/Surface still pending. |
| tests/shell_test.cpp (frame tests) | tests/window_renderer.rs | Scheduling portions of the three original tests and cancellation/requeue regression fixtures. Texture values in these fixtures are not GPU output. |
| tests/shell_gpu_pixel_test.cpp | tests/shell_window_frame.rs | Only render-side buffer/resize/commit portions transferred; native pixels, real GPU damage tracking, shell and popup input not yet verified. |

Local validation: 10 tests passed (`cargo test --locked`). The core module
does not need a fake copy of Lawn Toolkit: host types provide the original
viewport intersection and texture and size operations. Stage 1 intentionally deferred the dependency; Stage 2 below connects the
actual pinned Toolkit without vendoring source. Framework integration is
separate and must align Toolkit revisions.

The independent GPUI fork draft PR
[fakelog/gpui#1](https://github.com/fakelog/gpui/pull/1) at
`168977082fab61ef1b6ff35a217612490bbe3b8d` proves 59 tests, including
same-WGPU-queue widget compositing and EGLImage transfer to a GLES context.
It is not a merged upstream GPUI feature and does not prove a production
embedded PlatformWindow, live damage, hardware GBM or Vulkan DMA-BUF.

## Stage 2 — shared Toolkit geometry and output scale

The compositor now directly depends on the real private Lawn Toolkit at
`6e6d8d84eb244cd2f2b67abc627f556a378a10b1` with default features disabled.
The build used the exact source tree (all 444 blob hashes verified, tree
`5832c79c7e534a72a787861ed41cee32886835b0`), pinned by Git revision in Cargo.lock.
WindowRenderer queries the current Rect; ShellWindowFrame uses the real Size,
Rect and Region types, including canonical device-damage order. Test fixtures
no longer recreate their own rectangle or region implementation. No GPUI
backend change or new UI implementation is implied.

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/compositor/output_scale.h | src/compositor/output_scale.rs | Original denominator 120, validation, parsing, rounding, logical dimensions, enclosing device coverage and coordinate conversion. Pure geometry implemented using Toolkit types. |
| tests/output_scale_test.cpp | tests/output_scale.rs | Original parsing and coverage test groups ported and passing. DeviceInputAndSceneUseSameMapping awaits the actual InputManager, Seat and Compositor. |

Local validation: 12 tests passed (10 previous, 2 added). The headless
Toolkit dependency builds from the pinned real revision.

## Stage 3 — Linux fence and buffer lifetime

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/render/sync_fence.h/.cpp | src/render/sync_fence.rs | OwnedFd lifetime, CLOEXEC duplication, native poll with EINTR retry, timestamp query and native Linux sync_file merge ioctl; empty/one fence and bounded fallback preserved. Linux UAPI request numbers use linux-raw-sys; unsafe confined to the syscall module. Actual merged kernel sync_file and hardware timestamp require a DRM device; socketpairs are only poll fixtures. |
| src/compositor/buffer.h/.cpp | src/compositor/buffer.rs | Original attach, cached attachment, copy and scanout counters; acquire fence; explicit release timeline supersession; signal releases before wl_buffer release callback, and signal outstanding releases on last shared reference destruction. Rc and scoped borrows make callback reentry possible. Actual SHM/DMA-BUF storage, pixel format, Surface and scanout interfaces not yet implemented. |
| tests/sync_fence_test.cpp | tests/sync_fence.rs | Original invalid/duplicate/pending fence, release and scanout assertions (pollable socket fixture); added same-timeline, explicit-release-before-callback and reentry regressions. |
| tests/buffer_test.cpp | tests/buffer.rs | Lifetime/copy assertions only; surface attachments and renderer uploads still pending. |

Validation: 32 tests passed, locked check and fmt passed. No claim of hardware
fence merging. The original bounded 100 ms failed-merge fallback is explicitly
preserved: when merge fails and the additional fence never signals within that
bound, only the earlier fence is retained. Review this original limitation at
native integration before claiming safe hardware explicit-sync behavior.

## Stage 4 — Linux SHM storage and pixel formats

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/compositor/shm_pool.h/.cpp | src/compositor/shm_pool.rs | Real Linux owned fd, read-only shared mmap, grow-only mremap, checked 64-bit buffer layout, file coverage, partial/EINTR writes and row-padding preservation. Original SIGBUS recovery remaps the affected pool to anonymous zero pages; nested same-pool access, permanent fault flag and previous-handler forwarding verified. Rust scopes access to callbacks (no borrowed slices of client memory) and denies moving an actively accessed map. |
| src/compositor/buffer.h/.cpp (ShmBuffer) | src/compositor/buffer.rs | Pool reference lifetime, original format/stride/offset, non-retention, guarded pixel access and once-only fault reporting through existing Buffer callbacks. Actual Wayland resource creation, texture upload, DMA-BUF and Surface still pending. |
| src/render/texture.h | src/render/texture.rs | Original five PixelFormat values and alpha/BGR predicates; generic Texture/GL implementation deferred. |
| tests/shm_pool_test.cpp, tests/shm_test_util.h | tests/shm_pool.rs | Original memfd, layout/overflow, growth, nested read, real SIGBUS after truncation, once-only reporting, tight/strided writes, padding, 1080p copy, pool lifetime. Additional actual remap, nested fault, unwind and unrelated-signal forwarding tests. |

Validation: 53 tests passed (21 new SHM/pixel tests), locked cargo check and
fmt check passed. Real memfd/mmap/mremap/truncate exercised; no GPU upload or
Wayland protocol roundtrip claimed. The pool follows the original process-wide
SIGBUS handler ownership model. Do not install a second independent SHM
SIGBUS handler (e.g. Smithay's SHM global) when integrating the Wayland server.
The original fstat-before-pwrite check cannot prevent a concurrent client
truncate between the check and the write; this inherited behavior is documented,
not a guarantee about hostile concurrent writes.

## Stage 5 — Surface coordinate mapping and damage

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/compositor/surface.h/.cpp (coordinate-related State and helpers) | src/compositor/surface_mapping.rs | Original eight Wayland transforms, buffer/client scale, source crop and viewport destination, cached viewport errors (including explicit null attachment), normalized texture mapping, conservative outward-rounded buffer/surface damage, exact inverse for extreme scale, and unbounded damage clamp. Uses real Toolkit geometry, AffineTransform and Region. This module is the coordinate subset shared by pending/cached/current states; no full Surface commit, role, scene, upload, or input handling yet. |
| tests/surface_test.cpp, tests/viewporter_test.cpp | tests/surface_mapping.rs | Original geometry/damage assertions, all 32 transform/scale/viewport combinations, fractional and extreme scaling; added cached viewport validation and union tests. Original integration assertions about Surface state, scene, renderer, and protocol remain pending. |

Validation: 64 locked tests pass (11 new mapping tests); no renderer or
Wayland surface roundtrip is claimed.

## Stage 6 — Surface commit and SHM upload lifetime

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/compositor/surface.h/.cpp (pending/cached/current attachments, state and callbacks) | src/compositor/surface.rs | Original weak attachment + size, cached storage claim, attach-before-detach, pending/cached/current mapping and regions, accumulated offset/damage, partial upload region, hidden-copy coalescing, local input/opaque checks, frame callback submit/discard/draw/destruction. Uses actual ShmBuffer/Buffer lifetime methods. The upload request transfers the original pending copy claim into a scoped RAII guard; the renderer must consume pixels and report completion. |
| src/compositor/surface.cpp (held commit subset) | src/compositor/surface.rs | Snapshots pending state and duplicates native acquire fence, holds FIFO per surface until fences poll ready, cancels releases/callbacks/claims on discard. Actual hierarchy-wide sequence, sync/desync mode changes, event-loop fence watchers, DRM timeline eventfd, roles and observer lifetime/reentry remain pending. This standalone state module must not be used as a complete Wayland server Surface. |
| tests/surface_test.cpp, tests/viewporter_test.cpp | tests/surface.rs | Pending state, replacement/null attach, actual memfd-backed bytes and release, destroyed wl_buffer, shared/cached attachment, viewport state, opacity/hit testing, callback delivery and cancellation. Native poll FIFO uses socketpair fixtures (not hardware sync_file). Scene, actual GPU upload, protocol roundtrips and observer destruction remain pending. |

Validation: 81 locked tests pass (17 new Surface tests). Tests read actual
native SHM bytes with the existing scoped SIGBUS guard, not GPU pixels.
The Rust state owns mutable access; do not invoke foreign role/observer
callbacks via an externally borrowed Surface until the lifetime-aware
hierarchy/observer dispatch is ported. The current frame callback generation
path takes visibility from its caller; scene integration must supply it.
Native renderer texture creation/import, scanout, presentation feedback,
window metadata, color/blur/glass and actual hierarchy mapping remain open.

## Stage 7 — Presentation feedback and DRM completion tracker

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/render/presentation.h | src/render/presentation.rs | Original result validity, wrapping frame timestamp, refresh interval, sequence extension and reset, shared content callbacks, last-owner discard, per-participant zero-copy aggregation, submission add/remove/contains/complete. |
| src/backend/drm/presentation_tracker.h | src/backend/drm/presentation_tracker.rs | Original token-keyed completion, page-flip timestamp/flags, discontinuity epochs, delayed old epoch completions, abandon/teardown. Counter and submission logic only: no native page-flip FD or DRM device is wired yet. |
| src/compositor/surface.h/.cpp (presentation state) | src/compositor/surface.rs | Pending/cached/current content, supersession and retained submission lifetime, last-owner discard, null attachment and visibility loss, explicit cancellation of late callbacks on Surface destruction. Current content belongs to Surface until SurfaceNode is ported. Actual visibility, output selection, hierarchy, role/observer reentry and occlusion are not yet implemented. |
| tests/presentation_test.cpp | tests/presentation.rs | Original numerical and callback/DRM bookkeeping assertions, using actual Surface state and SHM fixture; caller submits applied content and supplies page-flip completion fields. Not a live KMS or Wayland protocol test. |

Validation: 94 locked tests pass (13 new presentation tests).
Native page-flip events, scene participants across multiple outputs,
opaque occlusion, partial repaint participation and wp_presentation wire
protocol remain pending; no hardware timestamp verification is claimed.

## Stage 8 — SubSurface roles and root-local hierarchy commits

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/compositor/sub_surface.h/.cpp | src/compositor/sub_surface.rs | Original role creation/rejection, inherited synchronization, pending position and stacking with parent sentinel, role/endpoint destruction, immediate detach and mapping, sync-to-desync flush. Stable surface and role identities replace raw C++ pointers. |
| src/compositor/surface.h/.cpp (hierarchy and held requests) | src/compositor/sub_surface.rs; src/compositor/surface.rs | Snapshot layout and pending state before waiting; oldest request by sequence **within each root**, not global; deferred sync/desync in commit order, re-evaluate detached children, reconcile held layout with added/removed roles, apply hierarchy from root, propagate hit regions and visibility/feedback discard. The event-loop caller must invoke apply_ready_commits after a fence or detach; actual fd watchers, DRM syncobj eventfd, observers and scene nodes are pending. Direct standalone Surface commit methods bypass this hierarchy and are for standalone state tests only. |
| tests/sub_surface_test.cpp, tests/commit_readiness_test.cpp, tests/presentation_test.cpp | tests/sub_surface.rs | 22 source-based tests: pending/cached state, inherited sync, layout snapshot, sentinel stacking, child/role destruction, offsets, visibility, callbacks, root-local FIFO, unrelated windows, waiting child mode change, detach/unblock and ancestor hiding. Scene draw order/pixels and live protocol events are not yet exercised; readiness uses native pollable socketpair fixtures. |

Validation: 116 locked tests pass (22 new hierarchy tests). Original
SurfaceObserver lifetime-aware callback dispatch and native event-loop
fence wakeups remain pending; the hierarchy owner must not be re-entered
through a mutable borrow during callbacks. Original scene-node creation
and GPU submission still need integration.

## Stage 9 — Native event-loop acquire fence watches

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/core/main_loop.h/.cpp | src/core/main_loop.rs | Reuses pinned Lawn Toolkit EventLoop (native epoll, eventfd, timerfd). Nested compositor MainLoops restore previous owner; does not duplicate toolkit loop. Application/GUI host integration remains pending. |
| src/core/client_work.h | src/core/client_work.rs | Nested RAII client work scope, thread-bound in Rust, including unwind; scope wraps protocol mutations and fence completion dispatch. |
| src/compositor/surface.cpp (FenceWatch, holdCommit, detach wake) | src/compositor/fence_watch.rs; src/compositor/sub_surface.rs; src/render/sync_fence.rs | Toolkit epoll watch with borrowed owned fd and lifetime-safe weak dispatch owner, one-shot removal even for newer ready fences behind older requests, cancellation on destruction, posted detach wake, original root-local readiness. Watch-installation failure is reported without sampling unready storage. Native DRM syncobj eventfd creation, observers and full Wayland host are pending. |
| tests/main_loop_test.cpp, tests/commit_readiness_test.cpp | tests/main_loop.rs; tests/fence_watch.rs; tests/sub_surface.rs | Real Toolkit timerfd, cross-thread posting, descriptor self-removal, client work scope and epoll wake with socketpairs; lost-wakeup race, no busy rearm, destruction and detach. Actual DRM sync_file/DRM timeline and live Wayland requests remain unverified. |

Validation: 126 locked tests pass (10 new event-loop tests); no duplicate
event-loop implementation. The dispatch owner still requires lifetime-aware
observer/role callbacks rather than re-entering a mutably borrowed hierarchy.

## Source baseline refresh — 2026-12-24

The Medusa C++ merge adds eight upstream commits and preserves the existing
fork changes. A comparison of the original baseline to the new baseline
identifies 25 modified files that are still pending in this inventory and
one new test file (`tests/amdgpu_boost_test.cpp`). No already-ported core
source file changed; the earlier clipboard-history fix is identical. The
inventory now contains 1125 original paths. The pending auth, GPU boost,
sleep, IME, clipboard protocol and Xwayland regression suites must be ported
from the new baseline. This is a documentation and source audit only; the
previous 126-test result is unchanged, not a new test run.

## Smithay integration boundary

At the source-baseline refresh Smithay was not linked (stage 12 below introduces
the first integration). Use it as modular infrastructure for
compatible native Wayland, DRM/GBM and input/session work, not as a replacement
compositor architecture. Preserve the existing original-derived Surface,
Buffer, SHM, held-commit, hierarchy and fence semantics and the pinned Toolkit
event loop. Only one SHM SIGBUS recovery mechanism may own the process-wide
handler. Avoid parallel resource state or a second scene/window-management
policy. Pin only the specific features actually used and verify original
protocol versions, regressions and resource lifetimes before publishing
each integration. Retain the original GLSL and in-process Lawn shell.

## Stage 10 — Original glass material, output damage and embedded GLSL

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/render/glass.h | src/render/glass.rs | Exact shell material defaults, equality, blend/rim choices, item material and capture equivalence. No new shader or appearance policy. |
| src/render/damage.h | src/render/damage.rs | Original blur support, lens/rim/auras, kernel quality and reach, transformed and letterboxed physical damage, inverse logical repaint, fixed-point sample coverage and 16-frame buffer-age history. Uses pinned Toolkit geometry/Region; no duplicate geometry implementation. |
| src/render/output_render_context.h; src/render/color_description.h | src/render/output_render_context.rs; src/render/color_description.rs | Original output metadata/defaults and common HDR/SDR encoding selection. Color transforms, wire protocol and output integration are pending. |
| src/render/shaders/*.glsl; embed.cmake | src/render/shaders/*.glsl; src/render/shaders.rs | All 15 GLSL sources byte-for-byte identical to the updated C++ pin (Git blob hashes verified). Compile-time include_str! instead of the original CMake string generator. Shader compilation, GL programs, actual EGL/GBM and pixels remain pending. |
| tests/damage_test.cpp; tests/color_management_protocol_test.cpp | tests/render_damage.rs; tests/fixtures/backdrop_reach_cpp.tsv | Ported the standalone numeric/geometry regressions, including exhaustive inverse coverage at five scales, four rotations and letterboxing. Additional original C++ oracle: 140 vectors across both materials, five sigmas, seven scales and rim modes; float support/quality match bit-for-bit, integer kernel and reach match exactly. Reproduction harness in tests/fixtures/backdrop_reach_oracle.cpp. Scene/GPU/wire protocol tests still pending. |

Validation: 136 locked tests pass (10 new tests). Verified the exact 444-file
Toolkit tree at the existing Git revision, the pre-change 126-test baseline,
cargo check --locked --offline and cargo fmt --check. No GPU rendering or
live compositor session claimed. Smithay's generic rendering infrastructure
does not expose these specific Cutefish glass/capture and buffer-age
contracts; the source-derived math stays in this small module using Toolkit
geometry. Prefer Smithay for subsequent matching native/protocol interfaces
instead of implementing generic infrastructure again.

## Stage 11 — Parent-owned scene node tree and damage revisions

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/scene/node.h/.cpp (tree and non-render state) | src/scene/node.rs | Unique owning Node with weak NodeRef; non-owning operations scoped to live references. Preserve parent ownership, explicit detached transfer, separate stacking order, raise/lower and original patience-sorting longest increasing subsequence. Original relative/absolute geometry, effective visibility, child split, change callbacks, structural/content revisions, 32-entry damage history, ancestor color-tag counts and overlay/input/capture flags. Reject ancestor cycles; weak handles expire on destruction. |
| tests/scene_test.cpp (tree and ordering), tests/damage_test.cpp (Node history subset) | tests/scene_node.rs | Source-based parent/ownership, accumulated offsets, position, visibility, stacking and reordering, reparented color tags; additional expiration, cycle prevention, queued callback order/read access, independent revision histories and bounded damage fallback regressions. No renderer or scene fixture is substituted. |

Validation: 147 locked tests pass (11 new), locked offline check and fmt
pass. Change callbacks retain the original queue-only contract and dispatch
without RefCell borrows; they are not the original SurfaceObserver list yet.
The actual scene draw/capture/occlusion traversal, ColorNode/TextureNode,
SurfaceNode, render resource retirement and DamageTracker remain pending.
Smithay's desktop Space is not a substitute for the original nested node
tree and retained effect/subsurface ordering: use Smithay for compatible
protocol/backend functionality when those modules are integrated.

## Stage 12 — Smithay-backed DMA-BUF description and retained buffer lifetime

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/render/dmabuf.h | src/render/dmabuf.rs | Actual Smithay 0.7.1 Dmabuf (default features disabled) owns the recognized format's plane fds, dimensions, modifier and Y-invert flag; original raw u32 FourCC fallback only where the upstream type cannot represent the description. Preserves the device import and main/scanout device contracts. No duplicate SHM global or event loop. |
| src/render/dmabuf_color_formats.h | src/render/dmabuf_color_formats.rs | Exact original named RGB and unconverted sRGB scanout whitelist with Smithay Fourcc. drm-fourcc 2.2.0 lacks the four newer integer 16-bit RGB layouts; retain their exact UAPI values instead of silently excluding them. |
| src/compositor/dmabuf_buffer.h/.cpp; src/compositor/surface.h/.cpp; src/render/texture.h | src/compositor/dmabuf_buffer.rs; src/compositor/surface.rs; src/render/texture.rs | Single pre-resource import, original retained-client Buffer state, no CPU pixels, stride, explicit-sync capability, actual Linux DMA_BUF_IOCTL_EXPORT_SYNC_FILE with read access and EINTR/EAGAIN retry. Imported texture and plane ownership travel together; viewport-only commits retain the import. Actual EGL texture implementation, scanout hardware and Wayland protocol validation remain pending. |
| tests/dmabuf_test.cpp | tests/dmabuf_buffer.rs | Eight original/subset and ownership regressions: actual Smithay multi-plane descriptor ownership, raw FourCC and modifier preservation, failed/no-device import closes descriptors, retained texture and release through detach/scanout, viewport commits, color policy. Recording importer and socket descriptors exercise real fd lifetime, not a DMA-BUF-capable GPU. |

Validation: 155 locked tests pass (8 added); locked offline check and fmt pass.
Smithay 0.7.1 is pinned at crates.io with its MIT license (LICENSE.smithay).
The headless build now links real system xkbcommon; no DRM, EGL or Wayland
feature is enabled yet. The native export ioctl is only verified to produce
no fence on non-DMA-BUF descriptors; real GPU sync_file export, EGL DMA-BUF
import and KMS remain unverified. This is actual use of Smithay's ownership
API, not an unused dependency or replacement of Cutefish policy. The
original driver's import-failure warning, native render resources and all
wire-level errors are pending their respective integration.

## Stage 13 — Lifetime-aware SurfaceObserver and applied color state

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/compositor/surface_observer.h; src/compositor/surface.h/.cpp (role-state hooks and destruction) | src/compositor/surface_observer.rs; src/compositor/sub_surface.rs | Weak observer registrations with stable membership ids, source-order snapshots, per-request installation before commit notification and readiness-independent request snapshots; remove held role state immediately on explicit removal, prune expired registrations, validate cached application/veto. Removing a surface from live lookup precedes destruction notification; its destroying snapshot is readable while callbacks can remove other roles/surfaces. Menu/fullscreen bars/window hints callbacks are declared; window hints and fullscreen bars are dispatched by Stage 63; menu dispatch by Stage 65. |
| src/compositor/surface.h/.cpp (applied color description) | src/compositor/surface.rs; src/compositor/sub_surface.rs | Original double-buffered metadata, notify only when description changes at application (including synchronized child). Scene texture color, Wayland color protocol and per-output selection remain pending. |
| src/compositor/fence_watch.rs integration | src/compositor/fence_watch.rs | Use the observer-supplied exclusive hierarchy context for synchronous callback reentry; no borrowed map entry survives across callback. A captured dispatcher's nested mutation/try_read returns WouldBlock rather than a RefCell panic; nested native fence wake posts deferred advancement. Existing client work and watcher ownership remain intact. |
| tests/surface_test.cpp; tests/commit_readiness_test.cpp; tests/color_management_protocol_test.cpp | tests/surface_observer.rs | Twelve regression tests: destruction vs live map, stable ordered snapshots and per-commit installation behind two fences, removal and expired weak observers, role-state cleanup, self-removal in installation, destruction during requests/commit (including child role teardown), color veto and synchronized apply, owner teardown, supplied reentry context and nested real epoll wake. |

Validation: 167 locked tests pass (12 new); offline locked check and fmt
pass. The observer trait is reached through SurfaceHierarchy/SurfaceDispatcher,
not the standalone fixture Surface state. Synchronous roles use the
provided mutable hierarchy during callbacks; do not call the outer
dispatcher's ordinary read inside an observer (try_read reports busy).
The original Surface pointer during destruction is represented by a
read-only destroying snapshot with a separate stable identity. A dropped
weak observer is skipped and pruned at the next observer operation; explicit
remove discards outstanding held closures immediately. No dangling
pointers or new event loop; actual Wayland roles, renderer and device
integration remain pending.

## Stage 14 — Original renderer draw contract, scene traversal and rounded shape

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/render/renderer.h/.cpp | src/render/renderer.rs | Output context and raster scale, source color tag, clipping and opacity state, frame metadata, original pixel alignment/inside/around with epsilon, rounded clip stack, clear/fill/texture interface and original fractional/transformed/grid/mapped/crossfade fallback draws. Presentation recording uses existing submission tracker. Opaque-backdrop state preserved. Actual GL frame/texture/blur implementation and texture-set LRU are pending. |
| src/render/rounded_shape.h/.cpp | src/render/rounded_shape.rs | Original continuous-corner default, cubic/circular corner extents, inclusive hit tests, exact stretched geometry and outline distance. The original rounded_clip.glsl is already retained. |
| src/scene/node.h/.cpp | src/scene/node.rs; src/scene/node_behavior.rs | Original virtual draw order (backdrop, children below, over-child pass, own body, siblings above), occlusion, capture exclusion and retirement/resource traversal. ColorNode preserves opacity and overwrite behavior; TextureNode keeps a weak non-owning texture like the original raw pointer. Existing downcast-rs 1.2.1 (already a Smithay dependency) provides safe typed virtual node access without duplicate scene graphs. |
| src/scene/scene.h/.cpp | src/scene/scene.rs | Original root/size/background, viewport fallback, full-repaint predicate and per-viewport color tag traversal including hidden content and animated paint bounds. Draw-tree phase clears only without an occluding subtree and collects retired nodes outside capture; full Scene::render will attach DamageTracker, backdrop pass and presentation occlusion. |
| tests/scene_test.cpp; tests/window_visual_test.cpp | tests/scene_render.rs | Twelve source-based/contract tests of recording draw order, retained siblings, split and capture, color and weak texture paths, opacity, scene color/occlusion, retirement, pixel alignment/presentation and original continuous/circular stretched corners. Tests use the same style of recording renderer as the original; no actual GPU pixels are claimed. |

Validation: 179 locked tests pass (12 new); locked offline check and fmt
pass. The recording Renderer exists only in tests; production concrete EGL
implementation, SurfaceNode application and full scene damage are pending.
The original source's renderer state and shader behavior are retained; use
Smithay where the actual native APIs fit, not to replace the draw policies.

**DMA-BUF frontend compatibility gate:** Smithay 0.7.1's actual
`src/wayland/dmabuf/mod.rs` registers version 5 when default feedback is
present (line 720 and 733), version 3 otherwise; the nearby documentation
still says version 4. Original Medusa feedback-capable global advertises
exactly version 4, legacy fallback 3, and no global without importable
formats (C++ tests/dmabuf_test.cpp). Preserve the existing Smithay descriptor
reuse, but do not adopt the entire registration helper unless a supported
exact-version seam and original feedback/registry tests preserve these
behaviors. Retain tagged RGB/scanout-tranche policy and the existing single
SHM/Surface ownership path.

## Stage 15 — SurfaceNode texture, color and original glass draw contracts

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/scene/surface_node.h/.cpp | src/scene/surface_node.rs | Source SurfaceNode behavior, owned/shared texture and immutable-import lifetime, original opacity/content shape and per-layer color metadata, presentation owner, acquire fence, hidden-window reveal and promoted overlay/capture rules. Background, below-child and content glass regions preserve exact capture equivalence, filtered lenses, stable blur identities, shape and local old/new damage. Reuses pinned Toolkit Path and geometry; dispatches existing blur material and original GLSL contract rather than adding new effects. Actual SurfaceHierarchy-to-Scene binding, full ScanoutBuffer import cache and native EGL/GPU implementation are pending. |
| src/render/texture.h; src/render/renderer.h | src/render/texture.rs; src/render/renderer.rs | Original shared contentOpaque/debug label and labelled helper, original bounded fence wait (500 ms default), background blur and item draw methods. Native renderer must implement real draw, shader, texture and sync operations. |
| tests/scene_test.cpp; tests/damage_test.cpp; tests/dmabuf_test.cpp | tests/surface_node.rs; tests/dmabuf_buffer.rs | Nine added regressions: shared texture color restoration, geometry/opacity/content shape, material-only versus new sample damage, visible moving lens coverage, exact ordering of background / child / subsurface / mapped content / content glass, presentation clipping, capture and hidden-window reveal, and real Smithay Dmabuf descriptor kept alive until the scene texture releases it. Only recording renderer/importer fixtures; no actual rendered pixels or real DMA-BUF hardware. |

Validation: 188 locked tests pass (9 new); locked offline check and fmt
pass. ImportedTexture carries the real descriptor owner across the node's
texture lifetime, retaining the existing Smithay path without duplicating
ownership. The shared texture's color description remains per draw, not a
property of its storage. Next wire actual Surface cached commits and texture
update results into the scene and port the original per-output
DamageTracker, rather than introducing an alternate scene or effects.

## Stage 16 — Actual SurfaceHierarchy-to-Scene binding

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/compositor/compositor.h/.cpp (createSurfaceNode, surfaceForNode, surfaceDestroyed) | src/compositor/sub_surface.rs | Optional weak surface container supplied by the real Scene, source 40-pixel eight-step cascade, node-id-to-surface lookup removed before observer notification, parent-owned nodes or detached ownership. Default headless state-only owner remains for tests. |
| src/compositor/surface.h/.cpp; src/compositor/sub_surface.h/.cpp (setPosition, add/removeSubSurface, updateSubSurfaceStacking, applyCachedState, updateMapping) | src/compositor/sub_surface.rs; src/compositor/surface.rs | Scene nodes are reparented/detached with the original role, preserved identity and parent sentinel split, source raise-in-list-order stacking. Applied geometry, texture mapping, opacity, color tag, damage and presentation are connected to actual nodes; include original color-only damage and effective visibility/discard. Parent destruction preserves detached protocol children, including observer reparenting to another live parent. Actual metadata blur-state binding and texture upload follow. |
| src/compositor/fence_watch.rs | src/compositor/fence_watch.rs | SurfaceDispatcher optionally owns a hierarchy bound to the real surface container, reusing native Toolkit event loop. |
| tests/surface_test.cpp; tests/sub_surface_test.cpp | tests/surface_scene.rs | Six new tests of real node allocation/lookup and source cascade, synchronized geometry and visibility, parent sentinel stacking, detached/reparented node identity/lifetime, color/mapping/damage before observer, presentation discard and callback-triggered reparenting during old parent destruction. Actual application state and SHM fixtures; not a live Wayland session. |

Validation: 194 locked tests pass (6 new); locked offline check and fmt
pass. Only native rendering/texture upload, precise output visibility and
remaining original Surface metadata are not yet wired. Scene ownership is
now real for an optionally supplied container; subsequent work must use
that same scene rather than duplicating it.

## Stage 17 — Original texture update on actual scene nodes

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/compositor/surface.cpp (updateTexture, canDeferTextureUpload, deferTextureUpload); compositor.cpp (updateSurfaceTextures) | src/compositor/texture_upload.rs; src/compositor/surface.rs; src/compositor/sub_surface.rs | Apply the real upload result to the attached SurfaceNode. Retain/import DMA-BUF in place and alias scanout buffer lifetime; copied SHM uses existing native guarded access and RAII copy claim, in-place compatible update or texture creation, original surface label, clear/fault/release behavior and hidden single-attachment deferral with extra visibility. Destroyed wl_buffer keeps the last uploaded content; actual null clears texture/scanout/acquire fence. |
| src/render/renderer.h (createTexture/updateTexture) | src/render/renderer.rs | Narrow TextureUploader contract for concrete native renderer, explicit scoped raw pointer/stride/damage; sealed SurfaceBuffer implementations lend valid volatile SHM only during guard. No Rust slice of client-shared storage and no intermediary CPU buffer in production path. Actual EGL/GLES uploader and GPU validation pending. |
| tests/surface_test.cpp; tests/dmabuf_test.cpp | tests/surface_texture.rs; tests/dmabuf_buffer.rs | Seven new regressions: actual memfd bytes, partial update, creation/update failure and recovery, deferred hidden copy/extra visibility, shared-buffer release, wl_buffer destruction/null, real SIGBUS on file truncation and discard, adoption of existing Smithay imported texture without CPU upload or reimport. Recording uploader reads actual guarded storage in tests only. |

Validation: 201 locked tests pass (7 new); locked offline check and fmt
pass. This connects the original texture update logic to the real scene
nodes. TextureUploader is an interface for the eventual native GL backend,
not an implemented GPU renderer. The real Linux SIGBUS guard was exercised
on a truncated SHM fd and Smithay owns the known DMA-BUF plane handles;
hardware image import, rendering and KMS remain unverified. ContentProducer
host binding and output-dependent visibility remain pending.

## Stage 18 — Original per-output DamageTracker and Scene::render

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/scene/damage_tracker.h | src/scene/damage_tracker.rs | Source output-relative coverage history, Node revisions and content history, ancestor/stacking damage, hidden and occluded history, retained subtree range, texture-space linear-sampling expansion using Toolkit affine transforms. Original ordered backdrop/subsurface/content-glass capture, partial/outside damage, retained texture state, material-only vs remade lenses, transform/full repaint fallback and cached hasDamage that does not consume history. Stable tracker scope identity replaces address cast. |
| src/scene/scene.h/.cpp; src/render/renderer.h (BackdropPass) | src/scene/scene.rs; src/render/renderer.rs | Full original Scene::render frame contract: independent output history, prepareDamage with complete/retained samples, scoped backdrop pass restores parent scope, paint/clear and retirement, capture does not advance output damage. Renderer retains original virtual API. Real hardware backdrop caching and native renderer remain pending. |
| src/scene/overlay_candidate.h/.cpp (flatten, removeOccludedPresentation) | src/scene/overlay_candidate.rs | Original scene encounter order, output clipping and opaque coverage remove fully occluded presentation participants. Actual overlay plane proposals/scanout imports still pending. |
| tests/damage_test.cpp; tests/scene_test.cpp | tests/scene_damage.rs | 26 new original/contract regressions: coverage movement/stacking/history across outputs, complete blur sampling and draw order, partial and outside samples, retained redraw, opaque backdrop, occlusion/rotation/full repaint, lens/material changes, cached peek/capture, stable output backdrop scopes, actual synchronized SHM scene damage and all five subsurface aggregation/commit/reorder/removal cases. The covering-window test exercises generic source occlusion hook, not yet the original WindowAnimation implementation. |

Validation: 227 locked tests pass (26 new); locked offline check and fmt
pass. Original math and scene hierarchy now exercise actual Surface
texture-update state with a recording uploader. Full native EGL/GLES
pixels, WindowAnimation/WM, hardware overlay plan/import, output frame
submission and live Wayland remain pending. This stage does not claim a
runnable compositor.

## Stage 19 — ScanoutBuffer cached imports

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/render/scanout.h; src/compositor/dmabuf_buffer | src/render/scanout.rs; src/compositor/dmabuf_buffer.rs; src/compositor/surface.rs | Stable native importer identity, buffer-owned cache of successful and explicitly failed imports; scoped borrow instead of dangling raw framebuffer pointer. Actual SurfaceBuffer and SurfaceNode retain the same DMA-BUF owner; cached imports tear down before imported texture/plane storage. Scanout acquire/release uses the existing Buffer state. |
| tests/scanout_test.cpp (cache and ownership subset) | tests/dmabuf_buffer.rs | Tests distinguish absent/failed/success by device, replace and drop imports, keep real socket plane descriptors alive during import teardown. Recording framebuffer, not actual KMS. |

Validation: 229 locked tests pass (2 new); locked offline check and fmt
pass. Native DRM framebuffer creation, atomic presentation and controller
caching policy tests remain pending.

## Stage 20 — Original scene overlay proposal

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/scene/overlay_candidate.h/.cpp | src/scene/overlay_candidate.rs | Use the same flattened draw order as presentation removal. Fullscreen primary and unscaled opaque overlay strategies, source/display rects, plane count and ascending stacking; logical clipping, identity mapping, alpha/shape/inversion requirements, fractional independent rounding and composited edge-pixel intersections. Original background/subsurface/content glass sample capture and edge-clamped halo; actual Buffer retained and acquire fence duplicated, weak node handle replaces raw pointer. |
| src/scene/window_animation.h (classification only) | src/scene/node_behavior.rs; src/scene/node.rs | Original global animation gate explicitly distinct from generic visual subtree effects; concrete WindowAnimation/WindowVisualNode are still pending. |
| tests/overlay_candidate_test.cpp | tests/overlay_candidate.rs | 16 regressions including fullscreen/fallback, actual buffer retention/fence duplication, native device size, integer/fractional rounding, visibility, stacking, geometry and mapping, blur and opaque backdrop, and generic role-hook tests for active animations and visual effects; not hardware KMS or actual animation rendering. |

Validation: 245 locked tests pass (16 new); locked offline check and fmt
pass. Native display controller must still validate plane formats,
color-management, atomic commit and other device restrictions. Full
WindowAnimation/WindowVisualNode and actual native framebuffer pending.

## Stage 21 — Native DRM properties and ordered plane assignment

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/backend/drm/drm_properties.h/.cpp (DrmPropertyMap) | src/backend/drm/drm_properties.rs | Native drm-ffi safe ioctl wrappers retain exact driver-assigned property IDs, raw values and flags, unsigned ranges and enum names; original skip-unreadable and missing-property semantics. HDR connector programming and metadata pending. |
| src/backend/drm/drm_plane.h/.cpp; drm_backend.cpp (enumeratePlanes, readPlaneFormats) | src/backend/drm/drm_plane.rs | Smithay backend_drm enables its reexported drm-rs Device plane enumeration/blob retrieval, accepts Smithay DrmDeviceFd directly. Raw drm-ffi plane info preserves possible_crtcs index mask. Checked IN_FORMATS decoding preserves unknown/raw FourCC, legacy-only formats and original modifier policy; no unaligned pointer casts. Required-property filter and ascending driver IDs. |
| src/backend/drm/plane_assignment.h/.cpp | src/backend/drm/plane_assignment.rs | Original primary selection before overlays, ordered forward pass, cursor exclusion, per-CRTC masks and format/modifier compatibility, complete rejection on any unassignable request. |
| tests/plane_assignment_test.cpp; tests/drm_properties_test.cpp | tests/drm_plane_assignment.rs | 15 regressions cover all original plane-assignment cases, map lookup, exact modifier masks/offsets and out-of-range/truncated blobs, real DRM ioctl failure on a non-DRM socket. Native hardware unavailable. |

Smithay remains pinned at 0.7.1, now with only backend_drm enabled in
addition to its core DMA-BUF types. drm-rs 0.14.1, drm-ffi 0.9.1 and
drm-sys 0.8.1 are the actual locked backend dependencies (shared MIT license
in LICENSE.drm-rs). The high-level Smithay plane format set drops unknown
FourCC and merges legacy implicit entries, whereas the source needs raw
format lists and the explicit/legacy distinction. Typed drm-rs property
ValueType also loses raw flags; the compatible low-level wrappers preserve
these without custom ioctl implementations. This is the original scene and
plane policy, not Smithay DrmCompositor.

Validation: 260 locked tests pass (15 new); locked offline check and fmt
pass. DRM discovery failure is actually exercised on a Linux descriptor.
A DRM master, real GPU/atomic commit, output discovery and framebuffer
imports remain pending.

## Stage 22 — Original HDR connector contract and atomic property request

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/backend/drm/drm_properties.h/.cpp (DrmHdrProperties, makeHdr10Metadata) | src/backend/drm/drm_properties.rs | Original mutable typed metadata/Colorspace/max-bpc validation, driver-enumerated values, range/previous transport cap, SDR restoration and partial inherited BT.2020 signaling reset. Exactly 32 native-endian UAPI bytes for PQ/BT.2020/D65 metadata with zero unused fields and padding; drm-sys ABI offsets checked at compile time. |
| src/backend/drm/drm_device_api.h (AtomicProperty/AtomicRequest) | src/backend/drm/drm_device_api.rs | Original ordered raw property list skips absent IDs and converts to actual drm-rs AtomicModeReq builder; reject zero object/invalid property IDs; no new kernel array builder. Event-token and OUT_FENCE_PTR lifetimes require the native controller integration, not yet implemented. |
| tests/drm_properties_test.cpp | tests/drm_hdr_properties.rs | 6 original/additional regressions for HDR/SDR enum and range gating, exact metadata bytes, retained max-bpc cap, partial inherited/immutable signaling, atomic request conversion and actual TEST_ONLY ioctl failure on non-DRM descriptor. |

Validation: 266 locked tests pass (6 new); locked offline check and fmt
pass. HDR metadata is generated, not presented on a native output. Actual
KMS controller, hardware validation and output color pipeline remain pending.
The pinned DRM builder lacks page-flip user_data in its atomic_commit API;
preserve the original event-token model or an equivalent CRTC-aware
dispatch when integrating the real controller.

## Stage 23 — Native non-shared PRIME framebuffer import

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/backend/drm/drm_device_api.h; drm_device.cpp (PRIME/GEM, addFramebuffer/removeFramebuffer) | src/backend/drm/drm_device_api.rs | Native Smithay drm-rs PRIME and GEM calls, drm-ffi raw AddFB2 ensures exact format, layout and modifiers (including older driver retry without flag). CLOSEFB is not exposed by pinned drm-rs/drm-ffi, so narrowly scoped Linux 6.8 UAPI ioctl preserves last-frame behavior with original RMFB fallback. |
| src/backend/drm/drm_framebuffer.h/.cpp (fromDmaBuf non-shared path); scanout_controller.cpp (framebufferFor) | src/backend/drm/drm_framebuffer.rs | Stable per-DRM-file identity and weak registry of GEM-handle Rc guards, exact layout and failure cleanup. Cache owns framebuffer on actual ScanoutBuffer; one import or cached failure per device, even across cloned controllers. Framebuffer removed before shared handle releases; owns device until all imports are gone. |
| tests/scanout_test.cpp (import and lifetime subset) | tests/drm_framebuffer.rs | 8 regressions: exact descriptor layout, successful/failed cache, duplicate GEM handles across planes and framebuffers, teardown order and partial failure, device isolation, invalid size/plane count, exact modifier policy and real native ioctl failure on socket. |

Validation: 274 locked tests pass (8 new); locked offline check and fmt
pass. The original shared renderer/GBM-file import must not use the PRIME
importer: Mesa owns those GEM handles. Native GBM BO import and dumb-copy
framebuffer path remain pending. No /dev/dri is exposed in the test cloud;
native ioctl success, actual screen content and hardware KMS remain
unverified. Original atomic controller still needs integration.

## Stage 24 — Original ScanoutController TEST_ONLY validation

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/backend/drm/scanout_controller.h/.cpp (validate, config, plane properties) | src/backend/drm/scanout_controller.rs | Source primary/overlay counts, cached real framebuffer ownership, SDR format whitelist, acquire fence duplication, ordered plane assignment, driver IN_FENCE_FD/rotation/alpha/zpos compatibility, retry dropping topmost overlay and original composited fallback. Atomic geometry is exact 16.16 source and pixel display coordinates. |
| src/backend/drm/drm_device_api.h; drm_device.cpp | src/backend/drm/drm_device_api.rs; drm_framebuffer.rs | TEST_ONLY request bound to the same native importer/device; use drm-rs actual atomic builder and flags, not a fabricated hardware validator. No OUT_FENCE_PTR in test request. Native device does not yet perform real flips. |
| tests/scanout_test.cpp (validation subset) | tests/drm_framebuffer.rs | 10 additional original regressions: hardware plane counts, direct and fallback, unsupported format/modifier, cached fail, topmost retry, explicit acquire fence, zpos and rotation/alpha state, original geometry. Recording device, not real hardware. |

Validation: 284 locked tests pass (10 new); locked offline check and fmt
pass. Native commit, previously active plane disable and color-pipeline
states are next. This controller's validation test-only request concerns
the currently implemented non-shared PRIME path; shared GBM and
hardware page flips are not verified.

## Stage 25 — Original DRM atomic commit and disable

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/backend/drm/scanout_controller.h/.cpp (buildRequest, commit, disable) | src/backend/drm/scanout_controller.rs | Source blocking modeset, nonblocking flips, initial-mode event token, active plane state updated only on successful commit, normal and secure plane cleanup, legacy cursor exemption and HDR cursor cleanup, HDR preflight, connector reset, identity color pipeline/modeset reset. Actual pending tint/CTM state follows. |
| src/backend/drm/drm_device.cpp (atomicCommit), drm_device_api.h | src/backend/drm/drm_device_api.rs | Original scoped OUT_FENCE_PTR with transfer-of-ownership and failure cleanup. Reuse actual drm-rs AtomicModeReq for tokenless commits; its UAPI wrapper lacks user_data, so nonzero integer event tokens use the exact native 56-byte drm_mode_atomic ioctl and bounded sorted/deduplicated property arrays. No raw Rust pointer is placed in event tokens. Preserve original TEST_ONLY+ALLOW_MODESET and no release pointer on test. |
| tests/scanout_test.cpp (commit subset) | tests/drm_framebuffer.rs; internal drm_device_api test | 10 new tests: blocking/nonblocking event flags and token, previously active plane removal and secure cleanup, HDR/SDR, exact release request and failure retention, disable, native real ioctl failure on non-DRM fd for both token variants, exact array grouping. |

Validation: 294 locked tests pass (10 new); locked offline check and fmt
pass. The real kernel requests exist, but no DRM master or physical pageflip
is available in the cloud. Output event dispatch, frame retention/retirement,
GBM/dumb source paths and tint rejection fallback remain pending.

## Stage 26 — Original CRTC tint and rejection fallback

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/render/color_transform.h; scanout_controller.cpp (setColorTransform, color pipeline) | src/render/color_transform.rs; src/backend/drm/scanout_controller.rs | Original encoded RGB gains, identity, support query, S31.32 CTM and straight-line gamma LUT bytes (including zero reserved fields). Pending changes ride TEST_ONLY and real flips, mode reset reapplies tint, HDR clears CTM/gamma and degamma is reset at modeset. Driver rejection retry with identity, restore pending tint on double failure; disable hardware tint only after successful fallback. |
| src/backend/drm/drm_device.cpp (create/destroyPropertyBlob) | src/backend/drm/drm_device_api.rs; drm_framebuffer.rs | Actual drm-ffi mutable byte buffer creation and drm-rs blob teardown. RAII controller-held property blob preserves native device ownership and releases old reference after replacement; kernel retains installed reference. |
| tests/scanout_test.cpp (color subset) | tests/drm_framebuffer.rs | 8 more regressions match original CTM/LUT encoded values, identity/retirement, modeset and HDR, pending TEST_ONLY, failure and retry, unavailable properties and creation failure. Native CREATE_BLOB negative ioctl also exercised. |

Validation: 302 locked tests pass (8 new); locked offline check and fmt
pass. ScanoutController's source policy now complete on non-shared PRIME
path, but actual native device/GBM integration and display event/retirement
still pending. No actual monitor tint or hardware commit claimed.

## Stage 27 — Token-preserving native DRM events on the existing epoll loop

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/backend/drm/drm_backend.cpp (pageFlipHandler, handleEvents, retainFlipEvent) | src/backend/drm/page_flip_events.rs | One registered event source per owned DRM descriptor (accepts Smithay file owner), native rustix read on the existing pinned Toolkit epoll loop. Checked native-endian UAPI records preserve the exact 64-bit user_data cookie, timestamps, sequence, CRTC (including zero). Unknown event types skipped, invalid records rejected. Stable non-reused integer callback tokens, register before commit, retire failure/stale hotplug tokens and drop watch safely. |
| src/backend/drm/drm_output.cpp (flip token submission and dispatch seam) | src/backend/drm/page_flip_events.rs; scanout_controller.rs; presentation_tracker.rs | Actual controller commit passes source token; callback can complete original PresentationTracker, including reverse old/resumed completion and retirement after output destruction. Full DrmOutput frame retirement and scheduler still pending. |
| tests/drm_output_test.cpp (resume, stale event, hotplug dispatch subsets) | tests/drm_page_flip_events.rs; tests/drm_framebuffer.rs | 8 original/contract regressions through actual native epoll and checked datagram UAPI fixtures; full token (despite zero CRTC), malformed records, reverse completion, stale/duplicate ignored, retired output, reentry, failed commit and actual controller token routing. |

Pinned drm-rs 0.14.1 PageFlipEvent drops user_data (uses it as CRTC fallback
when CRTC is zero), and Smithay 0.7.1 forwards only CRTC/timestamp/sequence.
That cannot preserve the original reverse completion/stale cookie contract.
Use the narrow reader above, not a CRTC FIFO or a second Smithay reader.
Rustix 1.1.7 was already locked by Smithay/drm-rs and is reused directly
for the native read syscall; no additional version or event loop.

Validation: 310 locked tests pass (8 new); locked offline check and fmt
pass. Actual hardware DRM event records, frame retirement, output backend,
GBM and live Wayland remain unverified.

## Stage 28 — Original submitted, queued and current scanout frame ownership

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/backend/drm/drm_output.h/.cpp (SubmittedFrame, QueuedFrame, retire, releaseScanoutBuffers, finishFlip) | src/backend/drm/submitted_frame.rs | Own actual client SurfaceBuffer/PlaneContent per accepted frame, acquire once whether queued or committed. Release queued replacement and prior frame in original order, preserve scanout/pending on inactive/suspend; blocking modeset replaces old storage but preserves pending presentation cookies. Matching completion retires previous frame with *new* commit's release fence. Retain composited storage guard, drop after client release. |
| src/backend/drm/presentation_tracker.h; DrmOutput completion seam | src/backend/drm/submitted_frame.rs; presentation_tracker.rs; page_flip_events.rs | Registered presentation only on commit; native event token maps to frame, ignores unregistered stale tokens, old completion after resumed modeset cannot retire newer buffers. Actual controller/token/source/holder tested end-to-end through recording KMS and native epoll fixtures. |
| tests/scanout_test.cpp; tests/drm_output_test.cpp (retirement subset) | tests/drm_framebuffer.rs | 6 new lifetime regressions for actual DmaBuf Buffer across queued/replaced/pending/current and multiple planes, fence ownership, reverse resume events, composited drop sequence, exact native event dispatch/presentation. |

Validation: 316 locked tests pass (6 new); locked offline check and fmt
pass. This is actual frame storage bookkeeping, not full DrmOutput:
native GBM composited guard, scheduling/queued commit orchestration, timeout,
session/route/secure transition callbacks and physical KMS remain pending.
Only call release_scanout_buffers after successful route disable/replacement
or final teardown (as the source). The outer output integration must keep
external presentation/release callbacks outside incompatible RefCell borrows.

## Stage 29 — Native renderer-shared GBM DMA-BUF import

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/backend/drm/drm_framebuffer.cpp (importThroughGbm, fromDmaBuf shared-file branch) | src/backend/drm/gbm_import.rs; drm_framebuffer.rs | Original GBM_BO_IMPORT_FD_MODIFIER and SCANOUT even for implicit modifier; client strides/offsets, positive signed GEM handle validation. Reuse Smithay's actual gbm 0.18.0 reexport for known FourCC; only raw unrepresentable driver FourCC use exact gbm-sys import with owned BO. Remove framebuffer before BO destruction and keep the real file owner alive until BO drops. Never PRIME-import or GEM-close Mesa handles. |
| src/backend/drm/drm_device_api.h; scanout_controller.cpp | src/backend/drm/drm_device_api.rs; drm_framebuffer.rs; scanout_controller.rs | Same native device owner and framebuffer/cache abstraction for shared GBM and unshared PRIME; explicit shared importer selection, failed import stays cached and does not fall back to PRIME. Source controller policy unchanged. |
| tests/scanout_test.cpp (SharedFileScanout and import subsets) | tests/drm_framebuffer.rs; gbm_import internal test | 6 regressions include precise layout, repeated cache, no PRIME or GEM-close, invalid positive handle/FB failure, original controller selection on shared file, and actual system GBM device-creation failure on non-DRM socket. Typed/raw import success not tested on hardware. |

Smithay backend_gbm now enabled with actual gbm 0.18.0 and gbm-sys 0.4.0
locked (MIT, LICENSE.gbm). The cloud runtime libgbm is linked through a local
development symlink to the actual system libgbm.so.1 because no dev symlink
is installed; no fake library. Native socket device creation was rejected
by GBM. No GPU or DRM master is available.

Validation: 322 locked tests pass (6 new); locked offline check and fmt
pass. Renderer GBM BO-owned user-data/cache, cross-device BO import/copy,
native dumb mapped buffer and actual display backend remain pending.

## Stage 30 — Original native dumb framebuffer and CPU transfer

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/backend/drm/drm_device.cpp (create/destroy/mapDumbBuffer) | src/backend/drm/dumb_buffer.rs; drm_device_api.rs | Actual drm-ffi safe native allocate/map/destroy with exact driver-returned pitch/size; reuse rustix mmap/munmap scoped RAII, unique writable mapping; native file duplicate keeps same DRM file description alive until allocation drops. drm-rs typed DumbBuffer hides reported length used by the source's pre-registration validation. |
| src/backend/drm/drm_framebuffer.cpp (fromPixels, fill) | src/backend/drm/drm_framebuffer.rs | Original XRGB/ARGB8888 whitelist, 3840×2160 pixel bound, driver layout and source stride validation plus safe input slice span check. AddFB2 linear with original pitch, copy only row pixels, keep padding, reusable refill, all partial failure paths remove framebuffer before dumb handle. |
| tests/scanout_test.cpp (CrossGpuScanout CPU transfer) | tests/drm_framebuffer.rs | 6 original/additional regressions: exact copied rows, destination padding, ARGB and refill without allocating, invalid format/oversize/short stride, invalid driver size, AddFB2/map failure and teardown order; actual native allocation rejected on non-DRM socket. |

Validation: 328 locked tests pass (6 new); locked offline check and fmt
pass. Actual native dumb allocation/map requires DRM device (not exposed
in the cloud). GBM renderer BO-owned cache, native front-buffer locking and
full transfer planner are still pending, not a live compositor.

## Stage 31 — Original renderer GBM BO-owned framebuffer cache

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/backend/drm/drm_framebuffer.h/.cpp (forBuffer, importForBuffer, copyForBuffer, keep) | src/backend/drm/drm_framebuffer.rs; renderer_bo.rs | Direct BO registers native layout without importing/closing Mesa handles, exact single user-data slot, target device identity for cross-device import, compatible dumb copy refill, successful replacement only; previous cache retained on failure. Reuse actual gbm::BufferObject<DrmFramebuffer> typed userdata and fd_for_plane ownership. Raw format field read only because typed GBM format may panic for unknown FourCC. No global BO cache or duplicate handle ownership. |
| src/backend/drm/drm_output.h (CompositedBuffer lifetime) | src/backend/drm/renderer_bo.rs; submitted_frame.rs | A native GBM locked front BO can be moved as the actual CompositedFrameStorage guard; the GBM crate's RAII releases the front-buffer lock, while its typed userdata belongs to the BO. Actual renderer surface acquisition not integrated yet. |
| tests/scanout_test.cpp (renderer BO cache/cross-GPU) | tests/drm_framebuffer.rs | 6 more recording BO/device regressions, native layout, per-target import reuse/replacement, import→dumb and refill, failure preserving old storage, frame retirement releases BO ownership. |

Validation: 334 locked tests pass (6 new); locked offline check and fmt
pass. All DrmFramebuffer source branches now expressed; actual native
GBM BO allocation, renderer surface lock/swap, cross-GPU display and KMS
still require live device testing.

## Stage 32 — Original multi-device commit and cross-GPU planner

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/backend/drm/drm_multi_device_planner.h/.cpp | src/backend/drm/drm_multi_device_planner.rs | Source TEST all before committing, topology generation checks before/after commits, reverse rollback attempting every previously committed device, exact failure messages and outcomes. Original direct→DMA-BUF import→GPU copy→bounded CPU copy→unavailable precedence. The native dumb copy consumes the same original maximum pixel constant. Complete row-major tiled grouping with bounds/overflow-checked geometry, hardware clone eligibility. |
| tests/drm_multi_device_planner_test.cpp | tests/drm_multi_device_planner.rs | All seven original cases plus empty/missing callbacks, success, tile ordering/invalid dimensions and unchecked-overflow prevention. |

Validation: 343 locked tests pass (9 new); locked offline check and fmt
pass. The multi-device transaction policy is ported and tested; the native
output and display configuration pipeline must supply actual prepared
per-device test/commit/rollback closures. No multi-GPU hardware claimed.

## Stage 33 — Original display route and mode fallback planners

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/backend/drm/drm_configuration_planner.h/.cpp | src/backend/drm/drm_configuration_planner.rs | Original CRTC/primary plane backtracking with stable preference for currently enabled routes and the same current primary plane, distinct bounded alternatives 0–7. Original unit-capacity connector→CRTC→plane augmenting path preserves enabled priority while maximizing reachable routes, then reruns exact preference ordering. No generic display allocation policy substituted. |
| src/backend/drm/drm_mode_fallback_planner.h/.cpp | src/backend/drm/drm_mode_fallback_planner.rs | Original stable preferred/area/refresh/key sorting and bounded BFS, affected base connector/MST branch only, never reduce internal modes, stop on nonretryable result. |
| tests/drm_configuration_planner_test.cpp (routes/fallback subset) | tests/drm_configuration_planner.rs | 9 tests including all original route and mode fallback cases; exhaustive 512 small compatibility graphs checked against exact subset cardinality oracle; stable priority, alternatives and attempt limits. |

Validation: 352 locked tests pass (9 new); locked offline check and fmt
pass. Actual display discovery/atomic configuration must feed the route
and fallback planners. DrmCommitCoordinator and remaining output orchestration
are still pending.

## Stage 34 — Original native display configuration commit coordinator

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/backend/drm/drm_commit_coordinator.h/.cpp | src/backend/drm/drm_commit_coordinator.rs | Original blocking two-phase configuration, reject missing device/empty request/zero IDs/conflicting properties and TEST_ONLY or NONBLOCK input flags. Validity callback before and after test, strip exactly PAGE_FLIP_EVENT from test flags, preserve real event token, only successful real commit publishes request and increments revision. Original status/diagnostic strings. |
| src/backend/drm/drm_device_api.h/.cpp | src/backend/drm/drm_device_api.rs | Reuse same native device/importer and atomic builder. The TEST_ONLY seam now carries original flags with event flag removed, real submission uses existing token-preserving path. Coordinator does not add an OUT_FENCE_PTR; that remains exclusive to the scoped scanout commit. |
| tests/drm_configuration_planner_test.cpp (coordinator cases) | tests/drm_framebuffer.rs | 6 original/additional tests for test/commit failure, previously published state, invalidation, conflict rejection/equal duplicates, test-only flag stripping and native negative ioctl. |

Validation: 358 locked tests pass (6 new); locked offline check and fmt
pass. Native display configuration preparation and real device generation
orchestration remain pending, including hardware success and output publication.

## Stage 35 — Original native DRM selection policy

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/backend/drm/drm_selection.h/.cpp | src/backend/drm/drm_selection.rs | Use actual drm-rs Mode and connector Interface/State, retaining original connected desktop/VR exclusion, boot VGA then driver preference, preferred/maximum progressive area then refresh, interlaced and doublescan/vscan handling, de-duplicate sync-position-only differences, current CRTC and free mask. Native Interface names verified against system libdrm for all types 0–20 and unknown. |
| tests/drm_selection_test.cpp | tests/drm_selection.rs | All original selection cases grouped in 7 tests: desktop exclusion, stable device ranking, preferred/area/interlaced/refresh, distinct modes, CRTC mask, exact refresh flags, connector naming. |

Validation: 365 locked tests pass (7 new); locked offline check and fmt
pass. Native connector enumeration and display publication will use these
policies, the original route planner and the existing native plane reader.

## Stage 36 — Native DRM output discovery and prepared routes

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/backend/drm/drm_backend.cpp (queryOutputs), drm_output.h (Config) | src/backend/drm/drm_output_discovery.rs | Actual drm-rs resource_handles, forced connector probe, encoder masks in resource order, current CRTC, mode and physical/subpixel properties; raw connector/CRTC properties and EDID/PATH blobs. Distinguish unreadable resources from empty topology. Source primary-format fallback, previous enabled/primary priority and route alternatives, original connector order and claim non-primary planes once, original HDR max-bpc cap and Latin1 MST base path, validate refresh and required properties before exposing prepared config. |
| Original queryOutputs branches | tests/drm_output_discovery.rs | 7 regressions exercise recording resource snapshots: shared overlay ownership, preferred mode, format fallback, prior route priority, EDID/Latin1 MST/HDR cap, invalid refresh/missing properties and unroutable vs disconnected/non-desktop. Actual native resource query fails correctly on a non-DRM descriptor. |

Validation: 372 locked tests pass (7 new); locked offline check and fmt
pass. The produced NativeOutputConfig is a real typed preparation result;
actual DrmOutput creation, resource generation/hotplug, rendering scheduler,
and device hardware verification remain pending.

## Stage 37 — Original render OutputScheduler

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/render/output_scheduler.h/.cpp | src/render/output_scheduler.rs | Source signed Linux steady-clock nanoseconds, actual rustix CLOCK_MONOTONIC (same epoch as DRM stamps), injectable clock for tests. Exact demand coalescing/snapshots, nominal slot and sample time, early wakeup slack, double/triple buffering limits, queued/missed/late demand accounting, stamped vblank alignment, draw budget and full repaint history, latch margin, backoff, skip and suspend/resume behavior. |
| tests/output_scheduler_test.cpp (SchedulerTest) | tests/output_scheduler.rs | All 26 original deterministic scheduler cases, plus actual monotonic clock and invalid period guard. Scene/WM callback integration tests remain pending. |

Validation: 399 locked tests pass (27 new); locked offline check and fmt
pass. The output scheduler is now source-faithful; connect its lifecycle
to native DRM output, real rendering and surface frame callbacks next.

## Stage 38 — Original DRM frame driver, scheduler and event orchestration

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/backend/drm/drm_output.cpp (enable, scheduleFrame, wakeup, renderFrame fallback, commitQueued, onPageFlip/finishFlip/onFlipTimeout, disable) | src/backend/drm/drm_output_frames.rs; submitted_frame.rs | Actual OutputScheduler, ScanoutController, OutputFrames and token-preserving native source share one frame lifecycle. Initial/resumed blocking modeset, reuse retained pending frame without reacquiring third BO, queue/commit next before presentation report, fail/retry full repaint, promotion retry once with same prepare state, skip/no-spurious redraw, matched completion and explicit lost-event timeout, native stamp/sequence and original 60 Hz unsynced fallback, discard queued and preserve in-flight ownership when session inactive, disable and retire tokens on drop. Frame event queue exposes source draw/present/discard signals outside mutable runtime access. |
| Source renderer handoff/DrmOutput::renderAttempt | OutputDrawHost/PreparedFrame | Explicit render host contract with native controller access; draw, validated planes, presentation content, composited storage guard, GPU timestamp/fence and secure-content decision. No fabricated production renderer. Native renderer target/swap and mode blob ownership, Scene/Wayland callbacks, Toolkit wakeup timers and remaining DPMS/HDR/route orchestration follow. |
| tests/drm_output_test.cpp (frame driver subset) | tests/drm_framebuffer.rs | 9 regressions exercise the actual driver+native epoll dispatch with recording KMS/renderer: first measured flip, queued commit, failed queued retry, explicit lost-event timeout, resume old/new exact cookies, direct rejection and composited wire flags, skip and compositor-change signal, sequence-zero pacing and inactive-disable preservation. |

Validation: 408 locked tests pass (9 new); locked offline check and fmt
pass. This frame driver is a preparation for the real output owner; it
currently takes an existing mode blob ID and host, and the owner drives
wakeup/dispatch/timeout calls. Physical display and live Wayland are not
verified.

## Stage 39 — Native Toolkit output timers and callback runtime

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/backend/drm/drm_output.cpp (armWakeup, timer ownership, onPageFlip, onFlipTimeout) | src/backend/drm/drm_output_runtime.rs | Existing Toolkit native epoll one-shot wakeup and flip timeout; earlier armed wakeup cannot be postponed by new damage, millisecond source wakeup rounding; native token callback dispatches automatically, signals emitted after releasing the driver borrow, reentrant requests drained after render snapshot, disable/drop cancel both timers and retire kernel cookies. Weak host references avoid event callback ownership cycles. |
| tests/drm_output_test.cpp (timer and callback lifecycle) | tests/drm_framebuffer.rs | Real monotonic clock and native epoll timers, native test event records (no GPU): automatic wakeup/completion and idle, lost-event timeout, reentrant host/signal requests, disable/drop and stale cookie. |

Validation: 412 locked tests pass (4 new); locked offline check and fmt
pass. The runtime now drives the frame scheduler without manual timer calls.
Actual mode blob ownership, output renderer/swap and Wayland integration remain.

## Stage 40 — Native DRM mode property ownership

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/backend/drm/drm_output.cpp (createModeBlob, destroyModeBlob, enable/disable/resume) | src/backend/drm/drm_output_frames.rs; scanout_controller.rs | Native typed drm-rs Mode converted to full 68-byte DRM ABI with native endianness, raw flags/type and name bytes preserved. Existing importer property-blob RAII owns the native kernel ID; destroy before retry/recreation, on disable (even for inactive session) and Drop. Retained-buffer resume uses the fresh mode ID; draw host receives exact ID for scanout validation. Borrowed-ID constructor does not take ownership. |
| tests/drm_output_test.cpp (mode lifecycle) | tests/drm_framebuffer.rs | Exact byte ABI, KMS MODE_ID writes, active enable idempotence, inactive disable/retained resume and Drop; failed create prevents drawing and failed draw retry destroys old blob before new allocation. Recording KMS only; actual successful ioctl requires DRM hardware. |

Validation: 414 locked tests pass (2 new); locked offline check and fmt
pass. Native renderer target lifecycle, configuration transactions and actual
Wayland integration remain.

## Stage 41 — Native GBM output surface and composited buffer transfer

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/backend/drm/drm_output.cpp (createSurface, acquireComposited) | src/backend/drm/gbm_surface.rs; composited_buffer.rs | Actual pinned GBM crate reexported by Smithay: original SCANOUT+RENDERING flags, forced/foreign linear preference, foreign retry without linear, explicit selected-primary modifiers (raw values preserved), RENDERING-only then zero flags. Surface retains the original GBM/DRM fd owner; typed locked front BO retains both the native surface and exact descriptor until submitted frame retirement. Native acquire after one successful EGL swap, direct native FB registration or foreign DMA-BUF import, then only source-supported bounded 32-bit CPU copy with GPU finish before map. Cache preserves old FB on failed copy; no extra full-frame staging allocation. |
| tests/drm_output_test.cpp (allocation and transfer paths), tests/drm_framebuffer.rs | gbm_surface.rs module tests and drm_framebuffer.rs | Six regressions exercise source fallback order, forced linear, exact modifier payload, direct/foreign ownership and CPU fallback, no oversized/unsupported copy, failure state reset and reuse. Allocation/transfer recording tests; actual GBM success and EGL window swap require native DRM hardware. |

Validation: 420 locked tests pass (6 new); check and fmt pass. The real
GBM surface and framebuffer acquisition path is present, but safe EGL
swap pairing, real EGL target/renderer and scene integration remain.

## Stage 42 — Native EGL contexts, targets, damage lifetime and swap pairing

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/render/egl_context.cpp/.h | src/render/egl_context.rs | Pinned khronos-egl 6.0.0 dynamic system EGL and glow 0.16.0 GLES dispatch (both actually used). Source GBM platform EXT / surfaceless Mesa platform, display refcount and exact EGLConfig visual/alpha selection, ES2 or configless ES3/ES2 alternate HDR targets, scoped previous draw/read/context restoration, pbuffer retirement and exact extension token matching. GBM device/window leases, target-before-native destruction and current target detachment ensure safe native lifetime. Smithay EGL's automatic surface recreation and different configuration policy are not substituted. |
| src/render/egl_render_target.cpp/.h | src/render/egl_render_target.rs | Native pbuffer/window surfaces, exact ten-bit precision test, source buffer-age history, context invalidation, partial-update region in bottom-left EGL coordinates, blur sample coverage distinct from frame damage, KHR/EXT damage swap with renderer-wide disable and ordinary retry on error. Successful GBM swap yields a single-use acquire/discard token; forgotten tokens cannot trigger another swap. |
| Native EGL and target damage regressions | tests/egl_context.rs; egl_render_target.rs module tests | Nine tests, including Mesa software real surfaceless contexts, exact alpha and RGBA pixels, shared display lifetime, scoped restoration, current-target drop, native pbuffer swap, exact damage/repair/partial coordinates and fallback state. Actual DRM GBM window, configless HDR config and hardware swap require a device. |

Validation: 429 locked tests pass (9 new), fmt/check pass; software Mesa
real EGL/GLES pixels verified. Native drawer/shaders, color managed working
space, scene/Wayland integration remain.

## Stage 43 — Original native GLSL programs and GL texture uploader

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/render/gl_program.cpp/.h | src/render/gl_program.rs | Native glow compile/link and cleanup, original fixed position/texture locations 0/1, cached uniform/attribute hits and misses, actual fragment highp query, byte-identical embedded GLSL combined in original order for clipped/managed layers. Owning EGL context selected for retirement. |
| src/render/gl_texture.cpp/.h | src/render/gl_texture.rs; texture.rs | Typed native GL texture ownership and source metadata, thread-local weak usage registry (original size classes, label grouping, mipmapped bytes and imported split); original RGBA/BGRA/raw packed 10-bit uploads, ES3/EXT row length or scratch repack, clipped damage with <=16 rectangles or bounding box, invalidated mipmaps; checked byte spans and source-required safe unpack state. Wrong-context/external textures are not uploaded. |
| Native Mesa GLES regression tests | tests/gl_program_texture.rs | Eight tests: original color/texture/crossfade/managed/resolve GLSL compile and native color draw/clip overflow pixels, failed compile and owner retirement, padded stride and repack exact texture reads, damage/mipmap reset/bounding box, usage/retirement, packed 10-bit raw layout, safe stale unpack state. External shader tested if supported by Mesa. |

Validation: 437 locked tests pass (8 new), locked offline check and fmt
pass; actual Mesa software GLES compilation/draw/upload/readback verified.
EGLImage DMA-BUF imports, native render pass and complete EglRenderer scene
draw/effects remain.

## Stage 44 — Actual native SDR scene renderer and GBM frame handoff

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/render/egl_renderer.cpp/.h (frame setup, damage, cancel/end) | src/render/egl_renderer.rs | Actual native EGL target ownership, source logical/native viewport offset, rotation/scale, physical repaint and logical clip, original begin/prepare/cancel/end state. Mandatory original shaders and optional external program, renderer-wide swap fallback, concrete GBM frame end followed by the safe swap token acquisition. Native GLES context and streaming vertex/index buffers, not a new scene. Managed/HDR paths explicitly fail until their working framebuffer and resolve are ported. |
| src/render/egl_renderer_draw.cpp (SDR) | src/render/egl_renderer_draw.rs; gl_render_pass.rs | Source rectangle/quad geometry, premultiplied solid colors, exact rounded (incl. excluded) clips and outline uniforms/caching, texture content rectangle/inversion/mapped pixel alignment, 16-quad batches, indexed grid, crossfade, BGR/XRGB alpha and opaque dimming blend semantics. Actual original shaders from stage 43. |
| Native Mesa pixels | tests/egl_renderer.rs | Six real GLES tests: all rotations and offsets, actual existing Scene color-node traversal plus blending/round clip/overflow, mapped BGR texture and dimming, indexed grid/crossfade, missing age complete repaint and cancel, tagged/HDR failure instead of wrong colors. |

Validation: 443 locked tests pass (6 new); locked offline check and fmt pass.
Native Mesa SDR output verified. Nested capture/offscreen, full managed
color, backdrop/shadow effects, SHM/DMA-BUF import integration, physical
GBM/KMS and live Wayland remain.

## Stage 45 — Original native offscreen render passes and capture

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/render/gl_render_pass.cpp/.h (ScopedGlState, RendererState, Framebuffer, captureTexture, snapshot, captureImage, readBack, renderToImage, render, mipmaps) | src/render/gl_render_pass.rs | Actual GLES FBO allocation and per-depth cache; save/restore framebuffer/read FBO, viewport, scissor and owning EGL binding, clear transfer PBO bindings, scoped original renderer context/scale/color/presentation/capture/backdrop/paint state. Native SDR capture plus source letterbox/rotation, inverted snapshot, exact Toolkit Bitmap top-down conversion, delayed GLES3 pixel-pack buffer collection cached across sessions. Fractional offscreen allocation/texture reuse, clipped partial repaint, native backdrop source stack, content pixels and mipmap invalidation/LOD. Managed color and DMA-BUF capture remain explicitly unavailable. |
| src/render/egl_renderer.cpp (captureFrame, captureImage, Later, renderToImage/Texture) | src/render/gl_render_pass.rs EglRenderer methods | Source public frame/image/offscreen entry points use the actual active native renderer, not a test-only renderer. Native RAII restoration including unwinding paint. |
| tests/capture_pixel_test.cpp; tests/damage_pixel_test.cpp | tests/egl_renderer.rs | Six native Mesa regression cases including original IndependentTargetAndRepeatedFrames (20 captures), NativeLetterboxAndTransform (four rotations), AReadbackCollectedLaterMatchesTheWaitingCapture, PartialFramesMatchCompleteCaptureAcrossScaleAndRotation (192 real pixel comparisons: four scales, four rotations, 12 frames, hide/show); fractional reuse/partial/mipmap, nested capture and unwind. |

Validation: 449 locked tests pass (6 new), fmt/check pass. Real source
capture and scene damage pixels match on software Mesa; no hardware buffer
age or live Wayland claim. EGLImage DMA-BUF capture/import, managed HDR,
backdrop/shadow effects and GPU sync remain.

## Stage 46 — Actual guarded Wayland SHM-to-GLES texture path

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/compositor/surface.cpp (updateTexture), src/render/egl_renderer.cpp (create/updateTexture), src/render/gl_texture.cpp (uploadPixels) | Existing SurfaceHierarchy/texture_upload.rs; egl_renderer.rs TextureUploader; gl_texture.rs | Existing sealed SHM buffer and original one SIGBUS guard now feed the actual native EGL renderer. Checked raw pointer/stride/span remain within access and copy claim; aligned/tight native GLES upload calls use the exact GLES ABI directly, never construct Rust slices into concurrently writable client mapping. Repack uses original native memcpy into owned scratch, ordinary owned pixels still use glow; same clipped damage, row length, mipmap invalidation and existing release/retirement. No duplicate SHM state/handler or full-frame copy for direct upload. |
| tests/surface_test.cpp (texture lifetime), tests/damage_pixel_test.cpp | tests/surface_texture.rs | Three new real Mesa+memfd tests: padded and odd stride/offset create, original partial byte update preserving exact texture identity and release, detach clears scene; real truncated mapping in both paths faults via original guard and discards native texture; 48 real filtered-texture partial vs full capture comparisons across four fractional scales, underlying SurfaceHierarchy and native renderer. |

Validation: 452 locked tests pass (3 new); fmt/check pass. Actual guarded
SHM-to-GLES and source filtered damage verified on Mesa. Protocol wire
roles, EGLImage DMA-BUF imports, hardware scanout, managed HDR and effects
remain.

## Stage 47 — Native EGL explicit synchronization

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/render/egl_fence.cpp/.h | src/render/egl_fence.rs; egl_context.rs; egl_renderer.rs | Source EGL_KHR_fence_sync + EGL_ANDROID_native_fence_sync capability gate and all four native KHR/ANDROID function pointers. Scoped sync destruction, Linux SyncFence duplicate ownership transferred only on successful EGL create, GPU server wait inside active frame, original bounded CPU fallback outside frame or on failed import, flush then native fence fd export. Actual EglRenderer wait_fence/create_release_fence entry points. |
| Native Mesa and recording EGL entry points | egl_fence.rs tests | Three regressions: actual native extension gate and real CPU poll fallback, duplicate fd/source ownership and failed native create, exported owned descriptor with exact single sync destruction. Recording callbacks use real Linux fds; successful hardware sync_file import/export is **not** claimed without supported GPU. |

Validation: 455 locked tests pass (3 new), locked offline check and fmt
pass. GPU timer, EGLImage DMA-BUF importer, managed color and actual
DRM/Wayland integration remain.

## Stage 48 — Original native GPU timer and submitted-frame timestamp

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/render/gpu_timer.cpp/.h | src/render/gpu_timer.rs; egl_renderer.rs | Source GLES3 + GL_EXT_disjoint_timer_query capability gate and exact four EXT entry points, pooled query names returned on mark drop (including in-flight), native readiness before result, disjoint rejection and GPU timestamp mapped to actual Linux monotonic nanoseconds. Last pool owner retires native query names in their owning context. Actual markDrawn/drawnAt/marksDrawn renderer methods. |
| src/backend/drm/drm_output.cpp (drawnMark, finishFlip) | src/backend/drm/drm_output_frames.rs; submitted_frame.rs | Prepared/queued/pending frame retains actual unique GPU mark, resolves it once before scheduler draw accounting at the matched flip, then existing timestamp/fence fallback; direct/failed/retired mark drops return query to pool. No fake timestamp on unsupported hardware. |
| GPU timer regression coverage | gpu_timer.rs; tests/egl_renderer.rs | Five tests: signed clock calibration, recording readiness/disjoint/pool reclamation, exact submitted-frame one-time resolution, native Mesa extension/conditional query and actual renderer active-frame gating. |

Validation: 460 locked tests pass (5 new), fmt/check pass. Successful
hardware-native timing not claimed. Actual EGLImage DMA-BUF importer and
managed HDR, effects, live Wayland remain.

## Stage 49 — Native EGLImage DMA-BUF importer and capability metadata

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/render/egl_dmabuf_importer.cpp/.h | src/render/egl_dmabuf_importer.rs; egl_context.rs; gl_texture.rs | Native EGL_EXT_image_dma_buf_import gate, exact scanout fstat and preferred EGL render-node device ID, source implicit four RGB formats or actual two-pass format/modifier queries (including external-only, unknown FourCC and raw 64-bit modifiers). Exact explicit/implicit EGLImage per-plane attribute ABI up to four planes, including nonconsecutive plane 3 keys. Caller retains descriptors; EGL image RAII, actual external OES texture sampling and source alpha/y-invert/named-RGB metadata, EGLImage destroyed before GL texture name. Existing DmaBufDevice connected to actual EglRenderer and DmaBufBuffer ownership. |
| Native and recording format/image regressions | egl_dmabuf_importer.rs tests | Four tests: exact four-plane/raw modifier attribute arrays, modifier query/fallback/alpha policy, real Mesa impossible-format import rejection preserving borrowed descriptors and dropping transferred protocol fds, real **GL-backed** EGLImage external texture retains storage after source name deletion and draws exact red pixels. |

Validation: 464 locked tests pass (4 new), fmt/check pass. Native EGLImage
external sampling verified on Mesa using ordinary GL storage, **not** a
physical DMA-BUF. Actual hardware DMA-BUF import, capture-to-DMA-BUF,
managed HDR and live protocol integration remain.

## Stage 50 — Original HDR absolute-light CPU and managed GLES frame pipeline

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/render/hdr_color.h; gl_hdr_color.h | src/render/hdr_color.rs; gl_hdr_color.rs | Source absolute BT.2020 math (100 nits/unit), exact named primaries matrices, sRGB/PQ/linear/scRGB/HLG/gamma/BT1886 decoding, HLG scene luminance, source peak shoulder and gamut/resolve. Original managed shader composition and uniform descriptions; native RGBA16F framebuffer cache with original previous-output guarantee/three spare and 128 MiB cap, exact physical scissor resolve and encoded output gains. |
| src/render/egl_renderer.cpp/.h; egl_renderer_draw.cpp | egl_renderer.rs; egl_renderer_draw.rs | Source actual managed capability gate (ES3, float/half-float and highp), HDR output probe restoring split framebuffer/texture bindings, actual 10-bit framebuffer and valid luminance required for PQ; managed solid, layer decode, external and crossfade, premultiplied FP16 blending, native working/resolve lifecycle, encoded tint, retained texture encoding compatibility. Original last-target context retirement and release. |
| tests/hdr_color_pipeline_test.cpp | tests/hdr_color_pipeline.rs | All seven original CPU/native cases ported (HLG anchors, named primaries/transfers, no double tone-map; actual FP16 10 vectors × 2 destination policies, clipped resolve, three-output cache, split binding restoration), plus native last-target release. Actual Mesa managed FP16 available in the tested run. |

Validation: 472 locked tests pass (8 new), fmt/check pass. FP16 working light
and SDR resolve verified with actual Mesa; source PQ layer math tested
inside working FBO, no PQ signal sent to an 8-bit pbuffer. Actual hardware
HDR output, managed capture/offscreen, EGLImage capture and effects remain.

## Stage 51 — Managed offscreen, HDR-to-SDR capture and transition texture

| Original | Rust | Coverage and remaining work |
|---|---|---|
| src/render/gl_render_pass.cpp (captureTexture, captureImage/readBack, renderToImage, render) | src/render/gl_render_pass.rs | Original managed capture selects RGBA16F absolute-light source, changes only the scoped capture context to SDR and resolves through real source GLSL into encoded sRGB texture; same synchronous/PBO readback path. Managed fractional offscreen targets retain workingColor/white/peak, reject incompatible retained texture encodings and reuse compatible FP16 allocations. Managed renderToImage uses source unrotated scale-one capture. |
| src/render/egl_renderer.cpp (captureTransitionTexture) | gl_render_pass.rs | Source unrotated texture size from native content rect, omit letterbox margins and force SDR managed capture; temporary frame geometry anchor and failure/clip/current restoration, no PQ output to 8-bit display. Actual encoded texture sampled in another native frame. |
| tests/capture_pixel_test.cpp (PqSceneResolvesToSrgbWithoutChangingTheDisplay) | tests/hdr_color_pipeline.rs | Three additional actual Mesa FP16 tests: original low/high PQ and ordinary SDR gray capture pixels, PBO equality and untouched red display; managed offscreen retained working light and SDR capture; unrotated transition snapshot, restored anchor/context, exact decoded color within one UNORM code. |

Validation: 475 locked tests pass (3 new), fmt/check pass. Actual managed
capture and offscreen FP16 on Mesa verified. Hardware DMA-BUF capture,
physical HDR output and backdrop/shadow effects remain.

## Stage 52 — Native GPU output-frame copy for SDR capture

Original EglRenderer::copyOutputFrame (egl_renderer.cpp): exact active
capture, SDR, GLES3 and matching native size gates; reject the same FBO,
blit the already rendered output into the destination with native GLES
nearest framebuffer copy, preserve scissor and restore destination
bindings. No repeated scene painting. Ported the original
CapturePixels.ACopiedOutputFrameMatchesThePaintedCapture: four real Mesa
rotations with letterbox, copied pixels equal painted capture and wrong
size/outside-capture rejected.

Validation: 476 locked tests pass (1 new), fmt/check pass. DMA-BUF capture
and backdrop/shadow remain.

## Stage 53 — Native EGLImage/DMA-BUF capture and GBM capability probe

Original EglRenderer::captureDmaBufFormats/captureToDmaBuf and
GlRenderPass::captureToImage: cache only the two original RGB formats
whose explicit LINEAR or implicit RENDERING|LINEAR GBM BO really imports
and attaches to a complete native GLES framebuffer. Reuse Smithay's
typed GBM allocation and DRM render-node lookup, original implicit
modifier and main-device fallback, preserve split FBO/texture bindings.
Check active frame, matching size and advertised modifier; import a
borrowed-plane EGLImage, render the SDR (including FP16-managed resolve)
capture into its GL_TEXTURE_2D top-down with Copy blending; flush and
check the final GPU write. All names and image ownership retired in order.

Native software test uses a real GL-backed EGLImage (not a DMA-BUF) and
compares every byte to CPU readback across four rotations, letterbox,
alpha replacement, SDR/managed capture and restored presentation/GL
state. Surfaceless software correctly advertises no GBM formats and
rejects captures. Original four hardware tests ported together as
`capture_dmabuf_gbm_source_cases` (opt-in ignored test, requires
`CUTEFISH_TEST_DRM_DEVICE`); actual GBM import and hardware capture
remain unverified without a DRM node.

Validation: 477 locked tests pass (1 new software test), 1 explicit
hardware-only test ignored, fmt/check pass.

## Stage 54 — Native separable Gaussian and drop-shadow effect

Original gaussian_kernel.cpp and drop_shadow.cpp: exact normalized
discrete weights, paired bilinear taps and texel-center clamp; original
blur shader (not a new GPU renderer). Optional shader initialization;
draw the caster into the native offscreen pass at scale one with no
caller's clip, share halved levels for lobes over sigma eight, use
horizontal/vertical three-sigma blur, scale by the lobe offset/opacity,
SourceOver combine, subtract original caster with ZERO/ONE_MINUS_SRC_ALPHA.
Reuse the existing GLES buffer/program/texture/FBO owners. Renderer
exposes source renderShadow contract, restoring clip, scale and native
output state, returns null outside an active frame or missing shader.

Native Mesa tests port the source wide-lobe Gaussian profile and
symmetry for four sigmas/raster scales, source caller clip/scale
preservation and transparent aperture, plus exact zero-sigma offset,
overlapping opacity and single Gaussian kernel reconstruction. Decoration
nine-slice geometry, silhouette masks, shadow cache and WM integration
are separate original modules still pending.

Validation: 481 locked tests pass (4 new), one hardware-only test remains
ignored; fmt/check pass.

## Stage 55 — Decoration raster, shape masks and shadow geometry/cache

Source shape_mask.cpp mapped to Toolkit Path, BitmapPainter, SHA-1 and
number formatting; exact field/key order and device-pixel transform,
RGBA premultiplied coverage and physical stroke band composed with the
original DestinationOut/DestinationIn operations. The original custom
4x4 decoration supersampler (not replaced with generic AA) uses Toolkit
bitmap storage, solid-pixel fast path, source continuous/circular
corner extents, per-corner choice and premultiplied blend. Native Toolkit
uses tiny-skia/kurbo rather than Skia; byte-identical arbitrary
curved-mask/outline rasterization across the two engines is not claimed.

Original Decoration ShadowGeometry: validated size/radius/lobes,
offset margins, canonical stretch runs/silhouette, nine source/target
rects, key including corner mode/scale/style, exact logical-to-physical
lobes, native GPU rounded caster or uploaded cropped silhouette mask;
draw source nine slices with aligned body edges, stretched slices split
at body boundaries. Renderer base cache source 16-entry texture-set LRU
with short-lived Rc ownership, cache miss count and actual native texture
retirement before releaseTarget; no second texture pool.
Source tests ported: tiny/large tiling, margins/scale/radius, silhouette
runs, scaled lobes, resize/cache reuse, native per-pixel slice comparison
at both scales and tiny sizes, stretched shadow, eviction/release, corner
and arrow apertures; original decoration continuous raster test.
The pinned Toolkit lacks boolean path union; arrow test uses equivalent
winding-union coverage; arbitrary path boolean parity is separate.

Validation: 491 locked tests pass (10 new), one hardware-only test
ignored; fmt/check pass. Window manager shadow controller and visual
integration remain pending. Native backdrop capture/cache/glass next.

## Stage 56 — Native multi-layer backdrop capture

Original BackdropFilter::blitReduced/captureBackdrop source submodule:
GLES3 framebuffer blit for contained unturned first source (nearest or
linear reduction), native framebuffer-copy fallback for rotation,
RGB-specific opaque framebuffer textures and RGBA transparent captures,
correct upright rotation and source composition. Nested unturned
offscreen sources sample their existing GL texture and contentPixels,
not a second GPU copy. Retain the same native name and TextureState
through Rc in a scoped BackdropSource (exact one EGLImage/GL retirement,
no duplicate texture allocation/accounting); source partial redo copies
the texel region plus linear sampling margin, keeps surrounding texels.
Existing offscreen/GL state guards restore the caller. Encoded SDR
only as in original backdrop draw.

Native Mesa tests: every rotation and both RGBA/RGB pbuffer formats,
nested transparent layer over opaque output, exact retained partial
capture pixels outside the sampled region. Capture is a prerequisite for
the remaining original BackdropFilter scratch/kept/mask cache,
separable Gaussian, glass material and aura draw; no claim that
production background blur/glass is complete.

Validation: 494 locked tests pass (3 new), one hardware-only ignored;
fmt/check pass.

## Stage 57 — Original native BackdropFilter, single lens and kept blur

Ported remaining BackdropFilter initialization and regular single-lens
draw: original optional native GLSL blur, clipped mask and glass programs;
exact visible coverage, support halo, fractional capture sizing, source
quality/sigma, opaque 8x8 bypass, previous-frame blur retention by scope
and owner, partial redo of the filter/capture with source texel margins.
Native separable Gaussian passes use the existing capture/FBO/texture
owners and physical texel clamp. Final source plain blur, fill blend,
rounded/shaped mask and glass material uniforms, lens refraction, lighting
and rim use the original GLSL. Renderer geometry clips/raster scale,
scissor and frame state restored; encoded SDR only. Multi-item frost/aura
draw still pending.

Source eight-size scratch and mask LRU, kept user association, stale redo,
60-frame aging, size/mask retirement and per-output scope; native
Toolkit MainLoop/Timer single-shot idle retirement (5 seconds, rearm if
frames continued or drawing), with weak filter ownership and scoped EGL
current restoration. Explicit deadline/service available only for hosts
without a MainLoop. Source releaseTarget resets native textures and timer.

Actual Mesa native tests port original Gaussian edge profile, RGB/RGBA,
opaque backdrop + override/refraction, glass softening four sigmas,
parent snapshot and edge/scissor restore, kept and partially redone blur
versus full capture at 1, 1.25, 1.5 scale (plain exact or one-code glass).
Actual Toolkit timer tests verify shared/shown/anonymous/multi-output
retention, resize/mask retirement, ongoing frames, and context restoration
and destruction. No physical GPU or live Wayland claim.

Validation: 503 locked tests pass (9 new), one hardware-only ignored;
fmt/check pass. Next: source items/frost/aura shaders and native tests.

## Stage 58 — Original native multi-region glass, contour aura and frost

Completed BackdropFilter source item draw path: transformed/snapped
device-space items with independent material/opacity/clip/circular
corner choice, shared captured blur and original shader uniforms. Source
up to 24 aura rectangles with contour or joined union, transparent tint,
optional aura-only heavier separable Gaussian at reduced size (halving
prefilter and residual blur), native Frost cache in scratch/kept entries,
invalidated when stale or hidden, original itemsReadAura option. Uses
same native capture, GLSL and clip/geometry/state owners. Integrated
Renderer::draw_background_blur_items, no extra renderer.

Actual Mesa native tests port the four source glass-item cases: contour
aura and floating cards/pill, independent material and clipping, joined
aura without seams, heavier frost with/without item read. Original
rotated-output blur/glass matches upright within two codes, and cached
fractional shape masks/scratch match fresh captures exactly. No physical
GPU/live Wayland claim.

Validation: 509 locked tests pass (6 new), one hardware-only ignored;
fmt/check pass. Original backdrop_filter.cpp/header and native renderer
draw paths are implemented. Remaining integration in actual window
visual nodes, WM, Wayland and shell.

## Stage 59 — WindowVisualNode, WM types, decoration theme and ShadowNode

Original WindowVisualState/Mode and WindowVisualNode: unchanged commits
do not damage; source absolute paint bounds, pixel-aligned client body,
one-shot window-corner override, clip subtree, 200 ms presented modal
dim fade and snap-adjusted exterior/inner physical hairlines. Shaped
outline uses original raster cache key, Toolkit mask/stroke and native
texture cache; no arbitrary Skia raster equality claim. Original
WindowVisualStyle light/dark/accent constants and tiny-window radius.
Source WM window state/type/role/focus/panel/resize enums, edge predicates,
wire labels, center pixel, frame insets reusing Toolkit geometry.

Source Theme metrics and style/palette, per-elevation shadow lobes with
the Toolkit window-control constants, dark/accent/font/colored controls/
continuous corners/reduce transparency state, safely unregisterable
observers, renderer-identity texture ownership and explicit retirement.
Look pack and TextRenderer are still pending their separate source
modules. Source ShadowNode update, hide-before-shrink, revision,
margins/elevation, alpha/surface-origin and native cached shadow
painting are integrated as actual NodeBehavior; the WM WindowShadow
provider/controller still needs the original Window/VisualController.

Nine new tests: exact source type geometry/style, unchanged revision,
native modal fade/clip/one-shot corners, physical hairline at five
scales, snapped shaped-outline cache, theme palette/opaque/observer and
native texture retirement across renderers, shadow visibility/revision,
native Scene shadow tracks move/hide/restore/removal and preserves
translucent interior. No live WM/Wayland claim.

Validation: 518 locked tests pass (9 new), one hardware-only ignored;
fmt/check pass.

## Stage 60 — Original WM placement, snap, exclusive zones and role layers

Source placement.cpp preserved centering (including negative output
origins), dimension clamps, transient parent inset, minimum visibility
and grab constraints, fit adjustments; anchored placement uses original
per-axis anchor/gravity, flip then slide and size clamp. Surface receives
the source PlacementAnchor metadata (direct setter/getter, global
logical coordinates). Source window_snap edge tolerances only where
work area reaches output, side priority, half bounds, minimum size
and valid snapped bounds. Exclusive zones retain opaque caller token
identity without dereferencing pointers; largest reservation per edge,
scope to named output/default primary, yielding maximized case and
oversized fallback. Source stacking layers and role mapping (parent/
transient/window-specific layer exceptions await Window); typed WM
event enum carries SetBounds payload without polymorphic downcast.

Seven locked tests port original offset centering, anchor flip/slide,
minimum visibility/fit, exclusive zone tests, role order/cover,
edge tolerances and half bounds, plus surface placement metadata.
Validation: 525 locked tests pass (7 new), one hardware-only ignored;
fmt/check pass. These are the source WM geometry prerequisites, not a
running WindowManager or a native Wayland protocol session.

## Stage 61 — Original motion, finger tracking, Genie and snap-preview node

Source curved time functions: duration scale, exact cubic Bezier
parameter bisection, Tween slope/velocity and shortened fast starts,
critical/under/overdamped closed-form Spring, retarget preserving
position/velocity and settling spring. Original FingerTrack bounded
sample history, out-of-order timestamps, interpolation/prediction,
velocity recent/release least-squares and stopped assumptions.
Original minimize-effect enum and Genie: canonical coordinates at all
four dock sides, rise/clip/envelope, funnel/slide/squeeze, bounded and
reused mesh storage and reverse restore. Native GL texture-grid
rendering uses the original renderer, no new effect shader or engine.
Source SnapPreviewNode: exact inset, centered size and opacity entrance,
native animated rounded fill/hairlines, same monotonic epoch as output
scheduler; capture does not start an entrance, no input hit.

21 added tests: source motion velocity and trajectory, retarget,
under/overdamped, tween curves/fast start, finger interpolation and release;
Genie endpoint, mesh cap, envelope, rise, path/restore/left dock and shadow
geometry; actual Mesa texture grid pixels at window and icon endpoints
and capture-safe snap preview entrance. No WM/Wayland runtime claim.

Validation: 546 locked tests pass (21 new), one hardware-only ignored;
fmt/check pass.

## Stage 62 — Original WindowAnimation with native renderer snapshots

Ported the original WindowAnimation timing/state and render modules:
open/close/minimize/restore/bounds/drag curves, first presented step and
late frame correction, waiting for resized content, interruption and
launchpad close/open handoff, anchored presentation scale, current
genie rise/dock movement and layer crossing, hold/release, export
preview then exact landing image, retire frozen snapshots. Source
snapshot coverage, texture reusability/working color and output checks,
partial damage, one-in-eight refresh/direct drawing, alternate
blur-suppressed stash, live backdrop redraw, old/new crossfade and
exterior radius morph, window outline/body/presented transform and
blur items, launchpad lower-sibling per-output cache and occlusion
policy. Existing renderer native nested render, image readback,
trilinear/mipmap and source GLSL/grid/crossfade exposed also through
object-safe Renderer, no competing renderer. Source presentation
participant ownership transferred safely through nested passes; native
offscreen guards retain context and restore outline/blur/reveal flags.

The source whole-device-pixel snapshot move and fractional-move tests
exposed a generic damage-track viewport-origin invalidation conflict.
Only a proven same-sized whole-device-pixel local texture move without
backdrop reads rebases local damage history; fractional phase/scale
changes force recapture instead of the direct-update shortcut. This
preserves the original stated/tested behavior and retains ordinary output
viewport invalidation.

21 added source tests: visibility/area/Genie/time curves, frame lead-in,
sampled position/opacity and presentation scale, retained/partial/dirty
snapshot and phase rules, sparse refresh, capture sharing/promotion and
other-output skipping, interrupted close/handoff and content wait,
minimize preview/landing/hold, source crossfade, launchpad underlay,
blur-suppression/direct/live backdrop, presentation participant
retention and unsupported renderer fallback. Actual Mesa tests draw
window snapshots, Genie and landing thumbnail, and compare actual
settled direct backdrop against native nested snapshot pixels. Remaining
original WindowAnimation/WM test vectors will be extended as their
WindowManager, surface events and host are ported; no live session claim.

Validation: 567 locked tests pass (21 new), one hardware-only ignored;
fmt/check pass.

## Next work

1. Port native output presentation/visibility and scanout controller; extend SurfaceObserver dispatch alongside the original metadata/protocol modules.
   Bind ContentProducer to actual compositor updateTextures and Surface state,
   then integrate real renderer and Wayland resources.
2. Port PanelTexture's host/texture and damage behavior using real GPUI and
   EGL/GLES tests. Preserve one batch per output frame, resizing within
   frameStarting, toolkit frame callbacks and exact capture tests.
3. Port low-level core/display/input/renderer/Wayland/window-manager modules
   in dependency order. Continue through the original shell components,
   session/auth, backend and native integration tests. Use source inventory,
   not a percentage estimate, to track every source.
4. Keep native WGPU-to-EGLImage path and Vulkan DMA-BUF path separate; a
   real DRM render node and valid external-memory/modifier/fence support are
   needed before claiming native Vulkan buffer sharing.

Source inventory includes all original `src/`, `tests/` and `protocols/`
files. The actual original build scripts and assets remain in the source
repository at the pinned commit; port them when their modules are integrated.


## Stage 63 — Original immediate Surface window metadata

| Source | Rust | Status |
|---|---|---|
| src/compositor/surface.h/.cpp (WindowLevel, ResizeAnchor, setters and notifyWindowHintsChanged) | src/compositor/surface.rs; src/compositor/sub_surface.rs | Original defaults and immediate state for skip taskbar, normal/floating/above-dock level, always-on-top, resize anchor, server resize, restore id and size, requested global position, body shape, casts shadow, shadow opacity, opacity and fullscreen bars. Source change guards and independent observer events, including distinguishing absent bars from present zero height; no pending-commit dependency; silent original setters remain silent. Registered observers are dispatched synchronously with source-order membership checks and may remove later registrations. Existing Toolkit Path reused. |
| tests/surface_test.cpp (metadata and SurfaceObserver contracts) | tests/surface_observer.rs | Three direct regression tests for immediate setters/defaults, fullscreen bars semantics and removal during dispatch. |

Blur/region/glass pending-state metadata, menu metadata, Window and its visual
controller, and protocol bindings are separate remaining work. These hints
are not incorrectly applied directly to the SurfaceNode: the original Window
visual controller consumes them.

## Stage 64 — Committed Surface backdrop metadata and source scene binding

| Source | Rust | Status |
|---|---|---|
| src/compositor/surface.h/.cpp (pending blur, region, shape, glass, below-subsurface and content glass; applyBackgroundBlurRegion; applyCachedState; setPosition) | src/compositor/surface.rs; src/compositor/sub_surface.rs | Original persistent BasicState snapshot across pending/cached/current, including held fences and synchronized children. Region preserves raw client extent, reclips to committed content every time, builds Winding mask only for 2–256 normalized rectangles. Item bounds union room and visible clipped items at request time (threshold 0.001), expand by pending aura spread; preserve item list even when invisible. Original rectangle setter clears region/items but not shape/material. Background shape clipped on read except enabled glass (keeps full lens); subsurface shape clips independently and its actual node rectangle is intersected with content. Below-surface fill and content glass are separate states. Committed geometry/material reaches the existing SurfaceNode before observer callbacks and on movement. |
| src/ui/path.cpp (Path::intersected, SkPathOp) | src/compositor/surface.rs (clipped_blur_shape) | Existing Toolkit Kurbo 0.13.2 verbs retained, exact source inclusive control-point-rectangle early return, fills close implicit subpaths. Pinned pure Rust linesweeper 0.5.0 (MIT OR Apache-2.0) does Bezier-preserving intersection rather than a custom clipper or polygon flattening; reuses already locked kurbo/polycool, adds rustc-hash. Expected filled geometry and curve preservation tested, not claimed to reproduce Skia's exact internal verb ordering or every pathological numerical case. Source failure returns empty path. |
| tests/surface_test.cpp; tests/surface_blur_protocol_test.cpp (model contracts) | tests/surface_scene.rs; tests/backdrop_filter.rs | Eight added tests: exact persistent blur fixture; clipped region growth/shrink and 256/257 cap; original cubic/clip/glass fixture; holes and implicit closure; room/items and request ordering; independent subsurface/content state and real node clipping; held/synchronized commits; native actual SHM upload and EGL render of disjoint blur bands with untouched gap and commit/unset pixel equivalence. Protocol validation/transport is separate remaining work. |

Source GLSL and existing native compositor renderer unchanged. Only Mesa
software EGL is verified, not live Wayland or KMS.

## Stage 65 — MenuModel and immediate surface menu metadata

| Source | Rust | Status |
|---|---|---|
| src/compositor/menu_model.h | src/compositor/menu_model.rs | Original item id/parent, separator, label, visibility, shared bitmap, shortcut, toggle/role, children and loaded state; GtkMenuAddress and exact underscore mnemonic stripping. MenuModel trait preserves refresh/prepare/opened/closed/activate and aboutToShow ordering. Safe owned item snapshots avoid dangling across resource changes, shared Bitmap stays owned. Reuse Toolkit Signal for original three event channels; no new signal implementation. |
| src/compositor/surface.h/.cpp (addMenuSource, setMenuAddress, removeMenuSource, updateMenuAddress, setGtkMenuAddress, setMainMenu, setDockMenu, notifyMenuChanged) | src/compositor/surface.rs; src/compositor/sub_surface.rs | Monotonic per-surface source ids with latest complete (both service and object path nonempty) source winning; removal/incomplete updates cause immediate fallback without commit. GTK and direct main/dock models independently retained, model pointer identity guard via Rc::ptr_eq, synchronous ordered observer callbacks with membership/lifetime checks. No duplicated DBus naming logic. Direct menu priority is consumed by later Window/menubar, not by erasing the original menu address. |
| tests/menu_model.rs | tests/menu_model.rs | Five added regression tests for source defaults/mnemonics, aboutToShow order, actual Toolkit signal subscriptions, latest-complete-source policy/id stability, direct shared model lifetime/identity and independent GTK/main/dock, observer removal during dispatch. |

Actual org.gtk.Menus/Actions and DBusMenu fetching, native main-menu Wayland
objects and shell presentation remain separate work.

## Stage 66 — ScreenTransitionNode and SlideOutNode

| Source | Rust | Status |
|---|---|---|
| src/scene/screen_transition_node.h/.cpp | src/scene/screen_transition_node.rs | Source held outgoing frame, readiness/deadline and per-output incoming capture once, failed-capture fallback and no repeated failing capture, old/new 20-degree swing with 250ms FastOutLinearIn and correct cover rectangle/center transform, black mask only when held/with incoming, stop keeps held frame, finish and resource retirement. Original output selection, input exclusion and subtree state via actual NodeBehavior; source capture does not start or copy transition. Shared cubic-bezier motion solver (exact endpoints and tested curve) and existing native render-to-texture/GLES transform, no new renderer. |
| src/scene/slide_out_node.h/.cpp; DeskSwitchNode::Frames contract | src/scene/slide_out_node.rs; src/scene/animation_types.rs | Original per-output window-only owned snapshots, left/right full offscreen travel, quadratic elapsed offset, duration scale with 1ms lower bound, simultaneous slides, source capture does not retire them, normal frame retires expired snapshots; finishRetiring and releaseRenderResources immediately clear. Shared output-keyed DeskFrames ownership for upcoming desk strip. |
| tests/screen_transition_node_test.cpp; slide-out original behavioral vectors | tests/screen_transitions.rs | Eight added tests: held mask and capture/ready/timeout, per-output capture/failure/stop, original curve/geometry/endpoints, one-shot capture and lifetime, quadratic travel/output scoping/overlapping/removal; actual EGL/Mesa 180° held frame orientation, native snapshot fade pixels and transparent window slide pixels. |

Native capture/animation tested on Mesa software. Actual display-manager
rotation trigger and desks controller integration remain separate work.

## Stage 67 — Overview spread layout

| Source | Rust | Status |
|---|---|---|
| src/wm/overview/overview_layout.h/.cpp | src/wm/overview/overview_layout.rs | Original stable vertical row distribution, horizontal source order, area-based quarter-power boost, scale choice with source tolerance, centered placement capped at original size, iterative five-anchor gap growth and device-pixel edge snapping. Uses Toolkit geometry; no different layout algorithm. |
| tests/overview_layout_test.cpp | tests/overview_layout.rs; tests/fixtures/overview_layout_cpp.tsv; tests/fixtures/overview_layout_oracle.cpp | Eight tests: original no-window, fit/order, vertical, overlapping/maximized, small-window growth, determinism, and all 300 seeded source random layouts at 1/1.25/1.5/2x. Built pinned C++ source e6f5c43 with original Toolkit ffbc7e7 (GNU g++ 14.2); Rust matches **all 2,281 rectangle x/y/width/height in exact snapped device pixels**, and original containment/aspect/gap checks. Fixture generator included solely for reproducing the original oracle; no C++ runtime or dependency in the Rust compositor. |

Overview controller and scene node are separate remaining work.

## Stage 68 — Resize handle geometry and cursor shape

| Source | Rust | Status |
|---|---|---|
| src/wm/resize_handles.h/.cpp (resizeEdgeFor and geometry portion of serverResizeEdgeAt) | src/wm/resize_handles.rs | Source signed rounded-distance test at pixel center, scaled actual corner extent and nearest center-pixel quadrant for overlapping corner ranges, exact inner edge and mouse/touch outside bounds, corner-only policy without server resize. Reuses existing rounded-shape implementation and original center_pixel. The Window eligibility/modal/visual evaluation remains pending until those original classes are wired. |
| src/input/cursor_shape.h; src/wm/resize_cursor.h | src/input/cursor_shape.rs; src/wm/resize_cursor.rs | Original ordered semantic CursorShape including internal Hidden and resize-cursor mapping. Input module established, no second seat/protocol implementation. |
| tests/resize_handles.rs | tests/resize_handles.rs | Five tests for original pixel-center border/interior, overlapping ranges, scaled rounded corner vs all-edge, exterior mouse/touch scope and cursor mapping/order. |

Actual server-side resize event dispatch and Wayland cursor-shape transport
remain separate work.

## Stage 69 — Pointer acceleration, input types and keyboard identity

| Source | Rust | Status |
|---|---|---|
| src/input/pointer_acceleration.h/.cpp | src/input/pointer_acceleration.rs | Source ten-curve generic HID table, physical hand-speed calibration, polynomial/tangent/root continuity, exact slider interpolation and 64-point libinput custom profile with DPI on X axis, source udev MOUSE_DPI starred/default decimal prefix. Preserved Apple APSL 2.0 notice and LICENSE.apsl; safe invalid NaN slider/decimal-overflow handling. The standard libinput/Smithay default curve is not equivalent and does not replace the source custom profile. Native backend profile application remains pending. |
| src/input/types.h/.cpp | src/input/types.rs | Original evdev button flag mapping, Linux CLOCK_MONOTONIC timestamp in existing scheduler nanoseconds, XKB modifier serialization/LED bits, keyboard layout/convention and key-repeat defaults, reused Toolkit fuzzy geometry. |
| src/input/keyboard_modifier_layout.h/.cpp | src/input/keyboard_modifier_layout.rs | Original vendor/name token matching for Apple keyboard (including dot separators), kernel swap, QEMU Apple-host rule and aarch64 compile-time default, Toolkit case comparison. |
| tests/pointer_acceleration_test.cpp; tests/keyboard_modifier_layout_test.cpp | tests/input_primitives.rs; tests/fixtures/pointer_acceleration_cpp.tsv; tests/fixtures/pointer_acceleration_oracle.cpp | Eight added tests: original gain/continuity/slider/DPI/interpolation/keyboard cases, typed input flags, and direct original C++ oracle for 325 gains, 150 profile steps and 9,600 custom trajectory points at 25 slider values and six DPI inputs, relative/absolute tolerance 1e-12. |

No physical mouse/keyboard or live Wayland test claimed. The port supplies
the original calculation; future libinput backend uses the actual profile.

## Stage 70 — Native XKB tracker and shared keymap

| Source | Rust | Status |
|---|---|---|
| src/input/xkb_tracker.h/.cpp | src/input/xkb_tracker.rs | Original XKB_CONTEXT_NO_ENVIRONMENT_NAMES default, explicit single-layout parsing (empty variant allowed), strict 1–4 group list, compiled symbol detection of Latin groups and shared immutable native keymap. Real xkbcommon 0.8.0 Rust wrapper, same version already used by Smithay (direct dependency only, no duplicate version); separate physical/delivered state, two-phase prepared state and held key replay, Caps/Num lock carryover and old held lock action completion, group switch preserves modifiers/state. Source effective/base/shifted/Latin/shortcut keysyms incl special keys, Shift/AltGr least-modifier keyStroke, LEDs, serialization, key repeat, locks. One value-only native xkb_keysym_to_lower function not exposed by the wrapper; otherwise safe wrapper methods. Invalid NUL input rejected before wrapper CString conversion. |
| tests/xkb_tracker_test.cpp; source Seat keymap replacement contract | tests/xkb_tracker.rs | 16 tests on actual system libxkbcommon and xkeyboard-config US/DE/RU/UA/FR/Colemak: compile/serialization, real environment ignore (subprocess), group and lock/LED semantics, malformed layouts no mutation, exact keysym/keystroke/Latin shortcut behavior, shared keymap and independently replayed physical/client modifiers, original unlock on release with remapped Caps key. |

Actual Seat/keyboard dispatch and Wayland keyboard fd events remain separate.
No handwritten keymap parser or second XKB engine.

## Stage 71 — KeyTranslator and physical/delivered modifier roles

| Source | Rust | Status |
|---|---|---|
| src/input/key_translator.h/.cpp | src/input/key_translator.rs | Source PC/pass-through and Command convention, in-order held modifiers, stable ordered delivery set, repeat/duplicate and counted delivered-key lifecycle, release stays matched after convention/focus policy changes. Shift/AltGr immediate, Command/Option/Ctrl deferred according to source; terminal app identity and original US fallback shortcut positions, terminal Ctrl+Shift and digit-row rules and suppression of other control characters; Command-binding client policy, drag flush, secondary Control-click retains release identity, reverse PressedShortcut. Shared actual client XkbTracker with short reads; callback can synchronously update native XKB state. Stable kernel evdev subset centralized and reused by input types/XkbTracker. |
| tests/key_translator_test.cpp | tests/key_translator.rs | 14 combined source tests exercise PC, Command/Option/Control, Shift/AltGr, mode changes, terminal/non-Latin shortcuts, command-binding/passthrough, modifier union, mouse/touch press policy, reverse shortcuts and a real shared XKB client state updated by delivery callback with exact timestamps and duplicate suppression. Existing XKB and input primitive tests also rerun. |

Seat, input-device events and actual Wayland client delivery remain
separate; no custom XKB or libinput reimplementation.

## Stage 72 — Input target geometry, session gate and touchpad click

| Source | Rust | Status |
|---|---|---|
| src/input/hit_test.h/.cpp | src/input/hit_test.rs; src/compositor/sub_surface.rs | Original root-local committed hierarchy region and reverse parent-sentinel stack traversal, fractional pointer location preserved after flooring only for region containment, subtraction of absolute node origin (including grabs outside content); actual scene reverse stacking, effective visibility, input-target block/acceptsInput and capture-exclusion checks. Recursion through subsurfaces only from parent, native input-method layer priority over the normal container. SurfaceHierarchy retains weak actual scene-container refs, no second scene. |
| src/input/event_sink.h; src/input/session_gate.h | src/input/event_sink.rs; src/input/session_gate.rs | Original source callback contracts (default unconsumed), restricted input root and optional secure sink; no targeting fallback when restricted and root absent. Seat dispatch and actual lock-screen implementation are separate. |
| src/input/touchpad_click.h/.cpp | src/input/touchpad_click.rs | Original 45mm horizontal and vertical ellipse, 100ms together threshold, resting 500ms/10mm, bottom thumb zone and origin-based palm edges. Exact source policy, not default libinput finger counting, so it remains for the later device integration. |
| tests/input_test.cpp (hit-testing model cases); tests/touchpad_click_test.cpp | tests/input_hit_test.rs; tests/touchpad_click.rs | Nine tests use actual committed SHM/surface and scene hierarchy, cropped/scaled viewport, parent/child stack/input regions, capture/blocked/hidden/noninteractive layers, IME priority and restricted root; original recorded physical contact vectors and ellipse boundary. Actual Seat/client event and hardware touchpad tests remain pending. |

No live desktop/hardware input verification claimed.

## Stage 73 — Pointer constraints model and surface lifetime

| Source | Rust | Status |
|---|---|---|
| src/input/pointer_constraint_delegate.h; src/input/pointer_constraints.h/.cpp | src/input/pointer_constraint_delegate.rs; src/input/pointer_constraints.rs; src/compositor/sub_surface.rs | Source one constraint per surface, single active lock/confine, mapped/hidden/pointer focus/focused root/session gate/drag/shutdown policy and initial effective-region containment. Original persistent/one-shot and duplicate/defunct callback lifecycle, actual synchronous SurfaceHierarchy observer registration/destruction, safe weak protocol delegate IDs instead of raw resource pointers. User-break refuses subsequent capture until click on a constrained surface. Source cursor hint warp in global coordinates when removing/breaking lock; callback may reenter update without retained map borrow. Effective region intersects committed local input; original floor and 1/256 inset, nearest rectangle selected by current point. Seat supplies original read-only context and warp; no independent focus state or fake input stack. Explicit shutdown unregisters, weak expiry is safe if owner drops unexpectedly. |
| tests/pointer_constraints.rs (source model/seat protocol contracts) | tests/pointer_constraints.rs | Six tests on actual mapped SHM surfaces and hierarchy observer, eligibility incl secure gate/same root, persistent break/repermit, precise confinement/input intersection, hint removal/reentrant warp, duplicate/one-shot/surface destruction. |

Live Seat, Wayland pointer-constraint protocol objects and physical pointer
warp delivery remain separate integration work; no live test claimed.

## Stage 74 — Touch device and shortcuts inhibition

| Source | Rust | Status |
|---|---|---|
| src/input/shortcuts_inhibition.h/.cpp | src/input/shortcuts_inhibition.rs | Source single inhibitor per surface, follows keyboard focus rather than pointer, refuses restricted/shutdown sessions; user break only when active and remains disallowed until click on focused inhibitor's root window. Source duplicate refusal, removal without inactive event, active destruction emits inactive. Uses same Seat projection/root helper and actual weak SurfaceHierarchy registrations; no alternate focus state. |
| src/input/touch.h/.cpp; src/input/touch_delegate.h | src/input/touch.rs; src/input/touch_delegate.rs | Original per-client contact id and original target surface, motion relative to current target origin wherever pointer moves, accepted-owner filtering, per-surface count and real observer registration, one cancel ends all points, exact frame pending flag and destruction of one targeted surface cancels entire device session. Delegate ownership and explicit shutdown are safe Rust equivalents of source destruction callback/removal, weak expiry prevents dangling observers. |
| tests/touch_test.cpp; tests/seat_protocol_test.cpp (model contracts) | tests/touch_and_inhibition.rs | Six combined original fixture tests, real committed SHM/scene surfaces and hierarchy observer: contact down/up/motion/frames/cancel/multiple surfaces/subsurface/ownership/destruction, inhibitor focus/gate/break/click/duplicate/shutdown/destroy. |

Seat resource registry and routing, live wl_touch/inhibitor transport, drag
and real input device dispatch remain separate.

## Stage 75 — Native Seat keyboard/focus and client Keyboard

| Source | Rust | Status |
|---|---|---|
| src/input/seat.h/.cpp (native keymaps and keyboard dispatch, focus, observers, button/drag-serial bookkeeping) | src/input/seat.rs; src/input/seat_observer.rs; src/input/key_translator.rs | Actual Seat owns physical and client native XKB states with shared compiled keymap, existing KeyTranslator and original synchronous key-then-modifiers delivery, input-method captured press/release exclusion, suppression/lock synchronization, repeat settings, atomic state preparation and same-list group switch. Original weak-membership observer snapshots, session-gated keyboard focus and destruction, real shortcuts-inhibition/constraint update, physical button/implicit-grab serial scope and 256-entry cap. Translator's authoritative delivered set now separately borrowable through read-only handle (no duplicate state), allowing reentrant focus callback to read exact live keys without aliasing its mutable translator. Source cursor state scaffolding; actual Pointer registry/DragController, touch/direct seat routing, clipboard/selection and protocol/WM integration remain pending. |
| src/input/keyboard.h/.cpp; src/input/keyboard_delegate.h | src/input/keyboard.rs; src/input/keyboard_delegate.rs | Per-client real Keyboard resource state: initial layout/repeat, modifiers before focus enter with already held client keys; accepted surfaces only, release only matching sent keys, duplicate press ignored, source borrowed focus (lent keyboard sees old releases/modifiers but no new presses, borrowed keys suppressed on return), layout/keyboard serial callback and surface destruction leave. Actual source SurfaceHierarchy and Seat weak registration; explicit shutdown and safe expired weak handles. |
| tests/input_test.cpp (keyboard/focus/layout cases) | tests/seat_keyboard.rs | Eleven added source tests on real mapped SHM and actual XKB: initial/focus ordering, held/repeat, same-keymap groups and translated replay, borrowed focus including reentrant callback that ends borrow on key press, input method matched release, suppression/lock sync/shutdown, denied focus/drag serial scope and observer removal. Existing accelerator translation/constraints/touch tests rerun unchanged. |

This is the real Seat keyboard subset, not a complete Wayland seat; native
input-manager, Pointer/Touch routing, DragController/selection and actual
Wayland keyboard objects remain separate.

## Stage 76 — Actual Seat/Pointer routing and client cursor surface

| Source | Rust | Status |
|---|---|---|
| src/input/pointer.h/.cpp; pointer_delegate.h; pointer_gesture_delegate.h; relative_pointer_delegate.h | src/input/pointer.rs and delegate modules | Original per-client focus ownership, enter/leave/frame and precise local motion, implicit grab outside original surface, same-location epsilon suppresses absolute motion but relative motion still delivered, button/axis/stop and gesture begin/update/end/cancel on focus loss. Exact client cursor request/explicit null/shape ownership, actual cursor-surface role conflict, reparent to actual cursor container, previous cursor detached rather than restored as normal window, hotspot round and physical positioning, destruction observer. Weak relative/gesture registrations checked before callbacks; callback-driven pointer destruction is marked immediately so no trailing paired-release frame, drained safely with hierarchy after dispatch. |
| src/input/seat.cpp (pointer routing, cursor and grab); src/compositor/surface.cpp (reparentNode) | src/input/seat.rs; src/compositor/sub_surface.rs | Actual weak pointer resource registry and first focused pointer, one-motion hit cache by root/fuzzy location/live surface, original grab, pressed state before button dispatch, modifier flush and paired release only when sent, gestures, cursor presentation independent of focus, touch-hide focus clear, pointer constraint update after all resources and inhibitor repermission. Restricted session uses its actual input root also for implicit grab, and refuses denied targets (fail-closed adaptation to normal-root grab path). Surface reparent retains source owned detached Node rather than creating a second node. |
| tests/input_test.cpp; tests/seat_protocol_test.cpp (pointer model cases) | tests/seat_pointer.rs | Ten tests on actual SHM, hierarchy, Seat, pointer resources, XKB: local viewport/motion suppression, one hit search, cross-client implicit grab, held buttons and paired release, cursor role/reparent/hotspot/explicit hide/physical motion and destruction, actual relative/gesture lifetime, callback-driven paired resource destruction, secure root, active actual Seat pointer constraint and user break/repermit. |

Source DragController, Seat touch routing, selection and actual native
Wayland protocol resources and input-manager/backend are not yet wired.

## Stage 77 — Seat touch routing and contact tracking

| Source | Rust | Status |
|---|---|---|
| src/input/seat.h/.cpp (touch registry, capability, onTouchDown/Motion/Up/Cancel/Frame, touchPointOn, takeTouchPoint) | src/input/seat.rs; src/input/touch.rs | Actual Seat weak touch-device registry, source capability change-only observer notification, single gated actual hit target per touch-down (SurfaceId checked for lifetime), ordered global contact records, original motion/up/cancel/frame routing over resource snapshot with membership checks. Source newest point on root/subsurface and contact specificity, in-dispatch moving point takes priority using existing Toolkit ScopeGuard to restore nested dispatch. Taking a point cancels every client that tracks it, then clears all contacts that have no client after cancellation. Touch now registers with Seat and unregisters on explicit shutdown/destructor. Native key-modifier notification uses source-style ScopeGuard as well. DragController special-case interception/drop/cancel still pending. |
| tests/touch_test.cpp (Seat model contracts) | tests/seat_touch.rs | Five additional tests on actual mapped SHM scene and registered client devices: ownership and target-stable motion/frame, newest and reentrant dispatched contact on root/subsurface, cancel and orphan pruning, secure root/device shutdown, capability changes and no post-shutdown routing. Earlier touch/keyboard tests rerun. |

Actual DragController/clipboard selection, InputManager and physical device
backend, seat Wayland resources and lock-screen event-sink integration
remain separate work. No live session claim.

## Stage 78 — Clipboard source, selection, and stored transfer

| Source | Rust | Status |
|---|---|---|
| src/clipboard/selection.h/.cpp | src/clipboard/selection.rs | Original source MIME count/size/case-sensitive opaque bytes and used/alive states, cancellation before callback, generation and recipient-focus epoch eligibility, 256-entry serial sequence independent of u32 wrap and separately ordered primary selection acceptance, current recipient and secure isolation. Exact source replacement and invalidation reentry with expected-source identity; explicit logical shutdown supports source delete-during-notification semantics without freeing borrowed memory. Offers hold weak source/controller and snapshot formats, permanently lose eligibility when selection/focus changes, always consume OwnedFd. Safe rustix pipe with close-on-exec both ends and nonblocking reader only. |
| src/clipboard/stored_source.h/.cpp | src/clipboard/stored_source.rs | Original stored immutable shared binary payload, source identity and nonblocking writer on the pinned Toolkit native epoll/timer loop; one write per readiness, progress restarts ten-second timeout, closes on EOF/error/timeout, deferred release outside callbacks. Writer retains payload while source is replaced, owns fd and watch; no worker thread or independent event loop. |
| src/input/seat.h/.cpp (selection owners) | src/input/seat.rs | Same actual Seat owns regular and primary SelectionController, exposes both to protocol/session adapters and clears them in original shutdown order. Client identity/serial delivery stays at adapter boundary, not inferred from physical input. |
| tests/selection_test.cpp, tests/clipboard_protocol_test.cpp (model and native transfer only) | tests/selection.rs | Ten tests cover original source lifecycle, reentrant replacement and logical destruction, MIME limits, serial wrap/focus/primary ordering, lock isolation/restoration, actual Seat ownership/shutdown, real pipe flags and denied receive closure, binary transfer survives replacement, empty/missing/closed peer and actual ten-second stalled writer timeout. |

Smithay 0.7.1's selection module owns its own seat data and DnD grabs;
its default focus-based selection is not the Cutefish serial/epoch/isolation
contract. Retain this one source model and use native rustix and existing
Toolkit signals and loop instead of duplicating ownership in a second seat.
The actual Wayland data-device/primary/data-control adapters, session
teardown hookup and client transport tests remain pending; no live
clipboard/session verified.

## Stage 79 — DragOffer negotiation and completion

| Source | Rust | Status |
|---|---|---|
| src/input/drag.h/.cpp (DragOffer) | src/input/drag.rs | Source-matching Hover/Dropped/Finished/Cancelled, source/destination action intersection, modifier over preference over lowest action bit, legacy initial Copy, opaque snapshot MIME acceptance and receipt independent of accepted MIME. Source-less drag may drop but cannot finish; ASK can be negotiated only after drop, modifier then discarded. Destination notified before source dropPerformed, reentrant finish during destination drop deferred until after performed; invalidation of dropped offer cancels only once, legacy dropped destruction finishes, modern cancels. OwnedFd consumes every receive whether eligible or refused. Source and feedback callbacks use real ported DataSource and Toolkit signals, not a parallel Smithay selection state. |
| tests/clipboard_protocol_test.cpp and drag protocol paths (model only) | tests/drag_offer.rs | Six source-contract tests: modifier/preferred/fallback, MIME and source lifetime, destination-finish ordering, post-drop ASK resolution, reentrant drop invalidation, legacy and modern destruction, source-less drop and exact native fd receipt. |

DragController is the next owner: active grab, actual scene targets, icon
role/animations, source invalidation and the actual Seat drag interceptions.
Wayland DnD wire resources and live desktop behavior remain pending.

## Stage 80 — DragController grab, real scene and Seat integration

| Source | Rust | Status |
|---|---|---|
| src/input/drag.h/.cpp (DragController, except return and vanish animations) | src/input/drag_controller.rs | Real Seat-owned controller: pointer/touch/external start, actual grab ownership, origin/target SurfaceId lifecycle, hit target in actual scene and local coordinates, origin destruction versus unmap, target unmap/destroy leave, exact weak multi-offer feedback selection with fallback to another accepted offer, action/MIME feedback and source cursor shapes, window delegate and window drop without accepted target. Actual icon role, reparent into separate icon container, pointer/touch global position plus surface offset and subtree alpha including commit-time children; detach restores alpha/role and removes from scene. Drop delivers destination before source and clears only matching resources. Native XKB modifier convention, Escape, matching button release, external drag keeps source input. |
| src/input/seat.h/.cpp (drag routing) | src/input/seat.rs | Actual Seat routes pointer motion/button, touch down/motion/up/cancel and gesture begin at source grab boundary; invokes KeyTranslator/XKB suppression and lock sync in source order; pointer grabs cleared on release, no phantom button event after original pointer focus was cleared. Session restriction immediately revokes eligibility; mutable input boundary drains pending scene cleanup; source shutdown cancels drag before clearing selections and constraints. |
| tests/clipboard_protocol_test.cpp; tests/xdg_toplevel_drag_protocol_test.cpp (model/scene subsets) | tests/drag_controller.rs | Eight tests actual mapped SHM scene and Seat: local targeting and icon role/alpha/detach, multiple offer fallback, original dropped/finished order and released button state, source destruction/target unmap, touch routing and actual cancellation, real XKB PC/Command modifiers and Escape suppression, external drag, window no-target drop, reentrant invalidation, restricted session and shutdown. Previous seat/pointer/touch/selection tests rerun. |

Rust's mutable hierarchy cannot be borrowed a second time from a source
or delegate callback. Callback-only invalidation therefore immediately
revokes all offers and marks the drag ineligible, then finishes original
scene detach/cancel with `flush_pending(&mut SurfaceHierarchy)` at the
actual input/protocol dispatch boundary; `route_key` and
`route_touch_motion` are the mutable input entry points. Protocol adapters
must use this boundary rather than directly mutating a second scene or
allowing stale transfers. Return-home and vanish icon animation, top-level
frame hookup, native Wayland drag protocol validation (including client and
serial identity), and Xwayland bridge remain separate.

## Stage 81 — Drag icon return and vanish animation

| Source | Rust | Status |
|---|---|---|
| src/input/drag.h/.cpp (return/vanish and frame handling) | src/input/drag_controller.rs | Original texture ownership move (not a duplicate render or icon copy), actual drag-layer SurfaceNode with copied geometry, texture mapping and opacity. Return-home uses source 250ms accel20/decel100 curve from current icon position plus home-minus-location with exact integer rounding and alpha recovery, retains completed node until releaseReturn; no texture still emits returned after ended. Vanish uses source 200ms curve, centred shrink with rounded edges and alpha fade, removes scene node on completion. New internal drag releases old return/vanish, shutdown prevents a return and releases retained nodes. Uses existing scene motion curve and actual SurfaceNode; no custom renderer. Exposes frame timestamp consumer and repaint request signal for the eventual actual top-level compositor frame hookup. |
| tests/xdg_toplevel_drag_protocol_test.cpp (icon animation model/scene paths) | tests/drag_controller.rs | Three added source tests with actual mapped SHM scene, texture slot handle identity and real snapshot node ownership: return midpoint/duration/retained node, exact vanish midpoint/200ms removal, missing texture signal sequence/new drag cleanup and shutdown. Full controller tests rerun. |

Top-level compositor frame-scheduler connection and protocol transport
are still pending; animation geometry and texture ownership are verified
with supplied frame times, not a live rendered desktop session.

## Stage 82 — Real Wayland server and client lifetime

| Source | Rust | Status |
|---|---|---|
| src/wayland/server.h/.cpp, client_tracker.h/.cpp, scoped_wl.h (display and clients) | src/wayland/server.rs; src/wayland/client_tracker.rs | Uses Smithay's actual wayland-rs native server (0.31.11, Rust backend 0.3.17 with buffer-size API, MIT notice), no duplicate compositor or Seat. One generic Display and protocol state, native aggregate readiness fd for Display/listeners, existing Toolkit EventLoop watch and pre-wait flush. ListeningSocket owns name/lockfile; direct dispatch with timeout; original 1MiB output buffer limit; per-client flush skips destroyed clients and watches EAGAIN write readiness on close-on-exec socket duplicates until drained (Rust backend otherwise polls only read). Actual backend ClientData initializes and removes IDs before resource destruction, weak tracker may be outlived, stable non-reused Recipient for the existing Seat selection. Typed weak display reference rather than raw global pointer map. Per-client initially-hidden flag, output origin callable, scale/cursor fallback cleared on destruction. Explicit shutdown kills clients and drains native resource destruction even if a DisplayHandle is retained; reentrant flush during dispatch deferred until native borrow released. |
| tests/wayland_server_test.cpp, tests/client_tracker_test.cpp (lifecycle) | tests/wayland_server.rs | Seven executed real wire tests on UnixStream pairs: empty registry via native Toolkit loop and direct dispatch, non-reused client identity/scale, weak display lifetime, actual output resource destruction before flush and shutdown, tracker outlived by client, real backpressured burst and write readiness. Two original named-socket scenarios are opt-in ignored because filesystem AF_UNIX bind returns EPERM in this cloud even with escalated test execution. Run locally with cargo test --test wayland_server -- --ignored; not claimed verified. |

Wire globals for actual compositor/Seat and serial tracker remain to be
attached. No live system compositor is launched.

## Stage 83 — Native resource references, serial authorization and geometry

| Source | Rust | Status |
|---|---|---|
| src/wayland/resource_reference.h; serial_tracker.h/.cpp | src/wayland/resource_reference.rs; src/wayland/serial_tracker.rs | Actual generation-tagged native ObjectId and weak backend reference replace raw wl_resource listener, validate native liveness and distinguish same numerical ID in different displays via real ClientData owner. Single source per-display counter and 1024-event circular range, exact u32 wrap including zero (Smithay generic SerialCounter skips zero), separate cached keyboard serial and shutdown. Activation serial tied to live recipient and correct native client, 1024-entry replacement ring, five-second inclusive boundary, one-use. Interaction 256-entry source ring stores actual device/surface and touch identity, completed touch usable for popup only, popup monotonic last-used and ≤5 seconds, clear by device and resource death. Server owns tracker and shuts it down before native clients, ownership checks prevent cross-display/client substitution. Protocol callers still must record serials actually sent. |
| src/wayland/server_util.h/.cpp (geometry/time subset) | src/wayland/server_util.rs | Source CLOCK_MONOTONIC milliseconds truncated to u32, safe saturating rect edges within ±2^24 and negative size empty, outward logical scaling preserving pixels, source rounded coordinate conversion and logical-to-client float scaling. Surface association, concrete resource adapters still pending. |
| tests/serial_tracker_test.cpp; tests/wayland_server_test.cpp (client rect); activation/popup source contracts | tests/serial_tracker.rs; native serial_tracker unit tests | Nine executed tests: original event types, ordering/aging, cached key/shutdown and formatting, actual wrap including zero, real native resource IDs, device/surface destroy and identity, ring replacement, exact five-second activation/popup boundaries, touch end and monotonic popup time, cross-display/client rejection and safe geometry. Existing real server transport tests rerun. |

Wayland protocol resource bindings are next; no live compositor claimed.

## Stage 84 — Actual wl_shm and wl_buffer wire protocol

| Source | Rust | Status |
|---|---|---|
| src/wayland/protocols/wl_shm.h/.cpp | src/wayland/protocols/wl_shm.rs; src/wayland/protocols/mod.rs | Real Wayland v1 global and pool/buffer requests with native FD ownership, original XRGB/ARGB byte-order mapping and little-endian packed RGB10 capability captured per pool. Original InvalidFormat, InvalidStride, InvalidFd protocol errors sent on the requesting resource; pool grow/invalid shrink/geometry validation reuses existing native ShmPool/ShmBuffer and single SIGBUS guard, not Smithay's independent SHM state. Real wl_buffer resource owns one Rc<dyn SurfaceBuffer> in compositor-thread state, pool destruction leaves buffer storage alive, surfaces will use the same buffer identity. Actual release event and per-client flush; weak native resource fault callback posts InvalidFd; buffer destruction clears both callbacks even when compositor retains buffer. ProtocolState holds the existing SurfaceDispatcher, not another hierarchy. |
| tests/wl_shm_protocol.rs | tests/wl_shm_protocol.rs | Four real Wayland client/server wire tests: advertised formats and native pool FD growth/data contents, buffer outlives pool and actual release callback/destroy, invalid geometry/format/disabled RGB10/resize/file errors, actual truncated backing mmap read and single InvalidFd through existing SIGBUS guard, old/new pool packed RGB10 capability snapshot. |

The actual surface attach/commit and subcompositor resources are next and
will use this same SHM/buffer registry. Native named socket bind remains
unverified in restricted cloud; isolated socketpairs exercise the protocol.

## Stage 85 — Native wl_compositor v4, regions and wl_surface

| Source | Rust | Status |
|---|---|---|
| src/wayland/protocols/wl_compositor.h/.cpp | src/wayland/protocols/wl_compositor.rs | Actual v4 compositor, regions and surfaces use the existing source SurfaceDispatcher, real SurfaceId and weak generation-tagged native resource association. Roleless client surface immediately detached from scene, initial hidden and logical scale from real Server settings. Real buffer attach uses the existing wl_buffer lifetime, not a second state. Source damage/physical buffer damage, copied input/opaque regions (outward/inward scaling), buffer transform/scale errors, commit and release through the shared hierarchy. Frame callback native done/destructor, cancellation destroys native callback without emitting done. Actual surface destruction removes hierarchy state before association. |
| Source native dispatcher/resource lifetime | src/compositor/fence_watch.rs; src/wayland/server.rs; protocols/mod.rs | Guard leaves native requests pending if an outer scene operation owns the mutable tree; no silently dropped nested requests. Destructor-only deferred mutations keep association until actual hierarchy destroy and drain at the outer read/edit boundary (including native shutdown in an existing scene operation). Native watch synchronization errors remain observable and do not discard already-applied edits. |
| tests/wl_shm_protocol.rs (actual wl_surface wire tests) | tests/wl_shm_protocol.rs | Four added real wire tests: actual SHM buffer/scale/offset/region snapshot/hidden roleless site and manual presentation callback done; invalid scale and unknown transform errors on wire; pending frame cancellation; native dispatch guard and real client shutdown deferred while hierarchy borrowed. Existing four SHM tests rerun. |

This binds the actual existing surface state, not a full visible desktop.
Subsurface/viewport/shell roles and real output presentation are next.

## Stage 86 — Native wl_subcompositor v1 and subsurface roles

| Source | Rust | Status |
|---|---|---|
| src/wayland/protocols/wl_subcompositor.h/.cpp | src/wayland/protocols/wl_subcompositor.rs | Actual v1 globals and role resource use the same native SurfaceResources map and existing SurfaceHierarchy::create_subsurface/position/stack/sync/desync, never a second subtree or buffer state. Source BadSurface on the actual subcompositor/subsurface resource for duplicate/self/cyclic/unrelated relationships. Parent or child destruction leaves role inert as source; role destruction removes the same real role via dispatcher deferred destruction boundary when necessary. |
| tests/subsurface_output_protocol_test.cpp (relationship and sync cases) | tests/wl_shm_protocol.rs | Two new real wire tests: original nested sync inheritance, pending position/scale until parent commit, desync release, parent-sentinel above/below ordering and inert requests after parent/child destruction; all eight original invalid relationship cases verify exact native error code, interface and object ID. |

The output/presentation cases of the original tests are separate. Actual
new protocols use the same hierarchy and shared wl_buffer registry.

## Stage 87 — Native wp_viewporter v1

| Source | Rust | Status |
|---|---|---|
| src/wayland/protocols/wp_viewporter.h/.cpp | src/wayland/protocols/wp_viewporter.rs; src/compositor/surface.rs | Native generated wayland-protocols 0.32.8 (Smithay's version range, MIT same LICENSE.wayland-rs), actual surface observer and source hasViewport flag. One source Surface owns pending/cached/applied crop and destination; no Smithay parallel commit state. Exact unset sentinel/BadValue, duplicate error on manager, NoSurface after surface destruction. Destination client-scale rounding, unchanged source crop buffer units. Observer validates cached viewport at actual hierarchy application (including synchronized child), with BadSize/OutOfBuffer on viewport resource; replaces earlier cached commits exactly. Manager lifetime independent; viewport destruction clears pending values/flag and observer without changing committed state before next commit. |
| tests/viewporter_protocol_test.cpp | tests/wl_shm_protocol.rs | Five additional real wire tests: original manager/pending/source/destination/destruction behavior, 15 fatal argument/relationship/application cases with exact resource interface/code/id, cached synchronized replacement/recreation, effective attachment/scale/transform and boundary crop, null/remap and scaled destination. Existing core viewport geometry/pixel tests rerun. |

No duplicate renderer or Wayland SHM handler; actual existing surface commit
and source validation drive all resource errors.

## Stage 88 — Output metrics, output views and native fractional scale

| Source | Rust | Status |
|---|---|---|
| src/compositor/output.h; compositor.h/.cpp (output-scale/view recommendation subset) | src/compositor/output.rs; src/compositor/sub_surface.rs | Original selected native mode metrics, physical size defaults, orientation, explicit logical extent/scale, presentation identity preserved on copies. Actual compositor hierarchy owns source OutputView list and fallback OutputScale. Preferred scale is highest intersecting density; otherwise nearest nonempty view by exact signed inner-center and Manhattan distance, stable first tie, no views/node fallback. On default/view change refresh actual surface observer snapshots; top-level output host still owns scene move/visibility/repaint dispatch and supplies views. |
| src/wayland/protocols/wp_fractional_scale.h/.cpp | src/wayland/protocols/wp_fractional_scale.rs; src/compositor/surface.rs | Native staged fractional-scale v1 protocol using pinned wayland-protocols, actual per-surface observer and source hasFractionalScale flag. Immediate preferred_scale then wire value change only, manager lifetime independent, duplicate native manager error, teardown detaches actual observer, surface destruction leaves inert extension. Does not change client buffer scale or viewport. |
| tests/fractional_scale_protocol_test.cpp (recommendation subset) | tests/output_metrics.rs; tests/wl_shm_protocol.rs | Two pure metric tests and three actual wire tests: rotated selected mode, logical extent, presentation identity, overlap/nearest/tie/fallback; initial unmapped recommendation, real view changes, mapped overlap and moved surface, duplicate suppression, manager/recreation/surface/child roles and exact manager error ID. |

Actual wl_output/xdg-output metric advertisements, membership and native display
backend supply remain next; source scale calculator now exists on same hierarchy.

## Stage 89 — Native core wl_output v4

| Source | Rust | Status |
|---|---|---|
| src/wayland/protocols/wl_output.h/.cpp (core output subset) | src/wayland/protocols/wl_output.rs | Real native global with source selected mode/physical metrics, client-scaled origin, transform/subpixel, preferred/current flags, integer scale and versioned name/description/done. Actual per-client native binding with presentation-output Rc identity and weak actual surface membership (logical geometry/visibility), full and moved-only enter/leave updates. Updates omit initial-only names. Withdrawal marks inactive, sends leaves, disables native global, retains it three seconds for late bind, then removes native global/state on existing Toolkit timer; old resources become inert. Output owner teardown stops timers. |
| tests/subsurface_output_protocol_test.cpp and tests/fractional_scale_protocol_test.cpp (core output subset) | tests/wl_shm_protocol.rs | Two real wire tests: all four versions and source per-client scaled origin/update event order, presentation identity; actual mapped scene surface membership/leave and moved-only refresh, delayed withdrawal allows late bind while inert and existing/late resources release safely after timer. |

Source xdg-output extension ordering, output color/capture state and actual
display-backend/top-level frame integration remain separate. Output views
are supplied to the same actual hierarchy by the host, as in the source.

## Stage 90 — Native xdg-output v3

| Source | Rust | Status |
|---|---|---|
| src/wayland/protocols/wl_output.h/.cpp (xdg-output subset) | src/wayland/protocols/wl_output.rs | Native generated unstable xdg-output protocol (existing pinned wayland-protocols, enabled feature). Real manager v3 and extension bound to existing core output resource, multiple weak extensions retained in source insertion order. Source logical position/extent in client-scaled coordinates, initial name and model description from version 2, update only logical metrics. Legacy extension done for v1/v2 or core wl_output v1; modern core done after all extension updates, including initial xdg association. Manager destruction independent; core release and removed global leave extensions inert, late bind during original grace safely receives no metrics. |
| tests/fractional_scale_protocol_test.cpp and tests/subsurface_output_protocol_test.cpp (xdg-output cases) | tests/wl_shm_protocol.rs | Two real wire tests, including nine core/extension version combinations, exact ordered event stream, duplicate extensions, update after manager destroy and extension destroy, client scaling, inert core release, late global withdrawal and native 3s removal. |

Output color/capture state and actual presentation-feedback protocol follow.

## Stage 91 — Native wp_presentation v1 feedback

| Source | Rust | Status |
|---|---|---|
| src/wayland/protocols/wp_presentation.h/.cpp | src/wayland/protocols/wp_presentation.rs; wl_output.rs | Actual v1 global with CLOCK_MONOTONIC and weak native feedback resource attached to existing Surface::request_presentation_callback/PresentationContent. Original valid/discarded contract, sync_output for actual active same-client presentation output bindings in source binding order (now stable across the registry), exact seconds/sequence high+low words, nanoseconds/refresh and allowed flags mask. Native presented/discarded destructor event, manager independent, disconnected resource suppresses late completion. No invented frame clock, actual original DRM PresentationTracker/Submission used. |
| tests/presentation_protocol_test.cpp; presentation_wire_fixture.h | tests/wl_shm_protocol.rs | Four real wire tests cover multiple first/late output bindings and manager destroyed, high seconds and sequence, flags mask, separate superseded/held and destroyed surface commits with actual tracker completion, other client/released output not sent, local proxy drop and native disconnect before late token completion. Existing source presentation and DRM tests rerun. |

Protocol feedback is wired to the existing rendering submission path; live
hardware page flips/actual desktop still require backend integration.

## Stage 92 — Native wl_seat v8 keyboard, pointer and touch

| Source | Rust | Status |
|---|---|---|
| src/wayland/protocols/wl_seat.h/.cpp | src/wayland/protocols/wl_seat.rs | Native v8 seat global and binding lifetime with original name, keyboard/pointer/touch capabilities and actual Seat observation for selection recipients. Resource-owned actual Keyboard/Pointer/Touch instances remain independent of seat binding release; same-client surface and pointer identity, exact cursor enter serial and client cursor scale, safe deferred hierarchy teardown. |
| src/wayland/protocols/wayland_keyboard_delegate.h/.cpp | src/wayland/protocols/wayland_keyboard_delegate.rs | Actual versioned repeat, native XKB keymap memfd and advertised NUL, key/pressed array/modifier/focus events and original activation/selection/interaction serial ledger, monotonic timestamp conversion. |
| src/wayland/protocols/wayland_pointer_delegate.h/.cpp | src/wayland/protocols/wayland_pointer_delegate.rs | Native pointer enter, leave, motion, button order, frame, scaled coordinates, original drag/activation/interaction/selection serials, discrete accumulating wheel with direction reset and v8 fractional value120, scroll source and stop gates. |
| src/wayland/protocols/wayland_touch_delegate.h/.cpp | src/wayland/protocols/wayland_touch_delegate.rs | Actual touch ownership and scaled down/up/motion/frame/cancel delivery with original activation/interaction/selection serials. |
| tests/seat_protocol_test.cpp (core seat cases) | tests/wl_shm_protocol.rs | Two real socketpair wire tests with four seat versions, keymap contents, repeat, capabilities, mapped source scene, pointer and touch coordinates/times, actual selection/drag serial authorization, wrong/valid cursor serials, fractional wheel and sign reversal; independent clients, focus transfer and held key array, touch remains on original client and cancels, seat release leaves native children usable, surface destruction clears focus. |

Relative-pointer, cursor-shape, gestures/constraints, shortcuts inhibition and
native data-device protocols remain separate; actual hardware input host and
top-level window-management integration are not implied by isolated wire tests.

## Stage 93 — Native primary selection v1

| Source | Rust | Status |
|---|---|---|
| src/wayland/protocols/primary_selection.h/.cpp | src/wayland/protocols/primary_selection.rs | Generated native unstable primary selection manager using the already pinned wayland-protocols. Actual seat binding identity, existing primary SelectionController and regular authorization ledger with independent serial ordering. Native weak resource source delegates forward owned descriptor only when live, supported and same-client resource valid; selection/device focus subscriptions deliver ordered native offers and selection/null with original snapshot generation. Offer lifetime is bounded by actual device; stale/focus-lost/replaced/unknown MIME receives close descriptors. |
| tests/clipboard_protocol_test.cpp (primary subset) | tests/wl_shm_protocol.rs | Real native client/socketpair selection protocol; initially refused and later stale serial cancel, valid primary older than accepted regular serial, ordered MIME and selection, binary fd transfer, unsupported MIME closes, focus loss and regained fresh vs stale offer, device and manager destruction, destroyed source clears selection. |

Regular native wl_data_device and drag-and-drop remain separate. Wayland
generated Rust strings expose valid UTF-8 MIME names; the existing headless
selection core retains opaque byte semantics.

## Stage 94 — Native wl_data_device_manager v3 and source drag/drop

| Source | Rust | Status |
|---|---|---|
| src/wayland/protocols/wl_data_device_manager.h/.cpp | src/wayland/protocols/wl_data_device_manager.rs | Actual v3 native core manager, same-seat/device/source identity, source MIME/action setup/error/version contract and source claim for future xdg-toplevel-drag. Uses existing SelectionController authorization, DataSource and DataOffer, native ordered offer/MIME/selection and exact focus-only delivery (no new null on loss), descriptor ownership and weak client references. Existing DragController/DragOffer own pointer/touch serial/grab, target selection, icon role, actions/ASK/finish, source cancellation; native per-client enter/motion/leave/drop, action events and source target/action/finished/drop-performed. Native offer lifetime independent of device but becomes ineligible on its destruction. Deferred hierarchy cancellation after origin device/source teardown. |
| tests/clipboard_protocol_test.cpp (regular selection and drag subset) | tests/wl_shm_protocol.rs | Six real socketpair wire tests cover v1/v2/v3 selection, late multiple devices, actual binary FD forwarding and duplicate MIME, stale/focus/replacement/source/device lifetime and ignored repeat, cross-client recipient serial isolation, different-seat rejection, nine exact source/device/offer error interface/code/object IDs, no-grab cancellation, cross-client native v2/v3 pointer and v3 touch drag action/enter/motion/drop/leave/legacy or explicit finish, source/owner-device destruction while dragging. Existing source selection/DragOffer/DragController tests rerun. |

Generated Rust Wayland strings expose valid UTF-8 names; existing core
retains opaque byte semantics. Real desktop clipboard manager, system drag
integration and xdg-toplevel-drag protocol are separate.

## Stage 95 — Native relative pointer, gestures and cursor shape

| Source | Rust | Status |
|---|---|---|
| src/wayland/protocols/zwp_relative_pointer_manager.h/.cpp | src/wayland/protocols/zwp_relative_pointer_manager.rs | Generated native v1 manager and actual Pointer delegate list, weak native and model lifetime, timestamp microseconds split high/low, accelerated delta client-scale and unaccelerated device units unchanged. Multiple extensions independent of manager or pointer release. |
| src/wayland/protocols/zwp_pointer_gestures.h/.cpp | src/wayland/protocols/zwp_pointer_gestures.rs | Generated native v3 swipe, pinch and hold actual Pointer gesture delegates. Source native serial tracker, monotonic ms, same-client surface, scaled swipe/pinch delta, pinch scale/rotation and cancel/end, hold no update. Native children independent of manager and made inert by actual pointer destruction. |
| src/wayland/protocols/cursor_shape.h/.cpp | src/wayland/protocols/cursor_shape.rs; wl_seat.rs | Generated native v1 only, all 34 CSS shape numbers validated with safe explicit enum mapping, current original pointer enter serial/role/hide replacement. Weak native pointer identity; valid requests after pointer release inert, invalid shape still fatal, tablet device inert. |
| tests/seat_protocol_test.cpp (relative/gesture/cursor cases) | tests/wl_shm_protocol.rs | Two real native wire tests; duplicate relative delegates and partial removal, fractional scaled delta/raw delta, high microsecond words and same-position/no-zero motion; all gesture kinds and explicit/surface cancellation, actual serial types, manager and pointer teardown; cursor image to shape to hide, wrong/stale/current serial, release-inert valid shape and exact invalid shape error on inert device. |

Native constraints and shortcuts inhibition remain separate and must use
the same existing pointer/seat model.

## Stage 96 — Native pointer constraints and keyboard shortcuts inhibition

| Source | Rust | Status |
|---|---|---|
| src/wayland/protocols/zwp_pointer_constraints.h/.cpp | src/wayland/protocols/zwp_pointer_constraints.rs; wl_compositor.rs | Generated native v1 lock/confine with actual seat PointerConstraints, original persistent/oneshot lifetime and manager-bound seat (supplied wl_pointer does not own constraint). Native constraint delegates plus weak actual surface observer; scaled outward region snapshot, nullable double-buffered region and cursor hint captured by existing surface commit role-state callback and installed at application; source update/warp/rearm, exact duplicate and invalid lifetime fatal errors, safe inert resource after defunct, destruction and deferred observer teardown. |
| src/wayland/protocols/zwp_keyboard_shortcuts_inhibit_manager.h/.cpp | src/wayland/protocols/zwp_keyboard_shortcuts_inhibit_manager.rs | Generated native v1 manager and actual ShortcutsInhibition/Seat, original focused active/inactive, user break/click rearm, independent manager and surface/object destruction, exact duplicate error. |
| tests/seat_protocol_test.cpp (constraints/shortcuts subset) | tests/wl_shm_protocol.rs | Three real native wire tests: initial lock/shortcut activation on mapped focused source scene, client-scaled region and hint unchanged until commit, warp coordinates, break/rearm, independent lock destruction/focus/surface lifecycle; oneshot confine clamps exact edge inset, null region commits, defunct native object and replacement persistent lock, pointer release does not destroy constraint; exact duplicate lock/confine, duplicate inhibitor and invalid lifetime errors on manager. Existing PointerConstraints/Seat tests rerun. |

Actual top-level window association, hardware cursor warp and compositor
session policy remain host integration work; test fixture is not a desktop.

## Stage 97 — Native ext-background-effect-v1 system blur

| Source | Rust | Status |
|---|---|---|
| protocols/ext-background-effect-v1.xml | protocols/ext-background-effect-v1.xml; Cargo.toml/lock | Exact original XML/copyright copied from pinned C++ revision. Generates Rust native server and test client with existing already-resolved wayland-scanner 0.31.11 and bitflags 2.13.2; no new package versions or hand-written protocol codec. |
| src/wayland/protocols/ext_background_effect.h/.cpp | src/wayland/protocols/ext_background_effect.rs | Native manager v1 advertises BLUR, unique actual surface effect binding and weak observer, copies and converts native wl_region to logical using existing region conversion. Existing Surface pending blur region applies on real commit and dynamically clips at each content-size change; effect destroy clears only an effect that requested nonempty blur, on next commit. Manager independent; surface destruction makes child inert with exact native fatal set-region error; duplicate manager error. |
| tests/ext_background_effect_protocol_test.cpp (native region subset) | tests/wl_shm_protocol.rs | Two real socketpair wire tests: discovery, scale, region mutation/destruction after setter, commit pending, content resize and re-expansion, effect destroy/recreate then manager lifetime, null region pending, duplicate and destroyed-surface fatal error interface/code/object ID. Existing actual renderer surface-region and pixel tests rerun. |

The existing Surface and renderer own all blur and shape semantics; no GPUI
fork or substitute effect renderer. Live hardware/desktop and the separate
Cutefish-specific surface-blur/glass protocol still need integration.

## Stage 98 — Native Cutefish Surface Blur and Glass v1

| Source | Rust | Status |
|---|---|---|
| protocols/cutefish-surface-blur-v1.xml | protocols/cutefish-surface-blur-v1.xml | Exact original XML/copyright; generated native protocol with the already pinned scanner. |
| src/wayland/protocols/surface_blur.h/.cpp | src/wayland/protocols/surface_blur.rs; surface_blur/path_builder.rs | Native original surface-local logical geometry and radius clamp, pending background blur and GlassParams (material, lighting, tint, saturation, rim, enable), independent subsurface blur/shape/fill, source tint premultiplication and blend enumeration. Original array parser (native-endian int32/fixed, 4096-value bound), source initial implicit origin, move replacement, empty line/cubic/close, post-close move and winding rules using existing Toolkit Path. Errors on actual protocol binding. Existing Surface commit, shape intersection and renderer remain sole owners of the applied effect. Destroying the global binding leaves requested surface state intact. |
| tests/surface_blur_protocol_test.cpp | tests/surface_blur_protocol.rs | Three tests: original path element and limit suite; native actual Surface pending/applied state, radius clamp, source clipping and glass shape, every material field, independently masked subsurface blur/filled blend, unset/global lifetime; 16 invalid native requests with exact interface, object ID and code. Oversized shape array checked directly in parser since the native transport separately limits large messages. Existing software Mesa renderer and glass tests rerun. |

No custom replacement GPU renderer or new GPUI effect implementation.
Live hardware and integration of the remaining Wayland/WM/host modules remain pending.

## Stage 99 — Native linux-dmabuf and feedback v1–4

| Source | Rust | Status |
|---|---|---|
| src/wayland/protocols/linux_dmabuf.h/.cpp | src/wayland/protocols/linux_dmabuf.rs | Generated native Wayland protocol, no global without device formats; platform version 3 fallback or 4 with main-device sealed table. Original per-plane indices, duplication, dimensions, flags, format/modifier, stride/FD-range and one-use validation; immediate fatal versus async failed/imported created. Moves actual owned plane FDs into existing Smithay-backed DmaBufAttributes and original DmaBufBuffer/device importer and shared native wl_buffer ownership/release. Native global withdrawal retains only real bound/params owners, safe teardown. |
| src/wayland/protocols/dmabuf_feedback_manager.h/.cpp | src/wayland/protocols/dmabuf_feedback_manager.rs | Original stable table and order (implicit first; Intel CCS and YVU420 QCOM blocklist), memfd sealed via Rustix, exact v1–3 formats/modifiers and native v4 feedback sequence/device bytes. Existing RGB and SDR scanout rules, managed RGB-only (including empty), explicit/implicit scanout tranche and provider update deduplication; actual surface color/destroy observer and shared multiple resources, safe global/device/feedback lifetime. Table index overflow safely falls back to v3. |
| tests/dmabuf_test.cpp (wire and owned-buffer subset) | tests/linux_dmabuf_protocol.rs; tests/dmabuf_buffer.rs | Seven native wire tests: platform versions and empty global; sealed format table and exact event ordering; candidate/provider changes and implicit fallback, managed/unmanaged and YUV-only empty tranche, multiple feedback/lifetime; immediate/async imports with mock device and actual Surface/FD retention/release; 15 fatal native parameter object errors and nonfatal async failed; global withdrawal, resource and candidate/device destruction. Existing source buffer/scene/import tests rerun. |

The existing Smithay-backed allocator attributes and original GLES native
import path are reused. These wire imports use a mock device, not live
DMA-BUF GPU hardware. The host must supply the actual renderer, primary-plane
formats and fullscreen scanout policy; the WM adapter remains separate.

## Stage 100 — Native linux-drm-syncobj v1 explicit synchronization

| Source | Rust | Status |
|---|---|---|
| src/render/drm_syncobj.h/.cpp | src/render/drm_syncobj.rs | Existing pinned drm-ffi operations for create/import/transfer/materialization/wait/eventfd/export/signal, retained DRM file owner and scoped handles, imported existing binary sync-file via the missing exact Linux UAPI ioctl. No independent DRM master or allocator. Source runtime probe creates timeline, registers signal eventfd before submitted point, then signals; absent support omits global. |
| src/wayland/protocols/linux_drm_syncobj.h/.cpp | src/wayland/protocols/linux_drm_syncobj.rs; compositor/surface.rs | Generated native v1 manager, per-surface unique synchronization extension and weak observer, high/low u64 points and original commit validation precedence. Pending actual timeline captured in original Surface commit: signal eventfd preferred, materialized sync-file fallback, no implicit fence when explicit timeline, failed wait discards unsafe attachment. Release objects own timeline and signal exactly once on consumption/detach/replacement/drop; native timeline/manager lifetimes independent of pending points. |
| tests/commit_readiness_test.cpp (syncobj subset) | tests/linux_dmabuf_protocol.rs; tests/fence_watch.rs | Three additional tests: source 32 validation combinations, real non-DRM FD probe rejects and mock provider gate; native actual DMA-BUF Surface commit held by mock timeline eventfd and export fallback, failed acquire discard and release, high bits, point replacement and timeline destruction; eight exact manager/surface error codes on native resources. Existing root/child, fence and Buffer release tests rerun. |

The test timeline uses real eventfds for the compositor's wait path but mock
DRM operations. Physical DRM syncobj import/export/scanout remains unverified
and must be probed on the target machine.

## Stage 101 — Original XDG positioner geometry

| Source | Rust | Status |
|---|---|---|
| src/wayland/protocols/xdg_positioner.h/.cpp | src/wayland/protocols/xdg_positioner.rs | Source copyable XDG-specific positioner, not the separate WM anchored placement. Original anchor/gravity enumeration, start-biased midpoint, flip/slide/resize ordering, occlusion avoidance, maximizing visible area, fallback transformations, minimum dimension, translated work area and surface-relative anchor offset. Safe i64 intermediates retain ordinary integer geometry and clamp out-of-range result. |
| tests/xdg_positioner_test.cpp | tests/xdg_positioner.rs | Six tests aggregate all ten original source cases, exact positions/sizes; extra translated anchor-offset regression. |

This is the actual positioner calculation model used by the upcoming
xdg-shell native popup/resource adapter. No incomplete shell global is advertised.

## Stage 102 — Window lifetime, state and visual policy

| Source | Rust | Status |
|---|---|---|
| src/wm/window.h/.cpp | src/wm/window.rs | Native Window object with stable identity, actual SurfaceHierarchy observer/lifetime, animation and visual node ownership, root reparenting, requested/presented/content geometry, frame and insets, client hints, visibility and presentation offsets, callbacks, shell roles, dock minimize target and handoff. Weak host/observer/transient references replace raw pointers; explicit shutdown supplies the live hierarchy and fail-safe Drop returns native surface ownership. Source WindowManager policy, output selection, shell placement and real decoration provider are not yet connected. |
| src/wm/window_state.h/.cpp | src/wm/window_state.rs | Original ordered restore history, snap/maximize/fullscreen/minimize/restore, work-area updates and requested geometry, resizability, visibility and hide/minimize independence, existing scene animation/snapshot/hold and deferred callbacks. Host supplies original manager areas, repaint/restack and effect preferences; actual manager/timer integration remains pending. |
| src/wm/window_visual_controller.h/.cpp | src/wm/window_visual_controller.rs | Original evaluate and native WindowVisualNode updates through actual WindowObserver, CSD/server frame/normal/sheet/shell/popup ownership and geometry, rounded shape and outline, explicit body and blur paths/rect/rim, dim for modal or unresponsive, active theme. Real theme/provider and manager-wide updates remain integration work. |
| src/wm/window_frame.h, window_observer.h | src/wm/window_frame.rs, window_observer.rs | Source abstract frame and provider methods, weak lifetime-safe observer registration and source order with membership recheck, mutable live surface hierarchy for synchronous callbacks. Concrete DecorationProvider remains separate. |
| src/wm/transient_manager.h/.cpp | src/wm/transient_manager.rs | Original cycle refusal, detach/reparent ordered children, observer callbacks and host restack/modality hook, orphan children on destruction. Weak links prevent ownership cycles. Manager-level policy remains separate. |
| src/wm/window_modality_controller.h/.cpp | src/wm/window_modality_controller.rs | Source modal-in-effect and deepest first-eligible modal transient queries. Actual activation/event controller and native WindowManager policy remain pending. |
| tests/wm_test.cpp; tests/window_visual_test.cpp | tests/wm_window.rs | Source state and restore sequences, snap becoming unavailable, work-area change, hidden minimize/restore, dock geometries and clipping, transient reparent/cycles/destruction, frame ownership and visual policy, native surface/scene ownership and hints, observer mutation and actual animation types. Original manager-owned behaviors are not claimed: the fixture supplies areas, ownership and records callbacks. |

This stage does not advertise an incomplete xdg-shell/WM global or claim a
running desktop. Actual activation, stacking, output/work-area ownership,
frame provider, shell role geometry and protocol binding are subsequent work.

## Stage 103 — Activation, modal event policy, MRU and window-specific stacking layers

| Source | Rust | Status |
|---|---|---|
| src/wm/activation.h/.cpp | src/wm/activation.rs; window.rs | Original activation gate, popup/no-focus/role/drag-preview/minimized/target visibility exclusions, inactive desk eligibility, deepest modal or transient ancestor resolution without locked-session bypass, reverse stacking fallback, loss-before-gain and before/after observer order. Weak active/host/observer ownership and rechecked observer membership. WindowHost raise and activation policy boundaries connect to the source manager in a later stage. |
| src/wm/window_modality_controller.h/.cpp | src/wm/window_modality_controller.rs | Original modal-in-effect queries, blocked located event consumption (press activates, motion/scroll do not), modality change and active-window reevaluation using the actual Activation object. Native input and manager event wiring remain separate. |
| src/wm/mru_window_tracker.h/.cpp | src/wm/mru_window_tracker.rs | Original weak tracked MRU order, modal owner normalization, filtered fallback from stacking including minimized/hidden, cycle eligibility and moved-from-deleted-desk deprioritization, actual ActivationObserver registration. Source manager-removal signal currently exposed as explicit callback; manager and desk integration pending. |
| src/wm/stacking.h/.cpp | src/wm/stacking.rs | Original window-specific layer rules using actual Window/TransientManager: parent sheet, desktop popup, panel popup under-panel/above-dock, inherited always-on-top/above-dock and source coverable panel/dock roles. This completes source stacking helper functions, not WindowManager scene restacking. |
| tests/wm_test.cpp; tests/desks_test.cpp | tests/wm_activation.rs | Seven tests for actual Activation state and observer order, destruction and minimize fallback, source exclusions/inactive desk, nested modal and lock, blocked press versus scroll, observer removal/reentry, MRU filtering and moved-desk order, and source popup/transient layer mapping. Host fixture supplies ordered windows, session gate and callback wiring, without claiming keyboard focus, native pointer dispatch, or manager scene ordering. |

The source WindowManager still owns the real stacking list, scene order,
display and desk activation, keyboard focus, pointer target and native inputs.

## Stage 104 — WindowManager ownership, placement and real scene order (single-output slice)

| Source | Rust | Status |
|---|---|---|
| src/wm/window_manager.h/.cpp (ownership/placement/activation/stacking subset) | src/wm/window_manager.rs; window_manager_stacking.rs | Actual WindowManager owns real Window objects, weak ordered stacking, existing Activation/Modal/MRU controllers, native Seat focused surface, original single-output work area and visible area, zones, create/destroy, frame/visual host, transient placement, source requested/anchor/remembered geometry and native deferred timer callbacks. Actual scene nodes permute only managed slots, transient order/layer rules, closing-node slot preservation, panel/drag/desk/auxiliary placement, capture exclusions and dock animation lift targeting. Native root/subsurface and auxiliary surface ownership lookup. Remaining: complete display manager/output hotplug binding, shell metadata and window role initialization, concrete frames, desks, input event routing/popup/keyboard grabs, app control, dock visibility and effect preferences, signals and all other WindowManager methods. |
| src/wm/window_positioner.h/.cpp | src/wm/window_positioner.rs | Original same-app reference eligible windows, fixed-size active-parent placement, restore-bounds cascade offset and work-area wrap, reusing actual WindowHost/Activation and existing Placement geometry. |
| tests/wm_test.cpp | tests/wm_manager.rs | Real WindowManager, source centering/cascade/transient and work-area state updates, remembered bounds/resize-anchor, actual Seat activation/focus on Surface destruction, native scene order and panel popup transitions, actual subsurface/auxiliary ownership. This is an isolated single-output compositor fixture, not the complete running desktop. |

The actual WindowManager is now a host for the ported Window and its
controllers, but the native XDG shell protocol and multi-output / desktop /
input integration are still separate. Do not advertise an incomplete global.

## Stage 105 — Shell metadata, sheet placement, output/zone signals and borrowed focus

| Source | Rust | Status |
|---|---|---|
| src/wm/window_manager.h/.cpp (ShellWindowMetadata, attachSheet and source signal/keyboard/application subsets) | src/wm/window_manager.rs; window_manager_observer.rs | Original shell properties applied before first placement/windowAdded, actual root-only updates, desktop/panel/dock origin, sheet attachment checks and actual presented parent geometry, persistent mapped role after metadata removal and safe surface-death cleanup. Actual weak manager observer membership for source window/activation/movement/pointer-target/output/exclusive-zone signals, synchronous live hierarchy. Single-output source resting/placement work areas and yielding zones, dock hidden placement, original output area fallback name and scale, borrowed Seat keyboard grab with hide/death/picker release. Original application grouping (resolver, ASCII case-insensitive id, pid fallback, skip-taskbar exclusions), hide/unhide/hide-others. Multi-output hotplug, concrete shell/dock/input/desk/keyboard popup controllers, application quit and prompt, and private shell wire protocol remain separate. |
| tests/wm_test.cpp | tests/wm_manager.rs | Six additional native tests: actual sheet follows parent committed content/geometry/size/visibility, forbidden shell/popup/self parent, pre-add metadata and root updates/destruction, yielding zone and resting-vs-placement work areas with native signals, native Seat borrowed focus lifecycle, source application grouping and visibility. |

Source WindowManager signal callbacks use the live SurfaceHierarchy rather
than a recursive dispatcher borrow; this preserves immediate updates while
allowing callers to detach observers safely. No incomplete native shell
global or running full desktop is claimed.

## Stage 106 — Native Cutefish Window Hints v1

| Source | Rust | Status |
|---|---|---|
| protocols/cutefish-window-hints-v1.xml | protocols/cutefish-window-hints-v1.xml | Exact original generated protocol XML and copyright, using the pinned scanner already used by the native Wayland stack. |
| src/wayland/protocols/window_hints.h/.cpp | src/wayland/protocols/window_hints.rs; protocols/mod.rs | All source requests on actual same-client Surface and WindowManager: skip taskbar, level/always-on-top precedence, resize anchor, server resize, restore id/size, logical placement anchor, source path parser for body shape, shadow, opacity, fullscreen bars and unsets, hide application. Immediate original surface setters and observers, finite/range/enum/path error codes on binding, metadata persists after global binding release. Actual optional WindowManager observes output/zone changes and sends per-binding deduplicated named work areas; native same-client interactive resize/fullscreen reveal event entrypoints independent of protocol State reentry. The source interactive drag/fullscreen bar reveal controllers and full multi-output display manager are separate work. |
| tests/window_hints_protocol_test.cpp | tests/window_hints_protocol.rs | Four real socketpair wire tests aggregate original surface defaults/immediacy/persistence through manager destruction, level precedence and unscaled coordinates, 15 exact fatal protocol error cases, work-area deduplication and mapped hide application/level/opacity, two-client event authorization and binding lifetime, actual manager fullscreen-reveal signal. |

Native Window Hints uses the original optional-WindowManager registration
contract; the global's protocol behavior is implemented, but actual
interactive resize/reveal controllers must invoke the source event entrypoints.

## Stage 107 — Source trusted socketpair gate and private Shell v1 fallback

| Source | Rust | Status |
|---|---|---|
| src/wayland/privileged_client.h/.cpp | src/wayland/privileged_client.rs | Source explicit shell adoption and capture socketpair ownership, old trusted connection revoked and disconnected before replacement, lifetime callbacks clear exact native identities, independent capture clients, shutdown revokes gate. Uses native wayland-server GlobalDispatch::can_view for per-global filtering and explicit bind checks instead of a second raw libwayland filter; checks actual tracked ClientData owner, never pid/uid credentials or numeric object IDs. |
| protocols/cutefish-shell-v1.xml | protocols/cutefish-shell-v1.xml | Exact original private protocol XML and copyright, generated native Rust adapter. |
| src/wayland/protocols/cutefish_shell.h/.cpp | src/wayland/protocols/cutefish_shell.rs | Source private global visible only to explicitly adopted trusted shell, direct unauthorized bind denied by native filter and rechecked at bind. Actual manager metadata claims even before configuration, root-only Desktop role and focus activation, surface/binding lifetime/duplicate and exact role/focus/output errors, source work area relative to output and deduplication. This is the original no-DisplayManager fallback; source named-output selection requires real applied LogicalDisplay enumeration, still pending. No production global registration or XDG configure until their manager integration is provided. |
| tests/private_shell_protocol_test.cpp | tests/private_shell_protocol.rs | Five native tests: authorized vs ordinary/capture discovery and guessed global bind, Desktop metadata/placement/work area/activation and mapped role retention, exact error and duplicate cases, shell connection replacement/revocation and metadata destruction, capture-only gate exercised by real native GlobalDispatch. Desktop Window mapped via actual manager in the fixture; XDG configure and named logical output variants remain pending. |

The source security model uses established socketpair identity and native
client lifetime, not credentials. The private Shell module is verified for
the source fallback where no display manager is installed, not a complete
session launch.

## Stage 108 — Original ShellSurface toplevel/configure/geometry slice

| Source | Rust | Status |
|---|---|---|
| src/wm/shell_surface.h/.cpp (toplevel and configure subset) | src/wm/shell_surface.rs; shell_surface_configure.rs | Actual ShellSurface stable native SurfaceObserver and WindowObserver; source role ownership, initial no-buffer configure, toplevel mapping/unmapping, title/app/pid, source geometry/min/max/ack commit snapshots before acquire fence, ordered configure drain and superseded/unknown rejection, scoped configure coalescing, source decoration mode/removal and modal state, native WindowManager placement/state/focus, transient ancestor mapping/destruction, weak callbacks and explicit/fail-safe shutdown. Source content readiness currently handles root content; the moved-ahead subsurface timeout barrier, popup lifecycle/grabs, native XDG request validation and configure wire output, named fullscreen output, source interactive move/resize event handler remain to integrate. |
| src/wm/shell_surface_geometry.cpp | src/wm/shell_surface_geometry.rs; shell_surface.rs; window_manager.rs | Original visible geometry fallback, client exterior and input insets, resize-edge surface origin anchoring, normal client resize/center and work-area clamp, initial configure bounds and maximizable constraints, source common boundsForNewWindow reused. Remaining crossfade/await-size timeout, actual interactive drag and multi-output integration separate. |
| tests/shell_surface_test.cpp | tests/shell_surface.rs | Actual ShellSurface/SurfaceHierarchy/WindowManager/Seat toplevel initial map/configure state, serial queue and restore geometry, committed CSD/input insets/min-max and center resize, null buffer/unmap/remap and transient teardown, real held acquire fence commit-state snapshot, actual shell retirement and transient child transfer. No incomplete XDG global is advertised. |

Source popup, interactive drag, subsurface content readiness and native XDG
roles must still be integrated before declaring the compositor able to run
arbitrary Wayland applications through the complete protocol.

## Stage 109 — Source ShellSurface content readiness barrier

| Source | Rust | Status |
|---|---|---|
| src/wm/shell_surface.cpp/.h (markBoundsContentReady, awaitSizeChoice, finish/stopAwaitingContent) | src/wm/shell_surface.rs | Same original recursive moved-ahead-of-content check on actual SurfaceHierarchy subtrees, waits for committed nonempty desynchronized children, keeps the first deadline across additional root commits, removes observer on redrawn/dying child, original 100 ms single-shot Toolkit Timer for missing content, zero-size restore choice or snapped frame coalescing. Native timer callback obtains the same live hierarchy via dispatcher and generation guard; teardown/state replacement cancels the pending timer/observers. Uses actual WindowAnimation bounds readiness. |
| tests/shell_surface_crossfade_test.cpp | tests/shell_surface.rs | Seven additional actual scene/WindowAnimation and SurfaceHierarchy cases: current ack and new-size content, moved child redrawing, empty child skipped, timeout not restarted by root redraw, snap without frame and timer cancellation on state switch, viewport without new buffer, zero-size restore ack timeout. Source interactive drag-and-snap event-handler and real rendered crossfade integration remain separate. |

## Stage 110 — Source ShellSurface popup tree and WindowManager popup grabs

| Source | Rust | Status |
|---|---|---|
| src/wm/shell_surface_popup.cpp; shell_surface.h/.cpp popup portion | src/wm/shell_surface.rs; shell_surface_configure.rs | Original native ShellSurface popup role, acyclic weak parent/child relationships, absolute parent content origin plus nested geometry, real WindowManager popup mapping, source popup configure and reposition acknowledged then committed, parent move/visibility and child updates, unmapping, dismissal and teardown without dangling relationships. Grab client identity distinguishes internal shell menus and the actual Wayland ClientId. |
| src/wm/window_manager.cpp/.h popup grab/keyboard subset | src/wm/window_manager.rs; window_manager_observer.rs | Original ordered grabs, incompatible client chain closed innermost first, remove-before-close callback lifecycle, native weak shell identities, grab-root and anchor/subsurface membership, panel menu-root conditions, borrowed keyboard focus on no-focus root or anchor through actual Seat; restores focus when grab ends. Actual input event press-consumption routing and XDG serial validation/wire creation remain separate. |
| tests/shell_surface_popup_test.cpp; tests/shell_surface_test.cpp | tests/shell_surface.rs | Six additional real ShellSurface/WindowManager cases: popup origin/nesting/follow and reposition ack/commit, cycle and unmapped parent, native grab-chain and grabless child/root membership, source distinct client and internal grabs, panel borrowed keyboard to root/anchor and release, dropping parent and callback-driven whole-chain destruction. Original input-driven outside/capture presses and fractional XDG wire cases remain pending. |

The model now supports popup lifecycle and explicit grab operations. The
native protocol adapter and full source pointer/input handler still must
wire these operations before production XDG shell registration.

## Stage 111 — Source WindowResizer, SnapDragController and ToplevelEventHandler

| Source | Rust | Status |
|---|---|---|
| src/wm/window_resizer.h/.cpp | src/wm/window_resizer.rs | Original move and all eight resize edges, rounded pointer deltas, opposite-edge pinning and min/max/work-area clamp, restore drag threshold and relative pointer anchor, actual Window mutation/revert. |
| src/wm/snap_drag_controller.h/.cpp | src/wm/snap_drag_controller.rs | Original top-edge eligibility and 200 ms dwell/16 px reset, side constraints, native Toolkit Timer and actual SnapPreviewNode in scene under dragged window, source preview colors/lifecycle. |
| src/wm/toplevel_event_handler.h/.cpp; shell_surface.cpp (move/resize requests); window_manager.cpp | src/wm/toplevel_event_handler.rs; shell_surface.rs; window_manager.rs | Actual source manager-owned handler, drag lifecycle, pointer/touch-specific capture, Seat cursor override/clear pointer focus/touch takeover, source restore drag crossfade, maximize/snap settle and Escape revert. Scene-backed resize retains latest pointer move, explicit source frame-start hook and 50 ms native fallback; real compositor frame-signal hookup and full WindowManager event routing remain separate. Actual ShellSurface start move/resize uses live Seat and configures source active resize edge. |
| tests/wm_test.cpp; tests/shell_surface_test.cpp | tests/wm_drag.rs; tests/shell_surface.rs | Nine additional real manager/scene/Seat/ShellSurface tests for source move and resize constraints, tiled restore, snapped edges, preview order, dwell, latest-motion coalescing at frame/release/native timer, content anchors and touch contact. Native XDG serial authentication and complete compositor input event routing remain pending. |

## Stage 112 — Native XDG Shell v6 on the existing Wayland transport

| Source | Rust | Status |
|---|---|---|
| src/wayland/protocols/xdg_shell.cpp/.h | src/wayland/protocols/xdg_shell.rs; protocols/mod.rs | Actual generated pinned `wayland-protocols` server XDG Shell v6 global, using existing Wayland transport, SurfaceDispatcher, ShellSurface, WindowManager, Seat and SerialTracker rather than a second Smithay shell/surface state. Source one pending ping per wm_base with native single-shot timer, group responsiveness and matching late pong, role/object lifetime and resource cleanup, toplevel configure order/capabilities/bounds/activated/maximized/fullscreen/tiled/resizing/suspended states, source title/app id/geometry/min/max and parent requests, close/guarded process-credential force quit callback, validated pointer/touch move/resize and popup-grab serials, positioner requests, popup relative configure/reposition, inherited grab chain and parentless adoption hook. Actual named fullscreen output identity retained; selection through the original multi-output DisplayManager and production registration/host are not yet ported. |
| src/wayland/protocols/wl_compositor.cpp; src/wm/shell_surface.cpp | src/wayland/protocols/wl_compositor.rs; src/wm/shell_surface.rs | Defunct role on explicit wl_surface destruction reports a protocol error while always destroying the real window safely. Named fullscreen output request is recorded/cleared, with existing single-output manager fallback. |
| tests/xdg_shell_protocol_test.cpp | tests/xdg_shell_protocol.rs | Native libwayland socketpair clients use actual registry, XDG v6, allocatable SHM buffers, real surfaces/windows/seat and event loop. Source configure order and wire states, mapping and metadata, fixed-size capabilities, null-buffer unmap/remap, role recreation, eleven role/serial/size/edge/positioner errors and teardown, late pong/close, popup geometry/reposition/parent lifetime, actual pointer and touch serials/drag handler, nested grab serial proof, transient parent/geometry, parentless adoption. Separate XDG activation/dialog/decoration/fractional display integration, complete pointer press/release routing, multi-output and live desktop remain pending. |

The protocol global is explicitly registered in native integration fixtures.
A running Medusa compositor host does not yet register it. Tests validate
native wire behaviour and the real existing manager, not physical DRM or a
complete desktop session.

## Stage 113 — Native XDG Decoration and XDG Dialog

| Source | Rust | Status |
|---|---|---|
| src/wayland/protocols/xdg_decoration.cpp/.h | src/wayland/protocols/xdg_decoration.rs; xdg_shell.rs | Source generated XDG decoration v1 global, default server-side mode, client-side preference/unset, suppression of duplicate configure, decoration configure before surface configure, live role/resource identities, duplicate/late-buffer/invalid-mode/orphan errors, manager destruction leaves decorations intact, client disconnect safe. Removing a decoration gives the source frame up on the next real surface commit. |
| src/wayland/protocols/xdg_dialog.cpp/.h | src/wayland/protocols/xdg_dialog.rs | Source generated XDG dialog v1 global, one dialog per actual toplevel, modality applied to real ShellSurface/Window, clearing modality on dialog destruction and old dialog resource inert when its specific toplevel is destroyed or recreated. |
| tests/xdg_decoration_protocol_test.cpp; tests/xdg_shell_protocol_test.cpp (dialog cases) | tests/xdg_shell_protocol.rs | Four additional native socketpair regressions covering decoration default and mode switching/order, geometry and maximized/fullscreen insets via the source-style test frame provider, removal on commit, four native decoration error cases, manager/client teardown; modal transient centering, actual activation redirection, modal state set/unset/destroy and duplicate/inert dialog lifecycle. Full painted production Decoration frame provider and actual outside modal/popup press/release routing remain separate. |

Both globals are registered only in the native integration fixtures until the
production compositor host is ported. Negotiated frame geometry is verified
with a test frame provider, not a live desktop frame renderer.

## Stage 114 — Native XDG Activation

| Source | Rust | Status |
|---|---|---|
| src/wayland/protocols/xdg_activation.cpp/.h | src/wayland/protocols/xdg_activation.rs | Real generated activation v1 global and resource lifetimes on the existing native transport; source opaque UUID token even for invalid authorization, 128-token/pending limits and production ten-second expiry using monotonic time, exact focused native client/seat/surface or shared Window validation and one-use input serial via existing SerialTracker. Source app-id is a non-authorizing hint. Cross-client token redemption once, trusted shell token creator, actual application unhide, window restore and activation, pending target observer activation on commit and removal on destruction/expiry. Token requests survive manager and parameter destruction, committed setters and commits post the source error. |
| tests/xdg_shell_protocol_test.cpp (activation subset) | tests/xdg_shell_protocol.rs | Five additional real socketpair tests: actual press/enter authorization, target restore and focus, manager rebind and single-use/reused/missing/invented serials, cross-client transferable token but not serial, pending initially minimized target and destroyed target, shell token and expiry with test-clock duration, manager/parameter destruction and four committed-request errors, source bounded store. The existing native SerialTracker tests separately verify actual input serial expiry. |

Production activation registration and compositor shell integration remain
dependent on the running compositor host; all current tests explicitly
register the native global and use the actual existing WindowManager.

## Stage 115 — Native XDG Foreign v2

| Source | Rust | Status |
|---|---|---|
| src/wayland/protocols/xdg_foreign.cpp/.h | src/wayland/protocols/xdg_foreign.rs; wl_compositor.rs | Generated native exporter/importer v2 globals; original opaque 32-character hexadecimal handle using existing Toolkit UUID randomness, collision check and per-display identity. Actual cross-client toplevel parent lookup through the XDG Shell adapter, source validation, transient parent relationship, cycle rejection through ShellSurface, inert imports, cleanup of old child relationship on reassignment/importer destruction, destroyed event and relationship removal on export or root-surface destruction, safe recreation of the child's native toplevel role. Source handle stays registered until the exported object is destroyed even when its surface goes first. |
| tests/xdg_foreign_protocol_test.cpp | tests/xdg_shell_protocol.rs | Three additional socketpair regression groups cover cross-client parenting and lifetime, manager destruction without invalidating roles, unknown inert handle, export root surface destruction and child role recreation, and rejecting non-toplevel export/child with specific native errors. |

Explicit registration in the isolated native integration fixture; production
registration still depends on the compositor host.

## Stage 116 — Native trusted Window Placement

| Source | Rust | Status |
|---|---|---|
| protocols/cutefish-window-placement-v1.xml; src/wayland/protocols/window_placement.cpp/.h | protocols/cutefish-window-placement-v1.xml; src/wayland/protocols/window_placement.rs | Exact source XML, generated native server global, existing native PrivilegeGate filters untrusted registry clients and rechecks actual trusted session identity. Source requested-position metadata before window mapping and actual WindowManager move for mapped normal windows; existing placement/clamp/state policy. Actual manager add/move observer sends window geometry top-left to the owning authorized client only. |
| tests/xdg_shell_protocol_test.cpp (placement subset) | tests/xdg_shell_protocol.rs | Two native socketpair regressions: registry authorization, actual trusted shell connection, pre-map placement, wire position events on client and manager movement, mapped and initial offscreen visibility clamp, maximized window ignores placement. |

Production registration remains separate from this native integration fixture.

## Stage 117 — Native XDG Toplevel Drag

| Source | Rust | Status |
|---|---|---|
| src/wm/toplevel_drag.cpp/.h; src/input/drag.cpp/.h | src/wm/toplevel_drag.rs; src/input/drag_controller.rs | Actual source ToplevelDrag manager/window/surface observer lifecycle, one claimed data source, attach before/after mapping, pointer-relative geometry, source drag preview scaling (320 px/0.5 cap), 40/60 px icon crossfade and real 500 ms settle, same-process dock target commit and shared observer lifetime, input target blocking and actual ToplevelEventHandler move/revert/settle, dropping on another same-process window followed by unmap activates that target. Tree-aware drag start/move/target/end hooks ensure source movement is synchronous before current hit test and release hit test runs while the moving node is excluded. Feedback received during a mutable hierarchy transaction is applied at idle only if no newer target event superseded it; existing weak lifetime and reentry contracts retained. |
| src/wayland/protocols/xdg_toplevel_drag.cpp/.h | src/wayland/protocols/xdg_toplevel_drag.rs; xdg_shell.rs | Generated native v1 manager and drag resources; uses original native data-source claim and actual toplevel root, source duplicate, attached, ongoing, and selection errors, inert never-mapped defunct root. Matches both original tests: mapped wl_surface with live XDG role is refused on destruction, but a never-mapped root can disappear before a toplevel-drag attaches. |
| tests/xdg_toplevel_drag_protocol_test.cpp | tests/xdg_shell_protocol.rs; tests/drag_controller.rs | Ten additional native wire test groups cover the fourteen source cases: newly mapped preview and settled actual position, icon fade and live resize, Escape/revert, unmap and reattach, drop target activation, origin unmap continuing DnD, same-process docking after target commit, native 500 ms cancellation settle, subsurface dock/attach/destroy observer sharing, defunct root, four exact protocol errors, self-drop ordering. All eleven source DragController regressions also pass. Actual scene, SHM, WindowManager, Seat and native data offers, not a standalone simulated protocol mock. |

Native XDG toplevel-drag global registration, full input routing and frame
callbacks in a running desktop remain dependent on the production host.

## Stage 118 — Native GTK Shell, KDE AppMenu, D-Bus address validation

| Source | Rust | Status |
|---|---|---|
| src/wayland/protocols/dbus_address.cpp/.h | src/wayland/protocols/dbus_address.rs | Original validated ASCII bus-name elements, unique versus well-known names, 255-byte limit, object-path syntax, empty/invalid handling; exact boundary tests. |
| protocols/gtk-shell.xml; src/wayland/protocols/gtk_shell.cpp/.h | protocols/gtk-shell.xml, gtk-shell-wire.xml; src/wayland/protocols/gtk_shell.rs | Original XML preserved verbatim. The pinned scanner cannot parse a general XML entity in documentation; scanner-compatible copy changes only the description's left-shift wording, with identical parsed native schema outside descriptions. Source GTK shell v1 advertises only global application/menu-bar bits, validates unique bus and individual object paths, updates actual Surface GtkMenuAddress, intentionally no-ops present/modal/startup/bell and keeps a dead root's extension inert. |
| protocols/appmenu.xml; src/wayland/protocols/application_menu.cpp/.h | protocols/appmenu.xml; src/wayland/protocols/application_menu.rs | Exact MIT source XML, native v1/v2 appmenu manager and resources, original source registration per surface; valid address updates actual menu metadata, invalid address clears only its own source, latest complete source remains preferred and destruction reverts to fallback. Live native weak resource identity prevents stale access. |
| tests/gtk_shell_protocol_test.cpp; original application menu metadata tests | tests/menu_protocol.rs; dbus_address.rs unit tests | Two real native socketpair wire tests cover exact GTK v1 capability and D-Bus properties/invalid paths/role-free lifetime, KDE v2 and v1 version, update/fallback/release and root destruction, plus internal address grammar test. Actual menu transport/rendering over the desktop session bus is a separate source component. |

Globals are registered explicitly in native fixtures; production registration
and desktop menu renderer remain separate.

## Stage 119 — Native status items and actual bar subsurfaces

| Source | Rust | Status |
|---|---|---|
| src/wm/status_items.cpp/.h | src/wm/status_items.rs; window_manager.rs | Source manager-owned item registry, newest-first/remembered executable+identifier position, configure serial deque, width and visibility constraints, appearance and explicit/grabbing-popup highlight, changed/committed signals, exact global placed geometry, real synchronized subsurface placement and cached-content size, permanent source item role, safe bar/registry/role destruction and weak observer lifetime. Actual ShellSurface anchor adoption and popup close release, manager popup-grab observation and borrowed focus use the existing scene and Seat. |
| protocols/cutefish-status-item-v1.xml; src/wayland/protocols/status_item.cpp/.h | protocols/cutefish-status-item-v1.xml; src/wayland/protocols/status_item.rs | Exact source XML and generated native manager/item v1, source native serial and appearance/highlight/placed callbacks, executable identity from native client credentials (metadata only), first configure/ack/commit validation, role/serial/highlight/popup errors, parentless popup adapter and actual source lifecycle. |
| tests/status_item_protocol_test.cpp | tests/xdg_shell_protocol.rs | Five additional native socketpair test groups: bar-late configure and real SHM commit, synchronized cached resize and bar commit, source logical placement, pointer hit test reaches actual item, appearance/limits, anchored popup relative configure/grab/focus/highlight and destruction, unplaced/parented popup handling plus five wire errors, newest-first/remembered order, role permanence, explicit highlight and bar teardown/reappearance. Source outside-bar press/release routing and production bar widget layout remain separate. |

Fixtures use a real internal panel ShellSurface with source-style bar layout
and actual shared-memory buffers; the production menu-bar host and native
global registration are not yet ported.

## Stage 120 — Source WindowManager input routing

| Source | Rust | Status |
|---|---|---|
| src/wm/window_manager.cpp/.h (event sink); src/wm/resize_handles.cpp | src/wm/window_manager_input.rs; window_manager.rs; window_manager_observer.rs | Source actual scene hit test, input-method/capture and popup-aware frame/resize zones, existing visual shape and server-resize rules, modality, popup chain/anchor/menu-bar outside-press handling, per-button consumed release tracking, source activation and ping, frame hover/press/touch capture and actual ToplevelEventHandler routing. Removed-window input identities are cleared. Source ShowDesktop moved-aside exit and InputManager physical event boundary are separate, not silently implemented as a substitute. |
| tests/xdg_shell_protocol_test.cpp (input routing subset) | tests/xdg_shell_protocol.rs | Three native integration regressions: actual mapped popup outside press and paired release consumption, actual modal transient blocked hover/axis and all paired button releases even after modality is cleared, source server-resize shape handles and actual pointer/touch resize and release. |

This is the original WindowManager event-sink policy on the existing real
hierarchy. The original InputManager still needs to call it in the physical
pointer/keyboard/touch routing path.

## Stage 121 — Source InputManager and physical event boundary

| Source | Rust | Status |
|---|---|---|
| src/input/input_manager.cpp/.h; src/input/gesture_filter.h; src/input/event_sink.h | src/input/input_manager.rs; gesture_filter.rs; event_sink.rs; src/wm/window_manager_input.rs | Source InputManager owns physical-to-Seat routing including device/display scale, absolute/normalized/relative pointer, raw delta, output topology clamp and reprobe, pointer lock/confine/unlock hint, source fallback/client cursor movement, touch contacts and coalesced motion, source gesture claim, positional keyboard translation and physical VT callback, secure gate and paired releases, user activity signal. Actual tree-aware WindowManager sink and deferred DnD cancellation run at the mutable native hierarchy boundary. DisplayInput defines the original display manager boundary; production display/device backend wiring and special secure key handling are pending. |
| tests/input_test.cpp; tests/touch_test.cpp; tests/xdg_shell_protocol_test.cpp; tests/status_item_protocol_test.cpp (physical routing subset) | tests/input_manager.rs; tests/xdg_shell_protocol.rs | Fifteen physical-input test groups and two additional real native socketpair regressions exercise pointer/keyboard/touch/activity/gesture/fallback cursor, source output placement and reprobing, relative/lock/confine, secure input and pair ownership; actual grabbing status popup outside-bar dismissal and modal blocked press with paired release. |

The native input policy is integrated into the existing actual WindowManager,
Seat, SurfaceDispatcher and scene. Source production DisplayManager, hardware
device events and full secure/ShowDesktop policy remain separate.

## Stage 122 — Native idle notification and inhibition

| Source | Rust | Status |
|---|---|---|
| src/wayland/idle_inhibition.cpp/.h | src/wayland/idle_inhibition.rs | Original shared count, first/last inhibitor transition, ignored session policy preserves count, source inhibited/scene signals, safe reference ownership. |
| src/wayland/protocols/idle_notify.cpp/.h | src/wayland/protocols/idle_notify.rs | Real generated native ext-idle-notify v1, valid native seat identity, per-resource monotonic deadline and original ceil/clamped signed-millisecond timer rules, consumed actual InputManager activity, no repeated idle, inhibit/resume/reset, manager/seat proxy destruction independence, zero and maximum timeout and cancellation; existing Toolkit timer and Wayland transport. Smithay notifier instead requires its own Seat/calloop and advertises v2, so no second state stack. |
| src/wayland/protocols/zwp_idle_inhibit_manager.cpp/.h | src/wayland/protocols/zwp_idle_inhibit_manager.rs | Native v1 source per-resource inhibitor, actual mapped/hidden/effectively-visible scene condition, SurfaceObserver commit/destroy and scene change subscription, source counted inhibitor identity, actual WindowManager visibility observer and resource/client cleanup. Existing generated native binding rather than a second Smithay Wayland frontend. |
| tests/idle_notify_protocol_test.cpp | tests/xdg_shell_protocol.rs | Five native socketpair test groups cover source six scenarios: consumed physical key resets, short/long independent deadlines, zero/max timeout and manager/seat release, new timer starts at creation, shared inhibition/ignored/count/restart, actual SHM mapped/hidden/ancestor/unmap/remap and manager/resource destruction, actual WM hidden state and disconnect. |

The production screen-saver D-Bus service, secure-session ignored-state
wiring, general compositor frame sceneChanged emitter and registration
remain part of the running compositor host.

## Stage 123 — CaptureSource and restricted native foreign toplevel list

| Source | Rust | Status |
|---|---|---|
| src/compositor/capture_source.h | src/compositor/capture_source.rs | Source output/window descriptor, native output pixel size versus logical window bounds times scale, source rounding, rendered output identity, active/changed lifetime, weak scene node identity. This is capture-source state, not yet the image-copy wire or capture scheduling. |
| src/compositor/compositor.cpp/.h (outputViewsChanged) | src/compositor/sub_surface.rs | Original synchronous output-views changed notification before per-surface scale refresh, weak observer registration on actual hierarchy; no second scene/output manager. |
| src/wayland/protocols/foreign_toplevel_list.cpp/.h | src/wayland/protocols/foreign_toplevel_list.rs | Real generated restricted ext-foreign-toplevel-list v1 global, explicit host-provided authorization at discovery and bind, actual WindowManager listability (normal non-popup non-skip-taskbar), late/existing windows, independent list/handle identity, source identifier/title/app-id/done/closed/finished semantics, actual WindowObserver metadata/geometry/state, largest-overlap output selection and first tie, shadowed source for any live window, pixel-size-only change and window/registry retirement. Source-specific capture security policy remains a host dependency; no default allow. |
| tests/foreign_toplevel_list_test.cpp | tests/xdg_shell_protocol.rs | Five actual native socketpair groups cover source listability, identifier/metadata, initial and later bind/window creation, stop and independent handles, repeated binding destruction, source/window/registry retirement, shadowed and unlisted sources, output view changes/scale/ties and authorization. Actual rendering/copy of a window source remains part of image capture. |

Native capture metadata and source lifetimes are integrated with the real
WindowManager and SurfaceHierarchy. Production capture authorization,
image-copy protocol/render scheduling and live output host remain separate.

## Stage 124 — Restricted native ext/wlr data control

| Source | Rust | Status |
|---|---|---|
| protocols/wlr-data-control-unstable-v1.xml | protocols/wlr-data-control-unstable-v1.xml | Exact original protocol XML with notices; native wlr v2/v1 generation. Ext v1 uses the pinned wayland-protocols generated schema. |
| src/wayland/protocols/data_control.cpp/.h | src/wayland/protocols/data_control.rs | Actual ext-data-control v1 and zwlr-data-control v1/v2 managers, explicit clipboard-specific authorization at discovery and bind; live native seat identity validation with inert finished invalid devices. Shared actual Seat clipboard and primary SelectionControllers, exact native server-created offer identities, source used/late MIME errors, opaque format snapshots, generation and device lifetime checks independent of focus, owned FD transfer and closure, per-source cancellation, controller destruction and wlr v1 primary omission. Shared implementation for two generated native wire interfaces rather than a second Smithay Seat/selection ownership stack. |
| tests/data_control_protocol_test.cpp | tests/data_control_protocol.rs | Seven native socketpair groups exercise both protocols, focused standard wl_data_device and focus-independent privileged offers, stale/unknown MIME/FD rejection, binary bytes cross-client ext/wlr, separate primary/v1 behavior, used and late MIME errors, explicit registry authorization/recheck, invalid seat, destroyed device/controller and cancellation. All data is synthetic. |

The source clipboard-service persistence and password-selection integration
tests require the separate shell clipboard service; production security
policy and native global registration remain part of the compositor host.

## Stage 125 — Actual WindowManager DMA-BUF scanout hint policy

| Source | Rust | Status |
|---|---|---|
| src/wayland/protocols/dmabuf_scanout_policy.cpp/.h | src/wayland/protocols/dmabuf_scanout_policy.rs | Original policy observes actual WM existing/new/removed windows and Window state changes, marks only fullscreen root surfaces as scanout candidates through the existing native DMA-BUF feedback owner, clears on restore/removal and detaches observers at destruction. The candidate remains a feedback hint, not a direct-scanout decision. |
| tests/dmabuf_test.cpp (scanout candidate scenario) | tests/linux_dmabuf_protocol.rs | Additional native socketpair test connects actual WindowManager fullscreen transitions to generated protocol v4 feedback: existing/fullscreen, restore, repeated unchanged state, removal, newly added window and policy cleanup. Existing synthetic hardware-capability/format table tests remain. |

Production backend registration and real DRM/GBM scanout remain unverified.

## Stage 126 — Source Show Desktop controller and moved-aside press routing

| Source | Rust | Status |
|---|---|---|
| src/wm/show_desktop_controller.cpp/.h | src/wm/show_desktop_controller.rs | Original 250 ms cubic ease-out, 12 logical-pixel sliver, nearest side and neighboring-output preference, transient root group geometry, independent Window presentation offset (no change to logical bounds), actual activation and visibility/destroy observers, source desktop activation, reversal, immediate desk-switch cleanup and source locked-session/overview exclusion. Weak ownership, source frame request and explicit monotonic frame timestamp. |
| src/wm/window_manager.cpp/.h (Show Desktop and frame boundary) | src/wm/window_manager.rs; window_manager_input.rs | Actual owned controller, actual source drawn-window press before frame/resize routing, consumes sliver press with original paired-release policy, activates requested window, updates on existing frame-start callback with exact-time host entry point and clears on shutdown. |
| tests/show_desktop_test.cpp | tests/show_desktop.rs | Five actual WM/scene/SHM/InputManager test groups cover ten source cases: nearest sliver and reversal, shell/hidden/minimized/popup and empty filtering, dialog/sheet group and bound update, real empty-desktop/sliver pointer routing and activation, old resize zone, close/minimize and desk-exit hooks. Secure activation gate and overview block also verified. |

Actual multi-output display/desk/overview host wiring and compositor's
frame-start emitter are separate source modules; the source overview state
is explicitly supplied at the controller action boundary rather than guessed.

## Stage 127 — Source application quit and QuitAll

| Source | Rust | Status |
|---|---|---|
| src/wm/window_manager.cpp/.h (application quit) | src/wm/window_manager.rs | Original transient-root application grouping and shell resolver, close only application windows, app-handled quit, delayed terminate callback only when no application window remains, guard compositor's own PID, source force-quit and not-responding prompt callbacks. Existing native window close/kill delegates; no new direct process signaling backend. |
| src/wm/quit_all.cpp/.h | src/wm/quit_all.rs | Source 100ms Toolkit timer, window-removal deferred update and weak observer lifetime, group asks and newly opened window handling, strict 2s after observed prompt disappearance versus 10s unresponsive, actual transient descendant prompt chain, single in-flight operation and callback restart. Clock injectable for exact deterministic timeout tests. |
| tests/wm_test.cpp (application quit and QuitAll subset) | tests/quit_all.rs | Six actual WM test groups cover application resolver/group/grace behavior, app-handled quit, own-PID guard, one running request/new windows/last-window completion, prompt wait then cancel or close, strict unresponsive threshold and restart. Process actions use synthetic callback results only. |

Production Applications D-Bus service, application quit transport and process
identity/termination host callbacks remain separate and are not claimed
tested against real processes or the desktop.

## Stage 128 — Actual WM shadow policy and native decoration shadow provider

| Source | Rust | Status |
|---|---|---|
| src/wm/window_shadow.h; shadow_controller_delegate.h | src/wm/window_shadow.rs; shadow_controller_delegate.rs | Original provider/shadow/delegate contracts with explicit live hierarchy parameter; safe scene child detachment on source retirement even if a Rust observer kept a reference. |
| src/wm/shadow_controller.cpp/.h; wm_shadow_controller_delegate.cpp/.h | src/wm/shadow_controller.rs; wm_shadow_controller_delegate.rs | Actual WindowManager initial/new/removed window and Window observers, source provider/delegate absence, visibility/role/state/body/popup/client decoration/input margin rules, source elevation/drag/activation, content and opacity update separation, frame stacking and live cleanup. |
| src/decoration/shadow_node.cpp/.h | src/decoration/shadow_node.rs | Source Shadow and ShadowProvider now use the existing real ShadowNode under its actual window node, presented buffer bounds not target size, Theme metrics, dock glass corner clipping, original WindowVisualController outline/silhouette/rounded shape and surface origin, requested elevation vs actual node visibility, global shadow bounds, bottom stacking and scene detachment. Reuses the already ported native GLES shadow renderer. |
| tests/shadow_controller_test.cpp | tests/shadow_controller.rs; tests/overlay_candidate.rs | Ten actual WM/ShellSurface/SHM/scene test groups and one synthetic-capability overlay test cover source decorated/frameless/body/popup/client margins, dock/OSD and corner clipping, role/activation/drag/fullscreen/minimize, lagging client content, drag restore, resize, late/null provider and retirement, overlay exclusion. Additional software Mesa real uploaded client pixels demonstrate actual WM shadow darkening, fade, move, hide and removal with unrelated window animations disabled for deterministic settled frames. |

Production decoration frame/theme and ShadowController registration, real
DRM overlay promotion and live desktop rendering remain host integration
work; no physical GPU validation is claimed.

## Stage 129 — Source MRU application cycle controller

| Source | Rust | Status |
|---|---|---|
| src/wm/window_cycle_controller.cpp/.h | src/wm/window_cycle_controller.rs | Original application grouping over actual MruWindowTracker and WindowManager application identity, weak window lifetimes and selected-index adjustment, hidden/minimized application restore/raise/activation (including modal target), source delay through real single-shot Toolkit timer, cycle view replacement/selection, pointer threshold and outside/early-click behavior, Escape/grave/arrows/Q/H through existing native xkb keysyms and actual WM quit/hide policy, guarded locked session/active drag. Source View interface and optional applied-display output resolver supplied by the host; no invented switcher UI. |
| tests/accelerator_switching_test.cpp (controller cases) | tests/window_cycle.rs | Eight actual WM/Seat/controller test groups cover source application grouping, hidden/minimized/modal, fullscreen/drag/secure gates, window removal/group representative and earlier index, real delayed timer and quick release, view replacement, pointer threshold/selection/early press, Q/H/arrow/Escape. |

The physical accelerator filter/chords, shortcut-inhibitor precedence,
production SwitcherView and DisplayManager resolver are separate source
modules and have not been claimed as integrated.

## Stage 130 — Native cutefish main/dock menu model

| Source | Rust | Status |
|---|---|---|
| protocols/cutefish-main-menu-v1.xml | protocols/cutefish-main-menu-v1.xml | Exact original XML, generated native v1 manager/menu/item identities. |
| src/wayland/protocols/main_menu.cpp/.h | src/wayland/protocols/main_menu.rs | Original menu/item insertion and submenu ownership (cycle/error checks), stable per-display item identity, MenuItem properties/roles/shortcut order/underscore escaping and source limits, valid UTF-8 truncation at byte cap, weak native lifetimes, actual surface main/dock MenuModel root sharing, content and signals, prepare/will_open/ready/closed/activated events and actual Seat serial recording for both selections. Existing generated Wayland transport and shared MenuModel. Root resource destruction clears only surfaces still holding that root; detached snapshots stay safe. |
| tests/main_menu_protocol_test.cpp | tests/xdg_shell_protocol.rs; main_menu.rs unit test | Four native socketpair groups exercise the six source cases, root tree/metadata, correct menu choice serial and actual standard/primary authorization, ready/item/menu updates, independent and shared main/dock roots, root replacement/lifetime, ownership/cycle and invalid native errors, additional property/role/submenu transfer. Byte-cap UTF-8 helper tested directly because oversized native wire messages may be rejected before dispatch. |

Production global registration, actual menu-bar/dock rendering and shell
session transport remain separate. Native idle timer regression retains its
source per-creation deadline assertion with greater scheduler headroom for
the cloud socketpair test; no idle implementation change.

## Stage 131 — Source preferences and input-method provider settings

| Source | Rust | Status |
|---|---|---|
| src/core/preferences.cpp/.h | src/core/preferences.rs | Original Cutefish configuration directory and process filenames with isolated test override; uses Lawn Toolkit XDG paths. |
| src/input/input_method_settings.cpp/.h | src/input/input_method_settings.rs | Original provider selection, XDG precedence including non-provider shadowing, recursive desktop discovery, strict source Exec quoting/escapes/field codes and executable checks, persisted selection, reselection restart, transient overrides and change signals with existing Toolkit Settings and Signal. |
| tests/input_method_settings_test.cpp | tests/input_method_settings.rs | Three original model test groups and preference-path isolation; additional quoting, hidden entries, running and override notifications. |

Native org.cutefish.InputMethod1 session D-Bus export and its fourth source
test are still pending: the pinned Toolkit D-Bus feature's dependencies
are not cached in this offline build. Launcher and text-input roles remain
separate. Fixtures use synthetic desktop entries; no real input method is
launched. Non-UTF-8 desktop entries are rejected by the Rust text parser.

## Stage 132 — Native input-method launcher

| Source | Rust | Status |
|---|---|---|
| src/core/process_environment.cpp/.h | src/core/process_environment.rs | Original snapshot of child environment; existing Rust OS strings avoid lossy conversion. |
| src/wayland/input_method_launcher.cpp/.h | src/wayland/input_method_launcher.rs | Original private adopted socketpair and exact native client identity, actual Toolkit Process/Timer, inherited WAYLAND_SOCKET and OOM drop, running notification, intentional disconnect/stop versus connection-loss retry, source bounded exponential retry and stable uptime reset, graceful termination and kill fallback, wait for previous child before replacement, safe callback retirement. Native ClientData revokes authorization immediately, then wakes the compositor loop for local process/timer work via eventfd. |
| tests/input_method_launcher_test.cpp; tests/input_method/launched_client.cpp | tests/input_method_launcher.rs | Five native socketpair and synthetic process groups cover source launched-only authorization/FD/process ID, initial launch plus five retries, environment refresh, immediate failure without native client/signal, delayed child exit before restart. |

Actual input-method-v2 registry filtering and shell integration follow
the native protocol manager; this stage tests the exact authorization gate
directly, not visibility of the not-yet-registered protocol. Test children
are isolated shell fixtures; no real input method is launched.

## Stage 133 — Source text-input and input-method transaction state

| Source | Rust | Status |
|---|---|---|
| src/wayland/protocols/text_input.h | src/wayland/protocols/text_input.rs | Original application state/edit contracts in UTF-8 bytes and v3 content units; 4000-byte limit, offsets on UTF-8 boundaries, rectangle overflow checks, invalid-state request behavior. |
| src/wayland/protocols/text_input_v3.cpp | src/wayland/protocols/text_input_v3.rs | Original pending/current enable and state, focus reset, refusal to replace another active text input, each commit increments serial, source transition result for relay, actual native delete/commit/preedit/done events, null empty preedit for GTK and done-only unfocused acknowledgement. |
| src/wayland/protocols/zwp_text_input_v1.cpp | src/wayland/protocols/zwp_text_input_v1.rs | Original hint/purpose mapping, XKB modifiers array, surrounding byte deletion offset, preedit underline/highlight/cursor and serial-bearing actual native edit events. |
| src/wayland/protocols/input_method.cpp/.h | src/wayland/protocols/input_method.rs | Original input-method transaction pending/current edit, state serial, stale/inactive commit rejection and pending reset, validated preedit and deletion, current preedit reset, source popup placement/flip/clamp with wide arithmetic. |
| tests/input_method_protocol_test.cpp | tests/input_method_protocol_state.rs | Six source transaction/validation/placement test groups plus native socketpair fixture for v1/v3 actual event order, text, null-preedit and serials. |

Native relay resource ownership and actual Seat focus/lifecycle,
input-method-v2 authorization, keyboard grabs, virtual keyboard and popup
scene integration remain pending. No incomplete production protocol global
is advertised; the socketpair test registers fixture globals solely to
exercise the actual generated event methods.

## Stage 134 — Native text-input v1/v3 relay and actual Seat focus

| Source | Rust | Status |
|---|---|---|
| protocols/input-method-unstable-v2.xml | protocols/input-method-unstable-v2.xml | Exact source XML and generated native input-method-v2 resource/event types ahead of complete privileged method global registration. |
| src/wayland/protocols/text_input.h; input_method.cpp/.h (relay) | src/wayland/protocols/input_method_relay.rs | Actual SeatObserver and source input-restriction gate, native client ownership, weak text objects/active context, idle-batched v1 updates, focus transition deactivation before text leave/enter, native method state/event transport, late/duplicate method attachment and current edit delivery interfaces. Method bind/request dispatch and keyboard/popup stage still pending. |
| src/wayland/protocols/text_input_v3.cpp | src/wayland/protocols/native_text_input_v3.rs; text_input_v3.rs | Actual native manager and text v3 dispatch, exact seat identity check, source focus and commit transitions, actual shared relay and source done/preedit events, native resource destruction. |
| src/wayland/protocols/zwp_text_input_v1.cpp | src/wayland/protocols/native_text_input_v1.rs; zwp_text_input_v1.rs | Actual native manager and text v1 dispatch, source SurfaceObserver attach/deactivate/detach and destruction, activation at actual focus, source modifier map/content updates/reset/commit and actual relay state. |
| tests/input_method_protocol_test.cpp | tests/text_input_native.rs | Actual socketpair v1/v3 client requests against real ProtocolState, native Seat and Surface: unfocused commit, focus, v1 precedence, v3 competing enable, disable/re-enable, UTF-8 surrounding and v1 content mapping, done/preedit after focus loss, focused surface destruction. |

Native input-method-v2 bind and requests, popup scene roles and grab/virtual
keyboard forwarding, host global registration and shell text inputs remain
pending. Only native text-input interfaces are explicitly registered in
the fixture; the incomplete privileged method global is not advertised.

## Stage 135 — Native input method v2, popup and virtual keyboard

| Source | Rust | Status |
|---|---|---|
| protocols/virtual-keyboard-unstable-v1.xml | protocols/virtual-keyboard-unstable-v1.xml | Exact source XML and native generated resource events/requests. |
| src/wayland/protocols/input_method.cpp/.h | src/wayland/protocols/native_input_method_v2.rs; input_method_relay.rs; input_method_popup.rs; keyboard_grab.rs; forwarded_keys.rs; virtual_keyboard.rs | Native per-seat method manager authorization/registry filter and exact seat checks, current/duplicate method state and invalid native request errors, actual v2 edit transactions; private input popup permanent surface role, native SurfaceObserver/scene reparent, visibility and relative rectangle; native keyboard grab keymap memfd, repeat/modifiers, current-generation Seat filter, bounded acknowledgment/held-repeat and paired-release policy; native virtual keyboard authorization/typist distinction, bounded exact current/recent keymap matching, actual Seat routing and release cleanup. |
| tests/input_method_protocol_test.cpp | tests/input_method_native.rs; forwarded_keys.rs | Real isolated native socketpair application + authorized method and separate typist. Source late/duplicate/reconnect, Unicode/stale commits, popup placement/visibility/role, keymap and repeat updates, previous keymap acceptance, native key grab and held-repeat forwarding, disable release pairing, restricted session, typist own key convention and held release; three bounded forwarding state unit tests. |

Privileged globals now have complete native request dispatch and are
explicitly registered in tests with native client identities. Actual
production ProtocolGlobals registration and session/launcher policy wiring,
shell text input/embedded GPUI host, and real desktop IME validation remain
separate; no real IME processes were launched.

## Stage 136 — InputMethod ProtocolGlobals ownership and launcher wiring

| Source | Rust | Status |
|---|---|---|
| src/wayland/protocol_globals.cpp/.h (input-method registration, start, X11 display, scene change and shutdown) | src/wayland/input_method_globals.rs | Source registration of all four native globals, launcher gate identity as the privileged authorizer and supplied security typist policy, actual popup layer/placement callback, settings running and command signals, optional initial override, process environment scrub, start-once, X11 restart guard, scene-change forwarding and orderly shutdown. Reuses existing Toolkit Process, timers, signal and Settings, no additional backend. |
| src/wayland/protocols/input_method.cpp/.h (native resource retirement) | src/wayland/protocols/input_method_relay.rs and native dispatch adapters | Complete per-relay native manager/text/method/popup/grab/keyboard resource tracking, remove on native destruction, disable Seat filter and observer, release held forwarded keys and retire all remaining native resources on shutdown; closed relay entries pruned after last actual resource destruction. |
| tests/input_method_launcher_test.cpp; tests/input_method_protocol_test.cpp | tests/input_method_native.rs | Isolated actual launched test executable obtains its two privileged native globals through the private inherited Wayland connection, reports native registry access, settings running signal and override, current X11 environment restart, untrusted ordinary app cannot see privileged globals, persisted selection stops process, shutdown retires actual bound native text resource and removes globals. |

Session D-Bus settings export remains pending the unavailable pinned
Toolkit D-Bus dependencies. The input-method portion of ProtocolGlobals is
ready for the future full production compositor host registration; other
ProtocolGlobals responsibilities and the embedded shell text bridge are
separate. No real IME, X11 server or desktop session is touched in tests.

## Stage 137 — Embedded Shell text-input bridge

| Source | Rust | Status |
|---|---|---|
| src/shell/shell_text_input.cpp/.h | src/shell/shell_text_input.rs | Source resource-less text input on the existing native relay, actual internal Surface focus and window identity, native Toolkit TextInputState/TextInputEvent types, source purpose/caret rounding, change cause, preedit/deletion/commit delivery, focus/detach/window destruction. Explicit stable relay identity distinguishes a native text resource from an embedded text object and still deactivates during weak object retirement. |
| src/wayland/protocols/text_input.h (resource-less contract) | src/wayland/protocols/input_method_relay.rs; native_text_input_v1.rs; native_text_input_v3.rs | Shared source TextInput identity and lifetime support for both native resource and resource-less shell; native paths continue using original resource identity. |
| tests/input_method_protocol_test.cpp (relay eligibility); embedded host integration | tests/input_method_native.rs | Actual Toolkit EmbeddedWindow state-change notifications, real Seat and internal Surface, native method socketpair delivering Unicode edit to the ShellWindow text-event interface. Purpose and fractional caret geometry, input-method cause, keyboard/Seat focus, unfocused updates, window destruction and resource-less destructor deactivation verified. |

The concrete ShellWindow and GPUI event delivery backend are still a host
integration dependency. The test uses actual Toolkit state/notifications
and native IME wire events, with an isolated ShellWindow text-event receiver;
it does not claim a real GPUI text field or live desktop IME.

## Stage 138 — Original compositor command-line options and logging

| Source | Rust | Status |
|---|---|---|
| src/core/compositor_options.cpp/.h | src/core/compositor_options.rs | Original option names/defaults/version/description, repeatable lists and headless validation, exact shared OutputScale and Toolkit numeric/command-line parser, source optional XWayland option availability (host supplies actual compiled frontend support), positive animation duration, inherited ready descriptor validation and CLOEXEC without taking ownership, source portal-backend-plus-explicit-capture allowlist. None of these options starts a backend until the production host exists. |
| src/core/logging.cpp/.h | src/core/logging.rs | Original named categories and rule application using existing Toolkit LogCategory and logging registry, with lazy lifetime-safe category initialization. |
| tests/core_test.cpp (options/logging) | tests/compositor_options.rs | Five source test groups for defaults and frontend availability, options/repeated/capture lists, invalid values, native pipe ready descriptor, named category rules and actual handler-formatted line. Preferences and child environment were covered by stages 131/132/136. |

Production executable/CompositorShell invocation and build-configured paths
remain separate. The portal executable is supplied by the actual host
build configuration, not discovered by PATH or inferred from the operator's
session. No real privileged capture or control action is performed.

## Stage 139 — Original Look pack reader

| Source | Rust | Status |
|---|---|---|
| src/core/look.cpp/.h | src/core/look.rs | Original built-in fallback, XDG look path and traversal rejection, exact per-component optional values/ranges and source JSON parser semantics through existing Toolkit Value, dock scalar or three-point material ramps, RGBA hex/array colors and alpha floors, material depth/profile/rim, radius/shadow, presence springs and exponents, Control Center modules/media/frost/appearance/colors/artwork and OSD positioning. No new material or renderer is introduced. |
| tests/look_test.cpp | tests/look.rs | All fifteen source test groups: missing/broken/empty, component independence, scalar and ramp values, invalid and partially valid values, pack-relative icons, both presence springs, module/media/frost styles, appearance alpha floors, on-state/OSD style, separate light/dark colors. Fixtures are isolated temporary JSON files. |

The original shell style consumer, glass presence animation and actual
component views are separate; this stage ports only the source Look model
and reader.

## Stage 140 — Original Shell glass and Look application

| Source | Rust | Status |
|---|---|---|
| src/shell/shell_data.cpp/.h | src/shell/shell_data.rs | Source build-configured shell data path and test override, exact original 24.8 fixed material rounding and 16-bit color rounding, FishUI and popup defaults using the already ported actual renderer GlassParams. The default install prefix is the original CMake default; production packaging can set CUTEFISH_SHELL_DATA_DIR at build. |
| src/shell/shell_style.cpp/.h | src/shell/shell_style.rs | Original active Look styles/generation, per-component material override, bevel-to-depth behavior and separate explicit depth/profile/rim, light/dark tint conversion, Control Center module/media inheritance, original Reduce Transparency precedence via actual renderer opaque_backdrop(), whole-pixel component radius. |
| tests/shell/shell_style_test.cpp | tests/shell_style.rs | All seven source tests plus source glass quantization, generation, media and data path coverage; original renderer GlassParams are used directly, without new material implementation. |

Component views and native host install/assets remain separate; no live shell
visual is asserted by these material tests.

## Stage 141 — Source GlassPresence channels and frame-paced animator

| Source | Rust | Status |
|---|---|---|
| src/shell/glass_presence.cpp/.h | src/shell/glass_presence.rs | Original analytically solved, normalized critically damped presence spring, independent lens/tint/rim/blur/opacity/transform channels, thin-lip and final fade rules, actual existing GlassParams/BackdropItem material and aura updates. Source show/hide/reversal, duration scaling, deferred gone callback and generation cancellation use the existing Toolkit Animation and per-window FrameClients registration, with weak lifetime and no separate refresh loop. |
| tests/shell/glass_presence_test.cpp | tests/glass_presence.rs | All five original pure spring/material test groups plus real Toolkit frame registration, deterministic ticks, reversal, stale deferred callback cancellation, final destruction callback and frame unregister on drop. |

Actual Control Center/OSD component windows must supply their native Toolkit
FrameClients (as the source window supplies its FrameClient); the full
embedded shell host and live interactive display remain separate.

## Stage 142 — Source Dock metrics, magnification and slot presentation

| Source | Rust | Status |
|---|---|---|
| src/shell/dock/dock_metrics.h | src/shell/dock/dock_metrics.rs | Original integer icon scaling, gaps, paddings, dot area, thickness, bounce, end room, length and fractional drawn-metric interpolation. |
| src/shell/dock/dock_magnification.cpp/.h | src/shell/dock/dock_magnification.rs | Exact continuous integrated cosine-displacement profile, source peak/3.5-slot radius, tracked/held/suppressed/fade state and closed-form damped focus spring, original one-frame cap using the same DockPresentation constant. |
| src/shell/dock/dock_presentation.cpp/.h | src/shell/dock/dock_presentation.rs | Original keyed rows, leaving entries, separate cell/gap/appearance tweens, slot removal/placeholder and pinned gap, dropped icon settling, source pitch/section resize, delayed reveal and opening easing, per-window actual Toolkit FrameClients with weak lifetime and callback on final removal. |
| tests/shell/dock_magnification_test.cpp; tests/shell/shell_components_test.cpp (standalone presentation cases) | tests/dock_magnification.rs; tests/dock_presentation.rs | All twelve source magnification cases plus metrics, three source standalone presentation timing/removal/reveal cases and a real frame registry drag/resize contract. |

The concrete DockWindow/DockIcon views, settings/model and shell input/scene
registration are separate. These tests exercise the source geometry and
actual frame-client registration, not a live Dock window.

## Stage 143 — Source shell file thread and persisted Dock settings

| Source | Rust | Status |
|---|---|---|
| src/shell/common/file_thread.cpp/.h | src/shell/common/file_thread.rs | Original serial file worker using the existing Toolkit ThreadPool with one worker, native main-loop result delivery and cancellation, wait barrier, and fresh shared Settings read/write so components do not overwrite each other's keys. |
| src/shell/dock/dock_settings.cpp/.h | src/shell/dock/dock_settings.rs | Original async load with immediate defaults, write absent keys, source ready-before-field notification order, direction/style/visibility/minimize effect and tint handling, independent 300ms icon and magnification saves via Toolkit Timer, shared file ordering. Unknown stored direction/visibility discriminants remain explicit instead of invalid Rust enum values. |
| tests/shell/dock_test.cpp (settings subset) | tests/dock_settings.rs | Isolated source defaults and ready load/write, field signals and cross-component key retention, source magnification independent of icon size and delayed persistence. |

Dock D-Bus export, model, concrete views and production host registration
remain separate. Tests use only temporary settings files.

## Stage 144 — Source Dock material and radius

| Source | Rust | Status |
|---|---|---|
| src/shell/dock/dock_window.cpp/.h (material helpers) | src/shell/dock/dock_material.rs | Original 21-sample tint pace, monotonic Hermite ramp, premultiplied tint, Look overrides and classic defaults, separate opaque-backdrop material, corner radius ratio and whole-device step. Uses existing Look, Toolkit Theme and renderer GlassParams; source 16-bit component/24.8 rounding retained. |
| tests/shell/shell_style_components_test.cpp (Dock material subset) | tests/dock_material.rs | Source Dock Look override and classic parity in both themes, opaque policy and premultiplied zero-alpha tint, exact endpoints and device step. |

Concrete DockWindow and scene/GPUI view integration remain separate; no
live Dock visual is asserted.

## Stage 145 — Source Dock window geometry, fitting and rounded region

| Source | Rust | Status |
|---|---|---|
| src/shell/dock/dock_window.cpp/.h (geometry and input helpers) | src/shell/dock/dock_window_layout.rs | Original output/work-area geometry, floating and docked edge gaps, fractional-scale device steps, animated from-icon thickness, independent magnified reach, rounded pixel input region using actual Toolkit Region. |
| src/shell/dock/dock_window_layout.cpp (fitting helpers) | src/shell/dock/dock_window_layout.rs | Original metric fit loop retaining 0.8-slot end room and separate section count, aspect-fit thumbnail alignment and pixel placement relative to settled geometry. Uses actual asynchronous DockSettings and existing DockMetrics. |
| tests/shell/shell_components_test.cpp (geometry subsets) | tests/dock_window_layout.rs | Docked flush on all three edges, floating fractional-scale and no-output geometry, crowded fit and magnification independence, input-region shape and thumbnail rounding. |

Stateful item presentation/placement, strut/scene synchronization and the
concrete native DockWindow remain separate. Tests do not claim a live view.

## Stage 146 — Source Dock animated layout state

| Source | Rust | Status |
|---|---|---|
| src/shell/dock/dock_window_layout.cpp (metrics, layout start and resting panel) | src/shell/dock/dock_layout_state.rs | Original animated metrics and centered panel with half-pixel bias, independent minimized section and trailing extent, resize interpolation and device placement relative to the settled layout. Uses actual DockPresentation models and their frame clients. |
| tests/shell/shell_components_test.cpp (rest panel and metric animation subsets) | tests/dock_layout_state.rs | Original launchpad/two-pins/trash panel size and edge offset, fractional-scale animated resize with real Toolkit frame ticks and stable final center. |

Concrete icon views, native ShellWindow callbacks and scene updates remain
separate; the port does not claim a live desktop.

## Stage 147 — Source Dock magnified icon and divider layout

| Source | Rust | Status |
|---|---|---|
| src/shell/dock/dock_window_layout.cpp (slot placement and drawn panel), src/shell/dock/dock_window.cpp (magnification field) | src/shell/dock/dock_icon_layout.rs | Original rest and drawn slot geometry, independent icon scale/opacity, minimized landing/reveal and trash placement, stable gap, maximum reach, raster size, primary/trailing dividers and matched expanded panel boundary. Uses actual DockPresentation, DockLayoutState and DockMagnifier with Toolkit geometry. |
| src/shell/dock/dock_icon.cpp/.h (magnifiedIconRect) | src/shell/dock/dock_icon_layout.rs | Source icon growth anchored to bottom, left or right edge. |
| tests/shell/shell_components_test.cpp (magnification geometry subset) | tests/dock_icon_layout.rs | Real presentation rows and magnifier ticks: exact 96px focus peak, unchanged rest geometry, anchored baseline, constant 16px gap, contiguous slots, divider sizing and edge anchors. |

Live icon artwork, input/scene updates, tooltip and animation handoff are
separate. The tests do not assert a live dock render.

## Stage 148 — Source Dock input band, glass and exclusive zone

| Source | Rust | Status |
|---|---|---|
| src/shell/dock/dock_window.cpp/.h (inputBand, primaryGeometry, updateGlass, updateStrut) | src/shell/dock/dock_surface_geometry.rs | Original rounded input band plus physical edge gap with tracking-only reach, primary geometry translation, docked-only glass extension past screen edge, radius clamp and actual Surface pending material API. Original visibility and thickness policy applied through actual WindowManager exclusive-zone API. |
| tests/shell/shell_components_test.cpp (input, material, strut subsets) | tests/dock_surface_geometry.rs | Source idle/active input bounds and corner hit tests, actual Surface input and glass commit, all three docked glass edge extensions, actual manager work-area changes and hide/yield behavior. |

The concrete ShellWindow host controls commits, input delivery and the
exclusive-zone token lifetime; the tested APIs do not require a live desktop.

## Stage 149 — Source Dock minimize/restore slot geometry

| Source | Rust | Status |
|---|---|---|
| src/shell/dock/dock_window_layout.cpp (minimizedSlot, applicationSlot, magnifiedSlot, shownIconRect, closingSlot and sent-target cache) | src/shell/dock/dock_minimize_geometry.rs | Original predicted settled slot, continuous magnification and cross-edge anchor, aspect-fit thumbnail, narrowing only along the dock during restore, deduplication of sent targets and actual Window::set_minimized_geometry_panel via WindowManager. |
| tests/shell/shell_components_test.cpp (minimize/restore geometry subsets) | tests/dock_minimize_geometry.rs | Predicted next slot matches settled slot after insertion, closing thumbnail preserves its cross-axis geometry, actual manager panel timing/offset and unchanged-target deduplication. |

Target selection from DockModel/MinimizedWindows task state, restore timeout
and handoff lifecycle remain distinct tasks; no live animation is asserted.

## Stage 150 — Source TrashMonitor mount and trash scan

| Source | Rust | Status |
|---|---|---|
| src/shell/dock/trash_monitor.cpp/.h (look and mount helpers) | src/shell/dock/trash_scan.rs | Original mountinfo escapes, latest overmount, system/storage type exclusions, access checks, sticky and owned non-symlink trash roots, device/inode deduplication, home and volume files check and watch targets. Uses existing Rustix access and standard Unix metadata; non-UTF8 names are preserved. |
| tests/shell/dock_test.cpp (trash scan subsets) | tests/trash_scan.rs | Isolated mount table, escaped and non-UTF8 mount names, home/volume full state, memory and remote volume exclusion, last overmount, sticky shared trash and symlink rejection. |

Worker lifecycle, file watches, debounce/retry and D-Bus actions remain
separate. No real user trash is scanned or modified by tests.

## Stage 151 — Source asynchronous TrashMonitor

| Source | Rust | Status |
|---|---|---|
| src/shell/dock/trash_monitor.cpp/.h (worker, watches, retry) | src/shell/dock/trash_monitor.rs | Original async look on Toolkit global ThreadPool, coalesced pending scan, per-directory filtered FileWatch, 40ms debounce, unreadable directory policy and 2–60s retry, procfs EPOLLPRI watch via actual EventLoop and owned descriptor, original emptyChanged notification and weak lifetime. |
| tests/shell/dock_test.cpp (monitor subsets) | tests/trash_monitor.rs | Original any-trash full/empty transitions on genuine worker and inotify, parent creation, source execute-only unreadable parent without retry, and monitor-drop callback retirement; all directories temporary. |

FileManager D-Bus actions remain pending; no test touches an actual user
trash or performs a destructive operation.

## Stage 152 — Source TaskWindows and actual WmTaskWindows

| Source | Rust | Status |
|---|---|---|
| src/shell/common/task_windows.h | src/shell/common/task_windows.rs | Source task data, menu identity and exact change bits, signals, snapshot and action interface. |
| src/shell/common/wm_task_windows.cpp/.h | src/shell/common/wm_task_windows.rs | Actual WindowManager, Window and root Surface observers, original ordered application windows and shell/popup exclusion, MRU active task resolution with transient-root and off-taskbar semantics, menu updates, minimize snapshots and landing/restore signals, action lookup after each potentially destructive step, safe weak observer lifecycle. |
| tests/shell/wm_task_windows_test.cpp | tests/wm_task_windows.rs | Four original cases (application announcements, state/changes/actions, off-taskbar active history and nested transient parent), plus actual menu address registration, responsiveness/icon flags, root observer drop and removal. |

The runtime consumers DockModel, task manager and native views remain
separate; tests exercise the actual manager and hierarchy without a desktop.

## Stage 153 — Source RegistryApplications and process info

| Source | Rust | Status |
|---|---|---|
| src/shell/common/applications.cpp/.h | src/shell/common/applications.rs | Original application source interface, actual Toolkit ApplicationRegistry and icon cache, locale-sorted no-runner installed bundle inclusion, native icon watches to depth three, 200ms reload debounce and weak subscriptions. The existing registry handles desktop entries and bundle resolution. |
| src/shell/common/process_info.cpp/.h | src/shell/common/process_info.rs | Original procfs argv script-interpreter selection (including -c/-e/-m exclusion), executable basename, last closing-parenthesis parent PID parse and missing process defaults. Converts non-UTF8 argv to lossy text at the text-only interface. |
| tests/shell/shell_common_test.cpp (RegistryApplications case), source process helpers | tests/registry_applications.rs; tests/process_info.rs | Original installed bundles without runner and with runner without duplication, genuine nested icon watcher/reload, script and parent PID parsing with isolated synthetic procfs files. |

TaskManager grouping is a separate integration. The tests use temporary
registry entries, icon trees and synthetic process data.

## Stage 154 — Source TaskManager grouping and process claims

| Source | Rust | Status |
|---|---|---|
| src/shell/common/task_manager.cpp/.h | src/shell/common/task_manager.rs | Original first-scan readiness gating, claimed desktop id and unknown task grouping, arrival/group order, precise change flags, re-resolution and content-based identity across registry scans, process claims and bounded ancestor lookup, signal ordering. Uses actual WmTaskWindows and RegistryApplications, existing source ProcessInfo with injectable readers. |
| tests/shell/shell_common_test.cpp (TaskManager cases) | tests/task_manager.rs | Four source case groups: first scan gating, grouped window changes and removals, unchanged versus renamed desktop entry rescan, process ancestry, claim/release and fallback. Uses real registry scans and real manager/window notifications, with isolated proc readers. |

Running application D-Bus endpoints, launcher runtime and concrete DockModel
remain separate. No active user process is examined by the tests.

## Stage 155 — Source launch fallback, persisted pins and model signals

| Source | Rust | Status |
|---|---|---|
| src/shell/common/app_launcher.cpp/.h (invalid/unavailable runtime fallback) | src/shell/common/app_launcher.rs | Original direct desktop-command and argv handling, working directory, XDG activation token, MIME open-URI fallback through actual Toolkit Process and MIME APIs. D-Bus AppRuntime launch/quit and FileManager calls remain pending; invalid-bus behavior is explicit. |
| src/shell/common/list_model.h | src/shell/common/list_model.rs | Original post-mutation inserted/removed/moved/data-change/reset signals using Toolkit Signal. |
| src/shell/dock/dock_model.cpp/.h (pinned_applications) | src/shell/dock/pinned_applications.rs | Original default IDs and missing versus explicitly empty saved list, ordered persistence on existing serial FileThread without overwriting other settings. |
| Source launcher and Dock settings regressions | tests/app_launcher.rs; tests/pinned_applications.rs | Native detached isolated child preserves token/cwd/argv; missing/empty/ordered pins and shared configuration keys. |

No real GUI app, session bus or user configuration is modified by these
tests. Concrete DockModel and native runtime integration remain distinct.

## Stage 156 — Source Dock model with actual tasks and registry

| Source | Rust | Status |
|---|---|---|
| src/shell/dock/dock_model.cpp/.h (data, load, group, install checks and ordering) | src/shell/dock/dock_model.rs | Original DockItem state, fixed Launchpad, missing/duplicate/default pin handling, asynchronous saved-pin and registry readiness gates, actual TaskManager and RegistryApplications, window icon/title/active state and removal, missing bundle preservation, source 3s uninstall grace, pin/unpin, window/running grouping, reorder/drop/insert with section signals and persisted order. The source optional RunningApplications is absent in this stage. Explicit Theme input matches future host theme notifications. |
| tests/shell/dock_test.cpp (model subsets) | tests/dock_model.rs | Source pin load and defaults, disappearing/reappearing bundle retained, pin/move/drop/insert order, actual window group/active/icon/removal state. All registry and pin files temporary. |

Click/launch/quit and MIME actions, optional windowless running applications,
native DockHost and live theme notification are separate.

## Stage 157 — Source DockModel window and launch actions

| Source | Rust | Status |
|---|---|---|
| src/shell/dock/dock_model.cpp/.h (click, raise, activate, launch, quit and file actions) | src/shell/dock/dock_model.rs | Original clicking and cycling across actual TaskWindows, unhide and active index, per-window title and dock menu, Launchpad callbacks, no desktop-entry command fallback, startup notification, source MIME inheritance and wildcards, deduplicated quit via WindowManager and 3s runtime quit timer. ApplicationLauncher retains source direct fallback; no fabricated runtime. |
| tests/shell/dock_test.cpp (actions subsets) | tests/dock_model.rs | Actual manager click/cycle/unhide/activation and safe quit callback deduplication, Launchpad and startup notifications with isolated benign child, source MIME acceptance/refusal and unknown app launch refusal. |

Optional windowless RunningApplications, actual runtime/file-manager D-Bus
transport and live views remain separate.

## Stage 158 — Source minimized-window model and Dock aggregate

| Source | Rust | Status |
|---|---|---|
| src/shell/dock/minimized_windows.cpp/.h | src/shell/dock/minimized_windows.rs | Original task/model/setting subscriptions, landed and flown-in flags, hidden minimized retention, 600ms fallback through real Toolkit Timer, thumbnail/title/aspect, rows and restore callback order, area toggle and move/close/activation. |
| src/shell/dock/dock.cpp/.h (original no-bus construction) | src/shell/dock/dock.rs | Actual DockSettings, DockModel, MinimizedWindows and TrashMonitor share the source task manager/settings file and original primary geometry signal. Preserves no-bus registration failure and file thread barrier without fabricating an exported service. |
| tests/shell/dock_test.cpp (minimized model/aggregate subsets) | tests/dock_model.rs | Real window manager minimize and snapshot signal, landing fallback, restore callback, area off/on and hidden retention; actual aggregate shares settings and models with temporary trash/mount sources. |

The native DockWindow view, RunningApplications and D-Bus service export
remain separate. No live desktop animation or real trash is asserted.

## Stage 159 — Source application badge state, count geometry and Unicode matching

| Source | Rust | Status |
|---|---|---|
| src/shell/common/application_badges.cpp/.h (decoded updates) | src/shell/common/application_badges.rs | Original launcher URI desktop id, ASCII case normalization, typed signed/unsigned count conversion and saturation, visibility semantics, last sender ownership and disappearance notification. Native D-Bus subscription remains pending. |
| src/shell/common/count_badge.cpp/.h (text and placement) | src/shell/common/count_badge.rs | Original count limit, height, font size, measured-ink pill and label baseline geometry with actual Toolkit geometry. Native label measurement and paint await views; no fabricated glyph metrics. |
| src/shell/common/text_match.cpp/.h | src/shell/common/text_match.rs | Actual original system ICU simple case folding and root-locale UTF-16 lowercase/overflow retry via narrowly checked stable C calls. Uses already locked libloading 0.8.9, no new dependency version. Loads system libicuuc with versioned C symbols; runtime ICU is required as in source. DockModel now uses original native lowercase for icon lookup and quit deduplication. |
| tests/shell/shell_common_test.cpp (badge/text cases) | tests/application_badges.rs; tests/text_match.rs | Source badge URI/count/sender transitions and 99+ formatting, measured placement, original accented/Greek simple fold, contextual lowercase, UTF-16 expansion retry and emoji. Actual DockModel regressions run against ICU. |

Badge D-Bus transport and native live badge views remain distinct.

## Stage 160 — Source DockWindow model-to-layout rows

| Source | Rust | Status |
|---|---|---|
| src/shell/dock/dock_window_layout.cpp (rebuild/resize/layoutItems) | src/shell/dock/dock_window_rows.rs | Connects actual Dock model, minimized entries, badges, TrashMonitor and native Toolkit DockPresentation FrameClients to keyed icon metadata, original leaving row geometry and retirement identities, existing animated layout/field, panel/input/glass/strut geometry. The native DockIcon view owns paint and delayed view destruction; no synthetic window or pixels. |
| tests/shell/shell_components_test.cpp (Dock rebuild/retire and geometry subsets) | tests/dock_model.rs | Actual aggregate, model changes, frame ticks and original panel size, icon counts and leaving geometry, retirement after frame completion, magnified raster size and glass geometry. |

Source host callbacks, concrete DockIcon paint/interaction, compositor
surface and embedded-window integration are still pending.

## Stage 161 — Source DockWindow subscriptions and native per-window frame clients

| Source | Rust | Status |
|---|---|---|
| src/shell/dock/dock_window.cpp/.h (model/settings signals, MagnificationFrames, announceGeometry) | src/shell/dock/dock_window_controller.rs | Actual Dock aggregate and model signals, initial load completion before enabling animations, source rebuild-versus-resize policy, badge/trash and setting events, native per-window Toolkit FrameClient for magnification and touch-leave, primary geometry notification and source next restore collapse duration. Nested presentation callbacks are drained in the same originating call without holding conflicting borrows. |
| tests/shell/shell_components_test.cpp (Dock layout event subsets) | tests/dock_model.rs | Real aggregate and model notifications, automatically resized/rebuilt rows, native frame ticks retire leaving entries, settings and badge changes, primary geometry remains stable during magnification, touch input returns to rest and weak controller removal. |

The host supplies the actual FrameClients and consumes geometry updates.
Concrete native DockIcon/ShellWindow paint, pointer grabs, strut-settle timer
and restore-target handoff remain pending.

## Stage 162 — Source shell PanelBuffer and BitmapBuffer in native Surface

| Source | Rust | Status |
|---|---|---|
| src/shell/shell_window.cpp (PanelBuffer and BitmapBuffer) | src/compositor/shell_buffer.rs; src/shell/shell_window_frame.rs | Actual native SurfaceBuffer adapter shares the existing frame PanelBuffer identity/texture, retains source storage and never exposes CPU pixels or scanout for a panel. Owned bitmap buffer converts to source premultiplied ARGB32 and lends scoped BGRA pixels. |
| src/compositor/surface.cpp (updateTexture shared texture path) | src/compositor/surface.rs; src/compositor/texture_upload.rs | Original direct texture sampling without upload or CPU readback for a compositor-owned panel, distinct from the existing DMA-BUF/scanout path. Missing panel texture clears as source; guarded SHM path unchanged. |
| Source panel and bitmap rendering | tests/surface_texture.rs | Actual native Mesa GLES shared texture pointer/name identity, reattaching replaced texture on the same panel and real captured red/blue pixels; owned bitmap conversion and actual captured pixels, existing SHM regressions. |

This connects real GPU textures to the native scene, not the still-pending
GPUI EmbeddedWindow/PanelTexture producer or physical DRM device.

## Stage 163 — Native ShellWindow surface lifecycle and source popup placement

| Source | Rust | Status |
|---|---|---|
| src/shell/shell_window.cpp/.h (native compositor role/metadata, geometry, blur/input, zones and lifetime) | src/shell/shell_window_surface.rs | Actual Surface and ShellSurface toplevel ownership, role/metadata/position, focus policy, edge reach, input/glass, exclusive zone, source provided-buffer show/hide and viewport/commit, ordered native teardown. Actual supplied SurfaceBuffer is retained, not fabricated. |
| src/shell/shell_window.cpp (placePopup) | src/shell/shell_popup_geometry.rs | Source separate edge rounding/minimum anchor size, offset, flip/slide/resize masks and unbounded no-adjustment policy, actual Toolkit PopupPlacement and existing WaylandPositioner relative to parent work area. |
| Native role and popup regressions | tests/shell_window_surface.rs; tests/shell_popup_geometry.rs | Real ShellSurface maps a supplied bitmap buffer, metadata, input/glass and source work area, hide/reshow and teardown; popup rounding, unconstrained and constrained flip geometry. |

The actual EmbeddedWindow/PanelTexture host, placeholder buffer scheduling,
scale, popup role lifecycle, input and window observation are still separate.

## Stage 164 — Native ShellWindow popup role and recursive visibility

| Source | Rust | Status |
|---|---|---|
| src/shell/shell_window.cpp (popup constructor, setPopupBounds/place, grab, acceptsInput, hide and destruction) | src/shell/shell_window_surface.rs | Real ShellSurface popup role, parent-relative source positioner, source no-override position/size/dialog for popup, native shell grab and input region, weak logical child visibility hierarchy; hides/detaches descendant buffers before native parent teardown. |
| src/shell/shell_window.cpp (activate, setBackgroundBlurItems, setContentGlass) | src/shell/shell_window_surface.rs | Original Capture/Picker keyboard grab versus normal activation, and existing native backdrop/content glass setters with source visible commit policy. |
| Native popup regression | tests/shell_window_surface.rs | Real supplied popup buffers and nested native windows: parent-relative geometry, reposition propagates to descendants, shell grab and input toggles, parent hide detaches buffers and removes grabs, reshow and parent destruction. |

Native close callbacks are exposed as before; actual toolkit popup dismissal
callback routing and EmbeddedWindow geometry, output scale, real producer and
render scheduling are not yet connected.

## Stage 165 — Toolkit EmbeddedWindow state and native scale/activation

| Source | Rust | Status |
|---|---|---|
| src/shell/shell_window.cpp (owned toplevel toolkit window, borrowed popup window, setSize, place/setPopupBounds) | src/shell/shell_window_surface.rs | Owns the real pinned Lawn Toolkit EmbeddedWindow state. Accepts an existing popup EmbeddedWindow with its original placement, grabbing flag and rounded size, writes parent-relative popup geometry back to that same instance. |
| src/shell/shell_window.cpp (updateScale, observeWindow, onWindowActivationChanged/onWindowDestroying) | src/shell/shell_window_surface.rs | Real manager output observer selects named output or containing output, first-output fallback and parent/default scale; propagates to popup descendants using actual EmbeddedWindow scale and backing pixel dimensions. Actual native Window observer tracks activation and destruction with weak lifetime and observer removal. |
| Native EmbeddedWindow state regression | tests/shell_window_surface.rs | Exact same borrowed popup instance, fractional geometry rounding, logical dimensions and real Toolkit DPR changes 1.5→2, output-name fallback, native activation/deactivation, hide and remap. |

The pinned Toolkit EmbeddedWindow is host state, not a native GPUI producer;
it does not yet expose source setScreenSize. Actual host layout/draw/input,
toolkit dismissal callbacks, native frame scheduling and empty PanelBuffer
resize commits remain to be connected; native WindowManager remains single
output in this slice.

## Stage 166 — Native ShellWindow commit and real GPU panel replacement

| Source | Rust | Status |
|---|---|---|
| src/shell/shell_window.cpp (commit, first show, size and scale changes) | src/shell/shell_window_surface.rs; src/compositor/shell_buffer.rs | Real empty native PanelBuffer at the Toolkit device-pixel size until frame production, actual attachment/viewport/commit, replacement on DPR/logical size changes, reuse on hide/reshow. Output observer can commit the actual surface in the same native hierarchy. A single owned enum distinguishes a native panel from a supplied buffer. |
| src/shell/shell_window.cpp (produceFrame buffer identity and device damage portion) | src/shell/shell_window_surface.rs | Existing ShellPanelBuffer/PanelBuffer stores a genuinely supplied GlTexture without copying pixels. Existing same-size placeholder/texture keeps its identity, damaged rects are attached on same-size production, new size creates a new buffer. Hidden window rejects a late texture. |
| Native GPU panel regression | tests/surface_texture.rs | Real Mesa GLES GlTexture transfer into mapped native ShellWindow; placeholder has no CPU pixels, same adapter identity for red/blue texture, actual native GlTexture pointer identity, DPR resize 4×3→6×5 logical viewport unchanged, logical resize to 5×4 uses 8×6 backing, hide/reshow and late frame. |

This connects the source native commit and texture-replacement portion. Actual
GPUI PanelTexture producer, frame-starting/producing guard during a native
producer callback, WindowRenderer scheduling and PanelBatch are still separate.

## Stage 167 — ShellWindow native cursor and source seat cursor mapping

| Source | Rust | Status |
|---|---|---|
| src/shell/shell_window.cpp (setCursor, cursor and cursorSurface, ordered destruction) | src/shell/shell_cursor.rs; src/shell/shell_window_surface.rs | Owned native cursor Surface detached from normal scene, actual premultiplied BitmapBuffer, full buffer damage and source integer scale clamp. Reuses buffer for same image/scale even if hotspot changes, keeps image surface across shape-only changes, destroys before the shell role. |
| src/shell/shell_input.cpp (seatCursor and applyCursor) | src/shell/shell_cursor.rs | Exhaustive original Toolkit→seat shape mapping including Blank/Hidden and Image/Default; applies actual Pointer image/hotspot or requested semantic cursor only when the shell surface owns native pointer focus. |
| Native cursor regression | tests/shell_cursor.rs | Real native pointer focus/hotspot, detached/reparented cursor surface, buffer identity on hotspot change and replacement on scale, shape override, Toolkit fallback and teardown. |

The native cursor path is connected to existing ShellWindow and Pointer.
The full ShellInput pointer delegate, automatic cursor-change callback routing,
keyboard/touch and actual Toolkit/GPUI event dispatch are still separate.

## Stage 168 — ShellHost source popup blur and Toolkit theme

| Source | Rust | Status |
|---|---|---|
| src/shell/shell_host.cpp (blurChanged, frameStarting) | src/shell/shell_window_surface.rs | Reads actual pinned Toolkit EmbeddedWindow blur rectangle, radius and path. Rounds independent edges and radius as source, applies original dark/light popupGlass material to actual native Surface; tracks previous theme only for Toolkit-driven blur and reapplies on frame-start theme change. |
| src/shell/shell_host.cpp (popupShown preexisting blur) | src/shell/shell_window_surface.rs | Source host pre-show positive-size blur rule before the first actual native popup surface commit. Caller supplies the real Toolkit Theme. |
| Native host blur regression | tests/shell_window_surface.rs | Actual Toolkit state set before popup show, native committed blur geometry, path, radius and original light/dark material, zero geometry clearing, unrelated parent native glass not overwritten by theme change. |

Native operations are real; the actual ShellHost EmbeddedHost callback
registry, Toolkit popup release/deferred cleanup, text/drag routing,
GPUI producer and native frame scheduling are not yet connected.

## Stage 169 — Source menubar clock format through native ICU

| Source | Rust | Status |
|---|---|---|
| src/shell/menubar/clock_format.cpp/.h | src/shell/menubar/clock_format.rs | Actual native ICU4C date/time skeleton generator (EEEMMMd, Hmm or hmm). Source conversion to Toolkit locale tokens, independent quoted literals, doubled apostrophes, comma stripping, day-period/hour aliases, unsupported-field/failure fallback and unquoted seconds detection. Scoped native generator lifetime. |
| Native ICU loading shared with original shell text match | src/shell/common/native_icu.rs; src/shell/common/text_match.rs | Existing system runtime version-suffixed symbols reused via one loader, matching library lifetime; no extra Rust locale data or duplicate date formatter. |
| Source clock tests | tests/menubar_clock_format.rs | Exact ICU 76 locale patterns for US, Chinese, Spanish and Russian, source apostrophe/unsupported-field/seconds cases, narrow no-break space and fallback. |

The original skeleton generation and pattern conversion are native. The pinned
Toolkit native-locale DateTime formatting requires the ICU development pkg-config
files unavailable in this environment; its existing formatter is not duplicated.
The live menubar clock view/timer and complete source DateTime→label tests remain
separate.

## Stage 170 — Native ApplicationMenu for the source no-bus path

| Source | Rust | Status |
|---|---|---|
| src/shell/menubar/application_menu.cpp/.h (native mainMenu selection, title, commit and actions) | src/shell/menubar/application_menu.rs | Actual existing WmTaskWindows/TaskManager model and Toolkit zero-delay single-shot timer coalesce active/title/menu/registry changes. Source desktop title, desktop entry → native application-role label → window title priority, native Surface MenuModel retention through switched signal, separate titleChanged signal, native quit/hide/hide-other routing. |
| Native model regression | tests/task_manager.rs | Real WindowManager, WmTaskWindows, isolated application registry, native Surface mainMenu seam: burst switch, precedence, mnemonic removal, title-only versus model change, old menu retained during switch then released, desktop selection and actual hide/hide-other state. |

Implements the original optional session-bus-absent path. D-Bus/GTK import
cache, registrar and service-watch lifetime, pending-import timeout and
prefetch/activation from imported menus remain pending; existing Toolkit bus
transport is not duplicated.

## Stage 171 — Native AppMenusModel rows, desktop selection and held shortcuts

| Source | Rust | Status |
|---|---|---|
| src/shell/menubar/app_menus_model.cpp/.h (updateDesktop, updateDesktopMenu, updateShown, watchShown, updateRows) | src/shell/menubar/app_menus_model.rs | Actual native WindowManager/task-window/Surface MenuModel selection and ApplicationMenu, first application-role entry, visible top-level rows and mnemonic removal, retained previous model through switched signal, source zero-delay coalescing of root/item updates. |
| src/shell/menubar/app_menus_model.cpp (hasMenu, trigger, holdsKeyEquivalent, key press/release) | src/shell/menubar/app_menus_model.rs | Source row submenu/action policy and actual MenuModel activation. Child-first key matching through existing Toolkit modifier constants, cycle-safe iterative traversal, held evdev key and source release on changed rows/model, native popup grab or drag started signal. |
| Native menubar model regression | tests/task_manager.rs | Actual native WindowManager/task model and surface menus: desktop fallback then active app, application-role and top-level row ordering, hidden/disabled filtering, trigger activation, nested shortcut and held key release, coalesced native MenuModel item change. |

Actual Toolkit Menu/Popup view ownership, menu successor/rebind, user/power
actions and ShellInput matcher dispatch, D-Bus-imported activation requests
and the GPUI renderer remain separate.

## Stage 172 — Native wallpaper picture, scene gradient and menubar backdrop judgment

| Source | Rust | Status |
|---|---|---|
| src/shell/wallpaper/bar_backdrop.cpp/.h | src/shell/wallpaper/bar_backdrop.rs | Source top band and size rounding using actual Toolkit Bitmap copy/smooth scale/ARGB conversion, integer grey neighbor detail, mean color, relative luminance and original white/gradient thresholds and colors. |
| src/shell/menubar/menu_bar_backdrop.cpp/.h (source present/color/unavailable) | src/shell/menubar/menu_bar_backdrop.rs | Actual source style/validity change deduplication and Toolkit Signal; wallpaper owner follow connection remains separate. |
| src/scene/wallpaper_picture.cpp/.h | src/scene/wallpaper_picture.rs | One actual native BGRX texture upload shared between scene nodes; retains source bar strip and rows, drops decoded image only after successful upload; original renderer identity/lifetime and release, without re-decoding on another renderer. |
| src/scene/wallpaper_node.cpp/.h | src/scene/wallpaper_node.rs | Actual native NodeBehavior, opaque/no input, source fallback color, mapped target paint, original six-stop premultiplied gradient texture and renderer/DPR cache, resource retirement and exact opacity policy. Uses existing safe renderer and texture ownership. |
| Source backdrop and real renderer regressions | tests/menubar_backdrop.rs; tests/surface_texture.rs | Source flat strip and detailed checker, original luminance/gradient/foreground cases, changed-only verdict; actual Mesa GLES shared texture pointer and both rendered pixels, no decode after upload, strip retention, different-renderer/release fallback, real six-stop gradient pixels and mapped logical height. |

Actual native GPU painting and source Bitmap sampling have been integrated.
The pinned Toolkit scaler is reused rather than duplicating Skia; exact
nonuniform resampling beyond tested cases has not been claimed. The original
WallpaperCache, live Wallpaper owner/settings and its display/menubar follow
integration remain separate; no physical GPU or live session claims.

## Stage 173 — Source native wallpaper decode and disk cache format

| Source | Rust | Status |
|---|---|---|
| src/shell/wallpaper/wallpaper_cache.cpp/.h (decode, cacheKey, cacheFilePath) | src/shell/wallpaper/wallpaper_cache_files.rs | Existing Toolkit Bitmap decoder Cover/EXIF transform, exact rounded cover-centre crop and ARGB conversion, 16384 side limit, canonical path/native metadata milliseconds and device size/version SHA1 using Toolkit hash. |
| src/shell/wallpaper/wallpaper_cache.cpp (readCacheFile/writeCacheFile/cachedOrDecode/trimDirectory) | src/shell/wallpaper/wallpaper_cache_files.rs | Exact native CFWP header and tightly packed native row format, dimensions/stride/file-size checks, key collision miss without treating as corruption, corrupt entry deletion, access-time reuse/mtime, private directory and atomic temporary rename, four-file trim, source off-path disk writes on existing Toolkit ThreadPool. Regular cache files only; concurrent replacement inode check before removing corrupt data, no new decoder or cache format. |
| Native decoder/disk regressions | src/shell/wallpaper/wallpaper_cache_files.rs | Actual PNG center cover/crop and missing/oversize fallback, real CFWP async write, marker read in next decode, edited original misses, collision preserved, truncated cache removed and directory trim. |

Source in-memory shared picture cache, weak asynchronous request ownership,
shown/expiry policy and live Wallpaper component are still separate.

## Stage 174 — Source shared wallpaper cache, asynchronous request lifetime and expiry

| Source | Rust | Status |
|---|---|---|
| src/shell/wallpaper/wallpaper_cache.cpp/.h (load, loadPicture, request, finish) | src/shell/wallpaper/wallpaper_cache.rs | Original path/device-size in-flight sharing using actual Toolkit ThreadPool/Job and weak request handles; synchronous cache hits; decode-only picture gets its strip on image request; last requested barRows governs shared strip; callbacks run after job removal, dropped handle suppresses only callback. |
| src/shell/wallpaper/wallpaper_cache.cpp/.h (cached, memory, setShown, trimPictures, scheduleExpiry) | src/shell/wallpaper/wallpaper_cache.rs | Source MRU order, holds two unshown or shown plus one, native single-shot 60 second expiry, actual decoded byte accounting, shown pins. Existing picture remains after GPU upload and a new decode alone cannot replace it. |
| Native shared cache regressions | src/shell/wallpaper/wallpaper_cache.rs; tests/surface_texture.rs | Actual shared Toolkit Bitmap backing identity, weak callback cancellation, last strip height, synchronous hits, MRU and shown/expiry; real Mesa upload discards original decode and a new decode returns actual pixels while retaining original scene picture identity. |

Disk format/decoding from Stage 173 and actual native scene pictures from
Stage 172 are reused. The live Wallpaper output/settings owner is next.

## Stage 175 — Native Wallpaper output owner and same-turn menubar judgment

| Source | Rust | Status |
|---|---|
| src/shell/wallpaper/wallpaper.cpp/.h (updateOutputs, reload, decoded, tryCommit, restrip) | src/shell/wallpaper/wallpaper.rs | Actual native scene WallpaperNode under the surface container, source WindowManager output fallback and explicit selected native output mode pixels, stable primary ordering and bar rows. Source shared asynchronous cache, primary strip re-sampling/redecode, eight-entry sample cache, pending/shown pin set, color fallback/unreadable picture retention, same-turn picture and judgment commit; weak screen lifetime and generation guard. |
| src/shell/wallpaper/wallpaper.cpp (publish, present, updateGradient, readiness) | src/shell/wallpaper/wallpaper.rs | Native scene gradient and source opacity/backdrop/suppression policy, judged style changes only, ready semantics and output removal. |
| src/shell/menubar/menu_bar_backdrop.cpp/.h (follow) | src/shell/menubar/menu_bar_backdrop.rs | Actual Wallpaper judgment subscription, immediate presentation, source stopping follow leaves last verdict. |
| Native wallpaper owner regressions | tests/wallpaper.rs | Native manager fallback/scene node, actual selected fractional native mode pixels, source dark→mid picture held until judgment, same-turn signal sees new picture, actual menubar subscriber, gradient suppression, opaque override, unreadable image retained/initial color fallback, native output removal and teardown. |

The applied DisplayManager owner, desktop capture source/overview wiring,
actual Appearance D-Bus service and source settings fallback are still separate.
Native output snapshots use existing compositor Output rather than inventing
a physical mode. No physical GPU or live shell session claimed.

## Stage 176 — Native desktop capture and source appearance fallback

| Source | Rust | Status |
|---|---|
| src/shell/wallpaper/wallpaper.cpp (parseColor, localFile, reloadAppearance/readServicesSettings) | src/shell/wallpaper/wallpaper.rs | Actual Toolkit Settings/URL and ThreadPool fallback before any background exists, source alpha-first hex and shorthand, service values cancel fallback; an outage or late fallback never replaces an already selected background. The real Appearance client transport is not duplicated. |
| src/shell/wallpaper/wallpaper.cpp (CaptureNode, desktopCaptureSource and retirement) | src/shell/wallpaper/wallpaper.rs | Actual native scene node renders only the selected output's wallpaper and specified native desktop window. Existing CaptureSource identity, bounds/scale/rendered output matching against real compositor OutputViews, clears node/active on output removal and emits changed. |
| Native regressions | tests/wallpaper.rs; tests/surface_texture.rs | Real isolated services.conf, local file URL, color formats and fallback precedence; native software Mesa capture of settled desktop Surface bitmap pixels over wallpaper, same capture identity with desktop removed, native output-name match and source retirement. |

The immutable pinned C++ revision e6f5c43 also has Medusa managed dynamic
wallpaper phases. This static appearance/capture slice is explicitly partial:
the persistent registered cover must remain distinct from the selected local
still; desktop and secure lock must share that still and existing cache.
The shared Core parser/selector and local time/theme/file-watch/session seam
are pending, not raw HEIC import or network location. Overview/display owner
and actual D-Bus service transport remain separate.

## Stage 177 — Exact source pin correction and Medusa managed asset selector

| Source | Rust | Status |
|---|---|
| e6f5c43 src/shell/menubar/clock_format.cpp/.h | src/shell/menubar/clock_format.rs | Restores pinned date toggle and second token/skeleton (Hmmss/hmmss), optional date and exact fallback combinations. Default two-argument wrapper preserves existing source-default behavior. Actual ICU regional pattern regression. |
| Medusa Core 215bb9d1428812b260df332c0f0659846a905a07 cutefish-services/appearance/include/medusa/wallpaper/heic_asset.h (blob 76b78dc811167118f0f576134c07a74db43c3a77, BSD-3-Clause) | src/shell/wallpaper/managed_heic_asset.rs | Faithful managed cover/owner/marker and bounded TSV parser, poster IDs, phase/time/light/dark validation, local civil-time selector and original solar ephemeris/dot-product ranking, missing/nonregular poster fallback. No raw HEIC decoder, persistence or network location. Scoped localtime_r only. |
| Source selector and clock regression | src/shell/wallpaper/managed_heic_asset.rs; tests/menubar_clock_format.rs | Isolated synthetic registered metadata with theme, circular local phase, solar override/invalid coordinates, missing/symlink still and malformed/unregistered cover; pinned actual ICU date/seconds options and fallback. |

The dynamic owner is still partial: keep registered selection separate from
displayed still, implement source file watchers/timer/sleep/resume and broken
poster fallback, and wire the same existing cache/picture identity into the
secure lock. Converge this selector with the shared Rust Core implementation
when available. The exact source reference and remaining revalidation list
are recorded in [source-reference-audit.md](source-reference-audit.md).

## Stage 178 — Native managed wallpaper phase owner and shared loader

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/shell/wallpaper/wallpaper.cpp/.h (setBackground, refreshPhase, applyPhase, decoded, loadPicture, sleeping/theme changes) | src/shell/wallpaper/wallpaper.rs; wallpaper_cache.rs | Registered cover selection stays distinct from displayed local still. Uses existing Toolkit Timer and inotify FileWatch, actual local civil time and timezone refresh, local settings for solar coordinates, stops timer while sleeping and reevaluates on resume. Broken phase falls back to existing cover without minute-by-minute retries; repair watcher retries the failed phase. Native cache retains cancellable variant/cover request ownership, including synchronous hits. |
| tests/shell/medusa_heic_wallpaper_test.cpp, tests/heic_fixtures/{warm,cool,cover}.jpg | tests/wallpaper.rs | Original synthetic JPEG bytes, desktop sample and shared picture identity, theme/suspend/resume and actual file deletion/repair, corrupt still and local solar settings changes. |

The shared-picture signal and loader are source integration seams, not a
claim of a functioning lock screen: native SecureContainer and SessionController
are pending. A real shell Theme/Appearance/session owner must drive the
corresponding hooks. No persistence of phase paths, raw HEIC import or network
location was introduced.

## Stage 179 — Native SecureContainer visual owner

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/session/secure_container.cpp/.h | src/session/secure_container.rs | Original lock-shield/auth-ui child ownership, per-output native geometry and known device pixels, frame-clock cover/uncover easing and late first-frame settling, source settings and inotify paths, asynchronous local bitmap/colour decode, cancellable shared desktop loader, retained previous picture on failed replacement, source crossfade timer, and release only private shield textures when unblocked. |
| tests/session_lock_test.cpp, tests/lock_wallpaper_test.cpp, tests/shell/medusa_heic_wallpaper_test.cpp | tests/wallpaper.rs; tests/surface_texture.rs | Native shared picture and Mesa texture/pixels on desktop and the shield, theme/repaired or deleted local phase without rebuilding auth nodes, retained old account picture and crossfade, exact mode and rounded fallback pixels, locked settings deferral, scoped direct colour decode, cover/uncover and late-frame samples. |

This is the source visual owner, not an actual authenticated session lock.
SessionController and its observer/delegate, input and clipboard teardown,
presentation barrier, capture/direct-scanout gating and compositor startup
must be connected before the lock screen is usable. The mirrored display
configuration coordinator is also pending.

## Stage 180 — SessionController and actual shared wallpaper followSession

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/session/session_state.h, session_controller.cpp/.h | src/session/session_state.rs, session_controller.rs | Source Active/Login/Locking/Locked/Unlocking, block/unblock delegate and observer ordering, sleeping notification, relock during locked unlock vs login unlock, source all-output presentation barrier (removed/reused outputs and no-output layouts), capture/direct-scanout/focus and activation policy, secure event sink with no desktop fallback. |
| src/shell/wallpaper/wallpaper.cpp (followSession, onSessionSleepingChanged, applyPhase) | src/shell/wallpaper/wallpaper.rs | Native weak session observation, actual secure shared picture loader on attach, deregistration and loader removal on detach/drop, sleep/resume updates and selected-cover refresh of the shield without replacing auth nodes. |
| tests/session_lock_test.cpp and tests/shell/medusa_heic_wallpaper_test.cpp | tests/session.rs; tests/wallpaper.rs | Port of lock/unlock/relock state transitions, initial login and observer notifications, changed/removed/empty/replaced output barriers, same shared picture under actual native Locked state and resumed phase selection. |

The test presentation calls represent the source notification boundary, not
actual hardware scanout. SessionTeardown (clipboard isolation, existing
desktop focus/grab/drag/key/cursor capture), trusted authentication, compositor
startup and the actual presented-frame scheduling/capture/direct-scanout
integration remain pending. No lock screen is exposed as a complete feature.
The applied display configuration/mirror coordinator is not yet ported.

## Stage 181 — Native SessionTeardown delegate

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/session/session_teardown.cpp/.h | src/session/session_teardown.rs | Original teardown order uses actual Seat, WindowManager, InputManager, drag and clipboard controllers: cancels touches/popups/drag/window interactions/cycle, clears focus and cursor, preserves physical held keys for release, isolates both selections and notifies cursor/capture callbacks. Unlock restores selections, keyboard grab, and old active window or visible normal window on the same desk. Weak owners avoid a cycle with installed SessionGate. |
| session_controller.cpp delegate transitions | src/session/session_controller.rs | Source synchronous delegate receives the active mutable hierarchy when called from an existing input/output callback; outside it the original dispatcher drains the mutation, without a second tree. |
| tests/session_lock_test.cpp | tests/session.rs | Real native Scene/Seat/WM/InputManager, touch point cancellation, active focus and refusal while locked, physical key retained, clipboard and primary source identity restored, cursor callbacks, actual drag source and icon retirement, new drag refused, visible-desk fallback and initial login isolation. |

The source capture abort and cursor reset callbacks have been implemented as
owner hooks and tested with counters; connection to actual image capture and
hardware cursor plane remains part of the compositor shell/runtime port.
Authenticating a lock and presenting settled frames on the real display
remain unverified, and live direct-scanout/capture policy wiring is pending.

## Stage 182 — Source display types and logical mirror output mapping

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/display/display_types.h/.cpp (Chromium BSD notices retained) | src/display/display_types.rs | Source DisplayId, rotation/connection/layout enums and capability flags, full native mode timing identity/validity, physical/hardware snapshot validity and configuration/applied/placement/result types; reuse existing OutputScale/Toolkit geometry. Applied pixel size is upright for the logical rotation and uses the specified physical destination's current mode. |
| src/session/session_controller.cpp (setDisplayConfiguration); src/shell/shell.cpp (updateOutputs) | src/session/session_controller.rs; src/shell/wallpaper/wallpaper.rs | A mirror group has one logical desktop output from its Wayland name, actual oriented pixels of its first destination (or rounded logical fallback), source stable primary ordering. Its secure shield uses the same pixels for each physical destination and each must acknowledge presentation. Actual shared wallpaper cache works with the same picture for mirrored shields. |
| tests/display_types_test.cpp and tests/lock_wallpaper_test.cpp | tests/display_types.rs; tests/session.rs; tests/wallpaper.rs | Source mode timing keys, duplicate physical identity/mode membership, rotation and missing mode fallback; real controller mirror mapping/acknowledgment and one native desktop picture shared by both physical secure shields. |

The native hardware display manager, layout/validation/configuration
coordinator, IPC and actual DRM multi-output/mirror presentation are not
implemented by these source types. The compositor startup and authenticated
session remain incomplete.

## Stage 183 — DisplayLayout and extended configuration validation

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/display/display_layout.h/.cpp | src/display/display_layout.rs | Same placement adjacency graph, normalized shared-edge offsets, breadth-first primary reroot, negative coordinates, count/range/disconnect/overlap errors and affected IDs. Intermediate coordinates are widened before the original range check to avoid overflow on oversized modes. |
| src/display/display_configuration_validator.h/.cpp | src/display/display_configuration_validator.rs | Original snapshot and revision gates, valid mode timing identity, scale/rotation capability, reference white range, enabled primary, distinct supported mirror members, per-source logical rotated pixels with existing OutputScale, original layout resolver. Unknown enum integers cannot construct Rust typed requests; IPC must map rejected raw rotation/edge to the source error code. |
| tests/display_layout_test.cpp, tests/display_configuration_validator_test.cpp | tests/display_layout.rs; tests/display_configuration_validator.rs | All source scenarios, plus bounded extreme geometry, capability/color validation and primary mirror destination rejection. |

The configuration controller and hardware test/commit/rollback remain
separate source modules. No live physical display changes have been made.

## Stage 184 — Native display identity, recommended scale and preferences

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/display/display_identity.h/.cpp | src/display/display_identity.rs | Source stable session identity via existing Toolkit UUID, sorted ports, duplicate EDID ambiguity retained across unplug/restart, uniquely identified port migration, absent EDID and virtual identities. |
| src/display/recommended_scale.h/.cpp | src/display/recommended_scale.rs | Original internal/external DPI thresholds, native rather than current mode, invalid/aspect-only physical sizes and virtual outputs stay at one. |
| src/display/display_preferences.h/.cpp | src/display/display_preferences.rs | Source schema 2 display.json, merged topology profiles and per-monitor confirmed color, legacy device-path/session aliases, exact numeric fallback and timing mode matching. Reuses Toolkit JSON serializer with sorted keys, source format bytes and atomic file API; bounded regular-file read with nonblocking open and size check. |
| tests/display_runtime_test.cpp (DisplayIdentity), tests/recommended_scale_test.cpp, tests/display_preferences_test.cpp | tests/display_identity.rs; tests/recommended_scale.rs; tests/display_preferences.rs | Original replug/ambiguity, DPI and display.json exact format/restore/confirmed color tests; extra legacy aliases, malformed/version/oversized rejection. |

Tests use isolated synthetic files only. Actual hardware snapshot population,
configuration manager, backend test/commit and persistence invocation are
separate source runtime modules. No user's real display settings were edited.

## Stage 185 — NativeDisplayDelegate and two-phase DisplayConfigurator

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/display/native_display_delegate.h, callback_native_display_delegate.h/.cpp | src/display/native_display_delegate.rs; callback_native_display_delegate.rs | Original control/query, test/commit and power handler interface; Toolkit EventLoop posts native results, epoch change invalidates queued work before it reaches the handler, weak lifetime drops completions after owner destruction. |
| src/display/display_configurator.h/.cpp | src/display/display_configurator.rs | Source validation, Busy and topology guards, always test before commit, revalidate selected fallback and allow only explicitly authorized internal recovery, strip fallback permission at commit, propagate degraded/selected result, stale invalidation during test or commit. |
| tests/display_configuration_controller_test.cpp and tests/display_runtime_test.cpp (test/commit/recovery cases) | tests/display_configurator.rs | Actual loop and delegate callbacks; busy rejection, successful phases, both invalidation points and queued callback suppression, unauthorized or invalid fallback rejection, authorized selected mode result, power handling and native/configurator lifetime. |

This is the original configuration transaction coordinator and injectable
native delegate. Actual hardware backend callbacks, preview/confirmation/
rollback controller, topology runtime and IPC are still pending. Tests do not
change physical modes or power.

## Stage 186 — DisplayManager and native coordinate transforms

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/display/display_transform.h/.cpp and mirror_transform.h/.cpp | src/display/display_transform.rs; mirror_transform.rs | Source exact point/rectangle global-native transforms and inverse rotation, existing OutputScale and Toolkit geometry; letterboxed mirror with native-content half-open inverse clipping. |
| src/display/display_manager.h/.cpp | src/display/display_manager.rs | Hardware generation/revision and applied-layout validation, publisher-before-public-observer ordering with reentrant Busy guard, desktop bounds and half-open/nearest/largest-intersection display selection, native destination mapping, internal panel touchscreen and panel fitter, HDR preference revision. Existing native InputManager DisplayInput is implemented directly without another mapping engine. |
| tests/display_manager_test.cpp, display_transform_test.cpp, mirror_transform_test.cpp | tests/display_manager.rs; tests/display_transform.rs | All source coherent-publication, geometry, rotation, letterbox and fractional native-pixel cases, real InputManager pointer/touch position with native manager and publication guard, mirror placement and stale generation clearing. |

The runtime publisher that updates actual compositor outputs, physical backend
modesetting, and the configuration controller are subsequent source modules.
No live hardware operation or authenticated lock is represented by these tests.

## Stage 187 — DisplayConfigurationController preview and rollback

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/display/display_configuration_controller.h/.cpp | src/display/display_configuration_controller.rs | Source per-operation UUID token and result signal, busy/reentrant/generation guards, test and actual two-phase delegate/configurator, selected-mode publication, source topology-only recovery fallback, preview owner/deadline, confirmation, automatic timeout/disconnect rollback, immediate persistence, deferred failure completion after rollback, exact current request/mirror source and per-destination inherited color, deliberate empty-list global power unchanged. Existing Toolkit timer/UUID/preferences reused. |
| tests/display_configuration_controller_test.cpp | tests/display_configuration_controller.rs | Source immediate/deferred native delegate, test/commit ordering, concurrent requests, confirmation during revert, stale invalidation, timeout/owner disconnect, foreign preview, immediate save/rollback, selected modes, mirror primary, both destinations' color persistence/inheritance and range validation. Additional deliberate global power regression. |

These are the source transaction and preview policy over the existing
DisplayManager and delegate interface. Real DRM callbacks, hotplug
coordinator, display IPC authorization and docked-lid policy are subsequent
source integrations; no real display powers or settings were changed.

## Stage 188 — Native display topology coordinator

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/display/display_topology_coordinator.h/.cpp | src/display/display_topology_coordinator.rs | Original 100ms invalidation coalescing, 250ms retry up to three attempts, previous confirmed/rollback recovery state and saved topology, known color, mode and enabled-output preservation, default DPI and rightward layout fallback, generation/revision advancement via empty applied configuration and serialized topology transaction. Native loop posts operation result to match the caller's token. |
| tests/display_runtime_test.cpp (topology cases) | tests/display_topology_coordinator.rs | Real Toolkit event loop/NativeDisplayDelegate/DisplayManager/DisplayConfigurationController, isolated display preferences; source invalidation waiting for active operation and failed-probe recovery, startup DPI, saved mirror replug after primary removal and zero outputs, insertion/reordering and Busy concurrent power. Saved file remains byte-for-byte unchanged by recovery. |

The actual hardware probe and physical replacement, scene/output globals,
DRM mode test/commit, power and display-runtime publication hooks remain
separate source modules. Test callbacks are synthetic; no physical hotplug,
power action or live DRM presentation is claimed.

## Stage 189 — EDID identity and HDR capabilities, Night Light

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/display/edid.h/.cpp | src/display/edid.rs | Exact source vendor/product/serial SHA-256 identity via existing Toolkit RustCrypto hash and Latin1 descriptor trim; base checksum, bounded complete CTA extension checksum/length, HDR10 requires paired PQ+Type1 and BT.2020 RGB, optional luminance and HLG/YCC sink capability distinction. |
| src/display/night_light.h/.cpp | src/display/night_light.rs | Source 15Hz linear animation, clamped strength, retarget from current strength, immediate equal/zero duration and real Toolkit Timer. Reuses render ColorTransform; no new renderer. |
| src/display/hdr_state.h | src/display/hdr_state.rs | Source distinction between requested and effective HDR status and framebuffer versus physical wire/link depth. |
| tests/edid_test.cpp, tests/night_light_test.cpp | tests/edid.rs; tests/night_light.rs | All original nine EDID and six Night Light cases, plus split metadata rejection; synthetic byte vectors/clock and native timer ownership. |

DRM discovery already reads the EDID blob using the native backend;
actual runtime snapshot and HDR/night-light output programming is pending.
No device color mode, tint or physical HDR state was changed by these tests.

## Stage 190 — Display configuration D-Bus wire types

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/ipc/display_dbus_types.h/.cpp | src/ipc/display_dbus_types.rs | Exact legacy D-Bus tuple signatures, requested and reported mode layouts, scale fallback, physical/logical display state, placement and mirror arrays, HDR status and operation/preview signal payloads; existing Toolkit D-Bus/zvariant marshalling. |
| src/display/display_types.h and display_configuration_validator.cpp (wire conversion) | src/display/display_types.rs; display_configuration_validator.rs | Preserve unknown raw rotation and edge values safely until source-order validation; preferences still reject invalid values. No unchecked enum conversion. |
| tests/display_dbus_types.rs | tests/display_dbus_types.rs | Real serialized D-Bus message signatures and manager state, current-mode identity, unknown discriminants and validation precedence. |

The service registration, sender authorization and method dispatch are the next
source module. Native display management is tested with synthetic fixtures, not
physical DRM hardware.

## Stage 191 — Native D-Bus display configuration service

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/ipc/display_config_service.h/.cpp | src/ipc/display_config_service.rs; local_dispatch.rs | Native Toolkit/zbus interface with exact legacy names, signatures and argument order. Session UID verified through dbus-daemon, inactive session rejects writes except authorized Night Light, source finite strength/limits, transaction/confirmation/preview ownership, owner loss rollback, power and docked lid policy, HDR requested/effective state and diagnostic JSON. Original single-thread owner remains Rc-local; only weak endpoint identifiers and typed results cross asynchronous transport. |
| tests/display_config_service_test.cpp | src/ipc/display_config_service_tests.rs | Actual authenticated in-process D-Bus peer exchange and source tests, including external-only docked mode not forwarding the empty/all-outputs target, ordinary global power, internal-only targets, actual rejected operation signal before reply and HDR notification after reply, exact introspection, preview rollback on owner disappearance. |

The display service has passed its real native D-Bus peer tests with the
original isolated display manager, configurator, and synthetic hardware
callbacks. The real session bus, actual runtime service registration and
physical DRM power/color programming remain to be verified in the integrated
compositor. No user's displays, session settings or hardware were changed.

## Stage 192 — Source GPU boost policy and AMDGPU context worker (historical; removed)

**Superseded:** Lawn no longer implements this worker, private AMDGPU pstate
FFI, GPU-boost policy, or its power-profile listener. The descriptions below
record the previous port, not an available runtime feature.

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/backend/drm/gpu_boost_policy.h/.cpp | src/backend/drm/gpu_boost_policy.rs | Source 100ms inclusive streak, 500ms linger, expected-animation hold and inactive-session reset, monotonic time. |
| src/backend/drm/amdgpu_boost.h/.cpp | src/backend/drm/amdgpu_boost.rs | Source Performance/session/sleep gates, existing Toolkit single-shot timer, serialized blocking worker with bounded sleep release wait; same libdrm native AMDGPU context operations behind a narrow guarded FFI boundary, fan-forcing family exclusion and context-owning descriptor. |
| tests/gpu_boost_policy_test.cpp, tests/amdgpu_boost_test.cpp | tests/gpu_boost_policy.rs; tests/amdgpu_boost.rs | All eight original time vectors and five original worker cases, real release timer, rejected non-DRM descriptor. Local Linux UAPI header layout checked. |

No real peak pstate has been requested. DRM runtime wiring is still pending;
the source policy is not itself a completed implementation of Lawn issue #5.
When wiring it, only actual system animation should feed the boost, not
ordinary client frames; lock, DPMS, inactive seat, suspend and teardown
must release it. No hardware or battery savings are claimed.

## Stage 193 — Native DRM hotplug monitor

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/backend/drm/drm_hotplug_monitor.h/.cpp | src/backend/drm/drm_hotplug_monitor.rs | Native udev 0.9.3 socket and Toolkit EventLoop watch, immediate snapshot invalidation, 100ms trailing quiet period and 750ms maximum holdoff. Strict source decimal property parsing, content-protection resolver using an already-open backend fd, HDCP event does not invalidate/reprobe or cancel a pending topology change. RAII watch and socket teardown. |
| tests/drm_hotplug_monitor_test.cpp | tests/drm_hotplug_monitor.rs | Five original cases, plus strict numeric boundaries, sustained-burst deadline and drop, native monitor startup/retry cleanup. |

Smithay's UdevBackend uses the same udev crate, but loses the original
connector PROPERTY and devnode when producing filtered UdevEvent values.
The port therefore reuses its underlying native library and the existing
Toolkit event loop instead of introducing a second backend/event loop.
Actual hardware notifications and backend registration remain unverified;
no device nodes were opened or hotplug events synthesized on the user's system.

## Stage 194 — Source native DRM cursor double buffering

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/backend/drm/drm_cursor.h/.cpp | src/backend/drm/drm_cursor.rs | Original retained two mapped buffers, clear full pitch/allocation, copy stride-aware premultiplied ARGB, RGB tint without changing alpha, hotspot positioning, first-image previous-master behavior, duplicate suppression, flip-aware newest-image/move coalescing and driver-rejection composited fallback. Safe checks for malformed pixel slices/stride. |
| src/backend/drm/drm_device_api.h and drm_device.cpp (cursor capability and operations) | src/backend/drm/drm_device_api.rs; dumb_buffer.rs | Native Smithay drm-rs capability query and existing drm-ffi cursor2/legacy operations; caps default to 64 and clamp to 256; Nvidia pending-flip quirk, cursor2 fallback only on EINVAL/ENOSYS. Reuse existing dumb allocation with retained RAII mapping for cursor buffers. |
| tests/hardware_cursor_test.cpp (DrmCursor backend cases) | tests/drm_cursor.rs; drm_device_api unit test | All backend source cursor cases, safe malformed slices and pitch padding, native error-code fallback. Test mappings/device callbacks are synthetic. |

The higher-level cursor object, scene sink, output cursor routing, fractional
scale and lock-session cursor integration are distinct source modules. No
physical cursor plane, DRM master, or real display hardware was changed.

## Stage 195 — Cursor sink, output router and native theme lookup

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/render/cursor_sink.h, src/cursor/output_cursor_router.h/.cpp | src/render/cursor_sink.rs; src/cursor/output_cursor_router.rs | Source borrowed ARGB image interface, owned cached image, half-open logical output selection, mirrored destinations via original MirrorTransform, gap behavior, stationary refresh and active target replacement. Weak sink ownership prevents retaining retired outputs. |
| src/cursor/theme.h/.cpp | src/cursor/theme.rs | Source resource names, bounded selected-nominal Xcursor parser, larger tie, header/type/hotspot/pixel and delay limits, ordered deduplicated paths, bounded theme inheritance, legacy aliases, default/Adwaita search, original built-in arrow polygon using Toolkit BitmapPainter. |
| tests/output_cursor_router_test.cpp; tests/cursor_test.cpp (theme cases) | tests/output_cursor_router.rs; tests/cursor_theme.rs | All six routing and seven theme source cases, failure recovery and dead sink, strict data limits, extended header/nominal tie/order, all 34 standard shapes at four fallback sizes. |

The generic xcursor 0.3.10 parser was inspected: it parses every image size,
permits larger dimensions and allocates before checking truncation, and
requires exact chunk headers/versions. Those differ from the source's
bounded selected-size behavior, so the port reuses Toolkit's safe ByteReader
and bitmap APIs instead. No additional parser or raster engine is needed.
The source scene Cursor, preferences observer and actual DRM sink integration
remain pending; fallback raster geometry is source-equivalent, not claimed
pixel-identical to the original Skia renderer.

## Stage 196 — System cursor scene and capture

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/cursor/cursor.h/.cpp | src/cursor/cursor.rs | Source SeatObserver and parent-owned ImageNode behavior, logical client cursor layer/override/touch visibility, per-theme and nominal-density shape cache, existing Toolkit Timer animation and scene invalidation, held sink behavior, hardware/software switching through router, device size/hotspot fractional scale, source renderer texture cache, logical capture bounds and current frame painting. |
| tests/cursor_test.cpp (CursorScene and theme cache cases); tests/hardware_cursor_test.cpp (sink and scaling cases) | tests/cursor_scene.rs | Original independent client layer, held plane, theme switch/cache, crossing hardware and refused destinations, stationary animation, fractional scale and sink fallback, unchanged theme/motion, refresh; real Mesa EGL/GLES compares captured hardware cursor with the software scene at the exact ARGB pixels. |

The system cursor consumes the existing Seat/scene/renderer and routing
interfaces without reimplementing their ownership or algorithms. Cursor
preferences and physical DRM sink registration are subsequent modules.
Additional lock-session cursor integration and live physical cursor plane
behavior are not claimed verified.

## Stage 197 — Cursor appearance preferences and session lock regression

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/cursor/preferences.h/.cpp | src/cursor/preferences.rs | Toolkit Settings and directory FileWatch follow atomic replacement of services.conf; source Appearance CursorTheme/CursorSize defaults and valid int conversion; native D-Bus cursorThemeChanged/cursorSizeChanged subscriptions with existing local EventLoop dispatch. |
| tests/hardware_cursor_test.cpp (session lock cases) | tests/cursor_scene.rs | Actual Seat, Pointer, WindowManager, SessionController and SessionTeardown remove the client's cursor surface, clear its request, reprogram hardware sink and return to software on plane refusal. |
| source preference integration | src/cursor/preferences.rs tests | Native directory replacement and actual authenticated isolated D-Bus appearance signal delivery. No user's settings or real bus changed. |

Physical sink and actual compositor startup remain unverified.

## Stage 198 — Native libseat session and device ownership

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/backend/session/session.h, libseat_session.h/.cpp | src/backend/session/session.rs; libseat_session.rs | Source initial enable wait and pending stop signals, native Toolkit fd watch, fatal lost-connection watch retirement, synchronous active-state listeners before disable acknowledgement, native libseat change-session and device close before OwnedFd retirement. Rust session-local opaque IDs own the library's native device token; no raw fd is constructed by callers for scoped requests. |
| tests/libseat_session_test.cpp | tests/libseat_session.rs; libseat_session unit test | Actual libseat 0.9.1 noop subprocess using /dev/null and /dev/zero; original close-one/close-all descriptor behavior and source ordered pause/duplicate-event callback policy. |

Smithay's 0.7.1 LibSeatSessionNotifier acknowledges disable before invoking
PauseSession, unlike the original. The port uses its existing libseat 0.2
crate directly, with the current Toolkit event loop, retaining the source
notification-before-ack contract. The test environment links official
Debian libseat runtime/development files extracted into the isolated workspace,
not installed on or connected to the user's session. Actual logind/seatd,
VT switching, real device acquisition and hardware pause/resume are not verified.

## Stage 199 — Touchpad kernel contact snapshots

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/backend/input/touchpad_contacts.h/.cpp | src/backend/input/touchpad_contacts.rs | Source raw MT slot capability/resolution, millimetre coordinates, tracked contact origin and down time, palm filtering, actual global BTN_LEFT rather than tap, revoked-device handling. Bounded variable-length kernel read requests via existing rustix opcode helpers; guarded native read-only ioctl boundary, safe same-file-description descriptor ownership. |
| source contact and click contracts | src/backend/input/touchpad_contacts.rs tests | Required axis/resolution/slot bounds, native non-evdev refusal, two-contact origin/timestamp and ID replacement, palm and revoked/partial query handling, actual key-state decision. |

The generic evdev crate was inspected; its public API does not include
EVIOCGMTSLOTS, and constructing RawDevice would query additional device
state. The source reads current slots on the fd already held by libinput,
so its exact bounded query is kept, without reading or consuming its event
stream. Hardware contact acquisition and native libinput backend wiring remain
pending; tests neither read a real user's input device nor change its settings.

## Stage 200 — Native mouse, touchpad and touchscreen settings

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/input/dbus_export.h/.cpp | src/input/dbus_export.rs | Shared source session-bus export, native typed Toolkit/zbus Object, well-known name lifetime, source signal emission and settings sync, local EventLoop dispatch with weak ownership. |
| src/input/mouse_settings.h/.cpp; touchpad_settings.h/.cpp; touchscreen_settings.h/.cpp | src/input/mouse_settings.rs; touchpad_settings.rs; touchscreen_settings.rs | Exact source compatibility keys/defaults and inverse legacy mouse accelerationProfile, finite speed limits, touchpad availability/configurability, persistent disconnected touchscreen names, no duplicate notifications. Legacy lower-camel D-Bus property/method/signal names and read-only property types remain intact. |
| tests/mouse_settings_test.cpp; touchpad_settings_test.cpp; touchscreen_settings_test.cpp | tests/input_settings.rs | Source defaults, persistence, notification counts/order, speed clamping, shared configuration file preservation, authenticated in-process D-Bus peer method/property reads and service re-registration. |

No real user's configuration or D-Bus session was changed. Actual named
bus broker and native libinput device setting application remain separate
runtime integration work.

## Stage 201 — Native libinput context and session device loans

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/backend/input/libinput_backend.cpp/.h (openRestricted, closeRestricted, open, dispatch, setActive) | src/backend/input/libinput_context.rs; backend/session/session.rs; libseat_session.rs | Same provider-owned fd loan to native input 0.10.0 (libinput 1.23 feature), source access/nonblocking flags, path-to-device map, drop touchpad trackers before restricted close, native context/Toolkit watch, initial drain and suspend/resume drain. Session retains the native libseat token while loaned fd is owned by libinput; close returns fd, retires provider token before fd drop. A safely shared duplicate anchors touchpad read-only queries while preserving the same open-file description. |
| source native lifecycle and descriptor preservation | tests/libseat_session.rs; libinput_context unit test | Actual isolated libseat noop restricted open/close and nonblocking descriptor, native libinput path context dispatch, suspend/resume and teardown with no devices. No real udev seat or user's input device accessed. |

The higher-level Smithay input backend uses the same native input bindings;
version 0.10.0 exposes the source custom acceleration profile for later
configuration. Its use here preserves Toolkit's event loop and native event
types. Original device classification/settings application, keyboard LED
and seat-holder policy, pointer/touch/gesture delivery through InputManager
remain to be connected and tested. This is a partial backend module, not
working physical input support.

## Stage 202 — Native input event handling and device configuration

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/backend/input/libinput_backend.h/.cpp | src/backend/input/libinput_backend.rs; libinput_context.rs | Source exact udev mouse/touchpad tags, keyboard identity/hid_apple modifier layout, LEDs, native custom acceleration profile and DPI curve, mouse/touchpad/touchscreen configuration and availability signals, source contact-based clickfinger override. Native input events forwarded through existing InputManager/SurfaceDispatcher for pointer motion, buttons, wheel v120, finger scroll stop and speed, seat-slot touchscreen and swipe/pinch/hold. Source VT callback and teardown. |
| source device button and keyboard holder policy | src/backend/input/device_buttons.rs | Physical press latches selected logical button; first aggregate press and last release, device removal retires its holders and duplicate/unmatched transitions still report activity. Native seat key counts suppress duplicates before existing positional translator. |
| source restricted-device lifecycle | src/backend/input/libinput_context.rs; tests/libseat_session.rs | Track contact snapshot lifetime by opaque session lease, not recyclable raw fd, so late old-device removal cannot affect a new device. Source native close/suspend ordering preserved. |
| source backend behavior tests | backend::input unit tests | Native no-device libinput path context and source settings/VT lifecycle, real InputManager aggregate transitions, timestamp conversion and all source contact/holder tests; actual isolated noop restricted fd lifetime regression. |

Native configuration/event APIs compile and use the existing libinput library,
including its 1.23 custom acceleration support; tests do not grab or enumerate
the user's real input devices. Physical hardware event coverage, live seat
registration and full compositor runtime are unverified.

## Stage 203 — Demand-driven headless output and aggregate frame callbacks

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/backend/headless/headless_backend.h/.cpp | src/backend/headless/headless_backend.rs | Source 1920×1080 60 Hz output identity, independent additional outputs, existing Toolkit 16ms single-shot timer coalesces demand without a recurring idle tick; aboutToPresent precedes submission and native monotonic frame completion. |
| src/compositor/compositor.h/.cpp; surface.cpp (visible-state repaint, frame submission/drawn, visibility) | src/compositor/sub_surface.rs; visibility.rs; fence_watch.rs | Source repaint demand and output visibility notifications, per-query viewport coverage via node occlusion proof, lit-view/extra visibility rules, per-output callback submit and stable snapshot completion, pending frame demand. The dispatcher permits callback-triggered destruction between surface completions without reentrant mutable aliasing. |
| tests/headless_backend_test.cpp | tests/headless_backend.rs | Both source headless clock tests, actual native SHM surface with two consecutive callback-only commits, source output metadata and coverage, destruction of a subsequent surface during an earlier completion. |

This is the real headless backend clock over existing SurfaceHierarchy and
Toolkit EventLoop; it neither creates fake periodic frames nor a second
Wayland compositor. Headless clock and callback behavior are verified, but
the executable, actual GPUI shell and named Wayland socket startup remain
separate runtime integration work.

## Stage 204 — Native headless Wayland event-loop regression

| Source | Rust | Status |
|---|---|---|
| tests/headless_backend_test.cpp; src/core/compositor_shell.cpp (headless timer and Wayland integration) | tests/xdg_shell_protocol.rs | A real Wayland client uses an adopted socket pair and native registry, wl_output metrics, SHM and XDG toplevel configure/ack/mapping into the existing WindowManager scene. The Toolkit event loop watches server readiness and flushes outbound events while the headless timer remains single-shot. After mapping and settling, two separate frame-only commits restart the idle clock and each deliver exactly one native wl_callback.done, without new buffer damage or simulated presentation. |

This covers wire behavior, not a completed compositor executable. The
fixture intentionally creates existing production modules, without a
public listening socket, desktop shell or physical DRM.

## Stage 205 — Virtual DisplayRuntime discovery and initialization

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/display/display_runtime.cpp (discover, initialize: no DRM branch) | src/display/display_runtime.rs | Native model discovery preserves virtual port and persistent identity, connector topology, preferred/current/native modes, alternatives and timing keys, source capabilities, 1-based initial generation and revision, logical layout with rightward placements. Existing DisplayIdentity, DisplayManager and InputManager handle identity assignment, publication and pointer topology. |
| Source virtual display model and initial applied topology | tests/display_runtime.rs | Exact virtual IDs/keys, current and alternative mode metadata, identity reuse under reordered output models and resolution change, 1.5× two-output logical topology and pointer bounds, consistent manager/SurfaceHierarchy views. |

This ports only the virtual discovery/initialization branch. Native DRM
discovery, the full source DisplayRuntime transaction orchestrator and
CompositorShell startup remain separate work.

## Stage 206 — Source CompositorShell headless initialization

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/core/compositor_shell.cpp (no-DRM setup, initHeadless, initial applyScale, repaint hook) | src/core/compositor_shell.rs | Source initial secure headless bounds, actual backend startup and session frame notification; registration of virtual output globals, horizontal scaled layout, scene/window manager/input/cursor geometry, display discovery and output membership. Repaint and scene change invoke the supplied scene synchronization scheduler and headless demand clock. |
| Source mutable Output identity shared with wl_output global | src/wayland/protocols/wl_output.rs | Internal display identity is synchronized after discovery without emitting a second wire metric update. |
| Source headless initialization and native Wayland regression | tests/compositor_shell_headless.rs; tests/xdg_shell_protocol.rs | Actual two-output 1.5× initialization with session transition completed by headless presentation. Real XDG client uses this initialization path and receives two idle frame callbacks over a native socketpair without damage. |

Only the headless initialization slice is ported. The shell-wide scene
synchronization timer, global protocol orchestration, executable startup
and native DRM remain separate work.

## Stage 207 — Source scene synchronization and moved-surface snapshots

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/compositor/surface.cpp (updatePlacement); compositor.cpp (takeMovedSurfaces) | src/compositor/sub_surface.rs | Compare source absolute geometry and shown state (effective visibility with nonempty content), stable SurfaceId snapshot includes ancestor moves and hides, excludes destroyed surfaces. |
| src/core/compositor_shell.cpp (scheduleSceneSync, syncSceneToClients) | src/core/scene_sync.rs; compositor_shell.rs | Toolkit zero-interval single-shot timer coalesces root/repaint changes; scale observers before incremental wl_output membership, then actual IdleInhibition and optional input-method global scene notifications. Replaces the previous external scene-sync callback in headless startup. |
| Source moved geometry and scene sync regression | tests/scene_sync.rs; tests/wl_shm_protocol.rs; tests/compositor_shell_headless.rs; tests/xdg_shell_protocol.rs | Native fractional-scale and output enter/leave tests now use actual scene timer rather than manual notifications. Tests include coalesced ancestor geometry and visibility, destruction, no-move protocol notification and the real XDG/headless callback path. |

Full compositor global registration/teardown, native DRM output transaction
runtime, and embedded desktop shell remain separate work.

## Stage 208 — Source public core Wayland global registration

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/wayland/protocol_globals.cpp/.h (registerCoreGlobals) | src/wayland/protocol_globals.rs | One native ProtocolState registers the original 30 unconditional core globals in source order: compositor/subcompositor, SHM, idle, seat and pointer, clipboard/selection, XDG shell/activation/decorations/dialog/foreign/drag, background effects, hints/menus, scale/output/viewport and status items. Original XDG ping timeout 5000ms. No second Wayland server. |
| src/wayland/protocols/xdg_foreign.cpp | src/wayland/protocols/xdg_foreign.rs | Split exporter/importer registration so xdg-toplevel-drag is registered between them as in the original. |
| Native headless wire regression | tests/xdg_shell_protocol.rs | The actual XDG toplevel and callback test now uses source core registration. Checks every registry interface name, numeric version and global order, followed by wl_output. No unimplemented DRM or privileged globals advertised. |

Core registration only. Source input-method, privileged clipboard/capture,
private shell and computer-control global owner/teardown are separate
integration steps. Existing individual protocol implementations are reused.

## Stage 209 — Source executable-based authorization and native registry safety

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/wayland/security_delegate.h/.cpp | src/wayland/security_delegate.rs | Source executable groups canonicalized once, unresolved paths dropped, actual kernel peer uid and /proc process owner checked, separate clipboard/capture/dialog/control/placement policies, no-DRM capture gate; source placement group also authorizes key binding. Invalid PIDs fail closed. |
| Source native client credential handling | src/wayland/server.rs; client_tracker.rs | Cache immutable kernel SO_PEERCRED from actual accepted socket in existing tracked client data; no client-provided identity. wayland-rs registry filter executes under its backend lock, so calling get_client_credentials inside can_view would deadlock; the same socket-derived identity is available without reentry. |
| src/wayland/protocols/window_placement.cpp | src/wayland/protocols/window_placement.rs | Original explicit authorization callback for visibility and bind, rather than assuming trusted shell identity; own-surface positions and owner-only event delivery remain. Access is checked at source bind boundary. |
| Source permission regression | tests/security_delegate.rs; tests/xdg_shell_protocol.rs | Native peer credentials, symlink canonicalization, invalid and missing paths, capture disabled, exact position/key group, actual registry allow/deny for ordinary and adopted shell socket, existing native placement and server lifecycle tests. |

No external application has been authorized or launched by tests. The
restricted ProtocolGlobals owner wiring and real session startup are
separate integration work.

## Stage 210 — Source restricted Wayland global ownership and teardown

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/wayland/protocol_globals.cpp/.h (registerInputMethod, registerClipboard, registerWindowPlacement, registerPrivateShell) | src/wayland/restricted_globals.rs | Existing native IME globals retain actual launcher identity and executable typing policy; clipboard visible to trusted adopted shell or allowlisted executable; window placement visible to allowed executable only; private shell visible only to adopted shell. Existing one native core server and protocol implementation reused. |
| Source ProtocolGlobals::shutdown (these registered groups) | src/wayland/restricted_globals.rs; protocols/mod.rs | Shutdown after all native clients are gone; remove owned globals, stop IME, drop placement observers, revoke gate. Reject shutdown with live clients, idempotent completed shutdown. |
| Native permission/teardown regression | tests/restricted_globals.rs | Four ordinary/adopted shell registry cases under deny/allow executable policy; text-input availability but absent unlaunched privileged IME; exact clipboard, virtual keyboard, placement/private-shell decisions; no capture globals advertised. Native disconnect then explicit shutdown. |

Only already-implemented restricted groups are registered. Capture,
computer-control, color-management, graphics-dependent globals and full
CompositorShell startup/teardown remain incomplete. Test does not launch
the IME or interact with a user's desktop.

## Stage 211 — Source session IdleInhibitionPolicy

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/core/compositor_shell.h/.cpp (IdleInhibitionPolicy) | src/core/idle_inhibition_policy.rs; compositor_shell.rs | Weak session observer and inhibitor counter binding. Apply initial blocked state to late service; ignore inhibitors during Login/Locking/Locked/Unlocking, preserve counts and restore only on Active. Native headless session initialization retains the policy before first presentation. |
| Source secure transition regression | tests/compositor_shell_headless.rs | Real headless timer completes Locking and Unlocking with an active native inhibitor count, ignored while blocked and restored only after presentation. Initial Login, late binding, partial release, weak counter/observer teardown tested. |

This is session inhibition policy rather than a completed idle-power or DRM
runtime; no physical monitor or power operation is performed in tests.

## Stage 212 — Source CompositorShell executable policy construction

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/core/compositor_shell.cpp (initWayland executable groups) | src/core/session_security.rs | Source built-in service, portal, system-dialog, computer-control and placement executable names under build-supplied absolute paths plus command-line allowlists. Capture/control are disabled for no-DRM. Input method starts only with explicit override or normal non-login physical session. |
| Source options/security policy regression | tests/session_security.rs | Actual native peer credentials with isolated executable symlinks and command-line additions, no-DRM gating and all startup-mode combinations, no external executable launched. |

Host installation paths remain supplied by the caller. This is source
policy construction rather than full Wayland/shell startup.

## Stage 213 — Source multi-output WindowManager and XDG fullscreen targets

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/wm/window_manager.cpp/.h (setDisplayManager, followDisplays, output/work area queries) | src/wm/window_manager.rs; display_follow.rs | One existing DisplayManager, weak subscription to source topology publication, logical display selection by explicit/native shell output, active window/pointer/primary new-window target, named or primary exclusive zones, resting/placement/visible work areas and maximized-yield policy. Follow source identities or shared physical destinations, translation for unchanged size, fit for resized outputs and proportional offset on removed outputs, preserve restore rectangles, recover unreachable normal windows and notify WM state. |
| src/wm/shell_surface.cpp; shell_surface_geometry.cpp (initial placement, fullscreen destination) | src/wm/shell_surface.rs | Source initial output selection and fullscreen target binding/clearing; change already fullscreen toplevel to a newly selected native wl_output, preserve normal-state restoration. |
| src/core/compositor_shell.cpp (display manager binding) | src/core/compositor_shell.rs | Retain the actual DisplayManager through the headless host and connect the manager before logical display publication, rather than treating multiple outputs as one window placement rectangle. |
| Source logical display and positioning tests | tests/wm_display_manager.rs; display_follow.rs unit test; tests/xdg_shell_protocol.rs | Actual topology swap/removal with window and restore rectangle migration, primary/named exclusive work areas, logical output identity, source mirror-successor geometry, real XDG request moves fullscreen window to two native output identities. Existing single-output, headless session and native XDG regressions retained. |

This tests virtual topology and actual XDG wire behavior, not a physical
DRM hotplug, full display transaction runtime or complete desktop shell.

## Stage 214 — Source Wayland initialization owner and independent client

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/core/compositor_shell.cpp (initWayland, currently ported global groups) | src/core/wayland_initialization.rs | One native server owns source core and available restricted groups, source executable authorization from options, source initial scale, IME launch decision and caret-display work area. Original addSocket/start API kept as explicit host step; shutdown disconnects clients before the restricted global owner. |
| Headless connected-fd interoperability | tests/libwayland_interop.rs | Separate native process dynamically uses system libwayland-client, connects via inherited WAYLAND_SOCKET, performs real registry roundtrips through two-output headless initialization. Ordinary vs adopted trusted registry receives the correct permitted globals, no capture/control, no unlaunched IME global; child exits and server cleans up. Child test is separately ignored by the main harness and actually executed by its parent. Existing Rust native XDG tests cover window mapping/frame callbacks/fullscreen. |

The independent C-library client verifies registry transport and lifecycle,
not a named-socket listener or an independent C XDG window. Full startup
readiness, capture/control and graphics-dependent globals remain pending.

## Stage 215 — Source secure scanout presentation withdrawal

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/backend/drm/drm_output.cpp (setSecureScanout, withdrawSecurePresentation) | src/backend/drm/drm_output_frames.rs; submitted_frame.rs | Source same-value secure policy is a no-op. Explicit withdrawal clears current, pending and queued frame secure bits and last-presented flag, forces a scene frame even without damage. Old buffer owners still retire on actual completion but cannot acknowledge a new secure session phase. |
| Source secure presentation regressions | tests/drm_framebuffer.rs | All three storage slots invalidated; fake KMS frame driver with real event/cookie path forces lock and unlock redraw without scene damage, late old flip remains uncertified, new secure frame alone certifies presentation. |

This closes the source frame-ownership/barrier discrepancy, but session
observer wiring, HDR suspension/restoration and physical DRM verification
are separate work. Tests use controlled fake KMS, not physical output.

## Stage 216 — Native DRM runtime secure policy ordering

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/backend/drm/drm_output.cpp (secure policy and explicit withdrawal) | src/backend/drm/drm_output_runtime.rs | Apply source secure scanout and presentation withdrawal on the existing output event loop. Queue policy changes during reentrant rendering and invalidate stale frame security before processing flips or publishing frame events. A pending/reentrant policy transition cannot certify secure presentation. |
| Native runtime regression | tests/drm_framebuffer.rs | Fake KMS with actual loop/page flip cookie; a render callback requests secure withdrawal while driver is borrowed, stale frame cannot certify presentation, subsequent new secure frame does, redundant same-value setting is a no-op. |

No physical DRM, HDR transition, or full session-to-DRM host verification.

## Stage 217 — Source secure scanout and GPU sleep session observers

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/core/compositor_shell.cpp/.h (SecureScanoutPolicy) | src/core/session_policies.rs | Source weak runtime binding preserves blocked status and distinguishes Locking/Unlocking as fresh secure presentation phases. Runtime interface is ready for the full DisplayRuntime adapter; source secure frame core is exercised through real native output loop. |
| Source GpuSleepPolicy and DrmBackend::setSleeping | retired GPU-specific observer | Historical optional GPU worker integration, now removed. Native sleep state, logind delay inhibitor and secure presentation retain their own owners. |
| Source session observer regressions | tests/drm_framebuffer.rs; tests/session_services.rs | Fake KMS native event loop proves an old secure lock flip cannot complete Unlocking, new secure frame does. Logind delay fd remains owned until the secure presentation barrier, independent of GPU clocks. |

GPU pstate overrides are intentionally unsupported now. This historical
stage did not qualify full DRM DisplayRuntime HDR suspension or multi-output
secure presentation aggregation.

## Stage 218 — Source DisplayRuntime output frame token routing

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/display/display_runtime.cpp (bindFrames, generation tokens, redraw signal) | src/display/output_frame_binding.rs | One source global frame token allocator shared by every bound output; map local generations to the compositor generation, update retained output model, use existing native output events. Complete wl_surface.frame at Drawn rather than flip, report image presentation, withdraw discarded token or notify secure presentation, forward repaint reasons. |
| Source Compositor::frameDiscarded | src/compositor/fence_watch.rs | Restore callbacks of a discarded global frame generation over stable live surface identities. |
| Actual native loop regression | tests/drm_framebuffer.rs | Two output runtimes with fake KMS and real event/cookie handling; both local frame 1 map to distinct global tokens, callbacks for each surface only on its own draw, out-of-order flips preserve token mapping, failed commit restores callback, next real draw completes once. |

The output driver host explicitly supplies the prepare phases; actual
production EGL/GBM scene host, capture and HDR remain separate work.

## Stage 219 — Source native DRM display metadata discovery

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/display/display_runtime.cpp (native discover/initialize) | src/display/native_discovery.rs; display_runtime.rs | Reuse typed drm-rs NativeOutputConfig selected by existing discovery. Convert source mode timing/flags and Latin-1 name, native/current/alternate preferred, EDID identity/model/make, MST path/base connector, driver-based virtual/internal/external classification, actual reported HDR capability and color state, source stable DisplayIdentity. Virtual fallback and initial publication shared with existing source virtual branch. |
| src/backend/drm/drm_backend.cpp (deviceKey); drm_output.cpp (publicName); core/compositor_shell.cpp (populateOutputModel) | src/display/native_discovery.rs | Source sysfs device canonical identity with path fallback, foreign renderer public connector prefix, output pixel/physical size, subpixel and native refresh model. |
| Source native metadata regression | tests/drm_output_discovery.rs; tests/display_runtime.rs | Actual typed drm-rs fake probe, MST/native name/EDID, selected timing, HDR metadata, native/virtual identity and logical initial layout; canonical sysfs fixture tests. Existing virtual discovery regressions unchanged. |

Native DRM hardware and actual HDR capability reporting are supplied by the
future initialized backend; tests use controlled discovery snapshots.

## Stage 220 — Source output scene preparation and rendering

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/display/display_runtime.cpp (output render context, beginFrame, prepare frame) | src/display/output_frame_binding.rs | Source frame demand, clock/period, renderer color context, scene preparation and live texture upload, global draw token and presentation submission now callable by the native output draw host. |
| src/compositor/compositor.cpp, src/compositor/surface.cpp, src/scene/surface_node.cpp (frameStarted, presentation abandonment) | src/compositor/fence_watch.rs; sub_surface.rs; scene/surface_node.rs | Stable surface snapshots, defer feedback destruction outside borrow; abandon unsent feedback only when no other output can present it. |
| Native EGL and frame feedback regression | tests/drm_framebuffer.rs; tests/presentation.rs | Real Mesa software EGL draws the source SHM texture into a native target and verifies red pixel output, controlled KMS frame callback and presentation routing, and multi-output abandoned feedback. |

Physical DRM/GBM output rendering and the production draw host are subsequent work.

## Stage 221 — Source DRM scene draw host

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/backend/drm/drm_output.cpp (renderAttempt) | src/backend/drm/scene_output_host.rs | Native renderer/target draw host, prepare once per generation including retry, source previous composited primary stand-in, validated direct/overlay promotion, layout-change damage, source software tint and untinted swap-buffer repaint, frame draw mark/fence and reset of temporary presentation/time metadata. |
| Source GBM acquire and frame acceptance | src/backend/drm/scene_output_host.rs; drm_output_frames.rs; submitted_frame.rs | Production GBM target uses existing EGL/GBM swap, import and transfer ownership. Driver clears temporary promotion flags on all attempt results including rejected commit; existing native frame lifecycle still owns presentation and scanout retirement. |
| Native scene draw host regression | tests/drm_framebuffer.rs | Actual Mesa EGL SHM draw and source presentation through native output runtime with a controlled pbuffer target and fake KMS; verifies pixel, callback and presentation sequencing. |

Production GBM target exists, but full backend assembly, output planner eligibility,
device tint/HDR policy and real DRM are not yet integrated or verified.

## Stage 222 — Source native scene output construction and scanout eligibility

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/backend/drm/drm_output.cpp (native output/target construction); src/display/display_runtime.cpp (bindFrames) | src/display/native_scene_output.rs | Construct the source disabled output from its typed native config and existing GBM renderer, framebuffer importer, native page-flip source, renderer/scene and global generation allocator. Wire source binding before first modeset; shared owners do not open a second device. |
| src/display/display_runtime.cpp (scanout planner and full repaint query) | src/display/native_scene_output.rs; src/backend/drm/drm_output_frames.rs | Source direct/overlay eligibility: active HDR, experimental managed color, missing/split/mirrored applied configuration, pending capture, non-origin/rotation/render-scale mismatch all disable promotion. Existing source scene proposer and KMS validator perform the actual selection. Query scene full repaint on all scheduled requests including internal source warm-up. |
| Source scene binding regression | tests/drm_framebuffer.rs; tests/overlay_candidate.rs | Construct bound output with real software Mesa EGL and controlled KMS before enable; image pixels, draw and presentation sequencing, exact planner gates with real scene candidate, full repaint query for external/internal requests. |

Physical GBM/DRM device tests and complete native backend enumeration/transaction
owner and embedded shell integration remain pending.

## Stage 223 — Source native output color-transform selection

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/backend/drm/drm_output.cpp/h (setColorTransform, blendsColorTransform, renderAttempt) | src/backend/drm/drm_output_frames.rs; drm_output_runtime.rs; scene_output_host.rs | Store requested color transform in source driver, use existing KMS CTM/LUT when supported; only software blend when unsupported/rejected and SDR. On HDR keep the requested SDR transform; effective native HDR state controls renderer mode and promotion. Source identity transition repaints the four swap buffers and counts successful swaps independently of framebuffer acquisition or commit. Native runtime queues reentrant color requests. |
| Source renderer and capture order | src/display/native_scene_output.rs; src/render/egl_renderer.rs | Source output-rendered/capture callback before tint, cursor tint after selecting software fallback, EGL swap success separately from source acquire. |
| Native color regression | tests/drm_framebuffer.rs | Controlled KMS CTM property and rejection/fallback, source four swaps including failed acquisition, effective HDR retains requested SDR tint; real Mesa software EGL verifies red pixel before capture, after blend and after untinted restoration, source cursor tint and actual feedback. |

The complete native HDR mode transaction (target format/metadata/rollback),
night-light/session owner and physical color programming remain pending.

## Stage 224 — Source DRM backend native device ownership and selection

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/backend/drm/drm_backend.cpp (open, closeDevice, device ordering and capability discovery) | src/backend/drm/native_backend_device.rs | Original explicit/automatic device paths (system libdrm primary-node enumeration, up to sixteen), native seat-owned fd loan, Smithay drm-rs universal-plane/atomic checks, display-capable-first and boot GPU/driver preference; return all rejected/unselected tokens before final chosen-file capability check. |
| Source DrmBackend device and renderer ownership | src/backend/drm/native_backend_device.rs; src/backend/session/session.rs | Retain one real seat descriptor through shared DRM/GBM, native framebuffer/cursor importer and single event source. Foreign device has no second GBM or AMD boost; release native loan only after final owner. Native probe uses existing typed DRM resource/connector selection and source managed-color environment gate. |
| Source native ownership regressions | src/backend/drm/native_backend_device.rs (unit tests) | Deterministic controlled seat loan checks exact close order/token/descriptor and retained importer/page-flip owner, source boot_vga, no-display fallback, actual DRM ioctl error on a socket, system libdrm primary enumeration. |

Actual libseat KMS device/GBM, renderer assembly for all outputs, multi-device
refresh and live hardware remain unverified.

## Stage 225 — Source native hardware cursor integration

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/backend/drm/drm_output.cpp (init, commit, finishFlip, disable, cursor sink) | src/backend/drm/drm_output_frames.rs; drm_output_runtime.rs; src/display/native_scene_output.rs | Native output creates the existing source double-buffered DrmCursor with its actual native device owner; controller knows whether cursor is owned. Commit marks flip pending; last completion or timeout releases deferred cursor image/move before queued commit. Disabled/blanked heads accept silently, HDR refuses hardware cursor, disable hides. Source runtime implements existing output CursorSink with safe queued reentrant hide/move. |
| Source cursor/software tint boundary | src/display/native_scene_output.rs | Bind the real native cursor tint to output renderer's prepare/scanout policy, retaining capture-before-tint. |
| Native cursor integration regressions | tests/drm_framebuffer.rs | Controlled KMS and cursor buffers verify atomic cursor plane ownership, deferred upload/move after actual flip and timeout, HDR plane clear/refusal, disable. Real Mesa bound host plus controlled cursor verifies exact BGRA tint and restored identity. |

Physical cursor hardware and full native output router/shell installation
remain pending.

## Stage 226 — Source native HDR capability and inherited SDR reset

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/backend/drm/drm_output.cpp (constructor, hdrFormats, supportsHdr) | src/backend/drm/output_hdr_capability.rs; src/display/native_scene_output.rs | Source EDID sink capability and rounded peak, native connector property gates, exact preferred 10-bit primary formats, actual EGL ten-bit target/managed-color checks; foreign or disabled outputs refuse. Bound native output exposes capability for DisplayRuntime without enabling HDR. |
| Source inherited HDR reset on first SDR modeset | src/backend/drm/scanout_controller.rs; drm_output_frames.rs | Reuse original native connector-property reset policy; effective HDR remains false, first valid SDR modeset clears inherited signaling and later flips do not repeat it. |
| Native regression | tests/drm_output_discovery.rs; tests/drm_framebuffer.rs | Real typed DRM snapshots and CTA EDID vectors, controlled EGL eligibility and managed-color checks, exact first-mode connector properties through controlled KMS and subsequent flip. |

Physical HDR transport, device configuration transactions and actual Night
Light/session owner remain pending.

## Stage 227 — Source primary DRM renderer and target initialization

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/backend/drm/drm_backend.cpp (createOutputs, initRenderer) | src/backend/drm/native_renderer_outputs.rs | Query native primary routes first, preserve selected XRGB/ARGB format, create the shared actual EGL renderer on the native GBM device, allocate all output targets without modeset or model publication. On alternate managed initialization failure, destroy partial targets before renderer, rediscover resources and retry exactly baseline SDR; baseline or rediscovery failure aborts. Native timing from seat and source NVIDIA refresh-clock policy. |
| Source DrmOutput::init / DisplayRuntime bind separation | src/display/native_scene_output.rs; drm_output_discovery.rs; scanout_controller.rs | Prepared native output retains its source config/driver, target, cursor and HDR capability before callback/model binding; copies only native config values into scanout controller. Binding verifies same renderer identity. |
| Renderer initialization regression | src/backend/drm/native_renderer_outputs.rs (unit tests) | Real Mesa EGL context and pbuffer allocated for controlled managed target failure, exact target-before-renderer cleanup/requery and baseline fallback, actual baseline target frame, no retry after baseline/requery failure. |

Actual GBM renderer/target creation requires native GPU; full multi-device
backend, display model binding and first modeset transaction remain pending.

## Stage 228 — Source initial native output models, scene binding and cursor routing

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/core/compositor_shell.cpp (populateOutputModel, applyScale); src/display/display_runtime.cpp (initialize, bindFrames) | src/display/native_initial_outputs.rs; native_scene_output.rs | Bind all prepared native heads to their existing shared renderer and exact source identity/model; assign output scale, horizontal initial logical geometry, scene/WM/input/renderer scale, source manager hardware/applied snapshot and surface views. No modeset during binding/publication. Device metadata stays with each head including foreign scanout identity. |
| Source DisplayRuntime::updateCursorTargets | src/display/native_initial_outputs.rs; src/cursor/cursor.rs | Existing output cursor router with source destination mapping, weak per-output sink lifetime, uniform normal single-destination scale gate, source cursor scale/position refresh; mixed/rotated/mirrored outputs compose cursor, per-head HDR/plane refusal handled by router. |
| Native initialization regression | tests/drm_framebuffer.rs | Two actual Mesa EGL targets with a shared renderer, actual source model identities, fractional scale/topology/WM/input, controlled native KMS no initial commit before explicit enable, native cursor routing and mixed-scale rejection. |

The source native multi-device boot/reprobe/configuration transaction owner,
Wayland global installation and real session remain pending.

## Stage 229 — Source initial automatic multi-device DRM backend startup

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/backend/drm/drm_backend.cpp (refreshDevices startup); src/core/compositor_shell.cpp (native session/backend startup) | src/backend/drm/native_backend_startup.rs | Actual libseat session, original primary backend/device selection then initialized primary renderer; automatic secondary primary-node enumeration sorted by path, skip primary/known, skip and log failed secondary, fail enumeration itself; explicit single-device path never enumerates others. Retain ordered heads and native device owners with targets destroyed before renderer/device. |
| Source foreign-renderer output initialization | src/backend/drm/native_renderer_outputs.rs; src/display/native_initial_outputs.rs | Each foreign device probes its own connector/planes and owns its actual KMS importer/cursor/page flips, shares primary GBM/EGL renderer, uses source foreign linear-first allocation and rejects HDR. Keep primary-first native heads with actual device identity. |
| Startup policy regression | src/backend/drm/native_backend_startup.rs (unit tests) | Source sorted secondary order, duplicate/primary skip, failed secondary does not prevent others, enumeration failure aborts and explicit device never enumerates others. |

Full native backend startup with physical libseat/DRM, dynamic reprobe,
native configuration application and shell activation remain unverified.

## Stage 230 — Source native session and compositor scene scheduling

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/core/compositor_shell.cpp (seat activeChanged, scene change, secure presentation, initDrm); drm_backend.cpp (onSessionActiveChanged) | src/core/native_session_runtime.rs; src/display/native_initial_outputs.rs | Actual native backend startup can bind source initial display/runtime, source secure presentation observer, GPU sleep/active signal and native libinput backend; source scene requests distinguish client work vs compositor/drag, and actual presented secure output ID routed to the session controller. Seat loss disables output runtimes, cancels drag/retires closing scene and pauses input; activation emits source topology invalidation rather than blindly enabling. |
| Source output frame safety under provider disable | src/backend/drm/drm_output_frames.rs; drm_output_runtime.rs | Native seat active check prevents modeset/commit after nested provider disable, including if it occurred during renderer draw; retain original scanout ownership on inactive session. Scene-change request coalesces compositor flag into existing source scheduler. |
| Native session integration regression | tests/drm_framebuffer.rs | Controlled actual bound two-output native runtime with real Mesa renderer, source scene requests, fake synchronous provider disable stops both native outputs without KMS, resume invalidates; provider inactive during controlled host draw cannot reach KMS. |

Production libseat/input startup not run in cloud. Native output configuration
transaction, Wayland capability/output global installation and dynamic reprobe
remain pending.

## Stage 231 — Source native Wayland capability globals

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/core/compositor_shell.cpp (initDrm native globals and scanout feedback) | src/core/native_wayland_globals.rs | Actual renderer's DMA-BUF imports advertised through existing native global, timeline explicit sync only after actual capability probe, monotonic presentation only on source primary clock. Source associated fullscreen scanout policy and manager refresh, exact single logical/single destination enabled SDR nonforeign primary-plane feedback gate. No unsupported color-management or packed RGB10 SHM advertisement. |
| Source same DRM file lifetime for timeline operations | src/render/drm_syncobj.rs | Reuse the existing native seat descriptor via shared AsFd owner; imported timelines retain ownership, no second DRM master. |
| Native protocol regression | tests/linux_dmabuf_protocol.rs; tests/drm_framebuffer.rs | Actual client registry over adopted socket with conditional explicit sync and presentation, native unsupported ioctl probe, exact scanout feedback eligibility on two-output bound runtime. |

Physical DMA-BUF/syncobj and full native output activation/global ownership,
image capture and color management remain pending.

## Stage 232 — Source CRTC framebuffer export and native modeset buffer preparation

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/backend/drm/drm_device.cpp (exportCrtcFramebuffer) | src/backend/drm/crtc_framebuffer.rs; drm_device_api.rs; drm_framebuffer.rs | Actual drm-ffi GETCRTC/GETFB2 and Smithay drm-rs PRIME export; preserve modifier, pitch, offsets and raw FourCC, use existing Smithay DMA-BUF plane owner. Close each distinct ioctl-owned GEM handle exactly once, including shared GBM file, export failure and gaps. |
| src/backend/drm/drm_output.cpp (fillModesetBuffer) | src/backend/drm/modeset_buffer.rs; scene_output_host.rs | Source independent full black target, conditionally export/import matching old scanout only when permitted by secure carry policy; copy carried frame into owned texture, retain import through frame end and swap, restore previous renderer context. Require actual target HDR support, source peak/reference white; TEST_ONLY, inherited/HDR and blanked SDR routes do not carry old scanout. |
| Native rendering and ownership regression | src/backend/drm/crtc_framebuffer.rs; modeset_buffer.rs; tests/drm_framebuffer.rs | Controlled GEM handle export and cleanup, native ioctl failure, real Mesa EGL black/copy pixels and owned carry texture via controlled import, mismatch and actual 8-bit HDR refusal. |

Physical CRTC export/import and the grouped configuration transaction/adoption
of prepared modeset buffers remain pending.

## Stage 233 — Source grouped native DRM configuration request transaction

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/backend/drm/drm_output.cpp (configure preflight) | src/backend/drm/drm_output_configuration.rs; drm_output_frames.rs; submitted_frame.rs | Source duplicate connector/CRTC/primary per native device, configuring/retiring/session validity, cross-device uncertified secure and inherited HDR gates, reference white and actual HDR eligibility. Source previous pending/current secure frame and compensation-dark policy, separate inherited signaling state. |
| Source candidate/previous atomic requests and DeviceBatch transaction | src/backend/drm/drm_output_configuration.rs; scanout_controller.rs; drm_output_frames.rs | Actual source scanout controller builds candidate and old/parked compensation properties, combine per existing native DRM device, all TEST_ONLY before blocking commits, existing multi-device compensation in reverse, explicit failed device/status and committed/restored/inherited/parked outcomes. This phase does not publish an attempted mode or release old scanout ownership. |
| Grouped native configuration regression | tests/drm_framebuffer.rs | Two actual controllers sharing one device issue a single grouped native fake-KMS test/commit; source preflight gates, rollback with old route, secure parking, topology invalidation and exact candidate/compensation properties. |

Next phases: reserve native configuration target and blobs, adopt all
acknowledged outputs before notifications, connect actual DisplayRuntime
configuration and native hardware.

## Stage 234 — Source acknowledged configuration adoption and resource ownership

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/backend/drm/drm_output.cpp (configure Prepared and adoption) | src/backend/drm/drm_output_frames.rs; submitted_frame.rs; scanout_controller.rs | Scoped source mode/HDR blob ownership and prepared compositor buffer, configuration guard, candidate primary geometry. On acknowledged grouped result replace old frame owners, mode/HDR blob and source scanout active planes, actual reference white/period and secure state, tokenless modeset scanout without fake presentation; compensated parked route remains disabled. Failed TEST_ONLY drops only candidate resources. |
| Source target replacement and notification ordering | src/backend/drm/drm_output_runtime.rs; scene_output_host.rs | Replace source target only after releasing old scanout buffer; use existing renderer host and target trait, update reference white. Guard prevents nested configuration. Adopting emits no queued events until group has updated all output owners; error checks precede consuming new buffer/target. |
| Native ownership regression | tests/drm_framebuffer.rs | Actual source grouped controlled KMS commit followed by both output adoptions, exact old buffer-before-target release and observer visibility of both new states, no invented flip token. Failed TEST_ONLY retains old scanout and destroys only candidate blob/storage. |

Next phase: connect real native prepared GBM/EGL targets, grouped transaction
execution and adoption to DisplayRuntime's configuration request.

## Stage 235 — Source native grouped modeset execution and adoption

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/backend/drm/drm_output.cpp (configure preparation/commit/adoption) | src/display/native_configuration.rs; src/backend/drm/drm_output_runtime.rs | Actual native mode request resolves bound heads, prevalidates source route/secure/HDR, reserves source mode blob, creates candidate GBM/EGL output target and black/carry buffer, verifies actual HDR 10-bit format/modifier, allocates metadata, prepares grouped requests. Lock all native runtime targets before KMS, then adopt exactly acknowledged routes before any notifications; failed TEST_ONLY preserves old owners and failed compensation invalidates native topology. |
| Source native output mode/format and carried ownership | src/display/native_initial_outputs.rs; src/core/native_session_runtime.rs; src/core/native_wayland_globals.rs | Preserve per-device native fallback framebuffer format, source current mode and safe carried texture for later startup cover; source topology epoch and effective scanout metadata stay aligned with transaction. |
| Grouped native orchestration regression | tests/drm_framebuffer.rs | Two source bound outputs on real shared software Mesa EGL with controlled native KMS: actual black candidate targets, grouped TEST_ONLY no enable/commit, grouped tokenless commit adopts both outputs, continued cursor/feedback/session behavior. |

Production target allocation uses existing native GBM; physical hardware and
higher-level DisplayRuntime configuration/controller and output global
activation/reprobe remain pending.

## Stage 236 — Source DisplayRuntime exact native configuration policy

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/display/display_runtime.cpp (configureExact, independentColorRoutes) | src/display/native_exact_configuration.rs | Validate the actual hardware/revision, source request-to-native-mode comparison, virtual GPU software blank on powered-off heads, exact physical layout-change test, avoid resetting unrelated heads on color-only requests and skip unchanged native modes. Source HDR eligibility, native independent routes, startup/secure/Night Light gates, suspended preview/recovery choices and requested SDR reference white. |
| Native configuration invocation and error translation | src/display/native_exact_configuration.rs | Invoke existing grouped source native modeset, map native test/commit/rollback/invalidation/resource errors and failed device to affected displays; update suspended color only after commit, reapply source SDR tint. |
| Source policy regression | tests/display_configuration_validator.rs | Native mode exactness, logical-only no-op, color-only isolation and coordinated layout, software blanking, fresh and deferred HDR blockers and independent clone routes. |

The runtime policy is ready to be attached to the higher-level display delegate;
native output/global publication, fallback recovery and Night Light owner
remain pending.

## Stage 237 — Source applied native output publication

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/display/display_runtime.cpp (publish, updateLitViews, updateOutputColorModes) | src/display/native_output_publisher.rs | Apply physical current modes and source logical/native geometry/scale/rotation, source primary single-route direct scanout flag, output color from actual effective HDR and common encoding for clones, unlit logical views from power policy. Reuse native output globals, only publish first destination per logical clone, remove disabled globals except recovery baseline/unpublished state; preserve stable existing globals. |
| Source publication callbacks to runtime | src/display/native_output_publisher.rs; src/core/native_session_runtime.rs | Source actual manager publisher, scene/WM/input topology, cursor routing, surface membership and existing SceneSync; secure session output list updates on applied display state. No publication before successful native configuration; transient Rust borrow retries outside current callback. |
| Native publication regression | tests/drm_framebuffer.rs | Actual Mesa shared renderer/controlled native KMS, adopted Wayland registry reports two wl_output globals after grouped modeset, disabled/re-enabled output global lifecycle and retained first identity, source HDR encoding, mixed-scale and empty/unpublished baseline retains global IDs while clearing desktop. |

Source rotation/startup transition capture, topology reprobe and complete
shell runtime owner remain pending.

## Stage 238 — Source native power planning and transaction

| Source | Rust | Status |
|---|---|
| e6f5c43 src/display/display_runtime.cpp (setPower) | src/display/native_power.rs; native_exact_configuration.rs | Source physical target validation, On/Off/Suspend map, changed-active destinations only, source off/virtual software blank, exact applied mode selection and previous requested white. Global idle wake set and explicit per-display override; last lit transition requests lock before KMS, power state changes only after actual grouped commit. Prior active HDR is recorded as suspended when powered down. |
| Native power/session operations | src/core/native_session_runtime.rs; src/display/native_output_publisher.rs | Source lock shield transition, secure dark output acknowledgement, closing scene retirement, lit-view power query and rollback recovery. |
| Source power policy regression | tests/display_configuration_validator.rs | Global last-lit lock, virtual blanking, explicit already-off idle wake override, targeted wake and unaffected route, unknown and exact missing mode rejection. |

The source suspended HDR restoration/Night Light owner, input wake
and high-level delegate publication hook are next. Real DPMS/KMS hardware
remains unverified.

## Stage 239 — Native HDR suspension and Night Light policy

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/display/display_runtime.cpp (HDR, Night Light, lock, setPower) | src/display/native_hdr_runtime.rs; native_exact_configuration.rs; native_power.rs | Suspend active HDR for nonneutral Night Light, lock and power-off; restore only when source eligibility gates permit. Actual grouped native mode transaction and color update, preserving prior SDR tint; no repeated suspension or failed restore loop. |
| Source policy regressions | tests/display_configuration_validator.rs | Night Light suspension and neutral restoration, lock and power eligibility, failure and PQ tint guards. |

The native owner and startup/hotplug fallback remain pending. Physical
KMS and HDR display verification requires a real GPU.

## Stage 240 — Native display runtime owner

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/display/display_runtime.cpp (configure delegate, initial topology, Night Light and session observer) | src/display/native_display_controller.rs; display_topology_coordinator.rs | Own the actual native backend, source exact configuration and power callbacks, display configuration controller, Night Light timer and session observer, and native Wayland global owners; reuse the source topology candidate. |
| Source updateLitViews / updateOutputColorModes | src/display/native_output_publisher.rs | Separate color/power refresh from layout publication; retry busy scene through source event loop; stable native globals on HDR change. |
| Source native rollback failure | src/display/native_exact_configuration.rs | Unpublish stale applied configuration when the native rollback fails. |

The initial exact request is integrated but automatic recovery fallback,
new native resource allocation and topology reprobe are pending. This
owner is not yet connected to a complete compositor executable. The
color-management protocol and physical DRM remain unverified.

## Stage 241 — Source automatic native recovery fallback

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/display/display_runtime.cpp (configure) | src/display/native_fallback_configuration.rs; native_display_controller.rs | Exact explicit preview and commit; automatic TEST_ONLY recovery tries requested HDR then affected-group SDR and all SDR before bandwidth fallback. Reuse the source DrmModeFallbackPlanner, external modes only and lower clock/nonincreasing resolution/refresh; validate each candidate, bound to seven rounds plus internal-panel rescue, reject stale hardware/epoch. |
| Source fallback regression | tests/display_configuration_validator.rs | HDR fallback does not downgrade pixel mode, exact explicit preview/commit, affected connector, bounded resource retries, single-output rescue, stale topology. |

Resource retry loop is tested against controlled allocation callbacks; the
actual native owner supplies no alternate route allocator until topology
reprobe is implemented. Physical KMS remains unverified.

## Stages 242–244 — Source no-DRM shell and executable

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/core/compositor_shell.cpp (headless initialization, source session gate/input sink and pointer-target observer) | src/core/headless_shell.rs | Real owner of Wayland globals, WM, virtual output publication, original headless clock, input and shutdown. Independent native libwayland registry client tests both trusted and ordinary adopted connections. |
| e6f5c43 src/main.cpp (source process startup/ready/signal teardown) | src/main.rs | Linux process entry point for active no-DRM mode, source locale/i18n and SIGPIPE, signalfd event loop for INT/TERM/HUP, inherited readiness byte and close, startup and teardown of actual headless owner. CLI help/version, unsupported modes reject, production binary built. |
| Integrated source client lifecycle | tests/xdg_shell_protocol.rs | Real Wayland XDG configure/ack + SHM buffer, delivered frame callback through actual integrated no-DRM clock, visible mapped WM window, output globals and shutdown. |

The source headless backend does not render a desktop. Actual named socket
binding in the cloud is unavailable; tests use existing native accepted
socketpairs. The full DRM root, session services, login, trusted control
listener and embedded shell remain pending. Locked dependency metadata
requires at least Rust 1.89; Rust 1.101 was verified, exact MSRV remains
unmeasured. No physical GPU tests.

## Stages 245–247 — Native wake, display service and source shell layers

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/display/display_runtime.cpp (wakeDisplays, resetWakeRetry, input userActivity) | src/display/native_wake_retry.rs; native_display_controller.rs | Actual input activity triggers native power callback for global idle targets; source four retries 100/200/400/800 ms, two-second cooldown, explicit off cancellation. Event-loop deferral avoids reentering borrowed Rust scene. |
| Source CompositorShell::initDisplay / DisplayRuntime outputColorChanged | src/display/native_display_controller.rs; native_power.rs | Actual DisplayConfigService with native session active gate, source HDR state/write and Night Light handlers, generic output-color notifications and refresh of native DMA-BUF scanout feedback. The host supplies its session bus after initialization; existing authenticated peer D-Bus tests pass, actual native bus service not yet launched. |
| Source CompositorShell constructor, session teardown and secure outputs | src/core/shell_layers.rs; headless_shell.rs | Source ordered surfaces/input method/switcher/transition/secure/startup cover/cursor hierarchy and separate drag/client cursors. Actual secure shield, SessionTeardown and display-output observer; same live XDG/SHM/frame client test now verifies source layer order, two secure output IDs and lock clipboard isolation. |

Native route alternatives and hotplug replacement, real authentication UI,
full embedded shell, physical GPU and named runtime socket remain pending.

## Stage 248 — Source first native resource fallback

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/backend/drm/drm_backend.cpp (tryNextConfigurationResources, first linear attempt) | src/display/native_fallback_configuration.rs; native_display_controller.rs | For automatic native recovery after failed TEST_ONLY, retry with actual linear GBM target allocation only when all heads are disabled and it has not been tried. No live route replacement; further route alternatives remain pending. |
| Source Night Light and secure observer | src/display/native_display_controller.rs | Preserve the final latest transform if native policy is borrowed, and reevaluate the actual session state on deferred secure changes. |

Physical GBM/KMS remains unverified; controlled source condition and exact
configuration policy tests pass.

## Stages 249–250 — Native reprobe retirement and preparation

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/backend/drm/drm_output.cpp (retireForReprobe) | src/backend/drm/drm_output_frames.rs; submitted_frame.rs; scanout_controller.rs; drm_output_runtime.rs | Stop scheduling, retain the lit route only when connector/CRTC/primary route survives with SDR and no client scanout references; otherwise blocking tokenless atomic retire, omit vanished connector properties. Failed retire retains buffer lifetimes, successful retire releases frame and presentation owners and ignores late flip tokens. |
| Source src/backend/drm/drm_backend.cpp (reprobe, queryOutputs) | src/backend/drm/native_reprobe.rs; native_renderer_outputs.rs | Prepare actual replacement native targets for existing devices with the same renderer, previous native routing and original HDR SDR cap, connector resource list, source reset route/linear attempt; retain replacement route identity before retirement. |

Three controlled KMS retirement regressions plus exact route planning
pass. The current-device preparation/retire steps are not yet connected
to atomic topology replacement and device hotplug; physical DRM requires
a real GPU.

## Stages 251–253 — Replaceable native output ownership and stable globals

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/display/display_runtime.cpp (replaceOutputs, bindFrames) | src/display/native_initial_outputs.rs; native_output_publisher.rs; src/core/native_session_runtime.rs | Native output collection owns head lifetimes across callbacks and permits replacement, with source head-specific subscriptions re-bound. Kept wl_output globals follow exact public connector name, enumeration order independent; removed connectors withdraw and no new global appears before actual layout publication. Cursor source reset and stable primary invalidation. |
| Source reprobe discovery/binding | src/display/native_initial_outputs.rs; display_identity.rs; src/core/native_session_runtime.rs | Bind genuinely new initialized targets against the existing renderer, persistent display identity, event loop and frame-token ownership. Preparation does not modeset, mutate old DisplayManager state or publish new globals. |
| Native controlled KMS + real Mesa/Wayland regression | tests/drm_framebuffer.rs; tests/linux_dmabuf_protocol.rs | Existing live shared EGL test extended to reorder/remove outputs with unchanged native global IDs, rebind actually allocated fresh target, stable identity and no new modeset/publication before install. |

The source current-device reprobe owner, udev/seat callbacks, and
addition/removal of DRM devices are next. Physical GPU remains unverified.

## Stages 254–255 — Native current-device reprobe and hotplug signal

| Source | Rust | Status |
|---|---|---|
| e6f5c43 src/display/display_runtime.cpp (reprobe), DisplayTopologyCoordinator | src/display/native_display_controller.rs; native_output_publisher.rs; native_power.rs | Actual current-device probe prepares/rebinds new shared renderer targets, checks topology epoch, retires old route owners, unpublishes on partial failure; remaps same connector globals, rebinds callbacks, retains previous identity and prunes absent power/wake/HDR entries. Existing topology coordinator installs baseline and tests/commits restored layout. |
| Source src/backend/drm/drm_backend.cpp (hotplug monitor) | src/backend/drm/native_backend_device.rs; native_display_controller.rs | Native udev monitor forwards immediate invalidation and coalesced reprobe to actual source runtime. HDCP filtering uses typed drm-rs property query on an already borrowed libseat fd, never opens another primary node. |

Native current-device connector changes are integrated; auto addition and
removal of separate DRM devices, further route alternatives, full desktop
startup, and physical GPU test remain pending.

## Stage 256 — First parallel source module integration

Six independently developed source-faithful slices (Astra workers), merged
into the same pinned Rust checkout and checked together before publication.

| Source | Rust | Status / tested boundary |
|---|---|---|
| src/accelerators, input/keyboard_settings | src/accelerators; src/input/keyboard_settings.rs | Original XKB positional identity, manager priority, tables, configuration/history, menu shortcuts, hot corners and keyboard settings D-Bus; 50 targeted tests. Production controller, physical filter and owner installation remain separate. |
| src/wm/desks, scene/desk_switch_node | src/wm/desks; src/scene/desk_switch_node.rs | Source desk identities, transient-root/window ordering and activation, preferences, swipe/snapshot animations; 19 desk + 16 animation tests (actual Mesa GLES pixels). Overview/controller/gesture installation pending. |
| src/auth | src/auth | Move-only zeroed secret, source AuthController/status/view state, login sessions, framed greetd transport on synthetic Unix socketpair and PAM mock boundary; 19 tests, no actual PAM/greetd invocation or production auth. |
| src/session | src/session | Source ScreenSaver1, SleepLock, PowerButton, Applications1, WindowDebug1; isolated peer D-Bus, actual delay FD and output barrier, cookie owner and reply ordering. No actual privileged/system power actions or live graphical session. |
| src/shell/clipboard; shell/common/mime_icons | src/shell/clipboard; src/shell/common/mime_icons.rs | Source MIME/text/password filters, atomic storage, clear-generation async race, native selection pipes/history, D-Bus toggle, pinned Toolkit ICU localization; 9 integrated tests. Picker rendering and live shell owner pending. |
| src/xwayland | src/xwayland; native ProtocolState shell registry | Source runtime directory/flock, 64-bit associations, private xwayland-shell-v1, server displayfd/Xauthority/restart, selection MIME/INCR/FD lifetime, _NET_WM_ICON, FdWatch, real x11rb XFixes wire peer. 24 source unit + 4 isolated wire tests. No full XWM or actual X server launch. |

The first six slices and Xwayland outgoing selection delta passed all-target
checking and 152 combined targeted tests, before a session peer-ordering
regression delta (verified separately on its own checkout). Full suite is
the publication gate. Source module owners and full graphical desktop
remain incomplete; no hardware DRM/live XWayland/real auth claim.

## Stages 257–259 — Native device refresh, alternate routes and second parallel wave

| Source | Rust | Status / tested boundary |
|---|---|---|
| e6f5c43 src/backend/drm/drm_backend.cpp (refreshDevices, retireDevice, reprobe) | src/backend/drm/native_backend_startup.rs; native_reprobe.rs; native_display_controller.rs; drm_device_api.rs; page_flip_events.rs; drm_output_frames.rs | Reconcile automatic primary-node list, preserve retained device order, append successful new secondary devices sharing primary renderer. Confirmed removed devices invalidate importer/cursor, stop old event reader and clear old owners without KMS requests, stale applied state unpublished on failure. Typed discovery and fresh targets precede remaining route retire; controlled removal and source path-order tests pass. |
| Source DrmBackend::tryNextConfigurationResources (alternate CRTC/plane routes) | src/backend/drm/native_route_recovery.rs; native_display_controller.rs | Actual recovery only when no heads enabled, first linear then source bounded alternate index 1–7; exact same ordered connector names required, old model/global identities kept, new targets use existing EGL and frame owner, invalidate on unsafe changes. Controlled source bounds/policy tests; physical route allocation remains unverified. |
| Parallel accelerators slices 2–4 | src/accelerators; input/input_manager.rs | Physical XKB layout chord, source filter/controller and controlled dispatch, Alt+Tab/Meta/snap/WM, authenticated Shortcuts1 D-Bus recording/conflicts, no real external command. |
| Auth slices 2–5 | src/auth | Source login/catalog/view grid and password field logic, native event-loop greetd adapter, fixed-path PAM-helper adapter verified using synthetic subprocess; actual PAM/fprintd/AccountsService and embedded UI pending. |
| Desks slices 2–4 | src/wm/gestures; src/scene/overview_node.rs, overview_desk_bar.rs | Source gesture path, rendered overview geometry and desk preview capture budgets, real Mesa pixels, source controller/owner follow next. |
| Clipboard slices 2–3 | src/shell/clipboard; src/wm/window_manager/paste.rs | Actual picker model, guarded native keyboard paste, Wayland socketpair roundtrip, Toolkit-decoded image previews, precise history format and cancellation. Embedded widget painting pending. |
| XWayland slices 3–4 | src/xwayland; native Wayland protocol state | Source argv/env/auth and readiness channels, private keyboard grab, typed x11rb plus narrow native libxcb nonblocking FIFO reply boundary. Native isolated wire tests, no launched XWayland/complete XWM. |

The verified second parallel wave passed 191 combined target cases together;
the native change passed its focused source policy, physical-device-removed
controlled KMS and hotplug tests. Full suite is the publication gate, without
a physical GPU or live desktop claim.

## Stages 260–261 — PanelTexture and third parallel source wave

| Source | Rust | Status / tested boundary |
|---|---|---|
| Source toolkit_host PanelTexture | src/toolkit/panel_texture.rs; src/render/renderer.rs; src/render/egl_renderer_draw.rs | Source pending upload, CPU damage/cache, GPU texture retention and size/scale fallback; verified actual Mesa GL pixels. Actual embedded GPUI host not connected. |
| Accelerators 5–6 and desks 5–7 | src/accelerators; src/wm/overview; src/wm/desks; src/input | Actual WindowManager overview, gesture and accelerator runtime owner with source lifecycle; source dispatch tests. |
| XWayland 5–7 | src/xwayland | Native asynchronous selection requests, exports and save restoration, real isolated X11 wire peer. No launched X server. |
| Notifications, control center, launchpad initial slices | src/shell/{notification,controlcenter,launchpad} | Source data, services, layout/controller policies and source search/paging behavior; embedded visual shell incomplete. |

Third parallel wave verified 254 combined targeted cases; PanelTexture passed
two native Mesa cases. Full-suite check is the publication gate.

## Stage 264 — Fourth parallel source wave

| Source | Rust | Status / tested boundary |
|---|---|---|
| XWayland 8–11 | src/xwayland | Native XFixes/Composite/Shape/Sync/Res/Render startup, root XSETTINGS/ARGB cursor, native X11 surface serial and Wayland commit association, window configure/ICCCM gravity and EWMH root properties from real WM. |
| Notifications 2–3; ControlCenter 2 | src/shell/{notification,controlcenter} | Native synthetic peer services and actual protected surface role; source timing/lifecycle/settings/tile policies. Actual desktop services and widget rendering pending. |
| Launchpad 2–5 | src/shell/launchpad | Source search, synchronized folder/cell model, navigation, wallpaper, DBus and page geometry. |
| MenuBar 1–4 and Decoration 1 | src/shell/menubar; src/decoration | Real isolated DBusMenu, GTK menu and registrar protocols plus source ApplicationMenu/native WM sources; source decoration font/caption/theme. |
| Accelerator stage 7 | src/accelerators; src/wm; src/input | Actual existing Desk/Overview controller linkage with source shortcut dispatch without independent policy. |

The fourth wave passed all-target check and 154 combined target tests; the
full suite remains publication gate.

## Stages 262–263 — Embedded panel surface and output prepare

| Source | Rust | Status / tested boundary |
|---|---|---|
| Source ShellWindow::produceFrame / PanelBuffer | src/shell/shell_window_surface.rs; shell_window_frame.rs; src/compositor/shell_buffer.rs | Actual PanelTexture shared renderer texture committed to existing surface and viewport, preserves buffer identity/damage and hides safely. Native Mesa pixel test and surface regressions. |
| Source Compositor::updateTextures / output prepare | src/display/output_frame_binding.rs; src/backend/drm/scene_output_host.rs | Actual native renderer's producer callback before surface upload and frame submission, once per prepared frame. Controlled KMS and real Mesa output/callback/presentation regression, including first buffer created during prepare. |

Focused 22 cases passed; actual GPUI embedded backend remains a dependency
boundary, not simulated as a completed desktop.

## Stages 265–267 — Fifth parallel wave, real source startup owners and panel scheduler

| Source | Rust | Status / tested boundary |
|---|---|---|
| XWayland 12–15 | src/xwayland; tests/xwayland_dnd_protocol.rs; xwayland_session_clipboard.rs | Native bidirectional DnD, XRes/scale, bounded process spawn/reap, actual Seat/Session lock restoration and independent CLIPBOARD/PRIMARY. Controlled child and native socketpairs; late source-owned XFixes NONE edge documented, no live X server/desktop. |
| Launchpad 6–7; Dock 1–2 | src/shell/launchpad; src/shell/dock; common/running_applications.rs | Source drag, timing, folder rollback, actions, Dock tooltip/interaction, exact isolated native D-Bus surface and runtime-only application entries. Actual embedded views and real external app services pending. |
| MenuBar 5–6 | src/shell/menubar | Source AppMenusView interaction and power menu policy, native isolated MPRIS and GTK Settings peers; physical bar/popup host and actual session services pending. |
| Decoration 2–5 | src/decoration; src/wm | Actual WM frame resize/actions, FreeType/Fontconfig/ICU/HarfBuzz text, real Mesa title/shadow/overview rendering and shared ThemePreferences owner. |
| Source CompositorShell constructor (headless owner) | src/core/headless_shell.rs; shell_desks_runtime.rs | Actual DecorationRuntime, overview/desk/switch/move/bar nodes in source container, real WM/input sink and frame-start advance with the same theme; no GPU screenshotter in headless mode. |
| OSD 1–2; Switcher 1–2; notresponding 1 | src/shell/osd; src/switcher; src/shell/notresponding | Source real OSD role/level/timers, scene switcher shader/shadow and existing cycle controller, native one-sheet-per-PID actual WM ping flow. Real framework services and GPUI widget rendering pending. |
| Capture 1–3 | src/wayland/protocols/image_capture.rs; src/shell/screenshot | Native protocol lifecycle, isolated actual Wayland/Mesa/SHM and crop/rotation/countdown, strict owner/epoch/privacy and canceled source handling. No default production capture global or live capture. |
| Source displayctl | src/bin/cutefish-displayctl.rs; src/tools/displayctl.rs; displayctl_hdr.rs | Source-compatible typed CLI, isolated actual DisplayConfigService and PTY preview/confirm/revert; no physical output changes. |
| Source WindowRenderer / PanelBatch integration | src/shell/panel_runtime.rs; window_renderer.rs; shell_window_surface.rs | Actual real ShellWindowSurface and PanelTexture native renderer callback owner; shared batch, dirty windows across outputs, native surface commits, cancellation and render-induced scheduling; targeted two-window real Mesa pixel test and original scheduling tests. GPUI native EmbeddedWindow backend remains dependency boundary. |

Inventory updated from pending to partial only when the respective Rust
module is present and the remaining source owner/transport limitation is
explicit. No claim of complete graphical desktop or physical GPU.

## Stage 270 — Seventh source wave

| Source | Rust | Status / tested boundary |
|---|---|---|
| Source XWayland 21–26 | src/xwayland | Actual native XWM managed toplevel, EWMH/ICCCM/XSync, verified XRes identity, source PNG icon cache ABI, server lifetime/epoch restart and startup error handling; native socketpair fixtures, live X server unverified. |
| Source ShellDrag | src/shell/shell_drag.rs | Actual Seat and DragController, deferred start, owned icon buffer, nonblocking native pipe and action negotiation; embedded widget host callback pending. |
| Source color management | src/wayland/protocols/color_management.rs; src/core/native_wayland_globals.rs; src/display/native_display_controller.rs | Native Wayland color management including output updates, actual Mesa renderer capability gate and packed RGB10 selection; hardware HDR unverified. |
| Source Dock WM | src/wm/dock_layout_manager.rs; dock_preferences.rs | Actual WM layout, preferences and timer over two outputs, private settings fixture. |
| Source ClipboardPicker, Wallpaper and icons | src/shell/clipboard; wallpaper; common/file_theme_icon.rs; launchpad/launchpad_view.rs | Picker view model and image handling, actual Overview/appearance peer, native Toolkit icon cache and launchpad preload. Embedded widgets and live session services pending. |
| Source MenuBar 13–15 | src/shell/menubar | Device use/inotify, reconnect policy, wireless and tray view with explicit isolated framework transport; actual live desktop services/panel host pending. |
| Source screenshot CLI and recording 1–3 | src/bin/cutefish-screenshot.rs; src/tools/screenshot.rs; src/shell/screenshot | Exact CLI options and isolated typed native D-Bus, recording owner lifecycle and overlay/toolbar geometry; real audio/capture and widget presentation pending. |
| Source ShellControl and allocator | src/wayland/shell_control_channel.rs; src/core/malloc_policy.rs | Explicit authorized preopened FD transfer and exact source glibc startup policy; no default socket/adoption, no test mutates live allocator policy. |

Full suite is the publication gate. Software-Mesa/native protocol and isolated
system-service fixtures do not establish a physical DRM or complete graphical
Medusa session.

The overview input regression fixture now advances the newly owned source
DockLayoutManager's initial 200 ms entry slide before testing the visible
dock hit region. The source animation itself remains unchanged.
The existing asynchronous D-Bus menu fixture waits for both actual submenu
model replies, not just recorded request arrival; no menu policy changed.
The dock cursor integration fixture likewise settles the source entry slide
before testing real pointer focus; native cursor policy is unchanged.
Shell-window drawn bounds and status-item protocol fixtures also advance
the actual source entry animation before testing visible geometry and input.

## Transactional core integration — first development checkpoint

This checkpoint keeps stage 270 as the source baseline. It does not certify a
physical GPU, a complete graphical session, or stable release readiness.

| Boundary | Integrated behavior | Regression suite |
|---|---|---|
| Session / backend | Shared runtime, native seat and initial DRM readiness; no false ready marker | headless_backend, session, native entry smoke |
| Wayland / XDG | Explicit role/configure and synchronized subsurface transactions; exact current damage distinct from upload debt | sub_surface, shell_surface, xdg_shell_protocol, surface_scene |
| Output frame scheduling | Explicit idle/callback-only/present plans; discarded presentation on lost flip, real verified recovery and full repaint debt | drm_framebuffer |
| Security / shell | Session-epoch grants, actual authorization boundaries, named logical output placement, status-item quotas | data_control_protocol, private_shell_protocol, status_items_view, wm_display_manager |
| XWayland | Owned readiness and generation, selection restoration; actual live test is opt-in | xwayland_session_clipboard and XWayland unit tests |
| Validation | Pinned toolkit source and native dependency CI, positive/negative smoke gates | docs/validation.md |

Local software Mesa and synthetic KMS are useful executable evidence, not
physical modesetting proof. Named Unix socket restrictions on the development
executor block the positive entrypoint and live XWayland smoke locally; CI
requires those positive tests and does not silently skip them.

## Transactional core integration — output and storage checkpoint

- Display debt is tracked per output and global frame token across render,
  accepted queue, presentation and discard; buffer-age repair stays separate.
- Early direct scanout uses applied surface metadata with validated storage
  reservations before EGL. Independent outputs have local viewport/occlusion;
  mirror, unsupported transformation, ambiguous route and capture fall back.
- Fence failures remain explicit. Independent native dependencies must all
  signal; client buffers used by EGL, scanout or capture remain retained until
  proof. Unknown hardware completion is not treated as reusable storage.
- wlr-layer-shell v1 is implemented as a permanent surface role with initial
  configure and ack, named output identity, stacking bands, work areas,
  exclusive keyboard handling and XDG popup adoption. External Dock/Panel
  apps can use the same compositor-owned output/work-area policy; no claim of
  protocol versions above v1.
- EGL partial-update damage remains a conservative bounding write region
  (required by the actual GL scissor); swap/repair debt preserves separate
  rectangles. True multiple-scissor draw splitting is not claimed.
- Software/native protocol tests and recording KMS fixtures are distinct from
  physical device test results. No stable release or hardware parity claim.

Energy policy: GPU clocks are managed by the driver and its normal dynamic
voltage/frequency scaling. Lawn creates no AMDGPU PEAK/stable-pstate context,
does not override power profiles, and never forces a clock on animation or a
missed frame. Frame scheduling, adaptive queue depth, VRR, damage tracking and
the measured timing counters are retained. Suspend still follows logind and
the existing secure-presentation barrier, without a separate GPU worker
release wait. This is the hardware-test baseline; animation cadence, actual
GPU clocks and power must be measured on real devices before drawing
performance/energy conclusions.

## Native-session integration checkpoint

The historical stage rows above describe their original snapshots, not the
current runtime. This checkpoint extends the transactional core with these
native owners; a source-integrated path and a successful physical desktop
session are different claims.

| Boundary | Current source integration |
|---|---|
| Session startup and shutdown | One shared scene, seat, WM and server. Native DRM/libseat configuration must complete before the ready byte; explicit `--no-drm` remains a separate virtual/test mode, not a fallback. `lawn-session` is a dedicated selectable Wayland entry point with a private runtime socket, readiness timeout and owned-child teardown. |
| Desktop visuals | Native WallpaperRuntime follows applied logical outputs, native pixel dimensions, Appearance settings/HEIC phase and secure picture loading; unavailable artwork has a color fallback. Internal desktop capture sources track output identity and are invalidated on blocked/sleep/retire. Native window switcher uses real compositor texture/icon/text rendering; overview and window decorations use their existing scene/WM owners. These native visual owners are not fabricated GPUI embedded windows. |
| Secure session | Native AuthRuntime connects the protected scene, seat input, authoritative authentication state and output-present barriers. Lock uses a verified fixed-path password helper with the selected PAM stack; native login requires the greetd socket, installed sessions, native input and a configured output. No fingerprint claim, no successful real PAM/greetd or physical lock/unlock claim from fixture tests. |
| Session services and clients | Native startup binds actual Applications1, read-only WindowDebug1, existing ScreenSaver/idle inhibition, input-method and MPRIS owners when their transports are available. Accelerator/application launch uses the real XDG activation token and the session's environment; blocked or unready sessions cannot launch through these hooks. XWayland remains a separate real process/epoch and needs the positive live test lane. |
| External shell | Public `zwlr_layer_shell_v1` v1 owns permanent roles, configure/ack, stable output identities, anchors/margins, additive zones, stacking, keyboard policy and pre-map XDG popup deferral. Optional installed `lawn-panel --panel` and `lawn-dock --dock` start only after the native listener is ready, with bounded event-driven restart and teardown of owned children. Missing packages do not fail compositor startup; namespaces and executable names grant no clipboard, capture or authentication rights. |
| Rendering and damage | Buffer-age repair remains separate from current presentation damage. Ordinary independently drawable scenes may use 2–4 disjoint GL scissors when their combined area is less than half the coarse bounding rectangle; managed color, sampled backdrop/blur, active effects, ambiguous/fragmented repairs and unsupported paths use conservative repair. EGL damage/route/fence failures retain full repaint debt or retire storage only with proof. Do not infer a hardware or battery improvement from a smaller recorded damage region alone. |

### Diagnostics and packaging

`org.cutefish.WindowDebug1` provides actual native scheduling counters and
compositor process-memory observations, not estimated per-app watts. The
native-driver statistics path reports renderer begins, successful frame-
submission KMS commits, direct scanout/overlay plans and matching unique
presentation completions separately from requests, skips, stale events and
configuration/TEST_ONLY ioctls. Process CPU time is process-wide, even in a
per-output report; it must not be summed across heads as per-head CPU or
interpreted as power. Assert the actual fields and counter semantics on the
final integrated revision.

Packaging now has verified-source asset inventory, a separate
`lawn.desktop` session, fixed build paths, dedicated PAM name and a
DESTDIR-only staging/verification script with a package recipe. It stages
private compatibility tools, original artwork, the original gettext domain's
compiled catalogs and license notices, rather than replacing installed
Cutefish paths. An isolated stage is not an installed/signed release.
The launcher prepends its private compatibility PATH and XDG data directory;
check that this environment actually reaches session applications, all
vendored protocol notices (including layer-shell), executable aliases, and
optional external services before shipping.

### Explicit remaining boundaries

- Stock pinned Toolkit's `EmbeddedGpu::create_for_current_context()` returns
  None; `EmbeddedWindow` exposes host state/frame submission, and its GPUI
  embedded application runner requires a host Platform whose run returns
  control. Stock Linux GPUI does not supply this compositor-owned backend.
  Do not register blank embedded Panel/Dock/Launchpad/control-center/notification/
  clipboard/screenshot presenters as completed UI.
- External Lawn Panel/Dock are independently distributed clients. Their
  native menu consumer, native status-item slot hosting, task-window control,
  backdrop semantics, and compositor-managed animation handoff remain
  separate authenticated consumer integration boundaries; the public
  layer-shell surface role is not permission for those services. Existing
  producer protocols remain available, not silently replaced.
- Capture wire owners and a real wallpaper source do not alone establish a
  complete screenshot selection/recording UI, real audio capture or the
  portal integration. Preserve existing service names; validate each actual
  presenter/service combination before claiming it works. Full hardware DRM,
  GPU/driver behavior, display-manager login and external shell interaction
  are independent acceptance lanes, not inferred from test fixtures.

The final source revision must pass the locked build and targeted/full
regression gate. Record actual invocation, exit status, skipped/ignored
cases, and physical tests separately in the release evidence; do not reuse
stage-era test counts for this checkpoint.

## External shell consumer contracts

The native compositor now provides independent supervised Dock and Panel
connections and the v1 task, focused global menu, bounded status-host and
read-only panel appearance contracts. See
[external-shell-contract.md](external-shell-contract.md) and its referenced
XMLs for exact lifetime, authorization, source owner, and presentation
boundaries. Existing producer protocols remain unchanged. External client
implementation and physical device qualification are not represented as
completed by compositor source tests.
