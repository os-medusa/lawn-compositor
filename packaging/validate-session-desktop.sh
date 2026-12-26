#!/usr/bin/env bash
# DesktopNames is used by display managers (including GDM/SDDM and the
# original Cutefish session), but desktop-file-validate only knows the
# application Desktop Entry specification. Check the actual session extension
# explicitly and validate all remaining standard fields with the normal tool.
set -euo pipefail
[[ $# = 1 || $# = 2 ]]
case "${2:-gles}" in
    gles) exec_line='Exec=/usr/bin/lawn-session' ;;
    vulkan)
        exec_line='Exec=/usr/bin/lawn-session --renderer=vulkan'
        grep -Fx 'Name=Lawn (Vulkan)' "$1"
        ;;
    *) exit 2 ;;
esac
grep -Fx 'DesktopNames=Lawn;Cutefish;' "$1"
grep -Fx "$exec_line" "$1"
grep -Fx 'TryExec=/usr/bin/lawn-session' "$1"
tmp=$(mktemp --suffix=.desktop)
trap 'rm -f -- "$tmp"' EXIT
sed '/^DesktopNames=/d' "$1" > "$tmp"
desktop-file-validate "$tmp"
