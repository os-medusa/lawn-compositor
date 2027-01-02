#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
"""Compare actual EGL/Vulkan common Scene/FramePlan recording-KMS work.

This consumes exact passed test logs, not timers, process CPU, watts or
synthetic benchmark counters. Parser fixture self-tests are not GPU evidence.
"""
import json
from pathlib import Path
import re
import runpy
import shlex
import sys
import unittest

output_record = runpy.run_path(str(Path(__file__).with_name("vm-output-stats.py")))["output_record"]
PHASES = ("settled", "idle", "explicit-idle", "callback-left", "damage-left", "damage-right")
OUTPUTS = ("stage2-left", "stage2-right")
TARGETS = ("target-begins", "target-finishes", "frame-callbacks", "mock-commits")
GPU = ("renders", "KMS-commits", "normal-commits", "unique-completions", "target-begins", "target-finishes", "mock-commits")
PLANS = ("plan-idle", "plan-callback-only", "plan-present", "plan-force-upgrade", "plan-callback-fallback",
         "plan-scene-damage", "plan-feedback", "plan-producer", "plan-capture")
SCHEDULING = ("requests", "coalesced", "skipped", "failures", "stale-completions", "queued-accepted",
              "timed-draws", "demand-probes", "demand-suppressed", "demand-conservative")
GAUGES = ("pending-current", "pending-limit", "pending-high-water")
FIELDS = GPU[:4] + PLANS + SCHEDULING + GAUGES


def require(ok, message):
    if not ok:
        raise ValueError(message)


def read_log(text, backend):
    test = f"stage2_frame_plan::stage2_frame_plan_efficiency_actual_{backend}"
    require(f"test {test} ..." in text, f"{backend}: exact test identity absent")
    summary = re.findall(r"(?m)^test result: .*", text)
    require(len(summary) == 1 and re.match(r"^test result: ok\. 1 passed; 0 failed; 0 ignored; 0 measured;", summary[0]),
            f"{backend}: one actual passed test required")
    require(text.count(f"LAWN_STAGE2_ACTUAL_WORKLOAD_PASS {backend}:") == 1,
            f"{backend}: actual pixel/frame/callback acceptance marker absent or duplicate")
    results = {}
    for line in text.splitlines():
        if "LAWN_STAGE2_STATS " not in line:
            continue
        tokens = shlex.split(line[line.index("LAWN_STAGE2_STATS "):])
        require(len(tokens) > 14 and tokens[:2] == ["LAWN_STAGE2_STATS", backend]
                and tokens[2] in PHASES, "unexpected workload marker")
        phase = tokens[2]
        values = {}
        for index, field in enumerate(TARGETS):
            key, value = tokens[3 + index*2:5 + index*2]
            require(key == field and value.isascii() and value.isdecimal(), f"invalid {field}")
            values[key] = int(value)
        name, counters = output_record(tokens[11:], FIELDS)
        require(name in OUTPUTS, f"unexpected output {name}")
        identity = (phase, name)
        require(identity not in results, f"duplicate snapshot {identity}")
        values.update(zip(FIELDS, counters))
        require(values["pending-current"] == 0 and 1 <= values["pending-limit"]
                and values["pending-high-water"] <= values["pending-limit"],
                f"{backend}: unretired/excess queue at {identity}")
        results[identity] = values
    require(set(results) == {(phase, name) for phase in PHASES for name in OUTPUTS},
            f"{backend}: missing workload phase/output snapshots")
    return results


def compare(rows, backend):
    evidence = {}
    for previous, phase in zip(PHASES, PHASES[1:]):
        outputs = {}
        for name in OUTPUTS:
            old, new = rows[previous, name], rows[phase, name]
            delta = {key: new[key]-old[key] for key in old.keys() - set(GAUGES)}
            at = f"{backend} {phase} {name}"
            require(min(delta.values()) >= 0, f"{at}: a cumulative work counter reset")
            active = (phase.endswith("-left") and name == OUTPUTS[0]) or (phase.endswith("-right") and name == OUTPUTS[1])
            changed = phase.startswith("damage-") and active
            callback = (phase.startswith("callback-") or phase.startswith("damage-")) and active
            expected = int(changed)
            for key in GPU:
                require(delta[key] == expected, f"{at}: {key} must be +{expected}, got +{delta[key]}")
            require(delta["frame-callbacks"] == int(callback), f"{at}: incorrect callback credit")
            require(delta["failures"] == delta["stale-completions"] == delta["plan-callback-fallback"] == delta["plan-force-upgrade"] == 0,
                    f"{at}: unexpected retry, stale or forced work")
            require(delta["plan-present"] == expected, f"{at}: presentation plan count mismatch")
            require(delta["plan-callback-only"] == int(phase == "callback-left" and active), f"{at}: callback plan count mismatch")
            if phase == "explicit-idle" and name == OUTPUTS[0]:
                require(delta["requests"] == 1 and delta["plan-idle"] == 1 and delta["skipped"] == 1,
                        f"{at}: explicit idle wake was not exactly one no-work plan")
            elif active:
                require(delta["requests"] > 0, f"{at}: changed client did not actually request a frame")
                if changed:
                    require(delta["plan-scene-damage"] > 0 and delta["plan-feedback"] > 0,
                            f"{at}: real SHM damage/feedback demand absent")
            else:
                require(delta["requests"] == delta["plan-idle"] == delta["skipped"] == 0,
                        f"{at}: unrelated/idle head was unnecessarily woken")
                if phase in ("callback-left", "damage-left", "damage-right"):
                    require(delta["demand-probes"] > 0 and delta["demand-suppressed"] > 0,
                            f"{at}: unrelated demand was not positively suppressed")
            outputs[name] = delta | {key: new[key] for key in GAUGES}
        evidence[phase] = outputs
    return evidence


def report(gles_log, vulkan_log):
    evidence = {backend: compare(read_log(text, backend), backend)
                for backend, text in (("gles", gles_log), ("vulkan", vulkan_log))}
    # Common actual draw/commit/callback/frame-plan result is equivalent.
    # Shader timing, CPU time, repair area and native GPU power are deliberately
    # not equated; different target allocation/readback and ICD work remain.
    for phase in PHASES[1:]:
        for name in OUTPUTS:
            for field in GPU + ("frame-callbacks", "plan-callback-only", "plan-present"):
                require(evidence["gles"][phase][name][field] == evidence["vulkan"][phase][name][field],
                        f"common work mismatch: {phase} {name} {field}")
    return {"qualification": "actual software GPU workload; recording KMS, not physical power",
            "backends": evidence}


class MetadataTests(unittest.TestCase):
    """Synthetic parser input only; cannot qualify a renderer."""
    @staticmethod
    def fixture(backend):
        records = []
        c = {name: dict.fromkeys(TARGETS+FIELDS, 0) for name in OUTPUTS}
        for state in c.values():
            state.update({"pending-limit": 1, "pending-high-water": 1})
        for phase in PHASES:
            for name in OUTPUTS:
                state = c[name]
                active = (phase.endswith("-left") and name == OUTPUTS[0]) or (phase.endswith("-right") and name == OUTPUTS[1])
                if phase == "explicit-idle" and name == OUTPUTS[0]:
                    for key in ("requests", "plan-idle", "skipped"):
                        state[key] += 1
                if active:
                    state["requests"] += 1
                    state["frame-callbacks"] += 1
                    state["demand-probes"] += 1
                    if phase.startswith("damage-"):
                        for key in GPU + ("plan-present", "plan-scene-damage", "plan-feedback"):
                            state[key] += 1
                    else:
                        state["plan-callback-only"] += 1
                        state["skipped"] += 1
                elif phase in ("callback-left", "damage-left", "damage-right"):
                    state["demand-probes"] += 1
                    state["demand-suppressed"] += 1
                prefix = " ".join(f"{key} {state[key]}" for key in TARGETS)
                row = " ".join(f"{key} {state[key]}" for key in FIELDS)
                records.append(f'LAWN_STAGE2_STATS {backend} {phase} {prefix} Output scheduling "{name}" duration-ms 1 {row}')
        return (f"test stage2_frame_plan::stage2_frame_plan_efficiency_actual_{backend} ...\n"
                + "\n".join(records)
                + f"\nLAWN_STAGE2_ACTUAL_WORKLOAD_PASS {backend}: PARSER METADATA ONLY\n"
                + "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 10 filtered out; finished in 0.01s\n")

    def test_exact_two_output_record_and_comparison(self):
        evidence = report(self.fixture("gles"), self.fixture("vulkan"))
        self.assertEqual(evidence["backends"]["gles"]["callback-left"][OUTPUTS[0]]["renders"], 0)
        self.assertEqual(evidence["backends"]["vulkan"]["damage-left"][OUTPUTS[0]]["KMS-commits"], 1)

    def test_invalid_or_unscoped_evidence_is_not_pass(self):
        text = self.fixture("gles")
        for wrong in (text.replace("1 passed; 0 failed", "0 passed; 1 failed"),
                      text.replace("LAWN_STAGE2_ACTUAL_WORKLOAD_PASS", "NOT_ACTUAL"),
                      text.replace("plan-idle 0", "plan-unknown 0"),
                      text+next(line for line in text.splitlines() if line.startswith("LAWN_STAGE2_STATS"))):
            with self.subTest(wrong=wrong[-80:]), self.assertRaises(ValueError):
                read_log(wrong,"gles")
        for field in ("requests", "KMS-commits", "target-finishes", "plan-idle", "demand-suppressed"):
            rows = read_log(text, "gles")
            row = rows["damage-left", OUTPUTS[1]]
            row[field] += -1 if field == "demand-suppressed" else 1
            with self.subTest(field=field), self.assertRaises(ValueError):
                compare(rows,"gles")


if __name__ == "__main__":
    if sys.argv[1:] == ["--self-test"]:
        unittest.main(argv=[sys.argv[0]])
    if len(sys.argv) != 3:
        sys.exit("usage: frame-plan-evidence.py GLES-LOG VULKAN-LOG | --self-test")
    try:
        result = report(*(Path(name).read_text() for name in sys.argv[1:]))
    except (OSError, ValueError) as error:
        sys.exit(f"FRAME_PLAN_EVIDENCE_FAIL: {error}")
    print(json.dumps(result, sort_keys=True, indent=2))
