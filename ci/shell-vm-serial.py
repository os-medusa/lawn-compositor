#!/usr/bin/env python3
"""Require exactly the ordered native guest proof, not a generic VM PASS."""
import re
import sys
import subprocess
import tempfile
import unittest
from pathlib import Path
def verify(text, elf):
    if not re.fullmatch(r"[0-9a-f]{64}", elf):
        raise ValueError("not the emitted control ELF hash")
    lines = text.splitlines()
    if any(line.startswith(("LAWN_SHELL_VM_FAIL", "LAWN_VM_FAIL")) for line in lines):
        raise ValueError("guest reported failure")
    # No loose substring matching. Each marker must be present once in order.
    patterns = [
        r"LAWN_SHELL_VM_ELF " + elf,
        r"LAWN_SHELL_VM_COMPOSITOR ([1-9][0-9]*:[1-9][0-9]*) ([1-9][0-9]*:[1-9][0-9]*)",
        r"LAWN_SHELL_VM_ROUND_PASS 1 witness=([1-9][0-9]*:[1-9][0-9]*) compositor=([1-9][0-9]*:[1-9][0-9]*)",
        r"LAWN_SHELL_VM_ROUND_PASS 2 witness=([1-9][0-9]*:[1-9][0-9]*) compositor=([1-9][0-9]*:[1-9][0-9]*)",
        r"LAWN_SHELL_VIRTUAL_PASS",
        r"LAWN_SHELL_VM_EXIT phase=complete",
        r"LAWN_VM_PASS",
    ]
    matches = [[(i, m.groups()) for i, line in enumerate(lines) if (m := re.fullmatch(pattern, line))]
               for pattern in patterns]
    if any(len(found) != 1 for found in matches):
        raise ValueError("missing or repeated exact guest marker")
    indices = [found[0][0] for found in matches]
    if indices != sorted(set(indices)):
        raise ValueError("wrong guest proof ordering")
    group = [found[0][1] for found in matches]
    if group[2] != group[3] or group[1][1] != group[2][1]:
        raise ValueError("witness or compositor process replaced")
    if len({group[1][0].split(":")[0], group[2][0].split(":")[0], group[2][1].split(":")[0]}) != 3:
        raise ValueError("not independent launcher/compositor/witness processes")

class Contract(unittest.TestCase):
    ELF = "a" * 64
    TRACE = [
        f"LAWN_SHELL_VM_ELF {ELF}",
        "LAWN_SHELL_VM_COMPOSITOR 20:100 21:101",
        "LAWN_SHELL_VM_ROUND_PASS 1 witness=22:102 compositor=21:101",
        "LAWN_SHELL_VM_ROUND_PASS 2 witness=22:102 compositor=21:101",
        "LAWN_SHELL_VIRTUAL_PASS",
        "LAWN_SHELL_VM_EXIT phase=complete",
        "LAWN_VM_PASS",
    ]
    def check(self, lines):
        verify("\n".join(lines), self.ELF)

    def test_setup_handoff_keeps_single_serial_route(self):
        # Use the exact wrapper's redirections, never run guest setup/root
        # commands locally. Substitute only the log paths and downstream
        # setup with a harmless marker. Nested tee used to write it twice.
        wrapper = Path(__file__).with_name("shell-vm-guest-setup.sh").read_text()
        redirects = []
        for line in wrapper.splitlines():
            if line.startswith("exec > >(tee -a "):
                redirects.append('exec > >(tee -a "$outer" "$serial") 2>&1')
            elif line in ("exec 3>&1 4>&2", "exec 1>&3 2>&4 3>&- 4>&-"):
                redirects.append(line)
        with tempfile.TemporaryDirectory() as temp:
            outer, inner, serial = (str(Path(temp) / p) for p in ("outer", "inner", "serial"))
            script = "\n".join([
                'outer=$1; inner=$2; serial=$3',
                *redirects,
                'printf "%s\\n" "LAWN_SHELL_VIRTUAL_PASS" | tee -a "$inner" "$serial"',
            ])
            subprocess.run(["bash", "-c", script, "fixture", outer, inner, serial],
                           check=True, capture_output=True, timeout=5)
            self.assertEqual(Path(serial).read_text().splitlines(), ["LAWN_SHELL_VIRTUAL_PASS"])

    def test_exact_sequence(self):
        self.check(["unrelated boot message", *self.TRACE])

    def test_self_report_not_enough(self):
        for i in range(len(self.TRACE)):
            with self.subTest(i=i), self.assertRaises(ValueError):
                self.check(self.TRACE[:i] + self.TRACE[i+1:])

    def test_wrong_hash_or_failure_or_duplicate(self):
        for extra in ["LAWN_VM_FAIL setup exit=1", "LAWN_SHELL_VM_FAIL phase=shell-2", self.TRACE[2]]:
            with self.subTest(extra=extra), self.assertRaises(ValueError):
                self.check(self.TRACE + [extra])
        with self.assertRaises(ValueError):
            self.check([self.TRACE[0].replace(self.ELF, "b" * 64), *self.TRACE[1:]])

    def test_changed_witness_or_compositor_or_order(self):
        substitutions = [
            self.TRACE[3].replace("22:102", "23:102"),
            self.TRACE[3].replace("21:101", "21:203"),
            self.TRACE[4],
        ]
        for line in substitutions:
            modified = list(self.TRACE)
            modified[3] = line
            with self.subTest(line=line), self.assertRaises(ValueError):
                self.check(modified)
        with self.assertRaises(ValueError):
            self.check([*self.TRACE[:2], self.TRACE[3], self.TRACE[2], *self.TRACE[4:]])

if __name__ == "__main__":
    if sys.argv[1:] == ["--self-test"]:
        unittest.main(argv=[sys.argv[0]], verbosity=2)
    elif len(sys.argv) == 3:
        verify(Path(sys.argv[1]).read_text(encoding="utf-8", errors="replace"), sys.argv[2])
        print("PASS ordered guest evidence, exact ELF and unchanged process identities")
    else:
        sys.exit("usage: shell-vm-serial.py LOG ELF_SHA256 | --self-test")
