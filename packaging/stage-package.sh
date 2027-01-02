#!/usr/bin/env bash
# Stage a real package tree, never install into the running host.
set -euo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
if [[ $# != 3 && $# != 4 ]]; then
    echo "Usage: $0 /absolute/empty/DESTDIR /path/to/cargo/release arch|debian|fedora [gles|vulkan]" >&2
    exit 2
fi
dest=$1
bins=$2
profile=$3
renderer=${4:-gles}
[[ "$renderer" = gles || "$renderer" = vulkan ]] || { echo "Invalid renderer build profile" >&2; exit 2; }
[[ "$dest" = /* && "$dest" != / && -n "$dest" ]] || { echo "Explicit non-root absolute DESTDIR required" >&2; exit 2; }
case "$profile" in
    debian) pam_source=cutefish-auth ;;
    arch|fedora) pam_source=cutefish-auth-fedora ;;
    *) echo "Choose the distribution PAM profile explicitly" >&2; exit 2 ;;
esac
test ! -L "$dest"
mkdir -p "$dest"
dest=$(realpath -e "$dest")
if [[ "$dest" = / || -n "$(find "$dest" -mindepth 1 -maxdepth 1 -print -quit)" ]]; then
    echo "DESTDIR must be an empty staging directory, not an installed system" >&2
    exit 2
fi
bins=$(realpath -e "$bins")
for name in compositor lawn-session cutefish-auth-helper cutefish-displayctl cutefish-screenshot; do
    test -f "$bins/$name" && test -x "$bins/$name" || { echo "Missing built executable $name" >&2; exit 1; }
done
command -v msgfmt >/dev/null
command -v desktop-file-validate >/dev/null
python3 "$root/packaging/verify-source-assets.py"
# Private resources/apps are isolated from the installed C++ Cutefish package.
# The session prepends this private XDG data/bin directory so original desktop
# IDs/commands resolve to the Lawn-compatible copies inside this session only.
install -Dm755 "$bins/compositor" "$dest/usr/bin/compositor"
# Keep the old command as an alias to the same installed ELF, not a second bin.
ln -s compositor "$dest/usr/bin/lawn-compositor"
install -Dm755 "$bins/lawn-session" "$dest/usr/bin/lawn-session"
install -Dm755 "$bins/cutefish-auth-helper" "$dest/usr/libexec/lawn-compositor/cutefish-auth-helper"
install -Dm755 "$bins/cutefish-displayctl" "$dest/usr/lib/lawn-compositor/bin/cutefish-displayctl"
install -Dm755 "$bins/cutefish-screenshot" "$dest/usr/lib/lawn-compositor/bin/cutefish-screenshot"
ln -s ../lib/lawn-compositor/bin/cutefish-displayctl "$dest/usr/bin/lawn-displayctl"
ln -s ../lib/lawn-compositor/bin/cutefish-screenshot "$dest/usr/bin/lawn-screenshot"
install -Dm644 "$root/data/$pam_source" "$dest/etc/pam.d/lawn-auth"
install -Dm644 "$root/packaging/lawn.desktop" "$dest/usr/share/wayland-sessions/lawn.desktop"
bash "$root/packaging/validate-session-desktop.sh" "$dest/usr/share/wayland-sessions/lawn.desktop"
if [[ "$renderer" = vulkan ]]; then
    install -Dm644 "$root/packaging/lawn-vulkan.desktop" "$dest/usr/share/wayland-sessions/lawn-vulkan.desktop"
    bash "$root/packaging/validate-session-desktop.sh" "$dest/usr/share/wayland-sessions/lawn-vulkan.desktop" vulkan
fi
share="$dest/usr/share/lawn-compositor"
mkdir -p "$share"
cp -a "$root/data/shell" "$share/"
find "$share/shell" -type d -exec chmod 755 {} +
find "$share/shell" -type f -exec chmod 644 {} +
mkdir -p "$share/applications"
# msgfmt's desktop mode expects LINGUAS. Generate it in a private temporary
# directory from the verified original catalogues, leaving po/ unchanged.
po_tmp=$(mktemp -d)
trap 'rm -rf -- "$po_tmp"' EXIT
for po_file in "$root"/po/*.po; do
    ln -s "$po_file" "$po_tmp/$(basename "$po_file")"
    printf '%s ' "$(basename "$po_file" .po)" >> "$po_tmp/LINGUAS"
done
printf '\n' >> "$po_tmp/LINGUAS"
for file in cutefish-overview.desktop cutefish-screenshot.desktop; do
    msgfmt --desktop --template="$root/data/$file" -d "$po_tmp" -o "$share/applications/$file"
    chmod 644 "$share/applications/$file"
    bash "$root/packaging/validate-private-desktop.sh" "$share/applications/$file"
done
count=0
for file in "$root"/po/*.po; do
    locale=$(basename "$file" .po)
    target="$share/locale/$locale/LC_MESSAGES/cutefish-compositor.mo"
    mkdir -p "$(dirname "$target")"
    msgfmt --check-format -o "$target" "$file"
    chmod 644 "$target"
    count=$((count+1))
done
test "$count" = 23
license="$dest/usr/share/licenses/lawn-compositor"
mkdir -p "$license"
for file in "$root"/LICENSE "$root"/LICENSE.*; do
    install -m644 "$file" "$license/"
done
if [[ "$renderer" = vulkan ]]; then
    python3 "$root/packaging/vulkan-notices.py" stage "$license"
fi
# Preserve all vendored protocol XML notices, including wlr-layer-shell
# and wlr-data-control, rather than silently selecting just older protocols.
for xml in "$root"/protocols/*.xml; do
    install -m644 "$xml" "$license/"
done
# Exact Xwayland-shell source XML copied from locked wayland-protocols 0.32.8,
# the dependency actually generating the Rust wire protocol (not a newer
# distro protocol edition), retaining its license header.
install -m644 "$root/packaging/xwayland-shell-v1.xml" "$license/"
install -m644 "$root/packaging/reference-assets.tsv" "$share/reference-assets.tsv"
install -m644 "$root/packaging/install-manifest.tsv" "$share/install-manifest.tsv"
# A real staging operation is not proof of native startup; CI separately runs
# strict binary build-path checks and virtual/physical device qualification.
(
    cd "$dest"
    find . -type f -print0 | LC_ALL=C sort -z | xargs -0 sha256sum
) > "$po_tmp/package-files.sha256"
install -m644 "$po_tmp/package-files.sha256" "$share/package-files.sha256"
echo "Staged Lawn files, 23 compiled catalogs and original licenses into $dest"
