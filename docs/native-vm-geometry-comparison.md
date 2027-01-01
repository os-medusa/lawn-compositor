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

## Completed comparison and one-case QEMU-host continuation

[Comparison run 53127368584](https://github.com/os-medusa/lawn-compositor/actions/runs/53127368584/job/164515924139)
completed both modes independently in Ubuntu 24.04/QEMU 8.2.2, with one
identical image, kernel 6.12.123, package inventory and emulated CPU flags.
Both actual modes failed the original ordinary-client probe (status 1),
with llvmpipe SIGSEGVs and four compositor generations/recovery budget
exhaustion in each complete launcher log. Geometry 800×600 alone therefore
cannot explain this failure. The [exact evidence ZIP](https://github.com/os-medusa/lawn-compositor/actions/runs/53127368584/artifacts/18396737604)
has SHA-256 `3b22e5b327f432776b9a78390691399df06dfebf84e9c7d81fa82a8af9b7c67c`.
The prior FAIL is retained regardless of the next outcome.

A separate explicit push to `validation/lawn-native-qemu-host-comparison`
selects one ordinary 1280×800 case in the **same** comparison harness
(`--qemu-continuation`). The old successful runner route is `ubuntu-latest`;
actual Ubuntu 26.04 and QEMU 10.2.1 / package
`1:10.2.1+ds-1ubuntu3.4` are required and recorded before guest launch.
The one-case lane preserves 4096MiB, four CPUs, `-cpu max`, TCG, virtual
device/EDID, immutable stage bytes, the same original guest setup and
ordinary probe. It never builds Shell.

The official Debian `latest` URL is used only as a locator: the script
requires the exact manifest line from the authenticated previous artifact
and checks the downloaded image bytes against it:

`4fdebd4ab7a53cbda68137f4831551c8d64b0560ec406506bce3d4ecd515b75353ded910e9eb051144d2ef2b4e74d05221c2e6eb5c5b29dcdc9e30ffb88d9ab4  debian-13-generic-amd64.qcow2`

As of preparation (January 1, 2027), that official manifest still matches.
If the original image or QEMU package is no longer available, or the kernel
or installed-package hash does not match the earlier comparison, this lane
fails closed; no replacement fixture is credited. Emulated CPU flags are
recorded and compared but not required to be equal, because the runner/QEMU
group under investigation determines them.

A complete ordinary PASS here would show that the unchanged guest disk,
kernel, packages and 1280×800 geometry do not by themselves force failure;
runner/QEMU/virtual CPU behavior becomes the primary factor to isolate.
A complete FAIL keeps other hypotheses in play. Neither result proves the
root cause or qualifies Lawn Shell, physical GPU, or production desktop.
