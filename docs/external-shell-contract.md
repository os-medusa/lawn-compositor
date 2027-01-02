# Native Lawn shell consumer contract

The compositor owns window identity, applied geometry, focus, work areas,
status-item surfaces, session security and rendering. The normal desktop
starts one supervised Lawn Shell process, with currently passive Dock and Panel
roles. Existing Cutefish application-facing
protocol names are unchanged; ordinary clients can use layer-shell v1, but do
not gain consumer privileges from a namespace, app ID, UID, or process name.

## Supervised connections

The native session supervisor accepts the verified installed, root-controlled
lawn-shell at its fixed path. It receives one inherited WAYLAND_SOCKET.
The currently admitted scopes are passive on that exact server-owned connection;
there is no standalone or ordinary-client fallback. The rest of this document
describes existing protocol contracts, not interactive parity of the unified Shell.
Its direct process lifetime is monitored via pidfd. No general shell,
clipboard, screen-capture, input-injection, or desktop-placement authority is
granted. Restart or shutdown retires the old connection and its capabilities.
Revoking the exact supervised lease also closes an idle peer transport; native
backend cleanup runs through the ordinary dispatch path or terminal shutdown.
This is an in-session boundary, not protection against a compromised trusted
shell process intentionally delegating its own live descriptor or same-UID
debugging permitted by the host.

Admission is closed on lock/login/unlock transitions, sleep and inactive
native seat. Session/seat/sleep changes invalidate action generations and
dispose of retired handles or host associations; fresh state must be obtained
after the seat and session are active.

## Dock

- `ext_foreign_toplevel_list_v1` gives the supervised Dock its existing
  eligible normal toplevel identities. Protected windows/transient families
  are not actionable, and the Dock has no capture source grant.
- `lawn_toplevel_task_manager_v1` is an optional companion:
  [lawn-toplevel-task-v1.xml](../protocols/lawn-toplevel-task-v1.xml).
  Bind when present; create a task from an existing same-connection handle,
  track state/done and result/closed. Do not infer identity from the app ID.
  The existing v1/v2 messages remain compatible; the protocol names do not
  change when negotiating a newer supported interface version.
- Optional interface version 3 adds `snapshot_roster`: a one-shot read of an
  existing active foreign inventory and its exact current task extensions.
  A `complete` response has begin, all rows and done for the request cookie;
  an empty complete list is valid. `incomplete` or `retired` returns only
  done with revision zero, never a partial complete roster. Use existing
  list/handle/task notifications to invalidate and refresh the observation.
  There is no roster stream, new identity or action authority; see the exact
  [protocol XML](../protocols/lawn-toplevel-task-v1.xml).
- Activate, minimize, restore and close use a recent one-use actual input
  serial delivered to the Dock's own mapped layer surface. WM focus,
  modality and workspace rules remain authoritative. Close requests graceful
  application closure, not a process kill.
- When availability goes to zero, discard the old task/list handles; create a
  new list and tasks after availability returns. No client-side polling is
  necessary.

## Advisory usable geometry

The existing DisplayConfig1 service also exposes the additive read-only
[usable output geometry observation](usable-output-geometry.md): settled
ordinary resting work areas, output incarnations and independent
invalidation. It does not change the existing applied configuration, grant
visibility or input, or prove presentation. Follow the documented same-session
Wayland roundtrip/refetch and complete-output mapping procedure; an unknown
observation is not an empty available output set. Current Shell consumer
integration of this geometry (#15) and the optional Dock v3 roster (#22)
remains to be qualified against the actual selected component versions.

## Panel global menu

[cutefish-global-menu-v1.xml](../protocols/cutefish-global-menu-v1.xml)
is a consumer of the existing focused ApplicationMenu/MenuModel, with atomic
begin/item/done revisions and semantic open/close/activate requests.
Native Cutefish, GTK and D-Bus application menu producers retain ownership;
no arbitrary D-Bus endpoints or synthesized keystrokes are exported.
Hidden, disabled, stale, unfocused and unreachable actions are rejected.
Leaf activation requires a fresh one-use actual press serial delivered to the
Panel's own layer or same-connection popup ancestry after the current
snapshot. Submenu preparation can still follow hover; it cannot invoke a
leaf. Keyboard activation is not advertised in this initial consumer.
A bounded or absent menu is explicit, not invented. On focus, lock or seat
loss the old selection is cleared and open menus are balanced.

## Status items

[lawn-status-host-v1.xml](../protocols/lawn-status-host-v1.xml) binds a
single host to its own currently mapped top-layer resource. Before allocating a
slot, the host configures producers using the mapped layer extent and receives
revisioned metadata with their committed widths and empty placement rectangles.
No producer is placed, highlighted or allowed to adopt a popup in that phase.
The Panel then commits a bounded layer-local slot area; items are packed in
producer order and the compositor emits full snapshots of opaque IDs, widths,
placed geometry and highlight. No foreign surface or image is transferred to the
Panel. Compositor-owned placement applies without requiring the external
bar to issue a dummy wl_surface.commit. Existing status-item producers
retain their configure, ack, appearance, input and separate popup lifecycle.
Retirement withdraws anchored popups and grabs immediately.

V1 intentionally accepts single leaf status-item roots only. Arbitrary child
subtrees and backdrop/glass effects in a status root are rejected rather than
allowing pixels or input to escape its negotiated area. A separate valid
popup is supported. One external host is available per compositor session.

## Panel appearance and keyboard

[cutefish-panel-appearance-v1.xml](../protocols/cutefish-panel-appearance-v1.xml)
is a complete revisioned per-output snapshot for the supervised Panel. It
reports straight ARGB fill/gradient, foreground polarity, maximized/fullscreen,
blur permission and actual wallpaper-judgement availability. The gradient
fades from its top color to transparent at the bottom. Existing shared
MenuBar settings are read via the legacy shell.conf; shared source look
calculation is owned by the compositor for the external presentation path.

Maximized is output-local: the policy is fully opaque #000000, light contents,
no gradient or blur. Fullscreen is separately flagged. A solid wallpaper is
known for all its outputs; the source image judgement currently samples the
primary output only. Unavailable secondary image judgement is explicit and
uses the theme fallback. The external Panel must implement the transparent
client presentation and honor the snapshot; this protocol does not export
wallpaper pixels, pretend an opaque client has changed appearance, or bypass
normal surface effects.

Use the existing keyboard settings service layout/layouts properties and
layoutChanged/layoutsChanged signals with setLayout, not a duplicate layout
manager. The Panel's own Framework clients continue to own system-service,
clock and ordinary tray presentation.

## Native screenshots

The native session owns the existing CaptureRuntime and the source screenshot
settings. Shift+Print or the source Command+Shift+3 action takes a full-screen
PNG; Control+Command+Shift+3 uses the ordinary clipboard selection owner. An
unmodified physical Print key temporarily takes the full-screen image because
the interactive toolbar is not yet installed. Region/window selection, the
interactive toolbar and recording are still explicitly unavailable. The
configured destination is honored, with the source Pictures/Screenshots default;
files are staged privately and never overwrite an existing pathname.

Only the exact physical source gesture, not a public accelerator invocation,
virtual key injection, an arbitrarily rebound application shortcut or mere
same-user bus ownership, admits a native screenshot. The existing
`org.cutefish.Screenshot` service denies ordinary external capture calls until
a real visible one-shot consent presenter exists; the separate explicitly
authorized Wayland capture policy is unchanged. Lock, sleep, inactive seat,
output/route generation changes and shutdown retire old pending captures and
withdraw permission to publish old clipboard/file data even when output names
and geometry happen to match. Screenshot Notifications carry generic text,
not private image pixels, file locators or launch actions.

## Retired embedded presentation

Only the external clients are started by the native shell supervisor. The
unused in-process Panel and Dock presentation adapters have been removed;
there is no second panel or dock automatically drawn inside the compositor.
The compositor still owns all protocol, status-surface placement, work-area,
menu, input and session-security behavior in this document. Preserve the
compatibility services and Launcher model dependencies until the corresponding
independent integration is proven. The external-layer placement and shared
wallpaper appearance tests remain mandatory.

## Independent acceptance

These XMLs and compositor owners are the compositor-side interface. Separate
Lawn Panel and Dock clients have their existing consumer integrations and
isolated native subprocess qualification, including real inherited Wayland
layer roles, pointer actions and supervised retirement. The Panel fixture
also verifies metadata-only status negotiation before slot placement and
normal child exit on idle lease EOF. Socketpair, controlled WM and
software-Mesa tests cover the owners and protocol behavior. The planned
unified external Lawn Shell and the newer #15/#22 consumer flows are not
established by those older tests.

The private D-Bus AppMenu registrar continuity test (#24) passed 1/1 in the
[hosted validation job](https://github.com/os-medusa/lawn-compositor/actions/runs/53089589998/job/164397789432):
an ordinary fixture Panel consumer disconnect/rebind leaves the registrar
alive, an app update needs no re-registration, and app-owner departure is
observed.
This is an isolated registrar test, not acceptance of the actual Lawn Shell
or StatusNotifier (SNI) integration. Follow the separate
[assembled desktop acceptance](native-shell-qualification.md) for those.
Physical DRM/VRR/HDR, PAM/greetd, and live hardware presentation remain
release qualification, not assertions based on fixtures. No broad trusted
shell control socket or default capture grant was added.

Native desk switching now uses the existing tree-aware compositor snapshot
owner only for complete, lit, configured output routes with current seat
and privacy epoch. It does not submit a separate KMS commit or fabricate
presentation feedback. Missing/unsafe sources use the existing synchronous
workspace transition. Retained desk and slide animation images are excluded
from external capture; live allowed content is used instead. Native seat
loss invalidates pending/in-flight capture work, without adding any new
capture permission. Window capture uses actual decoration shadow bounds only
when requested.

A successful same-repository main validation makes its exact staged-package
SHA available for an explicitly dispatched virtual DRM qualification. No VM
starts from validation alone. A prior successful main run can also be selected.
The VM workflow has read-only
contents/actions permissions and does not run a guest for fork/PR artifacts.

### Edge layers in Overview

The optional `lawn-layer-overview-v1` manager declares the behavior of a
client's own existing layer-shell role. The default is `keep_visible`;
Lawn Panel requests `hide`, while Lawn Dock defaults to `keep_visible`
(configurable through its own settings). Clients must not change their
exclusive zone just to enter Overview.

The compositor animates eligible non-exclusive-keyboard edge layers using
the shared Overview progress, independently of ordinary dock autohide.
The normal work area remains unchanged. The Overview layout omits hidden
reservations, retaining the envelope of any visible inner layer. Presentation
during the transition is clipped to the layer's assigned output and does
not accept input while hiding. Invalid or withdrawn declarations fall back
to ordinary presentation; unsupported compositors retain normal layer-shell.
