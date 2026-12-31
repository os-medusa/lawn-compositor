#!/usr/bin/env bash
# Replace the locked Toolkit main Git source with its exact committed archive.
# No credential is passed to Cargo or used by a dependency build script.
set -euo pipefail
: "${LAWN_TOOLKIT_CHECKOUT:?Set to a Git checkout containing the pinned Toolkit revision}"
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cd "$root"
revision=$(python3 ci/toolkit-lock.py)
if [[ -n "${LAWN_TOOLKIT_REV:-}" && "$LAWN_TOOLKIT_REV" != "$revision" ]]; then
    echo 'LAWN_TOOLKIT_REV differs from the locked Toolkit main commit' >&2
    exit 1
fi
actual=$(git -C "$LAWN_TOOLKIT_CHECKOUT" rev-parse "$revision^{commit}")
[[ "$actual" == "$revision" ]]
# git archive reads committed content, never local worktree edits or credentials.
# The Git object's checked hash is the authority for the source.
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
    printf '%s\n' "$revision" > "$vendor/.toolkit-revision"
else
    vendor=$LAWN_TOOLKIT_VENDOR
    [[ -f "$vendor/.toolkit-revision" && "$(cat "$vendor/.toolkit-revision")" == "$revision" ]] || {
        echo 'Existing Toolkit vendor does not match Cargo.lock' >&2
        exit 1
    }
fi
if [[ "${1:-}" == "--validation-run" ]]; then
    export LAWN_TOOLKIT_VENDOR="$vendor"
    bash ci/validate-linux.sh
    exit
fi
cargo \
    --config 'source.toolkit.git="https://github.com/os-medusa/lawn-toolkit.git"' \
    --config 'source.toolkit.branch="main"' \
    --config 'source.toolkit.replace-with="toolkit-vendor"' \
    --config "source.toolkit-vendor.directory=\"$vendor\"" \
    "$@"
