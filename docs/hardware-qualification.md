# Native release: physical-device qualification

Physical equipment availability is not a development or integration gate.
Implement the native route and its error handling; run the locked build,
automated tests, software Mesa (llvmpipe/lavapipe), mock KMS and isolated
Wayland/XWayland clients, and qualify the assembled session in the software
virtual GPU lane. Produce an explicitly labelled release candidate from that
evidence. Do not substitute a synthetic implementation for a real native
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
| Native DRM/KMS | Open the real graphical session; verify rendering, input, direct scanout where eligible, matching unique presentation completions, VT switch and return; no leaked or stale frame/route ownership. | Pending |
| HDR | On an HDR-capable output, test source HDR10 capability, SDR→HDR and HDR→SDR transitions, 10-bit target/metadata and recovery; compare output to the known SDR baseline, not just property state. Do not require managed HDR on the experimental Vulkan SDR route. | Pending |
| VRR and refresh | On a VRR-capable display verify actual variable-refresh presentation and fixed-refresh fallback; verify supported 60/120 Hz modes, fullscreen/windowed transitions and recovery without assuming requested refresh is achieved. | Pending |
| Suspend and resume | Test lock, lid/suspend and resume; verify display restoration, no exposure of protected frames, restored input and correct output-present barriers; verify GPU boost withdrawn while locked/asleep. | Pending |
| Monitors | Internal eDP and available external HDMI/DP; hotplug/unplug, resolution, independent and mirrored modes, primary changes, fractional scale/rotation, reattach after sleep; exercise active capture and client relocation/retirement. | Pending |
| Battery and power | With matched brightness/mode/refresh/profile and workloads, compare idle, typical desktop, fullscreen and locked/sleep behavior on AC and battery. Record observed battery drain or power telemetry over stated intervals; no wattage claim from process CPU or compositor scheduling counters alone. | Pending |

For each row, record backend, exact steps, result (pass, fail, pending
or justified not applicable), relevant logs/counters and any reproducible
failure. Separate observed device behavior from software simulation.
Do not infer physical GPU import/export, HDR/VRR, power efficiency or
suspend correctness from mock KMS or software renderer passes. Preserve
failure evidence; fix and repeat only the affected scenario and dependent
regressions on the next candidate.
