#!/usr/bin/env python3
"""Print the exact Toolkit main commit selected by this checkout's lockfile."""
import re
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SOURCE = "git+https://github.com/os-medusa/lawn-toolkit.git?branch=main#"


def locked_revision(lock):
    packages = tomllib.loads(lock.read_text())["package"]
    revisions = []
    for name in ("lawn-toolkit", "lawn-locale-icu"):
        matches = [p for p in packages if p["name"] == name]
        if len(matches) != 1:
            raise ValueError(f"expected exactly one locked {name} package")
        source = matches[0].get("source", "")
        if not source.startswith(SOURCE) or not re.fullmatch(r"[0-9a-f]{40}", source[len(SOURCE):]):
            raise ValueError(f"{name} is not locked to an exact Toolkit main commit")
        revisions.append(source[len(SOURCE):])
    if revisions[0] != revisions[1]:
        raise ValueError("Toolkit and its ICU member must use the same locked commit")
    return revisions[0]


if __name__ == "__main__":
    print(locked_revision(ROOT / "Cargo.lock"))
