# Native release: physical-device qualification

Physical equipment availability is not a development or integration gate.
Implement the native route and its error handling; run the locked build,
automated tests, software Mesa (llvmpipe/lavapipe), mock KMS and isolated
Wayland/XWayland clients, and qualify the staged compositor session in its
software virtual GPU lane. The actual assembled desktop (including current
external components) has a separate software release-candidate acceptance
boundary outside compositor CI; see [native-shell-qualification.md](native-shell-qualification.md).
Produce an explicitly labelled release candidate from the applicable evidence. Do not substitute a synthetic implementation for a real native
path, or describe the candidate as a stable release before physical
qualification.

This checklist is the separate, final physical-device lane. Run it as a
single qualification session after the compositor and required shell
components are integrated. Use the same candidate source revision and package
hashes as in the software report. Leave untested rows as **pending**, with a
reason; use **not applicable** only when the feature is explicitly outside
the candidate's supported scope (record the reason and user-visible
limitation). A failed or pending required supported scenario prevents
declaring a stable release, not continuing development.

## Record before testing

- Candidate commit, package hashes, Toolkit and external shell revisions;
  build, isolated-protocol and virtual-GPU evidence links.
- Kernel, Mesa/driver versions, GPU(s), display connector/EDID modes, output
  scale/rotation and selected renderer (default EGL/GLES, or experimental
  Vulkan SDR where qualified).
- AC/battery state, power profile, display brightness and refresh rates.
  Do not save credentials or device serial numbers in the report.
- Keep the original Cutefish session available for rollback.

## Final physical test matrix

| Scenario | Acceptance evidence | Physical status |
| --- | --- | --- |
| Native DRM/KMS | Open the real graphical session; verify rendering, input, direct scanout where eligible, matching unique presentation completions, VT switch and return on the default EGL/GLES backend; no leaked or stale frame/route ownership. Experimental Vulkan intentionally terminates on lost seat: verify fail-closed retirement, then explicit new session entry, not live VT resume. | Pending |
| HDR | On an HDR-capable output, test source HDR10 capability, SDR→HDR and HDR→SDR transitions, 10-bit target/metadata and recovery; compare output to the known SDR baseline, not just property state. Do not require managed HDR on the experimental Vulkan SDR route. | Pending |
| Fixed refresh | On available displays (including VRR-capable hardware), verify supported fixed-refresh modes such as 60/120 Hz, fullscreen/windowed transitions, actual presentation cadence and recovery without assuming a requested refresh is achieved. | Pending |
| Variable refresh (VRR) | Experimental explicit per-output opt-in is implemented and software-tested. Start a normal fixed-refresh session first, then use `lawn-session --vrr-output='<exact persistent-display-key>'` for a supported independent physical output (repeat for other selected outputs). Compare actual presentation cadence under changing frame demand, flicker and visible latency against the fixed baseline; exercise lock/sleep, mirroring, hotplug or rejected transitions, and return to fixed refresh with the normal launcher without the option. Unselected/unsupported routes must stay fixed; an acknowledged `VRR_ENABLED` property is not itself proof of physical variable cadence. Record these in the same final physical test session. | Pending |
| Suspend and resume | On the default EGL/GLES session test lock, lid/suspend and resume; verify display restoration, no exposure of protected frames, restored input and correct output-present barriers; use normal driver-managed DVFS (no compositor-forced clock or profile). Experimental Vulkan is not a live-resume qualification if libseat withdraws the device: require secure terminal teardown and fresh native session. | Pending |
| Monitors | Internal eDP and available external HDMI/DP; hotplug/unplug, resolution, independent and mirrored modes, primary changes, fractional scale/rotation, reattach after sleep; exercise active capture and client relocation/retirement. | Pending |
| Battery and power | With matched brightness/mode/refresh/profile and workloads, compare idle, typical desktop, fullscreen and locked/sleep behavior on AC and battery. Record observed battery drain or power telemetry over stated intervals; no wattage claim from process CPU or compositor scheduling counters alone. | Pending |

For the optional matched idle/composited/fullscreen EGL/Vulkan observation, see
[paired laptop frame-work and battery protocol](frame-plan-laptop-observation.md).

For each row, record backend, exact steps, result (pass, fail, pending
or justified not applicable), relevant logs/counters and any reproducible
failure. Separate observed device behavior from software simulation.
Do not infer physical GPU import/export, HDR/VRR, power efficiency or
suspend correctness from mock KMS or software renderer passes. Preserve
failure evidence; fix and repeat only the affected scenario and dependent
regressions on the next candidate.
