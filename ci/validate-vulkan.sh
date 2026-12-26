#!/usr/bin/env bash
# SPDX-License-Identifier: BSD-3-Clause
# Optional production Vulkan software/typed native-frame-seam qualification.
# Actual GPU work uses the CPU ICD; KMS/pool ownership tests are controlled
# fixtures. This does not qualify native DRM, physical GPU or full desktop.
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
# Real canonical GLES source shader oracle, not CPU approximate output.
cc -std=c11 -O2 -Wall -Wextra -Werror ci/vulkan-gles-oracle.c $(pkg-config --cflags --libs egl glesv2) -o "$scratch/gles-oracle"
report gles-oracle timeout 25s "$scratch/gles-oracle" src/render/shaders "$evidence/gles-source-sdr.rgba"
test "$(stat -c%s "$evidence/gles-source-sdr.rgba")" -eq 3072
# Real source GLES effects, including independent nested/prefix/frost and
# exact source GaussianKernel; generate from this checkout, not retained raw.
report gles-effects-generator bash ci/generate-vulkan-gles-effects.sh "$evidence/gles-effects"
export LAWN_VULKAN_GLES_ORACLE="$evidence/gles-source-sdr.rgba"
export LAWN_VULKAN_GLES_EFFECTS_ORACLE_DIR="$evidence/gles-effects"
# Raw actual readbacks survive even a renderer assertion or CI timeout.
export LAWN_VULKAN_EVIDENCE_DIR="$evidence/vulkan-pixels"
report format cargo fmt --check
# One locked source compile, explicit artifacts rather than guessing a binary
# or rebuilding shared Rust dependencies once per test. Integration tests
# cause Cargo to build the actual compositor bin too.
bash ci/with-toolkit-source.sh test --locked --features vulkan --lib --test vulkan_renderer --test layer_shell_protocol --test drm_framebuffer --test linux_dmabuf_protocol --test image_capture --test window_animation --test overview_node --test vulkan_screen_transition --test vulkan_desk_transition --test desk_switch --test compositor_options --test headless_backend --no-run --message-format=json  > "$evidence/build.jsonl" 2> >(tee "$evidence/build.stderr" >&2)
python3 - "$evidence/build.jsonl" "$scratch/executables.json" <<'PY'
import hashlib,json,pathlib,sys
wanted={"lawn_compositor":("lib",True),"vulkan_renderer":("test",True),"layer_shell_protocol":("test",True),"drm_framebuffer":("test",True),"linux_dmabuf_protocol":("test",True),"image_capture":("test",True),"window_animation":("test",True),"overview_node":("test",True),"vulkan_screen_transition":("test",True),"vulkan_desk_transition":("test",True),"desk_switch":("test",True),"compositor_options":("test",True),"headless_backend":("test",True),"lawn-compositor":("bin",False)}
found={}
completed=False
for line in open(sys.argv[1]):
 try:m=json.loads(line)
 except json.JSONDecodeError:continue
 if m.get("reason")=="build-finished":
  assert m["success"]
  completed=True
 if m.get("reason")!="compiler-artifact" or not m.get("executable"):continue
 t=m["target"];name=t["name"]
 if name in wanted and wanted[name][0] in t["kind"] and m["profile"]["test"]==wanted[name][1]:
  assert name not in found,name
  p=pathlib.Path(m["executable"]).resolve()
  assert p.is_file() and p.stat().st_mode&0o111
  found[name]={"path":str(p),"sha256":hashlib.sha256(p.read_bytes()).hexdigest()}
assert completed and set(found)==set(wanted),found
pathlib.Path(sys.argv[2]).write_text(json.dumps(found,sort_keys=True,indent=2)+"\n")
print(json.dumps(found,sort_keys=True,indent=2))
PY
cp "$scratch/executables.json" "$evidence/executables.json"
# Exact original Genie geometry uses the already-linked Toolkit, not a second
# Cargo build or stored geometry. The new actual GLES mesh vectors are generated
# before any renderer test, then all 16 references must be complete.
report gles-grid-reference bash ci/generate-vulkan-gles-grid.sh "$evidence/build.jsonl" "$evidence/gles-effects"
report gles-effects-reference python3 ci/verify-vulkan-effect-frames.py --reference-only "$evidence/gles-effects"
artifact(){ python3 - "$scratch/executables.json" "$1" <<'PY'
import json,sys
print(json.load(open(sys.argv[1]))[sys.argv[2]]["path"])
PY
}
libtest=$(artifact lawn_compositor)
render_test=$(artifact vulkan_renderer)
layer_test=$(artifact layer_shell_protocol)
drm_test=$(artifact drm_framebuffer)
wire_test=$(artifact linux_dmabuf_protocol)
capture_test=$(artifact image_capture)
animation_test=$(artifact window_animation)
overview_test=$(artifact overview_node)
screen_transition_test=$(artifact vulkan_screen_transition)
desk_transition_test=$(artifact vulkan_desk_transition)
desk_switch_test=$(artifact desk_switch)
options_test=$(artifact compositor_options)
headless_test=$(artifact headless_backend)
compositor=$(artifact lawn-compositor)
failures=()
run_tests(){
 local name=$1 binary=$2 passed=$3 ignored=$4; shift 4
 local log="$evidence/$name.log"
 # Run independent groups even after one failure, retain their exact raw
 # evidence, and fail the complete feature gate at the end. No zero-test green.
 if ! report "$name" timeout --kill-after=5s 180s "$binary" "$@" --nocapture --test-threads=1; then
  failures+=("$name: process failed")
 fi
 if ! grep -E "test result: ok\\. ${passed} passed; 0 failed; ${ignored} ignored;" "$log"; then
  failures+=("$name: unexpected test result/count")
 fi
 if ! no_validation_errors "$log"; then failures+=("$name: validation error"); fi
}
# Explicit hardware-free Vulkan and existing software EGL/recording-device
# fixtures. The native pool tests are ownership-state policy tests; no actual
# external GPU image export/DRM framebuffer/KMS success is claimed here.
run_tests renderer-real "$render_test" 27 0
if ! report visual-dual-pixel-compare python3 ci/verify-vulkan-visual-frames.py "$evidence/vulkan-pixels" "$evidence/visual-comparison.json"; then
 failures+=("actual dual production visual pixel mismatch or absent raw fixture")
fi
# Actual per-level GPU copies are emitted by the mip chain unit test.
# Run it before independent mandatory 29-frame comparison, never accept
# missing level evidence or a CPU approximation of mip generation.
run_tests actual-vulkan-mipmap-chain "$libtest" 2 0 render::vulkan_renderer::mipmap_tests::
if ! report source-pixel-compare python3 ci/compare-vulkan-gles.py "$evidence/gles-source-sdr.rgba" "$evidence/vulkan-pixels/vulkan-source-sdr.rgba"; then
 failures+=("canonical SDR source pixel mismatch")
fi
if ! report effect-pixel-compare python3 ci/verify-vulkan-effect-frames.py "$evidence/gles-effects" "$evidence/vulkan-pixels" --report "$evidence/effect-comparison.json"; then
 failures+=("actual source effect pixel mismatch or absent raw fixture")
fi
if [[ -f "$evidence/vulkan-pixels/vulkan-source-sdr.rgba" && -f "$evidence/vulkan-pixels/vulkan-source-sdr.png" ]]; then
 cp "$evidence/vulkan-pixels/vulkan-source-sdr.rgba" "$evidence/vulkan-pixels/vulkan-source-sdr.png" "$evidence/"
else
 failures+=("canonical SDR source evidence absent")
fi
run_tests headless-actual-gpu-credit-gate "$libtest" 1 0 backend::headless::headless_backend::tests::actual_render_hook_gates_virtual_frame_credit_and_never_falls_back --exact
run_tests headless-real-shm-scene "$libtest" 1 0 backend::headless::vulkan_headless::tests::headless_runtime_paints_real_applied_shm_scene_pixels --ignored --exact
run_tests headless-real-layer-wire "$layer_test" 1 0 actual_headless_vulkan_layer_client_frame_callback --ignored --exact
run_tests layer-legacy-wire "$layer_test" 4 1
run_tests headless-legacy-clock "$headless_test" 6 0
run_tests feature-options "$options_test" 6 0
run_tests interop-dmabuf-policy "$libtest" 6 1 render::vulkan_dmabuf::tests::
run_tests interop-syncfd-policy "$libtest" 3 1 render::vulkan_sync_fd::tests::
run_tests interop-real-non-native-device "$libtest" 1 0 render::vulkan_dmabuf::tests::offscreen_device_never_matches_unrelated_drm_fd --ignored --exact
run_tests interop-real-no-native-sync-fd "$libtest" 1 0 render::vulkan_sync_fd::tests::offscreen_device_cannot_be_a_native_sync_fd_owner --ignored --exact
run_tests native-startup-topology-policy "$libtest" 4 0 backend::drm::native_backend_startup
run_tests native-pool-ownership-policy "$libtest" 9 0 backend::drm::vulkan_scanout::tests::
run_tests native-pool-coordinator-policy "$libtest" 2 1 backend::drm::vulkan_composited_target::tests::
run_tests native-shared-terminal-withdrawal "$libtest" 1 0 backend::drm::vulkan_composited_target::tests::device_poison_withdraws_shared_terminal_authority_without_any_output --ignored --exact
run_tests native-terminal-seat-policy "$libtest" 1 0 core::native_session_runtime::terminal_session_tests::native_terminal_stop_withdraws_authority_before_seat_observers_but_egl_pause_resumes --exact
run_tests native-foreign-storage-and-device-loss "$libtest" 4 0 render::vulkan_device::foreign_storage_tests::
run_tests native-shared-foreign-storage-arbiter "$libtest" 2 0 render::foreign_storage::tests::
run_tests native-plane-provisional-storage "$libtest" 1 0 backend::drm::scanout_controller::foreign_storage_tests::
run_tests native-plane-retirement-storage "$libtest" 2 0 backend::drm::submitted_frame::tests::foreign_storage_tests::
run_tests native-import-alias-policy "$libtest" 1 0 render::vulkan_renderer::import_alias_tests::
# Real staging ownership and measured command/wait count gate. Timing itself
# is recorded evidence, not a portable speed or energy assertion.
run_tests actual-vulkan-staged-shm-upload "$libtest" 8 0 render::vulkan_renderer::staged_upload_tests::
run_tests grid-geometry-policy "$libtest" 2 0 render::vulkan_renderer::grid_geometry_tests::
run_tests actual-owned-animation-snapshot "$libtest" 2 0 render::vulkan_renderer::animation_snapshot_tests::
run_tests animation-snapshot-generation-rank "$libtest" 1 0 scene::window_animation::animation_snapshot_generation_tests::
run_tests existing-window-animation "$animation_test" 22 0
run_tests existing-overview-node "$overview_test" 17 0
run_tests actual-vulkan-cancelled-screen-transition "$screen_transition_test" 2 0
run_tests actual-gles-local-target-version "$libtest" 1 0 render::renderer::local_texture_version_tests::
run_tests actual-vulkan-local-target-version "$libtest" 1 0 render::vulkan_renderer::local_texture_version_tests::
run_tests actual-vulkan-cancelled-desk-transition "$desk_transition_test" 4 0
run_tests desk-switch-owner-generation "$desk_switch_test" 29 0
run_tests actual-vulkan-private-capture "$libtest" 7 0 render::vulkan_renderer::private_capture_tests::
run_tests private-capture-publication-epoch "$libtest" 1 0 wayland::protocols::image_capture::private_capture_proof_tests::private_capture_proof_rechecks_generation_and_authority_before_publication --exact
run_tests capture-real-wire-and-authority "$capture_test" 8 0
run_tests explicit-modifier-feedback-policy "$libtest" 2 0 wayland::protocols::dmabuf_feedback_manager::explicit_modifier_tests::
run_tests dmabuf-explicit-feedback-wire "$wire_test" 15 0
run_tests drm-legacy-and-real-readiness "$drm_test" 134 1
# The full previous group must cover existing Egl/mode owner, native event
# readiness and capture, not only count unconnected unit checks.
for test in source_native_initial_outputs_bind_shared_renderer_models_and_cursor_router_before_modeset \
 output_frame_binding_preserves_prepared_backend_plane_promotion_policy \
 runtime_native_shared_fault_precedes_ready_sibling_flip_and_queued_commit \
 runtime_native_flip_validates_exact_committed_acquire_before_other_ready_watches \
 runtime_native_permanent_issue_withdrawal_never_reasserts_or_credits_queued_frame \
 runtime_native_reentrant_flip_arrival_still_checks_exact_acquire \
 runtime_native_reentrant_valid_flip_retirement_never_uploads_deferred_cursor \
 runtime_native_failed_draw_dependency_never_emits_stale_drawn_callback \
 runtime_native_readiness_real_fence_wakes_retry_once_and_idle_gpu_proof_reaps \
 runtime_native_readiness_new_scene_supersedes_never_signaled_source \
 runtime_native_readiness_deferred_secure_change_withdraws_obsolete_desktop_wait \
 runtime_native_readiness_kms_only_block_rechecks_after_real_timeout_reassertion \
 runtime_native_readiness_configuration_release_and_disable_keep_idle_gpu_watch \
 runtime_native_readiness_failed_real_descriptor_stops_and_disables_route \
 source_capture_owner_uses_native_binding_tokens_excludes_overlay_and_announces_screenshot; do
 if ! grep -F "test $test ..." "$evidence/drm-legacy-and-real-readiness.log"; then
  failures+=("missing DRM fixture $test")
 fi
done
# Actual local Vulkan+SHM GPU pixels through the typed production scene host;
# fake KMS FB IDs/event source are intentionally separate from GPU storage.
run_tests actual-vulkan-shared-scene-mock-kms "$drm_test" 1 0 actual_vulkan_shared_native_scene_host_with_mock_kms_present_ledger --ignored --exact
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
if ! report actual-production-entry setpriv --reuid=65534 --regid=65534 --clear-groups --bounding-set=-all --inh-caps=-all --ambient-caps=-all --no-new-privs env -i PATH=/usr/bin:/bin LANG=C.UTF-8 python3 ci/vulkan-entry.py "$entry_tmp/lawn-compositor" "$entry_tmp/shm-client" --role layer --icd "$icd" --layer-path "$VK_LAYER_PATH" --validation-settings "$VK_LAYER_SETTINGS_PATH" --evidence-dir "$evidence/entry"; then
 failures+=("actual named production entry or native refusal failed")
fi
if ! grep -F 'PASS real Vulkan named entrypoint, actual configured layer SHM buffer frame, graceful retirement' "$evidence/actual-production-entry.log"; then
 failures+=("actual named entry proof missing")
fi
if [[ ! -f "$evidence/entry/production-entry.log" ]] || ! no_validation_errors "$evidence/entry/production-entry.log"; then
 failures+=("production entry validation proof missing or invalid")
fi
git diff --exit-code -- Cargo.lock
if (( ${#failures[@]} )); then
 printf 'FAIL: %s\n' "${failures[@]}" | tee "$evidence/qualification-failures.txt" >&2
 exit 1
fi
printf '%s\n' 'PASS explicit real Vulkan OFFSCREEN, source effects and typed mock KMS qualification; actual native KMS, GPU power, physical presentation and full desktop effects are not qualified.'
