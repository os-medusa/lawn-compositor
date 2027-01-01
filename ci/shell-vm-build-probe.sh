#!/usr/bin/env bash
# Internal helper for the disposable hosted qualification. No supplied ELF.
set -euo pipefail
[[ $# == 2 ]]
trial=$(realpath -e "$1")
evidence=$(realpath -e "$2")
mkdir "$trial/shell" "$trial/toolkit" "$trial/archives" "$trial/payload"
pin() {
    local dst=$1 url=$2 commit=$3 tree=$4
    git -C "$dst" init -q
    git -C "$dst" -c protocol.file.allow=never fetch --depth=1 --no-tags "$url" "$commit"
    git -C "$dst" checkout --detach FETCH_HEAD
    test "$(git -C "$dst" rev-parse HEAD)" = "$commit"
    test "$(git -C "$dst" rev-parse HEAD^{tree})" = "$tree"
    test -z "$(git -C "$dst" status --porcelain)"
}
pin "$trial/shell" https://github.com/os-medusa/lawn-shell.git ae9756d6d04f9a45f1e749d89d5dde781a2083de 8cb50efde76d25d266a623f5b2c9abe62e3d0aec
pin "$trial/toolkit" https://github.com/os-medusa/lawn-toolkit.git 6ba55a86d25c2b543159d9a282ab04f44f428304 2036176b6c3287fd3733d62b17f104908dd82785
cd "$trial/shell"
cp Cargo.lock "$trial/canonical.Cargo.lock"
python3 -B tests/hosted-content-probe/test_trace_checker.py -v
export CARGO_TARGET_DIR="$trial/target"
test ! -e "$CARGO_TARGET_DIR"
cargo +1.100.1 fetch --locked --target x86_64-unknown-linux-gnu
for crate in gpui-fast gpui-fast-linux gpui-fast-wgpu; do
    mapfile -t matches < <(find "${CARGO_HOME:-$HOME/.cargo}/registry/cache" -name "$crate-0.1.24.crate" -type f)
    [[ ${#matches[@]} == 1 ]]
    cp "${matches[0]}" "$trial/archives/"
done
python3 "$trial/toolkit/scripts/prepare-gpui-presentation.py" "$trial/overlay" --archives "$trial/archives"
cargo +1.100.1 --config "$trial/overlay/patch.toml" metadata --offline --format-version=1 --filter-platform x86_64-unknown-linux-gnu --no-default-features --features isolated-content-smoke > "$trial/metadata.json"
# Same lock/source-identity comparison as the pinned Shell smoke workflow.
python3 - "$trial/canonical.Cargo.lock" Cargo.lock "$trial/metadata.json" <<'PY'
import json, sys, tomllib
def packages(path):
    with open(path, "rb") as stream:
        rows = tomllib.load(stream)["package"]
        result = {(row["name"], row["version"]): row for row in rows}
        assert len(result) == len(rows)
        return result
old, new = map(packages, sys.argv[1:3])
assert old.keys() == new.keys()
changed = {key for key in old if old[key] != new[key]}
assert changed == {(n, "0.1.24") for n in ("gpui-fast", "gpui-fast-linux", "gpui-fast-wgpu")}
for key in changed:
    assert old[key]["source"].startswith("registry+") and "checksum" in old[key]
    assert new[key] == {k: v for k, v in old[key].items() if k not in ("source", "checksum")}
with open(sys.argv[3]) as f:
    graph = json.load(f)
nodes = {n["id"]: n for n in graph["resolve"]["nodes"]}
for pkg in graph["packages"]:
    features = nodes.get(pkg["id"], {}).get("features", [])
    if pkg["name"] == "lawn-shell":
        assert "isolated-content-smoke" in features and "dbus" not in features
    if pkg["name"] in ("gpui-fast-platform", "gpui-fast-linux"):
        assert "wayland" in features and "x11" not in features
print("PASS exact Shell overlay identity and feature graph")
PY
features=isolated-content-smoke
cargo +1.100.1 --config "$trial/overlay/patch.toml" build --locked --offline --no-default-features --features "$features" --bin lawn-shell
binary="$CARGO_TARGET_DIR/debug/lawn-shell"
test -x "$binary"
readelf -h "$binary" | tee "$evidence/shell-elf.txt"
sha256sum "$binary" > "$evidence/shell-control.sha256"
cargo +1.100.1 --config "$trial/overlay/patch.toml" test --locked --offline --no-default-features --features "$features" --bin lawn-shell
cargo +1.100.1 --config "$trial/overlay/patch.toml" test --locked --offline --no-default-features --features "$features" --lib notification::isolated_smoke_target::tests::only_explicit_private_socket_and_absent_bus_pass -- --exact | tee "$evidence/preflight.log"
grep -Fx 'running 1 test' "$evidence/preflight.log"
grep -E '^test result: ok[.] 1 passed; 0 failed; 0 ignored; 0 measured; [0-9]+ filtered out;' "$evidence/preflight.log"
# Exact control executable is not rebuilt after this comparison.
sha256sum -c "$evidence/shell-control.sha256"
env -i PATH=/usr/bin:/bin LC_ALL=C bash tests/hosted-content-probe/run.sh "$binary" tests/hosted-content-probe/check_trace.py "$evidence/sway"
sha256sum -c "$evidence/shell-control.sha256"
install -m 0755 "$binary" "$trial/payload/lawn-shell"
cmp "$binary" "$trial/payload/lawn-shell"
install -m 0644 tests/hosted-content-probe/check_trace.py "$trial/payload/check_trace.py"
{
    git rev-parse HEAD HEAD^{tree}
    sha256sum "$trial/canonical.Cargo.lock" Cargo.lock
    rustc +1.100.1 -Vv
} > "$evidence/shell-build-identity.txt"
