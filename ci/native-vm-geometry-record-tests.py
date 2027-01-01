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

    def test_qemu_continuation_exact_guest_and_no_shell_claim(self):
        env = {"kernel":"6.12.123+deb13-amd64",
               "packages_sha256":"d5e2ac9b6139ce1a00c3a68770a44a0fd840e659b24f1f843a86bb1e5cac27d6",
               "cpu_flags_sha256":"c"*64}
        e = "LAWN_GEOMETRY_ENV " + json.dumps(env)
        record_ok = record.classify("\n".join([e,*OLD[:-1],LAUNCHER,result(expected="1280x800",observed="1280x800"),OLD[-1]]),"1280x800",0)
        host = 'ID=ubuntu\nVERSION_ID="26.04"\nQEMU emulator version 10.2.1 (Debian 1:10.2.1+ds-1ubuntu3.4)\nqemu-system-x86=1:10.2.1+ds-1ubuntu3.4\n'
        image = "4fdebd4ab7a53cbda68137f4831551c8d64b0560ec406506bce3d4ecd515b75353ded910e9eb051144d2ef2b4e74d05221c2e6eb5c5b29dcdc9e30ffb88d9ab4  debian-13-generic-amd64.qcow2\n"
        def report_case(case=record_ok, runner=host, manifest=image):
            return record.qemu_continuation(case, runner, manifest)
        report = report_case()
        self.assertEqual(report["comparison"],"COMPLETE")
        self.assertTrue(report["ordinary_vm_qualification_pass"])
        self.assertTrue(report["cpu_flags_changed"])
        self.assertEqual(report["previous_outcome"],"FAIL")
        self.assertFalse(report["shell_qualified"])
        changed = dict(record_ok,environment=dict(env,kernel="6.12.124+deb13-amd64"))
        self.assertEqual(report_case(changed)["comparison"],"INCOMPLETE")
        changed = dict(record_ok,environment=dict(env,packages_sha256="d"*64))
        self.assertFalse(report_case(changed)["ordinary_vm_qualification_pass"])
        missing = dict(record_ok,launcher=None)
        self.assertFalse(report_case(missing)["ordinary_vm_qualification_pass"])
        failed = dict(record_ok,outcome="FAIL",probe_status=1)
        self.assertEqual(report_case(failed)["comparison"],"COMPLETE")
        self.assertFalse(report_case(failed)["ordinary_vm_qualification_pass"])
        unchanged = dict(record_ok,environment=dict(env,cpu_flags_sha256="460be4c9d12a87d8fad6a43f670e4e0e81588f273ca4aa123918a47f8afd7161"))
        self.assertFalse(report_case(unchanged)["cpu_flags_changed"])
        self.assertFalse(report_case(dict(record_ok,qemu_status=124))["ordinary_vm_qualification_pass"])

        for other in (host.replace("26.04","24.04"), host.replace("10.2.1","10.2.2"), host.replace("1ubuntu3.4","1ubuntu3.5"), host + "VERSION_ID=24.04\n", host + "qemu-system-x86=other\n", ""):
            self.assertFalse(report_case(runner=other)["ordinary_vm_qualification_pass"])
        for other in (image.replace("4fde","5fde"), image.replace("qcow2","raw"), ""):
            self.assertFalse(report_case(manifest=other)["ordinary_vm_qualification_pass"])

    def test_archived_old_image_exact_control_and_retained_outcomes(self):
        env = {"kernel":"6.12.122+deb13-amd64",
               "packages_sha256":"a"*64, "cpu_flags_sha256":"d"*64}
        e = "LAWN_GEOMETRY_ENV " + json.dumps(env)
        case = record.classify("\n".join([e,*OLD[:-1],LAUNCHER,result(expected="1280x800",observed="1280x800"),OLD[-1]]),"1280x800",0)
        host = 'ID=ubuntu\nVERSION_ID="26.04"\nImageOS=ubuntu26\nImageVersion=20261220.41.1\nQEMU emulator version 10.2.1 (Debian 1:10.2.1+ds-1ubuntu3.4)\nqemu-system-x86=1:10.2.1+ds-1ubuntu3.4\n'
        image = "9f1a8c1fbca490070086a4c815400a9e6da6815aabe14cc855f295177feb51b4d24eb88beeafcd8979231f7b0571b03cea264aa4a1c4eb8e18fcbcf8fb953c96  debian-13-generic-amd64-20261217-2695.qcow2\n"
        def report_case(control=case, runner=host, manifest=image):
            return record.old_image_control(control, runner, manifest)
        report = report_case()
        self.assertTrue(report["ordinary_vm_qualification_pass"])
        self.assertEqual(report["comparison"], "COMPLETE")
        self.assertEqual(report["prior_geometry"]["outcome"],"FAIL")
        self.assertEqual(report["prior_new_image"]["outcome"],"INCOMPLETE")
        self.assertEqual(report["historical_old_image"]["outcome"],"PASS")
        self.assertIsNone(report["historical_old_image"]["packages_sha256"])
        self.assertIsNone(report["same_historical_package_inventory"])
        self.assertFalse(report["same_current_package_inventory"])
        self.assertTrue(report["cpu_flags_changed_from_current"])
        self.assertFalse(report["shell_qualified"])

        for bad_host in (host.replace("26.04","24.04"), host.replace("10.2.1","10.2.2"),
                         host.replace("20261220.41.1","20261221.42.1"), host.replace("ubuntu26","ubuntu24"),
                         host+"ImageVersion=other\n", host.replace("ImageVersion=20261220.41.1\n","")):
            self.assertFalse(report_case(runner=bad_host)["ordinary_vm_qualification_pass"])
        for bad_image in (image.replace("9f1a","9f2a"), image.replace("-20261217-2695",""), image.replace("qcow2","raw"), image+image, ""):
            self.assertFalse(report_case(manifest=bad_image)["ordinary_vm_qualification_pass"])
        for bad_case in (dict(case, environment=None),
                         dict(case, environment=dict(env,kernel="6.12.123+deb13-amd64")),
                         dict(case, launcher=None), dict(case, qemu_status=124),
                         dict(case, mode_confirmed=False), dict(case, observed="800x600"),
                         dict(case, outcome="INCOMPLETE", probe_status=124)):
            self.assertEqual(report_case(bad_case)["comparison"],"INCOMPLETE")
            self.assertFalse(report_case(bad_case)["ordinary_vm_qualification_pass"])
        failed = dict(case, outcome="FAIL", probe_status=1)
        self.assertEqual(report_case(failed)["comparison"],"COMPLETE")
        self.assertFalse(report_case(failed)["ordinary_vm_qualification_pass"])
        # The current full package hash is known; old full inventory was not
        # collected. Actual package drift is reported, not silently equated.
        same = dict(case, environment=dict(env, packages_sha256="d5e2ac9b6139ce1a00c3a68770a44a0fd840e659b24f1f843a86bb1e5cac27d6",
                                           cpu_flags_sha256="60d2e2f784a85e9ff32708c67575aeee4a1cc1cd461a9fe7d63d16d4406c223a"))
        same_report=report_case(same)
        self.assertTrue(same_report["same_current_package_inventory"])
        self.assertFalse(same_report["cpu_flags_changed_from_current"])
        self.assertIsNone(same_report["same_historical_package_inventory"])

    def test_historical_config_requires_same_archived_guest_and_retains_all_results(self):
        env = {"kernel":"6.12.122+deb13-amd64",
               "packages_sha256":"4f9cbd50efd79beaa9a320c47200e5bd7d71636c59b1f409cbbb352150f7c5dd",
               "cpu_flags_sha256":"60d2e2f784a85e9ff32708c67575aeee4a1cc1cd461a9fe7d63d16d4406c223a"}
        e = "LAWN_GEOMETRY_ENV " + json.dumps(env)
        case = record.classify("\n".join([e,*OLD[:-1],LAUNCHER,result(expected="1280x800",observed="1280x800"),OLD[-1]]),"1280x800",0)
        host = 'ID=ubuntu\nVERSION_ID="26.04"\nImageOS=ubuntu26\nImageVersion=20261220.41.1\nQEMU emulator version 10.2.1 (Debian 1:10.2.1+ds-1ubuntu3.4)\nqemu-system-x86=1:10.2.1+ds-1ubuntu3.4\n'
        image = "9f1a8c1fbca490070086a4c815400a9e6da6815aabe14cc855f295177feb51b4d24eb88beeafcd8979231f7b0571b03cea264aa4a1c4eb8e18fcbcf8fb953c96  debian-13-generic-amd64-20261217-2695.qcow2\n"
        def report_case(control=case, runner=host, manifest=image):
            return record.historical_config_control(control, runner, manifest)
        report = report_case()
        self.assertTrue(report["ordinary_vm_qualification_pass"])
        self.assertEqual(report["comparison"], "COMPLETE")
        self.assertTrue(report["same_archived_guest_environment"])
        self.assertEqual(report["prior_geometry"]["outcome"],"FAIL")
        self.assertEqual(report["prior_new_image"]["outcome"],"INCOMPLETE")
        self.assertEqual(report["prior_archived_image"]["outcome"],"INCOMPLETE")
        self.assertEqual(report["historical_old_image"]["outcome"],"PASS")
        self.assertIsNone(report["same_historical_package_inventory"])
        self.assertFalse(report["shell_qualified"])
        self.assertEqual(report["requested_configuration"],{"memory_mib":3072,"device":"virtio-vga","cpu":"max","vcpus":4})
        for key in env:
            e = dict(env)
            e[key] = "6.12.123+deb13-amd64" if key == "kernel" else "0"*64
            changed = dict(case, environment=e)
            self.assertEqual(report_case(changed)["comparison"],"INCOMPLETE")
            self.assertFalse(report_case(changed)["ordinary_vm_qualification_pass"])
        for bad in (dict(case, launcher=None), dict(case,qemu_status=124),
                    dict(case,mode_confirmed=False),dict(case,observed="800x600"),
                    dict(case,outcome="INCOMPLETE",probe_status=124)):
            self.assertEqual(report_case(bad)["comparison"],"INCOMPLETE")
            self.assertFalse(report_case(bad)["ordinary_vm_qualification_pass"])
        self.assertFalse(report_case(runner=host.replace("20261220.41.1","20261221.42.1"))["ordinary_vm_qualification_pass"])
        self.assertFalse(report_case(manifest=image.replace("9f1a","9f2a"))["ordinary_vm_qualification_pass"])
        failed = dict(case,outcome="FAIL",probe_status=1)
        self.assertEqual(report_case(failed)["comparison"],"COMPLETE")
        self.assertFalse(report_case(failed)["ordinary_vm_qualification_pass"])

    def test_timeout_or_crash_are_not_pass(self):
        log="\n".join([ENV,*OLD[:-1],LAUNCHER,result(),OLD[-1]])
        self.assertNotEqual(record.classify(log,"800x600",124)["outcome"],"PASS")
        self.assertNotEqual(record.classify(log+"\n[  356.869946] llvmpipe-3[123]: segfault at 123 ip 456","800x600",0)["outcome"],"PASS")
        self.assertNotEqual(record.classify(log+"\nlawn-session: compositor failed (signal: 11 (SIGSEGV)); recovering locked","800x600",0)["outcome"],"PASS")

if __name__ == "__main__":
    unittest.main(verbosity=2)
