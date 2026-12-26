#!/usr/bin/env bash
# Only invoked by cloud-init inside the disposable guest.
set -euo pipefail
profile=${1:-gles}
[[ "$profile" = gles || "$profile" = vulkan ]]
exec > >(tee -a /var/log/lawn-vm-setup.log /dev/ttyS0) 2>&1
fail() {
    code=$?
    trap - ERR
    echo "LAWN_VM_FAIL setup exit=$code"
    journalctl -u lawn-vm-probe.service --no-pager -o cat || true
    systemctl poweroff --no-block || true
    exit "$code"
}
trap fail ERR
mkdir -p /mnt/lawnpkg
# Read-only stage transfer media; no host filesystem passthrough.
for _ in $(seq 1 45); do
    [[ -e /dev/disk/by-label/LAWNPKG ]] && break
    sleep 1
done
mount -o ro /dev/disk/by-label/LAWNPKG /mnt/lawnpkg
(cd /mnt/lawnpkg && sha256sum -c SHA256SUMS)
tar --extract --gzip --numeric-owner --no-overwrite-dir --file=/mnt/lawnpkg/lawn-stage.tar.gz -C /
if [[ "$profile" = vulkan ]]; then
    # Checksum covered synthetic probes only; no host filesystem mount.
    install -m755 /mnt/lawnpkg/lawn-vulkan-shm-client /usr/local/bin/lawn-vulkan-shm-client
    install -m755 /mnt/lawnpkg/lawn-vulkan-virtual-capabilities /usr/local/bin/lawn-vulkan-virtual-capabilities
    grep -Eq '^[0-9a-f]{40}$' /mnt/lawnpkg/source-revision
    grep -Fx 'Exec=/usr/bin/lawn-session --renderer=vulkan' /usr/share/wayland-sessions/lawn-vulkan.desktop
fi
umount /mnt/lawnpkg
(cd / && sha256sum -c usr/share/lawn-compositor/package-files.sha256)
test "$(stat -c '%u:%g:%a' /usr/libexec/lawn-compositor/cutefish-auth-helper)" = 0:0:755
test "$(stat -c '%u:%g:%a' /etc/pam.d/lawn-auth)" = 0:0:644
grep -Fx 'Exec=/usr/bin/lawn-session' /usr/share/wayland-sessions/lawn.desktop
grep -Fx 'DesktopNames=Lawn;Cutefish;' /usr/share/wayland-sessions/lawn.desktop
# No real credential authentication is performed. Actual virtual seatd is
# enabled in this isolated guest and the session runs as this synthetic user.
if getent group render >/dev/null; then usermod -aG render lawn-smoke; fi
usermod -aG video lawn-smoke
systemctl enable --now seatd.service
systemctl stop getty@tty1.service || true
chvt 1
systemctl daemon-reload
if systemctl start lawn-vm-probe.service; then
    journalctl -u lawn-vm-probe.service --no-pager -o cat
    echo LAWN_VM_PASS
else
    journalctl -u lawn-vm-probe.service --no-pager -o cat
    # The unit can be killed by its timeout before its EXIT trap runs.
    # These are synthetic test logs, kept only inside the disposable guest.
    logs=(lawn-session.log lawn-client.log wayland-info.log)
    if [[ "$profile" = vulkan ]]; then
        logs+=(vulkan-capabilities.log native-compositor-refusal.log native-launcher-refusal.log
               offscreen-production-entry.log offscreen-layer-client.log offscreen-xdg-client.log
               offscreen-layer-trace-check.log offscreen-xdg-trace-check.log)
    fi
    for name in "${logs[@]}"; do
        file="/var/log/lawn-qualification/$name"
        if [[ -f "$file" && ! -L "$file" ]]; then
            echo "RETAINED $name FIRST 120 LINES"
            runuser -u lawn-smoke -- head -120 "$file"
            echo "RETAINED $name LAST 120 LINES"
            runuser -u lawn-smoke -- tail -120 "$file"
        fi
    done
    echo LAWN_VM_FAIL
fi
systemctl poweroff --no-block
