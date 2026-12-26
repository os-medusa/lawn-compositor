#!/usr/bin/env python3
"""Observe the two real supervised shell layers through existing read-only diagnostics."""
import json
import math
import os
from pathlib import Path
import subprocess
import sys
import time
import unittest


ROLES = ("Panel", "Dock")


def positive_rect(value):
    # WindowDebug1 uses logical scene coordinates, not physical pixels.
    if (not isinstance(value, list) or len(value) != 4
            or any(type(n) not in (int, float) or not math.isfinite(n) for n in value)
            or min(value[2:]) <= 0):
        raise ValueError("expected a positive logical rectangle")
    return value


def overlaps(a, b):
    return (max(a[0], b[0]) < min(a[0] + a[2], b[0] + b[2])
            and max(a[1], b[1]) < min(a[1] + a[3], b[1] + b[3]))


def layer_ids(reply):
    wire = json.loads(reply)
    if wire["type"] != "s" or len(wire["data"]) != 1:
        raise ValueError("unexpected WindowDebug1.ListWindows wire reply")
    windows = json.loads(wire["data"][0])
    roles = {}
    geometry = {}
    for window in windows:
        role = window.get("supervisedShell")
        if role not in ROLES:
            continue
        if role in roles:
            raise ValueError(f"multiple supervised {role} layers")
        bounds = positive_rect(window["bounds"])
        if window["role"] != "layer" or window["visible"] is not True:
            raise ValueError(f"{role} not mapped and visible")
        # Exact pinned clients use KeyboardInteractivity::None and focus=false.
        # This is WM activation metadata, NOT proof of a wl_keyboard enter.
        if window["active"] is not False:
            raise ValueError(f"{role} must not become the active WM window")
        if not any(surface["visible"] is True
                   and isinstance(surface["bufferSize"], list)
                   and len(surface["bufferSize"]) == 2
                   and all(type(n) in (int, float) and math.isfinite(n) and n > 0
                           for n in surface["bufferSize"])
                   and overlaps(bounds, positive_rect(surface["bounds"]))
                   for surface in window["surfaces"]):
            raise ValueError(f"{role} has no visible uploaded buffer in its layer")
        roles[role] = window["id"]
        geometry[role] = bounds
    if set(roles) != set(ROLES) or len(set(roles.values())) != 2:
        raise ValueError("both exact supervised layers must coexist")
    # The fresh guest has one virtual output and no saved shell preferences:
    # Panel anchors TOP|LEFT|RIGHT, default AlwaysShow Dock anchors
    # BOTTOM|LEFT|RIGHT. Both stretch across the same logical output width.
    # No fixed monitor resolution or rendered pixel appearance is assumed.
    panel, dock = geometry["Panel"], geometry["Dock"]
    if panel[0] != dock[0] or panel[2] != dock[2] or panel[1] + panel[3] > dock[1]:
        raise ValueError("Panel/Dock do not occupy distinct top/bottom positions on the same column")
    return roles


def starttime(pid):
    # /proc/PID/stat field 22, after the final ')' of comm.
    try:
        return Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()[19]
    except FileNotFoundError:
        return None


def child(parent, binary):
    children = Path(f"/proc/{parent}/task/{parent}/children").read_text().split()
    matches = []
    for pid in children:
        try:
            if os.readlink(f"/proc/{pid}/exe") != "/usr/bin/" + binary:
                continue
            stamp = starttime(pid)
            if stamp is None:
                continue
            matches.append((int(pid), stamp))
        except FileNotFoundError:
            continue
    if len(matches) != 1:
        raise ValueError(f"expected exactly one real direct child {binary}")
    return matches[0]


def snapshot(launcher):
    compositor = child(launcher, "lawn-compositor")
    processes = {role: child(compositor[0], "lawn-" + role.lower()) for role in ROLES}
    output = subprocess.check_output([
        "busctl", "--user", "--json=short", "--timeout=5s", "call",
        "org.cutefish.WindowDebug1", "/org/cutefish/WindowDebug1",
        "org.cutefish.WindowDebug1", "ListWindows",
    ], text=True, timeout=7)
    roles = layer_ids(output)
    for role in ROLES:
        if list(child(compositor[0], "lawn-" + role.lower())) != list(processes[role]):
            raise ValueError(f"{role} restarted during observation")
    return dict(layers=roles, processes={k: list(v) for k, v in processes.items()},
                compositor=list(compositor))


def wait_for(launcher, seconds):
    deadline = time.monotonic() + seconds
    while True:
        try:
            return snapshot(launcher)
        except (OSError, ValueError, KeyError, subprocess.SubprocessError) as error:
            if time.monotonic() >= deadline:
                raise RuntimeError(f"supervised shell did not settle: {error}") from error
            time.sleep(0.5)


def retired(state):
    # If our exact start-time PID still exists (including zombies), the owned
    # child wasn't reaped. PID reuse by an unrelated process is not a failure.
    return all(starttime(pid) != stamp
               for pid, stamp in [state["compositor"], *state["processes"].values()])


class Tests(unittest.TestCase):
    @staticmethod
    def wire(*rows):
        return json.dumps({"type": "s", "data": [json.dumps(rows)]})

    @staticmethod
    def layer(role, ident, bounds=None):
        if bounds is None:
            bounds = [-120, 0 if role == "Panel" else 770, 640, 32]
        return dict(id=ident, role="layer", supervisedShell=role,
                    visible=True, active=False, bounds=bounds,
                    surfaces=[dict(visible=True, bufferSize=bounds[2:],
                                   bounds=bounds.copy())])

    def test_exact_pair(self):
        self.assertEqual(layer_ids(self.wire(self.layer("Panel", "1"),
                                            self.layer("Dock", "2"))),
                         {"Panel": "1", "Dock": "2"})

    def test_spoof_invisible_unbuffered_or_duplicate_rejected(self):
        panel, dock = self.layer("Panel", "1"), self.layer("Dock", "2")
        for row in (dict(panel, supervisedShell=""),
                    dict(panel, visible=False), dict(panel, surfaces=[]),
                    dict(panel, role="normal"), dict(panel, id="2")):
            with self.assertRaises(ValueError):
                layer_ids(self.wire(row, dock))
        with self.assertRaises(ValueError):
            layer_ids(self.wire(panel, panel, dock))

    def test_reject_wrong_geometry_and_activation(self):
        panel, dock = self.layer("Panel", "1"), self.layer("Dock", "2")
        for a, b in (
                (dict(panel, active=True), dock),
                (panel, dict(dock, active=True)),
                (panel, self.layer("Dock", "2", panel["bounds"].copy())),
                (panel, self.layer("Dock", "2", [-120, -50, 640, 32])),
                (panel, self.layer("Dock", "2", [200, 770, 640, 32])),
                (panel, self.layer("Dock", "2", [-120, 770, 600, 32])),
                (dict(panel, bounds=[0, 0, 640]), dock),
                (dict(panel, surfaces=[dict(visible=True, bufferSize=[640, 32],
                                            bounds=[2000, 2000, 640, 32])]), dock)):
            with self.subTest(panel=a, dock=b), self.assertRaises(ValueError):
                layer_ids(self.wire(a, b))

    def test_different_output_scale_and_shared_column(self):
        # Do not assume the usual 1920x1080, origin, or scale.
        panel = self.layer("Panel", "1", [-300, 100, 1250, 28])
        dock = self.layer("Dock", "2", [-300, 800, 1250, 70])
        self.assertEqual(layer_ids(self.wire(panel, dock)), {"Panel": "1", "Dock": "2"})


if __name__ == "__main__":
    if sys.argv[1:] == ["--self-test"]:
        unittest.main(argv=[sys.argv[0]])
    elif len(sys.argv) == 5 and sys.argv[1] == "--wait":
        state = wait_for(int(sys.argv[2]), float(sys.argv[3]))
        Path(sys.argv[4]).write_text(json.dumps(state))
        print("LAWN_VM_SHELL simultaneous supervised buffered layers:", state["layers"])
    elif len(sys.argv) == 4 and sys.argv[1] == "--same":
        if snapshot(int(sys.argv[2])) != json.loads(Path(sys.argv[3]).read_text()):
            sys.exit("LAWN_VM_SHELL ownership changed during client frame")
        print("LAWN_VM_SHELL same role windows and exact processes after client frame")
    elif len(sys.argv) == 3 and sys.argv[1] == "--retired":
        state = json.loads(Path(sys.argv[2]).read_text())
        if not retired(state):
            sys.exit("LAWN_VM_SHELL an exact owned process was not reaped")
        print("LAWN_VM_SHELL exact compositor and two clients retired")
    else:
        sys.exit("usage: vm-shell-probe.py --wait LAUNCHER SECONDS STATE | --same LAUNCHER STATE | --retired STATE | --self-test")
