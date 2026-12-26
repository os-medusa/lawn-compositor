# Release-candidate external shell qualification (software)

Lawn has separately supervised native GPUI Panel and Dock clients. This
qualification uses their existing actual subprocess fixtures against the
**candidate compositor SHA**, not just the older compositor revision in the
client projects' CI. This is an independent software acceptance lane; neither
embedded replacements nor physical equipment are required.

Run **Lawn RC external shell qualification** (native-shell-e2e.yml) manually on
`main`. Both matrix jobs must actually execute the listed tests successfully,
with artifacts tied to the same compositor SHA. The job uses a disposable
Debian container, locked builds, actual client executables, anonymous private
Wayland connections, actual seat/scene events, and lavapipe (no host DRM,
desktop, service bus, or credentials). Explicitly pinned production inputs:

| Client | Production revision | Framework revision | Required tests |
| --- | --- | --- | --- |
| Panel | f88f307fd1ea2799f368b933fccc700be277fa67 | 874c104ccbfc2cdab816f8f2e1f47320b2c952ab | 7 (4 normal, 3 actual ignored subprocess modes) |
| Dock | 7ea0aaed56a070ff68ceda13ca33216fafb4884b | 65c0f0d0b60c8a990d07ce1803e318060ead1ae1 | 5 (4 normal, 1 actual ignored subprocess mode) |

Clients use Toolkit 05facb22b33c24c1bb4f5f166d25b420b448a989; the compositor
retains its separate locked Toolkit 6e6d8d84eb244cd2f2b67abc627f556a378a10b1.
Do not substitute one for the other. The client project's own prepared GPUI
native patches and locked dependency graphs are unchanged. Only its
hash-verified `actual-*-subprocess.patch` is applied to the disposable
compositor checkout (status bootstrap and idle transport retirement are now
production code). The exact original `tests.txt` is used, including the native
role/security regressions. An incompatibility is a failed gate; do not omit
tests, apply outdated production patches, or silently select an older
compositor. There are no changes to the normal compositor binaries or
authentication policy from these fixtures.

The default-feature client executables are built in the release profile and
the fixtures exercise those very binaries. After success, internal
`native-shell-stage-{panel,dock}-<candidate SHA>` artifacts retain the exact
qualified executables, source revisions and binary hashes for the guest.
These are not distro packages or distributable binary releases; client source
repositories currently lack package recipes, dependency/upgrade/conflict
metadata and a verified third-party license manifest for distribution.

Expected evidence: two artifacts
`native-shell-{panel,dock}-<candidate SHA>`, each with actual source commits,
test patch/test-list hashes, Rust versions, executable and lavapipe ICD
hashes, build logs, the enumerated test identities and successful single-test
logs for every required test. The Panel checks mapped layer geometry, measured
live status placement, focused menu and exactly one action, seat revocation
and re-admission, stop/reap, lease EOF and terminal shutdown; the Dock checks
actual task windows, input and reserved work area, fresh activation/restore,
protected window exclusion, stale pointer release rejection, revocation and
cooperative terminal teardown.

## Repeating the source fixture

Use separate fresh disposable isolated checkouts per client with the exact
dependency revisions in the workflow, and the packages shown there. The
non-mutating preflight is also usable in a normal development checkout:

```sh
export LAWN_COMPOSITOR_REV="$(git rev-parse HEAD)"
export LAWN_TOOLKIT_CHECKOUT=/path/to/exact-compositor-toolkit
export LAWN_CLIENT_SOURCE=/path/to/exact-panel-source
bash ci/native-shell-e2e.sh panel --check-inputs
# In the disposable root-owned container only:
export LAWN_DISPOSABLE_E2E_NAMESPACE=1
export EVIDENCE_DIR=/path/to/empty/results
export RC_STAGE_DIR=/path/to/empty/internal-client-stage
bash ci/native-shell-e2e.sh panel
```

Repeat with the pinned Dock source, `dock`, and its own clean compositor
checkout and fresh evidence directory. Preflight proves the exact test-only
patch applies; it is not an executed protocol or GPU test.

## Remaining native session and hardware gates

These two jobs exercise real clients with **headless compositor KMS**, one
client suite per job, rather than a simultaneous installed desktop on a
virtual or physical GPU. They complement, not replace, the packaged virtual
DRM startup qualification. For simultaneous native RC session qualification, run the **Lawn virtual DRM
session qualification** workflow with the successful main validation run ID and
the successful `shell_rc_run_id` for that same compositor SHA. It refuses
non-main, unsuccessful, different-SHA or unrelated workflow artifacts; the
ordinary automatically triggered VM lane remains unchanged. The guest
installs the verified compositor stage plus the two exact qualified release
executables at their root-owned fixed paths, on a disposable virtio-DRM
desktop with Mesa software Vulkan. It asserts both live supervised connections
own visible, buffered layer windows simultaneously by using the existing
read-only WindowDebug1 diagnostic. Actual compositor-child executable paths,
process identities and stable role-window identities are checked around the
SHM frame and KMS completion test, followed by socket teardown and process
reaping. The optional diagnostic role is derived from the live pidfd-backed
connection authority, not from the client namespace/app ID, and withheld
during seat loss, lock or sleep.

Require the separate `native-shell-vm-evidence-<candidate SHA>` artifact and
guest `LAWN_VM_SHELL_PASS` marker. This is an installed-binary VM fixture, not
installation/upgrade of independently owned distro packages. Interactive
menu/status/task round trips and reserved work area are covered by the exact
subprocess fixtures, not a VM click/input injector; interaction on the
simultaneous guest session, actual external services and distro package
ownership/upgrade/revert remain separate acceptance work. Never install a second embedded copy of Panel
or Dock to make this check appear to pass.

Keep this complete-session result distinct from the source fixture artifacts;
neither claims actual physical DRM/HDR/VRR/monitor/suspend/battery results.
Complete the software implementation and integration before the physical
qualification; do not call the resulting RC a stable release until the
physical gate has passed.
