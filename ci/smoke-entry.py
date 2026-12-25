#!/usr/bin/env python3
# Copyright 2026 Reion Wong <reionwong@gmail.com>
# SPDX-License-Identifier: BSD-3-Clause
"""Executable-level checks without a live user display or physical seat."""
import argparse
import os
from pathlib import Path
import select
import signal
import subprocess
import tempfile
import time


def native_negative(binary, env, runtime, x11):
    # Do not count earlier option/loader/socket errors as coverage of native startup.
    # First reject an invalid backend; then use real noop libseat only to test
    # a deliberately nonexistent explicit DRM device, never the host seat/device.
    for backend, diagnostic in (
        ("lawn-test-unavailable", "could not create the native seat session"),
        ("noop", "no usable atomic DRM device"),
    ):
        invalid = dict(env, LIBSEAT_BACKEND=backend)
        read_fd, ready_fd = os.pipe()
        try:
            failure = subprocess.run(
                [str(binary), "--drm-device", "/nonexistent/lawn-card",
                 "--socket", "lawn-native-fail", "--ready-fd", str(ready_fd), *x11],
                env=invalid, pass_fds=(ready_fd,), timeout=15,
                capture_output=True, text=True,
            )
        finally:
            os.close(ready_fd)
            readiness = os.read(read_fd, 2) if select.select([read_fd], [], [], 0)[0] else b""
            os.close(read_fd)
        output = failure.stdout + failure.stderr
        print(output, flush=True)
        if failure.returncode == 0 or readiness or list(runtime.glob("lawn-native-fail*")):
            raise AssertionError("invalid native startup did not fail closed")
        if diagnostic not in output:
            raise AssertionError(f"native path did not reach the expected {backend} failure")
        print(f"PASS: {backend} native startup failed without socket or ready byte", flush=True)


def headless_positive(binary, env, runtime, x11):
    socket = runtime / "lawn-smoke"
    read_fd, ready_fd = os.pipe()
    try:
        process = subprocess.Popen(
            [str(binary), "--no-drm", "--socket", "lawn-smoke", "--headless-outputs",
             "1", "--ready-fd", str(ready_fd), *x11],
            env=env, pass_fds=(ready_fd,),
        )
    except BaseException:
        os.close(read_fd)
        raise
    finally:
        os.close(ready_fd)
    completed = False
    try:
        if not select.select([read_fd], [], [], 15)[0] or os.read(read_fd, 2) != b"R":
            raise RuntimeError("headless owner failed to signal ready byte")
        end = time.monotonic() + 15
        while not socket.is_socket():
            if process.poll() is not None:
                raise RuntimeError(f"compositor exited before named socket: {process.returncode}")
            if time.monotonic() >= end:
                raise TimeoutError("named Wayland socket did not become ready")
            time.sleep(0.05)
        result = subprocess.run(["wayland-info"], env=env, timeout=15,
                                capture_output=True, text=True, check=True)
        for name in ("wl_compositor", "xdg_wm_base", "wl_output"):
            if name not in result.stdout:
                raise AssertionError(f"headless socket missing real global {name}")
        print(result.stdout, flush=True)
        completed = True
    finally:
        os.close(read_fd)
        if process.poll() is None:
            process.send_signal(signal.SIGTERM)
            try:
                if process.wait(timeout=10) != 0 and completed:
                    raise RuntimeError(f"nonzero SIGTERM teardown: {process.returncode}")
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
                if completed:
                    raise
        elif completed and process.returncode != 0:
            raise RuntimeError(f"nonzero headless exit: {process.returncode}")
    if socket.exists():
        raise AssertionError("Wayland socket was not removed during teardown")
    print("PASS: ready-fd, real named Wayland registry and graceful exit", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--native-negative-only", action="store_true",
                        help="Run a separate negative gate when named sockets are forbidden")
    args = parser.parse_args()
    binary = args.binary.resolve()
    with tempfile.TemporaryDirectory(prefix="lawn-smoke-") as tmp:
        root = Path(tmp)
        runtime = root / "runtime"
        runtime.mkdir(mode=0o700)
        home = root / "home"
        home.mkdir(mode=0o700)
        env = os.environ.copy()
        for name in ("DISPLAY", "XAUTHORITY", "WAYLAND_SOCKET", "WAYLAND_DISPLAY", "XDG_CONFIG_DIRS"):
            env.pop(name, None)
        env.update(HOME=str(home), XDG_CONFIG_HOME=str(home / ".config"),
                   XDG_DATA_HOME=str(home / ".local/share"), XDG_CACHE_HOME=str(home / ".cache"),
                   XDG_RUNTIME_DIR=str(runtime), WAYLAND_DISPLAY="lawn-smoke",
                   LIBGL_ALWAYS_SOFTWARE="1", EGL_PLATFORM="surfaceless")
        help_result = subprocess.run([str(binary), "--help"], env=env, timeout=10,
                                     capture_output=True, text=True, check=True)
        # Keep headless validation independent of Xwayland, whose real launch
        # has its own gate. Older no-DRM builds need not declare the flag.
        x11 = ["--no-xwayland"] if "--no-xwayland" in (help_result.stdout + help_result.stderr) else []
        native_negative(binary, env, runtime, x11)
        if not args.native_negative_only:
            headless_positive(binary, env, runtime, x11)


if __name__ == "__main__":
    main()
