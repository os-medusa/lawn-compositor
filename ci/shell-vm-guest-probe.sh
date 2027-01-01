#!/usr/bin/env bash
# Test-only; execute in a disposable QEMU user's session, never the host.
set -Eeuo pipefail
umask 077
phase=prerequisites
trap 'echo "LAWN_SHELL_VM_FAIL phase=$phase line=$LINENO code=$?" >&2' ERR
[[ $(id -un) == lawn-smoke && $(id -u) != 0 ]]
[[ $LIBSEAT_BACKEND == seatd ]]
[[ -d /sys/module/virtio_gpu ]]
: "${LOGS_DIRECTORY:?guest unit supplies private logs}"
payload=/mnt/lawnsmoke
test -x "$payload/lawn-shell"
test -f "$payload/check_trace.py"
test -f "$payload/vm-witness-trace.py"
test -f "$payload/vm-client-trace.py"
(cd "$payload" && sha256sum -c SHA256SUMS)
read -r elf_hash _ < <(sha256sum "$payload/lawn-shell")
echo "LAWN_SHELL_VM_ELF $elf_hash"
# A fresh named socket inside the fixture prefix expected by the already
# validated binary. The actual ordinary launcher and witness share it.
runtime=$(mktemp -d /tmp/lawn-shell-smoke.XXXXXXXX)
chmod 700 "$runtime"
export XDG_RUNTIME_DIR="$runtime"
for name in home config-home data cache state session-home session-config session-data session-cache session-state; do
    mkdir -m 700 "$runtime/$name"
done
export HOME="$runtime/session-home" XDG_CONFIG_HOME="$runtime/session-config" XDG_DATA_HOME="$runtime/session-data" XDG_CACHE_HOME="$runtime/session-cache" XDG_STATE_HOME="$runtime/session-state"
unset DISPLAY XAUTHORITY WAYLAND_SOCKET WAYLAND_DISPLAY XDG_ACTIVATION_TOKEN DBUS_STARTER_ADDRESS DBUS_STARTER_BUS_TYPE
launcher= witness=
launcher_log="$LOGS_DIRECTORY/lawn-session.log"
witness_log="$LOGS_DIRECTORY/lawn-client.log"
cleanup() {
    for p in "$witness" "$launcher"; do
        [[ -z "$p" ]] || kill -TERM "$p" 2>/dev/null || true
    done
    for p in "$witness" "$launcher"; do
        [[ -z "$p" ]] && continue
        for _ in $(seq 1 50); do kill -0 "$p" 2>/dev/null || break; sleep 0.1; done
        kill -KILL "$p" 2>/dev/null || true
        wait "$p" 2>/dev/null || true
    done
    for log in "$launcher_log" "$witness_log" "$LOGS_DIRECTORY"/shell-*.trace "$LOGS_DIRECTORY"/registry.log "$LOGS_DIRECTORY"/vulkan.log; do
        [[ -f "$log" ]] || continue
        printf 'RETAINED %s LAST 120 LINES\n' "${log##*/}"
        tail -120 "$log"
    done
    echo "LAWN_SHELL_VM_EXIT phase=$phase"
}
trap cleanup EXIT
# PID identity is PID + Linux /proc stat start time, not a name or liveness
# check alone. Strip the full parenthesized comm (which may contain spaces).
identity() {
    local pid=$1 row stat
    kill -0 "$pid" || return 1
    row=$(<"/proc/$pid/stat") || return 1
    stat=${row##*) }
    set -- $stat
    [[ $1 != Z && ${20:-} =~ ^[0-9]+$ ]] || return 1
    printf '%s:%s\n' "$pid" "${20}"
}
compositor_identity() {
    local p path
    local -a children=() comp=()
    read -ra children < "/proc/$launcher/task/$launcher/children" || :
    for p in "${children[@]}"; do
        path=$(readlink -e "/proc/$p/exe") || continue
        [[ $path == /usr/bin/lawn-compositor ]] && comp+=("$p")
    done
    [[ ${#comp[@]} == 1 ]] || return 1
    identity "${comp[0]}"
}
output_stats() {
    timeout --kill-after=1s 8s busctl --user --full call org.cutefish.WindowDebug1 /org/cutefish/WindowDebug1 org.cutefish.WindowDebug1 OutputStats
}
# No bus/activation names, no session user's HOME/data/config, no inherited
# Wayland/display choice. The pinned ICD is the same CPU renderer as the
# reference Sway fixture. There is no alternate GPU/backend fallback.
icds=(/usr/share/vulkan/icd.d/lvp_icd*.json)
[[ ${#icds[@]} == 1 && -f ${icds[0]} ]]
shell_env=(
    env -i PATH=/usr/bin:/bin LC_ALL=C XDG_RUNTIME_DIR="$runtime"
    HOME="$runtime/home" XDG_CONFIG_HOME="$runtime/config-home"
    XDG_DATA_HOME="$runtime/data" XDG_CACHE_HOME="$runtime/cache"
    XDG_STATE_HOME="$runtime/state"
    DBUS_SESSION_BUS_ADDRESS="unix:path=$runtime/no-session-bus"
    DBUS_SYSTEM_BUS_ADDRESS="unix:path=$runtime/no-system-bus"
    VK_DRIVER_FILES="${icds[0]}"
)
phase=virtual-vulkan
ldd "$payload/lawn-shell" > "$LOGS_DIRECTORY/shell-ldd.log"
if grep -F "not found" "$LOGS_DIRECTORY/shell-ldd.log"; then exit 1; fi
"${shell_env[@]}" timeout 30s vulkaninfo --summary > "$LOGS_DIRECTORY/vulkan.log" 2>&1
grep -Ei 'deviceType\s*=\s*PHYSICAL_DEVICE_TYPE_CPU' "$LOGS_DIRECTORY/vulkan.log"
grep -Ei 'driverName\s*=\s*llvmpipe' "$LOGS_DIRECTORY/vulkan.log"
phase=launcher
# Ordinary installed DM entry; no replacement, test-input or --no-drm path.
# This is a normal synthetic, disposable *compositor* session; the passive
# Shell executable is still never auto-mounted by it.
echo "LAWN_SHELL_VM_PHASE $phase"
/usr/bin/lawn-session > "$launcher_log" 2>&1 & launcher=$!
for _ in $(seq 1 300); do
    kill -0 "$launcher"
    [[ -S "$runtime/lawn-0" ]] && break
    sleep 0.1
done
test -S "$runtime/lawn-0"
export WAYLAND_DISPLAY=lawn-0
phase=registry
timeout 30s wayland-info > "$LOGS_DIRECTORY/registry.log"
for global in wl_compositor xdg_wm_base wl_output wp_presentation zwlr_layer_shell_v1; do
    grep -F "interface: '$global'" "$LOGS_DIRECTORY/registry.log"
done
[[ $(grep -c "interface: 'wl_output'" "$LOGS_DIRECTORY/registry.log") == 1 ]]
launcher_id=$(identity "$launcher")
compositor_id=$(compositor_identity)
echo "LAWN_SHELL_VM_COMPOSITOR $launcher_id $compositor_id"
phase=witness
output_stats > "$LOGS_DIRECTORY/output-stats-before.log"
WAYLAND_DEBUG=client weston-simple-shm > "$witness_log" 2>&1 & witness=$!
witness_id=$(identity "$witness")
timeout --kill-after=2s 45s python3 -I "$payload/vm-client-trace.py" --wait 35 "$witness_log"
[[ $(identity "$witness") == "$witness_id" ]]
timeout -k 3s 40s python3 -I "$payload/vm-witness-trace.py" "$witness_log" 0 "$witness_id" "$(identity "$witness")" --baseline --wait 30
[[ $(identity "$witness") == "$witness_id" ]]
for round in 1 2; do
    phase="shell-$round"
    echo "LAWN_SHELL_VM_PHASE $phase"
    [[ $(identity "$launcher") == "$launcher_id" && $(compositor_identity) == "$compositor_id" ]]
    [[ $(identity "$witness") == "$witness_id" ]]
    # Exact same ELF bytes as the host's Sway control, ordinary standard
    # passive LayerShell only. No live D-Bus or credentials.
    trace="$LOGS_DIRECTORY/$phase.trace"
    "${shell_env[@]}" WAYLAND_DEBUG=client timeout -k 5s 120s "$payload/lawn-shell" --isolated-content-smoke "$runtime/lawn-0" > "$trace" 2>&1
    # Byte boundary follows the actual clean process exit, not start or
    # registration. Analyzer must now find new request+commit+receipt.
    boundary=$(stat -c %s "$witness_log")
    python3 -I "$payload/check_trace.py" "$trace" | tee "$LOGS_DIRECTORY/$phase-result.log"
    grep -Fx 'SHELL-SMOKE-HOST installed=true notification_admission=false' "$trace"
    grep -Fx 'PASS SHELL-CONTENT-FEEDBACK synthetic-owner native-layer content-only no-actions' "$trace"
    grep -Fx 'PASS SHELL-WIRE exact actual preselected output + committed configure + noninteractive native LayerShell; positive and stale consumer fixture' "$LOGS_DIRECTORY/$phase-result.log"
    after_id=$(identity "$witness")
    timeout -k 3s 40s python3 -I "$payload/vm-witness-trace.py" "$witness_log" "$boundary" "$witness_id" "$after_id" --wait 30
    [[ $(identity "$witness") == "$witness_id" ]]
    [[ $(identity "$launcher") == "$launcher_id" && $(compositor_identity) == "$compositor_id" ]]
    echo "LAWN_SHELL_VM_ROUND_PASS $round witness=$witness_id compositor=$compositor_id"
done
phase=kms
for attempt in 1 2 3; do
    output_stats > "$LOGS_DIRECTORY/output-stats-after.log"
    if python3 -I /usr/local/bin/lawn-vm-output-stats "$LOGS_DIRECTORY/output-stats-before.log" "$LOGS_DIRECTORY/output-stats-after.log"; then break; else
        code=$?
        if [[ $code != 1 || $attempt == 3 ]]; then exit "$code"; fi
    fi
    sleep 0.5
done
[[ $(identity "$launcher") == "$launcher_id" && $(compositor_identity) == "$compositor_id" ]]
[[ $(identity "$witness") == "$witness_id" ]]
phase=teardown
kill -TERM "$witness"; wait "$witness" || :; witness=
kill -TERM "$launcher"
for _ in $(seq 1 150); do kill -0 "$launcher" 2>/dev/null || break; sleep 0.1; done
if kill -0 "$launcher" 2>/dev/null; then
    echo "Lawn did not shut down normally" >&2
    exit 1
fi
wait "$launcher"; launcher=
test ! -e "$runtime/lawn-0"
test ! -e "$runtime/lawn-0.lock"
phase=complete
echo "LAWN_SHELL_VIRTUAL_PASS"
