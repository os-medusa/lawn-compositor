#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
"""Actual isolated virtual-seat refusal plus same-build native GLES/offscreen Vulkan.

This is deliberately a negative native Vulkan profile on a 2D virtio GPU. The
positive Vulkan phase is explicit --no-drm, never a fallback or native KMS claim.
"""
import json
import os
from pathlib import Path
import pwd
import re
import select
import signal
import stat
import subprocess
import tempfile
import time

MATCH_ERROR = "no Vulkan physical device matches the authorized DRM node"
GPU_MARKER = "Vulkan offscreen initial GPU frame completed; no physical presentation"
DEVICE_MARKER = "Vulkan offscreen device:"
VALIDATION_ERROR = re.compile(r"Validation Error:|VALIDATION_ERROR:|\bVUID-|SYNC-HAZARD", re.I)


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def read_log(path):
    require(path.is_file() and path.stat().st_size <= 8 * 1024**2,
            f"missing or excessive synthetic log: {path.name}")
    return path.read_text(errors="replace")


def live_group(pid):
    try:
        os.killpg(pid, 0)
        return True
    except ProcessLookupError:
        return False


def stop(proc, require_graceful=False):
    if proc.poll() is None:
        proc.send_signal(signal.SIGTERM)
        try:
            proc.wait(timeout=30)
        except subprocess.TimeoutExpired:
            os.killpg(proc.pid, signal.SIGKILL)
            proc.wait()
            if require_graceful:
                raise RuntimeError("synthetic compositor did not terminate gracefully")
    # These process groups are created exclusively by this probe. Never touch
    # another session or a system service, even if a child outlives its parent.
    if live_group(proc.pid):
        os.killpg(proc.pid, signal.SIGKILL)
        if require_graceful:
            raise RuntimeError("synthetic compositor left a live process group")
    if require_graceful:
        require(proc.returncode == 0, f"unexpected compositor teardown {proc.returncode}")


def guest_environment():
    require(os.environ.get("LAWN_DISPOSABLE_VULKAN_VM") == "1" and os.getuid() != 0,
            "only the explicitly marked disposable guest user may run this probe")
    require(pwd.getpwuid(os.getuid()).pw_name == "lawn-smoke", "wrong synthetic guest user")
    virt = subprocess.run(["systemd-detect-virt", "--vm"], capture_output=True, text=True, timeout=5)
    require(virt.returncode == 0 and virt.stdout.strip() in ("qemu", "kvm"),
            "requires an isolated QEMU guest")
    require(os.environ.get("LIBSEAT_BACKEND") == "seatd", "must use the real guest seatd")
    runtime = Path(os.environ["XDG_RUNTIME_DIR"])
    logs = Path(os.environ["LOGS_DIRECTORY"])
    require(runtime == Path("/run/lawn-qualification") and not runtime.is_symlink() and runtime.is_dir()
            and runtime.stat().st_uid == os.getuid() and stat.S_IMODE(runtime.stat().st_mode) == 0o700,
            "guest runtime is not private")
    require(logs == Path("/var/log/lawn-qualification") and not logs.is_symlink() and logs.is_dir()
            and logs.stat().st_uid == os.getuid(), "guest logs are not private")
    require(not any(os.environ.get(k) for k in ("DISPLAY", "WAYLAND_DISPLAY", "WAYLAND_SOCKET", "XAUTHORITY")),
            "refusing an ambient display")
    winners=[]
    for card in Path("/dev/dri").glob("card[0-9]*"):
        if re.fullmatch(r"card[0-9]+", card.name) and stat.S_ISCHR(card.stat().st_mode):
            driver=Path("/sys/class/drm") / card.name / "device/driver"
            if driver.is_symlink() and driver.resolve().name == "virtio_gpu":
                winners.append(card)
    require(len(winners)==1, "negative profile requires one actual virtio DRM primary card")
    icds=sorted(Path("/usr/share/vulkan/icd.d").glob("lvp_icd*.json"))
    require(len(icds)==1 and "libvulkan_lvp" in json.loads(icds[0].read_text())["ICD"]["library_path"],
            "exact guest LavaPipe ICD must exist")
    return runtime, logs, winners[0], icds[0]


def refused(command, env, runtime, watched, log, direct=False):
    require(not any((runtime/name).exists() for name in watched), "named path already exists")
    pipe = os.pipe() if direct else None
    r,w = pipe if pipe else (-1,-1)
    args=list(command)+(["--ready-fd",str(w)] if direct else [])
    proc=None
    try:
        with log.open("w") as out:
            proc=subprocess.Popen(args,env=env,pass_fds=(w,) if direct else (),
                                  process_group=0,stdout=out,stderr=subprocess.STDOUT)
            if direct:
                os.close(w);w=-1
            deadline=time.monotonic()+70
            while proc.poll() is None:
                require(not any((runtime/name).exists() for name in watched),
                        "native refused path appeared before ready")
                if direct and select.select([r],[],[],0)[0]:
                    require(os.read(r,2)==b"", "native refusal published ready byte")
                    # EOF while process unwinds is valid; do not poll the pipe again.
                    os.close(r);r=-1;direct=False
                require(time.monotonic()<deadline, "negative native launch timed out, not a valid refusal")
                time.sleep(.05)
            require(proc.returncode != 0, "native refusal returned success")
        if r>=0:
            require(select.select([r],[],[],2)[0] and os.read(r,2)==b"", "native refusal leaked readiness")
        require(not live_group(proc.pid), "native refusal orphaned its own process group")
        require(not any((runtime/name).exists() for name in watched), "native refusal retained named paths")
        text=read_log(log)
        require(MATCH_ERROR in text, "wrong native error (not a valid seat/DRM-owner rejection): "+text[-2000:])
        require(GPU_MARKER not in text and DEVICE_MARKER not in text and "Native Vulkan device:" not in text,
                "native refusal silently selected fallback Vulkan or another device")
        require(not VALIDATION_ERROR.search(text), "unexpected Vulkan validation error during refusal")
        print("NATIVE REFUSAL LOG",log.name,"\n"+"\n".join(text.splitlines()[-60:]),flush=True)
        print(f"VIRTUAL_SEAT_NATIVE_REFUSAL_PASS {log.name}: actual DRM card, no matching Vulkan owner, no ready/socket",flush=True)
    finally:
        if r>=0:os.close(r)
        if w>=0:os.close(w)
        if proc is not None:stop(proc)


def native_negative(runtime, logs, card, icd):
    env=dict(os.environ, VK_DRIVER_FILES=str(icd), VK_ICD_FILENAMES=str(icd), LIBGL_ALWAYS_SOFTWARE="1")
    cap=logs/"vulkan-capabilities.log"
    with cap.open("w") as out:
        result=subprocess.run(["/usr/local/bin/lawn-vulkan-virtual-capabilities","--card",str(card)],env=env,
                              stdout=out,stderr=subprocess.STDOUT,timeout=60)
    text=read_log(cap)
    print(text,flush=True)
    require(result.returncode==0 and "CAPABILITY_QUERY_COMPLETE" in text and "llvmpipe" in text.lower()
            and "DRM_MATCH_COUNT=0" in text and "NATIVE_DRIVER_CANDIDATE_COUNT=0" in text,
            "negative profile requires actual software Vulkan with no native DRM candidate")
    refused(["/usr/bin/lawn-compositor","--renderer=vulkan","--drm-device",str(card),"--socket","lawn-vulkan-denied","--no-xwayland"],
            env,runtime,["lawn-vulkan-denied","lawn-vulkan-denied.lock"],logs/"native-compositor-refusal.log",direct=True)
    # The actual selectable session launcher owns its internal readiness fd.
    # Require the same precise nested compositor diagnostic, nonzero status,
    # no orphan and no live session or DISPLAY publication.
    refused(["/usr/bin/lawn-session","--renderer=vulkan","--drm-device",str(card)],
            env,runtime,["lawn-0","lawn-0.lock","lawn-xwayland.json"],logs/"native-launcher-refusal.log")
    launch=read_log(logs/"native-launcher-refusal.log")
    require("compositor exited before readiness" in launch or "compositor did not publish a valid ready byte" in launch,
            "launcher did not prove actual startup handshake refusal")


def offscreen_positive(logs,icd):
    # Real actual Vulkan binary with explicit --no-drm; no claim of physical
    # output presentation. Use separate home/runtime/bus from the seat probe.
    with tempfile.TemporaryDirectory(prefix="lawn-virtual-seat-offscreen-") as tmp:
        root=Path(tmp)
        for n in ("home","runtime","config","cache","data","state"):(root/n).mkdir(mode=0o700)
        runtime=root/"runtime"
        address=f"unix:path={runtime}/bus"
        env=dict(PATH="/usr/bin:/bin",LANG="C.UTF-8",HOME=str(root/"home"),
                 XDG_RUNTIME_DIR=str(runtime),XDG_CONFIG_HOME=str(root/"config"),XDG_CACHE_HOME=str(root/"cache"),
                 XDG_DATA_HOME=str(root/"data"),XDG_STATE_HOME=str(root/"state"),VK_DRIVER_FILES=str(icd),VK_ICD_FILENAMES=str(icd),
                 VK_INSTANCE_LAYERS="VK_LAYER_KHRONOS_validation",VK_LAYER_PATH="/usr/share/vulkan/explicit_layer.d",
                 VK_LAYER_SETTINGS_PATH="/usr/local/share/lawn-vm-probe/vulkan-validation-settings.txt",
                 DBUS_SESSION_BUS_ADDRESS=address,DBUS_SYSTEM_BUS_ADDRESS=f"unix:path={runtime}/no-system-bus",
                 LIBSEAT_BACKEND="lawn-test-unavailable",LIBGL_ALWAYS_SOFTWARE="1",EGL_PLATFORM="surfaceless")
        bus=None; proc=None; r=w=-1; completed=False
        try:
            with (logs/"offscreen-bus.log").open("w") as out:
                bus=subprocess.Popen(["dbus-daemon","--session","--nofork","--nopidfile",f"--address={address}"],
                                     env=env,start_new_session=True,stdout=out,stderr=subprocess.STDOUT)
                deadline=time.monotonic()+15
                while not (runtime/"bus").is_socket():
                    require(bus.poll() is None and time.monotonic()<deadline,"private offscreen bus failed")
                    time.sleep(.05)
            r,w=os.pipe()
            log=logs/"offscreen-production-entry.log"
            with log.open("w") as out:
                proc=subprocess.Popen(["/usr/bin/lawn-compositor","--no-drm","--renderer=vulkan","--headless-outputs","1",
                                       "--socket","lawn-vulkan-offscreen","--ready-fd",str(w),"--no-xwayland"],env=env,
                                      pass_fds=(w,),start_new_session=True,stdout=out,stderr=subprocess.STDOUT)
                os.close(w);w=-1
                require(select.select([r],[],[],120)[0] and os.read(r,2)==b"R","offscreen GPU did not publish actual ready byte")
                require(proc.poll() is None and (runtime/"lawn-vulkan-offscreen").is_socket(),"offscreen ready lacks actual live socket")
                initial=read_log(log)
                require(GPU_MARKER in initial and DEVICE_MARKER in initial and "llvmpipe" in initial.lower(),"missing actual software Vulkan initial GPU frame")
                for role in ("layer","xdg"):
                    path=logs/f"offscreen-{role}-client.log"
                    with path.open("w") as wire:
                        result=subprocess.run(["/usr/local/bin/lawn-vulkan-shm-client","--role",role],
                                              env=dict(env,WAYLAND_DISPLAY="lawn-vulkan-offscreen",WAYLAND_DEBUG="client"),
                                              stdout=wire,stderr=subprocess.STDOUT,timeout=100)
                    trace=read_log(path)
                    require(result.returncode==0 and f"ACTUAL_SHM_FRAME_PASS role={role}" in trace and proc.poll() is None,
                            f"actual offscreen {role} SHM frame failed; no fallback")
                    parser="lawn-vm-client-trace" if role=="xdg" else "lawn-vulkan-layer-trace"
                    args=["/usr/local/bin/"+parser]
                    if role=="xdg":args += ["--wait","5"]
                    checked=subprocess.run([*args,str(path)],capture_output=True,text=True,timeout=15)
                    (logs/f"offscreen-{role}-trace-check.log").write_text(checked.stdout+checked.stderr)
                    require(checked.returncode==0 and "TRACE PASS" in checked.stdout,"wire callback proof absent")
                    print("OFFSCREEN CLIENT TRACE",role,"\n"+"\n".join(trace.splitlines()[-80:]),flush=True)
                    print(checked.stdout,flush=True)
                    print(f"VIRTUAL_SEAT_OFFSCREEN_SHM_PASS role={role}",flush=True)
                completed=True
        finally:
            if r>=0:os.close(r)
            if w>=0:os.close(w)
            if proc is not None:stop(proc,require_graceful=completed)
            if bus is not None:stop(bus)
        require(not (runtime/"lawn-vulkan-offscreen").exists() and not (runtime/"lawn-vulkan-offscreen.lock").exists(),"offscreen socket leaked")
        print("OFFSCREEN COMPOSITOR LOG\n"+"\n".join(read_log(log).splitlines()[-100:]),flush=True)
        require(not VALIDATION_ERROR.search(read_log(log)),"unexpected validation error in actual guest Vulkan render")
    print("VIRTUAL_SEAT_OFFSCREEN_VULKAN_PASS (actual GPU fence+layer and xdg SHM, no native KMS)",flush=True)


def main():
    runtime,logs,card,icd=guest_environment()
    native_negative(runtime,logs,card,icd)
    # Real selectable default session from *the same* Vulkan-compiled stage.
    # Invalid Vulkan ICD proves no implicit loader initialization by GLES.
    env=dict(os.environ,VK_DRIVER_FILES=str(runtime/"absent-icd.json"),VK_ICD_FILENAMES=str(runtime/"absent-icd.json"))
    # Keep the systemd TTY/session for real seatd; isolate only the owned process group.
    default=subprocess.Popen(["/usr/local/bin/lawn-vm-probe"],env=env,process_group=0)
    try:
        require(default.wait(timeout=230)==0,"same-build native GLES recovery failed")
        require(not live_group(default.pid),"same-build GLES left a synthetic child")
    finally:
        stop(default)
    print("VIRTUAL_SEAT_SAME_BUILD_GLES_RECOVERY_PASS",flush=True)
    offscreen_positive(logs,icd)
    print("LAWN_VM_VULKAN_NEGATIVE_AND_SAME_BUILD_GLES_OFFSCREEN_PASS",flush=True)


if __name__=="__main__":
    main()
