#!/usr/bin/env bash
# Copyright 2026 Reion Wong <reionwong@gmail.com>
# SPDX-License-Identifier: BSD-3-Clause
# Strict package qualification: fail if Cargo was not built using build-env.sh.
set -euo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
[[ ( $# = 1 || $# = 2 ) && "$1" = /* && "$1" != / ]] || { echo "Usage: $0 /absolute/staged/package [gles|vulkan]" >&2; exit 2; }
renderer=${2:-gles}
[[ "$renderer" = gles || "$renderer" = vulkan ]] || { echo "Invalid renderer build profile" >&2; exit 2; }
dest=$(realpath -e "$1")
[[ "$dest" != / ]]
source "$root/packaging/build-env.sh"
compositor="$dest/usr/bin/lawn-compositor"
helper="$dest/usr/libexec/lawn-compositor/cutefish-auth-helper"
for file in "$compositor" "$helper" "$dest/usr/bin/lawn-session"; do
    test -f "$file" && test -x "$file" && test ! -u "$file" && test ! -g "$file"
done
# These fixed absolute paths must exist in the compiled executable. Checking
# strings is a secondary sanity guard, not a substitute for VM startup.
for value in "$CUTEFISH_SHELL_DATA_DIR" "$LAWN_LOCALE_DIR" "$CUTEFISH_AUTH_HELPER" "$LAWN_PAM_SERVICE"; do
    LC_ALL=C grep -aFq "$value" "$compositor" || { echo "Release binary is missing package build setting: $value" >&2; exit 1; }
done
LC_ALL=C grep -aFq "$LAWN_PAM_SERVICE" "$helper"
python3 "$root/packaging/verify-renderer-profile.py" "$dest" "$renderer"
test -f "$dest/etc/pam.d/lawn-auth" && test ! -L "$dest/etc/pam.d/lawn-auth"
test "$(stat -c %a "$dest/etc/pam.d/lawn-auth")" = 644
test -f "$dest/usr/share/wayland-sessions/lawn.desktop"
bash "$root/packaging/validate-session-desktop.sh" "$dest/usr/share/wayland-sessions/lawn.desktop"
cmp "$root/packaging/lawn.desktop" "$dest/usr/share/wayland-sessions/lawn.desktop"
vulkan_desktop="$dest/usr/share/wayland-sessions/lawn-vulkan.desktop"
license="$dest/usr/share/licenses/lawn-compositor"
if [[ "$renderer" = vulkan ]]; then
    test -f "$vulkan_desktop" && test ! -L "$vulkan_desktop"
    cmp "$root/packaging/lawn-vulkan.desktop" "$vulkan_desktop"
    bash "$root/packaging/validate-session-desktop.sh" "$vulkan_desktop" vulkan
    python3 "$root/packaging/vulkan-notices.py" verify "$license"
    license_count=12
else
    test ! -e "$vulkan_desktop" && test ! -L "$vulkan_desktop"
    license_count=8
fi
for app in cutefish-overview.desktop cutefish-screenshot.desktop; do
    bash "$root/packaging/validate-private-desktop.sh" "$dest/usr/share/lawn-compositor/applications/$app"
done
test "$(find "$dest/usr/share/lawn-compositor/locale" -name cutefish-compositor.mo | wc -l)" = 23
test "$(find "$license" -name 'LICENSE*' -type f | wc -l)" = "$license_count"
cmp "$root/packaging/reference-assets.tsv" "$dest/usr/share/lawn-compositor/reference-assets.tsv"
cmp "$root/packaging/install-manifest.tsv" "$dest/usr/share/lawn-compositor/install-manifest.tsv"
for xml in "$root"/protocols/*.xml "$root/packaging/xwayland-shell-v1.xml"; do
    cmp "$xml" "$dest/usr/share/licenses/lawn-compositor/$(basename "$xml")"
done
test -f "$dest/usr/share/licenses/lawn-compositor/wlr-layer-shell-unstable-v1.xml"

(
    cd "$dest"
    sha256sum -c usr/share/lawn-compositor/package-files.sha256
)
# Verify compatibility command targets and exact scoped artwork symlinks.
test "$(readlink "$dest/usr/bin/lawn-displayctl")" = '../lib/lawn-compositor/bin/cutefish-displayctl'
test "$(readlink "$dest/usr/bin/lawn-screenshot")" = '../lib/lawn-compositor/bin/cutefish-screenshot'
for tone in dark light; do
    link="$dest/usr/share/lawn-compositor/shell/controlcenter/$tone/network-wired-symbolic.svg"
    test "$(readlink "$link")" = "../../menubar/$tone/network-wired-symbolic.svg"
    test -f "$link"
done
# Check no files in the C++ package's conflicting namespace were installed.
for path in usr/bin/cutefish-compositor usr/bin/cutefish-screenshot usr/bin/cutefish-displayctl usr/libexec/cutefish-auth-helper etc/pam.d/cutefish-auth usr/share/cutefish-compositor; do
    test ! -e "$dest/$path" && test ! -L "$dest/$path"
done
echo "PASS: package content, fixed build paths, catalogues and non-setuid helper; native VM still separately required"
