# Profiling Lawn Compositor

**CPU hotspots in the current desktop, without restart:** as the session user,
from this checkout, run:

```sh
./scripts/profile-compositor cpu --seconds 15 --output lawn-perf.data
perf report --stdio -i lawn-perf.data --sort symbol
```

This uses Linux `perf` to sample userspace instructions in the process matching
the installed `/usr/bin/compositor` executable. It does not sample all system
processes or record stack memory. If two instances match, specify `--pid PID`;
for a development build, use `--binary /absolute/path/to/compositor`.
The script requires Python 3.9+ on Linux with pidfds. It checks the process
identity and pidfd before and after numeric-PID attachment. Only the threads
existing at attachment are sampled; child tasks are excluded. Use an unlocked
ordinary desktop, not login/recovery or while entering credentials. A recording
with no actual samples is rejected. Sampling needs kernel permission: if access is denied, use the
native trace below instead; no sudo or sysctl change is required by that path.
Raw perf data can include symbol names, addresses and mapped file paths. Keep
it local. Missing symbols? Build this branch using the optional optimized Cargo
profile, keeping the matching binary and debug information:

```sh
env RUSTFLAGS='-C force-frame-pointers=yes' ./scripts/build-stock --profile profiling --locked --bin compositor
```

For a session actually running that build, add `--call-graph` to collect
frame-pointer call chains. A stripped or unrelated binary won't give the same
stacks. This build command does not install it or replace the current desktop.

**Where time went within a frame:** use a normal, non-login native session of
this branch. Supply these environment variables **before starting** the session.
Example from the ordinary user's active login VT with no Lawn session running;
do **not** launch a second compositor from a terminal in the existing desktop:

```sh
env LAWN_PROFILE_TRACE="$XDG_RUNTIME_DIR/lawn-frames.json" LAWN_PROFILE_DELAY_SECONDS=20 LAWN_PROFILE_SECONDS=10 /usr/bin/lawn-session
```

`lawn-session` passes the variables through to its compositor. A display manager
can supply the same variables to its normal session entry; exporting them in a
terminal *after* login won't affect the compositor. The output must be a new
absolute path in an existing writable directory; use a fresh name for each run.
The example waits 20 seconds from recorder initialization, records 10 seconds,
then saves the trace without ending the session. For an interactive workload
such as Overview, give yourself sufficient delay to reach the desktop.
The trace in `XDG_RUNTIME_DIR` is temporary: inspect or copy it before logout.

```sh
./scripts/profile-compositor summary "$XDG_RUNTIME_DIR/lawn-frames.json"
```

The JSON also opens as a Chrome trace in Perfetto. Tracks are logical output
lifetimes, not threads or persistent monitor IDs. Durations are elapsed
**wall time on the CPU path**, not CPU consumption or GPU execution time.
The summary gives nearest-rank p50/p95/p99 and sample counts per stage/output.
A matched commit-to-flip-dispatch interval uses the same output, frame and KMS
cookie; it includes wait and dispatch latency, not just scanout. Neither an
accepted commit nor a flip dispatch alone supplies a DRM presentation timestamp.
`kms.presented`, a calibrated GPU completion mark, a renderer timestamp and a
fence signal are separate point observations. An absent point means no such
evidence in the recording, not zero GPU work. Fixed-mode misses count only
qualified presentations with timely demand; late demand is shown separately.
These are not dropped application frames. Recorder drops
mean the trace is incomplete; never infer a missed frame from a missing event.

For battery comparisons and before/after cumulative scheduling counters, use
the existing [laptop observation tool](frame-plan-laptop-observation.md).
Neither frame timings nor CPU samples alone measure power.

### Start and stop a trace in the running session

Enable the private control socket once when starting a **normal** Lawn session.
For example, from the ordinary user's login VT, only when no session is running:

```sh
env LAWN_PROFILE_CONTROL=1 /usr/bin/lawn-session
```

Then, in the desktop, from this checkout:

```sh
./scripts/profile-compositor trace start --seconds 10
./scripts/profile-compositor trace status
# Optional: stop the exact active generation early. For capture-1.json:
./scripts/profile-compositor trace stop 1
```

The first command returns the generated path; status reports the active capture
or last completed capture. At the end, pass the returned JSON path to
`profile-compositor summary`. Wait for export to complete before opening it.
No restart is needed between captures. Control is optional, local to the
selected compositor and stored in its private runtime directory. A regular
desktop session launched without this option has no control socket. Do not
combine it with the one-shot LAWN_PROFILE_TRACE environment variables.
Use `trace --pid PID start ...` if several matching processes are running.
The tool does not launch or replace the compositor.

To exercise the real local control transport without opening a graphical session,
run the opt-in regression as the ordinary user on a system that permits Unix sockets:

```sh
cargo test --locked -p compositor --lib live_transport_restarts_and_retires_exact_capture -- --ignored
```

The trace summary also reports qualified paired GPU timestamp intervals
(`gpu.render_elapsed_ns`), not GPU utilization, CPU time or allocations.
These cover actual rendered drawing work and may include waits/preemption.
Missing/unsupported timer samples are separate point events, not zero-duration
frames. Latest accepted scheduler-demand-to-qualified-present timing requires
the same output, frame and KMS cookie in both observations; it is not keyboard
or application response latency. Coalesced earlier demand may have waited longer.

### Read-only resource comparison (A/B)

Use the [conditions JSON schema in the existing observation guide](frame-plan-laptop-observation.md#read-only-recording)
to declare real matched display mode(s), scale, nominal refresh, brightness,
power profile/source, workload identity and background. Start each workload
yourself after manually selecting the appropriate compositor build and warming
up the same workload for at least 60 seconds. No test script changes the
session, hardware, configuration, power policy or running applications.

```sh
./scripts/profile-compositor diagnostics --scenario idle --conditions conditions.json --seconds 180 --interval 5 --pss --battery --output before.json
# Manually switch build, repeat the same workload/conditions and warm-up.
./scripts/profile-compositor diagnostics --scenario idle --conditions conditions.json --seconds 180 --interval 5 --pss --battery --output after.json
./scripts/profile-compositor compare before.json after.json
```

Use the same `--pss` mode for both legs, and omit `--battery` when externally
powered. Other scenarios: `composited` and `fullscreen`. The output is a bounded,
owner-only JSON file with exact running executable hash and monotonic samples.
Each metric states its scope:

- Process CPU: all-thread user/system ticks divided by the actual interval,
  percent of one core. Context switches: counters of threads observed surviving
  every sample, not short-lived threads between samples.
- Process memory: sampled RSS and, optionally, PSS from smaps_rollup. Sampling
  PSS scans mappings and adds overhead; avoid it during short frame-timing
  captures. Neither memory measure counts allocations; use a separate allocator
  profiler if investigating allocation churn.
- Device-wide GPU busy, VRAM/GTT and actual HWMON cumulative energy where
  readable. Only devices with DRM descriptors held by the selected compositor
  are considered; this demonstrates device association, **not** exclusive GPU
  use by the compositor. Missing hardware counters, unknown device identities,
  reset/wrapped/unchanged energy are not power estimates. Real energy reports
  watts of the sensor's domain over its interval, not compositor watts.
- Frame work: reuses the exact existing WindowDebug1.OutputStats parsing and
  delta checks; battery: reuses the existing discharging energy_now checking.
  The latter is whole-system battery discharge. Render rates are not physical
  FPS and missing counter groups are not zero.

The comparison rejects mismatched declared workload, interval, settings,
topology/refresh or detected mixed power source. Unreadable actual state is
explicitly marked unverified, permitting only a descriptive comparison for
the affected measurement. Values for different GPU devices, measurement
sources or unavailable metrics are not treated as comparable. Check the sample
counts and repeat if they differ or the run overran the sampling cadence.
Observe normal desktop behavior, not login/lock/recovery or while entering
credentials; if the session changes or sleeps, discard the run. The tool does
not measure thermal/load drift or prove causation from a single A/B pair.
