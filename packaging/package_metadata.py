#!/usr/bin/env python3
"""Read-only package metadata gates shared by stage and internal VM archive."""
import hashlib
import os
from pathlib import Path, PurePosixPath
import re
import stat
import struct
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parent.parent
EXECUTABLES = {
    "usr/bin/compositor",
    "usr/bin/lawn-session",
    "usr/libexec/lawn-compositor/cutefish-auth-helper",
    "usr/lib/lawn-compositor/bin/cutefish-displayctl",
    "usr/lib/lawn-compositor/bin/cutefish-screenshot",
}
COMMAND_LINKS = {
    "usr/bin/lawn-compositor": "compositor",
    "usr/bin/lawn-displayctl": "../lib/lawn-compositor/bin/cutefish-displayctl",
    "usr/bin/lawn-screenshot": "../lib/lawn-compositor/bin/cutefish-screenshot",
}
LICENSE_DIR = "usr/share/licenses/lawn-compositor"
BASE_NOTICES = {
    "LICENSE", "LICENSE.cutefish", "LICENSE.chromium", "LICENSE.drm-rs",
    "LICENSE.gbm", "LICENSE.gpui-fast-linux", "LICENSE.lawn-launcher", "LICENSE.smithay",
    "LICENSE.sommelier", "LICENSE.wayland-rs",
}
VULKAN_NOTICES = {
    "LICENSE.ash-MIT", "LICENSE.ash-APACHE",
    "LICENSE.scopeguard-MIT", "LICENSE.scopeguard-APACHE",
}
LEDGER = "usr/share/lawn-compositor/package-files.sha256"


def require(condition, message):
    if not condition:
        raise ValueError(message)


def valid_native_elf(header):
    # All packaged Rust executables target Debian/Arch x86_64 ELF64 (PIE
    # ET_DYN or ET_EXEC). This is a sanity gate, not build provenance.
    return (len(header) >= 20 and header[:7] == b"\x7fELF\x02\x01\x01"
            and struct.unpack_from("<HH", header, 16) in ((2, 62), (3, 62)))


def base_notice_hashes():
    sources = {p.name for p in ROOT.glob("LICENSE*") if p.is_file()}
    require(sources == BASE_NOTICES, "repository base notice inventory changed")
    return {f"{LICENSE_DIR}/{name}": hashlib.sha256((ROOT / name).read_bytes()).hexdigest()
            for name in BASE_NOTICES}


def parse_ledger(text):
    result = {}
    for line in text.splitlines():
        match = re.fullmatch(r"([0-9a-f]{64})  \./(.+)", line)
        require(match is not None, f"invalid package file checksum line: {line!r}")
        digest, name = match.groups()
        path = PurePosixPath(name)
        require(not path.is_absolute() and ".." not in path.parts
                and path.as_posix() == name and path.parts and path.parts[0] in ("usr", "etc")
                and name not in result and name != LEDGER,
                f"invalid package file checksum path: {name}")
        result[name] = digest
    return result


def verify_stage(root, renderer):
    require(renderer in ("gles", "vulkan"), "invalid renderer profile")
    for name in EXECUTABLES:
        path = root / name
        mode = path.lstat().st_mode
        require(stat.S_ISREG(mode) and stat.S_IMODE(mode) == 0o755,
                f"not an ordinary executable 0755: {name}")
        with path.open("rb") as file:
            require(valid_native_elf(file.read(20)), f"not an x86_64 ELF executable: {name}")
    for name, target in COMMAND_LINKS.items():
        path = root / name
        require(path.is_symlink() and os.readlink(path) == target,
                f"missing or incorrect compatibility command link: {name}")
    expected = BASE_NOTICES | (VULKAN_NOTICES if renderer == "vulkan" else set())
    actual = {p.name for p in (root / LICENSE_DIR).glob("LICENSE*")}
    require(actual == expected, "incorrect exact renderer license inventory")
    for name, digest in base_notice_hashes().items():
        path = root / name
        mode = path.lstat().st_mode
        require(stat.S_ISREG(mode) and stat.S_IMODE(mode) == 0o644
                and hashlib.sha256(path.read_bytes()).hexdigest() == digest,
                f"missing/mutated base notice: {name}")
    for name in expected - BASE_NOTICES:
        mode = (root / LICENSE_DIR / name).lstat().st_mode
        require(stat.S_ISREG(mode) and stat.S_IMODE(mode) == 0o644,
                f"invalid optional notice: {name}")
    # The existing sha256sum invocation validates bytes. Also require exact
    # ledger coverage (no missing compatibility binary or unlisted files).
    ledger = root / LEDGER
    require(not ledger.is_symlink() and ledger.is_file(), "missing regular package checksum ledger")
    indexed = parse_ledger(ledger.read_text())
    actual_files = {p.relative_to(root).as_posix() for p in root.rglob("*")
                    if p.is_file() and not p.is_symlink()} - {LEDGER}
    require(set(indexed) == actual_files, "package file checksum ledger coverage mismatch")


class Tests(unittest.TestCase):
    def test_elf_type_and_architecture(self):
        header = b"\x7fELF\x02\x01\x01" + bytes(9) + struct.pack("<HH", 3, 62)
        self.assertTrue(valid_native_elf(header))
        self.assertFalse(valid_native_elf(header[:-1]))
        self.assertFalse(valid_native_elf(header[:18] + struct.pack("<H", 183)))
        self.assertFalse(valid_native_elf(b"#!/bin/sh"))

    def test_exact_ledger_parser(self):
        valid = "a" * 64 + "  ./usr/bin/compositor\n"
        self.assertEqual(parse_ledger(valid), {"usr/bin/compositor": "a" * 64})
        for bad in (valid + valid, valid.replace("./usr/", "./../usr/"),
                    valid.replace("./usr/", "./usr/./"), valid.replace("./usr/", "/usr/")):
            with self.assertRaises(ValueError):
                parse_ledger(bad)

    @staticmethod
    def stage_fixture(root):
        # Synthetic metadata fixture only; never a runnable package or RC.
        header = b"\x7fELF\x02\x01\x01" + bytes(9) + struct.pack("<HH", 3, 62)
        # The migration contract is independent of the validator's inventory.
        for name in (EXECUTABLES - {"usr/bin/lawn-compositor"}) | {"usr/bin/compositor"}:
            target = root / name
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(header)
            target.chmod(0o755)
        for name, link in {
            "usr/bin/lawn-compositor": "compositor",
            "usr/bin/lawn-displayctl": "../lib/lawn-compositor/bin/cutefish-displayctl",
            "usr/bin/lawn-screenshot": "../lib/lawn-compositor/bin/cutefish-screenshot",
        }.items():
            (root / name).symlink_to(link)
        for name in BASE_NOTICES:
            target = root / LICENSE_DIR / name
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes((ROOT / name).read_bytes())
            target.chmod(0o644)
        ledger = root / LEDGER
        ledger.parent.mkdir(parents=True, exist_ok=True)
        ledger.write_text("".join(f"{hashlib.sha256(p.read_bytes()).hexdigest()}  ./{p.relative_to(root)}\n"
                                  for p in sorted(root.rglob("*")) if p.is_file() and not p.is_symlink()))

    def test_canonical_compositor_and_exact_legacy_alias(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.stage_fixture(root)
            verify_stage(root, "gles")
            alias = root / "usr/bin/lawn-compositor"
            alias.unlink()
            with self.assertRaises((OSError, ValueError)):
                verify_stage(root, "gles")
            for wrong in ("lawn-session", "./compositor", "/usr/bin/compositor"):
                alias.symlink_to(wrong)
                with self.assertRaises(ValueError):
                    verify_stage(root, "gles")
                alias.unlink()
            alias.write_bytes((root / "usr/bin/compositor").read_bytes())
            alias.chmod(0o755)
            with self.assertRaises(ValueError):
                verify_stage(root, "gles")
            alias.unlink()
            alias.symlink_to("compositor")
            verify_stage(root, "gles")

    def test_stage_modes_notice_and_ledger_coverage(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.stage_fixture(root)
            verify_stage(root, "gles")
            compat = root / "usr/lib/lawn-compositor/bin/cutefish-screenshot"
            compat.chmod(0o644)
            with self.assertRaises(ValueError):
                verify_stage(root, "gles")
            compat.chmod(0o755)
            (root / LICENSE_DIR / "LICENSE.gpui-fast-linux").write_bytes(b"wrong notice")
            with self.assertRaises(ValueError):
                verify_stage(root, "gles")
            (root / LICENSE_DIR / "LICENSE.gpui-fast-linux").write_bytes(
                (ROOT / "LICENSE.gpui-fast-linux").read_bytes())
            for name in VULKAN_NOTICES:
                (root / LICENSE_DIR / name).write_bytes(b"optional metadata test only")
                (root / LICENSE_DIR / name).chmod(0o644)
            with self.assertRaises(ValueError):
                verify_stage(root, "gles")
            ledger = root / LEDGER
            for name in VULKAN_NOTICES:
                target = root / LICENSE_DIR / name
                with ledger.open("a") as file:
                    file.write(f"{hashlib.sha256(target.read_bytes()).hexdigest()}  ./{target.relative_to(root)}\n")
            verify_stage(root, "vulkan")
            (root / "usr/unlisted").write_text("extra")
            with self.assertRaises(ValueError):
                verify_stage(root, "vulkan")


if __name__ == "__main__":
    if sys.argv[1:] == ["--self-test"]:
        unittest.main(argv=[sys.argv[0]])
    if len(sys.argv) != 3:
        sys.exit("usage: package_metadata.py STAGE GLES|VULKAN | --self-test")
    try:
        verify_stage(Path(sys.argv[1]).resolve(), sys.argv[2])
    except (OSError, ValueError) as error:
        sys.exit(str(error))
    print("PASS: all five native binaries, exact base notices, renderer notice inventory and file checksum coverage")
