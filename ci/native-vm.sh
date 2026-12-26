#!/usr/bin/env bash
# Hardware-independent qualification uses QEMU TCG with an actual virtual
# virtio GPU/DRM device, not simulated compositor KMS fixtures or host GPU.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
[[ $# = 2 ]]
input=$(realpath -e "$1")
mkdir -p "$2"
evidence=$(realpath -e "$2")
: "${LAWN_VALIDATION_COMMIT:?Provide the exact successful validation commit}"
[[ "$LAWN_VALIDATION_COMMIT" =~ ^[0-9a-f]{40}$ ]]
test "$(git rev-parse HEAD)" = "$LAWN_VALIDATION_COMMIT"
python3 ci/verify-vm-archive.py --verify-provenance "$input" "$LAWN_VALIDATION_COMMIT"
(cd "$input" && sha256sum -c SHA256SUMS)
shell_input=
if [[ -n ${LAWN_SHELL_INPUT:-} ]]; then
    shell_input=$(realpath -e "$LAWN_SHELL_INPUT")
    python3 ci/verify-vm-shell-input.py "$shell_input" "$LAWN_VALIDATION_COMMIT"
fi
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
{
    printf 'source=%s\n' "$LAWN_VALIDATION_COMMIT"
    cat "$input/SHA256SUMS" "$input/source.json"
    qemu-system-x86_64 --version | head -1
    echo 'acceleration=tcg (no hardware/KVM qualification claim)'
    if [[ -n "$shell_input" ]]; then
        for role in panel dock; do
            printf '%s compositor/client revisions:\n' "$role"
            cat "$shell_input/$role/source.txt" "$shell_input/$role/SHA256SUMS"
        done
    fi
} > "$evidence/inputs.txt"
# Debian recommends generic (not genericcloud) for broader hardware-driver
# support. Download its official checksum manifest over HTTPS, verify the
# exact image bytes, and retain the digest for reproducibility evidence.
base=https://cloud.debian.org/images/cloud/trixie/latest
image=debian-13-generic-amd64.qcow2
curl --proto '=https' --tlsv1.2 --fail --location --retry 3 "$base/SHA512SUMS" -o "$work/SHA512SUMS"
awk -v image="$image" '$2==image && length($1)==128 {print $1"  "$2}' "$work/SHA512SUMS" > "$work/image.sha512"
test "$(wc -l < "$work/image.sha512")" = 1
curl --proto '=https' --tlsv1.2 --fail --location --retry 3 "$base/$image" -o "$work/$image"
(cd "$work" && sha512sum -c image.sha512)
cp "$work/image.sha512" "$evidence/image.sha512"
printf 'image=%s/%s\n' "$base" "$image" >> "$evidence/inputs.txt"
qemu-img create -q -f qcow2 -F qcow2 -b "$work/$image" "$work/guest.qcow2"
qemu-img resize "$work/guest.qcow2" +8G

python3 - "$work" "$shell_input" "$LAWN_VALIDATION_COMMIT" <<'PY'
import pathlib
import sys
import yaml
work = pathlib.Path(sys.argv[1])
root = pathlib.Path.cwd()
shell_mode = bool(sys.argv[2])
sha = sys.argv[3]
unit = """[Unit]
Description=Lawn native compositor virtual seat qualification (isolated user)
After=seatd.service
Requires=seatd.service

[Service]
Type=oneshot
User=lawn-smoke
Group=lawn-smoke
SupplementaryGroups=video
RuntimeDirectory=lawn-qualification
RuntimeDirectoryMode=0700
# The root-only guest setup prints bounded evidence even when systemd kills
# every process at the service timeout. Nothing persists outside the guest.
LogsDirectory=lawn-qualification
LogsDirectoryMode=0700
Environment=XDG_RUNTIME_DIR=/run/lawn-qualification
Environment=HOME=/home/lawn-smoke
Environment=LIBSEAT_BACKEND=seatd
Environment=LIBGL_ALWAYS_SOFTWARE=1
StandardInput=tty-force
StandardOutput=journal
StandardError=journal
TTYPath=/dev/tty1
TTYReset=yes
TimeoutStartSec=180
ExecStart=/usr/bin/dbus-run-session -- /usr/local/bin/lawn-vm-probe
"""
if shell_mode:
    unit = unit.replace("TimeoutStartSec=180", "TimeoutStartSec=360")
def file(path, content, mode):
    return dict(path=path, permissions=mode, owner="root:root", content=content)
data = {
    "users": [{"name": "lawn-smoke", "lock_passwd": True, "shell": "/bin/bash",
               "groups": ["video"], "sudo": []}],
    "disable_root": True,
    "ssh_pwauth": False,
    "package_update": True,
    "packages": [
        "seatd", "libseat1", "libdrm2", "libgbm1", "libegl1", "libegl-mesa0",
        "libgl1-mesa-dri", "libgles2", "libwayland-server0", "libwayland-client0",
        "libinput10", "libudev1", "libxkbcommon0", "libxcb1", "libfontconfig1",
        "libfreetype6", "libharfbuzz0b", "libicu76", "libpam0g", "dbus",
        "dbus-user-session", "xwayland", "xkb-data", "x11-xkb-utils",
        "wayland-utils", "weston", "fonts-dejavu-core", "fonts-noto-cjk",
        "fonts-noto-color-emoji", "kbd", "util-linux",
    ],
    "write_files": [
        file("/usr/local/bin/lawn-vm-setup", (root / "ci/vm-guest-setup.sh").read_text(), "0755"),
        file("/usr/local/bin/lawn-vm-probe", (root / "ci/vm-guest-probe.sh").read_text(), "0755"),
        file("/usr/local/bin/lawn-vm-client-trace", (root / "ci/vm-client-trace.py").read_text(), "0755"),
        file("/usr/local/bin/lawn-vm-output-stats", (root / "ci/vm-output-stats.py").read_text(), "0755"),
        file("/etc/systemd/system/lawn-vm-probe.service", unit, "0644"),
    ],
    "runcmd": [["/usr/local/bin/lawn-vm-setup"]],
}
if shell_mode:
    data["packages"].extend([
        "mesa-vulkan-drivers", "libvulkan1", "libasound2t64", "libpipewire-0.3-0t64",
        "libspa-0.2-modules", "libxkbcommon-x11-0", "libxcb-xkb1", "libx11-xcb1",
        "libx11-6", "libgl1", "libglib2.0-0t64", "libglib2.0-bin", "libssl3t64",
        "fonts-noto-core", "libwayland-egl1", "libwayland-cursor0",
        "libxcb-render0", "libxcb-shape0", "libxcb-xfixes0",
    ])
    data["write_files"].extend([
        file("/usr/local/bin/lawn-vm-shell-probe", (root / "ci/vm-shell-probe.py").read_text(), "0755"),
        file("/usr/local/bin/lawn-vm-verify-shell", (root / "ci/verify-vm-shell-input.py").read_text(), "0755"),
        file("/etc/lawn-vm-shell-revision", sha + "\n", "0644"),
    ])
(work / "user-data").write_text("#cloud-config\n" + yaml.safe_dump(data, sort_keys=False))
(work / "meta-data").write_text("instance-id: lawn-native-virtual-seat\nlocal-hostname: lawn-vm\n")
PY
genisoimage -quiet -output "$work/seed.iso" -volid cidata -joliet -rock "$work/user-data" "$work/meta-data"
media=("$input/lawn-stage.tar.gz" "$input/SHA256SUMS" "$input/source.json")
memory=3072
if [[ -n "$shell_input" ]]; then
    # Explicit grafts retain the role directory names instead of merging.
    genisoimage -quiet -output "$work/package.iso" -volid LAWNPKG -joliet -rock -graft-points \
        "lawn-stage.tar.gz=$input/lawn-stage.tar.gz" "SHA256SUMS=$input/SHA256SUMS" \
        "source.json=$input/source.json" \
        "panel=$shell_input/panel" "dock=$shell_input/dock"
    memory=4096
else
    genisoimage -quiet -output "$work/package.iso" -volid LAWNPKG -joliet -rock "${media[@]}"
fi
# No host display, KVM, GPU passthrough, disk device, shared filesystem, or
# guest-inward host ports. Virtio-vga provides virtual DRM/KMS in the guest.
# Slirp is only needed for fetching signed Debian guest runtime packages.
timeout --kill-after=20s 1500s qemu-system-x86_64 \
    -machine q35,accel=tcg -cpu max -smp 4 -m "$memory" -no-reboot \
    -vga none -device virtio-vga -display none -serial stdio -monitor none \
    -drive "file=$work/guest.qcow2,format=qcow2,if=virtio" \
    -drive "file=$work/seed.iso,format=raw,media=cdrom,readonly=on" \
    -drive "file=$work/package.iso,format=raw,if=virtio,readonly=on" \
    -netdev user,id=guestnet -device virtio-net-pci,netdev=guestnet \
    2>&1 | tee "$evidence/serial.log"
tr -d '\r' < "$evidence/serial.log" | grep -Fx LAWN_VM_PASS
if [[ -n "$shell_input" ]]; then
    tr -d '\r' < "$evidence/serial.log" | grep -Fx LAWN_VM_SHELL_PASS
fi
echo "PASS: actual native Wayland session over guest virtual DRM (TCG, not physical GPU)"
