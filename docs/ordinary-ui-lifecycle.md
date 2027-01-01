# Advisory ordinary UI lifecycle

The existing native display service
`ru.medusium.lawn.DisplayConfig`, interface
`ru.medusium.lawn.DisplayConfig1`, object
`/ru/medusium/lawn/DisplayConfig`, provides a coarse, read-only observation
from its actual native SessionController owner. It is not another session
controller or an admission mechanism. The existing GetState,
GetUsableGeometry, configuration and lock contracts are unchanged.

`GetOrdinaryUiLifecycle()` returns these individually named D-Bus
arguments in order, using the service's existing same-user authorization
without requiring an active graphical session:

| Name | Signature | Meaning |
| --- | --- | --- |
| instanceId | s | Observed compositor instance |
| seatId | s | Seat of the observation |
| lifecycleRevision | t | Service-local advisory invalidation revision |
| status | u | Coarse ordinary UI observation |

Status values:

- 0: **Unknown**. No native desktop observation is attached, or its owner
  has retired. Both identity strings are empty. Revision 0 means no
  observation has been attached in this service lifetime.
- 1: **Covered or inactive**. The existing native owner's ordinary
  supervised-shell condition is false. Clients should withdraw ordinary
  UI assumptions and discard work requiring the observation.
- 2: **Ordinary current advisory**. The existing native owner's condition
  for ordinary supervised-shell activity is true (active logical session,
  awake and actual seat owned). This does not assert anything about the
  caller's own connection, admission, presentation, visibility, startup
  cover, input authorization, an unlock result or any protected surface.

Only a native desktop owner attaches the observation; the login/greeter
and isolated/headless owners do not attach. The existing native
controller verifies that the SessionController is its actual backend
owner before attaching. The observer retains no new session authority.
No raw session state, secure epoch, reason, person or credential data is
exported. Status is not a substitute for the existing compositor's
ordinary or secure authorization checks.

A lifecycle revision starts at 0 and advances on attachment, observed
state/sleep/seat lifecycle edges and retirement. Actual lifecycle edges
can advance it even if the final coarse status is unchanged. The
revision is local to the display service owner and does not encode raw
session transition numbers, physical display topology or geometry
revisions. A transient inability to re-observe the same live session
and hardware identity (including publication in progress or a lifecycle
edge not yet observed), loss of the weak source, or revision exhaustion
returns `org.freedesktop.DBus.Error.Failed`. No contradictory positive
status is returned under the old revision. A successful Unknown reply
withdraws the observation; its revision does not restore any authority.
Reads do not mutate session state, issue render work, or publish.

`OrdinaryUiLifecycleInvalidated(lifecycleRevision: t)` is only an
invalidation hint. The existing session observer schedules a coalesced
hint on the owning event loop; multiple observed edges can result in
one hint and skipped revisions. The signal carries neither the status
nor the reason for the edge. Subscribe to it and to D-Bus service-owner
changes before the initial read. Also discard ordinary observations
when existing display/Wayland lifecycle events invalidate their context.
Fetch current state rather than reconstructing it from a hint; reject
older results, different owners, identity changes, unavailable reads and
Unknown. For transient read failure, retry a bounded number of times on
a later event-loop turn only as needed; do not poll.

This is an advisory observation for withholding stale activity, not a
new trust relationship between a D-Bus client and a Wayland connection.
A caller must not use the identity strings, revision, or status 2 to
establish that relationship or admit ordinary/privileged UI. Independent
native connection association and the existing authoritative role,
lock and presentation lifecycles remain required; the observation alone
cannot establish external Shell readiness. No session or rendering
policy is weakened.
