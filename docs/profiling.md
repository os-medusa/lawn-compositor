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
