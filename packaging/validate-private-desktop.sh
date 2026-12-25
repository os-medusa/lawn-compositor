#!/usr/bin/env bash
# Original Cutefish desktop IDs intentionally carry OnlyShowIn=Cutefish.
# desktop-file-validate's static desktop-name registry predates this desktop;
# check that exact extension and validate every remaining application field.
set -euo pipefail
test $# = 1
grep -Fx 'OnlyShowIn=Cutefish;' "$1"
tmp=$(mktemp --suffix=.desktop)
trap 'rm -f -- "$tmp"' EXIT
sed '/^OnlyShowIn=/d' "$1" > "$tmp"
desktop-file-validate "$tmp"
