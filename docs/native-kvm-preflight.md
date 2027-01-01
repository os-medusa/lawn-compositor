# Hosted KVM availability preflight (test only)

The existing virtual DRM CI qualification uses QEMU TCG. The preceding
ordinary-client failures/timeouts do not establish a Shell defect.
This separate opt-in preflight answers one narrower question: can the
existing x86_64 hosted runner itself enable KVM, without changing its
permissions, provisioning a runner, or booting a guest?

Push only the opt-in branch `validation/lawn-native-kvm-preflight` to run
the workflow on the same existing `ubuntu-latest` hosted runner route.
The original native VM and Shell qualification workflows are untouched.
The exact runner OS/image/architecture/kernel and actual QEMU version are
recorded. The actual unprivileged runner must successfully open the
existing character device `/dev/kvm` read/write before any QEMU dependency
installation. Absence, denial, a non-character device or root-only access
stops the preflight. It never changes group membership, ACLs or device
permissions, nor attempts to load or create a KVM device. If the ordinary
QEMU package is not already installed, the workflow uses the same normal
hosted-CI package installation as the earlier virtual VM lane, only after
the existing device access is proven. It rechecks device access as the
unprivileged runner before starting QEMU.

QEMU initializes a paused q35 machine with exactly `accel=kvm`, one
`-cpu host` vCPU, 128MiB, no real display/network, no guest or external
media and no guest execution. No TCG or alternative accelerator is offered.
QMP must confirm both KVM present and enabled, and the state
`running=false, status=prelaunch`, before clean process termination.
The [official QMP reference](https://www.qemu.org/docs/master/interop/qemu-qmp-ref.html)
documents that the response to `quit` may be absent on exit; every earlier
query response is mandatory and validated by exact request identity. An
incomplete reply, false KVM state, unexpected run state, nonzero process
exit or bounded 20-second timeout is not AVAILABLE.

This is a local host-accelerator availability check only. No compositor,
desktop user, Shell source, virtual display guest, physical GPU, or
production session is started or qualified. If the hosted preflight
returns AVAILABLE, a separately reviewed later test can use the same
pinned stage and archive, exact ordinary registry/SHM/frame/KMS gate, a
fresh disposable VM with explicit KVM only and recorded guest CPU/runtime.
That later job must independently verify KVM on its own runner; a previous
preflight cannot carry authorization or hardware capability across jobs.
If unavailable, stop; do not grant permissions or substitute TCG.
