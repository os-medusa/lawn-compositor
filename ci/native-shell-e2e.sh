#!/usr/bin/env bash
# Isolated GPUI client/compositor source integration. The upstream client's
# exact hashed test-only fixture is reused, not rewritten or installed.
set -euo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
usage() {
    echo "Usage: $0 panel|dock [--check-inputs]" >&2
    exit 2
}
[[ $# = 1 || ( $# = 2 && $2 = --check-inputs ) ]] || usage
component=$1
case "$component" in
    panel)
        client_rev=f88f307fd1ea2799f368b933fccc700be277fa67
        client_tree=ee6af7051131c5b615cef3afb95de1f0bc04d7be
        framework_rev=874c104ccbfc2cdab816f8f2e1f47320b2c952ab
        patch_sha=4ed1c04413fc2c833a6652056f62c64eedcc2bc605f48b230adf03f9b850c3c8
        tests_sha=16b8f9964c0badec81a5551488e32a8df41318521b1a2d2809450076ea05a68d
        test_timeout=120s
        ;;
    dock)
        client_rev=7ea0aaed56a070ff68ceda13ca33216fafb4884b
        client_tree=e7fd6dd1940075e42c12344558d90625c66aa38c
        framework_rev=65c0f0d0b60c8a990d07ce1803e318060ead1ae1
        patch_sha=e1a94fb5834b87972282c5d989087f5a799452fa9fff5f728f75de550b708c0e
        tests_sha=05434624a9add52f104d6009e87ae1d562ad18b3911d518caf61cab7c47b0358
        test_timeout=180s
        ;;
    *) usage ;;
esac
client_toolkit_rev=05facb22b33c24c1bb4f5f166d25b420b448a989
compositor_toolkit_rev=6e6d8d84eb244cd2f2b67abc627f556a378a10b1
compositor_toolkit_tree=5832c79c7e534a72a787861ed41cee32886835b0
: "${LAWN_CLIENT_SOURCE:?Provide an exact clean, disposable client checkout}"
: "${LAWN_COMPOSITOR_REV:?Provide the exact compositor commit under test}"
: "${LAWN_TOOLKIT_CHECKOUT:?Provide the exact pinned compositor Toolkit checkout}"
client=$(realpath -e "$LAWN_CLIENT_SOURCE")
export LAWN_TOOLKIT_CHECKOUT=$(realpath -e "$LAWN_TOOLKIT_CHECKOUT")
fixture=$client/ci/native-e2e
patch=actual-$component-subprocess.patch
[[ "$LAWN_COMPOSITOR_REV" =~ ^[0-9a-f]{40}$ ]]
[[ "$(git -C "$root" rev-parse HEAD)" = "$LAWN_COMPOSITOR_REV" ]]
[[ "$(git -C "$client" rev-parse HEAD)" = "$client_rev" ]]
[[ "$(git -C "$client" rev-parse 'HEAD^{tree}')" = "$client_tree" ]]
[[ "$(git -C "$LAWN_TOOLKIT_CHECKOUT" rev-parse HEAD)" = "$compositor_toolkit_rev" ]]
[[ "$(git -C "$LAWN_TOOLKIT_CHECKOUT" rev-parse 'HEAD^{tree}')" = "$compositor_toolkit_tree" ]]
for checkout in "$root" "$client" "$LAWN_TOOLKIT_CHECKOUT"; do
    [[ -z "$(git -C "$checkout" status --porcelain)" ]] || {
        echo "Refusing changed checkout: $checkout" >&2; exit 1;
    }
done
(
    cd "$fixture"
    sha256sum --strict -c patches.sha256
    printf '%s  %s\n%s  %s\n' "$patch_sha" "$patch" "$tests_sha" tests.txt | sha256sum --strict -c -
)
# Earlier client fixture runs also applied two production compatibility fixes.
# They are already on compositor main. Apply only the subprocess test patch;
# refuse mismatched source rather than translating or dropping any tests.
git -C "$root" apply --check "$fixture/$patch"
echo "PASS: exact $component fixture applies to $LAWN_COMPOSITOR_REV"
if [[ ${2:-} = --check-inputs ]]; then exit 0; fi

# This runner deliberately drops the test process's UID/capabilities. Never
# use it in a host desktop or against installed binaries. Independent fresh
# jobs use their own compositor copy and no real system/session bus or /dev/dri.
[[ ${LAWN_DISPOSABLE_E2E_NAMESPACE:-0} = 1 && $(id -u) = 0 ]] || {
    echo "Run tests only inside a fresh disposable root-owned CI container" >&2; exit 1;
}
[[ ! -e /dev/dri && -z "${WAYLAND_DISPLAY:-}${DISPLAY:-}${DBUS_SESSION_BUS_ADDRESS:-}${DBUS_SYSTEM_BUS_ADDRESS:-}" ]]
: "${EVIDENCE_DIR:?Provide an empty evidence directory outside the checkouts}"
mkdir -p "$EVIDENCE_DIR"
evidence=$(realpath -e "$EVIDENCE_DIR")
[[ -z "$(find "$evidence" -mindepth 1 -maxdepth 1 -print -quit)" ]]
for checkout in "$root" "$client" "$LAWN_TOOLKIT_CHECKOUT"; do
    [[ "$evidence/" != "$checkout/"* ]]
done
# Dependencies are the two explicit checkouts already used by the client CI.
# Not interchangeable with the compositor's own older native-only Toolkit.
[[ "$(git -C "$client/deps/lawn-toolkit" rev-parse HEAD)" = "$client_toolkit_rev" ]]
[[ "$(git -C "$client/deps/lawn-framework" rev-parse HEAD)" = "$framework_rev" ]]
(
    printf 'Client: %s %s\nClient Toolkit: %s\nClient Framework: %s\n' "$component" "$client_rev" "$client_toolkit_rev" "$framework_rev"
    printf 'Compositor: %s\nCompositor Toolkit: %s\n' "$LAWN_COMPOSITOR_REV" "$compositor_toolkit_rev"
    printf 'Applied test-only patch: %s %s\n' "$patch_sha" "$patch"
    printf 'Exact test list: %s\n' "$tests_sha"
    rustc --version --verbose
    cargo --version
) > "$evidence/inputs.txt"
cp "$fixture/tests.txt" "$evidence/expected-tests.txt"

git -C "$root" apply "$fixture/$patch"
git -C "$root" diff --exit-code HEAD -- Cargo.toml Cargo.lock
(
    cd "$client"
    bash scripts/prepare-deps.sh
    cargo build --locked --release --bin "lawn-$component" --target-dir "$client/target"
    git diff --exit-code HEAD -- .
) 2>&1 | tee "$evidence/client-build.log"
client_bin="$client/target/release/lawn-$component"
[[ -x "$client_bin" ]]
(
    cd "$root"
    bash ci/with-toolkit-source.sh test --locked --lib --no-run --message-format=json
) 2> >(tee "$evidence/compositor-build.stderr" >&2) | tee "$evidence/compositor-build.jsonl"
# Same artifact selection and exact tests as the pinned client harnesses.
compositor_test=$(python3 - "$evidence/compositor-build.jsonl" <<'PY'
import json
import sys
artifacts = []
for line in open(sys.argv[1]):
    try:
        m = json.loads(line)
    except json.JSONDecodeError:
        continue
    if (m.get('reason') == 'compiler-artifact'
            and m.get('target', {}).get('name') == 'lawn_compositor'
            and m.get('profile', {}).get('test') and m.get('executable')):
        artifacts.append(m['executable'])
assert len(artifacts) == 1, artifacts
print(artifacts[0])
PY
)
[[ -x "$compositor_test" ]]
icd=$(find /usr/share/vulkan/icd.d -maxdepth 1 -name 'lvp_icd*.json' -print -quit)
[[ -n "$icd" && -f "$icd" ]]
grep -F vulkan_lvp "$icd"
sha256sum "$client_bin" "$compositor_test" "$icd" >> "$evidence/inputs.txt"
private=$(mktemp -d)
trap 'rm -rf -- "$private"' EXIT
mkdir -m 700 "$private"/{home,run,config,cache,data,state}
chown -R 65534:65534 "$private"
component_upper=${component^^}
runner=(setpriv --reuid=65534 --regid=65534 --clear-groups --bounding-set=-all
    --inh-caps=-all --ambient-caps=-all --no-new-privs env -i
    PATH=/usr/bin:/bin "TMPDIR=$private" "HOME=$private/home" "XDG_RUNTIME_DIR=$private/run"
    "XDG_CONFIG_HOME=$private/config" "XDG_CACHE_HOME=$private/cache"
    "XDG_DATA_HOME=$private/data" "XDG_STATE_HOME=$private/state" LANG=C.UTF-8
    "DBUS_SESSION_BUS_ADDRESS=unix:path=$private/run/no-session-bus"
    "DBUS_SYSTEM_BUS_ADDRESS=unix:path=$private/run/no-system-bus"
    LIBGL_ALWAYS_SOFTWARE=1 EGL_PLATFORM=surfaceless WGPU_BACKEND=vulkan
    "VK_DRIVER_FILES=$icd" "VK_ICD_FILENAMES=$icd"
    "LAWN_${component_upper}_E2E_BIN=$client_bin" "LAWN_${component_upper}_E2E_ICD=$icd")
if [[ "$component" = dock ]]; then runner+=(WAYLAND_DEBUG=server); fi
"${runner[@]}" "$compositor_test" --list > "$evidence/test-list.txt"
while read -r mode name; do
    [[ "$name" =~ ^[[:alnum:]_]+(::[[:alnum:]_]+)*$ ]]
    grep -Fx "$name: test" "$evidence/test-list.txt"
    extra=()
    case "$mode" in
        normal) ;;
        ignored) extra+=(--ignored) ;;
        *) echo "Invalid fixture mode: $mode" >&2; exit 1 ;;
    esac
    log="$evidence/${name##*::}.log"
    timeout --kill-after=10s "$test_timeout" "${runner[@]}" "$compositor_test" --exact "$name" --nocapture "${extra[@]}" 2>&1 | tee "$log"
    grep -F 'test result: ok. 1 passed; 0 failed;' "$log"
done < "$fixture/tests.txt"
git -C "$root" diff --exit-code HEAD -- Cargo.toml Cargo.lock
echo "PASS: exact production $component binary and actual supervised compositor IPC fixture"
# Preserve the exact release executable that passed all fixture tests for
# the disposable guest. No published distro package or dependency install.
: "${RC_STAGE_DIR:?Provide a fresh internal VM component artifact directory}"
mkdir -p "$RC_STAGE_DIR"
[[ -z "$(find "$RC_STAGE_DIR" -mindepth 1 -maxdepth 1 -print -quit)" ]]
install -m755 "$client_bin" "$RC_STAGE_DIR/lawn-$component"
printf '%s\n%s\n' "$LAWN_COMPOSITOR_REV" "$client_rev" > "$RC_STAGE_DIR/source.txt"
(
    cd "$RC_STAGE_DIR"
    sha256sum "lawn-$component" > SHA256SUMS
)
