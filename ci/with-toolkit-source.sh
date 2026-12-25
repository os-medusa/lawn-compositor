#!/usr/bin/env bash
# Copyright 2026 Reion Wong <reionwong@gmail.com>
# SPDX-License-Identifier: BSD-3-Clause
# Replace the locked private Git source with an authenticated exact checkout.
# No credential is passed to Cargo or used by a dependency build script.
set -euo pipefail
revision=6e6d8d84eb244cd2f2b67abc627f556a378a10b1
: "${LAWN_TOOLKIT_CHECKOUT:?Set to a Git checkout containing the pinned Toolkit revision}"
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cd "$root"
actual=$(git -C "$LAWN_TOOLKIT_CHECKOUT" rev-parse "$revision^{commit}")
[[ "$actual" == "$revision" ]]
# git archive reads committed content, never local worktree edits or credentials.
# The Git object's checked hash is the authority for the private source.
if [[ -z "${LAWN_TOOLKIT_VENDOR:-}" ]]; then
    vendor=$(mktemp -d "${TMPDIR:-/tmp}/lawn-toolkit-source.XXXXXXXX")
    trap 'rm -rf -- "$vendor"' EXIT
mkdir -p "$vendor/lawn-toolkit"
git -C "$LAWN_TOOLKIT_CHECKOUT" archive "$revision" | tar -C "$vendor/lawn-toolkit" -xf -
cp -a "$vendor/lawn-toolkit/native/lawn-locale-icu" "$vendor/lawn-locale-icu"
python3 - "$vendor" <<'PY'
import hashlib
import json
import pathlib
import sys
root = pathlib.Path(sys.argv[1])
for package in root.iterdir():
    files = {
        p.relative_to(package).as_posix(): hashlib.sha256(p.read_bytes()).hexdigest()
        for p in package.rglob("*")
        if p.is_file()
    }
    (package / ".cargo-checksum.json").write_text(json.dumps({"files": files, "package": None}))
PY
else
    vendor=$LAWN_TOOLKIT_VENDOR
fi
if [[ "${1:-}" == "--validation-run" ]]; then
    export LAWN_TOOLKIT_VENDOR="$vendor"
    bash ci/validate-linux.sh
    exit
fi
cargo \
    --config 'source.toolkit.git="https://github.com/os-medusa/lawn-toolkit.git"' \
    --config "source.toolkit.rev=\"$revision\"" \
    --config 'source.toolkit.replace-with="toolkit-vendor"' \
    --config "source.toolkit-vendor.directory=\"$vendor\"" \
    "$@"
