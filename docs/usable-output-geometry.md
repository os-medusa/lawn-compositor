# Advisory usable output geometry

The existing native display service remains
`ru.medusium.lawn.DisplayConfig`, interface
`ru.medusium.lawn.DisplayConfig1`, object
`/ru/medusium/lawn/DisplayConfig`. `GetState` and `StateChanged` retain
their existing applied-configuration contract. The resting work area
below is **not** another physical display configuration, readiness,
presentation receipt, or input/visibility grant.

## Read-only observation

`GetUsableGeometry()` returns these individually named D-Bus arguments
in order:

| Name | Signature | Meaning |
| --- | --- | --- |
| instanceId | s | Current compositor instance for an available observation |
| seatId | s | Seat of that observation |
| geometryRevision | t | Monotonically increasing advisory invalidation epoch, scoped to the service owner |
| topologyGeneration | t | Current applied topology correlation |
| appliedRevision | t | Current applied configuration correlation |
| available | b | True only for a positively settled current layer/WM geometry |
| outputs | a(t(ssasiiiiiiiiuub)) | Actual output incarnation plus existing logical display row |

Each nested logical-display row has the established field order: logical
ID, explicit Wayland output name, ordered physical destination IDs,
logical bounds (x, y, width, height), resting work area (x, y, width,
height), scale numerator in 120ths, rotation, primary. The work area
includes the existing owner's settled ordinary reservations, not a
transient overview/popup placement or the base physical-layout area.
Rows are ordered by their current Wayland name. The outer unsigned
64-bit incarnation identifies the actual live compositor output
instance. Equal names/rectangles/logical IDs need not identify the same
incarnation. It is **not** a Wayland registry-advertised number, a
client-local Wayland object ID or a Toolkit monitor index.

`available=false` always means unknown/withdrawn (including pending
reflow, unavailable owner and retained recovery globals). No rows or
stale correlation are returned: instance and seat are empty, both
configuration correlation numbers are zero. The independent
geometryRevision is still present. An available observation with no
rows is a positively settled empty output set; do not mistake it for
unavailability. A transient read that cannot re-prove a previously
available observation returns `org.freedesktop.DBus.Error.Failed` instead
of contradictory rows at the old ready revision. Unrelated source work
can finish without any geometry invalidation. On this transient error,
discard the attempted observation and retry a bounded number of times on
a later client event-loop turn while geometry is needed; if still busy,
leave geometry unavailable until renewed demand or a relevant update.
Do not poll the service. By contrast, a successful `available=false`
reply withdraws geometry: wait for invalidation or owner change rather
than retrying just because the rows are empty. Reads never reflow or
publish work.

`UsableGeometryInvalidated(geometryRevision: t)` is an invalidation hint,
not the data. It is emitted by the existing observation publisher after
a source burst is settled/withdrawn. Refetch rather than reconstruct
rows from the signal. Revisions may skip values; a genuine source ABA
can advance the epoch even if the final rectangles match. A direct HDR
preference-only record can advance appliedRevision without advancing
geometryRevision. Accepted new configuration publication may
conservatively withdraw during its uncertainty interval. Revisions do
not inherit physical display configuration semantics. The available
snapshot is advisory and may be unavailable on backends without a
positively proven current layer aggregate.

## Consumer mapping and ordering

Subscribe to the invalidation signal, existing configuration signal,
and D-Bus service-owner changes before the initial read. This procedure
assumes the D-Bus service and the Wayland connection are already known
to belong to the same compositor instance/session. Matching names, even
across two reads, cannot establish that prerequisite. If the session
binding is unknown, do not map the observation. Bind actual Wayland
outputs and use the explicitly published `wl_output.name` (v4):

1. Read an available geometry observation G1 from the current service
   owner. Retire old geometry upon withdrawal, owner replacement or
   observed mapping change.
2. Issue and process a Wayland roundtrip after G1, including registry
   add/remove. An output first bound while dispatching that roundtrip may
   not have delivered its initial events yet. Process another roundtrip
   if necessary to receive the current name and `wl_output.done` batch
   for each candidate. Select only a unique, fully reported, live output.
   A missing/ambiguous name, incomplete batch or removal leaves the
   mapping unavailable; do not reuse the old resource or guess.
3. Read G2 again. Accept the mapping only if the service owner,
   compositor instance, seat, geometry revision, correlation
   (topology/applied revision), logical name/ID, destinations and
   incarnation are still exactly current and match G1. Allow no older
   response to replace a newer or withdrawn observation. On mismatch,
   discard the observation and refetch on the next actual update;
   no ordinary-window fallback based on display-name guessing.

The roundtrip/refetch orders observations on these two connections; D-Bus alone cannot identify a client-local `wl_output`
resource. A later concurrent output replacement can still occur after
the observation. Normal Wayland role lifecycle and current output
checks remain authoritative. The existing session/owner observation
controls visibility, input and lifetime independently; geometry does
not grant or restore those privileges and is not proof that a hardware
frame has been scanned out.
