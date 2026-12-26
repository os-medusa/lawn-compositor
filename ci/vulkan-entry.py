#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
"""Real Vulkan entrypoint gate in an isolated private Wayland container."""
import argparse
import os
from pathlib import Path
import re
import select
import signal
import subprocess
import tempfile
import time

NATIVE_DIAGNOSTIC = "Native DRM Vulkan rendering is not yet available"
LOGIN_DIAGNOSTIC = "Experimental offscreen Vulkan rendering cannot present a secure login screen"
INITIAL_GPU_MARKER = "Vulkan offscreen initial GPU frame completed; no physical presentation"
DEVICE_MARKER = "Vulkan offscreen device:"

def reject(binary, env, runtime, output, args, name, diagnostic):
    """Require actual option/device admission refusal and no ready fd/socket."""
    read_fd, write_fd = os.pipe()
    try:
        proc = subprocess.run(
            [str(binary), *args, "--socket", name, "--ready-fd", str(write_fd), "--no-xwayland"],
            env=env, pass_fds=(write_fd,), capture_output=True, text=True, timeout=20,
        )
    finally:
        os.close(write_fd)
        ready = os.read(read_fd, 2) if select.select([read_fd], [], [], 0)[0] else b""
        os.close(read_fd)
    log = proc.stdout+proc.stderr
    (output/f"{name}.log").write_text(log)
    if proc.returncode == 0 or ready or list(runtime.glob(name+"*")):
        raise AssertionError(f"{name}: refused startup reported ready, remained named, or returned success")
    if not diagnostic.search(log):
        raise AssertionError(f"{name}: wrong failure reason: {log[-3000:]}")
    print(f"PASS {name}: refused before ready/socket, checked expected diagnostic",flush=True)

def terminate(proc, graceful=False):
    if proc.poll() is None:
        proc.send_signal(signal.SIGTERM)
        try:
            status=proc.wait(timeout=15)
        except subprocess.TimeoutExpired:
            os.killpg(proc.pid,signal.SIGKILL)
            proc.wait()
            if graceful:raise
            return
    else:
        status=proc.returncode
    if graceful and status != 0:
        raise RuntimeError(f"nonzero Vulkan compositor teardown: {status}")

def actual_entry(binary, client, role, trace_parser, env, runtime, output):
    socket=runtime/"lawn-vulkan-ci"
    read_fd, write_fd=os.pipe()
    # File traces preserve real driver messages and actual client wire. No
    # host display, private bus only; no Vulkan-to-GLES fallback.
    with (output/"production-entry.log").open("w+") as log:
        proc=None
        finished=False
        try:
            proc=subprocess.Popen([str(binary),"--no-drm","--renderer=vulkan","--headless-outputs","1",
              "--socket","lawn-vulkan-ci","--ready-fd",str(write_fd),"--no-xwayland"],
              env=env,pass_fds=(write_fd,),stdout=log,stderr=subprocess.STDOUT,start_new_session=True)
            os.close(write_fd)
            write_fd=-1
            if not select.select([read_fd],[],[],30)[0] or os.read(read_fd,2)!=b"R":
                raise RuntimeError("real Vulkan owner did not produce ready byte")
            if not socket.is_socket() or proc.poll() is not None:
                raise RuntimeError("ready without real live named Wayland socket")
            # Initial GPU completion marker is emitted by the real renderer
            # BEFORE the source opens its socket / reports readiness.
            log.flush()
            observed=(output/"production-entry.log").read_text(errors="replace")
            if INITIAL_GPU_MARKER not in observed or DEVICE_MARKER not in observed or "llvmpipe" not in observed.lower():
                raise AssertionError("no actual CPU Vulkan initialization/completion marker before readiness")
            print("PASS actual Vulkan GPU initial frame, ready-fd, live named socket",flush=True)
            client_env=dict(env,WAYLAND_DISPLAY="lawn-vulkan-ci",WAYLAND_DEBUG="client")
            with (output/"client-trace.log").open("w") as wire:
                result=subprocess.run([str(client),"--role",role],env=client_env,stdout=wire,stderr=subprocess.STDOUT,timeout=35)
            trace=(output/"client-trace.log").read_text(errors="replace")
            shell_global="zwlr_layer_shell_v1" if role=="layer" else "xdg_wm_base"
            if result.returncode or f"ACTUAL_REGISTRY wl_compositor wl_shm {shell_global} wl_output" not in trace or f"ACTUAL_SHM_FRAME_PASS role={role}" not in trace:
                raise AssertionError(f"real {role} Wayland SHM client failed (see client-trace.log); no silent role fallback")
            # For the supported ordinary layer role require its configure+ack,
            # mapped attachment/commit and the exact requested frame callback.
            command=["python3",str(trace_parser)]
            if role=="xdg":command.extend(["--wait","5"])
            command.append(str(output/"client-trace.log"))
            checked=subprocess.run(command,timeout=10,capture_output=True,text=True)
            (output/"client-trace-check.log").write_text(checked.stdout+checked.stderr)
            if checked.returncode or "TRACE PASS" not in checked.stdout:
                raise AssertionError("real attached/configured SHM frame callback unmatched")
            print(checked.stdout,flush=True)
            if proc.poll() is not None:
                raise RuntimeError("Vulkan compositor exited before SHM client proof")
            finished=True
        finally:
            os.close(read_fd)
            if write_fd>=0:os.close(write_fd)
            if proc is not None:terminate(proc,graceful=finished)
    if socket.exists() or (runtime/"lawn-vulkan-ci.lock").exists():
        raise AssertionError("Vulkan named socket not retired")
    log=output/"production-entry.log"
    text=log.read_text(errors="replace")
    if re.search(r"Validation Error:|VALIDATION_ERROR:|\bVUID-",text,re.I):
        raise AssertionError("Vulkan validation failure in actual production entry")
    print(f"PASS real Vulkan named entrypoint, actual configured {role} SHM buffer frame, graceful retirement",flush=True)

def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary",type=Path)
    parser.add_argument("client",type=Path,nargs="?")
    parser.add_argument("--icd",required=True,type=Path)
    parser.add_argument("--evidence-dir",required=True,type=Path)
    parser.add_argument("--layer-path",type=Path)
    parser.add_argument("--library-path",type=Path)
    parser.add_argument("--validation-settings",type=Path)
    parser.add_argument("--role",choices=("layer","xdg"),default="layer")
    parser.add_argument("--negative-only",action="store_true")
    a=parser.parse_args()
    binary=a.binary.resolve()
    icd=a.icd.resolve()
    assert binary.is_file() and icd.is_file() and "vulkan_lvp" in icd.read_text()
    output=a.evidence_dir.resolve()
    output.mkdir(parents=True,exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="lawn-vulkan-ci-") as directory:
        root=Path(directory)
        for n in ("home","runtime","config","cache","data","state"):
            (root/n).mkdir(mode=0o700)
        runtime=root/"runtime"
        # Fresh environment: no ambient desktop, loader override, session,
        # user-specific configuration, or host system bus.
        env=dict(PATH="/usr/bin:/bin",LANG="C.UTF-8",HOME=str(root/"home"),
                 XDG_RUNTIME_DIR=str(runtime),XDG_CONFIG_HOME=str(root/"config"),
                 XDG_CACHE_HOME=str(root/"cache"),XDG_DATA_HOME=str(root/"data"),
                 XDG_STATE_HOME=str(root/"state"),
                 VK_DRIVER_FILES=str(icd),VK_ICD_FILENAMES=str(icd),
                 VK_INSTANCE_LAYERS="VK_LAYER_KHRONOS_validation",
                 LIBGL_ALWAYS_SOFTWARE="1",EGL_PLATFORM="surfaceless",
                 DBUS_SESSION_BUS_ADDRESS=f"unix:path={runtime}/no-session-bus",
                 DBUS_SYSTEM_BUS_ADDRESS=f"unix:path={runtime}/no-system-bus",
                 LIBSEAT_BACKEND="lawn-test-unavailable")
        if a.layer_path:env["VK_LAYER_PATH"]=str(a.layer_path.resolve())
        if a.library_path:env["LD_LIBRARY_PATH"]=str(a.library_path.resolve())
        if a.validation_settings:env["VK_LAYER_SETTINGS_PATH"]=str(a.validation_settings.resolve())
        reject(binary,env,runtime,output,["--renderer=vulkan","--drm-device","/nonexistent/lawn-card"],
               "native-vulkan-fail",re.compile(re.escape(NATIVE_DIAGNOSTIC)))
        reject(binary,env,runtime,output,["--no-drm","--renderer=vulkan","--login"],
               "login-vulkan-fail",re.compile(re.escape(LOGIN_DIAGNOSTIC)))
        bad_icd=str(root/"intentionally-absent-icd.json")
        reject(binary,dict(env,VK_DRIVER_FILES=bad_icd,VK_ICD_FILENAMES=bad_icd),
               runtime,output,["--no-drm","--renderer=vulkan"],
               "missing-icd-fail",re.compile(r"lawn-compositor: Vulkan (instance:|error |unsupported:)",re.I))
        if a.negative_only:return
        if not a.client:raise SystemExit("actual SHM client required for positive phase")
        # Actual private session bus, no system service or host session.
        address=f"unix:path={runtime}/bus"
        with (output/"private-dbus.log").open("w") as buslog:
            bus=subprocess.Popen(["dbus-daemon","--session","--nofork","--nopidfile",f"--address={address}"],
               env=env,stdout=buslog,stderr=subprocess.STDOUT,start_new_session=True)
            try:
                deadline=time.monotonic()+8
                while not (runtime/"bus").is_socket():
                    if bus.poll() is not None or time.monotonic()>=deadline:
                        raise RuntimeError("private D-Bus did not start")
                    time.sleep(.02)
                env["DBUS_SESSION_BUS_ADDRESS"]=address
                trace_script="vulkan-layer-trace.py" if a.role=="layer" else "vm-client-trace.py"
                actual_entry(binary,a.client.resolve(),a.role,Path(__file__).resolve().with_name(trace_script),
                             env,runtime,output)
            finally:terminate(bus)

if __name__=="__main__":main()
