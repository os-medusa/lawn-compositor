#!/usr/bin/env bash
# No PAM login, no physical device/real display. Exercise the real package
# entry point in a disposable CI container as an ordinary unprivileged UID.
set -euo pipefail
[[ $# = 1 && "$1" = /* && "$1" != / ]]
stage=$(realpath -e "$1")
test "$(id -u)" = 0 || { echo "This staged probe requires the disposable container's root to drop to a synthetic UID" >&2; exit 1; }
chmod 755 "$stage" # mktemp's private parent is not part of the artifact.
runtime=$(mktemp -d)
trap 'rm -rf -- "$runtime"' EXIT
chown 65534:65534 "$runtime"
chmod 700 "$runtime"
log=$(mktemp)
trap 'rm -rf -- "$runtime"; rm -f -- "$log"' EXIT
set +e
timeout --kill-after=2s 15s setpriv --reuid=65534 --regid=65534 --clear-groups \
    env -i PATH=/usr/bin:/bin HOME="$runtime" XDG_RUNTIME_DIR="$runtime" \
    DBUS_SESSION_BUS_ADDRESS="unix:path=$runtime/absent-bus" \
    LIBSEAT_BACKEND=lawn-test-unavailable DISPLAY=:999 WAYLAND_DISPLAY=ambient-test \
    "$stage/usr/bin/lawn-session" >"$log" 2>&1
code=$?
set -e
cat "$log"
test "$code" -ne 0 && test "$code" -ne 124 && test "$code" -ne 137
grep -F 'could not create the native seat session' "$log"
test ! -e "$runtime/lawn-0" && test ! -e "$runtime/lawn-0.lock" && test ! -e "$runtime/lawn-xwayland.json"
echo "PASS: staged launcher reached actual native startup and failed closed; no signal of ready, no socket"
