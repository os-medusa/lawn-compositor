#!/usr/bin/env bash
# Copyright 2026 Reion Wong <reionwong@gmail.com>
# SPDX-License-Identifier: BSD-3-Clause
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
if [[ -z "${LAWN_TOOLKIT_VENDOR:-}" ]]; then
    exec bash ci/with-toolkit-source.sh --validation-run
fi
: "${LAWN_EVIDENCE_DIR:?Use a fresh evidence directory outside the checkout}"
mkdir -p "$LAWN_EVIDENCE_DIR"
# Limit concurrent software-Mesa/worker fixtures rather than weakening their
# bounded capture/presentation deadlines. All tests still run.
export LIBGL_ALWAYS_SOFTWARE=1 EGL_PLATFORM=surfaceless RUST_TEST_THREADS=2
# No trusted host desktop or account: actual isolated test peer services only.
unset WAYLAND_DISPLAY DISPLAY XAUTHORITY DBUS_SESSION_BUS_ADDRESS CUTEFISH_TEST_DRM_DEVICE
cargo_run() { bash ci/with-toolkit-source.sh "$@"; }
report() { local name=$1; shift; "$@" 2>&1 | tee "$LAWN_EVIDENCE_DIR/$name.log"; }
{
    git rev-parse HEAD
    rustc --version --verbose
    cargo --version
    sha256sum Cargo.lock
    git -C "$LAWN_TOOLKIT_CHECKOUT" rev-parse "${LAWN_TOOLKIT_REV:-6e6d8d84eb244cd2f2b67abc627f556a378a10b1}^{tree}"
    dpkg-query -W
} > "$LAWN_EVIDENCE_DIR/build-inputs.txt"
report format cargo fmt --check
report check cargo_run check --locked --all-targets
report tests cargo_run test --locked --all-targets --no-fail-fast
# Run precisely the filesystem-socket tests, not all ignored tests. The inherited
# socket helper is invoked by its parent; the DRM capture test has a hardware gate.
report named-sockets cargo_run test --locked --test wayland_server -- --ignored
grep -F 'test original_socket_auto_explicit_conflict_and_weak_display_reference ... ok' "$LAWN_EVIDENCE_DIR/named-sockets.log"
grep -F 'test original_listener_accepts_actual_named_socket_on_loop_and_direct_dispatch ... ok' "$LAWN_EVIDENCE_DIR/named-sockets.log"
# This requires a fresh private X11 namespace (the CI job's container), not an
# ordinary host with an existing desktop. Never skip this mandatory gate.
test "${LAWN_DISPOSABLE_X11_NAMESPACE:-0}" = "1" || {
    echo "Run required XWayland validation only in a disposable VM/container with private /tmp and network" >&2
    exit 1
}
if compgen -G '/tmp/.X[0-9]*-lock' > /dev/null || compgen -G '/tmp/.X11-unix/X*' > /dev/null; then
    echo "Existing X11 display found; refusing the live test" >&2
    exit 1
fi
export LAWN_TEST_XWAYLAND=$(command -v Xwayland)
live_test=xwayland::server_session::tests::real_xwayland_on_private_listeners_maps_and_retires_window
report live-xwayland timeout 120 bash ci/with-toolkit-source.sh test --locked --lib "$live_test" -- --ignored --exact
grep -F "test $live_test ... ok" "$LAWN_EVIDENCE_DIR/live-xwayland.log"
report release cargo_run build --locked --release --bins
report entry dbus-run-session -- python3 ci/smoke-entry.py "${CARGO_TARGET_DIR:-target}/release/lawn-compositor"
sha256sum "${CARGO_TARGET_DIR:-target}/release/lawn-compositor" \
    "${CARGO_TARGET_DIR:-target}/release/cutefish-displayctl" \
    "${CARGO_TARGET_DIR:-target}/release/cutefish-screenshot" > "$LAWN_EVIDENCE_DIR/binary-sha256.txt"
git diff --exit-code -- Cargo.lock
