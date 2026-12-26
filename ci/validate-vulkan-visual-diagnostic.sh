#!/usr/bin/env bash
# SPDX-License-Identifier: BSD-3-Clause
# Isolated branch-only diagnostic: actual dual-production GLES and Vulkan
# visual-effect comparisons under CPU Mesa/Vulkan. No native DRM claim.
set -Eeuo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
: "${LAWN_TOOLKIT_CHECKOUT:?Exact locked Toolkit checkout required}"
: "${LAWN_EVIDENCE_DIR:?Private evidence path required}"
evidence=$(realpath -m "$LAWN_EVIDENCE_DIR")
mkdir -p "$evidence"
[[ -z $(find "$evidence" -mindepth 1 -maxdepth 1 -print -quit) ]] || { echo "Qualification evidence directory must be fresh" >&2; exit 1; }
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
chmod 700 "$scratch"
mkdir -m700 "$scratch"/{home,runtime,config,cache,data,state}
mkdir -m700 "$evidence"/{gles-effects,vulkan-pixels}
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
# Only the four new dual-renderer tests; no duplicate ordinary or full
# feature qualification. Build the one actual integration test once.
export LAWN_VULKAN_EVIDENCE_DIR="$evidence/vulkan-pixels"
report format cargo fmt --check
bash ci/with-toolkit-source.sh test --locked --features vulkan --test vulkan_renderer --no-run --message-format=json > "$evidence/build.jsonl" 2> >(tee "$evidence/build.stderr" >&2)
python3 - "$evidence/build.jsonl" "$evidence/executable.json" <<'JSONPY'
import hashlib, json, pathlib, sys
found=[]
finished=False
for line in open(sys.argv[1]):
    try:
        m=json.loads(line)
    except json.JSONDecodeError:
        continue
    if m.get("reason")=="build-finished":
        assert m["success"]
        finished=True
    if m.get("reason")=="compiler-artifact" and m.get("executable") and m["target"]["name"]=="vulkan_renderer" and "test" in m["target"]["kind"] and m["profile"]["test"]:
        p=pathlib.Path(m["executable"]).resolve()
        assert p.is_file() and p.stat().st_mode&0o111
        found.append({"path":str(p),"sha256":hashlib.sha256(p.read_bytes()).hexdigest()})
assert finished and len(found)==1, found
pathlib.Path(sys.argv[2]).write_text(json.dumps(found[0],indent=2,sort_keys=True)+"\n")
JSONPY
render_test=$(python3 -c 'import json,sys;print(json.load(open(sys.argv[1]))["path"])' "$evidence/executable.json")
failure=0
report actual-dual-visual timeout --kill-after=5s 180s "$render_test" actual_vulkan_visual_ --nocapture --test-threads=1 || failure=1
grep -E 'test result: ok\. 4 passed; 0 failed; 0 ignored;' "$evidence/actual-dual-visual.log" || failure=1
no_validation_errors "$evidence/actual-dual-visual.log" || failure=1
# Independent byte/dimension checks always run, even on a test failure.
# The baseline guards against a silently omitted effect, raw images survive.
python3 - "$evidence/vulkan-pixels" "$evidence/visual-comparison.json" <<'PIXELPY' || failure=1
import hashlib,json,pathlib,sys
root=pathlib.Path(sys.argv[1])
rows=[]
for name,w,h in [
    ("reflective-shaped-glass",64,48),
    ("fractional-crop-turn2",96,72),
    ("fractional-crop-turn3",72,96),
    ("fractional-outline",96,72),
    ("joined-frost-items",64,48),
]:
    files=[root/f"gles-visual-{name}.rgba",root/f"vulkan-visual-{name}.rgba",root/f"gles-baseline-visual-{name}.rgba"]
    row={"name":name,"width":w,"height":h}
    missing=[f.name for f in files if not f.is_file()]
    if missing:
        row.update(missing=missing,pass_=False)
    else:
        source,actual,baseline=map(pathlib.Path.read_bytes,files)
        sizes=[len(source),len(actual),len(baseline)]
        row["bytes"]=sizes
        row["sha256"]=[hashlib.sha256(x).hexdigest() for x in (source,actual,baseline)]
        if sizes==[w*h*4]*3:
            delta=[abs(a-b) for a,b in zip(source,actual)]
            changed=sum(source[i:i+4]!=baseline[i:i+4] for i in range(0,len(source),4))
            row.update(max_delta=max(delta),channels_gt1=sum(d>1 for d in delta),source_changed_pixels=changed,pass_=max(delta)<=1 and changed>40)
        else:
            row["pass_"]=False
    rows.append(row)
report={"frames":rows,"pass":all(r["pass_"] for r in rows)}
data=json.dumps(report,indent=2,sort_keys=True)
pathlib.Path(sys.argv[2]).write_text(data+"\n")
print(data)
sys.exit(0 if report["pass"] else 1)
PIXELPY
exit "$failure"
