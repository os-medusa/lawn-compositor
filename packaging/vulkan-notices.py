#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
"""Stage and verify exact notices from the optional locked Vulkan crates."""
import argparse
import hashlib
import io
import os
from pathlib import Path
import tarfile
import tomllib

ROOT = Path(__file__).resolve().parent.parent
# Crate identity and exact original notices. Never trust an unpacked mutable
# Cargo source/cache directory, fetch network dependencies from a package()
# hook, or silently accept a different archive/version.
CRATES = {
    "ash": (
        "0.38.0+1.3.281",
        "0bb44936d800fea8f016d7f2311c6a4f97aebd5dc86f09906139ec848cf3a46f",
        {
            "MIT": "c733ccf8ab25df175a63d9d844677b98e3a5ab8f8de1c1616087e6868a7f948e",
            "APACHE": "0e8a410375e1ee5c75c6198b08b534fec6e5edef766cf971bab4a404542636ab",
        },
    ),
    "scopeguard": (
        "1.2.0",
        "94143f37725109f92c262ed2cf5e59bce7498c01bcc1502d7b9afe439a4e9f49",
        {
            "MIT": "fb77f0a9c53e473abe5103c8632ef9f0f2874d4fb3f17cb2d8c661aab9cee9d7",
            "APACHE": "a60eea817514531668d7e00765731449fe14d059d3249e0bc93b36de45f759f2",
        },
    ),
}


def digest(data):
    return hashlib.sha256(data).hexdigest()


def checked_lock():
    with (ROOT / "Cargo.lock").open("rb") as stream:
        packages = tomllib.load(stream)["package"]
    for name, (version, checksum, _) in CRATES.items():
        entries = [p for p in packages if p["name"] == name and p["version"] == version]
        if len(entries) != 1 or entries[0].get("checksum") != checksum or entries[0].get("source") != "registry+https://github.com/rust-lang/crates.io-index":
            raise ValueError(f"Unexpected locked Vulkan dependency: {name}")


def stage(dest):
    cache = Path(os.environ.get("CARGO_HOME", str(Path.home() / ".cargo"))) / "registry/cache"
    for name, (version, checksum, notices) in CRATES.items():
        basename = f"{name}-{version}"
        archive = None
        for candidate in sorted(cache.glob(f"*/{basename}.crate")):
            if candidate.is_file():
                data = candidate.read_bytes()
                if digest(data) == checksum:
                    archive = data
                    break
        if archive is None:
            raise ValueError(f"Missing checksum-verified Cargo archive: {basename}")
        with tarfile.open(fileobj=io.BytesIO(archive), mode="r:gz") as tar:
            for kind, expected in notices.items():
                member = tar.getmember(f"{basename}/LICENSE-{kind}")
                if not member.isfile() or member.size > 65536:
                    raise ValueError(f"Unexpected notice member: {member.name}")
                data = tar.extractfile(member).read()
                if digest(data) != expected:
                    raise ValueError(f"Wrong notice bytes: {member.name}")
                target = dest / f"LICENSE.{name}-{kind}"
                with target.open("xb") as output:
                    output.write(data)
                target.chmod(0o644)


def verify(dest):
    for name, (_, _, notices) in CRATES.items():
        for kind, expected in notices.items():
            path = dest / f"LICENSE.{name}-{kind}"
            if path.is_symlink() or not path.is_file() or path.stat().st_mode & 0o7777 != 0o644 or digest(path.read_bytes()) != expected:
                raise ValueError(f"Wrong packaged Vulkan notice: {path.name}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("stage", "verify"))
    parser.add_argument("license_dir", type=Path)
    args = parser.parse_args()
    checked_lock()
    if args.action == "stage":
        stage(args.license_dir)
    verify(args.license_dir)
    print("PASS: locked Ash and scopeguard MIT/Apache notices")


if __name__ == "__main__":
    main()
