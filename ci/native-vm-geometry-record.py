#!/usr/bin/env python3
"""Test-only current-mode and ordinary compositor VM outcome verification."""
import hashlib
import json
import platform
import re
import stat
import os
import subprocess
import sys
from pathlib import Path

MODES = ("800x600", "1280x800")
OLD_PASS = "PASS: real virtual DRM native launcher, registry, actual SHM client configure/frame callback, virtual KMS submission/completion and graceful teardown"


def single(values, label):
    if len(values) != 1:
        raise ValueError(f"expected exactly one {label}")
    return values[0]


def observe_mode(text):
    # The existing probe saves wayland-info from the actual guest connection.
    # Current flags are associated with their own width/height record; an
    # advertised preferred mode alone is never evidence of selection.
    blocks = []
    current_block = None
    for line in text.splitlines():
        if line.startswith("interface:"):
            current_block = [] if line.startswith("interface: 'wl_output'") else None
            if current_block is not None:
                blocks.append(current_block)
        elif current_block is not None:
            current_block.append(line)
    body = "\n".join(single(blocks, "wl_output"))
    output = single(re.findall(r"(?m)^[ \t]+name: ([^\s]+)[ \t]*$", body), "output name")
    scale = single(re.findall(r"(?m)^[ \t]+x: [^\n]*\bscale: ([0-9]+),[ \t]*$", body), "output scale")
    transform = single(re.findall(r"(?m)^[ \t]+[^\n]*\boutput_transform: ([^,\s]+),[ \t]*$", body), "output transform")
    current = []
    pending = None
    for line in body.splitlines():
        if m := re.fullmatch(r"[ \t]+width: ([0-9]+) px, height: ([0-9]+) px, refresh: [0-9.]+ Hz,[ \t]*", line):
            if pending is not None:
                raise ValueError("mode missing flags")
            pending = f"{m[1]}x{m[2]}"
        elif m := re.fullmatch(r"[ \t]+flags: ([a-z ]*)[ \t]*", line):
            if pending is None:
                raise ValueError("flags without mode")
            if "current" in m[1].split():
                current.append(pending)
            pending = None
    if pending is not None:
        raise ValueError("mode missing flags")
    return {"mode": single(current, "current output mode"), "output": output,
            "scale": int(scale), "transform": transform}


def digest(text):
    return hashlib.sha256(text.encode()).hexdigest()


def environment():
    packages = subprocess.check_output(
        ["dpkg-query", "-W", "-f=${binary:Package}\t${Version}\n"], text=True,
        env={"PATH": "/usr/bin:/bin", "LC_ALL": "C"},
    )
    if not packages:
        raise ValueError("no guest package inventory")
    flags = re.search(r"(?m)^flags\s*:\s*(.+)$", Path("/proc/cpuinfo").read_text())
    if flags is None:
        raise ValueError("no guest CPU flags")
    return {"kernel": platform.release(),
            "packages_sha256": digest("\n".join(sorted(packages.splitlines()))),
            "cpu_flags_sha256": digest(" ".join(sorted(flags[1].split())))}


# Exact supervisor messages of stable src/bin/lawn-session.rs. A clean old
# frame/teardown result alone does not establish one unchanged generation.
LIFECYCLE = {
    "crash": r"lawn-session: compositor failed \([^\n]*\); recovering locked",
    "budget": r"lawn-session: compositor restart budget exhausted \(",
    "replace": r"lawn-session: replacing compositor(?:\r?$|\r?\n)",
    "exec_failure": r"lawn-session: replacement exec failed:",
    "startup_failure": r"lawn-session: replacement startup failed:",
}
READY = r"lawn-session: compositor ready \(pid=([1-9][0-9]*)\)"
MAX_LAUNCHER_BYTES = 4 * 1024 * 1024


def lifecycle(text):
    pids = [int(n) for n in re.findall(READY, text)]
    events = sorted(label for label, pattern in LIFECYCLE.items() if re.search(pattern, text))
    return {"ready_pids": sorted(set(pids)), "ready_count": len(pids), "events": events}


def launcher_receipt(data):
    if not data or len(data) > MAX_LAUNCHER_BYTES or not data.endswith(b"\n"):
        raise ValueError("missing or incomplete full launcher log")
    info = lifecycle(data.decode("utf-8", errors="strict"))
    return {"sha256": hashlib.sha256(data).hexdigest(), "bytes": len(data), **info}


def read_launcher(path):
    try:
        if path.is_symlink():
            return None
        with path.open("rb") as file:
            before = os.fstat(file.fileno())
            if not stat.S_ISREG(before.st_mode) or not 0 < before.st_size <= MAX_LAUNCHER_BYTES:
                return None
            data = file.read(MAX_LAUNCHER_BYTES + 1)
            after = os.fstat(file.fileno())
        if (before.st_size != len(data) or after.st_size != before.st_size
                or after.st_mtime_ns != before.st_mtime_ns):
            return None
        return launcher_receipt(data)
    except (OSError, ValueError):
        return None


def valid_launcher(value):
    if not isinstance(value, dict) or set(value) != {"sha256", "bytes", "ready_pids", "ready_count", "events"}:
        return False
    pids, events = value["ready_pids"], value["events"]
    return (isinstance(value["sha256"], str) and re.fullmatch(r"[0-9a-f]{64}", value["sha256"])
            and type(value["bytes"]) is int and 0 < value["bytes"] <= MAX_LAUNCHER_BYTES
            and isinstance(pids, list) and all(type(pid) is int and pid > 0 for pid in pids)
            and pids == sorted(set(pids))
            and type(value["ready_count"]) is int and value["ready_count"] >= len(pids)
            and isinstance(events, list) and all(isinstance(e, str) and e in LIFECYCLE for e in events)
            and events == sorted(set(events)))


def launcher_unstable(full, serial):
    return (bool(serial["events"]) or len(serial["ready_pids"]) > 1
            or (full is not None and (bool(full["events"]) or full["ready_count"] > 1
                or len(set(full["ready_pids"]) | set(serial["ready_pids"])) > 1)))


def exact_json(lines, prefix):
    try:
        raw = single([line[len(prefix):] for line in lines if line.startswith(prefix)], prefix)
        value = json.loads(raw)
        return value if isinstance(value, dict) else None
    except ValueError:
        return None


def valid_environment(value):
    return (isinstance(value, dict) and set(value) == {"kernel", "packages_sha256", "cpu_flags_sha256"}
            and isinstance(value["kernel"], str) and 0 < len(value["kernel"]) < 128
            and all(isinstance(value[k], str) and re.fullmatch(r"[0-9a-f]{64}", value[k])
                    for k in ("packages_sha256", "cpu_flags_sha256")))


def classify(log, expected, qemu_status):
    if expected not in MODES:
        raise ValueError("unexpected comparison mode")
    lines = log.splitlines()
    env = exact_json(lines, "LAWN_GEOMETRY_ENV ")
    result = exact_json(lines, "LAWN_GEOMETRY_RESULT ")
    faults = sorted({int(n) for n in re.findall(r"llvmpipe-\d+\[(\d+)\]: segfault", log)})
    serial_lifecycle = lifecycle(log)
    received = exact_json(lines, "LAWN_GEOMETRY_LAUNCHER ")
    launcher = received if valid_launcher(received) else None
    events = set(serial_lifecycle["events"]) | (set(launcher["events"]) if launcher else set())
    compositor_crashed = bool(events & {"crash", "budget"})
    unstable = launcher_unstable(launcher, serial_lifecycle)
    output = {"requested": expected, "observed": None, "probe_status": None,
              "environment": env if valid_environment(env) else None, "qemu_status": qemu_status,
              "llvmpipe_fault_pids": faults, "compositor_crashed": compositor_crashed,
              "launcher": launcher, "launcher_unstable": unstable,
              "outcome": "INCOMPLETE", "mode_confirmed": False}
    if (not isinstance(result, dict)
            or set(result) != {"requested", "observed", "probe_status", "scale", "transform", "output"}
            or result["requested"] != expected or type(result["probe_status"]) is not int
            or not 0 <= result["probe_status"] <= 255):
        return output
    output.update(observed=result["observed"], probe_status=result["probe_status"])
    confirmed = (result["observed"] == expected and result["output"] == "Virtual-1"
                 and type(result["scale"]) is int and result["scale"] == 1
                 and result["transform"] == "normal")
    output["mode_confirmed"] = confirmed
    if not confirmed or output["environment"] is None:
        return output
    if result["probe_status"] != 0 or faults or unstable:
        output["outcome"] = "FAIL"
        return output
    if launcher is None or launcher["ready_count"] != 1 or len(launcher["ready_pids"]) != 1:
        return output
    matchers = [
        lambda l: l.startswith("LAWN_GEOMETRY_ENV "),
        lambda l: bool(re.fullmatch(r"LAWN_VM_TRACE PASS \{.*'matched_done': [1-9][0-9]*.*\}", l)),
        lambda l: l == OLD_PASS,
        lambda l: l.startswith("LAWN_GEOMETRY_LAUNCHER "),
        lambda l: l.startswith("LAWN_GEOMETRY_RESULT "),
        lambda l: l == "LAWN_VM_PASS",
    ]
    indices = [[i for i, line in enumerate(lines) if m(line)] for m in matchers]
    if (qemu_status == 0 and all(len(rows) == 1 for rows in indices)
            and [rows[0] for rows in indices] == sorted({rows[0] for rows in indices})
            and not any(line.startswith(("LAWN_VM_FAIL", "LAWN_VM_PROBE_FAIL", "LAWN_VM_TRACE FAIL")) for line in lines)):
        output["outcome"] = "PASS"
    return output


def summary(reports):
    comparable = (len(reports) == 2 and [r["requested"] for r in reports] == list(MODES)
                  and all(r["mode_confirmed"] and r["launcher"] is not None and r["outcome"] in ("PASS", "FAIL") for r in reports)
                  and reports[0]["environment"] is not None
                  and reports[0]["environment"] == reports[1]["environment"])
    return {"comparison": "COMPLETE" if comparable else "INCOMPLETE",
            "ordinary_vm_qualification_pass": comparable and all(r["outcome"] == "PASS" for r in reports),
            "cases": reports}


# Earlier complete 1280x800 FAIL in artifact 18396737604 (QEMU 8.2.2,
# Ubuntu 24.04). The pinned disk hash is checked independently by the host.
# CPU flags may differ under the old runner/QEMU and are part of that factor.
PREVIOUS_QEMU_ENV = {
    "kernel": "6.12.123+deb13-amd64",
    "packages_sha256": "d5e2ac9b6139ce1a00c3a68770a44a0fd840e659b24f1f843a86bb1e5cac27d6",
    "cpu_flags_sha256": "460be4c9d12a87d8fad6a43f670e4e0e81588f273ca4aa123918a47f8afd7161",
}


QEMU_CONTROL_IMAGE = "4fdebd4ab7a53cbda68137f4831551c8d64b0560ec406506bce3d4ecd515b75353ded910e9eb051144d2ef2b4e74d05221c2e6eb5c5b29dcdc9e30ffb88d9ab4"
QEMU_CONTROL_PACKAGE = "qemu-system-x86=1:10.2.1+ds-1ubuntu3.4"


def qemu_control_host(text):
    lines = text.splitlines()
    try:
        os_id = single([x for x in lines if x.startswith("ID=")], "runner OS")
        os_version = single([x for x in lines if x.startswith("VERSION_ID=")], "runner release")
        package = single([x for x in lines if x.startswith("qemu-system-x86=")], "QEMU package")
        emulator = single([x for x in lines if x.startswith("QEMU emulator version ")], "QEMU version")
    except ValueError:
        return False
    return (os_id == "ID=ubuntu" and bool(re.fullmatch(r'VERSION_ID=(?:26[.]04|"26[.]04")', os_version))
            and package == QEMU_CONTROL_PACKAGE
            and bool(re.match(r"^QEMU emulator version 10[.]2[.]1(?: |$)", emulator)))


def qemu_control_image(manifest):
    return manifest == f"{QEMU_CONTROL_IMAGE}  debian-13-generic-amd64.qcow2\n"


def qemu_continuation(case, runner, image_manifest):
    env = case["environment"]
    same_guest = (valid_environment(env) and env["kernel"] == PREVIOUS_QEMU_ENV["kernel"]
                  and env["packages_sha256"] == PREVIOUS_QEMU_ENV["packages_sha256"])
    host_verified = qemu_control_host(runner)
    image_verified = qemu_control_image(image_manifest)
    comparable = (host_verified and image_verified and same_guest and case["requested"] == "1280x800" and case["mode_confirmed"]
                  and case["observed"] == "1280x800" and valid_launcher(case["launcher"])
                  and case["qemu_status"] == 0 and case["outcome"] in ("PASS", "FAIL"))
    return {"comparison": "COMPLETE" if comparable else "INCOMPLETE",
            "previous_artifact": 18396737604, "previous_outcome": "FAIL",
            "previous_environment": PREVIOUS_QEMU_ENV, "same_guest_kernel_packages": same_guest,
            "old_runner_qemu_verified": host_verified, "same_image_manifest_verified": image_verified,
            "cpu_flags_changed": (env["cpu_flags_sha256"] != PREVIOUS_QEMU_ENV["cpu_flags_sha256"])
                                 if valid_environment(env) else None,
            "ordinary_vm_qualification_pass": comparable and case["outcome"] == "PASS",
            "shell_qualified": False, "case": case}


# Archived baseline image digest from verified historical PASS artifact
# 18329961102, not a floating "latest" alias. The full historical installed
# package inventory was never recorded and cannot be reconstructed from apt
# update logs alone. Both newer-image outcomes remain part of the result.
OLD_CONTROL_IMAGE = "9f1a8c1fbca490070086a4c815400a9e6da6815aabe14cc855f295177feb51b4d24eb88beeafcd8979231f7b0571b03cea264aa4a1c4eb8e18fcbcf8fb953c96"
OLD_CONTROL_IMAGE_NAME = "debian-13-generic-amd64-20261217-2695.qcow2"
CURRENT_QEMU_ENV = {
    "kernel": "6.12.123+deb13-amd64",
    "packages_sha256": "d5e2ac9b6139ce1a00c3a68770a44a0fd840e659b24f1f843a86bb1e5cac27d6",
    "cpu_flags_sha256": "60d2e2f784a85e9ff32708c67575aeee4a1cc1cd461a9fe7d63d16d4406c223a",
}


def old_image_control_host(text):
    lines = text.splitlines()
    try:
        image_os = single([x for x in lines if x.startswith("ImageOS=")], "runner image OS")
        image_version = single([x for x in lines if x.startswith("ImageVersion=")], "runner image version")
    except ValueError:
        return False
    return (qemu_control_host(text) and image_os == "ImageOS=ubuntu26"
            and image_version == "ImageVersion=20261220.41.1")


def old_image_manifest(manifest):
    return manifest == f"{OLD_CONTROL_IMAGE}  {OLD_CONTROL_IMAGE_NAME}\n"


def old_image_control(case, runner, image_manifest):
    env = case["environment"]
    valid_env = valid_environment(env)
    old_kernel = valid_env and env["kernel"] == "6.12.122+deb13-amd64"
    host_verified = old_image_control_host(runner)
    image_verified = old_image_manifest(image_manifest)
    comparable = (host_verified and image_verified and old_kernel
                  and case["requested"] == "1280x800" and case["mode_confirmed"]
                  and case["observed"] == "1280x800" and valid_launcher(case["launcher"])
                  and case["qemu_status"] == 0 and case["outcome"] in ("PASS", "FAIL"))
    return {
        "comparison": "COMPLETE" if comparable else "INCOMPLETE",
        "comparison_semantics": "archived_image_case_only; previous_new_image_incomplete; no_single_cause_claim",
        "prior_geometry": {"artifact": 18396737604,
                           "artifact_sha256": "3b22e5b327f432776b9a78390691399df06dfebf84e9c7d81fa82a8af9b7c67c",
                           "outcome": "FAIL", "environment": PREVIOUS_QEMU_ENV},
        "prior_new_image": {"artifact": 18398390427,
                            "artifact_sha256": "001f6096773d20d12217b35360bfb6c1ebaafb1854225de37116a882b9ed6841",
                            "outcome": "INCOMPLETE", "probe_status": 124,
                            "environment": CURRENT_QEMU_ENV},
        "historical_old_image": {"artifact": 18329961102,
                                 "artifact_sha256": "c115907c9bb2335a004df62a12d737ff00fb28aa461d1d8387f9a71acb70a101",
                                 "outcome": "PASS", "kernel": "6.12.122+deb13-amd64",
                                 "packages_sha256": None},
        "current_runner_image_qemu_verified": host_verified,
        "archived_image_manifest_verified": image_verified,
        "historical_kernel_verified": old_kernel,
        "same_historical_package_inventory": None,
        "same_current_package_inventory": (env["packages_sha256"] == CURRENT_QEMU_ENV["packages_sha256"])
                                          if valid_env else None,
        "cpu_flags_changed_from_current": (env["cpu_flags_sha256"] != CURRENT_QEMU_ENV["cpu_flags_sha256"])
                                          if valid_env else None,
        "ordinary_vm_qualification_pass": comparable and case["outcome"] == "PASS",
        "shell_qualified": False, "case": case,
    }


# Exact current archived-image timeout (artifact 18398143837). Keep its
# complete observed environment, not the unknown historical full inventory.
ARCHIVED_CURRENT_ENV = {
    "kernel": "6.12.122+deb13-amd64",
    "packages_sha256": "4f9cbd50efd79beaa9a320c47200e5bd7d71636c59b1f409cbbb352150f7c5dd",
    "cpu_flags_sha256": "60d2e2f784a85e9ff32708c67575aeee4a1cc1cd461a9fe7d63d16d4406c223a",
}


def historical_config_control(case, runner, image_manifest):
    report = old_image_control(case, runner, image_manifest)
    same_env = valid_environment(case["environment"]) and case["environment"] == ARCHIVED_CURRENT_ENV
    complete = same_env and report["comparison"] == "COMPLETE"
    report.update(
        comparison="COMPLETE" if complete else "INCOMPLETE",
        comparison_semantics="archived_image_ram_device_group; prior_timeouts_retained; no_single_cause_claim",
        prior_archived_image={"artifact": 18398143837,
                              "artifact_sha256": "c039bb85e0b008807f4262403a4d1e016b3e279837eef5b3c5a522e58c2de44f",
                              "outcome": "INCOMPLETE", "probe_status": 124,
                              "environment": ARCHIVED_CURRENT_ENV},
        same_archived_guest_environment=same_env,
        requested_configuration={"memory_mib": 3072, "device": "virtio-vga", "cpu": "max", "vcpus": 4},
        ordinary_vm_qualification_pass=complete and report["ordinary_vm_qualification_pass"],
    )
    return report


def emit(prefix, value):
    print(prefix + json.dumps(value, sort_keys=True), flush=True)


def main():
    args = sys.argv[1:]
    if args == ["environment"]:
        emit("LAWN_GEOMETRY_ENV ", environment())
        return 0
    if len(args) == 5 and args[0] == "guest":
        _, expected, status, filename, launcher_path = args
        if expected not in MODES or not status.isdecimal() or not 0 <= int(status) <= 255:
            raise ValueError("invalid guest invocation")
        try:
            mode = observe_mode(Path(filename).read_text(encoding="utf-8"))
        except (OSError, ValueError):
            mode = {"mode": None, "scale": None, "transform": None, "output": None}
        receipt = read_launcher(Path(launcher_path))
        emit("LAWN_GEOMETRY_LAUNCHER ", receipt)
        emit("LAWN_GEOMETRY_RESULT ", {"requested": expected, "probe_status": int(status),
             "observed": mode["mode"], "scale": mode["scale"], "transform": mode["transform"],
             "output": mode["output"]})
        return 0 if int(status) == 0 and receipt is not None and receipt["ready_count"] == 1 and len(receipt["ready_pids"]) == 1 and not receipt["events"] and mode == {"mode": expected, "output": "Virtual-1",
                                                 "scale": 1, "transform": "normal"} else 1
    if len(args) == 4 and args[0] == "host":
        _, expected, qemu_status, filename = args
        print(json.dumps(classify(Path(filename).read_text(encoding="utf-8", errors="replace"),
                                  expected, int(qemu_status)), sort_keys=True))
        return 0
    if len(args) == 3 and args[0] == "summary":
        report = summary([json.loads(Path(p).read_text()) for p in args[1:]])
        print(json.dumps(report, indent=2, sort_keys=True))
        return 0 if report["ordinary_vm_qualification_pass"] else 1
    if len(args) == 2 and args[0] == "qemu-host":
        return 0 if qemu_control_host(Path(args[1]).read_text()) else 1
    if len(args) == 2 and args[0] == "qemu-image":
        return 0 if qemu_control_image(Path(args[1]).read_text()) else 1
    if len(args) == 4 and args[0] == "qemu-continuation":
        report = qemu_continuation(json.loads(Path(args[1]).read_text()),
                                   Path(args[2]).read_text(), Path(args[3]).read_text())
        print(json.dumps(report, indent=2, sort_keys=True))
        return 0 if report["ordinary_vm_qualification_pass"] else 1
    if len(args) == 2 and args[0] == "old-image-host":
        return 0 if old_image_control_host(Path(args[1]).read_text()) else 1
    if len(args) == 2 and args[0] == "old-image-manifest":
        return 0 if old_image_manifest(Path(args[1]).read_text()) else 1
    if len(args) == 4 and args[0] == "old-image-control":
        report = old_image_control(json.loads(Path(args[1]).read_text()),
                                   Path(args[2]).read_text(), Path(args[3]).read_text())
        print(json.dumps(report, indent=2, sort_keys=True))
        return 0 if report["ordinary_vm_qualification_pass"] else 1
    if len(args) == 4 and args[0] == "historical-config-control":
        report = historical_config_control(json.loads(Path(args[1]).read_text()),
                                            Path(args[2]).read_text(), Path(args[3]).read_text())
        print(json.dumps(report, indent=2, sort_keys=True))
        return 0 if report["ordinary_vm_qualification_pass"] else 1
    raise ValueError("usage: environment | guest MODE STATUS WAYLAND_INFO LAUNCHER_LOG | host MODE STATUS SERIAL | summary CASE1 CASE2 | qemu-host RUNNER | qemu-image MANIFEST | qemu-continuation CASE RUNNER MANIFEST | old-image-host RUNNER | old-image-manifest MANIFEST | old-image-control CASE RUNNER MANIFEST | historical-config-control CASE RUNNER MANIFEST")


if __name__ == "__main__":
    sys.exit(main())
