#!/usr/bin/env bash
# This executes only inside the disposable virtual machine's ordinary user
# session, not the host. Real libseat/GBM/DRM with a virtual GPU.
set -euo pipefail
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
    test ! -f "$compositor_log" || cat "$compositor_log"
    test ! -f "$client_log" || tail -100 "$client_log"
}
trap cleanup EXIT
echo "Guest virtual DRM devices:"
ls -l /dev/dri/
for driver in /sys/class/drm/card[0-9]*/device/driver; do readlink "$driver" || true; done
compgen -G '/sys/class/drm/card[0-9]*/device/driver' >/dev/null
grep -q '^virtio_gpu ' /proc/modules || test -d /sys/module/virtio_gpu

# Invoke actual installed DM entry, never the development no-DRM binary.
# This probes the same entry that the Lawn Wayland session desktop file names.
/usr/bin/lawn-session > "$compositor_log" 2>&1 &
launcher=$!
for _ in $(seq 1 300); do
    kill -0 "$launcher"
    if [[ -S "$XDG_RUNTIME_DIR/lawn-0" ]]; then break; fi
    sleep 0.1
done
test -S "$XDG_RUNTIME_DIR/lawn-0"
export WAYLAND_DISPLAY=lawn-0
wayland-info > "$XDG_RUNTIME_DIR/wayland-info.log"
cat "$XDG_RUNTIME_DIR/wayland-info.log"
for global in wl_compositor xdg_wm_base wl_output wl_seat; do
    grep -F "$global" "$XDG_RUNTIME_DIR/wayland-info.log"
done
# A real mapped shared-memory Wayland client must receive a configure and a
# compositor frame callback. Merely owning the socket is not graphical proof.
WAYLAND_DEBUG=client weston-simple-shm > "$client_log" 2>&1 &
client=$!
frame_callback_done() {
    # Ignore wl_display.sync callbacks; only an ID explicitly requested by
    # wl_surface.frame is proof that the compositor paced this actual app.
    local id
    while read -r id; do
        if grep -Eq "wl_callback@${id}\.done\(" "$client_log"; then
            return 0
        fi
    done < <(sed -nE 's/.*wl_surface@[0-9]+\.frame\(new id wl_callback@([0-9]+)\).*/\1/p' "$client_log")
    return 1
}
client_configured() {
    grep -Eq 'xdg_surface@[0-9]+\.configure\(' "$client_log" &&
        grep -Eq 'wl_surface@[0-9]+\.attach\(wl_buffer@[0-9]+' "$client_log"
}
for _ in $(seq 1 200); do
    kill -0 "$client"
    kill -0 "$launcher"
    if frame_callback_done && client_configured; then break; fi
    sleep 0.1
done
frame_callback_done
client_configured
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
test ! -e "$XDG_RUNTIME_DIR/lawn-0" && test ! -e "$XDG_RUNTIME_DIR/lawn-0.lock"
echo "PASS: real virtual DRM native launcher, registry, actual SHM client configure/frame callback and graceful teardown"
