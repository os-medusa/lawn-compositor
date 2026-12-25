# Compositor validation and installation gate

Use the pinned Cutefish C++ source **e6f5c43e3d4bf772a574af28801e6d5046f64766** as the behavioral reference. Subsequent renderer/power changes must be separately reconciled against the corresponding source revisions. Do not treat a fixture, one of the port-status source rows, a synthetic peer, or a successful compilation as a complete interactive desktop.

## Locked CI

The private repository workflow uses Linux, pinned Rust 1.101.0 and exact Toolkit commit 6e6d8d84eb244cd2f2b67abc627f556a378a10b1. The maintainer must configure the read-only repository secret **LAWN_TOOLKIT_READ_TOKEN**, limited to contents:read on os-medusa/lawn-toolkit. A missing token is a failed build, not skipped validation. The checkout action does not persist credentials. No private source is uploaded as an artifact. Review the build-inputs artifact for OS native package versions and the dependency tree; this provides reproducibility evidence, not yet bit-for-bit reproducible packages. The Debian container tag and native package versions must become pinned snapshot/digest inputs before claiming that property.

To reproduce from a normal isolated Linux build checkout:

```sh
export LAWN_TOOLKIT_CHECKOUT=/path/to/private/lawn-toolkit-checkout
export LAWN_EVIDENCE_DIR=/path/to/empty/evidence
# Only inside a fresh isolated VM/container with private /tmp and network:
export LAWN_DISPOSABLE_X11_NAMESPACE=1
bash ci/validate-linux.sh
```

Install the same native dev and runtime packages listed in .github/workflows/validate.yml. Build only in an isolated disposable environment. The CI command preserves Cargo.lock and uses a committed-archive directory source replacement for the exact Git dependency; registry checksums remain Cargo.lock-owned. It builds against real libwayland >= 1.23, input >= 1.23, libseat, DRM/GBM and Mesa. Tests explicitly select software Mesa and two test threads for this CI lane; this prevents unrelated concurrent llvmpipe fixtures from overwhelming bounded capture deadlines without dropping tests.

The default suite includes real Mesa pixels and isolated Wayland/X11/D-Bus peers. The named-socket CI command runs the two separately ignored filesystem UNIX listener cases. The ignored inherited-socket helper is executed by a parent test, and physical DRM capture is independently gated. The executable smoke script verifies real named-socket startup and ready-fd, registry roundtrip, normal SIGTERM socket teardown, and fail-closed invalid native startup without a ready byte; it does **not** verify successful KMS startup or an embedded graphical shell. For a restricted cloud that prohibits AF_UNIX socket creation, `python3 ci/smoke-entry.py target/debug/lawn-compositor --native-negative-only` validates only the negative path and must be recorded separately; the CI positive gate is never skipped. The live-XWayland CI lane explicitly runs the ignored test `real_xwayland_on_private_listeners_maps_and_retires_window` in the clean container, with no ambient DISPLAY or Xauthority and exact test result asserted. It launches a dedicated real server with private listeners/authentication and tests actual managed X11 window map and retirement. It fails if the test is absent, cannot bind or launch, or reports a failure. The script refuses pre-existing X11 display sockets/locks and a missing disposable-namespace marker; do not set this marker on a real user session.

## Independent lanes and evidence

| Gate | Evidence for pass |
| --- | --- |
| Build | Locked all-target check, fmt, suite and release binaries with actual logs and binary hashes. |
| Wayland IPC/session | Named socket, real parent/child roundtrip, multiple clients, focus, configure/ack and shutdown; isolated service identity and protected-content denial/owner-loss tests. |
| XWayland | Isolated launched X server, authenticated X client, WM/seat integration, clipboard and DnD, restart/retirement and child reap. |
| Rendering/native ownership | Mesa native pixels plus simulated atomic KMS events and explicit output frame plans; Buffer release, topology, stale events, lock/hotplug route failures; record which backend is simulated. |
| Complete user-visible session | Separate selectable Lawn session in clean VM, actual GUI shell, app launch/menu, dock/overview, lock/unlock, multi-output, clipboard, capture, text/IME, Settings IPC, and X apps. Existing Cutefish remains available for rollback. |
| Real hardware follow-up | eDP/HDMI, 60/120 Hz, hotplug, suspend/resume, HDR/direct scanout and GPU boost on physical hardware. Do not block source implementation for this lane or claim it passed from fixtures. Compare power only under matched conditions. |
| Packaging | Inspect staged package against install-manifest.tsv; resolve every missing/external/decision entry; exact application IDs, license notices/covered source obligations and translated resources; signed feed and clean VM install/upgrade/revert. |

The install manifest is a release-readiness ledger, **not** a package installer or permission to overwrite Cutefish system files. Keep original data/ and po/ provenance in the inventory or name their shared/external owner. Preserve all original license files and per-module notices; the BSD-3-Clause package metadata alone does not remove Apple APSL-covered portions or Chromium/Sommelier attribution. No CI artifact from this build is labelled a stable graphical desktop package.
