#!/usr/bin/env python3
"""Test-only unprivileged KVM availability check; never boots a guest."""
import json
import os
import select
import stat
import subprocess
import sys
import tempfile
import time

# Exactly one accelerator. No software fallback, guest image, network,
# passthrough, default device or machine execution. QEMU starts paused,
# initializes a single virtual CPU, answers query-kvm and exits.
QEMU_ARGS = (
    "qemu-system-x86_64", "-machine", "q35,accel=kvm", "-cpu", "host",
    "-smp", "1", "-m", "128", "-S", "-no-reboot", "-nodefaults",
    "-no-user-config", "-display", "none", "-serial", "none",
    "-monitor", "none", "-nic", "none", "-qmp", "stdio",
)
QMP_COMMANDS = (("qmp_capabilities", "capabilities"), ("query-kvm", "kvm"),
                ("query-status", "status"), ("quit", "exit"))
MAX_RECEIPT = 64 * 1024


def device_result():
    result = {"outcome": "UNAVAILABLE", "device": "/dev/kvm"}
    if os.geteuid() == 0:
        return dict(result, reason="root_not_runner_access")
    try:
        before = os.stat("/dev/kvm", follow_symlinks=False)
        if not stat.S_ISCHR(before.st_mode):
            return dict(result, reason="not_character_device")
        fd = os.open("/dev/kvm", os.O_RDWR | os.O_CLOEXEC | os.O_NOFOLLOW)
        try:
            after = os.fstat(fd)
            if (not stat.S_ISCHR(after.st_mode)
                    or (before.st_dev, before.st_ino, before.st_rdev) !=
                       (after.st_dev, after.st_ino, after.st_rdev)):
                return dict(result, reason="device_changed")
            return dict(result, outcome="ACCESSIBLE", major=os.major(after.st_rdev),
                        minor=os.minor(after.st_rdev), actual_read_write_open=True)
        finally:
            os.close(fd)
    except OSError as error:
        return dict(result, reason="device_stat_or_open_failed", errno=error.errno)


def qmp_result(output, exit_code):
    result = {"outcome": "UNAVAILABLE", "qemu_exit": exit_code,
              "kvm_enabled": None, "kvm_present": None}
    if exit_code != 0:
        return dict(result, reason="qemu_initialization_or_exit_failed")
    try:
        rows = [json.loads(line) for line in output.splitlines() if line]
    except ValueError:
        return dict(result, reason="malformed_qmp")
    if not rows or not all(isinstance(row, dict) for row in rows):
        return dict(result, reason="missing_or_invalid_qmp_greeting")
    greeting = rows[0]
    if set(greeting) != {"QMP"} or not isinstance(greeting["QMP"], dict):
        return dict(result, reason="missing_or_invalid_qmp_greeting")
    replies = [row for row in rows[1:]
               if not (isinstance(row.get("event"), str) and set(row) <= {"event", "data", "timestamp"})]
    # The QEMU QMP specification explicitly permits EOF before the quit
    # response. All pre-quit replies (including prelaunch) are mandatory.
    if ([row.get("id") for row in replies] not in (["capabilities", "kvm", "status"],
                                                   ["capabilities", "kvm", "status", "exit"])
            or any(set(row) != {"id", "return"} for row in replies)
            or replies[0]["return"] != {}
            or (len(replies) == 4 and replies[3]["return"] != {})
            or not isinstance(replies[1]["return"], dict)
            or not isinstance(replies[2]["return"], dict)):
        return dict(result, reason="missing_or_invalid_qmp_replies")
    observed = replies[1]["return"]
    result["kvm_enabled"] = observed.get("enabled")
    result["kvm_present"] = observed.get("present")
    if result["kvm_enabled"] is not True or result["kvm_present"] is not True:
        return dict(result, reason="kvm_not_enabled_and_present")
    state = replies[2]["return"]
    if state.get("running") is not False or state.get("status") != "prelaunch":
        return dict(result, reason="not_paused_prelaunch")
    return dict(result, outcome="AVAILABLE", qmp_version=greeting["QMP"].get("version"),
                qmp_receipt=replies, guest_booted=False, tcg_fallback=False)


class QmpFailure(ValueError):
    def __init__(self, detail, exit_code, diagnostic):
        super().__init__(detail)
        self.exit_code = exit_code
        self.diagnostic = diagnostic


def qmp_exchange(args, timeout=20):
    """Keep QMP stdio open until the three exact pre-quit replies arrive."""
    deadline = time.monotonic() + timeout
    transcript = bytearray()
    buf = bytearray()
    with tempfile.TemporaryFile() as error_file:
        with subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              stderr=error_file, bufsize=0) as proc:
            def diagnostic():
                error_file.seek(max(0, error_file.seek(0, os.SEEK_END) - 2048))
                return error_file.read().decode("utf-8", errors="replace")

            def remaining():
                seconds = deadline - time.monotonic()
                if seconds <= 0:
                    raise subprocess.TimeoutExpired(args, timeout)
                return seconds

            def read():
                while b"\n" not in buf:
                    if not select.select([proc.stdout], [], [], remaining())[0]:
                        raise subprocess.TimeoutExpired(args, timeout)
                    chunk = os.read(proc.stdout.fileno(), 4096)
                    if not chunk:
                        raise EOFError("QMP EOF before required reply")
                    buf.extend(chunk)
                    if len(buf) + len(transcript) > MAX_RECEIPT:
                        raise ValueError("oversized QMP receipt")
                line, _, tail = buf.partition(b"\n")
                buf[:] = tail
                transcript.extend(line + b"\n")
                return json.loads(line)

            try:
                greeting = read()
                if not isinstance(greeting, dict) or set(greeting) != {"QMP"}:
                    raise ValueError("invalid QMP greeting")
                for command, tag in QMP_COMMANDS:
                    proc.stdin.write((json.dumps({"execute": command, "id": tag}) + "\n").encode())
                    proc.stdin.flush()
                    if tag == "exit":
                        # The quit response may legitimately be absent.
                        break
                    while True:
                        reply = read()
                        if (isinstance(reply, dict) and isinstance(reply.get("event"), str)
                                and set(reply) <= {"event", "data", "timestamp"}):
                            continue
                        if not isinstance(reply, dict) or reply.get("id") != tag:
                            raise ValueError("unexpected QMP reply")
                        break
                tail, _ = proc.communicate(timeout=remaining())
                if len(transcript) + len(buf) + len(tail) > MAX_RECEIPT:
                    raise ValueError("oversized QMP receipt")
            except (EOFError, ValueError) as error:
                # If QEMU closed its output during initialization, reap its
                # actual exit, if already exiting; otherwise terminate the
                # broken exchange. No retry or fallback.
                if isinstance(error, EOFError):
                    try:
                        proc.wait(timeout=min(1.0, remaining()))
                    except subprocess.TimeoutExpired:
                        pass
                if proc.poll() is None:
                    proc.kill()
                proc.communicate()
                raise QmpFailure(str(error), proc.returncode, diagnostic()) from error
            finally:
                if proc.poll() is None:
                    proc.kill()
                    proc.communicate()
            return (bytes(transcript + buf + tail).decode("utf-8", errors="replace"),
                    diagnostic(), proc.returncode)


def run_qemu():
    # Recheck existing access under the very same unprivileged runner UID;
    # never chmod, change groups, use sudo or try another accelerator.
    device = device_result()
    if device["outcome"] != "ACCESSIBLE":
        return {"outcome": "UNAVAILABLE", "device_check": device, "qemu_started": False}
    try:
        output, diagnostic, code = qmp_exchange(QEMU_ARGS)
    except subprocess.TimeoutExpired:
        return {"outcome": "UNAVAILABLE", "reason": "qemu_preflight_timeout",
                "device_check": device}
    except QmpFailure as error:
        return {"outcome": "UNAVAILABLE", "reason": "qemu_initialization_or_qmp_failed",
                "detail": str(error)[:256], "qemu_exit": error.exit_code,
                "diagnostic_stderr": error.diagnostic, "device_check": device}
    except OSError as error:
        return {"outcome": "UNAVAILABLE", "reason": "qemu_exec_failed",
                "errno": error.errno, "device_check": device}
    result = qmp_result(output, code)
    return dict(result, device_check=device, qemu_args=list(QEMU_ARGS),
                diagnostic_stderr=diagnostic)


def main():
    if sys.argv[1:] == ["device"]:
        result = device_result()
        success = result["outcome"] == "ACCESSIBLE"
    elif sys.argv[1:] == ["qemu"]:
        result = run_qemu()
        success = result["outcome"] == "AVAILABLE"
    else:
        raise SystemExit("usage: native-kvm-preflight.py device | qemu")
    print(json.dumps(result, sort_keys=True), flush=True)
    return 0 if success else 1


if __name__ == "__main__":
    sys.exit(main())
