# Optional matched laptop observation: EGL/GLES A/B/A

Run as part of the **final laptop physical-device acceptance**, once software
qualified candidates are available. It is separate from mandatory compositor
CI and synthetic software-Mesa counters. No hardware measurement is needed to
continue development. Current main/develop packages use native EGL/GLES only;
the experimental Vulkan route is deferred to its separate development branch.
Do not look for a Vulkan session in the current package. The observation tool
can still read and compare historic Vulkan-capable trace records.

## Match three sessions

- Define A as a known working EGL/GLES build/policy and B as the candidate
  EGL/GLES build/policy. Run A1, then B, then the **same** A build and policy as
  A2. Choose normal supported session entry; do not force promotion, bypass
  synchronization, or alter device/driver-managed DVFS policy. The former
  compositor GPU boost is retired, not a test toggle. Retain a known working
  session for recovery.
- Record exact source SHA, package SHA256, and expected compositor executable
  SHA256 from each candidate's verified build/staging evidence. A1 and A2 must
  have identical hashes and declared variant. If A and B use the same build
  with different supported policies, record distinct `--variant` labels.
  The read-only tool checks the exact running WindowDebug1 service owner's
  executable hash and service identity at the endpoints. The backend label
  remains the operator's actual session, not inferred from a filename.
- Match internal/external displays, mode(s), fixed nominal refresh, scale,
  brightness, SDR (even if HDR is supported), power profile, AC/battery state,
  input/desktop background services and workload cadence. Use public or
  synthetic workload test data; record an agreed synthetic fixture/variant
  identifier and reproducible cadence, not a window title, URL, command line,
  input text, personal content, serial number or credential. Let each session
  settle for at least 60 s. Avoid recording/screenshot capture, updates,
  monitor changes, dim/sleep, lock, charging or unrelated activity during the
  observation. The tool records readable brightness/platform-profile state
  where exposed, not all vendor controls; operator matching still matters.

For each workload use equal measured intervals (prefer 180–300 s, longer for a
coarse battery meter). Keep initialization, changing sessions and warm-up
outside those intervals. Require both A estimates to be reproducible before
interpreting B. Where practical repeat the entire A/B/A order under matched
conditions; report the observed spread, rather than selecting the best run.

| Workload | Evidence and interpretation |
| --- | --- |
| Idle normal desktop | No deliberate input or animation. Observe actual renders, callback-only/copy-only/idle/present plans, wakes, queued frames and KMS completions; record unexpected background activity rather than assuming zero. |
| Identical forced-composited graphics | Replay the same nonfullscreen synthetic graphics workload overlapping another visible window (e.g. translucency plus motion), with identical resolution and cadence. Verify **zero** direct-scanout/overlay-frame deltas in all three runs; otherwise composition is not isolated and must be repeated. No invented disabling switch is required. |
| Eligible fullscreen | Use the same fullscreen synthetic client/cadence with no overlapping UI/capture. Allow ordinary direct scanout only when actually eligible. Report actual direct/overlay route counts and unique completions. If one build composes while another scans out directly this is a useful practical work distinction, not proof of intrinsic renderer or GPU energy efficiency. |

## Read-only recording

Create one conditions JSON per workload, with the real connector names,
resolution, fixed nominal refresh, scale and matching workload identity. Example
**schema only** (replace values with observations, not assumptions):

```json
{
  "workload_id": "public synthetic fixture ID, exact fixture build and cadence",
  "outputs": {"eDP-1": {"mode": "1920x1080", "scale": 1, "refresh_hz": 60}},
  "brightness": "same observed level on both runs",
  "power_profile": "balanced",
  "power_source": "battery",
  "warmup_seconds": 60,
  "color_mode": "SDR",
  "background": "same observed background services"
}
```

Record each run inside its ordinary, logged-in Lawn session (not as root),
while the chosen workload is running and settled. For example, use the same
conditions file and this helper with the exact build identities:

```sh
observe() {
    python3 ci/observe-laptop-work.py record \
      --source-sha "$3" --package-sha256 "$4" --binary-sha256 "$5" \
      --backend gles --variant "$2" --scenario composited --seconds 180 \
      --conditions conditions.json --output "$1.json" --battery
}
# Execute each command only in the corresponding ordinary session, after warm-up.
observe A1 baseline "$a_source" "$a_package" "$a_binary"
observe B candidate "$b_source" "$b_package" "$b_binary"
observe A2 baseline "$a_source" "$a_package" "$a_binary"
# Compare both treatment pairs; retain the unchanged input records.
python3 ci/observe-laptop-work.py compare-same-renderer A1.json B.json
python3 ci/observe-laptop-work.py compare-same-renderer A2.json B.json
```

Use identical A hashes and variant in A1 and A2; compare A1/A2 spread from
their raw per-run deltas/rates, not by treating them as distinct variants.
The pair comparator correctly rejects an identical build/variant comparison.
For each output calculate rates from that run's cumulative-counter deltas
and actual elapsed seconds. Keep both A rates and B's rate; if the A1/A2 spread
is comparable to the apparent B effect, report uncertainty and repeat the
experiment rather than declaring an improvement.

Use `--scenario idle` or `--scenario fullscreen` for other matched workloads.
Omit `--battery` for an AC or counter-only observation. The tool neither starts
nor changes a workload, session, brightness, power policy or GPU setting. It
uses current source `WindowDebug1.OutputStats` (before/after) and independent
actual monotonic intervals. It rejects changed compositor identity, detectable
counter resets, mismatched named output sets/configured refresh, changed
observed backlight/profile, unmatched paired conditions or non-composited
forced-route samples. The existing output rows are named per live driver, not
a verified persistent output incarnation; a same-name replacement between
endpoints need not be detectable. Discard any run with a topology/lifecycle
change, even if counters still increase. Source and package identities are
operator-supplied from verified evidence, not a third-party attestation.

Retain before/after counters and per-head deltas. Interpret the existing fields
according to their source semantics:

- Requests by startup/resume/scene/surface/decoration reason, coalesced/skipped
  wakes, demand suppression and the queue gauges are scheduler facts. The
  five reason counts cover the requests; they are not unique presentations.
- Idle, callback-only, copy-only and present plans are plan outcomes or
  attempts; a copy-only plan can also dispatch callbacks, not a count of
  copied images/bytes. The present causes can overlap. Render counts are actual
  renderer begins, KMS counts are accepted frame submissions, and accepted
  queued work can later be discarded. Only matching unique completions
  establish completion progress; do not equate route counts to actual scanout.
- The optional damage-clips-accepted count is not pixel area; adaptive healthy
  samples and up/downshifts are counters under the separately reported queue
  mode. The A and B modes may intentionally differ; read their counters with
  those mode labels. Preserve before/after pending gauges, not their sum.
- The tool now retains these optional existing attribution groups when
  available. Missing whole groups in legacy traces remain explicit `N/A`,
  never zero. A partial, malformed, duplicate, reset or changing group
  between endpoints invalidates the observation; in paired results a metric
  absent from either leg is explicitly not comparable.
- `refresh-Hz` is the configured nominal mode refresh; `pacing-Hz` is the
  driver's intended pacing rate. Neither is measured physical scanout FPS.
  Keep observed unique completions over the measured interval separate.

Do not add process CPU across outputs or turn busy%/frame rate into watts.
This wire has **no actual cumulative upload calls/bytes**. The separate
[TextureUploadStats diagnostic](texture-upload-diagnostics.md) describes
hierarchy-level transactions, including potential no-ops; it is not read by
this tool or a per-output measure. Retain actual software SHM upload fixtures
independently. No per-surface identities or application data are requested by
this observation.

With `--battery`, read only real `energy_now` micro-watt-hours at start/end and
15 s intervals. All present batteries must remain discharging, usable counter
sets/calibration must remain stable, and no readable external power supply may
be online. If the battery reading is missing, unchanged (meter resolution),
increasing, invalid, charging or changes identity/calibration, no energy or
watts conclusion is claimed; retain counter evidence and repeat a suitable
longer matched interval. Valid battery decrease is `start_uWh - end_uWh`;
average whole-machine battery discharge is `decrease_uWh × 3600 / (1e6 × elapsed_seconds)`
watts. It is **not GPU/compositor watts**. Compare the A1/A2 spread before
interpreting differences, and qualify supported hardware scenarios separately.

`python3 ci/observe-laptop-work.py --self-test` checks metadata-only parser,
route/condition rejection, optional attribution arithmetic and missing-data
comparison. It is not an actual laptop
measurement and this tool is deliberately not part of mandatory CI.
