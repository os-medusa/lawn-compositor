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

## Exact archived-image control after the new-runner timeout

[Run 53129812507](https://github.com/os-medusa/lawn-compositor/actions/runs/53129812507/job/164523534256)
verified Ubuntu 26.04 runner image `20261220.41.1`, QEMU 10.2.1,
the same newer guest disk/6.12.123 kernel/package inventory and the
immutable stable package. The emulated CPU flags differed from the Ubuntu
24.04 run. The original ordinary registry probe timed out (status 124)
before confirming a mode or starting the SHM client. The complete launcher
log had one ready PID and no restart; no llvmpipe segfault was observed.
On cleanup, OutputStats responded: one startup KMS commit, zero unique
completions and one pending submission, at 17,967ms duration and 18,388ms
process CPU. Ordinary success is **not** established, nor is a permanent
compositor stall. The [exact evidence ZIP](https://github.com/os-medusa/lawn-compositor/actions/runs/53129812507/artifacts/18398390427)
has SHA-256 `001f6096773d20d12217b35360bfb6c1ebaafb1854225de37116a882b9ed6841`;
this INCOMPLETE and the earlier FAIL remain recorded.

The historical successful ordinary VM used Debian 6.12.122, 3072MiB and
default virtio-vga geometry (observed 1280×800), QEMU 10.2.1 on runner
image `20261214.36.1`. Its [evidence ZIP](https://github.com/os-medusa/lawn-compositor/actions/runs/52963523395/artifacts/18329961102)
has SHA-256 `c115907c9bb2335a004df62a12d737ff00fb28aa461d1d8387f9a71acb70a101`.
It contains the exact image digest, which matches the official
[Debian 20261217-2695 archive checksum](https://cloud.debian.org/images/cloud/trixie/20261217-2695/SHA512SUMS):

`9f1a8c1fbca490070086a4c815400a9e6da6815aabe14cc855f295177feb51b4d24eb88beeafcd8979231f7b0571b03cea264aa4a1c4eb8e18fcbcf8fb953c96  debian-13-generic-amd64-20261217-2695.qcow2`

The archived file returned HTTP 200 on January 1, 2027; its full bytes have
not yet been downloaded by this preparation. A separate opt-in push to
`validation/lawn-native-old-image-comparison` selects one fresh ordinary
1280×800 guest (`--old-image-control`). Unlike the historical PASS, this
case retains **the current** explicit EDID, 4096MiB, four CPUs, CPU max,
TCG, exact stage/source and unchanged original guest installer and probe.
The actual runner image `20261220.41.1`, Ubuntu 26.04 and exact QEMU
package are mandatory; image/runner drift, missing archive or wrong guest
kernel (anything other than 6.12.122+deb13-amd64) never admits a substitute.
The archived manifest and downloaded bytes must match the pinned digest.

The guest inventory and emulated CPU flag hashes are recorded by the same
existing pre-probe mechanism. The result compares the actual installed
package hash and CPU flags with the current newer-image case; the historical
full package hash was not recorded and is explicitly unknown. Guest package
installation still uses the unchanged original apt configuration, so the
older image/kernel/full package environment is a group of potential
differences, not a single-variable kernel proof or exact old-runner
reproduction. No timing, client, lifecycle, current-mode or KMS gate is
changed. COMPLETE means the archived-image **ordinary** control returned a
conclusive result, not that the earlier INCOMPLETE run has been superseded.
A control PASS supplies a possible ordinary VM baseline for further work;
FAIL/INCOMPLETE retains the blocker. Neither qualifies Shell or identifies
a single cause, and no physical hardware claim is made.

## Final historical virtual RAM/device group control

The [archived-image run 53131834539](https://github.com/os-medusa/lawn-compositor/actions/runs/53131834539/job/164529887187)
verified the old image and kernel 6.12.122 on current runner image
`20261220.41.1`, QEMU 10.2.1, the same emulated CPU flags as the
newer-image timeout and a different installed-package inventory.
It nevertheless timed out at the **same** original registry gate
(status 124), before confirming a mode or starting the SHM client.
The full launcher log had one ready PID, no restart, no llvmpipe SIGSEGV
and graceful shutdown. OutputStats reported one startup submission,
zero unique completions and one pending submission at 20,044ms duration
and 20,529ms process CPU. Its [exact evidence ZIP](https://github.com/os-medusa/lawn-compositor/actions/runs/53131834539/artifacts/18398143837)
has SHA-256 `c039bb85e0b008807f4262403a4d1e016b3e279837eef5b3c5a522e58c2de44f`.
The result does not support an explanation based only on the newer Debian
image/kernel, while a permanent stall or exact cause is still unproven.

The final opt-in branch `validation/lawn-native-historical-config-comparison`
selects one `--historical-config-control` guest on the same current
runner/QEMU, same exact archived image, same exact installed guest kernel,
package-inventory and CPU-flags hashes as that INCOMPLETE run, and same
immutable stage. It restores only the virtual RAM/device **group**
from the earlier PASS: `-m 3072` and `-device virtio-vga`, without
an explicit EDID, xres or yres override. The TCG machine, CPU max, four
vCPUs, setup, ordinary client and all deadlines remain as before.
The host records the actual chosen QEMU arguments in inputs.txt.
1280×800 is the intended observed mode, not a forced EDID; the same strict
existing current-mode/scale/transform checks decide whether it qualifies.

No prior result is overwritten; a different actual package inventory,
CPU flags, kernel, runner, QEMU or image is INCOMPLETE rather than
credited as an equivalent test. The historical successful runner image
(`20261214.36.1`) differs from the current verified one, and its full package
inventory is unknown; this is not a reproduction of every historical
input. The two altered virtual settings form one diagnostic factor,
not an isolated cause. An ordinary PASS would provide a candidate virtual
baseline; a FAIL or INCOMPLETE leaves the original ordinary-client blocker.
Shell is never executed or qualified by this test. No product changes,
timeout increase, or additional critical-path instrumentation.
