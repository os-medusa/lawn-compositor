#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""CLI-level tests. The perf stand-in checks selection/output, not PMU access."""
import json
import os
from pathlib import Path
import shutil
import runpy
import stat
from types import SimpleNamespace
from unittest.mock import patch
import subprocess
import tempfile
import unittest

CLI = Path(__file__).resolve().parents[1] / "scripts/profile-compositor"
BIG = "18446744073709551615"


class ProfileTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)

    def cli(self, *args, **kw):
        return subprocess.run([CLI, *args], text=True, capture_output=True, **kw)

    def trace(self, events, dropped=0, **fields):
        path = self.root / "frames.json"
        path.write_text(json.dumps({"lawnProfile": {"version": 1, "dropped": dropped, "reason": "duration",
                                                    "capacity": 32768, "durationUs": 1000000, **fields},
                                    "traceEvents": events}))
        return self.cli("summary", path)

    def test_output_scoped_percentiles_qualified_evidence_and_loss(self):
        def event(o, name, phase="i", **kw):
            return dict(name=name, ph=phase, ts=0, args={"output": o, "frame": "4"}, **kw)
        events = [event(BIG, "render", "X", dur=x) for x in [2000, 500, 1000]]
        events += [event("2", "render", "X", dur=40_000), event(BIG, "gpu.draw_complete"),
                   event(BIG, "frame.fixed_measured_miss"), event(BIG, "frame.fixed_measured_on_time")]
        events.append(dict(name="queue.depth", ph="C", ts=3, args={"value": 2},
                           lawn={"output": BIG, "frame": "2"}))
        result = self.trace(events, 7)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("7 (incomplete trace)", result.stdout)
        split = result.stdout.split("Output " + BIG)
        self.assertIn("p99=40.000", split[0])
        self.assertIn("no qualified timing samples", split[0])
        self.assertIn("n=3  elapsed ms p50=1.000 p95=2.000 p99=2.000", split[1])
        self.assertIn("1 missed with timely demand, 0 late demand / 2 recorded qualified presentations", split[1])
        self.assertIn("gpu.draw_complete: 1 observed", split[1])
        self.assertIn("queue.depth: n=1  recorded values min=2 max=2", split[1])

    def test_transactions_never_pair_different_cookies_frames_or_outputs(self):
        def e(name, output, frame, cookie, ts):
            return dict(name=name, ph="i", ts=ts, args=dict(output=output, frame=frame, cookie=cookie))
        start, end = "kms.commit_accepted", "kms.flip_dispatched"
        events = [e(start, "1", "2", BIG, 1000), e(end, "1", "2", BIG, 2500),
                  e(end, "2", "2", BIG, 3000), e(end, "1", "3", BIG, 4000),
                  e(start, "1", "2", "11", 5000), e(end, "1", "2", "12", 6000)]
        result = self.trace(events)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("1 matched, 3 unpaired", result.stdout)
        self.assertIn("0 matched, 1 unpaired", result.stdout)
        self.assertIn("p95=1.500", result.stdout)

    def test_qualified_latencies_and_gpu_elapsed_are_separate(self):
        def e(name, cookie, ts):
            return dict(name=name, ph="i", ts=ts, args=dict(output="1", frame="2", cookie=cookie))
        demand, presented = "frame.demand_selected", "kms.presented"
        events = [e(demand,"9",2000),e(presented,"9",5000),e(demand,"10",1000),
                  e(presented,"11",5000),e(demand,"12",6000),e(presented,"12",2000),
                  dict(name="gpu.render_elapsed_ns",ph="C",ts=5000,args={"value":1_500_000},
                       lawn={"output":"1","frame":"2"})]
        result = self.trace(events)
        self.assertEqual(result.returncode,0,result.stderr)
        self.assertIn("Demand latency: 1 matched, 3 observed",result.stdout)
        self.assertIn("Latest accepted scheduler demand to qualified presentation: n=1  elapsed ms p50=3.000",result.stdout)
        self.assertIn("GPU renderer timestamp interval (not busy time): n=1  elapsed ms p50=1.500",result.stdout)

    def test_empty_incomplete_and_invalid_trace(self):
        self.assertIn("No measured events", self.trace([]).stdout)
        self.assertNotEqual(self.trace([], -1).returncode, 0)
        for bad in (dict(reason=None), dict(capacity=0), dict(durationUs=None)):
            self.assertNotEqual(self.trace([], **bad).returncode, 0)
        invalid = {"name": "render", "ph": "X", "ts": 0, "args": {"output": "1", "frame": "1"}}
        for dur in (-1, float("nan"), "bogus"):
            self.assertNotEqual(self.trace([dict(invalid, dur=dur)]).returncode, 0)
        self.assertNotEqual(self.trace([dict(invalid,dur=10)],durationUs=0).returncode,0)
        self.assertNotEqual(self.trace([dict(invalid,dur=1)]*2,capacity=1).returncode,0)
        invalid["args"]["output"] = 2**54
        self.assertNotEqual(self.trace([dict(invalid, dur=1)]).returncode, 0)

    def test_control_metadata_and_reply_are_bounded(self):
        functions = runpy.run_path(str(CLI))
        path = self.root / "lawn-profile-2/control.sock"
        def info(p):
            mode = stat.S_IFSOCK | 0o755 if p == path else stat.S_IFDIR | 0o700
            return SimpleNamespace(st_mode=mode, st_uid=os.getuid())
        with patch.object(Path,"lstat",info):
            self.assertEqual(functions["private_control_path"](self.root,2),path)
        with patch.object(Path,"lstat",lambda _:SimpleNamespace(st_mode=stat.S_IFDIR|0o755,st_uid=os.getuid())):
            with self.assertRaises(ValueError):
                functions["private_control_path"](self.root,2)
        self.assertEqual(functions["control_reply"]("OK idle capture-2.json\n"),("idle","capture-2.json"))
        for response in ("ERR stale\n","OK active ../outside.json\n","OK active\n","OK idle capture-1.json"):
            with self.assertRaises(ValueError):
                functions["control_reply"](response)

    @unittest.skipIf(os.geteuid() == 0, "CPU profiler intentionally does not run as root")
    def test_cpu_exact_process_and_no_overwrite(self):
        binary = self.root / "compositor"
        shutil.copy2(shutil.which("sleep"), binary)
        proc = subprocess.Popen([binary, "30"])
        try:
            perf = self.root / "perf"
            perf.write_text("#!/usr/bin/env python3\nimport os, pathlib, sys\n"
                            "if sys.argv[1] == 'report':\n"
                            "    assert '--stats' in sys.argv\n"
                            "    print(' SAMPLE events:', os.getenv('STUB_COUNT', '15'))\n"
                            "    sys.exit(0)\n"
                            f"assert sys.argv[sys.argv.index('-p')+1] == '{proc.pid}'\n"
                            "assert 'cpu-clock:u' in sys.argv and '--no-inherit' in sys.argv\n"
                            "pathlib.Path(sys.argv[sys.argv.index('-o')+1]).write_bytes(b'stub')\n")
            perf.chmod(0o755)
            out = self.root / "private.data"
            args = ["cpu", "--binary", binary, "--seconds", "1", "--output", out]
            env = dict(os.environ, PATH=str(self.root) + ":" + os.environ["PATH"])
            wrong = self.cli(*args, "--pid", str(os.getpid()), env=env)
            self.assertNotEqual(wrong.returncode, 0)
            self.assertFalse(out.exists())
            no_samples = self.cli(*args, "--pid", str(proc.pid), env=dict(env, STUB_COUNT="0"))
            self.assertNotEqual(no_samples.returncode, 0)
            self.assertIn("no CPU samples", no_samples.stderr)
            self.assertFalse(out.exists())
            result = self.cli(*args, "--pid", str(proc.pid), env=env)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(out.stat().st_mode & 0o777, 0o600)
            self.assertNotEqual(self.cli(*args, env=env).returncode, 0)
            self.assertEqual(out.read_bytes(), b"stub")
            python = Path(shutil.which("python3")).resolve()
            for mode in ("--login", "--recovery"):
                protected = subprocess.Popen([python, "-c", "import time; time.sleep(5)", mode])
                try:
                    refused = self.cli("cpu", "--binary", python, "--pid", str(protected.pid),
                                       "--output", self.root / "no-record", env=env)
                    self.assertIn("not login/recovery", refused.stderr)
                finally:
                    protected.terminate()
                    protected.wait()
        finally:
            proc.terminate()
            proc.wait()


if __name__ == "__main__":
    unittest.main()
