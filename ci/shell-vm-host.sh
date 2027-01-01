#!/usr/bin/env bash
# Separate test-only virtual DRM/Shell compatibility lane, not a replacement
# for ci/native-vm.sh. It accepts NO external Shell binary, source ref or grant.
set -euo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
[[ $# == 2 ]]
input=$(realpath -e "$1")
mkdir -p "$2"
evidence=$(realpath -e "$2")
[[ -z ${LAWN_SHELL_INPUT:-} ]]
umask 077
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
mkdir "$work/compositor"
sha=384f24991a75d17f6428cd6e7796ddfe544499a7
git -C "$work/compositor" init -q
git -C "$work/compositor" -c protocol.file.allow=never fetch --depth=1 --no-tags https://github.com/os-medusa/lawn-compositor.git "$sha"
git -C "$work/compositor" checkout --detach FETCH_HEAD
test "$(git -C "$work/compositor" rev-parse HEAD)" = "$sha"
test "$(git -C "$work/compositor" rev-parse HEAD^{tree})" = 9db516bfe67efe3984ba55b10f62e25d74595fed
test -z "$(git -C "$work/compositor" status --porcelain)"
python3 "$work/compositor/ci/verify-vm-archive.py" --verify-provenance "$input" "$sha"
(cd "$input" && sha256sum -c SHA256SUMS)
{
    printf 'compositor=%s\n' "$sha"
    git -C "$work/compositor" rev-parse HEAD^{tree}
    cat "$input/SHA256SUMS" "$input/source.json"
    qemu-system-x86_64 --version | head -1
    echo 'TCG + software DRM/Vulkan only; no KVM or physical GPU'
} > "$evidence/inputs.txt"
# The witness analyzer must be supplied by the separately reviewed source
# commit (same repository checkout), never by the caller or guest.
install_root="$root/ci"
test -f "$install_root/vm-witness-trace.py"
printf '%s  %s\n' 6fc5c6f4adc9206e578607f4c92098990c9cd16e2350927bbb31437392faf2f5 "$install_root/vm-witness-trace.py" | sha256sum -c -
mkdir "$work/build"
bash "$root/ci/shell-vm-build-probe.sh" "$work/build" "$evidence"
payload="$work/build/payload"
install -m 0644 "$work/compositor/ci/vm-client-trace.py" "$payload/vm-client-trace.py"
install -m 0644 "$install_root/vm-witness-trace.py" "$payload/vm-witness-trace.py"
python3 -I "$payload/vm-witness-trace.py" --self-test
(cd "$payload" && sha256sum check_trace.py lawn-shell vm-client-trace.py vm-witness-trace.py > SHA256SUMS)
chmod 0755 "$payload"
chmod 0644 "$payload/SHA256SUMS"
cp "$payload/SHA256SUMS" "$evidence/payload.sha256"
read -r manifest_hash _ < <(sha256sum "$payload/SHA256SUMS")
read -r elf_hash _ < <(sha256sum "$payload/lawn-shell")
# Same stable Debian image provenance and ordinary compositor guest setup.
base=https://cloud.debian.org/images/cloud/trixie/latest
image=debian-13-generic-amd64.qcow2
curl --proto '=https' --tlsv1.2 --fail --location --retry 3 "$base/SHA512SUMS" -o "$work/SHA512SUMS"
awk -v image="$image" '$2==image && length($1)==128 {print $1"  "$2}' "$work/SHA512SUMS" > "$work/image.sha512"
test "$(wc -l < "$work/image.sha512")" = 1
curl --proto '=https' --tlsv1.2 --fail --location --retry 3 "$base/$image" -o "$work/$image"
(cd "$work" && sha512sum -c image.sha512)
cp "$work/image.sha512" "$evidence/image.sha512"
qemu-img create -q -f qcow2 -F qcow2 -b "$work/$image" "$work/guest.qcow2"
qemu-img resize "$work/guest.qcow2" +8G
python3 - "$work" "$root" "$manifest_hash" <<'PY'
import pathlib, sys, yaml
work, root = map(pathlib.Path, sys.argv[1:3])
manifest = sys.argv[3]
stable = work / "compositor" / "ci"
unit = """[Unit]
Description=Passive Lawn Shell guest smoke (disposable user)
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
TimeoutStartSec=600
ExecStart=/usr/bin/dbus-run-session -- /usr/local/bin/lawn-shell-vm-probe
"""
def file(dest, content, mode="0755"):
    return dict(path=dest, permissions=mode, owner="root:root", content=content)
data = {
    "users": [{"name": "lawn-smoke", "lock_passwd": True, "shell": "/bin/bash", "groups": ["video"], "sudo": []}],
    "disable_root": True, "ssh_pwauth": False, "package_update": True,
    "packages": [
        "seatd", "libseat1", "libdrm2", "libgbm1", "libegl1", "libegl-mesa0",
        "libgl1-mesa-dri", "libgles2", "libwayland-server0", "libwayland-client0",
        "libinput10", "libudev1", "libxkbcommon0", "libxcb1", "libfontconfig1",
        "libfreetype6", "libharfbuzz0b", "libicu76", "libpam0g", "dbus",
        "dbus-user-session", "xwayland", "xkb-data", "x11-xkb-utils", "wayland-utils",
        "weston", "fonts-dejavu-core", "fonts-noto-cjk", "fonts-noto-color-emoji",
        "kbd", "util-linux", "libvulkan1", "mesa-vulkan-drivers", "vulkan-tools",
        "libx11-xcb1", "libxcb-render0", "libxcb-shape0", "libxcb-xfixes0",
        "libxcb-xkb1", "libxkbcommon-x11-0", "libssl3t64", "libzstd1",
    ],
    "write_files": [
        file("/usr/local/bin/lawn-vm-setup", (stable / "vm-guest-setup.sh").read_text()),
        file("/usr/local/bin/lawn-vm-output-stats", (stable / "vm-output-stats.py").read_text()),
        file("/usr/local/bin/lawn-shell-vm-setup", (root / "ci/shell-vm-guest-setup.sh").read_text()),
        file("/usr/local/bin/lawn-shell-vm-probe", (root / "ci/shell-vm-guest-probe.sh").read_text()),
        file("/etc/systemd/system/lawn-vm-probe.service", unit, "0644"),
    ],
    "runcmd": [["/usr/local/bin/lawn-shell-vm-setup", manifest]],
}
(work / "user-data").write_text("#cloud-config\n" + yaml.safe_dump(data, sort_keys=False))
(work / "meta-data").write_text("instance-id: lawn-shell-virtual-smoke\nlocal-hostname: lawn-vm\n")
PY
genisoimage -quiet -output "$work/seed.iso" -volid cidata -joliet -rock "$work/user-data" "$work/meta-data"
genisoimage -quiet -output "$work/package.iso" -volid LAWNPKG -joliet -rock "$input/lawn-stage.tar.gz" "$input/SHA256SUMS" "$input/source.json"
genisoimage -quiet -output "$work/shell.iso" -volid LAWNSMOKE -joliet -rock "$payload"
# No host display, KVM, host files, passthrough or forwarded ports. Resolution
# merely requests the mode used by the fixture: actual output identity, size
# and scale are independently established by the unchanged Shell checker.
timeout --kill-after=20s 1500s qemu-system-x86_64 \
    -machine q35,accel=tcg -cpu max -smp 4 -m 4096 -no-reboot \
    -vga none -device virtio-vga,xres=800,yres=600,edid=on -display none -serial stdio -monitor none \
    -drive "file=$work/guest.qcow2,format=qcow2,if=virtio" \
    -drive "file=$work/seed.iso,format=raw,media=cdrom,readonly=on" \
    -drive "file=$work/package.iso,format=raw,if=virtio,readonly=on" \
    -drive "file=$work/shell.iso,format=raw,if=virtio,readonly=on" \
    -netdev user,id=guestnet -device virtio-net-pci,netdev=guestnet \
    2>&1 | tee "$evidence/serial.log"
tr -d '\r' < "$evidence/serial.log" > "$evidence/serial-normalized.log"
log="$evidence/serial-normalized.log"
python3 -I "$root/ci/shell-vm-serial.py" "$log" "$elf_hash"
echo 'PASS actual native Lawn virtual DRM + passive content + original witness continuity (not physical scanout or desktop activation)'
