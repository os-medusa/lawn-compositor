#!/usr/bin/env python3
"""Synthetic KVM preflight tests; these never open /dev/kvm or start QEMU."""
import importlib.util
import json
import pathlib
import subprocess
import sys
import stat
import unittest
from types import SimpleNamespace
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("preflight", pathlib.Path(__file__).with_name("native-kvm-preflight.py"))
p = importlib.util.module_from_spec(spec)
spec.loader.exec_module(p)


def qmp(*records):
    return "\n".join(json.dumps(x) for x in records) + "\n"


GREETING = {"QMP": {"version": {"qemu": {"major": 10, "minor": 2, "micro": 1}, "package": "test"}, "capabilities": []}}
CAP = {"id": "capabilities", "return": {}}
KVM = {"id": "kvm", "return": {"enabled": True, "present": True}}
STATUS = {"id": "status", "return": {"running": False, "status": "prelaunch"}}
EXIT = {"id": "exit", "return": {}}


class WireTests(unittest.TestCase):
    def test_exact_enabled_present_and_successful_exit(self):
        status = p.qmp_result(qmp(GREETING, CAP, KVM, STATUS, EXIT), 0)
        self.assertEqual(status["outcome"], "AVAILABLE")
        self.assertTrue(status["kvm_enabled"])
        self.assertTrue(status["kvm_present"])

    def test_missing_false_duplicate_malformed_and_process_failure(self):
        for output, code in [
            (qmp(GREETING,CAP,KVM,STATUS,EXIT), 1),
            (qmp(GREETING,CAP,{"id":"kvm","return":{"enabled":False,"present":True}},STATUS,EXIT),0),
            (qmp(GREETING,CAP,{"id":"kvm","return":{"enabled":True,"present":False}},STATUS,EXIT),0),
            (qmp(GREETING,CAP,{"id":"kvm","return":{"enabled":1,"present":1}},STATUS,EXIT),0),
            (qmp(GREETING,CAP,{"id":"kvm","error":{"class":"GenericError","desc":"test"}},STATUS,EXIT),0),
            (qmp(GREETING,CAP,STATUS,EXIT),0), (qmp(CAP,KVM,STATUS,EXIT),0),
            (qmp(GREETING,CAP,KVM,KVM,STATUS,EXIT),0),
            (qmp(GREETING,KVM,CAP,STATUS,EXIT),0),
            (qmp(GREETING,CAP,dict(KVM,id="other"),STATUS,EXIT),0),
            (qmp(GREETING,CAP,KVM),0), ("not JSON\n"+qmp(GREETING,CAP,KVM,STATUS,EXIT),0),
            (qmp(GREETING,CAP,KVM,STATUS,EXIT,{"id":"unexpected","error":{}}),0),
        ]:
            with self.subTest(output=output,code=code):
                self.assertNotEqual(p.qmp_result(output,code)["outcome"],"AVAILABLE")

    def test_async_event_does_not_replace_receipt(self):
        event={"event":"SHUTDOWN","data":{"guest":False,"reason":"host-qmp-quit"}}
        self.assertEqual(p.qmp_result(qmp(GREETING,CAP,KVM,STATUS,event,EXIT),0)["outcome"],"AVAILABLE")
        self.assertNotEqual(p.qmp_result(qmp(GREETING,CAP,STATUS,event,EXIT),0)["outcome"],"AVAILABLE")
        self.assertNotEqual(p.qmp_result(qmp(GREETING,CAP,KVM,STATUS,EXIT,{"event":"SHUTDOWN","error":{}}),0)["outcome"],"AVAILABLE")

    def test_prelaunch_required_quit_reply_optional_by_protocol(self):
        self.assertEqual(p.qmp_result(qmp(GREETING,CAP,KVM,STATUS),0)["outcome"],"AVAILABLE")
        for changed in ({"id":"status","return":{"running":True,"status":"running"}},
                        {"id":"status","return":{"running":False,"status":"paused"}},
                        {"id":"status","return":{"running":0,"status":"prelaunch"}},
                        {"id":"status","error":{}}, {"id":"wrong", "return":STATUS["return"]}):
            self.assertNotEqual(p.qmp_result(qmp(GREETING,CAP,KVM,changed,EXIT),0)["outcome"],"AVAILABLE")

    def test_sequential_transport_keeps_input_open_until_last_query(self):
        # This is a synthetic subprocess, not QEMU. It emits replies only
        # when each separate request arrives, with no quit response.
        script = """import json,sys
def send(value):
    print(json.dumps(value),flush=True)
send({"QMP":{"version":{},"capabilities":[]}})
for tag,expected in [("capabilities","qmp_capabilities"),("kvm","query-kvm"),("status","query-status"),("exit","quit")]:
    request=json.loads(sys.stdin.readline())
    assert request == {"id":tag,"execute":expected}
    out={"capabilities":{},"kvm":{"enabled":True,"present":True},"status":{"running":False,"status":"prelaunch"}}
    if tag != "exit":
        send({"id":tag,"return":out[tag]})
"""
        output, error, code=p.qmp_exchange([sys.executable,"-u","-c",script], timeout=3)
        self.assertEqual(error,"")
        self.assertEqual(p.qmp_result(output,code)["outcome"],"AVAILABLE")
        with self.assertRaises(subprocess.TimeoutExpired):
            p.qmp_exchange([sys.executable,"-u","-c","import time; time.sleep(60)"], timeout=0.1)

    def test_initialization_failure_retains_bounded_diagnostic(self):
        with self.assertRaises(p.QmpFailure) as e:
            p.qmp_exchange([sys.executable, "-u", "-c",
                            "import sys; sys.stderr.write('KVM test diagnostic\\n'); sys.exit(7)"], timeout=3)
        self.assertEqual(e.exception.exit_code,7)
        self.assertEqual(e.exception.diagnostic,"KVM test diagnostic\n")

    def test_no_fallback_and_no_guest_boot_media_network_or_sudo(self):
        cmd=p.QEMU_ARGS
        self.assertEqual(cmd[0],"qemu-system-x86_64")
        self.assertEqual(cmd[cmd.index("-machine")+1],"q35,accel=kvm")
        self.assertEqual(cmd[cmd.index("-cpu")+1],"host")
        self.assertEqual(cmd[cmd.index("-nic")+1],"none")
        self.assertIn("-S",cmd)
        for forbidden in ("-drive","-cdrom","-kernel","-netdev","-device","-accel","sudo","tcg"):
            self.assertNotIn(forbidden,cmd)


class DeviceTests(unittest.TestCase):
    def test_actual_open_required_and_device_identity_matches(self):
        s=SimpleNamespace(st_mode=stat.S_IFCHR|0o660,st_dev=1,st_ino=2,st_rdev=3)
        with patch.object(p.os,"geteuid",return_value=1000), patch.object(p.os,"stat",return_value=s), patch.object(p.os,"open",return_value=4) as op, patch.object(p.os,"fstat",return_value=s), patch.object(p.os,"close") as close:
            self.assertEqual(p.device_result()["outcome"],"ACCESSIBLE")
            op.assert_called_once_with("/dev/kvm",p.os.O_RDWR|p.os.O_CLOEXEC|p.os.O_NOFOLLOW)
            close.assert_called_once_with(4)
        with patch.object(p.os,"geteuid",return_value=1000), patch.object(p.os,"stat",return_value=s), patch.object(p.os,"open",side_effect=PermissionError(13,"denied")):
            self.assertEqual(p.device_result()["outcome"],"UNAVAILABLE")
        with patch.object(p.os,"geteuid",return_value=1000), patch.object(p.os,"stat",return_value=s), patch.object(p.os,"open",return_value=4), patch.object(p.os,"fstat",return_value=SimpleNamespace(st_mode=s.st_mode,st_dev=1,st_ino=9,st_rdev=3)), patch.object(p.os,"close"):
            self.assertNotEqual(p.device_result()["outcome"],"ACCESSIBLE")

    def test_missing_noncharacter_or_root_rejected(self):
        with patch.object(p.os,"geteuid",return_value=1000), patch.object(p.os,"stat",side_effect=FileNotFoundError(2,"missing")):
            self.assertEqual(p.device_result()["outcome"],"UNAVAILABLE")
        for mode in (stat.S_IFREG|0o660,stat.S_IFLNK|0o777):
            with patch.object(p.os,"geteuid",return_value=1000), patch.object(p.os,"stat",return_value=SimpleNamespace(st_mode=mode)), patch.object(p.os,"open") as op:
                self.assertNotEqual(p.device_result()["outcome"],"ACCESSIBLE")
                op.assert_not_called()
        with patch.object(p.os,"geteuid",return_value=0), patch.object(p.os,"open") as op:
            self.assertNotEqual(p.device_result()["outcome"],"ACCESSIBLE")
            op.assert_not_called()


if __name__=="__main__":
    unittest.main(verbosity=2)
