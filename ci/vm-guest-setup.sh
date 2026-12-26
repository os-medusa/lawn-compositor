#!/usr/bin/env bash
# Only invoked by cloud-init inside the disposable guest.
set -euo pipefail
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
if [[ -f /etc/lawn-vm-shell-revision ]]; then
    # The ISO is read-only; copy exactly the two qualified artifacts, never
    # run arbitrary component installers or replace a real desktop.
    shell_stage=$(mktemp -d)
    cp -r /mnt/lawnpkg/{panel,dock} "$shell_stage/"
    /usr/local/bin/lawn-vm-verify-shell "$shell_stage" "$(cat /etc/lawn-vm-shell-revision)"
    for component in panel dock; do
        target="/usr/bin/lawn-$component"
        test ! -e "$target" && test ! -L "$target"
        install -o root -g root -m755 "$shell_stage/$component/lawn-$component" "$target"
        test "$(stat -c '%u:%g:%a' "$target")" = 0:0:755
        (cd /usr/bin && sha256sum -c "$shell_stage/$component/SHA256SUMS")
        runuser -u lawn-smoke -- ldd "$target" | tee "/tmp/lawn-$component-dependencies.txt"
        if grep -F 'not found' "/tmp/lawn-$component-dependencies.txt"; then
            exit 1
        fi
        runuser -u lawn-smoke -- "$target" --version
    done
    rm -rf -- "$shell_stage"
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
    if [[ -f /etc/lawn-vm-shell-revision ]]; then
        echo LAWN_VM_SHELL_PASS
    fi
    echo LAWN_VM_PASS
else
    journalctl -u lawn-vm-probe.service --no-pager -o cat
    # The unit can be killed by its timeout before its EXIT trap runs.
    # These are synthetic test logs, kept only inside the disposable guest.
    for name in lawn-session.log lawn-client.log wayland-info.log output-stats-before.log output-stats-after.log; do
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
