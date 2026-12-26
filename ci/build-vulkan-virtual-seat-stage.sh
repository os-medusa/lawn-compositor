#!/usr/bin/env bash
# SPDX-License-Identifier: BSD-3-Clause
# Manual virtual-seat test input only; no repository distribution or signing.
set -Eeuo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
: "${LAWN_VALIDATION_COMMIT:?expected exact selected source}"
: "${LAWN_TOOLKIT_CHECKOUT:?exact public Toolkit checkout}"
: "${LAWN_VM_STAGE_ARTIFACT:?fresh private stage artifact destination}"
[[ "$LAWN_VALIDATION_COMMIT" =~ ^[0-9a-f]{40}$ ]]
test "$(git rev-parse HEAD)" = "$LAWN_VALIDATION_COMMIT"
test "$(git -C "$LAWN_TOOLKIT_CHECKOUT" rev-parse HEAD)" = 6e6d8d84eb244cd2f2b67abc627f556a378a10b1
out=$(realpath -m "$LAWN_VM_STAGE_ARTIFACT")
mkdir -p "$out"
[[ -z $(find "$out" -mindepth 1 -maxdepth 1 -print -quit) ]]
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
mkdir "$scratch/stage"
printf '%s\n' "$LAWN_VALIDATION_COMMIT" > "$out/source-revision"
{
    printf 'source=%s\n' "$LAWN_VALIDATION_COMMIT"
    git -C "$LAWN_TOOLKIT_CHECKOUT" rev-parse HEAD HEAD^{tree}
    rustc --version --verbose
    cargo --version
    sha256sum Cargo.lock
    dpkg-query -W
} > "$out/build-inputs.txt"
# Exactly one release-only build, no duplicate full test suite. This is the
# same packaged source and defaults as the explicit opt-in package profile.
source packaging/build-env.sh
bash ci/with-toolkit-source.sh build --locked --release --features vulkan --bins
bins="${CARGO_TARGET_DIR:-target}/release"
bash packaging/stage-package.sh "$scratch/stage" "$bins" debian vulkan
bash packaging/verify-stage.sh "$scratch/stage" vulkan
cc -std=c11 -O2 -Wall -Wextra -Werror ci/vulkan-virtual-seat-capabilities.c -lvulkan -o "$out/lawn-vulkan-virtual-capabilities"
xml="$(pkg-config --variable=pkgdatadir wayland-protocols)/stable/xdg-shell/xdg-shell.xml"
layer_xml="$(realpath protocols/wlr-layer-shell-unstable-v1.xml)"
wayland-scanner client-header "$xml" "$scratch/xdg-shell-client-protocol.h"
wayland-scanner private-code "$xml" "$scratch/xdg-shell-protocol.c"
wayland-scanner client-header "$layer_xml" "$scratch/wlr-layer-shell-unstable-v1-client-protocol.h"
wayland-scanner private-code "$layer_xml" "$scratch/wlr-layer-shell-unstable-v1-protocol.c"
cc -std=c11 -O2 -Wall -Wextra -Werror -I"$scratch" ci/vulkan-shm-client.c "$scratch/xdg-shell-protocol.c" "$scratch/wlr-layer-shell-unstable-v1-protocol.c" $(pkg-config --cflags --libs wayland-client) -o "$out/lawn-vulkan-shm-client"
epoch=$(git show -s --format=%ct HEAD)
tar --sort=name --mtime="@$epoch" --owner=0 --group=0 --numeric-owner --format=posix \
    --pax-option=delete=atime,delete=ctime -C "$scratch/stage" -cf - etc usr \
    | gzip -n > "$out/lawn-stage.tar.gz"
(cd "$out" && sha256sum lawn-stage.tar.gz lawn-vulkan-virtual-capabilities lawn-vulkan-shm-client source-revision build-inputs.txt > SHA256SUMS)
python3 ci/verify-vm-archive.py "$out/lawn-stage.tar.gz" vulkan
(cd "$out" && sha256sum -c SHA256SUMS)
git diff --exit-code -- Cargo.lock
