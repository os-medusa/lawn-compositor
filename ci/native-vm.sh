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
profile=${LAWN_VM_PROFILE:-gles}
[[ "$profile" = gles || "$profile" = vulkan ]]
(cd "$input" && sha256sum -c SHA256SUMS)
python3 ci/verify-vm-archive.py "$input/lawn-stage.tar.gz" "$profile"
media=("$input/lawn-stage.tar.gz" "$input/SHA256SUMS")
if [[ "$profile" = vulkan ]]; then
    test "$(cat "$input/source-revision")" = "$LAWN_VALIDATION_COMMIT"
    for name in lawn-vulkan-shm-client lawn-vulkan-virtual-capabilities source-revision build-inputs.txt; do
        test -f "$input/$name" && test ! -L "$input/$name"
        grep -Eq "^[0-9a-f]{64}  (\./)?$name$" "$input/SHA256SUMS"
        media+=("$input/$name")
    done
fi
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
{
    printf 'source=%s\n' "$LAWN_VALIDATION_COMMIT"
    cat "$input/SHA256SUMS"
    printf "profile=%s\n" "$profile"
    qemu-system-x86_64 --version | head -1
    echo 'acceleration=tcg (no hardware/KVM qualification claim)'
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

python3 - "$work" "$profile" <<'PY'
import pathlib
import sys
import yaml
work = pathlib.Path(sys.argv[1])
profile = sys.argv[2]
assert profile in ("gles", "vulkan")
root = pathlib.Path.cwd()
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
        file("/etc/systemd/system/lawn-vm-probe.service", unit, "0644"),
    ],
    "runcmd": [["/usr/local/bin/lawn-vm-setup"]],
}
if profile == "vulkan":
    # Explicit separate manual negative native Vulkan profile only. Ordinary
    # default VM packages, unit, command and guest setup remain unchanged.
    data["packages"] += ["libvulkan1", "mesa-vulkan-drivers", "vulkan-validationlayers"]
    vunit = unit.replace("TimeoutStartSec=180", "TimeoutStartSec=800")
    vunit = vunit.replace("ExecStart=/usr/bin/dbus-run-session -- /usr/local/bin/lawn-vm-probe",
        "Environment=LAWN_DISPOSABLE_VULKAN_VM=1\nExecStart=/usr/bin/dbus-run-session -- /usr/local/bin/lawn-vm-vulkan-seat-probe")
    assert vunit != unit
    data["write_files"][-1] = file("/etc/systemd/system/lawn-vm-probe.service", vunit, "0644")
    data["write_files"] += [
        file("/usr/local/bin/lawn-vm-vulkan-seat-probe", (root / "ci/vm-vulkan-seat-probe.py").read_text(), "0755"),
        file("/usr/local/bin/lawn-vulkan-layer-trace", (root / "ci/vulkan-layer-trace.py").read_text(), "0755"),
        file("/usr/local/share/lawn-vm-probe/vulkan-validation-settings.txt", (root / "ci/vulkan-validation-settings.txt").read_text(), "0644"),
    ]
    data["runcmd"] = [["/usr/local/bin/lawn-vm-setup", "vulkan"]]
(work / "user-data").write_text("#cloud-config\n" + yaml.safe_dump(data, sort_keys=False))
(work / "meta-data").write_text("instance-id: lawn-native-virtual-seat\nlocal-hostname: lawn-vm\n")
PY
genisoimage -quiet -output "$work/seed.iso" -volid cidata -joliet -rock "$work/user-data" "$work/meta-data"
genisoimage -quiet -output "$work/package.iso" -volid LAWNPKG -joliet -rock "${media[@]}"
# No host display, KVM, GPU passthrough, disk device, shared filesystem, or
# guest-inward host ports. Virtio-vga provides virtual DRM/KMS in the guest.
# Slirp is only needed for fetching signed Debian guest runtime packages.
timeout --kill-after=20s 1500s qemu-system-x86_64 \
    -machine q35,accel=tcg -cpu max -smp 4 -m 3072 -no-reboot \
    -vga none -device virtio-vga -display none -serial stdio -monitor none \
    -drive "file=$work/guest.qcow2,format=qcow2,if=virtio" \
    -drive "file=$work/seed.iso,format=raw,media=cdrom,readonly=on" \
    -drive "file=$work/package.iso,format=raw,if=virtio,readonly=on" \
    -netdev user,id=guestnet -device virtio-net-pci,netdev=guestnet \
    2>&1 | tee "$evidence/serial.log"
tr -d '\r' < "$evidence/serial.log" | grep -Fx LAWN_VM_PASS
if [[ "$profile" = vulkan ]]; then
    tr -d '\r' < "$evidence/serial.log" | grep -Fx LAWN_VM_VULKAN_NEGATIVE_AND_SAME_BUILD_GLES_OFFSCREEN_PASS
    echo "PASS: actual guest native Vulkan refusal, same-build GLES native recovery and explicit offscreen Vulkan (not native Vulkan KMS)"
else
    echo "PASS: actual native Wayland session over guest virtual DRM (TCG, not physical GPU)"
fi
