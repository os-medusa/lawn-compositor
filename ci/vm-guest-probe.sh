#!/usr/bin/env bash
# This executes only inside the disposable virtual machine's ordinary user
# session, not the host. Real libseat/GBM/DRM with a virtual GPU.
set -Eeuo pipefail
phase=prerequisites
trap 'echo "LAWN_VM_PROBE_FAIL phase=$phase line=$LINENO code=$?" >&2' ERR
: "${XDG_RUNTIME_DIR:?test unit supplies private runtime}"
[[ $(id -u) != 0 ]]
[[ $LIBSEAT_BACKEND == seatd ]]
command -v wayland-info >/dev/null
command -v weston-simple-shm >/dev/null
unset DISPLAY XAUTHORITY WAYLAND_SOCKET WAYLAND_DISPLAY
compositor_log="$XDG_RUNTIME_DIR/lawn-session.log"
client_log="$XDG_RUNTIME_DIR/lawn-client.log"
launcher=
client=
cleanup() {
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
    test ! -f "$client_log" || tail -100 "$client_log"
    test ! -f "$XDG_RUNTIME_DIR/wayland-info.log" || tail -80 "$XDG_RUNTIME_DIR/wayland-info.log"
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
timeout 15s wayland-info > "$XDG_RUNTIME_DIR/wayland-info.log"
cat "$XDG_RUNTIME_DIR/wayland-info.log"
for global in wl_compositor xdg_wm_base wl_output wl_seat; do
    grep -F "$global" "$XDG_RUNTIME_DIR/wayland-info.log"
done
# A real mapped shared-memory Wayland client must receive a configure and a
# compositor frame callback. Merely owning the socket is not graphical proof.
phase=client-frame
echo "LAWN_VM_PHASE $phase"
WAYLAND_DEBUG=client weston-simple-shm > "$client_log" 2>&1 &
client=$!
client_frame_proven() {
    /usr/local/bin/lawn-vm-client-trace "$client_log"
}
for _ in $(seq 1 200); do
    kill -0 "$client"
    kill -0 "$launcher"
    if client_frame_proven; then break; fi
    sleep 0.1
done
client_frame_proven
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
launcher=
test ! -e "$XDG_RUNTIME_DIR/lawn-0"
test ! -e "$XDG_RUNTIME_DIR/lawn-0.lock"
phase=complete
echo "PASS: real virtual DRM native launcher, registry, actual SHM client configure/frame callback and graceful teardown"
