#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
"""Verify an additive libtest group against the same binary/filter inventory.

The baseline count protects established coverage, but all currently selected
cases must finish with their expected status. Exact-one probes stay separate.
"""
import argparse
from pathlib import Path
import re
import sys


POOL = "backend::drm::vulkan_scanout::tests::"
UPLOAD = "render::vulkan_renderer::staged_upload_tests::"
REQUIRED_PASS = {
    "native-pool-ownership-policy": {POOL + name for name in (
        "display_blocking_requires_actual_gpu_proof_and_live_display_claim",
        "every_sampled_storage_gets_the_completion_even_when_attachment_fails",
        "gpu_then_display_and_display_then_gpu_both_required",
        "native_slot_damage_reuses_only_exact_retired_content_and_current_history",
        "old_generation_completion_cannot_free_new_slot",
        "pending_output_never_omits_native_fence_or_uses_no_fence_plane",
        "recording_cancel_keeps_origin_but_unknown_submit_quarantines",
        "rejected_or_abandoned_frame_does_not_release_gpu_claim",
        "secure_handoff_requires_issuing_gpu_proof_and_never_pending_kms",
        "unknown_gpu_proof_never_recycles_even_after_display_claim_drop",
    )},
    "actual-vulkan-staged-shm-upload": {UPLOAD + name for name in (
        "actual_applied_shm_transaction_remains_visible_after_aborted_output",
        "actual_guarded_fused_upload_preserves_all_four_formats_and_cow_versions",
        "actual_guarded_fused_upload_reads_last_ignored_x_and_rejects_sigbus",
        "actual_guarded_fused_upload_validates_span_before_compatibility_and_unsupported",
        "actual_guarded_sparse_damage_does_not_touch_undamaged_truncated_page",
        "actual_native_slot_age_repair_load_keeps_undamaged_pixels",
        "actual_shm_staging_survives_cancel_late_rejection_and_cross_output_versions",
        "actual_sparse_upload_preserves_pinned_accepted_base_and_coalesces_unchanged_pixels",
        "actual_sparse_upload_pressure_proves_pending_base_before_new_version",
        "actual_staged_upload_batch_reduces_submissions_and_host_waits",
        "actual_staged_upload_device_budget_pressure_preserves_previous_version",
        "actual_staged_uploads_nested_private_dedup_and_storage_proof",
    )},
    "drm-legacy-and-real-readiness": {
        "source_native_initial_outputs_bind_shared_renderer_models_and_cursor_router_before_modeset",
        "native_reprobe_retirement_reports_atomic_rejection_but_not_borrow_or_seat_loss",
        "source_egl_reprobe_runtime_preserves_retry_after_rejected_atomic_retirement",
        "output_frame_binding_preserves_prepared_backend_plane_promotion_policy",
        "runtime_native_shared_fault_precedes_ready_sibling_flip_and_queued_commit",
        "runtime_native_flip_validates_exact_committed_acquire_before_other_ready_watches",
        "runtime_native_permanent_issue_withdrawal_never_reasserts_or_credits_queued_frame",
        "runtime_native_reentrant_flip_arrival_still_checks_exact_acquire",
        "runtime_native_reentrant_valid_flip_retirement_never_uploads_deferred_cursor",
        "runtime_native_failed_draw_dependency_never_emits_stale_drawn_callback",
        "runtime_native_readiness_real_fence_wakes_retry_once_and_idle_gpu_proof_reaps",
        "runtime_native_readiness_new_scene_supersedes_never_signaled_source",
        "runtime_native_readiness_deferred_secure_change_withdraws_obsolete_desktop_wait",
        "runtime_native_readiness_kms_only_block_rechecks_after_real_timeout_reassertion",
        "runtime_native_readiness_configuration_release_and_disable_keep_idle_gpu_watch",
        "runtime_native_readiness_failed_real_descriptor_stops_and_disables_route",
        "source_capture_owner_uses_native_binding_tokens_excludes_overlay_and_announces_screenshot",
        "source_hdr_render_failure_uses_current_route_and_tested_sdr_transaction",
        "stage2_frame_plan::stage2_common_context_rotated_retry_actual_gles",
        "stage2_frame_plan::stage2_frame_plan_efficiency_actual_gles",
    },
}
REQUIRED_IGNORED = {
    # These three actual GPU probes run separately using --ignored --exact.
    "drm-legacy-and-real-readiness": {
        "actual_vulkan_shared_native_scene_host_with_mock_kms_present_ledger",
        "stage2_frame_plan::stage2_common_context_rotated_retry_actual_vulkan",
        "stage2_frame_plan::stage2_frame_plan_efficiency_actual_vulkan",
    },
}


class InvalidEvidence(ValueError):
    pass


def require(condition, detail):
    if not condition:
        raise InvalidEvidence(detail)


def inventory(path):
    """Stable libtest --list --format=terse, excluding benchmark/control text."""
    names = set()
    for line in path.read_text().splitlines():
        if not line:
            continue
        match = re.fullmatch(r"(\S+): test", line)
        require(match is not None, f"unexpected inventory line in {path}: {line}")
        name = match.group(1)
        require(name not in names, f"duplicate inventory case {name}")
        names.add(name)
    return names


def verdict(text):
    if text == "ok":
        return "passed"
    if text == "ignored" or text.startswith("ignored, "):
        return "ignored"
    if text == "FAILED":
        return "failed"
    return None


def results(path, planned):
    # --test-threads=1 makes case boundaries unambiguous; --nocapture can
    # interleave native shader/GBM/device evidence before the standalone ok.
    cases = {}
    pending = None
    starts = []
    summaries = []
    for line in path.read_text(errors="replace").splitlines():
        if match := re.fullmatch(r"running (\d+) tests?", line):
            starts.append(int(match.group(1)))
        if match := re.fullmatch(
            r"test result: (ok|FAILED)\. (\d+) passed; (\d+) failed; "
            r"(\d+) ignored; (\d+) measured; (\d+) filtered out; finished in [\d.]+s",
            line,
        ):
            summaries.append(match.groups())
        if match := re.fullmatch(r"test (\S+) \.\.\.(?: (.*))?", line):
            require(pending is None, f"missing result for {pending}")
            name = match.group(1)
            require(name in planned and name not in cases, f"unexpected or repeated test {name}")
            status = verdict(match.group(2) or "")
            if status is None:
                pending = name
            else:
                cases[name] = status
        elif pending is not None and (status := verdict(line)) is not None:
            cases[pending] = status
            pending = None
    require(pending is None, f"incomplete test {pending}")
    require(starts == [len(planned)], f"running count does not match selected inventory: {starts}")
    require(len(summaries) == 1, "expected one complete libtest summary")
    require(set(cases) == planned, f"missing cases: {sorted(planned - set(cases))}")
    outcome, passed, failed, ignored, measured, _ = summaries[0]
    require(outcome == "ok" and int(failed) == 0 and int(measured) == 0, "libtest failed")
    require(int(passed) == sum(status == "passed" for status in cases.values()), "passed case/summary mismatch")
    require(int(ignored) == sum(status == "ignored" for status in cases.values()), "ignored case/summary mismatch")
    require(all(status != "failed" for status in cases.values()), "failed case in run")
    return cases


def verify(name, min_passed, expected_ignored, all_path, ignored_path, log_path):
    planned = inventory(all_path)
    ignored = inventory(ignored_path)
    require(ignored <= planned, "ignored inventory is not a subset of selected cases")
    require(len(ignored) == expected_ignored, "ignored coverage changed; review the explicit controls")
    required_ignored = REQUIRED_IGNORED.get(name)
    if required_ignored is not None:
        require(ignored == required_ignored, f"ignored case identities changed: {sorted(ignored)}")
    runnable = planned - ignored
    require(bool(runnable) and len(runnable) >= min_passed, "existing runnable coverage is missing")
    required = REQUIRED_PASS.get(name, set())
    require(required <= runnable, f"required runnable cases missing/ignored: {sorted(required - runnable)}")
    cases = results(log_path, planned)
    require({case for case, status in cases.items() if status == "passed"} == runnable,
            "not every selected runnable case passed")
    require({case for case, status in cases.items() if status == "ignored"} == ignored,
            "actual ignored cases differ from inventory")
    print(f"PASS {name}: all {len(runnable)} selected runnable tests passed, {len(ignored)} expected ignored")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("name")
    parser.add_argument("min_passed", type=int)
    parser.add_argument("expected_ignored", type=int)
    parser.add_argument("inventory", type=Path)
    parser.add_argument("ignored_inventory", type=Path)
    parser.add_argument("log", type=Path)
    args = parser.parse_args()
    try:
        verify(args.name, args.min_passed, args.expected_ignored,
               args.inventory, args.ignored_inventory, args.log)
    except (InvalidEvidence, OSError, UnicodeError) as exc:
        print(f"FAIL {args.name}: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
