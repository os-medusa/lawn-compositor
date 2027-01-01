# Disposable Lawn Shell virtual DRM compatibility probe

This is a **test-only** lane. It does not modify compositor qualification
(`ci/native-vm.sh` still refuses external desktop components), the ordinary
desktop startup, packaging, the protected login/lock path, or any authority
contract. The existing successful Sway qualification is the reference
control, not evidence of native Lawn compatibility.

The new workflow `Disposable Lawn Shell virtual DRM qualification` is
triggered only by explicit dispatch or `validation/lawn-shell-vm-smoke` pushes.
It obtains the internal default GLES compositor package from successful
main validation [52961575669](https://github.com/os-medusa/lawn-compositor/actions/runs/52961575669),
commit `384f24991a75d17f6428cd6e7796ddfe544499a7`, tree
`9db516bfe67efe3984ba55b10f62e25d74595fed`. The package artifact is pinned;
expiry or mismatch is a hard failure. Its normal archive provenance verifier
and guest stage installer are used unchanged, not run with an external-shell
option.

The host builds the exact public Shell source
[`ae9756d`](https://github.com/os-medusa/lawn-shell/commit/ae9756d6d04f9a45f1e749d89d5dde781a2083de),
tree `8cb50efde76d25d266a623f5b2c9abe62e3d0aec`, fresh with its already
reviewed three-overlay lock and only `isolated-content-smoke` feature
(no default Shell D-Bus feature). This single ELF must pass the exact Sway
control, then is transferred in a separate readonly ISO with a fixed manifest.
The guest's root setup verifies the ISO and uses the old package setup
unchanged; it never runs the Shell binary as root, changes real application
authority, installs it into the package, or accepts a caller-supplied ELF.
No cross-repository token is needed.

The guest uses QEMU TCG, an actual **virtual** virtio DRM/KMS device, installed
Lawn session entry point and a software Vulkan CPU driver for the Shell
client. Virtual resolution requests 800×600; the unchanged Shell probe must
independently observe its required mode, logical geometry, output identity,
configure/ack, newly attached buffer, exact native presentation, passive Top
LayerShell, empty input, and all three roots retired per process. If actual
geometry, Vulkan/Wayland interoperability or protocol behavior is unsuitable,
the test fails rather than changing the role or falling back.

An ordinary mapped `weston-simple-shm` witness starts before the Shell.
The witness and actual direct compositor worker identities (PID + Linux proc
start time) must remain unchanged. After **each** of two clean Shell process
exits, the witness must issue and commit a new frame request after the captured
trace byte boundary and receive the callback on the original XDG root. The
existing OutputStats comparison requires actual virtual KMS submission and
completion progress over the test interval. The final ordered serial check
also compares the exact control ELF SHA with the guest's verified executable
and requires both rounds and ordinary compositor shutdown.

The guest owns a disposable user and session bus. The passive Shell process
is separately launched on the explicit fixture socket, with fresh
home/config/cache/data/state directories, absent bus addresses, and no
inherited activation environment. No live user services/storage, credentials,
privileged role grants, focus/input actions, host display or GPU passthrough.
No claim of graceful or abrupt **live** Shell/session integration, crash
recovery, hardware/power, physical scanout or production readiness follows
from this virtual qualification. Actual results must be reported for the
exact workflow tree and build, not the prior Sway-only evidence.
