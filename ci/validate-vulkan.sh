#!/usr/bin/env bash
# SPDX-License-Identifier: BSD-3-Clause
# Optional production Vulkan offscreen feature qualification in a fresh container.
# This is not native DRM, a physical-GPU test, or ordinary-window/effects parity.
set -Eeuo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
: "${LAWN_TOOLKIT_CHECKOUT:?Exact locked Toolkit checkout required}"
: "${LAWN_EVIDENCE_DIR:?Private evidence path required}"
evidence=$(realpath -m "$LAWN_EVIDENCE_DIR")
mkdir -p "$evidence"
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
chmod 700 "$scratch"
mkdir -m700 "$scratch"/{home,runtime,config,cache,data,state,pixels}
# Preserve the explicitly installed locked build toolchain and cache while
# all runtime tests get a fresh home and XDG state.
export RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}" CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}"
export HOME="$scratch/home" XDG_RUNTIME_DIR="$scratch/runtime" XDG_CONFIG_HOME="$scratch/config"
export XDG_CACHE_HOME="$scratch/cache" XDG_DATA_HOME="$scratch/data" XDG_STATE_HOME="$scratch/state"
# No ambient desktop/service/device. No implicit ICD selection.
unset DISPLAY WAYLAND_DISPLAY WAYLAND_SOCKET XAUTHORITY DBUS_SESSION_BUS_ADDRESS CUTEFISH_TEST_DRM_DEVICE
export DBUS_SYSTEM_BUS_ADDRESS="unix:path=$scratch/runtime/no-system-bus"
export LIBGL_ALWAYS_SOFTWARE=1 EGL_PLATFORM=surfaceless RUST_TEST_THREADS=1
shopt -s nullglob
icds=(/usr/share/vulkan/icd.d/lvp_icd*.json)
[[ ${#icds[@]} -eq 1 ]]
icd=$(realpath "${icds[0]}")
grep -F vulkan_lvp "$icd"
export VK_DRIVER_FILES="$icd" VK_ICD_FILENAMES="$icd"
export VK_LAYER_PATH=/usr/share/vulkan/explicit_layer.d
export VK_LAYER_SETTINGS_PATH="$(realpath ci/vulkan-validation-settings.txt)"
export VK_INSTANCE_LAYERS=VK_LAYER_KHRONOS_validation
for tool in cc glslangValidator spirv-val spirv-dis wayland-scanner python3; do command -v "$tool"; done
{
 git rev-parse HEAD
 rustc --version --verbose
 cargo --version
 sha256sum Cargo.lock "$icd" "$VK_LAYER_SETTINGS_PATH"
 git -C "$LAWN_TOOLKIT_CHECKOUT" rev-parse 6e6d8d84eb244cd2f2b67abc627f556a378a10b1^{tree}
 dpkg-query -W libvulkan1 libvulkan-dev mesa-vulkan-drivers vulkan-validationlayers glslang-tools spirv-tools libwayland-dev wayland-protocols
 glslangValidator --version
 spirv-val --version
} > "$evidence/build-inputs.txt"
report(){ local name=$1;shift; "$@" 2>&1 | tee "$evidence/$name.log"; }
no_validation_errors(){
 if grep -Ei 'Validation Error:|VALIDATION_ERROR:|VUID-|SYNC-HAZARD' "$1"; then
  echo "Unexpected Vulkan validation error in $1" >&2; return 1
 fi
}
# The canary proves layer-owned error logging even without an app messenger.
# Its known VUID lives in its own negative log, never the renderer test logs.
cc -std=c11 -O2 -Wall -Wextra -Werror ci/vulkan-validation-canary.c -lvulkan -o "$scratch/validation-canary"
report validation-canary timeout 20s "$scratch/validation-canary"
grep -F 'VUID-VkBufferCreateInfo-size-00912' "$evidence/validation-canary.log"
grep -F 'EXPECTED_LOGGER_CANARY_COMPLETE' "$evidence/validation-canary.log"
cc -std=c11 -O2 -Wall -Wextra -Werror ci/vulkan-capabilities.c -lvulkan -o "$scratch/vulkan-capabilities"
report device-capabilities timeout 30s "$scratch/vulkan-capabilities"
grep -F 'CAPABILITIES_PASS real isolated CPU Vulkan; no KMS qualification' "$evidence/device-capabilities.log"
grep -Fx 'VALIDATION_ERRORS 0' "$evidence/device-capabilities.log"
no_validation_errors "$evidence/device-capabilities.log"
# Regenerate the actual checked-in source shaders and validate reflected SPIR-V.
report shader-check python3 ci/compile-vulkan-shaders.py --check
# Real canonical GLES source shader oracle, not CPU approximate output.
cc -std=c11 -O2 -Wall -Wextra -Werror ci/vulkan-gles-oracle.c $(pkg-config --cflags --libs egl glesv2) -o "$scratch/gles-oracle"
report gles-oracle timeout 25s "$scratch/gles-oracle" src/render/shaders "$evidence/gles-source-sdr.rgba"
test "$(stat -c%s "$evidence/gles-source-sdr.rgba")" -eq 3072
export LAWN_VULKAN_GLES_ORACLE="$evidence/gles-source-sdr.rgba"
export LAWN_VULKAN_EVIDENCE_DIR="$scratch/pixels"
report format cargo fmt --check
# One locked source compile, explicit artifacts rather than guessing a binary
# or rebuilding shared Rust dependencies once per test. Integration tests
# cause Cargo to build the actual compositor bin too.
bash ci/with-toolkit-source.sh test --locked --features vulkan --lib --test vulkan_renderer --test layer_shell_protocol --no-run --message-format=json  > "$evidence/build.jsonl" 2> >(tee "$evidence/build.stderr" >&2)
python3 - "$evidence/build.jsonl" "$scratch/executables.json" <<'PY'
import hashlib,json,pathlib,sys
wanted={"lawn_compositor":("lib",True),"vulkan_renderer":("test",True),"layer_shell_protocol":("test",True),"lawn-compositor":("bin",False)}
found={}
for line in open(sys.argv[1]):
 try:m=json.loads(line)
 except json.JSONDecodeError:continue
 if m.get("reason")=="build-finished":assert m["success"]
 if m.get("reason")!="compiler-artifact" or not m.get("executable"):continue
 t=m["target"];name=t["name"]
 if name in wanted and wanted[name][0] in t["kind"] and m["profile"]["test"]==wanted[name][1]:
  assert name not in found,name
  p=pathlib.Path(m["executable"]).resolve()
  assert p.is_file() and p.stat().st_mode&0o111
  found[name]={"path":str(p),"sha256":hashlib.sha256(p.read_bytes()).hexdigest()}
assert set(found)==set(wanted),found
pathlib.Path(sys.argv[2]).write_text(json.dumps(found,sort_keys=True,indent=2)+"\n")
print(json.dumps(found,sort_keys=True,indent=2))
PY
cp "$scratch/executables.json" "$evidence/executables.json"
artifact(){ python3 - "$scratch/executables.json" "$1" <<'PY'
import json,sys
print(json.load(open(sys.argv[1]))[sys.argv[2]]["path"])
PY
}
libtest=$(artifact lawn_compositor)
render_test=$(artifact vulkan_renderer)
layer_test=$(artifact layer_shell_protocol)
compositor=$(artifact lawn-compositor)
run_tests(){
 local name=$1 binary=$2; shift 2
 report "$name" timeout --kill-after=5s 120s "$binary" "$@" --nocapture --test-threads=1
 grep -E 'test result: ok\. [1-9][0-9]* passed; 0 failed;' "$evidence/$name.log"
 no_validation_errors "$evidence/$name.log"
}
# Explicit ignored hardware-free Vulkan fixtures only. Never run all ignored
# (physical DRM/GBM tests are outside this lane). Require nonempty matches.
run_tests renderer-real "$render_test"
python3 ci/compare-vulkan-gles.py "$evidence/gles-source-sdr.rgba" "$scratch/pixels/vulkan-source-sdr.rgba" | tee "$evidence/source-pixel-compare.log"
cp "$scratch/pixels/vulkan-source-sdr.rgba" "$scratch/pixels/vulkan-source-sdr.png" "$evidence/"
run_tests headless-actual-gpu-credit-gate "$libtest" backend::headless::headless_backend::tests::actual_render_hook_gates_virtual_frame_credit_and_never_falls_back --exact
run_tests headless-real-shm-scene "$libtest" backend::headless::vulkan_headless::tests::headless_runtime_paints_real_applied_shm_scene_pixels --ignored --exact
run_tests headless-real-layer-wire "$layer_test" actual_headless_vulkan_layer_client_frame_callback --ignored --exact
run_tests interop-dmabuf-policy "$libtest" render::vulkan_dmabuf::tests::
run_tests interop-syncfd-policy "$libtest" render::vulkan_sync_fd::tests::
run_tests interop-real-non-native-device "$libtest" render::vulkan_dmabuf::tests::offscreen_device_never_matches_unrelated_drm_fd --ignored --exact
run_tests interop-real-no-native-sync-fd "$libtest" render::vulkan_sync_fd::tests::offscreen_device_cannot_be_a_native_sync_fd_owner --ignored --exact
# Real named production entry: compile a deterministic independent Wayland
# SHM client; ordinary layer role is the currently supported source path.
# Do not conflate this with decorated XDG windows, native KMS, glass, etc.
xml="$(pkg-config --variable=pkgdatadir wayland-protocols)/stable/xdg-shell/xdg-shell.xml"
test -f "$xml"
layer_xml=protocols/wlr-layer-shell-unstable-v1.xml
wayland-scanner client-header "$xml" "$scratch/xdg-shell-client-protocol.h"
wayland-scanner private-code "$xml" "$scratch/xdg-shell-protocol.c"
wayland-scanner client-header "$layer_xml" "$scratch/wlr-layer-shell-unstable-v1-client-protocol.h"
wayland-scanner private-code "$layer_xml" "$scratch/wlr-layer-shell-unstable-v1-protocol.c"
cc -std=c11 -O2 -Wall -Wextra -Werror -I"$scratch" ci/vulkan-shm-client.c "$scratch/xdg-shell-protocol.c" "$scratch/wlr-layer-shell-unstable-v1-protocol.c" $(pkg-config --cflags --libs wayland-client) -o "$scratch/shm-client"
report layer-trace-self-test python3 ci/vulkan-layer-trace.py --self-test
# Hosted container runs root for package install/build only. Give the
# ordinary private test user its own output directory and executable copy,
# not credentials, device access, process capabilities or host sockets.
entry_tmp=$(mktemp -d)
trap 'rm -rf -- "$scratch" "$entry_tmp"' EXIT
chmod 755 "$entry_tmp"
install -m755 "$scratch/shm-client" "$entry_tmp/shm-client"
install -m755 "$compositor" "$entry_tmp/lawn-compositor"
install -d -m700 -o65534 -g65534 "$evidence/entry"
report actual-production-entry setpriv --reuid=65534 --regid=65534 --clear-groups --bounding-set=-all --inh-caps=-all --ambient-caps=-all --no-new-privs  env -i PATH=/usr/bin:/bin LANG=C.UTF-8 python3 ci/vulkan-entry.py "$entry_tmp/lawn-compositor" "$entry_tmp/shm-client"  --role layer --icd "$icd" --layer-path "$VK_LAYER_PATH" --validation-settings "$VK_LAYER_SETTINGS_PATH" --evidence-dir "$evidence/entry"
grep -F 'PASS real Vulkan named entrypoint, actual configured layer SHM buffer frame, graceful retirement' "$evidence/actual-production-entry.log"
no_validation_errors "$evidence/entry/production-entry.log"
git diff --exit-code -- Cargo.lock
printf '%s\n' 'PASS explicit real Vulkan OFFSCREEN qualification; native KMS, GPU power, physical presentation and full desktop effects are not qualified.'
