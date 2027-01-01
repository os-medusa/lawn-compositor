#!/usr/bin/env python3
"""Pure synthetic regressions; never a native VM result."""
import importlib.util
import json
import tempfile
from pathlib import Path
import unittest

spec = importlib.util.spec_from_file_location("record", Path(__file__).with_name("native-vm-geometry-record.py"))
record = importlib.util.module_from_spec(spec)
spec.loader.exec_module(record)

def mode_text(width=800, height=600):
    return f"""interface: 'wl_output', version: 4, name: 54
    name: Virtual-1
    description: Virtual-1
    x: 0, y: 0, scale: 1,
    physical_width: 200 mm, physical_height: 150 mm,
    make: 'unknown', model: 'Virtual-1',
    subpixel_orientation: unknown, output_transform: normal,
    mode:
        width: {width} px, height: {height} px, refresh: 74.999 Hz,
        flags: current preferred
"""
ENV = "LAWN_GEOMETRY_ENV " + json.dumps({
    "kernel":"6.12.123", "packages_sha256":"a"*64, "cpu_flags_sha256":"b"*64,
})
OLD = [
    "LAWN_VM_TRACE PASS {'lines': 82, 'matched_done': 1}",
    "PASS: real virtual DRM native launcher, registry, actual SHM client configure/frame callback, virtual KMS submission/completion and graceful teardown",
    "LAWN_VM_PASS",
]

READY_TEXT = "lawn-session: compositor ready (pid=123)\n"
def launcher(text=READY_TEXT):
    return "LAWN_GEOMETRY_LAUNCHER " + json.dumps(record.launcher_receipt(text.encode()))
LAUNCHER = launcher()

def result(expected="800x600", observed="800x600", status=0, scale=1, transform="normal"):
    return "LAWN_GEOMETRY_RESULT " + json.dumps({
        "requested": expected, "observed": observed, "probe_status":status, "scale":scale,
        "transform":transform, "output":"Virtual-1",
    })

class ModeTests(unittest.TestCase):
    def test_actual_retained_wayland_info_excerpts(self):
        # Retained plain wl_output block from the hosted job log.
        self.assertEqual(record.observe_mode("interface: 'wl_output',                                  version:  4, name: 54\n\tname: Virtual-1\n\tdescription: Virtual-1\n\tx: 0, y: 0, scale: 1,\n\tphysical_width: 320 mm, physical_height: 200 mm,\n\tmake: 'unknown', model: 'Virtual-1',\n\tsubpixel_orientation: unknown, output_transform: normal,\n\tmode:\n\t\twidth: 1280 px, height: 800 px, refresh: 74.994 Hz,\n\t\tflags: current preferred\n")["mode"], "1280x800")
        # Retained plain wl_output block from the hosted job log.
        self.assertEqual(record.observe_mode("interface: 'wl_output',                                  version:  4, name: 54\n\tname: Virtual-1\n\tdescription: Virtual-1\n\tx: 0, y: 0, scale: 1,\n\tphysical_width: 200 mm, physical_height: 150 mm,\n\tmake: 'unknown', model: 'Virtual-1',\n\tsubpixel_orientation: unknown, output_transform: normal,\n\tmode:\n\t\twidth: 800 px, height: 600 px, refresh: 74.999 Hz,\n\t\tflags: current preferred\n")["mode"], "800x600")

    def test_current_actual_mode(self):
        self.assertEqual(record.observe_mode(mode_text())["mode"], "800x600")
        self.assertEqual(record.observe_mode(mode_text(1280,800))["mode"], "1280x800")

    def test_unselected_advertised_mode_not_current(self):
        text = mode_text().replace("flags: current preferred", "flags: preferred")
        text += "    mode:\n        width: 1280 px, height: 800 px, refresh: 60 Hz,\n        flags: current\n"
        self.assertEqual(record.observe_mode(text)["mode"], "1280x800")

    def test_missing_or_multiple_current_or_output_fails(self):
        for malformed in (mode_text().replace("flags: current preferred", "flags: preferred"),
                          mode_text() + "    mode:\n        width: 640 px, height: 480 px, refresh: 60 Hz,\n        flags: current\n",
                          mode_text() + mode_text(1280,800), ""):
            with self.subTest(malformed=malformed), self.assertRaises(ValueError):
                record.observe_mode(malformed)

    def test_scale_transform_and_output_identity_are_observed(self):
        x = record.observe_mode(mode_text().replace("scale: 1", "scale: 2").replace("transform: normal", "transform: 90").replace("name: Virtual-1", "name: Virtual-2"))
        self.assertEqual((x["scale"], x["transform"], x["output"]), (2, "90", "Virtual-2"))

class HostTests(unittest.TestCase):
    def test_current_mode_and_original_pass_required(self):
        self.assertEqual(record.classify("\n".join([ENV,*OLD[:-1],LAUNCHER,result(),OLD[-1]]),"800x600",0)["outcome"],"PASS")

    def test_original_fail_preserved_at_matching_geometry(self):
        log = "\n".join([ENV,"LAWN_VM_TRACE FAIL {'matched_done': 0}",LAUNCHER,result(status=1),"LAWN_VM_FAIL",
                        "[  356.869946] llvmpipe-1[5305]: segfault at 123 ip 456"])
        report = record.classify(log,"800x600",0)
        self.assertEqual(report["outcome"],"FAIL")
        self.assertEqual(report["observed"],"800x600")
        self.assertEqual(report["llvmpipe_fault_pids"],[5305])

    def test_wrong_actual_mode_even_original_pass_not_pass(self):
        self.assertEqual(record.classify("\n".join([ENV,*OLD[:-1],LAUNCHER,result(observed="1280x800"),OLD[-1]]),"800x600",0)["outcome"],"INCOMPLETE")

    def test_other_output_transform_or_scale_not_comparable(self):
        for changed in (result(scale=2),result(transform="90"),result().replace("Virtual-1","Virtual-2")):
            self.assertNotEqual(record.classify("\n".join([ENV,*OLD[:-1],LAUNCHER,changed,OLD[-1]]),"800x600",0)["outcome"],"PASS")

    def test_generic_old_pass_without_mode_and_guest_status_insufficient(self):
        for lines in ([ENV,*OLD], [ENV,result(),OLD[-1]], [ENV,*OLD[:-1],LAUNCHER,result(),result(),OLD[-1]],
                      [ENV,*OLD[:-1],LAUNCHER,result(),OLD[-1],"LAWN_VM_FAIL"]):
            self.assertNotEqual(record.classify("\n".join(lines),"800x600",0)["outcome"],"PASS")

    def test_guest_markers_must_be_ordered(self):
        for lines in ([OLD[0], ENV, OLD[1], LAUNCHER, result(), OLD[-1]],
                      [ENV, LAUNCHER, result(), *OLD],
                      [ENV, OLD[1], OLD[0], LAUNCHER, result(), OLD[-1]]):
            self.assertNotEqual(record.classify("\n".join(lines),"800x600",0)["outcome"],"PASS")

    def test_comparison_requires_both_modes_and_identical_guest_inventory(self):
        a = record.classify("\n".join([ENV,*OLD[:-1],LAUNCHER,result(),OLD[-1]]),"800x600",0)
        b = record.classify("\n".join([ENV,*OLD[:-1],LAUNCHER,result(expected="1280x800",observed="1280x800"),OLD[-1]]),"1280x800",0)
        self.assertTrue(record.summary([a,b])["ordinary_vm_qualification_pass"])
        failed = record.classify("\n".join([ENV,LAUNCHER,result(expected="1280x800",observed="1280x800",status=1),"LAWN_VM_FAIL"]),"1280x800",0)
        self.assertEqual(record.summary([a,failed])["comparison"],"COMPLETE")
        self.assertFalse(record.summary([a,failed])["ordinary_vm_qualification_pass"])
        changed = {**b,"environment":{**b["environment"],"packages_sha256":"c"*64}}
        self.assertEqual(record.summary([a,changed])["comparison"],"INCOMPLETE")
        self.assertEqual(record.summary([b,a])["comparison"],"INCOMPLETE")

    def test_non_signal_recovery_and_replacement_never_pass(self):
        positive = "\n".join([ENV,*OLD[:-1],LAUNCHER,result(),OLD[-1]])
        faults = (
            "lawn-session: compositor failed (exit status: 101); recovering locked",
            "lawn-session: compositor restart budget exhausted (exit status: 1)",
            "lawn-session: replacing compositor",
            "lawn-session: replacement exec failed: test",
            "lawn-session: replacement startup failed: test",
            "lawn-session: compositor ready (pid=123)\nlawn-session: compositor ready (pid=124)",
        )
        for fault in faults:
            with self.subTest(fault=fault):
                report = record.classify(positive+"\n"+fault,"800x600",0)
                self.assertEqual(report["outcome"],"FAIL")
                self.assertTrue(report["launcher_unstable"])
                # Same generation event before the last 150 lines: host
                # sees only full launcher receipt, not a serial tail.
                hidden = launcher(READY_TEXT + fault + "\n" + "ordinary diagnostic\n" * 170)
                report = record.classify("\n".join([ENV,*OLD[:-1],hidden,result(),OLD[-1]]),"800x600",0)
                self.assertEqual(report["outcome"],"FAIL")
                self.assertTrue(report["launcher_unstable"])

    def test_missing_full_lifecycle_receipt_is_incomplete_not_definite_crash(self):
        for evidence in ([], ["LAWN_GEOMETRY_LAUNCHER null"],
                         [launcher("diagnostic but no ready line\n")],
                         [LAUNCHER, LAUNCHER],
                         ["LAWN_GEOMETRY_LAUNCHER " + json.dumps({"ready_pids":[123]})]):
            with self.subTest(evidence=evidence):
                log = "\n".join([ENV,*OLD[:-1],*evidence,result(),OLD[-1]])
                report = record.classify(log,"800x600",0)
                self.assertEqual(report["outcome"],"INCOMPLETE")
                self.assertFalse(report["launcher_unstable"])
        # Definite ordinary gate failure remains a failure even without
        # lifecycle proof; it cannot form a complete comparison.
        failed = record.classify("\n".join([ENV,result(status=1),"LAWN_VM_FAIL"]),"800x600",0)
        self.assertEqual(failed["outcome"],"FAIL")

    def test_full_launcher_file_receipt_and_truncation(self):
        with tempfile.TemporaryDirectory() as dir:
            path = Path(dir) / "lawn-session.log"
            self.assertIsNone(record.read_launcher(path))
            path.write_bytes(READY_TEXT.encode())
            receipt = record.read_launcher(path)
            self.assertEqual(receipt, record.launcher_receipt(READY_TEXT.encode()))
            self.assertEqual(receipt["ready_pids"],[123])
            self.assertEqual(receipt["ready_count"],1)
            path.write_bytes(READY_TEXT.encode()[:-1])
            self.assertIsNone(record.read_launcher(path))
            path.write_bytes(b"x" * (record.MAX_LAUNCHER_BYTES+1))
            self.assertIsNone(record.read_launcher(path))

    def test_timeout_or_crash_are_not_pass(self):
        log="\n".join([ENV,*OLD[:-1],LAUNCHER,result(),OLD[-1]])
        self.assertNotEqual(record.classify(log,"800x600",124)["outcome"],"PASS")
        self.assertNotEqual(record.classify(log+"\n[  356.869946] llvmpipe-3[123]: segfault at 123 ip 456","800x600",0)["outcome"],"PASS")
        self.assertNotEqual(record.classify(log+"\nlawn-session: compositor failed (signal: 11 (SIGSEGV)); recovering locked","800x600",0)["outcome"],"PASS")

if __name__ == "__main__":
    unittest.main(verbosity=2)
