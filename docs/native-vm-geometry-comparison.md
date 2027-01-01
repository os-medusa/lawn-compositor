# Ordinary-client virtual DRM geometry comparison

This is a separate compositor-only diagnostic lane, not a replacement for
`ci/native-vm.sh` or a Shell qualification. No Shell code is built or run.
The original package verifier, guest stage installer, guest probe, first-frame
and KMS progress checkers are used unchanged. No production launcher policy,
authentication, role grant, input or storage boundary changes.

## Observed failure motivating the test

Both previous runs used the same compositor stage from
[validation 52961575669](https://github.com/os-medusa/lawn-compositor/actions/runs/52961575669),
commit `384f24991a75d17f6428cd6e7796ddfe544499a7`, tree
`9db516bfe67efe3984ba55b10f62e25d74595fed`.

| Prior hosted run | Actual virtual mode | Runner/QEMU | Guest kernel | Result |
|---|---|---|---|---|
| [Ordinary VM](https://github.com/os-medusa/lawn-compositor/actions/runs/52963523395/job/163981925059) | 1280×800 | Ubuntu 26.04 / QEMU 10.2.1 | 6.12.122 | First configured SHM frame callback matched; KMS 1→3, completions 1→2; clean teardown. |
| [Shell VM attempt](https://github.com/os-medusa/lawn-compositor/actions/runs/53124921420/job/164508297253) | 800×600 | Ubuntu 24.04 / QEMU 8.2.2 | 6.12.123 | Ordinary SHM witness failed **before the Shell launched**. Four compositor SIGSEGVs in llvmpipe worker threads, followed by exhausted recovery budget. |

Both guest logs report Mesa `25.0.7-2+deb13u1` and LLVM19 `19.1.7-3+b1`.
The failure trace had a configured/acked attachment and a requested callback,
but no matching completion. The ordinary comparison also used 3072MiB guest RAM, while the failed
Shell VM used 4096MiB. Because virtual geometry, QEMU, kernel and RAM differ,
these runs do not establish the cause. They do not indicate a Shell defect.
The failed result remains failed; no alternate successful run can replace it.

## Narrow comparison

The opt-in `Ordinary client native VM geometry comparison` workflow uses one
Ubuntu 24.04 hosted runner, one downloaded and verified Debian generic image,
one immutable verified stable package ISO, and two independent fresh guest
overlays. Both boots use TCG, the same QEMU binary/CPU model, CPUs, RAM,
private synthetic account, normal installed `lawn-session`, and the
unchanged ordinary `weston-simple-shm` qualification. Only the requested
virtio-vga EDID geometry differs (800×600 first, 1280×800 second).

The guest wrapper executes the original ordinary probe in its own shell
process and retains its exit: no shorter timeout, substituted client, retry
or policy change. It independently reads the full actual `wayland-info`
snapshot to require exactly one selected current mode on Virtual-1, normal
transform and scale 1. A preferred-but-not-current mode is not enough.
Guest kernel release, installed-package inventory and emulated CPU flag
digests are recorded and compared, so a package/CPU/kernel drift cannot be
reported as a complete controlled comparison. The image digest and QEMU
version are preserved alongside both serial logs.

After the unchanged probe exits, the wrapper scans the **complete original**
`lawn-session.log` (bounded regular-file read, retained SHA-256, byte count,
ready PID(s) and supervisor event labels), not only the old cleanup's
bounded tail. A successful case requires exactly one ready generation and
no nonzero-exit or signal recovery, explicit replacement, failed replacement
or exhausted restart budget. A definite ordinary failure stays a failure;
absent/truncated lifecycle evidence prevents a complete comparison.

Each case records PASS, FAIL or INCOMPLETE independently. The second guest
still runs after an ordinary first guest failure; a generic VM PASS, missing
geometry, crash/restarted compositor, dropped outcome or mismatched inventory
never proves this comparison. The workflow is successful only if both complete,
comparable ordinary qualifications pass. This diagnostic is one trial per
mode; a difference is evidence for further isolation, not a proven cause.
Neither success nor failure qualifies physical hardware or the Shell.
