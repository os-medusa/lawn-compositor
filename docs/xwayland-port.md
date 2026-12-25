# Xwayland port boundary

Source: `cutefish-compositor@e6f5c43e3d4bf772a574af28801e6d5046f64766`.
This module does **not** launch a desktop X server. No Xwayland global is
advertised by default. A caller must create the shell for the actual adopted
Xwayland connection.

| Original src/xwayland files | Rust implementation and scope |
| --- | --- |
| runtime_directory.{h,cpp} | runtime_directory.rs: create, lock, remove, crash recovery, symlink exclusion and live-directory preservation. |
| surface_association.{h,cpp} | surface_association.rs: per-generation increasing serials, either commit order, abandon/remap, callbacks with original compositor SurfaceId. |
| xwayland_shell.{h,cpp} | xwayland_shell.rs: private v1 global on the existing Wayland server, per-connection visibility/revocation, initially hidden surfaces, permanent surface role, commit-time association with the actual SurfaceHierarchy. Destroying the wrapper alone does not release a committed association or the role. |
| xwayland_server.{h,cpp} | xwayland_server.rs: options, private FamilyWild Xauthority, fragmented nonblocking displayfd parsing and restart budget. launch.rs additionally prepares two real socketpairs and a displayfd, source-exact argv/environment, and atomically publishes the optional 0600 readiness file. Not yet: listen sockets, subprocess/supervision, full publication gating, idle restart or dispatch integration. |
| selection_bridge.{h,cpp} | selection_bridge.rs: native XFixes interest subscription, validated TARGETS list, generation-guarded owner proxy, unlock rediscovery, stable UTF8_STRING precedence (including both charset spellings), outgoing text aliases, nonblocking incoming property/INCR-to-FD writer with Latin-1 TEXT. selection_export.rs writes outgoing small/INCR property payloads, including delete acknowledgement and empty terminator, through x11rb. selection_import.rs sends real GetAtomName requests through the FIFO; the GetInputFocus barrier installs the current proxy, never a stale replacement. selection_requests.rs creates/destroys the X requestor, converts TARGETS and data, handles SelectionNotify/PropertyNotify/DestroyNotify, owns the 10 s timer and writable FD watch, and pages the INCR transfer into the real Seat source FD. selection_exports.rs handles the normal outgoing requests, TARGETS/TIMESTAMP responses, owner/time/MIME checks, incoming-vs-outgoing capacity, async attribute lookup and mask preservation, timers and the complete outgoing INCR handshake. native_selection.rs starts the 10-atom/XFixes bridge and handles ownership, isolation and event routing. selection_save.rs handles CLIPBOARD_MANAGER TARGETS/TIMESTAMP/SAVE_TARGETS including private-data exclusions, 64 MiB cap, timeout, per-target conversions, shared alias payloads and post-ownership acknowledgement. Tested through X11 socketpair peers, using the native XWM loop for clipboard-manager and unlock cases; no live desktop. |
| xwayland_keyboard_grab.{h,cpp} | xwayland_keyboard_grab.rs: restricted native manager, per-surface grabs on the supplied input Seat, duplicate remains inert, observer and resource cleanup. |
| xwm.cpp (reply, drain, setup event watchers) | xwm_replies.rs: private FD → libxcb ownership, typed x11rb requests and nonblocking FIFO; original 256-reply budget, X errors, nonreentrant draining, callbacks may enqueue new replies. The event phase reads up to 256 socket events; a roots refresh hook follows the replies, then flushes and reads up to 256 already-queued events without reading the fd. xwm_loop.rs hooks EPOLLIN and a pre-wait prepare callback into the original Toolkit loop, schedules the remainder via zero timer, and disables its notifier on disconnect. XWM setup, root Claim and ordinary window event routing remain separate. |
| xwm.cpp (start worker) | xwm_start.rs: dedicated worker adopts private XCB fd, probes root, Composite, RENDER ARGB32, SHAPE, SYNC 3.1, X-Resource 1.2 and XFixes ≥2, posts the result to the owning loop. Dropping a partial handshake shuts down the socket and joins; no global advertised. |
| root_cursor.cpp | root_cursor.rs: find exact ARGB32 format, choose actual cursor provider, split image rows by negotiated X11 request size, install the root cursor and release temporary resources. |
| xwm.cpp (setup root claim, publishResources) | xwm_claim.rs: intern atom table, select and redirect root children, publish support window, _NET_SUPPORTED and ICCCM manager announcements, verify both checked requests and queried owners. xwm_resources.rs: publish scale/cursor before claiming WM_S0, preserve nonmanaged Xrm entries on refresh and encode original five XSETTINGS. Root ownership alone does not expose full-XWM readiness. |
| fd_watch.h | fd_watch.rs: disabled means unregistered, HUP does not spin, callback may destroy its own watch. |
| window_icon.{h,cpp} | window_icon.rs: selects the _NET_WM_ICON image by requested size and writes the premultiplied Lawn Toolkit bitmap. |

The X11 wire types and requests use the same x11rb 0.13.2 release locked by
Smithay 0.7.1, with the source X11 extension features. The dl-libxcb feature gives x11rb the same libxcb connection used for the operations its public Rust API lacks: adopted FD, nonblocking reply polling and queued-only event polling. The Wayland shell uses the existing pinned
wayland-protocols staging API and compositor scene/role observer rather than
a second surface model. The original ChromiumOS/Sommelier license attribution
is retained in selection_bridge.rs; the repository includes LICENSE.sommelier.

Real protocol tests in `tests/xwayland_shell_protocol.rs` run with server/client
socketpairs. Clipboard tests use the existing SelectionController/DataSource,
X11 property reply fixtures and kernel pipes. The X11 socketpair fixture exercises x11rb setup, XFixes subscription, ChangeProperty, SelectionNotify and X authority ownership requests against a protocol peer, not a full server. No live X server, named socket
or GPU is required or implied. A libxcb/X11 wire test walks TARGETS → UTF8_STRING → paged INCR into the compositor selection FD, without a host X server. No claims about complete XWM, XDND or graphics parity.

Xwm coordinate transforms, ICCCM gravity/size increments, scale-aware region rounding
and root property publication use the real WindowManager work area, mapped order,
stacking order and active window (xwm_geometry.rs, xwm_roots.rs). An end-to-end
test pairs a private X11 WL_SURFACE_SERIAL event with a committed xwayland-shell-v1
surface over independent real libxcb/libwayland socketpairs. Copied client events
cannot consume the compositor's serial. These slices are not the complete XWM map lifecycle.

dnd_bridge.{h,cpp} → dnd_bridge/{mod,incoming,outgoing}.rs. Actual Xdnd v3..v5 bridging,
private XdndSelection, proxy validation/mapping, typed X messages, Wayland DragOffer
feedback and imported selection bytes. Uses existing DragController, Seat, timers and
mapped compositor surfaces, not a second synthetic drag model. Wire tests cover both
directions, link→copy fallback, an invalid XdndProxy, delayed Status and drop time.

server_scale.rs ports XwaylandServer client/cursor scale: set the authorized
client's future surface scale, update owned wl_surface pending state, then restore
the cursor-specific physical scale on actual wl_pointer cursor surfaces.
xwm_clients.rs ports X-Resource 1.2 client PID enumeration and the two-consecutive-
idle-replies rule with the real toolkit timers. The stop callback is deferred
outside the XWM reply stack.
