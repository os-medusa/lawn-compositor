#!/usr/bin/env bash
# Ordinary compositor only. Independent 800x600/1280x800 results against
# one exact image and unchanged stable stage on this one hosted runner.
set -euo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
[[ -z ${LAWN_SHELL_INPUT:-} ]]
profile=${3:-geometry}
[[ ($# == 2 && $profile == geometry) || ($# == 3 && ($profile == --qemu-continuation || $profile == --old-image-control || $profile == --historical-config-control)) ]]
modes=(800x600 1280x800)
if [[ $profile != geometry ]]; then
    modes=(1280x800)
fi
memory_mib=4096
if [[ $profile == --historical-config-control ]]; then
    # Historical PASS used 3072MiB and the default virtio-vga device.
    memory_mib=3072
fi
input=$(realpath -e "$1")
mkdir -p "$2"
evidence=$(realpath -e "$2")
# This records the actual host runtime and rejects an unsolicited runner
# or QEMU package from the one-case control. No secrets or host guest data.
{
    grep -E '^(ID|VERSION_ID)=' /etc/os-release
    printf 'ImageOS=%s\nImageVersion=%s\n' "${ImageOS:-unknown}" "${ImageVersion:-unknown}"
    qemu-system-x86_64 --version
    dpkg-query -W -f='qemu-system-x86=${Version}\n' qemu-system-x86
    printf 'profile=%s\n' "$profile"
} | tee "$evidence/runner.txt"
if [[ $profile == --qemu-continuation ]]; then
    python3 -I "$root/ci/native-vm-geometry-record.py" qemu-host "$evidence/runner.txt"
elif [[ $profile == --old-image-control || $profile == --historical-config-control ]]; then
    python3 -I "$root/ci/native-vm-geometry-record.py" old-image-host "$evidence/runner.txt"
fi
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
sha=384f24991a75d17f6428cd6e7796ddfe544499a7
tree=9db516bfe67efe3984ba55b10f62e25d74595fed
mkdir "$work/stable"
git -C "$work/stable" init -q
git -C "$work/stable" -c protocol.file.allow=never fetch --depth=1 --no-tags https://github.com/os-medusa/lawn-compositor.git "$sha"
git -C "$work/stable" checkout --detach FETCH_HEAD
[[ $(git -C "$work/stable" rev-parse HEAD) == "$sha" && $(git -C "$work/stable" rev-parse HEAD^{tree}) == "$tree" ]]
[[ -z $(git -C "$work/stable" status --porcelain) ]]
python3 "$work/stable/ci/verify-vm-archive.py" --verify-provenance "$input" "$sha"
(cd "$input" && sha256sum -c SHA256SUMS)
if [[ $profile != geometry ]]; then
    (cd "$input" && printf '%s  %s\n' \
        b3b1e591ead5b95ce0b4d11a9bd9d7bfe59a758a0101a6494fd747fc332f3756 lawn-stage.tar.gz \
        7e24a160b2d872fd41dcdc5dae49073573f90fac83c8d65a129a9c9711ce9d19 source.json | sha256sum -c -)
fi
{
    printf 'source=%s\ntree=%s\n' "$sha" "$tree"
    cat "$input/SHA256SUMS" "$input/source.json"
    qemu-system-x86_64 --version
    printf 'profile=%s CPU max, 4 CPUs, %sMiB, one verified base image, fresh overlay per intended mode: %s\n' "$profile" "$memory_mib" "${modes[*]}"
    echo 'TCG virtual DRM only; ordinary compositor client, NO Shell'
} > "$evidence/inputs.txt"
# Exactly one image download: both fresh qcow2 overlays share these bytes.
base=https://cloud.debian.org/images/cloud/trixie/latest
image=debian-13-generic-amd64.qcow2
if [[ $profile == --old-image-control || $profile == --historical-config-control ]]; then
    # Archived, exact previously successful image. No fallback/alias.
    base=https://cloud.debian.org/images/cloud/trixie/20261217-2695
    image=debian-13-generic-amd64-20261217-2695.qcow2
fi
printf 'image=%s/%s\n' "$base" "$image" >> "$evidence/inputs.txt"
curl --proto '=https' --tlsv1.2 --fail --location --retry 3 "$base/SHA512SUMS" -o "$work/SHA512SUMS"
awk -v image="$image" '$2==image && length($1)==128 {print $1"  "$2}' "$work/SHA512SUMS" > "$work/image.sha512"
test "$(wc -l < "$work/image.sha512")" = 1
if [[ $profile == --qemu-continuation ]]; then
    # Exact image.sha512 from authenticated previous artifact 18396737604.
    # latest is only a locator, never permission to run replacement bytes.
    cp "$work/image.sha512" "$evidence/requested-image.sha512"
    python3 -I "$root/ci/native-vm-geometry-record.py" qemu-image "$work/image.sha512"
elif [[ $profile == --old-image-control || $profile == --historical-config-control ]]; then
    cp "$work/image.sha512" "$evidence/requested-image.sha512"
    python3 -I "$root/ci/native-vm-geometry-record.py" old-image-manifest "$work/image.sha512"
fi
curl --proto '=https' --tlsv1.2 --fail --location --retry 3 "$base/$image" -o "$work/$image"
(cd "$work" && sha512sum -c image.sha512)
cp "$work/image.sha512" "$evidence/image.sha512"
genisoimage -quiet -output "$work/package.iso" -volid LAWNPKG -joliet -rock "$input/lawn-stage.tar.gz" "$input/SHA256SUMS" "$input/source.json"

for mode in "${modes[@]}"; do
    case_dir="$work/$mode"
    logs="$evidence/$mode"
    mkdir "$case_dir" "$logs"
    qemu-img create -q -f qcow2 -F qcow2 -b "$work/$image" "$case_dir/guest.qcow2"
    qemu-img resize "$case_dir/guest.qcow2" +8G
    python3 - "$work/stable" "$root" "$case_dir" "$mode" <<'PY'
import pathlib
import sys
import yaml
stable, root, case = map(pathlib.Path, sys.argv[1:4])
mode = sys.argv[4]
assert mode in ("800x600", "1280x800")
unit = """[Unit]
Description=Lawn native ordinary-client virtual geometry comparison (isolated user)
After=seatd.service
Requires=seatd.service

[Service]
Type=oneshot
User=lawn-smoke
Group=lawn-smoke
SupplementaryGroups=video
RuntimeDirectory=lawn-qualification
RuntimeDirectoryMode=0700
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
ExecStart=/usr/bin/dbus-run-session -- /usr/local/bin/lawn-vm-geometry-probe """ + mode + "\n"
def file(dest, source, mode="0755"):
    return dict(path=dest, permissions=mode, owner="root:root", content=source.read_text())
data = {
    "users": [{"name": "lawn-smoke", "lock_passwd": True, "shell": "/bin/bash",
               "groups": ["video"], "sudo": []}],
    "disable_root": True, "ssh_pwauth": False, "package_update": True,
    # Exact original ordinary-client VM runtime dependencies.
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
        file("/usr/local/bin/lawn-vm-setup", stable / "ci/vm-guest-setup.sh"),
        file("/usr/local/bin/lawn-vm-original-probe", stable / "ci/vm-guest-probe.sh"),
        file("/usr/local/bin/lawn-vm-client-trace", stable / "ci/vm-client-trace.py"),
        file("/usr/local/bin/lawn-vm-output-stats", stable / "ci/vm-output-stats.py"),
        file("/usr/local/bin/lawn-vm-geometry-probe", root / "ci/native-vm-geometry-guest.sh"),
        file("/usr/local/bin/lawn-vm-geometry-record", root / "ci/native-vm-geometry-record.py"),
        dict(path="/etc/systemd/system/lawn-vm-probe.service", permissions="0644",
             owner="root:root", content=unit),
    ],
    "runcmd": [["/usr/local/bin/lawn-vm-setup"]],
}
(case / "user-data").write_text("#cloud-config\n" + yaml.safe_dump(data, sort_keys=False))
(case / "meta-data").write_text("instance-id: lawn-native-geometry\nlocal-hostname: lawn-vm\n")
PY
    genisoimage -quiet -output "$case_dir/seed.iso" -volid cidata -joliet -rock "$case_dir/user-data" "$case_dir/meta-data"
    # Requested resolution/EDID only changes between cases. No display/GPU
    # passthrough, shared filesystem, KVM or forwarded guest-inward host port.
    device="virtio-vga,xres=${mode%x*},yres=${mode#*x},edid=on"
    if [[ $profile == --historical-config-control ]]; then
        device=virtio-vga
    fi
    printf 'mode=%s memory_mib=%s device=%s\n' "$mode" "$memory_mib" "$device" >> "$evidence/inputs.txt"
    if timeout --kill-after=20s 1500s qemu-system-x86_64 \
        -machine q35,accel=tcg -cpu max -smp 4 -m "$memory_mib" -no-reboot \
        -vga none -device "$device" -display none -serial stdio -monitor none \
        -drive "file=$case_dir/guest.qcow2,format=qcow2,if=virtio" \
        -drive "file=$case_dir/seed.iso,format=raw,media=cdrom,readonly=on" \
        -drive "file=$work/package.iso,format=raw,if=virtio,readonly=on" \
        -netdev user,id=guestnet -device virtio-net-pci,netdev=guestnet \
        2>&1 | tee "$logs/serial.log"; then
        status=0
    else
        status=$?
    fi
    # Always collect classify/report after first FAIL, then start a fresh
    # second guest. No PASS from the other mode can conceal this outcome.
    python3 -I "$root/ci/native-vm-geometry-record.py" host "$mode" "$status" "$logs/serial.log" | tee "$logs/result.json"
done
if [[ $profile == --qemu-continuation ]]; then
    python3 -I "$root/ci/native-vm-geometry-record.py" qemu-continuation "$evidence/1280x800/result.json" "$evidence/runner.txt" "$evidence/image.sha512" | tee "$evidence/qemu-continuation.json"
elif [[ $profile == --old-image-control ]]; then
    python3 -I "$root/ci/native-vm-geometry-record.py" old-image-control "$evidence/1280x800/result.json" "$evidence/runner.txt" "$evidence/image.sha512" | tee "$evidence/old-image-control.json"
elif [[ $profile == --historical-config-control ]]; then
    python3 -I "$root/ci/native-vm-geometry-record.py" historical-config-control "$evidence/1280x800/result.json" "$evidence/runner.txt" "$evidence/image.sha512" | tee "$evidence/historical-config-control.json"
else
    python3 -I "$root/ci/native-vm-geometry-record.py" summary "$evidence/800x600/result.json" "$evidence/1280x800/result.json" | tee "$evidence/comparison.json"
fi
