#!/usr/bin/env bash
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
# Capture the committed source before testing/building and require the same
# clean tracked tree when creating its archive provenance record.
source_sha=$(git rev-parse HEAD)
test -z "$(git status --porcelain --untracked-files=no)"
{
    printf '%s\n' "$source_sha"
    rustc --version --verbose
    cargo --version
    sha256sum Cargo.lock
    revision=$(python3 ci/toolkit-lock.py)
    printf 'Toolkit main lock: %s\n' "$revision"
    git -C "$LAWN_TOOLKIT_CHECKOUT" rev-parse "$revision^{tree}"
    dpkg-query -W
} > "$LAWN_EVIDENCE_DIR/build-inputs.txt"
report package-metadata-fixtures python3 packaging/package_metadata.py --self-test
report package-archive-fixtures python3 ci/verify-vm-archive.py --self-test
report vm-trace-parser python3 ci/vm-client-trace.py --self-test
report vm-output-stats-parser python3 ci/vm-output-stats.py --self-test
report format cargo fmt --all --check
report check cargo_run check --locked --workspace --all-targets
report tests cargo_run test --locked --workspace --all-targets --no-fail-fast
# Build the actual packaged binaries with isolated resource/auth/catalog paths.
report release bash -c 'source packaging/build-env.sh; bash ci/with-toolkit-source.sh build --locked --workspace --release --bins'
build_bins="${CARGO_TARGET_DIR:-target}/release"
stage_dir=$(mktemp -d)
trap 'rm -rf -- "$stage_dir"' EXIT
report package-stage bash packaging/stage-package.sh "$stage_dir" "$build_bins" debian
report package-verify bash packaging/verify-stage.sh "$stage_dir"
report staged-entry bash ci/staged-entry-negative.sh "$stage_dir"
# The launcher is now a different Cargo package: the integration test needs
# the exact staged executable, not CARGO_BIN_EXE from the compositor package.
# Compile/discover the real harness through Cargo's structured output.
cargo_run test --locked -p compositor --test session_restart --no-run --message-format=json \
    > "$LAWN_EVIDENCE_DIR/session-restart-build.jsonl" \
    2> "$LAWN_EVIDENCE_DIR/session-restart-build.log"
session_restart_elf=$(python3 - "$LAWN_EVIDENCE_DIR/session-restart-build.jsonl" <<'PYTEST'
import json
from pathlib import Path
import sys
artifacts = (json.loads(line) for line in Path(sys.argv[1]).read_text().splitlines())
matches = [
    item["executable"] for item in artifacts
    if item.get("reason") == "compiler-artifact"
    and item["target"]["name"] == "session_restart"
    and item["target"]["kind"] == ["test"]
    and item["profile"]["test"]
    and item.get("executable")
]
if len(matches) != 1:
    raise SystemExit("expected exactly one Cargo session_restart test executable")
print(Path(matches[0]).resolve(strict=True))
PYTEST
)
session_launcher=$(realpath -e "$stage_dir/usr/bin/lawn-session")
sha256sum "$session_restart_elf" "$session_launcher" > "$LAWN_EVIDENCE_DIR/session-restart-inputs.sha256"
# Reuse the staged-entry probe's already established synthetic ordinary UID
# only in the disposable CI container. Never run this lifecycle test as root.
session_runner=()
if [[ $(id -u) == 0 ]]; then
    test "${LAWN_DISPOSABLE_X11_NAMESPACE:-0}" = 1 || {
        echo "Session lifecycle test requires an ordinary user or disposable CI container" >&2
        exit 1
    }
    session_runner=(setpriv --reuid=65534 --regid=65534 --clear-groups)
fi
session_restart_test=real_launcher_replace_crash_and_logout_keep_one_session_owner
report session-restart timeout --kill-after=2s 120s "${session_runner[@]}" \
    env -i PATH=/usr/bin:/bin LANG=C.UTF-8 LAWN_TEST_SESSION_BIN="$session_launcher" \
    "$session_restart_elf" --ignored --exact "$session_restart_test" --test-threads=1
grep -F "test $session_restart_test ... ok" "$LAWN_EVIDENCE_DIR/session-restart.log"
package_artifact=$(realpath -m "$LAWN_EVIDENCE_DIR/../package-artifact")
mkdir -p "$package_artifact"
test -z "$(find "$package_artifact" -mindepth 1 -maxdepth 1 -print -quit)"
epoch=$(git show -s --format=%ct "$source_sha")
tar --sort=name --mtime="@$epoch" --owner=0 --group=0 --numeric-owner --format=posix \
    --pax-option=delete=atime,delete=ctime -C "$stage_dir" -cf - etc usr \
    | gzip -n > "$package_artifact/lawn-stage.tar.gz"
report package-provenance python3 ci/verify-vm-archive.py --write-provenance "$package_artifact" "$source_sha" "$build_bins"
report package-provenance-verify python3 ci/verify-vm-archive.py --verify-provenance "$package_artifact" "$source_sha"
cp "$package_artifact/SHA256SUMS" "$LAWN_EVIDENCE_DIR/package-sha256.txt"
cp "$package_artifact/source.json" "$LAWN_EVIDENCE_DIR/package-source.json"
sha256sum "$build_bins/compositor" "$build_bins/lawn-session" "$build_bins/cutefish-auth-helper" \
    "$build_bins/cutefish-displayctl" "$build_bins/cutefish-screenshot" > "$LAWN_EVIDENCE_DIR/binary-sha256.txt"
# Run precisely the filesystem-socket tests, not all ignored tests. The inherited
# socket helper is invoked by its parent; the DRM capture test has a hardware gate.
report named-sockets cargo_run test --locked --test wayland_server -- --ignored
grep -F 'test original_socket_auto_explicit_conflict_and_weak_display_reference ... ok' "$LAWN_EVIDENCE_DIR/named-sockets.log"
grep -F 'test original_listener_accepts_actual_named_socket_on_loop_and_direct_dispatch ... ok' "$LAWN_EVIDENCE_DIR/named-sockets.log"
# Actual canonical registrar owner/lifecycle on a private daemon socket.
# This requires named Unix sockets and is an exact mandatory CI gate.
appmenu_test=wayland::protocols::global_menu::tests::registrar_lifecycle::real_canonical_appmenu_registrar_survives_panel_reconnect
report private-appmenu timeout 90 bash ci/with-toolkit-source.sh test --locked --lib "$appmenu_test" -- --ignored --exact
grep -F "test $appmenu_test ... ok" "$LAWN_EVIDENCE_DIR/private-appmenu.log"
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
report entry dbus-run-session -- python3 ci/smoke-entry.py "$build_bins/compositor"
git diff --exit-code -- Cargo.lock
