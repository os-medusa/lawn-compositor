#!/usr/bin/env bash
# Cloud-init entry in the isolated test VM only. The normal compositor stage
# is subsequently installed and checked by the exact *unchanged* VM setup.
set -euo pipefail
exec 3>&1 4>&2
exec > >(tee -a /var/log/lawn-shell-vm-setup.log /dev/ttyS0) 2>&1
failure() {
    code=$?
    trap - ERR
    echo "LAWN_SHELL_VM_FAIL setup exit=$code"
    systemctl poweroff --no-block || true
    exit "$code"
}
trap failure ERR
[[ $(id -u) == 0 ]]
[[ $# == 1 && $1 =~ ^[0-9a-f]{64}$ ]]
manifest_hash=$1
mkdir -p /mnt/lawnsmoke
for _ in $(seq 1 45); do
    [[ -e /dev/disk/by-label/LAWNSMOKE ]] && break
    sleep 1
done
mount -o ro,nodev,nosuid /dev/disk/by-label/LAWNSMOKE /mnt/lawnsmoke
(
    cd /mnt/lawnsmoke
    printf '%s  SHA256SUMS\n' "$manifest_hash" | sha256sum -c -
    diff -u <(printf '%s\n' SHA256SUMS check_trace.py lawn-shell vm-client-trace.py vm-witness-trace.py) <(find . -mindepth 1 -maxdepth 1 -printf '%f\n' | LC_ALL=C sort)
    for name in SHA256SUMS check_trace.py lawn-shell vm-client-trace.py vm-witness-trace.py; do
        [[ -f "$name" && ! -L "$name" ]]
    done
    diff -u <(printf '%s\n' check_trace.py lawn-shell vm-client-trace.py vm-witness-trace.py) <(awk '{print $2}' SHA256SUMS | LC_ALL=C sort)
    sha256sum -c SHA256SUMS
)
# The test-only binary is never installed or executed as root. Only the
# compositor's existing package installer/ordinary isolated user service
# is run below. The setup lane's original package trust contract is intact.
# Restore cloud-init's descriptors first. The unchanged old script has its
# own tee to ttyS0; stacking both would duplicate its exact proof markers.
exec 1>&3 2>&4 3>&- 4>&-
exec /usr/local/bin/lawn-vm-setup
