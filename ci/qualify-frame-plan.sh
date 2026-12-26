#!/usr/bin/env bash
# SPDX-License-Identifier: BSD-3-Clause
# Explicit Stage2 software evidence, not the ordinary default build or RC VM.
# No host GPU, physical KMS, battery or wattage test is represented here.
set -Eeuo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
: "${LAWN_TOOLKIT_CHECKOUT:?Exact pinned Toolkit checkout}"
: "${LAWN_EXACT_SOURCE_SHA:?Immutable integrated candidate commit SHA}"
: "${LAWN_EVIDENCE_DIR:?Fresh evidence directory outside the source checkout}"
[[ "$LAWN_EXACT_SOURCE_SHA" =~ ^[0-9a-f]{40}$ ]]
test "$(git rev-parse HEAD)" = "$LAWN_EXACT_SOURCE_SHA"
test -z "$(git status --porcelain --untracked-files=no)"
evidence=$(realpath -m "$LAWN_EVIDENCE_DIR")
case "$evidence/" in "$PWD/"*) echo 'Use evidence outside source checkout' >&2; exit 2;; esac
mkdir -p "$evidence"
test -z "$(find "$evidence" -mindepth 1 -maxdepth 1 -print -quit)"
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
mkdir -m700 "$scratch"/{home,runtime,config,cache,data,state}
export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}" RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}"
export HOME="$scratch/home" XDG_RUNTIME_DIR="$scratch/runtime" XDG_CONFIG_HOME="$scratch/config"
export XDG_CACHE_HOME="$scratch/cache" XDG_DATA_HOME="$scratch/data" XDG_STATE_HOME="$scratch/state"
unset DISPLAY WAYLAND_DISPLAY WAYLAND_SOCKET XAUTHORITY DBUS_SESSION_BUS_ADDRESS CUTEFISH_TEST_DRM_DEVICE
export DBUS_SYSTEM_BUS_ADDRESS="unix:path=$scratch/runtime/no-system-bus"
export LIBGL_ALWAYS_SOFTWARE=1 EGL_PLATFORM=surfaceless RUST_TEST_THREADS=1
# Use only an explicitly selected CPU ICD; no physical-device fallback.
if [[ -n ${LAWN_STAGE2_VK_ICD:-} ]]; then
    icd=$(realpath -e "$LAWN_STAGE2_VK_ICD")
else
    shopt -s nullglob
    icds=(/usr/share/vulkan/icd.d/lvp_icd*.json)
    [[ ${#icds[@]} = 1 ]]
    icd=$(realpath -e "${icds[0]}")
fi
grep -F vulkan_lvp "$icd"
export VK_DRIVER_FILES="$icd" VK_ICD_FILENAMES="$icd"
export VK_LAYER_PATH="${VK_LAYER_PATH:-/usr/share/vulkan/explicit_layer.d}"
export VK_LAYER_SETTINGS_PATH="$(realpath ci/vulkan-validation-settings.txt)"
export VK_INSTANCE_LAYERS=VK_LAYER_KHRONOS_validation
# The ordinary Vulkan validation lane contains its logging canary. This
# comparison also requires the layer, and never hides observed validation errors.
layer="$VK_LAYER_PATH/VkLayer_khronos_validation.json"
test -f "$layer"
lock_sha=$(sha256sum Cargo.lock)
{
    printf 'source=%s\n' "$LAWN_EXACT_SOURCE_SHA"
    git rev-parse 'HEAD^{tree}'
    printf '%s\n' "$lock_sha"
    git -C "$LAWN_TOOLKIT_CHECKOUT" rev-parse '6e6d8d84eb244cd2f2b67abc627f556a378a10b1^{tree}'
    rustc --version --verbose
    cargo --version
    sha256sum "$icd" "$layer" "$VK_LAYER_SETTINGS_PATH"
    echo 'Actual EGL software and CPU Vulkan; mock KMS, no energy measurement'
} > "$evidence/build-inputs.txt"
report(){ local label=$1;shift; "$@" 2>&1 | tee "$evidence/$label.log"; }
report frame-plan-parser python3 ci/frame-plan-evidence.py --self-test
report vm-output-stats-parser python3 ci/vm-output-stats.py --self-test
report format cargo fmt --check
# Build each exact target once; local CARGO_NET_OFFLINE=true is supported.
# Root can retain the same shared target but must not run competing heavy jobs.
bash ci/with-toolkit-source.sh test --locked --features vulkan --lib --test drm_framebuffer --test surface_texture --test scene_damage --test vulkan_renderer --no-run --message-format=json > "$evidence/build.jsonl" 2> >(tee "$evidence/build.stderr" >&2)
python3 - "$evidence/build.jsonl" "$evidence/executables.json" <<'PY'
import hashlib,json,pathlib,sys
wanted={"lawn_compositor":"lib", "drm_framebuffer":"test", "surface_texture":"test", "scene_damage":"test", "vulkan_renderer":"test"}
found={}
finished=False
for line in pathlib.Path(sys.argv[1]).read_text().splitlines():
    message=json.loads(line)
    if message["reason"]=="build-finished":
        assert message["success"]
        finished=True
    if message["reason"]!="compiler-artifact" or not message.get("executable"):
        continue
    target=message["target"]
    name=target["name"]
    if name in wanted and wanted[name] in target["kind"] and message["profile"]["test"]:
        assert name not in found
        p=pathlib.Path(message["executable"]).resolve()
        assert p.is_file() and p.stat().st_mode & 0o111
        with p.open("rb") as file:
            digest=hashlib.file_digest(file,"sha256").hexdigest()
        found[name]={"path":str(p),"sha256":digest}
assert finished and set(found)==set(wanted),found
pathlib.Path(sys.argv[2]).write_text(json.dumps(found,indent=2,sort_keys=True)+"\n")
PY
artifact(){ python3 - "$evidence/executables.json" "$1" <<'PY'
import hashlib,json,pathlib,sys
record=json.load(open(sys.argv[1]))[sys.argv[2]]
p=pathlib.Path(record["path"])
with p.open("rb") as f:
    assert hashlib.file_digest(f,"sha256").hexdigest()==record["sha256"], "built target changed"
print(p)
PY
}
run_exact(){
    local label=$1 target=$2 test=$3 mode=$4 binary; binary=$(artifact "$target")
    local args=(--exact "$test" --nocapture --test-threads=1)
    case "$mode" in normal) ;; ignored) args+=(--ignored);; *) return 2;; esac
    report "$label" "$binary" "${args[@]}"
    grep -F "test $test ..." "$evidence/$label.log"
    grep -E '^test result: ok\. 1 passed; 0 failed; 0 ignored; 0 measured; [0-9]+ filtered out;' "$evidence/$label.log"
    if grep -Ei 'Validation Error:|VALIDATION_ERROR:|VUID-|SYNC-HAZARD' "$evidence/$label.log"; then
        echo "Unexpected Vulkan validation error in $label" >&2; return 1
    fi
}
run_exact gles drm_framebuffer stage2_frame_plan::stage2_frame_plan_efficiency_actual_gles normal
run_exact vulkan drm_framebuffer stage2_frame_plan::stage2_frame_plan_efficiency_actual_vulkan ignored
# Reuse actual committed-copy and native EGL source-geometry fixtures, not a
# fake client renderer or a translated CPU oracle. Surface counters alone are
# not GPU draw counts; the native retained pixels test checks actual Mesa.
run_exact upload-dirty-only surface_texture clean_mapped_surfaces_skip_upload_visibility_but_dirty_work_is_unchanged normal
run_exact upload-debt-parent lawn_compositor compositor::sub_surface::texture_upload_debt_tests::pending_index_tracks_applied_parent_and_fenced_synchronized_child_only normal
run_exact upload-debt-destroy lawn_compositor compositor::sub_surface::texture_upload_debt_tests::pending_index_latest_hidden_attachment_removed_before_destroy_observers normal
run_exact upload-hidden-debt surface_texture visible_off_output_still_releases_copy_while_hidden_debt_waits_for_demand normal
run_exact gles-sparse-real surface_texture native_regional_draw_opaque_union_keeps_uploaded_shm_and_repairs_reveal normal
run_exact scene-display-debt scene_damage regional_draw_keeps_unpaid_display_debt_scanout_and_removed_coverage normal
run_exact scene-fallback scene_damage regional_draw_preserves_capture_blur_protection_and_promoted_fallbacks normal
run_exact vulkan-versioned-upload vulkan_renderer actual_vulkan_recorded_texture_versions_survive_update_and_inflight_submission normal
run_exact vulkan-partial-pixels vulkan_renderer actual_vulkan_ordered_nested_versions_and_partial_repaint_preserve_pixels normal
python3 ci/frame-plan-evidence.py "$evidence/gles.log" "$evidence/vulkan.log" | tee "$evidence/comparison.json"
test "$(git rev-parse HEAD)" = "$LAWN_EXACT_SOURCE_SHA"
test -z "$(git status --porcelain --untracked-files=no)"
test "$(sha256sum Cargo.lock)" = "$lock_sha"
(cd "$evidence" && find . -maxdepth 1 -type f ! -name SHA256SUMS -print0 | LC_ALL=C sort -z | xargs -0 sha256sum > SHA256SUMS)
echo 'PASS: exact-source common software GPU work comparison and real upload/damage fixture suite; recording KMS only'
