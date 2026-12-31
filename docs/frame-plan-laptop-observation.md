# Optional paired laptop observation: EGL/GLES versus Vulkan

Run as part of the **final laptop physical-device acceptance**, once a software
qualified RC is available. It is separate from the mandatory compositor CI,
Stage2 real software-Mesa counters and virtual GPU qualification. No hardware
is needed to continue development. This compares the **actual selected native
session routes**, not API marketing claims or CPU-ICD timing.

## Match the two sessions

- Use one exact Vulkan-capable RC build/package that supports both its normal
  GLES session and its experimental Vulkan session. Select the desired session
  normally from the display manager; do not alter the renderer's admission,
  scanout, synchronization, driver-managed DVFS, device policy or system
  settings for this test. The former compositor GPU boost is retired, not a
  test toggle. Retain the known working Cutefish session for recovery.
- Record source SHA, package SHA256 and expected compositor executable SHA256
  from that candidate's verified build/staging evidence. The read-only tool
  checks the exact running WindowDebug1 service owner's executable hash and
  continuity; its backend label is the operator's actual chosen session, not
  inferred from the filename or sampled counters. Confirm the startup route.
- Use the same internal/external displays, mode(s), fixed refresh, scale,
  brightness, SDR (even if HDR is supported), power profile, AC/battery state,
  input/desktop background services and workload executable/content/cadence.
  Let each session settle for at least 60 s. Avoid recording/screenshot capture,
  updates, changing monitors, dim/sleep, lock, charging or unrelated activity
  during the observation. Record the selected conditions without serial numbers
  or credentials. The tool records readable brightness/platform-profile state
  where exposed, not all vendor controls; operator matching still matters.

For each workload use equal measured intervals (prefer 180–300 s, longer for a
coarse battery meter). Where practical repeat pair order GLES→Vulkan and then
Vulkan→GLES to limit warm-up, thermal and battery-state bias. Keep initialization
and switching outside the measured interval.

| Workload | Evidence and interpretation |
| --- | --- |
| Idle normal desktop | No deliberate input or animation. Observe actual renders, callback-only/idle/present plans, wakes, queued frames and KMS completions; record unexpected background activity rather than assuming zero. |
| Identical forced-composited graphics | Replay the same nonfullscreen graphics workload overlapping another visible window (e.g. translucency plus motion), with identical content, resolution and cadence. Verify **zero** direct-scanout/overlay-frame deltas on both routes; otherwise the pair is not forced composition and must be repeated. No invented disabling switch is required. |
| Eligible fullscreen | Use the same fullscreen client/content/cadence with no overlapping UI/capture. Let GLES use its source-approved direct scanout when actually eligible; Vulkan must keep its current safe composition/no-promotion policy. Report actual route from counters (zero or nonzero); if one route composes while the other scans out directly this is a useful practical distinction, **not intrinsic Vulkan versus GLES energy efficiency**. Never force unsafe Vulkan scanout to make a comparison. |

## Read-only recording

Create one conditions JSON per workload, with the real connector names,
resolution, fixed nominal refresh, scale and matching workload identity. Example
**schema only** (replace values with observations, not assumptions):

```json
{
  "workload_id": "exact workload source/binary/content hash and cadence",
  "outputs": {"eDP-1": {"mode": "1920x1080", "scale": 1, "refresh_hz": 60}},
  "brightness": "same observed level on both runs",
  "power_profile": "balanced",
  "power_source": "battery",
  "warmup_seconds": 60,
  "color_mode": "SDR",
  "background": "same observed background services"
}
```

Inside each ordinary, logged-in Lawn session (not as root), while the chosen
workload is running and settled:

```sh
python3 ci/observe-laptop-work.py record \
  --source-sha "$candidate_sha" --package-sha256 "$package_sha256" \
  --binary-sha256 "$compositor_sha256" --backend gles --scenario composited \
  --seconds 180 --conditions conditions.json --output paired-gles.json --battery
# Repeat in the actual Vulkan session with --backend vulkan and separate output.
python3 ci/observe-laptop-work.py compare paired-gles.json paired-vulkan.json
```

Use `--scenario idle` or `--scenario fullscreen` for other matched workloads.
Omit `--battery` for an AC or counter-only observation. The tool neither starts
nor changes a workload, session, brightness, power policy or GPU setting. It
uses current source `WindowDebug1.OutputStats` (before/after) and independent
actual monotonic intervals. It rejects changed compositor identity, reset
counters, mismatched actual outputs/refresh, changed observed backlight/profile,
unmatched paired conditions or non-composited forced-route samples. Source and
package identities are operator-supplied from the verified build, not a claim
of third-party attestation by this tool.

Retain raw before/after counter records and per-head deltas: actual renders,
KMS submissions and unique completions, direct/overlay routes, missed/requested/
coalesced/skipped wakes, plan causes, demand suppression and queue gauges. Do
not add process CPU across outputs or turn busy%/frame rate into watts. Current
wire has **no actual cumulative upload calls/bytes**; mark live upload telemetry
unavailable. Retain the actual Stage2 software SHM copy/partial-upload fixture
evidence independently. Upload work may be shared on a renderer/device; any
future actual cumulative upload metric belongs at that proven owner, not an
invented per-head split.

With `--battery`, read only real `energy_now` micro-watt-hours at start/end and
15 s intervals. All present batteries must remain discharging, usable counter
sets/calibration must remain stable, and no readable external power supply may
be online. If the battery reading is missing, unchanged (meter resolution),
increasing, invalid, charging or changes identity/calibration, no energy or
watts conclusion is claimed; retain counter evidence and repeat a suitable
longer matched interval. Valid battery decrease is `start_uWh - end_uWh`;
average whole-machine battery discharge is `decrease_uWh × 3600 / (1e6 × elapsed_seconds)`
watts. It is **not GPU/compositor watts**. Compare repeat-pair spread before
interpreting differences, and qualify supported hardware scenarios separately.

`python3 ci/observe-laptop-work.py --self-test` checks metadata-only parser,
route/condition rejection and counter arithmetic. It is not an actual laptop
measurement and this tool is deliberately not part of mandatory CI.
