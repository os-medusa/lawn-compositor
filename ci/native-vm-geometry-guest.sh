#!/usr/bin/env bash
# Separate ordinary-client comparison; never runs Shell or a replacement probe.
set -euo pipefail
[[ $(id -un) == lawn-smoke && $(id -u) != 0 ]]
[[ $# == 1 && ($1 == 800x600 || $1 == 1280x800) ]]
: "${LOGS_DIRECTORY:?disposable VM supplies private logs}"
expected=$1
python3 -I /usr/local/bin/lawn-vm-geometry-record environment
# Execute the original script as its own process, not as a sourced condition:
# its own strict shell options, traps, checks, and actual exit are preserved.
if /usr/local/bin/lawn-vm-original-probe; then
    status=0
else
    status=$?
fi
# Original probe has already stopped its ordinary client/launcher, keeping
# the actual wayland-info and full launcher log for independent mode and
# generation checks. Missing evidence or wrong mode cannot convert an
# ordinary PASS to comparison PASS.
if python3 -I /usr/local/bin/lawn-vm-geometry-record guest "$expected" "$status" "$LOGS_DIRECTORY/wayland-info.log" "$LOGS_DIRECTORY/lawn-session.log"; then
    recorded=0
else
    recorded=$?
fi
if (( status != 0 )); then exit "$status"; fi
exit "$recorded"
