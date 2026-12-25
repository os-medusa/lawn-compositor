# Transactional Lawn compositor core

Baseline: `2443d963cdbdff84cff457e28b54a7870481a2ab` (source port stage 270).
This coordinated replacement is the only evolving compositor core. The pinned
stage 270 SHA remains the comparison baseline. Development commits may land
in main after their verified local gates; a development commit is not a stable release.

## Ownership

The common SessionRuntime owns WM, input, scene, secure session, Wayland and
XWayland lifetimes. The native and diagnostic headless adapters share that
owner, with a native backend responsible for real initial output configuration.
Only a successfully initialized socket/session is ready. Login and shared
session lock services must not be advertised before their authenticated owner
is available.

Surface commits have permanent roles, explicit configuration phases and
synchronized dependencies. Retained scene damage is distinct from the pending
storage upload region. FramePlanner chooses work on an output before renderer
target acquisition. Frame callback pacing does not imply composition or
presentation feedback.

```text
Wayland / XWayland / Input
       -> shared SessionRuntime / SurfaceTransaction
       -> Retained Scene (committed generation + consumer index)
       -> FramePlan per output
       -> EGL/GLES RenderExecutor / KMS DeviceCoordinator
       -> CompletionLedger (hardware proof / discard / quarantine)
```

A failed or unknown KMS result must not certify a secure screen or release
potentially in-use scanout resources. An explicit blocking recovery may prove
replacement, but cannot invent presentation timestamps. Recovery schedules a
fresh real frame. Failed render/commit preserves output damage debt.

## Integration work

* Native runtime and shared owner, generation-aware XWayland, surface/XDG
  transaction and existing Cutefish protocols, security grants and lock
  readiness, real output selection and status item bounds.
* Separate callback-only frame plan and physical presentation; uncertain KMS
  route evidence and forced repaint on nonpresented failure.
* Further unified frame/resource planning must separate committed scanout
  metadata from sampled textures, record GPU/KMS/capture use by generations,
  and prove fence completion. No universal multi-monitor promotions without
  per-CRTC/device plane constraints or atomic fallback; retain EGL/GLES and
  existing safe primitives.
* Layer shell, native authenticated lock/login, physical scans, capture
  completion, production shell policy and packaging require their complete
  ownership contracts. Unsupported global capabilities remain unavailable.
  Existing shell runtime is not a second authoritative owner of external panel
  or dock work areas.

## Verification

Use existing real Mesa/pixel, isolated Wayland socket and controlled DRM
fixtures. Run targeted tests during parallel implementation, integrated
`cargo check --locked --all-targets` and full suite on the merged candidate.
Native hardware absence is not a coding blocker, but it does not qualify a
stable physical desktop release. Do not advertise production readiness just because a synthetic check passes.
See [validation](../validation.md) for executable, package and hardware gates.
