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
| xwayland_server.{h,cpp} | xwayland_server.rs: options, private FamilyWild Xauthority, fragmented nonblocking displayfd parsing and restart budget. Not yet: listen sockets, subprocess/supervision, publication/readiness file, idle restart, dispatch integration. |
| selection_bridge.{h,cpp} | selection_bridge.rs: native XFixes interest subscription, validated TARGETS list, generation-guarded owner proxy, unlock rediscovery, stable UTF8_STRING precedence (including both charset spellings), outgoing text aliases, nonblocking incoming property/INCR-to-FD writer with Latin-1 TEXT. selection_export.rs writes outgoing small/INCR property payloads, including delete acknowledgement and empty terminator, through x11rb. Not yet: XWM asynchronous reply pump, requestor lifecycle, SAVE_TARGETS, timers, dispatcher, or end-to-end desktop clipboard. |
| fd_watch.h | fd_watch.rs: disabled means unregistered, HUP does not spin, callback may destroy its own watch. |
| window_icon.{h,cpp} | window_icon.rs: selects the _NET_WM_ICON image by requested size and writes the premultiplied Lawn Toolkit bitmap. |

The X11 wire types and requests use the same x11rb 0.13.2 release locked by
Smithay 0.7.1, with XFixes enabled. The Wayland shell uses the existing pinned
wayland-protocols staging API and compositor scene/role observer rather than
a second surface model. The original ChromiumOS/Sommelier license attribution
is retained in selection_bridge.rs; the repository includes LICENSE.sommelier.

Real protocol tests in `tests/xwayland_shell_protocol.rs` run with server/client
socketpairs. Clipboard tests use the existing SelectionController/DataSource,
X11 property reply fixtures and kernel pipes. The X11 socketpair fixture exercises x11rb setup, XFixes subscription, ChangeProperty, SelectionNotify and X authority ownership requests against a protocol peer, not a full server. No live X server, named socket
or GPU is required or implied. No claims about XWM, XDND or graphics parity.
