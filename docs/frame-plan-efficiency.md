# Stage 2: deterministic software frame-work comparison

The ordinary compositor CI/virtual DRM smoke remains independent of external
Panel/Dock. This is an additional explicitly run qualification for the
integrated source revision, not a system power benchmark or native scanout
qualification. It measures whether the common source frame planner avoids
unnecessary actual work, separately from later physical-device tests.

The two exact `stage2_frame_plan_efficiency_actual_*` fixtures share the same
source `SceneOutputBinding`, `SurfaceDispatcher`, two independent output
viewports, FramePlan/scheduler and recording KMS event ledger. One uses actual
EGL/GLES Mesa pbuffer pixels, the other actual CPU Vulkan local images and
completed fence/readback. The native recording KMS adapter is the existing
controlled fixture; it never registers a real framebuffer or manufactures
native GPU synchronization proof. Both source outputs use composition for
this comparison, not direct scanout/to-device import. Warm-up/modeset is
excluded from the steady-state counter deltas.

| Workload | Required evidence per output |
| --- | --- |
| Settled idle | No rearming, new render target begin, GPU completion or KMS commit. |
| Explicit spurious scene wake on left | Exactly one actual idle plan, no GPU/KMS work on either head. |
| Actual committed callback-only request on left | Exactly one callback-only plan and one client callback; zero additional GPU/KMS frames or presentation credit. Unrelated head positively suppresses demand before a scheduler request. |
| Actual left/right SHM damage, one at a time | One actual new composition, matching recording KMS submission and unique completion, one frame callback, valid matching presentation feedback; unaffected head has no new GPU/KMS work or scheduler wake (its demand probe is suppressed). Actual pixel readback changes the 2x2 damage region but retains pixels outside it, and the applied SHM copy releases. |

The raw `LAWN_STAGE2_STATS` rows are the real `OutputStatistics` wire format
with target-begin/readback, actual callback and recorded KMS counters from the
fixture. `frame-plan-evidence.py` reuses the ordinary VM output row parser,
requires both exact single-test PASS logs and all six distinct phase/head
snapshots, computes nonnegative actual deltas, rejects reset/missing rows or
non-independent wakes, and compares the two render/commit/plan results.

The separate source upload-debt fixtures assert real memfd release and only
applied dirty tree membership/work, including synchronized and fence-held
commits, visibility and destruction. The real native EGL sparse-pixel fixture
checks conservative occlusion and reveal; separate scene-damage fixtures
assert preserved display debt, capture, blur and protected fallback. The actual
CPU Vulkan recorded-image versions and partial-update tests check unchanged
outside pixels. None implies that every Vulkan native acquired slot can reuse
partial content; repair requires exact proven slot history. Do not treat an
upload recorder's call/region counts as actual GPU timing or scanout proof.

After source integration, in the same disposable development environment used
by the software Vulkan validation, run explicitly:

```sh
export LAWN_EXACT_SOURCE_SHA="$(git rev-parse HEAD)"
export LAWN_TOOLKIT_CHECKOUT=/path/to/exact-toolkit
export LAWN_EVIDENCE_DIR=/path/to/fresh/results
# For a rootless software Mesa sysroot, explicitly select its CPU ICD JSON:
# export LAWN_STAGE2_VK_ICD=/path/to/lvp_icd.json
# Local locked caches may use CARGO_NET_OFFLINE=true.
bash ci/qualify-frame-plan.sh
```

This builds the exact test targets once and resolves libtest executables from
Cargo JSON, then runs precisely the named cases (one required result each).
Keep the evidence source/tree/lock/ICD/layer IDs, executable hashes, full logs,
comparison JSON and checksum manifest. Alternatively use the actual already
compiled `drm_framebuffer` feature binary for the two named tests with
`--exact --nocapture --test-threads=1` (Vulkan also `--ignored`) and run
`python3 ci/frame-plan-evidence.py GLES_LOG VULKAN_LOG`, retaining the exact
build/source/binary identity. Parser self-tests use metadata-only synthetic
records and **do not qualify any GPU**.

Interpret only software counts such as avoidable wakeups, real target begins,
recording KMS commits and completions. CPU ICD wall times and process CPU are
not comparable physical Vulkan/GLES energy consumption, and are excluded
from the comparison. Device driver-specific memory, synchronization, refresh,
throughput and battery/energy consumption must be measured on the same real
hardware, workload, brightness and refresh after the RC is integrated. See
[hardware-qualification.md](hardware-qualification.md).

## Opt-in shared native queue policy

The ordinary GBM/EGL and Vulkan paths still use the source limit of two
accepted pending frames. To qualify adaptive buffering on a real native
session, set `LAWN_ADAPTIVE_BUFFERING=1` in the compositor's launch
environment. An unset value (or any value other than `1`) retains the
fixed source policy. Each native output, including a subsequently connected
monitor, uses the same scheduler and evaluates its own timing evidence.
Outputs without a monotonic presentation clock, unsynchronised refresh
routes and secure-session scanout stay at the source limit.

The experiment begins at two. It allows one only after 60 consecutive
confirmed, timely, nonqueued presentations at the current known period,
each with actual measurable drawing and sufficient remaining latch time.
Untimed direct scanout, unknown timestamps, delayed delivery, missed or
late frames and queue overlap cannot authorize a downshift. Expensive
measured draw/full-repaint demand, failures, VT suspension, changed
periods or invalidated timing restore the original capacity and require a
fresh proof window. Evidence also expires on the next request after the
source's ten-second full-repaint memory interval. No additional idle
timers, dropped requests, buffer retirement, feedback credits or
renderer-specific frame planners are introduced.

WindowDebug1 output statistics append `adaptive-queue-enabled`,
`adaptive-healthy-samples`, `adaptive-downshifts` and
`adaptive-upshifts`. `pending-limit` is the current capacity;
`pending-high-water` is historical and can exceed the current limit after
a downshift. Already accepted work is not revoked when the capacity
changes. These are scheduling facts, not physical energy or guaranteed
latency measurements. Run the original fixed-depth workload first and
then the identical workload with the opt-in on the same display, refresh
and power profile before drawing any laptop-performance conclusion.

## Optional per-output VRR selection

The native VRR request is explicit and repeatable through the normal
packaged session launcher: `lawn-session --vrr-output='<persistent-display-key>'`.
The launcher forwards only the same validated exact physical selection to
the compositor, including through either D-Bus re-exec path. The installed
default session entry omits the option and stays fixed-refresh by default. The key is the exact physical monitor identity already stored under
`monitors` in `${XDG_CONFIG_HOME:-$HOME/.config}/medusium/ru.medusium.lawn.DisplayConfig.json`,
such as an `edid:` SHA-256 key, an `edid:…@port` disambiguated key, or a
`port:` key. Copy the complete saved key and quote it in the launch command;
a session's `output-…` UUID or a connector name such as `DP-1` is not a
persistent key. Multiple instances of the option request only those monitors.

A missing/unplugged or ambiguous key stays unselected; the selection is
resolved against each current validated hardware snapshot without aliases or
wildcards. No automatic/all-output request, virtual output, headless mode or
login-session activation is supported. Matching identity alone does not prove
a supported, unmirrored, active route or a successful KMS commit: the native
owner must admit the actual accepted state, and secure/unknown routes remain
fixed or withdrawn. Software checks are not physical VRR, energy or latency
qualification.
