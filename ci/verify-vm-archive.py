#!/usr/bin/env python3
# Copyright 2026 Reion Wong <reionwong@gmail.com>
# SPDX-License-Identifier: BSD-3-Clause
"""Verify that the internal stage archive is safe for a disposable guest."""
from pathlib import PurePosixPath
import posixpath
import sys
import tarfile

required = {
    "usr/bin/lawn-compositor",
    "usr/bin/lawn-session",
    "usr/libexec/lawn-compositor/cutefish-auth-helper",
    "etc/pam.d/lawn-auth",
    "usr/share/wayland-sessions/lawn.desktop",
    "usr/share/lawn-compositor/reference-assets.tsv",
    "usr/share/lawn-compositor/package-files.sha256",
    "usr/share/licenses/lawn-compositor/wlr-layer-shell-unstable-v1.xml",
    "usr/share/licenses/lawn-compositor/wlr-data-control-unstable-v1.xml",
    "usr/share/licenses/lawn-compositor/xwayland-shell-v1.xml",
}
allowed_links = {
    "usr/bin/lawn-displayctl": "../lib/lawn-compositor/bin/cutefish-displayctl",
    "usr/bin/lawn-screenshot": "../lib/lawn-compositor/bin/cutefish-screenshot",
    "usr/share/lawn-compositor/shell/controlcenter/dark/network-wired-symbolic.svg":
        "../../menubar/dark/network-wired-symbolic.svg",
    "usr/share/lawn-compositor/shell/controlcenter/light/network-wired-symbolic.svg":
        "../../menubar/light/network-wired-symbolic.svg",
}
if len(sys.argv) not in (2, 3) or (len(sys.argv) == 3 and sys.argv[2] not in ("gles", "vulkan")):
    raise SystemExit("Usage: verify-vm-archive.py STAGE.tar.gz [gles|vulkan]")
profile = sys.argv[2] if len(sys.argv) == 3 else "gles"
vulkan_required = {"usr/share/wayland-sessions/lawn-vulkan.desktop", *(
    f"usr/share/licenses/lawn-compositor/LICENSE.{crate}-{kind}"
    for crate in ("ash", "scopeguard") for kind in ("MIT", "APACHE"))}
if profile == "vulkan":
    required |= vulkan_required
with tarfile.open(sys.argv[1], mode="r:gz") as archive:
    names = set()
    for member in archive:
        name = member.name
        path = PurePosixPath(name)
        if (path.is_absolute() or ".." in path.parts or not path.parts
                or path.parts[0] not in ("usr", "etc") or name in names):
            raise SystemExit(f"Unexpected archive path: {name}")
        names.add(name)
        if member.uid != 0 or member.gid != 0 or member.mode & 0o6000:
            raise SystemExit(f"Unexpected package owner or elevated mode: {name}")
        if member.issym():
            if allowed_links.get(name) != member.linkname:
                raise SystemExit(f"Unexpected symbolic link: {name}")
            target = posixpath.normpath(posixpath.join(str(path.parent), member.linkname))
            if target.startswith("../") or target.startswith("/"):
                raise SystemExit(f"Symbolic link escapes package tree: {name}")
        elif not (member.isfile() or member.isdir()):
            raise SystemExit(f"Unexpected archive entry type: {name}")
        if name == "usr/libexec/lawn-compositor/cutefish-auth-helper" and member.mode != 0o755:
            raise SystemExit("Helper must be ordinary non-setuid mode 0755")
        if name == "etc/pam.d/lawn-auth" and member.mode != 0o644:
            raise SystemExit("PAM config must be ordinary mode 0644")
    if not required.issubset(names) or not set(allowed_links).issubset(names):
        raise SystemExit("Incomplete staged package")
    licenses = sum(n.startswith("usr/share/licenses/lawn-compositor/LICENSE") for n in names)
    if profile == "gles" and vulkan_required & names:
        raise SystemExit("Vulkan profile files in default GLES guest stage")
    if licenses != (12 if profile == "vulkan" else 8):
        raise SystemExit("Incomplete package license bundle")
print("PASS: internal package guest extraction paths, ownership, modes, links and license ledger")
