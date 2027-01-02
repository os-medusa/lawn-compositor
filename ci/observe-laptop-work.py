#!/usr/bin/env python3
"""Optional, unprivileged laptop RC observation. No configuration or workload changes."""
import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import re
import runpy
import shlex
import subprocess
import sys
import time
import unittest

output_record = runpy.run_path(str(Path(__file__).with_name("vm-output-stats.py")))["output_record"]
SERVICE = "org.cutefish.WindowDebug1"
OBJECT = "/org/cutefish/WindowDebug1"
BUS = "org.freedesktop.DBus"
BUS_OBJECT = "/org/freedesktop/DBus"
# Actual existing per-head OutputStatistics. Upload work is not per-head in
# this renderer; no cumulative upload calls/bytes are exposed by this wire.
COUNTERS = (
    "duration-ms", "renders", "KMS-commits", "normal-commits", "unique-completions",
    "requests", "coalesced", "skipped", "missed-slots", "late-demand", "failures",
    "stale-completions", "direct-scanout-frames", "overlay-frames", "plane-test-failures",
    "scanout-import-failures", "plan-idle", "plan-callback-only", "plan-present",
    "plan-force-upgrade", "plan-callback-fallback", "plan-scene-damage", "plan-feedback",
    "plan-producer", "plan-capture", "queued-accepted", "timed-draws",
    "demand-probes", "demand-suppressed", "demand-conservative",
)
GAUGES = ("pending-current", "pending-limit", "pending-high-water")
# Older traces may not expose every attribution group. Never convert an
# unavailable group into zero work. These are existing wire fields only.
REASON_ORDER = "startup/resume/scene/surface/decoration"
REASON_COUNTERS = tuple("request-"+reason for reason in REASON_ORDER.split("/"))
ADAPTIVE_COUNTERS = ("adaptive-healthy-samples", "adaptive-downshifts", "adaptive-upshifts")
ADAPTIVE_FIELDS = ("adaptive-queue-enabled",)+ADAPTIVE_COUNTERS
ATTRIBUTION_GROUPS = {
    "request-reasons": REASON_COUNTERS,
    "copy-only": ("plan-copies-only",),
    "damage-clips": ("damage-clips-accepted",),
    "adaptive-queue": ADAPTIVE_FIELDS,
}
MAX_U64 = 2**64-1
TIMING_COUNTERS = ("fixed-measured-presents", "fixed-measured-misses", "fixed-measured-late-demand",
                   "fixed-unobservable-presents", "fixed-completion-late-without-stamp")
SHADOW_COUNTERS = ("shadow-eligible", "shadow-excluded", "shadow-compared",
                   "shadow-baseline-overruns", "shadow-conditional-overruns")
EARLIER_BUDGET_FIELDS = ("earlier-budget-enabled", "earlier-budget-frames")
REPLAY_FIELDS = ("frame", "epoch", "class", "source", "began", "done", "aimed", "presented",
                 "period", "baseline_budget", "conditional_budget")
REPLAY_CLASSES = {"Composited", "CompositedFullDemand", "Hybrid", "HybridFullDemand"}
REPLAY_SOURCES = {"GpuMark", "RendererTimestamp", "FenceSignal"}
CONDITION_KEYS = {"workload_id", "outputs", "brightness", "power_profile", "power_source",
                  "warmup_seconds", "color_mode", "background"}


def require(ok, message):
    if not ok:
        raise ValueError(message)


def digest(path):
    with Path(path).open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def bus_call(destination, path, interface, method, *args):
    return subprocess.check_output(["busctl", "--user", "--full", "call", destination,
                                    path, interface, method, *args], text=True, timeout=10)


def owner_identity(expected_pid=None):
    # Pin one exact running compositor service owner. PID/unique bus name are
    # ephemeral private checks only, not written to evidence. Read its running
    # executable hash as the same ordinary user; never inspect its arguments.
    owner = shlex.split(bus_call(BUS, BUS_OBJECT, BUS, "GetNameOwner", "s", SERVICE))
    require(len(owner) == 2 and owner[0] == "s" and owner[1].startswith(":"), "no exact service owner")
    pid = shlex.split(bus_call(BUS, BUS_OBJECT, BUS, "GetConnectionUnixProcessID", "s", owner[1]))
    require(len(pid) == 2 and pid[0] == "u" and pid[1].isascii() and pid[1].isdecimal(), "no exact service process")
    require(expected_pid is None or int(pid[1]) == expected_pid, "service is not the selected compositor")
    return owner[1], pid[1], digest(f"/proc/{int(pid[1])}/exe")


def parse_replay(value):
    """Bounded, already observed tail; not the full run or a hypothetical flip."""
    if value == "-":
        return []
    entries=value.split(";")
    require(len(entries) <= 128, "oversized timing replay")
    samples=[]
    for entry in entries:
        fields=entry.split(":")
        require(len(fields)==len(REPLAY_FIELDS), "malformed timing replay")
        sample=dict(zip(REPLAY_FIELDS,fields))
        require(sample["class"] in REPLAY_CLASSES and sample["source"] in REPLAY_SOURCES,
                "invalid timing class/provenance")
        for key in REPLAY_FIELDS:
            if key in ("class","source"):
                continue
            elif key=="conditional_budget" and sample[key]=="-":
                sample[key]=None
            else:
                raw=sample[key]
                require(raw.isascii() and raw.isdecimal(), "invalid timing replay number")
                sample[key]=int(raw)
        require(sample["frame"]>0 and (not samples or sample["frame"]>samples[-1]["frame"])
                and sample["began"]<=sample["done"]<=sample["presented"]+999
                and sample["period"]>0
                and sample["baseline_budget"]<=sample["period"]
                and (sample["conditional_budget"] is None or sample["conditional_budget"]<=sample["period"]),
                "invalid timing replay order or bounds")
        samples.append(sample)
    return samples


def attribution_present(record, fields):
    """Validate an optional complete group, including loaded JSON traces."""
    if not any(key in record for key in fields):
        return False
    require(all(key in record for key in fields), "incomplete attribution group")
    require(all(type(record[key]) is int and 0 <= record[key] <= MAX_U64 for key in fields),
            "invalid unsigned attribution field")
    if fields == REASON_COUNTERS:
        requests = record.get("requests")
        require(type(requests) is int and 0 <= requests <= MAX_U64
                and sum(record[key] for key in fields) == requests,
                "request reason totals do not match requests")
    if fields == ADAPTIVE_FIELDS:
        require(record["adaptive-queue-enabled"] in (0, 1), "invalid adaptive queue mode")
    return True


def parse_attribution(row, tokens, record):
    # This one historical field is a positional vector rather than a list
    # of separate named counters. Verify its exact header and all entries.
    if "reasons" in tokens or REASON_ORDER in tokens:
        require(tokens.count("reasons") == tokens.count(REASON_ORDER) == 1,
                "missing or duplicate request reason marker")
        i = tokens.index("reasons")
        require(i+1 < len(tokens) and tokens[i+1] == REASON_ORDER,
                "invalid request reason order")
        end = i+2+len(REASON_COUNTERS)
        values = tokens[i+2:end]
        require(len(values) == len(REASON_COUNTERS)
                and all(v.isascii() and v.isdecimal() for v in values),
                "incomplete or invalid request reason vector")
        require(end == len(tokens) or re.fullmatch(r"[A-Za-z][A-Za-z0-9-]*", tokens[end]) is not None,
                "unexpected extra request reason value")
        record.update(zip(REASON_COUNTERS, map(int, values)))
    for fields in ATTRIBUTION_GROUPS.values():
        if fields != REASON_COUNTERS and any(key in tokens for key in fields):
            _, values = output_record(row, fields)
            record.update(zip(fields, values))
        attribution_present(record, fields)


def parse_stats(reply):
    fields = shlex.split(reply)
    require(len(fields) > 2 and fields[0] == "as" and fields[1].isascii()
            and fields[1].isdecimal() and int(fields[1]) == len(fields)-2, "expected nonempty output array")
    outputs = {}
    for row in fields[2:]:
        name, values = output_record(row, COUNTERS+GAUGES)
        require(name not in outputs, "duplicate output identity")
        record = dict(zip(COUNTERS+GAUGES, values))
        tokens = shlex.split(row)[3:]
        for key in ("refresh-Hz", "pacing-Hz"):
            require(tokens.count(key) == 1 and tokens.index(key)+1 < len(tokens), f"missing {key}")
            value = float(tokens[tokens.index(key)+1])
            require(math.isfinite(value) and value > 0, f"invalid {key}")
            record[key] = value
        parse_attribution(row, tokens, record)
        # Older releases remain valid; new fields are an atomic optional
        # extension. An incomplete new record is not valid evidence.
        extras=TIMING_COUNTERS+("shadow-enabled",)
        if any(key in tokens for key in extras+SHADOW_COUNTERS+("shadow-replay",)):
            _, values = output_record(row, extras)
            record.update(zip(extras,values))
            require(record["shadow-enabled"] in (0,1), "invalid shadow mode")
            if record["shadow-enabled"]:
                _, values = output_record(row, SHADOW_COUNTERS)
                record.update(zip(SHADOW_COUNTERS,values))
                require(tokens.count("shadow-replay")==1 and tokens.index("shadow-replay")+1<len(tokens),
                        "missing or duplicate timing replay")
                record["shadow-replay"]=parse_replay(tokens[tokens.index("shadow-replay")+1])
            else:
                require(not any(key in tokens for key in SHADOW_COUNTERS+("shadow-replay",)),
                        "unexpected inactive shadow data")
        if any(key in tokens for key in EARLIER_BUDGET_FIELDS):
            _, values = output_record(row, EARLIER_BUDGET_FIELDS)
            record.update(zip(EARLIER_BUDGET_FIELDS,values))
            require(record.get("shadow-enabled") in (0,1)
                    and record["earlier-budget-enabled"] in (0,1)
                    and (not record["earlier-budget-enabled"] or record["shadow-enabled"]),
                    "invalid earlier-budget mode")
        outputs[name] = record
    return outputs


def verify_conditions(value):
    require(isinstance(value, dict) and set(value) == CONDITION_KEYS, "use exact conditions JSON schema in docs")
    for key in CONDITION_KEYS-{"outputs", "warmup_seconds"}:
        require(isinstance(value[key], str) and value[key].strip(), f"missing operator condition {key}")
    require(value["color_mode"] == "SDR" and value["power_source"] in ("AC", "battery"), "use matching SDR and AC/battery conditions")
    require(type(value["warmup_seconds"]) is int and value["warmup_seconds"] >= 60, "minimum 60-second warm-up")
    require(isinstance(value["outputs"], dict) and value["outputs"], "record actual output modes")
    for name, row in value["outputs"].items():
        require(isinstance(name, str) and name and isinstance(row, dict)
                and set(row) == {"mode", "scale", "refresh_hz"}, "invalid operator output mode")
        require(isinstance(row["mode"], str) and row["mode"], "record output resolution")
        for key in ("scale", "refresh_hz"):
            require(type(row[key]) in (int,float) and math.isfinite(row[key]) and row[key] > 0, f"invalid operator {key}")


def integer_file(path):
    value = path.read_text().strip()
    require(value.isascii() and value.isdecimal(), f"invalid {path.name} counter")
    return int(value)


def system_supplies(root):
    for entry in sorted(root.iterdir()):
        kind = (entry / "type").read_text().strip()
        # Device-scoped UCSI/peripheral power does not describe system input.
        scope = entry / "scope"
        if scope.is_file() and scope.read_text().strip() == "Device":
            continue
        if kind == "Battery" and (entry / "present").is_file() and integer_file(entry / "present") == 0:
            continue
        yield entry, kind


def observed_power_source(root=Path("/sys/class/power_supply")):
    """External supply presence and system battery status, not estimated watts."""
    online, statuses = [], []
    try:
        for entry, kind in system_supplies(root):
            if kind == "Battery":
                statuses.append((entry / "status").read_text().strip())
            elif (entry / "online").is_file():
                online.append(integer_file(entry / "online"))
        if any(v not in (0, 1) for v in online):
            return None
        if 1 in online:
            if "Discharging" in statuses:
                return "mixed"
            return "AC"
        if statuses and all(v == "Discharging" for v in statuses):
            return "battery"
    except (OSError, ValueError):
        pass
    return None


def battery_sample(root=Path("/sys/class/power_supply"), stamp=None):
    """Only real energy_now in micro-watt-hours, never charge or GPU busy proxies."""
    result = {"monotonic_ns": time.monotonic_ns() if stamp is None else stamp, "batteries": {}}
    for entry, kind in system_supplies(root):
        if kind != "Battery":
            if (entry / "online").is_file():
                require(integer_file(entry / "online") == 0, "external power supply online")
            continue
        require((entry / "status").read_text().strip() == "Discharging", "battery not discharging")
        energy = integer_file(entry / "energy_now")
        require(energy > 0, "battery has no positive energy_now reading")
        full = integer_file(entry / "energy_full") if (entry / "energy_full").is_file() else None
        require(full is None or (0 < energy <= full), "inconsistent battery energy calibration")
        result["batteries"][entry.name] = {"energy_now_uWh": energy, "energy_full_uWh": full}
    require(result["batteries"], "no present discharging battery energy_now counter")
    return result


def battery_result(samples):
    require(len(samples) >= 2, "need start and end energy_now samples")
    first, last = samples[0], samples[-1]
    elapsed_ns = last["monotonic_ns"] - first["monotonic_ns"]
    require(elapsed_ns > 0, "invalid battery sample interval")
    for old, new in zip(samples, samples[1:]):
        require(new["monotonic_ns"] > old["monotonic_ns"], "battery clock discontinuity")
        require(old["batteries"].keys() == new["batteries"].keys(), "battery set changed")
        for name, b in old["batteries"].items():
            a = new["batteries"][name]
            require(a["energy_full_uWh"] == b["energy_full_uWh"], "battery calibration changed")
            require(a["energy_now_uWh"] <= b["energy_now_uWh"], "energy counter increased during discharge")
    total = lambda sample: sum(b["energy_now_uWh"] for b in sample["batteries"].values())
    used = total(first) - total(last)
    require(used > 0, "energy_now resolution insufficient; do not report zero watts")
    return {"evidence": "whole-system battery energy decrease, not GPU power",
            "discharged_uWh": used, "elapsed_seconds": elapsed_ns/1e9,
            "average_battery_discharge_W": used * 3600 * 1000 / elapsed_ns,
            "sample_count": len(samples)}


def observed_settings():
    # Only ordinary readable state. Missing sysfs backlight/platform fields do
    # not justify write access; operator's matched declarations still required.
    backlights = {}
    for p in sorted(Path("/sys/class/backlight").glob("*")):
        try:
            backlights[p.name] = {"actual": integer_file(p/"actual_brightness"),
                                  "max": integer_file(p/"max_brightness")}
        except (OSError, ValueError):
            continue
    profile = Path("/sys/firmware/acpi/platform_profile")
    try:
        value = profile.read_text().strip()
    except OSError:
        value = None
    return {"backlight": backlights, "platform_profile": value}


def work_delta(before, after, conditions, scenario, backend):
    require(before.keys() == after.keys() == conditions["outputs"].keys(), "output topology changed or differs from declaration")
    outputs = {}
    for name in sorted(before):
        a, b = before[name], after[name]
        nominal = conditions["outputs"][name]["refresh_hz"]
        require(abs(a["refresh-Hz"]-b["refresh-Hz"]) <= 0.02 and abs(a["refresh-Hz"]-nominal) <= 0.2,
                f"{name}: unmatched or changed configured refresh")
        delta = {key: b[key]-a[key] for key in COUNTERS}
        attribution = {}
        for group, fields in ATTRIBUTION_GROUPS.items():
            available = attribution_present(a, fields)
            require(available == attribution_present(b, fields),
                    f"{name}: {group} attribution availability changed")
            attribution[group] = "available" if available else "N/A"
            if available:
                counters = fields
                if fields == ADAPTIVE_FIELDS:
                    require(a["adaptive-queue-enabled"] == b["adaptive-queue-enabled"],
                            f"{name}: adaptive queue mode changed")
                    counters = ADAPTIVE_COUNTERS
                delta.update({key:b[key]-a[key] for key in counters})
        if any(key in a or key in b for key in TIMING_COUNTERS+("shadow-enabled",)):
            require(all(key in a and key in b for key in TIMING_COUNTERS+("shadow-enabled",))
                    and a["shadow-enabled"] == b["shadow-enabled"] in (0,1),
                    f"{name}: timing schema/shadow mode changed")
            delta.update({key:b[key]-a[key] for key in TIMING_COUNTERS})
            if a["shadow-enabled"]:
                require(all(key in a and key in b for key in SHADOW_COUNTERS+("shadow-replay",)),
                        f"{name}: incomplete shadow observation")
                delta.update({key:b[key]-a[key] for key in SHADOW_COUNTERS})
        if any(key in a or key in b for key in EARLIER_BUDGET_FIELDS):
            require(all(key in a and key in b for key in EARLIER_BUDGET_FIELDS)
                    and a["earlier-budget-enabled"] == b["earlier-budget-enabled"] in (0,1),
                    f"{name}: earlier-budget mode changed")
            delta["earlier-budget-frames"] = b["earlier-budget-frames"]-a["earlier-budget-frames"]
        require(delta["duration-ms"] > 0 and min(delta.values()) >= 0, f"{name}: output/counter reset")
        if scenario == "composited":
            require(delta["direct-scanout-frames"] == delta["overlay-frames"] == 0,
                    f"{name}: forced-composited route not isolated")
        if backend == "vulkan":
            # Current Vulkan native route deliberately does not admit unsafe
            # scanout/promotion; never enable it for the energy observation.
            require(delta["direct-scanout-frames"] == delta["overlay-frames"] == 0,
                    f"{name}: unexpected Vulkan direct/overlay route")
        outputs[name] = {"delta": delta, "before_gauges": {key:a[key] for key in GAUGES},
                         "after_gauges": {key:b[key] for key in GAUGES},
                         "refresh_hz": a["refresh-Hz"], "pacing_hz": [a["pacing-Hz"], b["pacing-Hz"]],
                         "attribution_availability": attribution}
        if attribution["adaptive-queue"] == "available":
            outputs[name]["adaptive_queue_enabled"] = a["adaptive-queue-enabled"]
        if "earlier-budget-enabled" in a:
            outputs[name]["earlier_budget_enabled"] = a["earlier-budget-enabled"]
    if scenario != "idle":
        require(any(o["delta"]["unique-completions"] > 0 for o in outputs.values()), "active workload made no actual display completion progress")
    return outputs


def record(args):
    require(os.geteuid() != 0, "run as the logged-in ordinary Lawn session user, never root")
    require(re.fullmatch(r"[0-9a-f]{40}", args.source_sha) is not None, "exact source SHA required")
    for value in (args.package_sha256,args.binary_sha256):
        require(re.fullmatch(r"[0-9a-f]{64}",value) is not None, "exact package and executable SHA256 required")
    require(args.seconds >= 60, "measure at least 60 seconds; prefer 180+ seconds")
    require(not args.output.exists(), "fresh observation file required")
    conditions = json.loads(args.conditions.read_text())
    verify_conditions(conditions)
    require(not args.battery or conditions["power_source"] == "battery", "battery observation requires discharging session")
    owner = owner_identity()
    require(owner[2] == args.binary_sha256, "running compositor executable differs from expected release")
    settings = observed_settings()
    before = parse_stats(bus_call(owner[0], OBJECT, SERVICE, "OutputStats"))
    start = time.monotonic_ns()
    samples, battery_error = [], None
    def sample_battery():
        nonlocal battery_error
        if args.battery and battery_error is None:
            try:
                samples.append(battery_sample())
            except (OSError, ValueError) as error:
                battery_error = str(error)
    sample_battery()
    deadline = start + args.seconds * 1_000_000_000
    while (remaining := deadline-time.monotonic_ns()) > 0:
        time.sleep(min(15, remaining/1e9))
        sample_battery()
    after = parse_stats(bus_call(owner[0], OBJECT, SERVICE, "OutputStats"))
    end = time.monotonic_ns()
    observed_after = observed_settings()
    same_owner = owner == owner_identity()
    observation = {"schema": 1, "source_sha": args.source_sha, "package_sha256": args.package_sha256,
                   "running_executable_sha256": owner[2], "operator_renderer": args.backend,
                   "scenario": args.scenario, "requested_seconds": args.seconds,
                   "elapsed_seconds": (end-start)/1e9, "conditions":conditions,
                   "settings_before":settings,"settings_after":observed_after,
                   "output_stats_before":before,"output_stats_after":after,
                   "upload_telemetry": "N/A: no cumulative uploads in OutputStats; use actual software upload fixtures",
                   "battery": None, "battery_unavailable": battery_error if args.battery else "not requested"}
    if args.variant:
        observation["operator_variant"] = args.variant
    if args.battery:
        observation["battery_samples"] = samples
    if args.battery and battery_error is None:
        try:
            observation["battery"] = battery_result(samples)
        except ValueError as error:
            observation["battery_unavailable"] = str(error)
    try:
        require(same_owner, "compositor service/executable changed during observation")
        require(settings == observed_after, "observed brightness/platform settings changed")
        observation["per_output_work"] = work_delta(before,after,conditions,args.scenario,args.backend)
        observation["valid"] = True
    except ValueError as error:
        observation["valid"] = False
        observation["invalid_reason"] = str(error)
    with args.output.open("x") as f:
        json.dump(observation,f,sort_keys=True,indent=2); f.write("\n")
    require(observation["valid"], observation.get("invalid_reason"))
    print("Observation saved; backend label operator-selected, no GPU wattage estimate")


BUILD_KEYS = ("source_sha","package_sha256","running_executable_sha256")


def pair(gles,vulkan):
    return compare_pair(gles,vulkan,same_renderer=False)


def pair_same_renderer(baseline,candidate):
    return compare_pair(baseline,candidate,same_renderer=True)


def compare_pair(gles,vulkan,same_renderer):
    require(gles.get("valid") and vulkan.get("valid"), "both observations must be valid")
    verify_conditions(gles["conditions"]); verify_conditions(vulkan["conditions"])
    for observation in (gles, vulkan):
        require(observation["settings_before"] == observation["settings_after"], "observed settings changed within interval")
        require(type(observation["elapsed_seconds"]) in (int,float)
                and math.isfinite(observation["elapsed_seconds"])
                and observation["elapsed_seconds"] > 0, "invalid observation duration")
    keys=("schema","scenario","requested_seconds","conditions","settings_before","settings_after")
    if same_renderer:
        require(gles["operator_renderer"]==vulkan["operator_renderer"] in ("gles","vulkan"),
                "same-renderer comparison requires identical declared backend")
        for row in (gles,vulkan):
            for key,length in zip(BUILD_KEYS,(40,64,64)):
                require(isinstance(row[key],str) and re.fullmatch(r"[0-9a-f]{"+str(length)+"}",row[key]),
                        f"invalid exact build identity: {key}")
        if all(gles[key]==vulkan[key] for key in BUILD_KEYS):
            a,b=(row.get("operator_variant") for row in (gles,vulkan))
            require(isinstance(a,str) and isinstance(b,str) and a.strip() and b.strip() and a!=b,
                    "same build requires distinct declared --variant labels")
        labels=("baseline","candidate")
    else:
        require(gles["operator_renderer"] == "gles" and vulkan["operator_renderer"] == "vulkan",
                "expected GLES then Vulkan observations")
        keys+=BUILD_KEYS
        labels=("gles","vulkan")
    for key in keys:
        require(gles[key] == vulkan[key], f"unmatched pair condition: {key}")
    require(abs(gles["elapsed_seconds"]-vulkan["elapsed_seconds"]) <= 0.02*gles["requested_seconds"], "unmatched measured durations; repeat pair")
    work = {}
    for profile,row in zip(labels,(gles,vulkan)):
        work[profile] = work_delta(row["output_stats_before"], row["output_stats_after"],
                                   row["conditions"],row["scenario"],row["operator_renderer"])
    first,second=labels
    for name in work[first]:
        require(abs(work[first][name]["refresh_hz"]-work[second][name]["refresh_hz"]) <= 0.02,
                "unmatched configured output refresh")
    result = {"scenario":gles["scenario"],"per_output_work":work,
              "elapsed_seconds":{label:row["elapsed_seconds"] for label,row in zip(labels,(gles,vulkan))},
              "upload_telemetry":gles["upload_telemetry"],"battery":None,
              "interpretation":"work counts and whole-system battery only; route differences may explain fullscreen results, not intrinsic GPU API energy"}
    # Preserve per-leg deltas even across old and new traces, but never
    # present a one-sided group as an improvement over a zero baseline.
    result["attribution_comparability"] = {}
    for name in work[first]:
        availability = {}
        for group in ATTRIBUTION_GROUPS:
            legs = [label for label in labels
                    if work[label][name]["attribution_availability"][group] == "N/A"]
            availability[group] = "N/A: missing from "+", ".join(legs) if legs else "available in both"
        result["attribution_comparability"][name] = availability
    if same_renderer:
        result["operator_renderer"]=gles["operator_renderer"]
        result["builds"]={label:{key:row[key] for key in BUILD_KEYS} |
                           {"operator_variant":row.get("operator_variant")} for label,row in zip(labels,(gles,vulkan))}
        result["interpretation"]=("same declared renderer, matching measured/declared conditions; compare actual cadence/work "
                                  "before energy; shadow overruns are budget predictions, not hypothetical flips")
    else:
        result["source_sha"]=gles["source_sha"]
    if gles["battery"] is not None and vulkan["battery"] is not None:
        # Recompute from the recorded actual discharging readings, not a CPU/GPU
        # busy percentage or a standalone reported average.
        result["battery"]={label:battery_result(row["battery_samples"]) for label,row in zip(labels,(gles,vulkan))}
    return result


class MetadataTests(unittest.TestCase):
    """Synthetic battery-format fixtures only; not measurements."""
    def test_valid_discharge_formula_and_reject_invalid(self):
        def sample(t,energy):
            return {"monotonic_ns":t,"batteries":{"BAT0":{"energy_now_uWh":energy,"energy_full_uWh":10000000}}}
        before=sample(1,9000000); after=sample(3600000001,8999000)
        self.assertEqual(battery_result([before,after])["average_battery_discharge_W"],1)
        for invalid in ([before,before],[before,sample(3600000001,9000000)],[before,sample(3600000001,9001000)]):
            with self.assertRaises(ValueError): battery_result(invalid)
        after["batteries"]["BAT0"]["energy_full_uWh"]-=1
        with self.assertRaises(ValueError): battery_result([before,after])

    def test_battery_counter_requires_energy_and_discharge(self):
        import tempfile
        with tempfile.TemporaryDirectory() as directory:
            root=Path(directory); b=root/"BAT0";b.mkdir()
            for name,value in {"type":"Battery","present":"1","status":"Charging","charge_now":"123","energy_now":"500","energy_full":"1000"}.items():
                (b/name).write_text(value)
            with self.assertRaises(ValueError): battery_sample(root,1)
            (b/"status").write_text("Discharging")
            self.assertEqual(battery_sample(root,1)["batteries"]["BAT0"]["energy_now_uWh"],500)
            ac=root/"AC";ac.mkdir();(ac/"type").write_text("Mains");(ac/"online").write_text("1")
            with self.assertRaises(ValueError): battery_sample(root,1)
            (ac/"online").write_text("0");(b/"energy_now").unlink()
            with self.assertRaises(OSError): battery_sample(root,1)

    def test_device_scope_power_is_not_system_input(self):
        import tempfile
        with tempfile.TemporaryDirectory() as directory:
            root=Path(directory)
            for name,fields in {
                "BAT1":{"type":"Battery","status":"Discharging","energy_now":"500","energy_full":"1000"},
                "ACAD":{"type":"Mains","online":"0"},
                "ucsi-source-psy-USBC000:002":{"type":"USB","online":"1","scope":"Device","status":"Charging"},
                "wireless-headset":{"type":"Battery","scope":"Device","status":"Charging"},
            }.items():
                entry=root/name; entry.mkdir()
                for key,value in fields.items():
                    (entry/key).write_text(value)
            result=battery_sample(root,1)
            self.assertEqual(list(result["batteries"]),["BAT1"])
            scope=root/"ucsi-source-psy-USBC000:002"/"scope"
            for unproved in ("System","Unknown"):
                scope.write_text(unproved)
                with self.assertRaises(ValueError):
                    battery_sample(root,1)
            scope.unlink()
            with self.assertRaises(ValueError):
                battery_sample(root,1)

    def test_shadow_wire_validation_and_optional_comparisons(self):
        counters=dict.fromkeys(COUNTERS+GAUGES+(
            "fixed-measured-presents","fixed-measured-misses","fixed-measured-late-demand",
            "fixed-unobservable-presents","fixed-completion-late-without-stamp",
            "shadow-eligible","shadow-excluded","shadow-compared","shadow-baseline-overruns",
            "shadow-conditional-overruns"),0)
        counters.update({"duration-ms":10,"shadow-enabled":1,"refresh-Hz":60,"pacing-Hz":60})
        row="Output scheduling eDP-1 "+ " ".join(f"{key} {value}" for key,value in counters.items())
        valid="1:2:Composited:GpuMark:1000000:2000000:10000000:10000000:10000000:3333333:-"
        def parse(replay):
            return parse_stats("as 1 "+shlex.quote(row+" shadow-replay "+replay))
        parsed=parse(valid)["eDP-1"]
        self.assertEqual(parsed["shadow-replay"][0]["frame"],1)
        self.assertIsNone(parsed["shadow-replay"][0]["conditional_budget"])
        for malformed in (valid.replace("GpuMark","invented"), valid+";"+valid, valid.replace(":2000000:",":20000000:")):
            with self.assertRaises(ValueError):
                parse(malformed)
        old={"eDP-1":parsed}
        new={"eDP-1":parsed|{"duration-ms":1010,"unique-completions":1,
                                "fixed-measured-presents":1,"shadow-eligible":1}}
        delta=work_delta(old,new,{"outputs":{"eDP-1":{"refresh_hz":60}}},"composited","gles")["eDP-1"]["delta"]
        self.assertEqual(delta["fixed-measured-presents"],1)
        self.assertEqual(delta["shadow-eligible"],1)

    def test_output_route_and_missing_counters(self):
        state=dict.fromkeys(COUNTERS+GAUGES,0);state.update({"refresh-Hz":60.0,"pacing-Hz":60.0})
        old={"eDP-1":state}; after={"eDP-1":state|{"duration-ms":1000,"KMS-commits":1,"unique-completions":1,"direct-scanout-frames":1}}
        conditions={"outputs":{"eDP-1":{"refresh_hz":60}}}
        self.assertEqual(work_delta(old,after,conditions,"fullscreen","gles")["eDP-1"]["delta"]["direct-scanout-frames"],1)
        with self.assertRaises(ValueError): work_delta(old,after,conditions,"composited","gles")
        with self.assertRaises(ValueError): work_delta(old,after,conditions,"fullscreen","vulkan")
        with self.assertRaises(ValueError): parse_stats('as 1 "Output scheduling eDP-1 duration-ms 10"')

    def test_earlier_budget_observation_requires_complete_stable_mode(self):
        counters=dict.fromkeys(COUNTERS+GAUGES+TIMING_COUNTERS+SHADOW_COUNTERS,0)
        counters.update({"duration-ms":10,"shadow-enabled":1,"refresh-Hz":60,"pacing-Hz":60})
        row="Output scheduling eDP-1 "+ " ".join(f"{key} {value}" for key,value in counters.items())
        def parse(suffix):
            return parse_stats("as 1 "+shlex.quote(row+" shadow-replay - "+suffix))
        old=parse("earlier-budget-enabled 1 earlier-budget-frames 3")
        after={"eDP-1": old["eDP-1"] | {"duration-ms":1000,"unique-completions":1,"earlier-budget-frames":5}}
        conditions={"outputs":{"eDP-1":{"refresh_hz":60}}}
        observed=work_delta(old,after,conditions,"composited","gles")["eDP-1"]
        self.assertEqual(observed["delta"]["earlier-budget-frames"],2)
        self.assertEqual(observed["earlier_budget_enabled"],1)
        for bad in ("earlier-budget-enabled 1", "earlier-budget-enabled 2 earlier-budget-frames 3"):
            with self.assertRaises(ValueError): parse(bad)
        after["eDP-1"]["earlier-budget-enabled"]=0
        with self.assertRaises(ValueError): work_delta(old,after,conditions,"composited","gles")

    def attribution_trace(self, duration=1000, requests=8, suffix=""):
        counters = dict.fromkeys(COUNTERS+GAUGES, 0)
        counters.update({"duration-ms": duration, "requests": requests,
                         "refresh-Hz": 60.0, "pacing-Hz": 60.0})
        row = "Output scheduling eDP-1 "+ " ".join(f"{key} {value}" for key,value in counters.items())
        return "as 1 "+shlex.quote(row+" "+suffix)

    def test_current_attribution_wire_and_legacy_absence(self):
        # Exact field names and positional layout used by the native Rust
        # wire. Fixture values are synthetic, not a physical measurement.
        first_suffix = (
            "reasons startup/resume/scene/surface/decoration 1 0 2 3 2 "
            "plan-copies-only 2 damage-clips-accepted 1 adaptive-queue-enabled 1 "
            "adaptive-healthy-samples 4 adaptive-downshifts 1 adaptive-upshifts 0"
        )
        last_suffix = (
            "reasons startup/resume/scene/surface/decoration 1 0 3 5 3 "
            "plan-copies-only 5 damage-clips-accepted 3 adaptive-queue-enabled 1 "
            "adaptive-healthy-samples 6 adaptive-downshifts 1 adaptive-upshifts 1"
        )
        old = parse_stats(self.attribution_trace(suffix=first_suffix))
        new = parse_stats(self.attribution_trace(2000, 12, last_suffix))
        conditions = {"outputs":{"eDP-1":{"refresh_hz":60}}}
        work = work_delta(old,new,conditions,"idle","gles")["eDP-1"]
        self.assertEqual(work["attribution_availability"], dict.fromkeys(ATTRIBUTION_GROUPS,"available"))
        self.assertEqual(work["adaptive_queue_enabled"], 1)
        self.assertEqual([work["delta"][key] for key in REASON_COUNTERS], [0,0,1,2,1])
        self.assertEqual(work["delta"]["plan-copies-only"], 3)
        self.assertEqual(work["delta"]["damage-clips-accepted"], 2)
        self.assertEqual([work["delta"][key] for key in ADAPTIVE_COUNTERS], [2,0,1])
        self.assertNotIn("adaptive-queue-enabled",work["delta"])
        legacy_old = parse_stats(self.attribution_trace())
        legacy_new = parse_stats(self.attribution_trace(2000,12))
        legacy_work = work_delta(legacy_old,legacy_new,conditions,"idle","gles")["eDP-1"]
        self.assertEqual(legacy_work["attribution_availability"], dict.fromkeys(ATTRIBUTION_GROUPS,"N/A"))
        self.assertNotIn("adaptive_queue_enabled",legacy_work)
        for fields in ATTRIBUTION_GROUPS.values():
            for key in fields:
                self.assertNotIn(key,legacy_work["delta"])
        # Different historical subsets are legitimate complete records.
        isolated = parse_stats(self.attribution_trace(suffix="plan-copies-only 0"))
        later = parse_stats(self.attribution_trace(2000,12,"plan-copies-only 2"))
        isolated_work = work_delta(isolated,later,conditions,"idle","gles")["eDP-1"]
        self.assertEqual(isolated_work["delta"]["plan-copies-only"],2)
        self.assertEqual(isolated_work["attribution_availability"]["damage-clips"],"N/A")

    def test_attribution_rejects_partial_or_malformed_wire(self):
        reason = "reasons startup/resume/scene/surface/decoration 1 0 2 3 2"
        adaptive = "adaptive-queue-enabled 1 adaptive-healthy-samples 1 adaptive-downshifts 0 adaptive-upshifts 0"
        malformed = [
            "reasons", "startup/resume/scene/surface/decoration 1 0 2 3 2",
            "reasons startup/scene/resume/surface/decoration 1 0 2 3 2",
            reason.rsplit(" ",1)[0], reason+" 0", reason+" -1",
            reason+" "+reason, reason.replace("1 0","-1 0"),
            reason.replace("1 0","١ 0"), reason.replace("1 0","2 0"),
            reason.replace("1 0",str(MAX_U64+1)+" 0"),
            "plan-copies-only", "plan-copies-only -1", "plan-copies-only 1.5",
            "plan-copies-only 1 plan-copies-only 2",
            "damage-clips-accepted "+str(MAX_U64+1),
            "damage-clips-accepted 1 damage-clips-accepted 1",
            adaptive.rsplit(" ",2)[0], adaptive.replace("enabled 1","enabled 2"),
            adaptive+" adaptive-upshifts 0",
        ]
        for suffix in malformed:
            with self.subTest(suffix=suffix), self.assertRaises(ValueError):
                parse_stats(self.attribution_trace(suffix=suffix))

    def test_attribution_rejects_endpoint_changes_resets_and_invalid_saved_values(self):
        suffix = (
            "reasons startup/resume/scene/surface/decoration 1 0 2 3 2 "
            "plan-copies-only 2 damage-clips-accepted 1 adaptive-queue-enabled 1 "
            "adaptive-healthy-samples 4 adaptive-downshifts 1 adaptive-upshifts 0"
        )
        old = parse_stats(self.attribution_trace(suffix=suffix))
        new = old["eDP-1"] | {"duration-ms":2000,"requests":9,"request-surface":4}
        conditions = {"outputs":{"eDP-1":{"refresh_hz":60}}}
        def delta(after):
            return work_delta(old,{"eDP-1":after},conditions,"idle","gles")
        for group,fields in ATTRIBUTION_GROUPS.items():
            for key in fields:
                with self.subTest(group=group,key=key), self.assertRaises(ValueError):
                    delta({k:v for k,v in new.items() if k!=key})
            without = {k:v for k,v in new.items() if k not in fields}
            with self.subTest(group=group,endpoint="absent"), self.assertRaises(ValueError):
                delta(without)
        for change in (
            {"plan-copies-only":1}, {"damage-clips-accepted":0},
            {"adaptive-healthy-samples":3}, {"adaptive-downshifts":0},
            {"adaptive-upshifts":-1}, {"adaptive-queue-enabled":0},
            {"request-startup":0,"request-surface":5}, # sum still correct, old counter reset
            {"request-startup":0}, {"plan-copies-only":True},
            {"damage-clips-accepted":1.0}, {"adaptive-downshifts":"1"},
            {"plan-copies-only":MAX_U64+1},
        ):
            with self.subTest(change=change), self.assertRaises(ValueError):
                delta(new|change)
        # Availability appearing only at the second endpoint is equally invalid.
        legacy = parse_stats(self.attribution_trace())
        with self.assertRaises(ValueError):
            work_delta(legacy,{"eDP-1":new},conditions,"idle","gles")

    def test_same_gles_aba_pairs_keep_one_sided_attribution_unavailable(self):
        conditions = {"workload_id":"synthetic fixture","outputs":{"eDP-1":{"mode":"1x1","scale":1,"refresh_hz":60}},
                      "brightness":"fixture","power_profile":"balanced","power_source":"AC",
                      "warmup_seconds":60,"color_mode":"SDR","background":"fixture"}
        old = parse_stats(self.attribution_trace())
        def sample(variant, before, after):
            return {"valid":True,"schema":1,"source_sha":"a"*40,"package_sha256":"b"*64,
                    "running_executable_sha256":"c"*64,"operator_renderer":"gles","operator_variant":variant,
                    "scenario":"idle","requested_seconds":180,"elapsed_seconds":180.0,
                    "conditions":conditions,"settings_before":{},"settings_after":{},
                    "output_stats_before":before,"output_stats_after":after,
                    "upload_telemetry":"fixture N/A","battery":None}
        a1 = sample("baseline",old,parse_stats(self.attribution_trace(181000,8)))
        a2 = sample("baseline",old,parse_stats(self.attribution_trace(181000,9)))
        b = sample("candidate",parse_stats(self.attribution_trace(suffix="plan-copies-only 0")),
                   parse_stats(self.attribution_trace(181000,8,"plan-copies-only 3")))
        for baseline in (a1,a2):
            paired = pair_same_renderer(baseline,b)
            self.assertEqual(paired["operator_renderer"],"gles")
            compare = paired["attribution_comparability"]["eDP-1"]
            self.assertEqual(compare["copy-only"],"N/A: missing from baseline")
            self.assertEqual(compare["request-reasons"],"N/A: missing from baseline, candidate")
            self.assertNotIn("plan-copies-only",paired["per_output_work"]["baseline"]["eDP-1"]["delta"])
            self.assertEqual(paired["per_output_work"]["candidate"]["eDP-1"]["delta"]["plan-copies-only"],3)
        reversed_pair = pair_same_renderer(b,a1)
        self.assertEqual(reversed_pair["attribution_comparability"]["eDP-1"]["copy-only"],"N/A: missing from candidate")
        b_other = b|{"operator_variant":"other candidate"}
        self.assertEqual(pair_same_renderer(b,b_other)["attribution_comparability"]["eDP-1"]["copy-only"],
                         "available in both")
        with self.assertRaises(ValueError):
            pair_same_renderer(a1,a2) # the same build and same variant is not a treatment pair

    def test_pair_requires_matched_declared_and_observed_conditions(self):
        # Synthetic parser records only, not assertion of a real power test.
        conditions = {"workload_id":"fixture", "outputs":{"eDP-1":{"mode":"1x1","scale":1,"refresh_hz":60}},
                      "brightness":"fixture", "power_profile":"balanced", "power_source":"AC",
                      "warmup_seconds":60,"color_mode":"SDR","background":"fixture"}
        old = dict.fromkeys(COUNTERS+GAUGES,0) | {"refresh-Hz":60.0,"pacing-Hz":60.0}
        def sample(backend):
            return {"valid":True,"schema":1,"source_sha":"a"*40,"package_sha256":"b"*64,
                    "running_executable_sha256":"c"*64,"scenario":"fullscreen","requested_seconds":180,
                    "elapsed_seconds":180.0,"conditions":conditions,"settings_before":{},"settings_after":{},
                    "operator_renderer":backend,"output_stats_before":{"eDP-1":old},
                    "output_stats_after":{"eDP-1":old|{"duration-ms":180000,"KMS-commits":1,"unique-completions":1,
                    "direct-scanout-frames":int(backend=="gles")}},"upload_telemetry":"fixture N/A","battery":None}
        g,v=sample("gles"),sample("vulkan")
        result=pair(g,v)
        self.assertIsNone(result["battery"])
        self.assertEqual(result["per_output_work"]["gles"]["eDP-1"]["delta"]["direct-scanout-frames"],1)
        # Compare the same renderer explicitly, allowing different exact
        # build identities but requiring identical conditions.
        candidate=g|{"source_sha":"d"*40,"package_sha256":"e"*64,"running_executable_sha256":"f"*64}
        same=pair_same_renderer(g,candidate)
        self.assertEqual(same["operator_renderer"],"gles")
        self.assertEqual(same["builds"]["candidate"]["source_sha"],"d"*40)
        for invalid in (v,g,candidate|{"running_executable_sha256":"not-a-hash"},
                        candidate|{"conditions":conditions|{"brightness":"changed"}}):
            with self.assertRaises(ValueError):
                pair_same_renderer(g,invalid)
        pair_same_renderer(g|{"operator_variant":"baseline"},g|{"operator_variant":"experiment"})
        for altered in (v|{"running_executable_sha256":"d"*64},v|{"conditions":conditions|{"brightness":"different"}},v|{"elapsed_seconds":200.0}):
            with self.assertRaises(ValueError): pair(g,altered)


def main():
    if sys.argv[1:] == ["--self-test"]:
        unittest.main(argv=[sys.argv[0]])
    p=argparse.ArgumentParser(description=__doc__)
    sub=p.add_subparsers(dest="command",required=True)
    sample=sub.add_parser("record")
    for key in ("source-sha","package-sha256","binary-sha256"):
        sample.add_argument("--"+key,required=True)
    sample.add_argument("--backend",choices=("gles","vulkan"),required=True)
    sample.add_argument("--scenario",choices=("idle","composited","fullscreen"),required=True)
    sample.add_argument("--seconds",type=int,default=180)
    sample.add_argument("--conditions",type=Path,required=True)
    sample.add_argument("--output",type=Path,required=True)
    sample.add_argument("--battery",action="store_true")
    sample.add_argument("--variant",help="operator-declared policy/variant (required for same-build differences)")
    compare=sub.add_parser("compare");compare.add_argument("gles",type=Path);compare.add_argument("vulkan",type=Path)
    same=sub.add_parser("compare-same-renderer")
    same.add_argument("baseline",type=Path);same.add_argument("candidate",type=Path)
    args=p.parse_args()
    try:
        if args.command == "record": record(args)
        elif args.command == "compare": print(json.dumps(pair(json.loads(args.gles.read_text()),json.loads(args.vulkan.read_text())),sort_keys=True,indent=2))
        else: print(json.dumps(pair_same_renderer(json.loads(args.baseline.read_text()),json.loads(args.candidate.read_text())),sort_keys=True,indent=2))
    except (OSError,ValueError,subprocess.SubprocessError,KeyError) as error:
        sys.exit(f"LAPTOP_OBSERVATION_UNAVAILABLE: {error}")

if __name__ == "__main__": main()
