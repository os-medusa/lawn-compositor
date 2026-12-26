#!/usr/bin/env bash
# SPDX-License-Identifier: BSD-3-Clause
# Additional actual source mesh fixtures after the one locked Cargo build.
set -Eeuo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
[[ $# -eq 2 ]] || { echo "usage: $0 exact-cargo-build-jsonl existing-reference-directory" >&2; exit 2; }
input=$(realpath "$1")
out=$(realpath "$2")
for name in genie.txt grid-deformed.rgba grid-rotated.rgba grid-genie.rgba; do [[ ! -e "$out/$name" ]]; done
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
export LIBGL_ALWAYS_SOFTWARE=1 EGL_PLATFORM=surfaceless
python3 ci/vulkan-genie-fixture.py "$input" "$scratch/genie-fixture" "$out/genie.txt"
${CC:-cc} -std=c11 -O2 -Wall -Wextra -Werror ci/vulkan-gles-grid-oracle.c $(pkg-config --cflags --libs egl glesv2) -o "$scratch/grid-oracle"
timeout 30s "$scratch/grid-oracle" src/render/shaders "$out/genie.txt" "$out"
# Record the combined reference set; all source frames regenerated in this job.
(cd "$out" && sha256sum -- *.rgba *-kernel.txt genie.txt > reference.sha256)
