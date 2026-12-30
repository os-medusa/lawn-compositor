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
synchronized dependencies; see [content update admission](content-update-admission.md) for exact CU cutoffs and cancellation semantics. Retained scene damage is distinct from the pending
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
* The output damage ledger stages damage by global submission token. An
  accepted queue reservation is not a presentation; lost/discarded frames
  retain unpaid damage. Renderer repair history is separate from display debt.
* Candidate geometry and acquire dependencies come from committed surface
  state, independent of sampled textures. Eligible direct scanout is attempted
  before EGL acquisition; independent nonmirrored outputs use their own
  viewport, and native atomic test/commit remains authoritative.
* GPU sampled resources and validated plane reservations retain client storage
  through handoff. Unknown/failed fence proof never becomes an implicit
  completion. A dropped committed KMS route quarantines storage; cross-owner
  reclamation requires a confirmed dark route, not a new flip alone.
  Client capture writes have a separate exclusive destination
  claim; unproven completion does not permit reuse.
* The native layer-shell v1 role uses the same WM stacking/work-area and
  input owners. External panel/dock reservations are not a second WM.
  Native authenticated lock/login, physical scans, production shell policy
  and packaging still require their own validation. Unsupported global
  capabilities remain unavailable.

## Explicit synchronization: identity and ordering boundary

The release obligation belongs to a committed buffer use, not to the lifetime
of its Wayland timeline proxy. Completion of a use is separate from successful
delivery of its release point. A failed or unconfirmed release must not be
reported as safe storage reuse.

The pinned `wayland-protocols = 0.32.8` protocol XML
(`staging/linux-drm-syncobj/linux-drm-syncobj-v1.xml`, interface version 1)
requires acquire < release when both points refer to the identical DRM syncobj
timeline. For genuinely different timelines the numeric values are
incomparable: equal and reversed point values are valid. A single imported
timeline has a stable local identity. Distinct imports do **not** establish
that the underlying kernel timelines differ.

Linux DRM v6.12 allocates a new handle per syncobj import and a new open
file description per independent export
([kernel implementation](https://github.com/torvalds/linux/blob/v6.12/drivers/gpu/drm/drm_syncobj.c#L639-L708)).
Neither handle values, descriptor numbers, anonymous inode metadata, nor
distinct userspace wrapper identities identify a kernel syncobj across
independent exports. A positive same-open-file-description query
([F_DUPFD_QUERY](https://github.com/torvalds/linux/blob/v6.12/fs/fcntl.c#L373-L386))
on live, validated original export descriptors would establish a shared
export; a negative or unavailable query would not establish distinct
syncobjs. Lawn does not retain extra import descriptors for this partial
test. Any future adoption needs workload evidence and bounded descriptor
ownership as well as tests on the supported native kernel.

The current `conflicting_points` validation is complete for reuse of a
single import, not for arbitrary aliases. Do not broaden it into rejection
of legal independent timelines. The protocol advises clients to use
separate release timelines for independent buffers because signal order is
not guaranteed and signalling a point may also signal lower points. Current
fence state and point counts are mutable synchronization state, not identity
evidence; querying or mutating a client timeline cannot supply a durable
identity contract. General alias handling needs an authoritative kernel
identity capability or a refined protocol contract. Until then, record the
limitation rather than claiming complete alias validation.

The wire ordering regression exercises same and separate **mock** timelines.
The mock creates a fresh independent timeline per import, so it cannot
qualify kernel fd alias identity. Native validation must distinguish reusing
one import, duplicated export descriptors, independent exports of one syncobj,
and independent syncobjs.

## Verification

Use existing real Mesa/pixel, isolated Wayland socket and controlled DRM
fixtures. Run targeted tests during parallel implementation, integrated
`cargo check --locked --all-targets` and full suite on the merged candidate.
Native hardware absence is not a coding blocker, but it does not qualify a
stable physical desktop release. Do not advertise production readiness just because a synthetic check passes.
See [validation](../validation.md) for executable, package and hardware gates.

Native authenticated locking remains deliberately unavailable until a real
trusted UI/auth owner is connected. In particular, a blocked transition must
not reassert prior client planes during lost-flip recovery: before enabling
production lock, implement and test a fresh secure image or positively dark
CRTC route with real replacement proof. The current recovery never reports
an unproven secure presentation.
