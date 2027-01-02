#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Check actual proc reads plus fixture device/energy, comparison and capture semantics."""
import contextlib
import io
import json
import os
from pathlib import Path
import runpy
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
CLI = ROOT / "scripts/profile-compositor"
MODULE = runpy.run_path(str(ROOT / "scripts/profile-diagnostics.py"))
OBS = runpy.run_path(str(ROOT / "ci/observe-laptop-work.py"))
CONDITIONS = {"workload_id":"synthetic fixture","outputs":{"eDP-1":{"mode":"1920x1080","scale":1,"refresh_hz":60}},
              "brightness":"fixture","power_profile":"balanced","power_source":"AC",
              "warmup_seconds":60,"color_mode":"SDR","background":"fixture"}


class DiagnosticsTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.path = Path(temp.name)

    def test_device_energy_deltas_and_busy_not_watts(self):
        device = self.path / "gpu"
        sensor = device / "hwmon/hwmon2/energy1_input"
        sensor.parent.mkdir(parents=True)
        (device / "gpu_busy_percent").write_text("32")
        (device / "vendor").write_text("0x1002")
        (device / "device").write_text("0x1234")
        sensor.write_text("1000000")
        before = MODULE["gpu_sample"](device)
        sensor.write_text("5000000")
        after = MODULE["gpu_sample"](device)
        before["time_ns"],after["time_ns"] = 1_000_000_000,3_000_000_000
        result = MODULE["gpu_result"]([{"gpu":before},{"gpu":after}])["gpu"]
        self.assertEqual(result["busy_percent"]["mean"],32)
        self.assertIsNone(result["vram_used_bytes"])
        self.assertEqual(result["energy"]["hwmon2/energy1_input"]["average_counter_domain_W"],2)
        after["energy_uJ"]["hwmon2/energy1_input"] = 1
        self.assertFalse(MODULE["gpu_result"]([{"gpu":before},{"gpu":after}])["gpu"]["energy"])
        with self.assertRaises(ValueError):
            MODULE["gpu_result"]([{"gpu":before},{}])
        sensor.unlink()
        after = MODULE["gpu_sample"](device)
        self.assertFalse(after["energy_uJ"])

    def test_process_cpu_and_stable_thread_scope(self):
        a = dict(time_ns=0,user_ticks=20,system_ticks=10,rss_bytes=1000,pss_bytes=None,rss_source="status.VmRSS")
        b = dict(a,time_ns=2_000_000_000,user_ticks=220,system_ticks=30,rss_bytes=3000)
        stable, gone = ("4", 1), ("5", 1)
        old = {stable:{"voluntary":10,"involuntary":4},gone:{"voluntary":100,"involuntary":20}}
        new = {stable:{"voluntary":16,"involuntary":6}}
        result = MODULE["process_result"]([a,b],[old,new],100,False)
        self.assertEqual(result["cpu_percent_of_one_core"],{"user":100.0,"system":10.0})
        self.assertEqual(result["rss_bytes"]["mean"],2000)
        self.assertIsNone(result["pss_bytes"])
        ctx = result["context_switches"]
        self.assertEqual(ctx["voluntary_per_second"],3.0)
        self.assertEqual(ctx["all_observed_threads"],2)
        self.assertEqual(ctx["observed_surviving_threads"],1)
        with self.assertRaises(ValueError):
            MODULE["process_result"]([a,dict(b,user_ticks=0)],[old,new],100,False)

    def test_actual_proc_memory_and_no_unrelated_drm(self):
        sample, threads, _ = MODULE["process_sample"](Path("/proc/self"),True)
        self.assertGreater(sample["rss_bytes"],0)
        self.assertTrue(threads)
        self.assertEqual(MODULE["drm_devices"](Path("/proc/self")),set())

    def test_power_source_device_scope_and_mixed(self):
        for name,fields in {"BAT0":{"type":"Battery","status":"Discharging"},
                            "AC":{"type":"Mains","online":"0"},
                            "USB":{"type":"USB","scope":"Device","online":"1"}}.items():
            d = self.path/name
            d.mkdir()
            for key,v in fields.items():
                (d/key).write_text(v)
        self.assertEqual(OBS["observed_power_source"](self.path),"battery")
        (self.path/"AC/online").write_text("1")
        self.assertEqual(OBS["observed_power_source"](self.path),"mixed")
        (self.path/"BAT0/status").write_text("Charging")
        self.assertEqual(OBS["observed_power_source"](self.path),"AC")

    def test_comparison_refuses_mismatch_and_preserves_partial(self):
        process = {"cpu_percent_of_one_core":{"user":100,"system":1},
                   "rss_bytes":None,"pss_bytes":None,"pss_requested":False,"context_switches":None,
                   "rss_source":None}
        a = {"kind":"lawn-diagnostics","schema":1,"process":process,"frames":None,"frame_consistent":None,
             "conditions":CONDITIONS,"settings":{"backlight":{},"platform_profile":None},
             "scenario":"idle","backend_declared":"gles","requested_seconds":180,"interval_seconds":5,
             "observed_power_source":None,"sample_count":37,"sample_timing_regular":True,"start_ns":0,"end_ns":180_000_000_000,
             "gpu_devices":{},"battery":None,"unavailable":{"gpu":"unsupported"}}
        before,after = self.path/"before",self.path/"after"
        before.write_text(json.dumps(a)); after.write_text(json.dumps(a))
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            MODULE["compare"](before,after)
        self.assertIn("descriptive comparison only",out.getvalue())
        for change in ({"conditions":dict(CONDITIONS,power_profile="performance")},
                       {"frame_consistent":False}, {"end_ns":200_000_000_000}):
            after.write_text(json.dumps(dict(a,**change)))
            with self.assertRaises(ValueError):
                MODULE["compare"](before,after)

    @unittest.skipIf(os.geteuid()==0,"ordinary-user CLI only")
    def test_diagnostics_owned_target_private_record(self):
        binary = self.path/"compositor"
        shutil.copy2(shutil.which("sleep"),binary)
        proc = subprocess.Popen([binary,"10"])
        try:
            source = OBS["observed_power_source"]()
            if source == "mixed":
                self.skipTest("mixed power state not admissible")
            conditions = self.path/"conditions"
            conditions.write_text(json.dumps(dict(CONDITIONS,power_source=source or "AC")))
            out = self.path/"record"
            args = [CLI,"diagnostics","--binary",binary,"--pid",str(proc.pid),
                    "--scenario","idle","--seconds","1","--interval","1",
                    "--conditions",conditions,"--pss","--output",out]
            result = subprocess.run(args,capture_output=True,text=True)
            self.assertEqual(result.returncode,0,result.stderr)
            doc = json.loads(out.read_text())
            self.assertEqual(out.stat().st_mode & 0o777,0o600)
            self.assertGreaterEqual(doc["sample_count"],2)
            self.assertGreater(doc["process"]["rss_bytes"]["mean"],0)
            self.assertFalse(doc["gpu_devices"])
            self.assertIn("gpu",doc["unavailable"])
            self.assertNotIn("pid",doc)
            self.assertNotEqual(subprocess.run(args,capture_output=True).returncode,0)
        finally:
            proc.terminate()
            proc.wait()


if __name__ == "__main__":
    unittest.main()
