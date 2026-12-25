#!/usr/bin/env python3
# Copyright 2026 Reion Wong <reionwong@gmail.com>
# SPDX-License-Identifier: BSD-3-Clause
"""Verify original asset, catalogue and PAM provenance before staging."""
from hashlib import sha1
import os
from pathlib import Path
import stat

root = Path(__file__).resolve().parent.parent
count = 0
for line in (root / "packaging/reference-assets.tsv").read_text().splitlines():
    if line.startswith("#") or line.startswith("path\t") or not line:
        continue
    rel, mode, expected = line.split("\t")
    path = root / rel
    if mode == "120000":
        if not path.is_symlink():
            raise SystemExit(f"Missing original symbolic link: {rel}")
        raw = os.readlink(path).encode()
        resolved = path.resolve(strict=True)
        if not resolved.is_relative_to(root / "data/shell") or not resolved.is_file():
            raise SystemExit(f"Artwork link escapes its own tree: {rel}")
    else:
        if path.is_symlink() or not path.is_file():
            raise SystemExit(f"Missing original regular asset: {rel}")
        if stat.S_IMODE(path.stat().st_mode) != int(mode[-3:], 8):
            raise SystemExit(f"Source file mode changed: {rel}")
        raw = path.read_bytes()
    actual = sha1(b"blob " + str(len(raw)).encode() + b"\0" + raw).hexdigest()
    if actual != expected:
        raise SystemExit(f"Source asset hash mismatch: {rel}")
    count += 1
if count != 216:
    raise SystemExit("Incomplete original asset/catalogue inventory")
print(f"Verified {count} source asset/catalogue blobs and file modes")
