#!/usr/bin/env python3
"""Validate two exact, internal RC client artifacts before privileged guest install."""
import hashlib
from pathlib import Path
import re
import sys
import tempfile
import unittest


REVISIONS = {
    "panel": "f88f307fd1ea2799f368b933fccc700be277fa67",
    "dock": "7ea0aaed56a070ff68ceda13ca33216fafb4884b",
}


def regular(path):
    if path.is_symlink() or not path.is_file():
        raise ValueError(f"expected regular file {path.name}")
    return path


def verify(root, sha):
    if not re.fullmatch(r"[0-9a-f]{40}", sha):
        raise ValueError("invalid compositor revision")
    if {p.name for p in root.iterdir()} != set(REVISIONS):
        raise ValueError("need both exact client artifacts")
    for role, revision in REVISIONS.items():
        folder = root / role
        binary = "lawn-" + role
        if folder.is_symlink() or {p.name for p in folder.iterdir()} != {binary, "source.txt", "SHA256SUMS"}:
            raise ValueError(f"unexpected {role} stage contents")
        if regular(folder / "source.txt").read_text() != f"{sha}\n{revision}\n":
            raise ValueError(f"incorrect {role} source provenance")
        manifest = regular(folder / "SHA256SUMS").read_text()
        if not re.fullmatch(r"[0-9a-f]{64}  " + binary + r"\n", manifest):
            raise ValueError(f"unexpected {role} checksum manifest")
        with regular(folder / binary).open("rb") as f:
            if f.read(4) != b"\x7fELF":
                raise ValueError(f"{role} is not a native ELF executable")
            f.seek(0)
            digest = hashlib.file_digest(f, "sha256").hexdigest()
        if not manifest.startswith(digest + " "):
            raise ValueError(f"{role} binary checksum mismatch")


class Tests(unittest.TestCase):
    def test_stage_and_fail_closed_mutation(self):
        sha = "a" * 40
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for role, revision in REVISIONS.items():
                folder = root / role
                folder.mkdir()
                data = b"\x7fELF" + role.encode()
                binary = "lawn-" + role
                (folder / binary).write_bytes(data)
                (folder / "source.txt").write_text(f"{sha}\n{revision}\n")
                (folder / "SHA256SUMS").write_text(hashlib.sha256(data).hexdigest() + f"  {binary}\n")
            verify(root, sha)
            with self.assertRaises(ValueError):
                verify(root, "b" * 40)
            (root / "panel/lawn-panel").write_bytes(b"\x7fELF altered")
            with self.assertRaises(ValueError):
                verify(root, sha)


if __name__ == "__main__":
    if sys.argv[1:] == ["--self-test"]:
        unittest.main(argv=[sys.argv[0]])
    if len(sys.argv) != 3:
        sys.exit("usage: verify-vm-shell-input.py DIRECTORY COMPOSITOR_SHA | --self-test")
    verify(Path(sys.argv[1]), sys.argv[2])
    print("PASS: both qualified internal client ELF artifacts match exact source and hashes")
