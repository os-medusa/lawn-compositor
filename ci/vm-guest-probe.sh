#!/usr/bin/env bash
# This executes only inside the disposable virtual machine's ordinary user
# session, not the host. Real libseat/GBM/DRM with a virtual GPU.
set -Eeuo pipefail
phase=prerequisites
trap 'echo "LAWN_VM_PROBE_FAIL phase=$phase line=$LINENO code=$?" >&2' ERR
: "${XDG_RUNTIME_DIR:?test unit supplies private runtime}"
: "${LOGS_DIRECTORY:?test unit supplies a persistent guest log directory}"
[[ $(id -u) != 0 ]]
[[ $LIBSEAT_BACKEND == seatd ]]
command -v wayland-info >/dev/null
command -v weston-simple-shm >/dev/null
unset DISPLAY XAUTHORITY WAYLAND_SOCKET WAYLAND_DISPLAY
compositor_log="$LOGS_DIRECTORY/lawn-session.log"
client_log="$LOGS_DIRECTORY/lawn-client.log"
launcher=
client=
output_stats() {
    echo "LAWN_VM_OUTPUT_STATS phase=$phase" >&2
    timeout --kill-after=1s 8s busctl --user --full call org.cutefish.WindowDebug1 /org/cutefish/WindowDebug1 org.cutefish.WindowDebug1 OutputStats
}
cleanup() {
    if [[ -n "$launcher" ]] && kill -0 "$launcher" 2>/dev/null; then output_stats || true; fi
    for child in "$client" "$launcher"; do
        if [[ -n "$child" ]] && kill -0 "$child" 2>/dev/null; then
            kill -TERM "$child" 2>/dev/null || true
        fi
    done
    for child in "$client" "$launcher"; do
        if [[ -n "$child" ]]; then
            for _ in $(seq 1 50); do
                kill -0 "$child" 2>/dev/null || break
                sleep 0.1
            done
            kill -KILL "$child" 2>/dev/null || true
            wait "$child" 2>/dev/null || true
        fi
    done
    echo "LAWN_VM_PROBE_EXIT phase=$phase"
    test ! -f "$compositor_log" || tail -150 "$compositor_log"
    if [[ -f "$client_log" ]]; then
        echo "CLIENT TRACE FIRST 100 LINES"
        head -100 "$client_log"
        echo "CLIENT TRACE LAST 100 LINES"
        tail -100 "$client_log"
    fi
    test ! -f "$LOGS_DIRECTORY/wayland-info.log" || tail -80 "$LOGS_DIRECTORY/wayland-info.log"
}
trap cleanup EXIT
echo "Guest virtual DRM devices:"
ls -l /dev/dri/
for driver in /sys/class/drm/card[0-9]*/device/driver; do readlink "$driver" || true; done
compgen -G '/sys/class/drm/card[0-9]*/device/driver' >/dev/null
grep -q '^virtio_gpu ' /proc/modules || test -d /sys/module/virtio_gpu

# Invoke actual installed DM entry, never the development no-DRM binary.
# This probes the same entry that the Lawn Wayland session desktop file names.
phase=launcher
echo "LAWN_VM_PHASE $phase"
/usr/bin/lawn-session > "$compositor_log" 2>&1 &
launcher=$!
for _ in $(seq 1 300); do
    kill -0 "$launcher"
    if [[ -S "$XDG_RUNTIME_DIR/lawn-0" ]]; then break; fi
    sleep 0.1
done
test -S "$XDG_RUNTIME_DIR/lawn-0"
phase=registry
echo "LAWN_VM_PHASE $phase"
export WAYLAND_DISPLAY=lawn-0
timeout 15s wayland-info > "$LOGS_DIRECTORY/wayland-info.log"
grep -E "interface:|name: Virtual-|mode:|width:.*px" "$LOGS_DIRECTORY/wayland-info.log"
for global in wl_compositor xdg_wm_base wl_output wl_seat; do
    grep -F "$global" "$LOGS_DIRECTORY/wayland-info.log"
done
# A real mapped shared-memory Wayland client must receive a configure and a
# compositor frame callback. Merely owning the socket is not graphical proof.
if [[ -f /etc/lawn-vm-shell-revision ]]; then
    phase=supervised-shell
    echo "LAWN_VM_PHASE $phase"
    timeout --kill-after=3s 120s /usr/local/bin/lawn-vm-shell-probe --wait "$launcher" 100 "$LOGS_DIRECTORY/shell-state.json"
fi
phase=client-frame
echo "LAWN_VM_PHASE $phase"
stats_before="$LOGS_DIRECTORY/output-stats-before.log"
stats_after="$LOGS_DIRECTORY/output-stats-after.log"
# Take a baseline before this client can connect; absolute nonzero counts
# could describe only the initial modeset/startup frames.
output_stats | tee "$stats_before"
WAYLAND_DEBUG=client weston-simple-shm > "$client_log" 2>&1 &
client=$!
# A single bounded, incremental reader: do not repeatedly scan a growing trace
# or spawn a Python process for every poll on software-emulated hardware.
timeout --kill-after=2s 45s /usr/local/bin/lawn-vm-client-trace --wait 35 "$client_log"
kill -0 "$client"
kill -0 "$launcher"
# Callback delivery and KMS events run on different schedules. Allow bounded
# settling, requiring both counters to move on the same virtual output.
for attempt in 1 2 3; do
    output_stats | tee "$stats_after"
    if /usr/local/bin/lawn-vm-output-stats "$stats_before" "$stats_after"; then
        break
    else
        result=$?
        if [[ $result != 1 || $attempt == 3 ]]; then exit "$result"; fi
    fi
    sleep 0.5
done
if [[ -f /etc/lawn-vm-shell-revision ]]; then
    /usr/local/bin/lawn-vm-shell-probe --same "$launcher" "$LOGS_DIRECTORY/shell-state.json"
fi
phase=teardown
echo "LAWN_VM_PHASE $phase"
kill -TERM "$client"
wait "$client" || true
client=
kill -TERM "$launcher"
for _ in $(seq 1 150); do
    if ! kill -0 "$launcher" 2>/dev/null; then break; fi
    sleep 0.1
done
if kill -0 "$launcher" 2>/dev/null; then
    echo "Lawn did not shut down normally" >&2
    exit 1
fi
wait "$launcher"
if [[ -f /etc/lawn-vm-shell-revision ]]; then
    /usr/local/bin/lawn-vm-shell-probe --retired "$LOGS_DIRECTORY/shell-state.json"
fi
launcher=
test ! -e "$XDG_RUNTIME_DIR/lawn-0"
test ! -e "$XDG_RUNTIME_DIR/lawn-0.lock"
phase=complete
echo "PASS: real virtual DRM native launcher, registry, actual SHM client configure/frame callback, virtual KMS submission/completion and graceful teardown"
