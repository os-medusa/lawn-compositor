# Supervised compositor generations

The display manager starts `lawn-session`. A user can request a new
compositor generation with:

```sh
compositor --replace
```

This is a request to the running session's supervisor, not a second
compositor acquiring DRM, not an arbitrary PID kill, and not a Wayland
protocol proxy. It works only for sessions started by the new launcher.
Success acknowledges the request; it does not certify the replacement
has acquired the seat or presented a frame. A busy, missing or foreign
session is an error. All renderer/device/VRR choices remain with
`lawn-session`. A restart uses the compositor executable at the original
installation path, so a newly installed executable may be picked up.

## Lifetime boundaries

- `lawn-session` owns `lawn-0`, its Wayland lock file, the private
  `lawn-0.replace` endpoint and the display-manager session lifetime.
  The endpoint accepts only the session user's peer credentials in the
  private runtime directory. A connection carries no command payload.
- A compositor worker gets a fresh ready pipe and a duplicate of the
  listening descriptor. The parser sets close-on-exec before constructing
  the runtime; the worker validates socket type, listening state and exact
  pathname. The normal native layout/publication gate still precedes
  adoption in the existing Wayland server. Direct/headless startup retains
  the existing self-bound socket path unless explicitly given an inherited
  descriptor.
- Replacement is ordered: stop and reap the old worker before spawning the
  new one. A nonzero exit after initial startup is a crash; a normal exit
  without a replacement request is logout. Signals to the supervisor mean
  logout and override replacement, including during startup or backoff.
  Three crash retries within a rolling minute are allowed, with a short
  bounded delay. Initial startup failures return to the display manager.
- The parent holds the same open listener across generations. Destroying
  a worker closes its own FD and client connections, not the public name
  or parent lock. Terminal logout withdraws the public pathname and control
  endpoint, then releases the listener and lock once the worker is reaped.
- The D-Bus activation environment is republished only after successful
  worker readiness. Old Xwayland readiness metadata is removed after
  reaping. Xwayland is worker-owned in this increment, including a
  parent-death signal for its spawned server; it is not a persistent X11
  proxy, and its previous clients are not promised recovery.

## Security and client recovery

Every replacement generation begins **Locked**, even a planned replacement
of an unlocked desktop. It requires the native trusted authentication
owner and working input; it does not inherit proof from the old worker,
trust a logind hint, or use the greeter as a lock-screen substitute.
The same existing secure presentation and authentication gates apply.
A missing lock helper or input backend fails startup rather than starting
an unlocked desktop. Existing privileges for internal shell clients
cannot transfer to a fresh Wayland connection.

The session's ordinary Qt applications receive
`QT_WAYLAND_RECONNECT=1`, including through D-Bus activation.
This enables reconnect-capable Qt versions to create new Wayland objects
against the same public socket. The supervisor does **not** preserve
Wayland resource IDs, compositor-owned window state, clipboard selections,
or the X server. Clients without reconnect support may exit. Restoring
toplevel state using a negotiated session-management protocol is a
separate layer; neither protocol support nor unsaved application data
can be fabricated by the compositor. Native dock/panel crash cleanup
also requires qualification with the actual installed shell clients.

## Workspace ownership

The independent Cargo package `lawn-session` owns the launcher executable
and shared library contracts: the launcher/worker lifecycle endpoint,
canonical startup arguments, exact persistent VRR key validation, the
readiness pipe and the existing activation environment/endpoint reader.
The compositor depends on this package, not the reverse. The package uses
the existing pinned Rustix, libc, Wayland socket transport and Toolkit JSON
parser (no optional Toolkit UI or bus features); it does not resolve physical
displays, own compositor objects, render, authenticate or acquire a seat.
Existing compositor library module paths remain compatible. Installation
still stages the same `/usr/bin/lawn-session` in the same OS package,
with unchanged session identity, native worker, private paths and authority.

## Test gates

Run the ordinary locked source build/check and the focused unit tests:

```sh
cargo check --locked --workspace --bins --tests
cargo test --locked -p lawn-session --lib
cargo test --locked -p lawn-session --bin lawn-session
cargo test --locked -p compositor --test session_launcher_contract
cargo test --locked --lib recovered_lock_creates_fresh_auth_cycle_without_visible_proof
cargo test --locked --test wayland_server supervised_listener_survives_worker_shutdown_and_accepts_next_generation -- --ignored
cargo build --locked -p lawn-session --bin lawn-session
LAWN_TEST_SESSION_BIN="$(realpath target/debug/lawn-session)" \
  cargo test --locked -p compositor --test session_restart -- \
  --ignored --exact real_launcher_replace_crash_and_logout_keep_one_session_owner
```

The ignored listener and launcher lifecycle tests need an ordinary-user
Linux test environment with filesystem UNIX sockets and D-Bus. The launcher
integration test uses an isolated runtime directory, a private D-Bus session,
the explicitly supplied built launcher and `--replace` entry point, and a
worker fixture that validates FD/readiness ownership. Linux package CI runs
this exact ignored test with the staged launcher as an ordinary user; it is
not a native DRM or Qt qualification. Native acceptance must additionally exercise a real reconnect-capable Qt application with
unsaved data, worker crash while locked/unlocking, VT/suspend, first secure
KMS presentation, external shell component lifetimes and actual Xwayland
client behavior. Do not claim the native session is qualified until those
tests run.
