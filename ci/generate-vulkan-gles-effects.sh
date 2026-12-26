#!/usr/bin/env bash
# SPDX-License-Identifier: BSD-3-Clause
# The actual compositor GLSL + source GaussianKernel, rendered by Mesa GLES.
# No retained golden image or duplicate CPU blur computation in this lane.
set -Eeuo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
[[ $# -eq 1 ]] || { echo "usage: $0 empty-output-directory" >&2; exit 2; }
out=$(realpath -m "$1")
mkdir -p "$out"
[[ -z $(find "$out" -mindepth 1 -maxdepth 1 -print -quit) ]]
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
export LIBGL_ALWAYS_SOFTWARE=1 EGL_PLATFORM=surfaceless
# Explicit pkg-config toolchain in private SDK or installed signed CI env.
for shader_case in effects nested prefix frost raster-tint source-stack mipmap mipmap-order mipmap-fractional; do
 ${CC:-cc} -std=c11 -O2 -Wall -Wextra -Werror "ci/vulkan-gles-$shader_case-oracle.c" $(pkg-config --cflags --libs egl glesv2) -lm -o "$scratch/$shader_case"
done
for kernel_case in shadow prefix frost; do
 python3 ci/vulkan-gaussian-fixture.py "$kernel_case" > "$out/$kernel_case-kernel.txt"
done
timeout 30s "$scratch/effects" src/render/shaders "$out/shadow-kernel.txt" "$out"
timeout 30s "$scratch/nested" src/render/shaders "$out"
timeout 30s "$scratch/prefix" src/render/shaders "$out/prefix-kernel.txt" "$out"
timeout 30s "$scratch/frost" src/render/shaders "$out/frost-kernel.txt" "$out"
timeout 30s "$scratch/raster-tint" src/render/shaders "$out"
timeout 30s "$scratch/source-stack" src/render/shaders "$out/prefix-kernel.txt" "$out"
timeout 30s "$scratch/mipmap" src/render/shaders "$out"
timeout 30s "$scratch/mipmap-order" src/render/shaders "$out"
timeout 30s "$scratch/mipmap-fractional" src/render/shaders "$out"
# Keep the actual source oracle outputs and generator receipts in CI artifact.
(cd "$out" && sha256sum -- *.rgba *-kernel.txt > reference.sha256)
