# Separate desktop release-candidate acceptance

The compositor repository's ordinary CI owns the compositor, its locked
build and source-based behavior tests, isolated Wayland/XWayland clients,
software Mesa/mock KMS and the staged compositor's virtual-DRM startup with
an ordinary user and the real Weston SHM client. It does not fetch, pin,
build or install the separately maintained Panel and Dock applications in
its VM. A compositor VM PASS is not desktop release qualification.

The supervised connections, layer-shell roles, focused global menu, task
and bounded status-host protocol contracts remain compositor behavior. Their
source tests use independent isolated protocol clients and preserve the
original input/authorization/lifetime semantics. See
[external-shell-contract.md](external-shell-contract.md). Missing optional
external applications must not fail compositor startup, or be replaced by
a duplicate embedded UI to pass tests.

## Independent desktop RC

At the assembled desktop release-candidate boundary, choose the actual
current Panel, Dock and other required component revisions, together with
the compositor candidate. This is a separate distribution/desktop acceptance
exercise, not a mandatory compositor CI workflow or a permanent component
pin maintained by the compositor. Record exact revisions, locked dependency
identities, build provenance, package hashes and dependency/ownership
metadata for the selected desktop set. A component's own current test/build
workflow and its actual GPUI subprocess fixtures remain independently useful;
run them against the intended compositor with compatible pinned dependencies
in disposable software environments. Do not borrow evidence from an older
component version after a dependency or source change.

Use real packages/executables in a separate desktop software environment
(no host installation or physical equipment needed). Verify simultaneously
mapped authoritative buffered Panel and Dock layer windows, source geometry
and reserved work area, interactive menu/status/task/input round trips,
revocation/re-admission and orderly process/session teardown. The compositor's
read-only diagnostics and protocol contracts can corroborate that evidence,
not grant new privilege or substitute fake application identities. Retain
separate desktop acceptance logs/hashes and confirm package ownership,
installation, upgrade and rollback behavior at that boundary. A component
compatibility failure belongs to the assembled candidate report, without
blocking independent compositor development or silently weakening a test.

Complete the software implementation and integration without waiting for
physical devices. The final physical DRM/HDR/VRR/monitor/suspend/battery
qualification is separate; do not claim a stable release before the required
supported physical tests pass. See [hardware-qualification.md](hardware-qualification.md).
