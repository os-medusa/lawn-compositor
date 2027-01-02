# SPDX-License-Identifier: GPL-3.0-only
"""Read-only process/device samples coordinated with the existing Lawn observer."""
import json
from itertools import islice
import os
from pathlib import Path
import re
import runpy
import stat
import subprocess
import tempfile
import time

OBS = None
LIMIT = 16 * 1024 * 1024
READ_ERRORS = (OSError, ValueError, KeyError, subprocess.SubprocessError)


def observer():
    global OBS
    if OBS is None:
        OBS = runpy.run_path(str(Path(__file__).resolve().parents[1] /
                                 "ci/observe-laptop-work.py"))
    return OBS


def require(ok, message):
    if not ok:
        raise ValueError(message)


def bounded(path, limit):
    with path.open("rb") as f:
        data = f.read(limit + 1)
    require(len(data) <= limit, "oversized data file")
    return data


def load(path):
    return json.loads(bounded(path, LIMIT))


def numeric(path):
    try:
        value = bounded(path, 128).strip()
        if value.isdigit():
            n = int(value)
            if n < 2**64:
                return n
    except READ_ERRORS:
        pass
    return None


def process_stat(path):
    # comm can contain spaces and parentheses; it is not evidence.
    fields = bounded(path / "stat", 65536).rsplit(b")", 1)[1].split()
    return int(fields[19]), int(fields[11]), int(fields[12])


def kernel_fields(path, keys):
    result = {}
    for line in bounded(path, 65536).splitlines():
        field, _, raw = line.partition(b":")
        if field not in keys:
            continue
        parts = raw.split()
        if len(parts) == 2 and parts[1] == b"kB" and parts[0].isdigit():
            result[keys[field]] = int(parts[0]) * 1024
        elif len(parts) == 1 and parts[0].isdigit():
            result[keys[field]] = int(parts[0])
    return result


def process_sample(proc, pss):
    now = time.monotonic_ns()
    epoch, user, system = process_stat(proc)
    try:
        memory = kernel_fields(proc / "status", {b"VmRSS": "rss_bytes"})
    except READ_ERRORS:
        memory = {}
    rollup = {}
    if pss:
        try:
            rollup = kernel_fields(proc / "smaps_rollup", {b"Rss": "rss_bytes", b"Pss": "pss_bytes"})
        except READ_ERRORS:
            pass
    if "rss_bytes" in rollup:
        memory = rollup
    else:
        memory["pss_bytes"] = None
    memory.setdefault("rss_bytes", None)
    memory.setdefault("pss_bytes", None)
    threads = {}
    try:
        tasks = tuple(islice((proc / "task").iterdir(), 4097))
    except OSError:
        tasks = ()
    for i, task in enumerate(tasks):
        require(i < 4096, "too many compositor threads")
        try:
            task_epoch = process_stat(task)[0]
            ctx = kernel_fields(task / "status", {b"voluntary_ctxt_switches": "voluntary",
                                                   b"nonvoluntary_ctxt_switches": "involuntary"})
            if len(ctx) == 2:
                threads[(task.name, task_epoch)] = ctx
        except READ_ERRORS:
            continue
    return {"time_ns": now, "user_ticks": user, "system_ticks": system,
            "rss_source": "smaps_rollup" if "rss_bytes" in rollup else "status.VmRSS",
            **memory}, threads, epoch


def drm_devices(proc, sysfs=Path("/sys/dev/char")):
    """From character device descriptors of this process only; never all GPUs."""
    nodes = set()
    for i, fd in enumerate((proc / "fd").iterdir()):
        require(i < 16384, "too many compositor descriptors")
        try:
            st = fd.stat()
            if stat.S_ISCHR(st.st_mode) and os.major(st.st_rdev) == 226:
                nodes.add(st.st_rdev)
        except FileNotFoundError:
            continue
        except ProcessLookupError:
            continue
    paths = set()
    for node in nodes:
        device = sysfs / f"226:{os.minor(node)}" / "device"
        try:
            device = device.resolve(strict=True)
            if (device / "drm").is_dir():
                paths.add(device)
        except OSError:
            continue
    require(len(paths) <= 16, "too many compositor DRM devices")
    return paths


def gpu_sample(device):
    # AMD sysfs names carry device-wide figures, not per-compositor allocations.
    # HWMON energy*_input ABI is microjoules; only use explicit cumulative counters.
    def value(name):
        return numeric(device / name)

    sensors = {}
    for i, path in enumerate(sorted(device.glob("hwmon/hwmon*/energy*_input"))):
        require(i < 64, "too many GPU energy sensors")
        if not re.fullmatch(r"energy[1-9][0-9]*_input", path.name):
            continue
        sensor = path.parent.name + "/" + path.name
        energy = numeric(path)
        if energy is not None:
            sensors[sensor] = energy
    busy = value("gpu_busy_percent")
    return {"time_ns": time.monotonic_ns(),
            "vendor": hex_id(device / "vendor"),
            "device": hex_id(device / "device"),
            "busy_percent": busy if busy is not None and busy <= 100 else None,
            **{name + "_bytes": value("mem_info_" + name)
               for name in ("vram_used", "vram_total", "gtt_used", "gtt_total")},
            "energy_uJ": sensors}


def hex_id(path):
    try:
        value = bounded(path, 32).strip()
        if re.fullmatch(rb"0x[0-9a-fA-F]{4}", value):
            return value.decode().lower()
    except OSError:
        pass
    return None


def distribution(values):
    if not values or any(v is None for v in values):
        return None
    return {"samples": len(values), "mean": sum(values) / len(values), "max": max(values)}


def process_result(samples, thread_samples, hz, pss):
    first, last = samples[0], samples[-1]
    elapsed = (last["time_ns"] - first["time_ns"]) / 1e9
    require(elapsed > 0, "invalid process sample interval")
    result = {"cpu_percent_of_one_core": {}, "context_switches": None}
    for key in ("user_ticks", "system_ticks"):
        require(all(b[key] >= a[key] for a, b in zip(samples, samples[1:])),
                "process CPU counter reset")
        result["cpu_percent_of_one_core"][key[:-6]] = (last[key] - first[key]) / hz / elapsed * 100
    result["rss_bytes"] = distribution([s["rss_bytes"] for s in samples]) if len({s["rss_source"] for s in samples}) == 1 else None
    result["rss_source"] = first["rss_source"] if result["rss_bytes"] is not None else None
    result["pss_bytes"] = distribution([s["pss_bytes"] for s in samples])
    result["pss_requested"] = pss
    # Snapshot-surviving threads, not a claim about short-lived threads between samples.
    common = set.intersection(*(set(t) for t in thread_samples))
    if common:
        totals = {}
        for key in ("voluntary", "involuntary"):
            require(all(b[t][key] >= a[t][key] for a,b in zip(thread_samples, thread_samples[1:]) for t in common),
                    "context switch counter reset")
            totals[key + "_per_second"] = sum(thread_samples[-1][t][key] - thread_samples[0][t][key] for t in common) / elapsed
        result["context_switches"] = {"observed_surviving_threads": len(common),
                                      "all_observed_threads": len(set.union(*(set(t) for t in thread_samples))),
                                      **totals}
    return result


def gpu_result(samples):
    require(samples, "no GPU samples")
    devices = set(samples[0])
    require(all(set(row) == devices for row in samples), "DRM device set changed")
    result = {}
    for device in sorted(devices):
        readings = [row[device] for row in samples]
        a, b = readings[0], readings[-1]
        require(all((r["vendor"], r["device"]) == (a["vendor"], a["device"]) for r in readings), "GPU identity changed")
        result[device] = {key: a[key] for key in ("vendor", "device")}
        for field in ("busy_percent", "vram_used_bytes", "vram_total_bytes", "gtt_used_bytes", "gtt_total_bytes"):
            values = [r[field] for r in readings]
            if field.endswith("_total_bytes") and len(set(values)) != 1:
                raise ValueError("GPU memory total changed")
            result[device][field] = distribution(values)
        energy = {}
        for sensor in sorted(set.intersection(*(set(r["energy_uJ"]) for r in readings))):
            values = [r["energy_uJ"][sensor] for r in readings]
            elapsed = (b["time_ns"] - a["time_ns"]) / 1e9
            if elapsed <= 0 or values[-1] <= values[0] or any(y < x for x, y in zip(values, values[1:])):
                continue
            delta = values[-1] - values[0]
            energy[sensor] = {"delta_uJ": delta, "seconds": elapsed,
                              "average_counter_domain_W": delta / 1e6 / elapsed}
        result[device]["energy"] = energy
    return result


def add_options(parser):
    parser.add_argument("--seconds", type=int, default=180)
    parser.add_argument("--interval", type=int, default=5, help="sampling interval in seconds")
    parser.add_argument("--pss", action="store_true", help="also read per-process smaps_rollup")
    parser.add_argument("--battery", action="store_true", help="measure actual battery energy decrease")
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--conditions", type=Path, required=True,
                        help="operator-declared workload and matched settings JSON (see profiling.md)")
    parser.add_argument("--scenario", choices=("idle", "composited", "fullscreen"), required=True)
    parser.add_argument("--backend", choices=("gles", "vulkan"), default="gles")


def frame_snapshot(obs, proc):
    owner = obs["owner_identity"](expected_pid=int(proc.name))
    before = time.monotonic_ns()
    counters = obs["parse_stats"](obs["bus_call"](owner[0], obs["OBJECT"], obs["SERVICE"], "OutputStats"))
    require(len(counters) <= 32, "too many output rows")
    return owner, counters, before, time.monotonic_ns()


def save(path, data):
    raw = json.dumps(data, indent=2, allow_nan=False, sort_keys=True).encode() + b"\n"
    require(len(raw) <= LIMIT, "oversized diagnostics result")
    with tempfile.TemporaryDirectory(dir=path.parent, prefix=".lawn-diag-") as temp:
        private = Path(temp) / "result"
        with os.fdopen(os.open(private, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600), "wb") as f:
            f.write(raw)
        os.link(private, path)


def record(args, proc, check):
    obs = observer()
    require(1 <= args.seconds <= 300 and 1 <= args.interval <= args.seconds,
            "expected duration 1–300 s and positive sample interval no longer than duration")
    require(not os.path.lexists(args.output), "choose a fresh diagnostics file")
    conditions = load(args.conditions)
    obs["verify_conditions"](conditions)
    require(not args.battery or conditions["power_source"] == "battery", "battery mode requires a battery workload declaration")
    digest = obs["digest"](proc / "exe")
    settings = obs["observed_settings"]()
    missing = {}
    power_samples = []
    try:
        frame_before = frame_snapshot(obs, proc)
    except READ_ERRORS:
        frame_before = None
        missing["frame_work"] = "OutputStats unavailable for selected compositor"
    process, threads, gpu, battery = [], [], [], []
    start = time.monotonic_ns()
    deadline = start + args.seconds * 1_000_000_000
    epoch = None
    while True:
        check()
        snapshot, ctx, current_epoch = process_sample(proc, args.pss)
        require(epoch in (None, current_epoch), "process generation changed")
        epoch = current_epoch
        process.append(snapshot)
        threads.append(ctx)
        try:
            readings = {str(d.relative_to("/sys/devices")): gpu_sample(d) for d in drm_devices(proc)}
            gpu.append(readings)
        except READ_ERRORS:
            missing["gpu"] = "DRM identity or device counters unavailable"
        if args.battery and "battery" not in missing:
            try:
                battery.append(obs["battery_sample"]())
            except READ_ERRORS:
                missing["battery"] = "system battery not verified as discharging with a readable energy counter"
        current_power = obs["observed_power_source"]()
        require(current_power is None or current_power == conditions["power_source"],
                "observed power source is mixed or differs from declaration")
        power_samples.append(current_power)
        if obs["observed_settings"]() != settings:
            raise ValueError("observed brightness or platform profile changed")
        if snapshot["time_ns"] >= deadline:
            break
        next_sample = min(deadline, start + ((snapshot["time_ns"] - start) // (args.interval * 10**9) + 1) * args.interval * 10**9)
        time.sleep(max(0, (next_sample - time.monotonic_ns()) / 1e9))
    check()
    require(obs["digest"](proc / "exe") == digest, "compositor executable changed")
    ticks_per_second = os.sysconf("SC_CLK_TCK")
    process_metrics = process_result(process, threads, ticks_per_second, args.pss)
    if process_metrics["rss_bytes"] is None:
        missing["rss"] = "RSS unavailable or changed measurement source"
    if process_metrics["pss_bytes"] is None:
        missing["pss"] = "not requested" if not args.pss else "smaps_rollup PSS unavailable"
    if process_metrics["context_switches"] is None:
        missing["context_switches"] = "no surviving thread with readable counters"
    gpu_metrics = {}
    if "gpu" not in missing:
        try:
            gpu_metrics = gpu_result(gpu)
            if not gpu_metrics:
                missing["gpu"] = "selected process has no readable DRM device descriptors"
        except READ_ERRORS:
            missing["gpu"] = "GPU device or counter identity changed"
    if not any(v["energy"] for v in gpu_metrics.values()):
        missing["gpu_energy"] = "no qualified increasing device energy counter"
    frame_metrics = None
    frame_consistent = None
    if frame_before is not None:
        try:
            owner, before, start_call, start_reply = frame_before
            owner_after, after, end_call, end_reply = frame_snapshot(obs, proc)
            require(owner == owner_after and owner[2] == digest, "service owner changed")
            frame_metrics = {"start_call_ns": start_call, "start_reply_ns": start_reply,
                             "end_call_ns": end_call, "end_reply_ns": end_reply,
                             "before": before, "after": after,
                             "outputs": obs["work_delta"](before, after, conditions, args.scenario, args.backend)}
            frame_consistent = True
        except READ_ERRORS:
            frame_consistent = False
            missing["frame_work"] = "OutputStats changed, failed or did not match declared output/refresh/scenario"
    battery_metrics = None
    if args.battery and "battery" not in missing:
        try:
            battery_metrics = obs["battery_result"](battery)
        except READ_ERRORS:
            missing["battery"] = "no qualified battery energy decrease"
    if not args.battery:
        missing["battery"] = "not requested"
    check()
    require(obs["observed_settings"]() == settings, "observed display/brightness settings changed")
    power = power_samples[0] if len(set(power_samples)) == 1 else None
    if power is None:
        missing["power_source"] = "system power source not verified at every sample"
    elapsed = (process[-1]["time_ns"]-process[0]["time_ns"])/1e9
    gaps = [(b["time_ns"]-a["time_ns"])/1e9 for a,b in zip(process,process[1:])]
    sampling_ok = bool(gaps and max(gaps) <= args.interval * 1.20 and
                       abs(elapsed-args.seconds) <= max(.2, args.seconds*.02))
    data = {"schema": 1, "kind": "lawn-diagnostics", "running_executable_sha256": digest,
            "conditions": conditions, "scenario": args.scenario, "backend_declared": args.backend,
            "requested_seconds": args.seconds, "interval_seconds": args.interval,
            "start_ns": process[0]["time_ns"], "end_ns": process[-1]["time_ns"],
            "sample_timing_regular": sampling_ok,
            "settings": settings, "observed_power_source": power, "sample_count": len(process), "process": process_metrics,
            "clock_ticks_per_second": ticks_per_second, "frame_consistent": frame_consistent,
            "process_samples": process, "gpu_samples": gpu if "gpu" not in missing else [],
            "gpu_devices": gpu_metrics, "frames": frame_metrics, "battery": battery_metrics,
            "battery_samples": battery,
            "unavailable": missing}
    save(args.output, data)
    print("Saved diagnostics:", args.output)
    describe(data)


def metrics(data):
    proc = data["process"]
    out = {"CPU % of one core (" + k + ")": v for k, v in proc["cpu_percent_of_one_core"].items()}
    for field in ("rss_bytes", "pss_bytes"):
        if proc[field] is not None:
            out[field[:3].upper() + " MiB (sampled mean)"] = proc[field]["mean"] / 2**20
            out[field[:3].upper() + " MiB (sampled max)"] = proc[field]["max"] / 2**20
    if proc["context_switches"] is not None:
        out.update({k: v for k,v in proc["context_switches"].items() if k.endswith("_per_second")})
    for dev, row in data["gpu_devices"].items():
        for field in ("busy_percent", "vram_used_bytes", "gtt_used_bytes"):
            label = field.replace("_bytes"," MiB")
            out[f"{dev} device {label}"] = None if row[field] is None else row[field]["mean"] / (2**20 if field.endswith("_bytes") else 1)
        for sensor, value in row["energy"].items():
            out[f"{dev}/{sensor} measured counter-domain W"] = value["average_counter_domain_W"]
    if data["battery"] is not None:
        out["whole-system battery discharge W"] = data["battery"]["average_battery_discharge_W"]
    if data["frames"] is not None:
        for head,row in data["frames"]["outputs"].items():
            delta = row["delta"]
            for key in ("renders", "KMS-commits", "unique-completions", "missed-slots",
                        "fixed-measured-misses", "late-demand", "plan-idle", "plan-callback-only"):
                if key in delta:
                    out[f"{head} {key}/s"] = delta[key] / (delta["duration-ms"] / 1000)
    return out


def describe(data):
    print("CPU is across threads; context switch rates cover observed surviving threads only.")
    print("Memory mean/max are sampled, not allocation counts. GPU figures are device-wide.")
    if not data["sample_timing_regular"]:
        print("Warning: sampling overran its interval; mean is over observations, not time-weighted.")
    print("Observed power source:", data["observed_power_source"] or "N/A")
    for key,value in metrics(data).items():
        print(f"  {key}: " + ("N/A" if value is None else f"{value:.3f}"))
    for field,why in sorted(data["unavailable"].items()):
        print(f"  N/A {field}: {why}")
    if not data["settings"]["backlight"] or data["settings"]["platform_profile"] is None:
        print("  Readable backlight/platform evidence incomplete; operator declarations still required.")


def compare(before, after):
    a,b = load(before),load(after)
    for row in (a,b):
        require(row["schema"] == 1 and row["kind"] == "lawn-diagnostics", "unsupported diagnostics schema")
        observer()["verify_conditions"](row["conditions"])
        require(row["observed_power_source"] in (None, row["conditions"]["power_source"]), "power source does not match declaration")
        require(row["frame_consistent"] is not False, "observation had a detected output/frame environment mismatch")
    fields = ("conditions", "scenario", "backend_declared", "requested_seconds", "interval_seconds", "settings")
    differences = [k for k in fields if a[k] != b[k]]
    require(not differences, "unmatched workload or environment: " + ", ".join(differences))
    elapsed = [(r["end_ns"] - r["start_ns"]) / 1e9 for r in (a,b)]
    require(min(elapsed) > 0 and abs(elapsed[0] - elapsed[1]) <= max(0.2, elapsed[0] * .02),
            "actual measurement intervals differ")
    require(a["process"]["pss_requested"] == b["process"]["pss_requested"], "PSS sampling modes differ")
    if a["observed_power_source"] != b["observed_power_source"] and all(
            r["observed_power_source"] is not None for r in (a,b)):
        raise ValueError("observed power sources differ")
    if any(r["observed_power_source"] is None for r in (a,b)):
        print("Warning: power source not verified throughout both runs; descriptive comparison only.")
    if not all(r["sample_timing_regular"] for r in (a,b)):
        print("Warning: irregular sampling cadence or interval overrun; resource means are descriptive only.")
    if a["sample_count"] != b["sample_count"]:
        print("Warning: different sample counts; sampled means/maxima may not be comparable.")
    if a["frames"] is None or b["frames"] is None:
        print("Warning: actual output topology/refresh not verified in both legs; descriptive comparison only.")
    else:
        left,right = [r["frames"]["outputs"] for r in (a,b)]
        require(left.keys() == right.keys() and all(abs(left[k]["refresh_hz"]-right[k]["refresh_hz"]) <= .02 for k in left),
                "configured output refresh/topology differs")
    if not a["settings"]["backlight"] or a["settings"]["platform_profile"] is None:
        print("Warning: profile/backlight not fully readable; matching relies on operator declarations.")
    am,bm = metrics(a),metrics(b)
    if a["process"]["rss_source"] != b["process"]["rss_source"]:
        for side in (am,bm):
            for name in ("RSS MiB (sampled mean)", "RSS MiB (sampled max)"):
                side.pop(name, None)
        print("RSS not compared: measurement sources differ.")
    for row in (a,b):
        context = row["process"]["context_switches"]
        if context is not None and context["observed_surviving_threads"] != context["all_observed_threads"]:
            print("Context switch rates not compared: observed thread set changed during a leg.")
            for side in (am,bm):
                side.pop("voluntary_per_second", None)
                side.pop("involuntary_per_second", None)
            break
    identities = lambda row: {dev:(m["vendor"],m["device"]) for dev,m in row["gpu_devices"].items()}
    if identities(a) != identities(b) or any(None in v for v in identities(a).values()):
        print("GPU identity differs or is unqualified; device counters not compared.")
        for values in (am,bm):
            for k in list(values):
                if any(k.startswith(d+"/") or k.startswith(d+" ") for d in set(a["gpu_devices"]) | set(b["gpu_devices"])):
                    values.pop(k)
    print("Baseline -> candidate (sampled, not causal estimates):")
    for key in sorted(am.keys() | bm.keys()):
        v,w = am.get(key),bm.get(key)
        left = "N/A" if v is None else f"{v:.3f}"
        right = "N/A" if w is None else f"{w:.3f}"
        print(f"  {key}: {left} -> {right}")
    for label,row in (("before",a),("after",b)):
        for key,why in sorted(row["unavailable"].items()):
            print(f"  {label} N/A {key}: {why}")
