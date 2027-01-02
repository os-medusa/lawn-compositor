#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
"""Compile source Genie model against the exact already-linked Toolkit artifact."""
import hashlib
import json
import pathlib
import subprocess
import sys

if len(sys.argv) != 4:
    raise SystemExit(f"usage: {sys.argv[0]} cargo-build.jsonl executable genie.txt")
root = pathlib.Path(__file__).resolve().parent.parent
build, target, output = map(pathlib.Path, sys.argv[1:])
exact_id = "git+https://github.com/os-medusa/lawn-toolkit.git?rev=6e6d8d84eb244cd2f2b67abc627f556a378a10b1#lawn-toolkit@0.1.0"
complete = False
toolkits = set()
search = set()
native = set()
for line in build.read_text().splitlines():
    try:
        msg = json.loads(line)
    except json.JSONDecodeError:
        continue
    if msg.get("reason") == "build-finished":
        assert msg["success"], "failed source compile"
        complete = True
    if msg.get("reason") == "compiler-artifact":
        for filename in msg.get("filenames", []):
            p = pathlib.Path(filename).resolve()
            if p.suffix in {".rlib", ".rmeta", ".so"}:
                assert p.is_file(), p
                search.add(p.parent)
                if p.suffix == ".rlib" and msg.get("package_id") == exact_id and msg["target"]["name"] == "lawn_toolkit" and "lib" in msg["target"]["kind"] and not msg["profile"]["test"]:
                    toolkits.add(p)
    if msg.get("reason") == "build-script-executed":
        for path in msg.get("linked_paths", []):
            if path.startswith("native="):
                native.add(path.removeprefix("native="))
assert complete and len(toolkits) == 1, (complete, toolkits)
toolkit = next(iter(toolkits))
source = root / "ci/vulkan-genie-fixture.rs"
cmd = ["rustc", "--edition=2024", "-D", "warnings", str(source), "--extern", f"lawn_toolkit={toolkit}"]
for path in sorted(search):
    cmd += ["-L", f"dependency={path}"]
for path in sorted(native):
    cmd += ["-L", f"native={path}"]
cmd += ["-o", str(target)]
subprocess.run(cmd, check=True)
with output.open("x") as f:
    subprocess.run([str(target)], stdout=f, check=True, timeout=5)
# Exact actual source model shape, not generated or guessed point vectors.
rows = output.read_text().splitlines()
assert rows[0] == "6 4" and rows[1] == "1 3 2 22 21" and len(rows) == 2 + 7 * 5, rows[:2]
print(json.dumps({"toolkit_sha256": hashlib.sha256(toolkit.read_bytes()).hexdigest(), "model_sha256": hashlib.sha256((root/"src/scene/genie.rs").read_bytes()).hexdigest(), "fixture_sha256": hashlib.sha256(source.read_bytes()).hexdigest(), "genie_sha256": hashlib.sha256(output.read_bytes()).hexdigest()}, sort_keys=True))
