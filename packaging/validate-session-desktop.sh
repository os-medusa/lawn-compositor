#!/usr/bin/env bash
# DesktopNames is used by display managers (including GDM/SDDM and the
# original Cutefish session), but desktop-file-validate only knows the
# application Desktop Entry specification. Check the actual session extension
# explicitly and validate all remaining standard fields with the normal tool.
set -euo pipefail
test $# = 1
grep -Fx 'DesktopNames=Lawn;Cutefish;' "$1"
grep -Fx 'Exec=/usr/bin/lawn-session' "$1"
grep -Fx 'TryExec=/usr/bin/lawn-session' "$1"
tmp=$(mktemp --suffix=.desktop)
trap 'rm -f -- "$tmp"' EXIT
sed '/^DesktopNames=/d' "$1" > "$tmp"
desktop-file-validate "$tmp"
