#!/usr/bin/env python3
"""Check actual compiled renderer admission without starting a live session."""
import argparse
import os
from pathlib import Path
import select
import subprocess
import tempfile

NOT_COMPILED = "Vulkan renderer was not compiled; rebuild with --features vulkan"
DEVICE_UNAVAILABLE = "Native Vulkan requested DRM device is unavailable"
NO_RUNTIME_DIR = "the display manager must supply XDG_RUNTIME_DIR"


def reject(binary, args, env, expected):
    result = subprocess.run([str(binary), *args], env=env, capture_output=True,
                            text=True, timeout=15)
    log = result.stdout + result.stderr
    if result.returncode == 0 or expected not in log:
        raise RuntimeError(f"Wrong compiled profile for {binary.name}: {log[-2000:]}")
    print(f"PASS: {binary.name}: {expected}")


def verify(root, profile):
    # No ambient session, device, D-Bus service, display or loader override.
    with tempfile.TemporaryDirectory(prefix="lawn-package-profile-") as directory:
        runtime = Path(directory)
        env = dict(PATH="/usr/bin:/bin", LANG="C.UTF-8", HOME=directory,
                   XDG_RUNTIME_DIR=directory,
                   DBUS_SESSION_BUS_ADDRESS=f"unix:path={runtime}/no-session-bus",
                   DBUS_SYSTEM_BUS_ADDRESS=f"unix:path={runtime}/no-system-bus",
                   LIBSEAT_BACKEND="lawn-package-no-seat")
        # Both the canonical program and its exact package alias must run
        # the same fail-closed compiled renderer path.
        for binary in ("compositor", "lawn-compositor"):
            read_fd, write_fd = os.pipe()
            try:
                try:
                    result = subprocess.run(
                        [str(root / "usr/bin" / binary),
                         "--renderer=vulkan", "--drm-device", str(runtime / "absent-card"),
                         "--no-xwayland", "--socket", "lawn-profile-check",
                         "--ready-fd", str(write_fd)],
                        env=env, pass_fds=(write_fd,), capture_output=True, text=True,
                        timeout=15)
                finally:
                    os.close(write_fd)
                ready = os.read(read_fd, 2) if select.select([read_fd], [], [], 0)[0] else b""
            finally:
                os.close(read_fd)
            expected = DEVICE_UNAVAILABLE if profile == "vulkan" else NOT_COMPILED
            log = result.stdout + result.stderr
            if result.returncode == 0 or ready or list(runtime.glob("lawn-profile-check*")) or expected not in log:
                raise RuntimeError(f"Wrong compositor profile or unexpected session start: {log[-2000:]}")
            print(f"PASS: {binary}: {expected}; no ready/socket")
        # Launcher validates compiled renderer before requiring a runtime dir.
        # Omitting XDG_RUNTIME_DIR therefore safely distinguishes profiles
        # without a device, real user session, seat or D-Bus re-exec.
        del env["XDG_RUNTIME_DIR"]
        launcher = root / "usr/bin/lawn-session"
        reject(launcher, ["--renderer=vulkan"], env,
               NO_RUNTIME_DIR if profile == "vulkan" else NOT_COMPILED)
        # GLES is available in both profiles and remains the default.
        reject(launcher, [], env, NO_RUNTIME_DIR)
        reject(launcher, ["--renderer=gles"], env, NO_RUNTIME_DIR)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("package_root", type=Path)
    parser.add_argument("profile", choices=("gles", "vulkan"))
    args = parser.parse_args()
    verify(args.package_root.resolve(), args.profile)


if __name__ == "__main__":
    main()
