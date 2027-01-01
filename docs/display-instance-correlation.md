# Public advisory display instance correlation

Native desktop Lawn Compositor advertises the optional
`lawn_display_instance_v1` Wayland global (version 1), defined in
`protocols/lawn-display-instance-v1.xml`. The native runtime registers
it from the same existing DisplayManager and Wayland server that it
passes to its NativeDisplayController. It is absent in native greeter
and headless startup; no new restricted global or identity gate is added.

On bind the resource emits one `identity(instance_id: s, seat_id: s)`
event. Both fields are the existing DisplayConfig public correlation
labels, not newly allocated secrets. The process creates the instance
label once at startup; it is not a persistent machine identifier. The
seat label is the source's existing DisplayConfig seat label, not a
Wayland registry name or a client-local seat object ID. The only request
is the destructor `destroy`. No mutable state, subscriptions, output
work or privileges are associated with a bound object.

The observation is immutable for this native runtime lifetime and does
not change with hotplug, display modes, lock/unlock or seat activity.
The global retires with the native owner. Treat its disappearance,
connection loss, unexpected event or inconsistent labels as withdrawal.
If the existing DisplayConfig service does not register or cannot
provide a current observation, there is no cross-transport correlation.
The global alone does not establish service readiness.

Clients performing ordinary read-only placement or lifecycle
observation may compare the tuple with the current DisplayConfig1
`GetState`, `GetUsableGeometry` or `GetOrdinaryUiLifecycle` identity
fields, using the literal global on their actual rendering connection.
Independently track the D-Bus owner, Wayland connection and registry
lifetime, and observe invalidations before accepting a read. Do not
search for similarly named outputs or reconstruct either identity.
Missing data, owner/connection/global replacement or tuple mismatch
withdraws the correlation; use the existing ordered reads and actual
Wayland registry checks for geometry.

**Matching public labels are not authentication.** They cannot prove
the identity of a D-Bus caller, compositor or client, bind a trusted
session/connection, admit ordinary or privileged surfaces/actions,
grant input/capture, or prove visibility, unlock, or presentation.
They prevent accidental mixing of advisory observations only. Use the
existing separately verified session and authoritative Wayland role,
lock, permission and frame lifecycle contracts; never derive a Security
Scope or new trust from this tuple.
