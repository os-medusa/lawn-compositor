# Unified external Shell: scoped role contract (#21, proposed)

This is a design freeze for review against compositor
`b9714f36e6f37321aa4cf3ef6c807664596f99eb`. It describes the proposed
additive wire path; **none of the new interfaces or the unified launch mode
is advertised or implemented by this document**.

## Boundary and launch

Lawn Shell is one supervised installed process, one GPUI application, one
rendering Wayland connection. Dock and Panel are distinct server-validated
role associations, not distinct operating-system security principals. This
prevents accidental mixing of role-specific surfaces, events and operations;
it does not isolate compromised modules of the same trusted process.

Keep the existing `ExternalShell` supervisor and installed-process/connection
checks. The unified mode is explicitly selected by the compositor/session
owner, not by finding a package, a client argument, namespace, app ID, name,
PID or advisory event. The existing separate Dock and Panel route remains the
default until the complete unified path is ready and explicitly selected.
A unified launch is one ordinary `lawn-shell` entry with the existing
supervised private Wayland transport and approved launch environment. No new
credential mechanism or general shell authority is introduced.

Modes are mutually exclusive throughout startup, restart and shutdown.
Installability is not readiness. Do not start the old components alongside
unified components, even on failure: retire the old mode's process, role
resources and service ownership before entering another mode. Keep windows,
compositor, native Login/Lock, capture, clipboard and ordinary applications
unchanged. Restart supervision uses the existing owner. No package selection
or handoff changes in the prerequisite slices.

GPUI must prove its actual live renderer adopted the supervised launch route
without silent fallback. A named display, a public compositor label, a
LayerShell namespace or a request to create a role is not such proof.

## Association before any root

Proposed additive global `lawn_shell_role_manager_v1` (version 1) is visible
only on a presently verified unified supervisor connection. Bind itself
grants no component rights and emits no application state. Existing
`PrivilegeGate::is_supervised_shell` remains the legacy single-component
predicate; neither its meaning nor the trusted/capture classes expand.

The manager has `destroy`, `host_current`, `host_inactive` and terminal
`retired`. These are observations of the current server-owned supervisor
connection and its actual SessionController's
`allows_supervised_shell()` condition, not a general credential or a
component/input grant. On initial binding and each real change emit the
current state; no repeated positive state for an unchanged lifetime.
Withdraw all component associations before reporting inactive or retired.
After inactive, a later current state begins a fresh local host scope,
never revives old role objects or their children. No private session epoch
or lock reason is exported. A stale manager is terminal on supervisor loss.

This witness must exist *before* root creation so the client can correlate
real native connection identity with its independently verified session bus,
read-only display-instance tuple and existing G1 / actual Wayland roundtrip /
G2 geometry mapping. D-Bus lifecycle and geometry stay advisory and cannot
grant a role. No circular dependency on an already accepted Dock/Panel root.

## Typed root associations and wire

On this same live manager:

* `prepare_panel_role(id: new lawn_panel_role_v1, root: wl_surface, output: wl_output)`
* `prepare_dock_role(id: new lawn_dock_role_v1, root: wl_surface, output: wl_output)`

The role interfaces are version 1, with `destroy`, `accepted` and terminal
`revoked`. `accepted` refers only to the exact returned object and its root;
it does not establish a presented frame, press serial, input grant, or
component service readiness. A denied association returns revoked and inert;
a stale/revoked association is never reactivated.

Prepare a virgin root on the independently mapped exact native output,
**before** creating its LayerShell role or committing any mapped content.
This requires a real GPUI same-connection pre-role native hook; do not
mark an already mapped root retroactively. Preparation is a pending
association, grants nothing and reserves no area. Validate the actual
server-owned root/output resources on this connection and the current
supervisor/session. Reject any existing role, mapping, associated
surface tree, buffer or incompatible pending state. The native
LayerShell creation must subsequently use this very root/output.

**Server-enforced bootstrap**: the existing layer/control and surface
transaction owners mark this precise pending root, not all surfaces on the
connection. From preparation through acceptance they withhold effective
input, keyboard interactivity, and work-area reservation. An uncommitted
virgin root may still have default input state, but no mapping/input is
allowed until the actual first content commit explicitly installs an empty
input region and zero exclusive zone, with no keyboard grab. Validate
pending/committed state and effective reservation *before* scene/WM/input
side effects, including child attach/reparent, subsurface and popup
operations: initial GPUI bootstrap is one root with no associated child
surface tree. Incompatible commits or associated tree changes revoke and
close the pending role root without applying the incompatible state.
No automatic ordinary remap of this same retired root. A genuinely
ordinary surface not prepared for a role retains the existing ordinary
LayerShell behavior and cannot retroactively become a scoped role.

Only after an actual accepted configure and mapped passive commit, under
the same supervisor/session/root/output and still-passive tree, can the
server emit the role association's `accepted`. The Panel uses a top band,
top edge/left/right anchoring without keyboard grab; the Dock uses its
existing eligible top-band bottom/left/right edge conditions. The
requested role alone is not authority. After acceptance, normal permitted
same-root geometry/input changes must use the existing LayerShell and
input checks and actual frame receipt; this association never grants
additional input or reservation capabilities. Any incompatible change
must invalidate the role before its dependent privileged effects.

At most one pending or accepted role per component in the first unified
mode, on distinct native roots. This preserves the existing singleton
status-host and global-menu owners and per-layer edge owner. Verify both
legacy clients' actual root counts before switching; if a supported
component needs simultaneous privileged roots, do not enable this limited
mode until that layout contract is handled. No implicit extra-root
capability. Role state belongs to the existing layer/control owner, not a second
service. Independently validate each operation against its exact association,
underlying mapped LayerShell root, output incarnation and current session.
A permitted same-root configure/reservation change requires a fresh content
receipt, not a role transfer; an unmapped, retired, moved-to-different-output
or no-longer-eligible root terminates the association. Never reuse a
resource number or identity as a successor lifetime.

Child resources are created only through their accepted typed role. The
proposed interface names are:

| Role | Request | Existing child interface |
| --- | --- | --- |
| Panel | `get_global_menu` | `cutefish_global_menu_v1` |
| Panel | `get_appearance` | `cutefish_panel_appearance_v1` |
| Panel | `get_status_host` | `lawn_status_host_v1` |
| Dock | `get_toplevel_list` | `ext_foreign_toplevel_list_v1` |
| Dock | `get_preview_manager` | `lawn_dock_preview_manager_v1` |

All children above use fixed typed version-1 constructors. For the
existing Dock task-manager v3 use a separate statically typed *factory
interface*, not another service: `lawn_shell_dock_task_factory_v1`
advertised at version 3. Bind has no data or role effect; the sole
constructor is present since version 3:

```
get_task_manager(role: lawn_dock_role_v1,
                 id: new lawn_toplevel_task_manager_v1)
```

Validate the exact accepted current Dock role from the same unified
connection and its original root/session before creating the child. The
factory resource and child must both be version 3. A lower-version factory
has no constructor and reveals nothing. Destroy remains version 1. This
does not expose the existing connection-wide task-manager global or
modify its legacy v1/v2/v3 binds. No arbitrary interface-name/version
request, generic bind, or string-selected capability exists.

Why separate typed factory: in the resolved wayland-scanner 0.31.11
`src/client_gen.rs` a fixed-interface constructor has a generated typed
return and no independent version argument. wayland-backend 0.3.17
`src/rs/client_impl/mod.rs` derives the fixed child's version from the
parent and rejects a mismatched child version; its
`src/rs/server_impl/client.rs` creates the child at the actual parent
version. An interface-less generic new ID is not a general server
constructor in that implementation. Raising all role/manager interfaces
to v3 would also propagate version 3 to their fixed version-1 children,
including the Panel children, before considering the existing wire/version
semantics. Keep the role/ordinary constructors at v1 and isolate the one
statically typed v3 factory. Confirm the generated Rust interfaces and
version flow before publishing the XML; no new dynamic bind workaround.

One current Dock inventory lineage per accepted Dock association: one
live foreign list, one live task manager and one current extension per
eligible handle, with one preview-manager path. Retire previous objects
before accepting a new lineage; do not allow a sibling/old list, handle,
manager or task to service a new association merely because it still
belongs to the same connection. Permit renewal only under a current role
and the existing owner/availability rules. Destroy or retire all child
resources and subscriptions on role retirement. Preserve the old
single-component behavior and the existing capture list/handle lineage.

## Existing service owners, not parallel APIs

| Owner/source | Required unified behavior |
| --- | --- |
| `core/external_shell.rs`, `core/session_services_runtime.rs`, `wayland/privileged_client.rs` | Reuse existing installed-process supervisor and connection lifetime, distinct unified class without legacy component, trusted or capture privileges. Mutually exclusive launch modes. |
| `wayland/protocols/layer_shell.rs` | Own the typed role association with its exact live layer/root/assigned native output. Revoke on mapping or lifecycle loss. Existing legacy follow-primary logic unchanged; unified Dock uses explicit selected output. The rotation shell window observer consults actual role association, not connection-wide classification. |
| `global_menu.rs`, `panel_appearance.rs` | Instantiate existing resource under Panel context. No initial state or later updates outside current Panel association and existing session policy. Existing global-menu revision, activation serial and source owner rules unchanged. |
| `status_host.rs` | Existing singleton attached to the exact accepted mapped Panel root. Keep current geometry, epoch, placement and withdrawal rules; child cannot select a different layer. |
| `foreign_toplevel_list.rs`, `toplevel_task.rs`, `toplevel_task_roster.rs`, `toplevel_task_application.rs`, `dock_preview.rs`, `core/capture_runtime.rs` | Every unified list/handle, task-manager/task, roster, preview and edge request/egress belongs to the same accepted Dock association. Check exact list and extension lineage, role and current session; preserve protected-family and original operation constraints. The application-task module also observes and emits app menu/badge changes and owns menu activation/preparation and group-close paths; all subscriptions, callbacks and outgoing application snapshots must pin the same exact current Dock role and task incarnation, not the old connection-wide predicate. Preview/edge layer must be the same exact Dock root; preserve actual one-use seat input and native owner checks. No second list inventory or change to capture access, resolver or pixels. |

No legacy global is exposed to the unified route by broadening a
connection-wide role predicate. Child ownership is carried by the server's
actual resource binding and non-reused role lifetime, not a caller-supplied
boolean or name. A versioned/typed role path must also validate delayed
callbacks and outgoing snapshots, not just incoming bind.

Notifications, launcher, ordinary UI, screenshot and clipboard services
do not inherit Dock or Panel privileges. Keep ordinary native surface
rules and their existing independent owner/session/action contracts.
Do not create a new notification role or claim input/scanout/work-area
readiness from any observation in this proposal.

## Retirement and implementation gate

On actual connection/process loss, blocked session, sleep, inactive seat,
role/root destruction, invalid mapped output or incompatible layer shape,
the server's control owner retires the association and children immediately.
Every effect and egress must recheck that lifetime independently of event
delivery. Client-facing revoked/closed events are withdrawal notifications,
not the authority mechanism. No late callback can restore a retired
association. Re-admission constructs new objects under current lifecycle
and exact mapped root. Already queued events cannot be recalled; clients
must discard observations on known invalidation. The existing compositor
input/lock checks remain authoritative.

Implementation order for independent review:

1. Review the above wire/ownership contract and exact protected-operation
   inventory. Do not register a half-complete manager or launch a new route.
2. Add the unified host observation and typed passive preparation/acceptance under the
   existing owner, with activation disabled pending the complete path.
3. Reuse each existing service owner through the accepted role contexts.
   Audit every legacy connection-only authorization, operation, deferred
   callback and data egress; no widened legacy global or additional rights.
4. Attach the GPUI client's actual inherited-route observation, root and
   native receipt adapter to the same first connection. Attach the Shell
   host to its existing single App and explicit server lifecycle, and mount
   the existing real component views. No second transport, process or scanner.
5. Only after all required component paths are coherent, separately select
   unified launch and service-ownership handoff, keeping the legacy startup
   route available for rollback. No change of the working Login/Lock path.

Do not call this provisioning/contract work successful native session
integration. Real installed-host qualification remains with the maintainer.

### Initial non-authoritative source slice

`protocols/lawn-shell-role-v1.xml` records the typed schema only; it is
not registered in the native server. The existing surface hierarchy now
exposes the actual pending/committed bootstrap facts (including explicit
empty versus absent input region, root-only pending/committed layout and
held child commits). The same-owner `ProtocolState::shell_bootstrap_root_facts`
read additionally correlates the exact live root/output resources on
one client and requires the existing dispatcher's already borrowed
hierarchy. Consume it synchronously in the preparation/pre-publication
guard; neither a detached snapshot nor a successful read is a role
preparation or a permission.

`ProtocolState::observe_shell_layer_mapping` observes the existing native
layer, root, output and exact WM mapping window without keeping them alive.
A root/output/resource loss or remap makes the observation unavailable.
It delegates the current mapped-window read to the shared
`LayerSurface::current_mapped_window` used by existing Dock previews and
Panel status hosts; no second state or mapping policy is introduced. The
scoped observation adds exact original native resource, active output and
window-incarnation checks. Its current facts support the eventual role
association's own passive, session and output checks, not input or
presentation proof.

These observations do not enforce passive bootstrap by themselves. The
unified preparation owner must install the actual restrictive state and
check it before commit publication, child/popup attachment, or WM/input
effects; this complete guard and verified supervisor lease are prerequisites
to exposing any manager, accepting any role, or changing launch selection.

The additive supervisor-lifetime slice distinguishes a unified host from
both legacy single-component targets in the existing supervised connection
owner. Reservation is mutually exclusive with the legacy mode; the same
installed-process supervisor and existing exact connection/process lease
are required. Existing legacy component predicates do not recognize the
unified target, and no trusted or capture class changes. An opaque weak
host observation checks its exact underlying supervisor owner and actual
client; it does not retain the lease, create a session scope or grant any
component operation. The current launch owner still calls only the
legacy constructor. No endpoint is started and no protocol is advertised
by adding this lifetime class. A future passive preparation owner must
validate the actual native client with this observation and the existing
current session before marking a particular root.

### Concrete passive-lifecycle handoff (server / native GPUI)

The following narrows the implementation boundary after the source-only
prerequisites on `a7ae03b`. It does not register the schema or select a
new launch mode.

1. **One actual host owner.** The existing non-login
   `SessionServicesRuntime` supplies its native `PrivilegeGate` and
   `SessionController` to the existing layer/control owner. Bind the
   scoped role manager only for the exact live unified supervisor
   observation (`UnifiedHostObservation::matches`) when its complete
   dispatch path is ready. Use `allows_supervised_shell()` and the
   existing private lifecycle-transition observation and session
   callbacks, not exported labels; a new current scope never reuses a
   retired one. Legacy Dock and Panel remain the only launch mode until
   the real supervised GPUI route and the complete role path are ready.

2. **One preparation, before the layer request.** GPUI's exact-output
   open path already resolves the current output token/revision on its
   rendering connection. Use a distinct typed scoped open request; the
   native backend itself prepares Dock or Panel on the actual just-made
   root and that same native output, immediately before its existing
   LayerShell constructor. No application callback, raw connection,
   nested dispatch or second transport is needed. Require the original
   live server host scope on that connection, not merely an inherited
   route observation. Ordinary LayerShell opens remain unchanged.

   On the server, the preparation owner checks the actual manager
   client, current session scope, exact root/output resources and
   `shell_bootstrap_root_facts` within the existing hierarchy borrow.
   Current empty state alone cannot prove that a root was never used.
   The initial supported route needs a freshly created, never-committed
   root (before even an initial null commit) and no prior role, buffer,
   held CU or associated tree. Preserve this virgin/retired history in
   the existing surface owner for that resource lifetime. A failed or
   abandoned preparation cannot turn the same prepared resource into an
   ordinary surface. Preparation grants nothing; it adds the passive
   bootstrap restrictions to that root only.

3. **Actual immutable admission boundary.** Only the corresponding
   native LayerShell role on the same exact explicit output may follow a
   preparation. No automatic output placement, child attachment,
   associated popup, alternate role or status slot for a pending root.
   Check the native layer commit snapshot with zero zone/no exclusive
   keyboard before enqueue. Check the actual input state captured for
   each admitted root CU: the initial bufferless configure commit may
   have absent input state; any mapped content requires explicit empty
   input. Never substitute a later pending region or requested layer
   state for the earlier captured CU. An isolated pending root has no
   child SCU dependencies or preview-cache publication. Recheck its
   original live host scope, root, output and exact captured passive
   state at the sole `SurfaceHierarchy::admit_candidate` boundary:
   after mutable `validate_batch` callbacks and the existing dependency
   graph recheck, immediately before constructing `AdmittedBatch`.
   No intervening callback or mutation may separate that check from
   admission. Active, scene, layout and input state are still unpublished.
   Its pre-publication veto is not a substitute for terminal retirement.

4. **Accept and retire on actual ownership changes.** Reuse the existing
   layer configure/commit and reflow path; only a current mapped
   passive root confirmed through `observe_shell_layer_mapping`
   may emit the typed association's `accepted`. The publication path
   must observe a genuinely admitted and applied mapped CU for this
   exact role lifetime; receipt of a CU or a validation callback is not
   success, and a rejected, failed or cancelled CU cannot establish
   acceptance. It grants no authority and is not a frame or input receipt.
   Subsequent effects and egress still require the exact current
   association, existing session,
   operation, input and geometry checks. Mark role and children stale before
   any invalidation callback; retirement closes/unmaps the exact layer
   through its existing owner, settles reservations, and makes queued
   work for that lifetime ineligible. The existing surface-destruction
   path cancels CU claims and release/callback/fence owners; until the
   native root is actually destroyed, the restrictive owner must also
   cancel its terminal held work through the same hierarchy owner. Do
   not rely on client response to `revoked` or leave a vetoed queue
   retained indefinitely. The resource must never be prepared or
   implicitly mapped again. No other surface changes policy.

5. **Required dependency, not an activation.** The client uses GPUI's
   existing connection/root/configure/presentation lifetimes, plus the
   typed role's distinct accepted/revoked lifetime. A pending scoped
   open must have zero reservation/keyboard and empty input before any
   content, refuse incompatible child/composition/state changes, and
   dispose of its exact prepared role/root on failure. The optional
   post-window Toolkit surface extension cannot prepare a virgin root;
   its separate trusted transport cannot replace the rendering
   connection. The native typed role adapter requires the complete
   canonical client protocol (including the existing child interfaces),
   no partial schema or generic binding. Until both the native
   supervisor/renderer route and this restrictive server owner are
   integrated, no scoped role manager is advertised and no new Shell
   startup mode is selectable.
