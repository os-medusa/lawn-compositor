# Native Lawn session and package staging

The package has its own display-manager entry "Lawn (Wayland)". It does not
replace the original Cutefish compositor, its display manager, or files under
its packaging namespace. Source integration is separate from qualification on a
virtual or physical display.

## Project and package migration

The canonical Cargo package, Arch package and executable are now
`compositor`. The declarative Medusa OS system ID is
`ru.medusium.compositor`; it is not a new bus owner, desktop session ID or
authorization policy. The Arch recipe provides, replaces and conflicts
with the former `lawn-compositor` package; both cannot own the same staged
paths simultaneously. The installed `/usr/bin/lawn-compositor` command
remains an exact relative link to the canonical ELF. Developers must use
`cargo build --bin compositor` for new builds; no duplicate Rust binary
target is produced. Native startup and replacement are still supervised
by `lawn-session`.

The launcher executable now belongs to its independent `lawn-session` Cargo
workspace package; `compositor` remains the default executable of the root
package. The workspace release build produces the same five executables,
and the system package still owns the exact same installed paths.

The Rust library target `lawn_compositor`, Wayland globals and protocol
names, D-Bus service/interface/object identities, stored preferences,
Lawn session desktop ID, runtime socket names, private resource prefixes,
gettext domain and authentication helper/PAM contract are intentionally
retained. They are integration contracts, not product branding. The
repository URL and external component repositories are unchanged. The
Arch recipe is not a claim of a tested live package-manager upgrade.

## Build and stage

Build a pinned checkout using the locked Cargo graph (Rust 1.101.0 used in CI).
The package must be built with its resource, localization and authentication
paths set at compile time, including the Toolkit's (already existing)
`LAWN_LOCALE_DIR` support:
A configured native package also opens the required original dock/OSD icons
from its actual compile-time resource directory after obtaining the native
backend and before session readiness. Missing, empty or non-file resources
fail startup. Unconfigured developer and headless protocol-test paths do not
pretend to require a system-wide installation. The package verifier continues
to check the actual fixed binary paths and all staged asset hashes.


```sh
source packaging/build-env.sh
cargo build --locked --workspace --release --bins
# DESTDIR must be an empty, disposable directory; this does NOT install /usr.
bash packaging/stage-package.sh "$PWD/pkg-stage" target/release arch
bash packaging/verify-stage.sh "$PWD/pkg-stage"
```

Choose `arch` or `fedora` for the source system-auth PAM stack, or `debian` for
common-auth/common-account. The build recipe `packaging/arch/PKGBUILD` uses an
explicit 40-hex `LAWN_SOURCE_COMMIT`; the recipe's package() stages and verifies
the same files. It is a package recipe, not a published distribution repository.
Native dependency names are maintained there. On Arch, use an ordinary clean
makepkg/chroot build as the package builder, never compile as root on the
running desktop. The CPU target is x86_64; no aarch64 package is claimed.

The stages contain all nine exact original base notices (including the GPUI Fast Linux source notice) and exact protocol license texts, all 186
shell artwork paths including their two original relative symlinks, and all 23
compiled source translation catalogues. The original template and all source
catalogue/artwork/PAM blobs (216) are preserved, with original Git mode/hash
ledger in `packaging/reference-assets.tsv`. The shell assets are staged
non-executable. Every vendored protocol XML (including wlr-layer-shell and
wlr-data-control) is installed byte-for-byte with its source notice. The Xwayland-shell XML is copied from locked
wayland-protocols 0.32.8, the actual Rust protocol source. Staged regular files
are exhaustively covered by package-files.sha256; the package and default
GLES VM archive verifiers require all five regular x86_64 ELF executables at
their exact paths and the exact original notice inventory/bytes. The archive
verifier checks the complete regular-file checksum ledger before guest
extraction. The package verifier also checks the relative links and absence
of known C++ package path collisions. Original
DisplayConfig source XML was not present in the pinned compositor source;
the live Rust D-Bus API is introspectable, not replaced by a guessed XML.
Lawn now publishes its native display service as `ru.medusium.lawn.DisplayConfig`,
interface `ru.medusium.lawn.DisplayConfig1`, object `/ru/medusium/lawn/DisplayConfig`.
The additive read-only [usable output geometry observation](usable-output-geometry.md)
uses the same service, independently of the applied configuration.
Confirmed display settings live only in
`${XDG_CONFIG_HOME:-$HOME/.config}/medusium/ru.medusium.lawn.DisplayConfig.json`;
Lawn does not load, migrate, or update the Cutefish display settings file.

Separate namespaces avoid file conflicts:

- /usr/bin/lawn-session and the canonical /usr/bin/compositor executable;
  /usr/bin/lawn-compositor is a relative compatibility link to compositor.
- /usr/lib/lawn-compositor/bin contains the compatible screenshot and display
  commands, with public **lawn-screenshot** / **lawn-displayctl** aliases.
- /usr/share/lawn-compositor contains shell data, private XDG application
  desktop IDs, gettext catalogue prefix and package manifests.
- /usr/libexec/lawn-compositor/cutefish-auth-helper and /etc/pam.d/lawn-auth
  are the fixed packaged authentication contract. No setuid/setgid bit,
  arbitrary username/service selection, or shell password argument is allowed.
  The ordinary PAM stack owns its password and account policy, including
  distro-owned unix_chkpwd if needed. Fingerprint remains unsupported: do not
  install a service the helper cannot authenticate.
- /usr/share/wayland-sessions/lawn.desktop is a separate display-manager entry.

The launcher uses a private, user-owned runtime directory, a fixed lawn-0
Wayland socket, explicit native-only startup and a ready-fd handshake. It
does not delete a pre-existing display or launch a replacement headless
session. It makes Lawn's compatible desktop entries and executables visible
only inside the session; existing Cutefish paths are untouched. Both desktop
IDs remain compatible with existing Cutefish Wayland/portal desktop selection.
The launcher exports the activation environment only after confirmed readiness,
and forwards/handles session termination while reaping its exact child.
Avoid two simultaneous graphical sessions of this desktop family under one
Unix account, since compatible D-Bus service names are intentionally retained.

This launcher supervises the **compositor session**, not a new replacement
for all of Cutefish Core. The original Core owns AppRuntime, appearance,
polkit, external desktop file manager, recorder and portal services. The
original cutefish-session hardcodes the C++ compositor executable; we do not
replace that external binary or launch it as a substitute Lawn compositor.
The external service/portal/icon-theme/wallpaper compatibility requirements
are explicitly in install-manifest.tsv and the optional package dependencies.
The standalone compositor must remain honest about which external
integrations are unavailable.

## CI artifact and virtual startup

The validation workflow runs the complete software-Mesa and native protocol
suite with real fonts and two fixture threads; CJK/colour-emoji coverage is
required, not a skipped text test. A locked release build separately uses the
package paths, stages the real binaries and assets, checks fixed security
identities and translations, then exercises the staged launcher as an
unprivileged synthetic UID against deliberately invalid seat startup. The
normal named-socket and live XWayland tests remain required afterwards.

The internal artifact `lawn-session-stage-<source SHA>` contains
`lawn-stage.tar.gz`, `source.json` and `SHA256SUMS`. The deterministic tar
header uses the source commit time and root numeric owner. In a fresh artifact
directory the validation runner records the exact clean committed source SHA,
Git tree, Cargo.lock SHA256, archive SHA256 and SHA256 of all five actual release
executables after checking that their staged copies match the build outputs.
The checksum manifest covers both the archive and source record. The virtual
session checks this record against the exact checked-out source before any
guest extraction. Retain the build evidence and use only a successful exact
validation run; this trusted-runner record is not a signature or an attestation
of arbitrary package binaries, nor does it assert bit-for-bit reproducibility
across toolchains/distributions.

For an equivalent local default GLES release stage, from its clean exact
checkout after locked release build and stage verification, create the archive
in a fresh directory and run:

```sh
python3 ci/verify-vm-archive.py --write-provenance "$artifact_dir" "$source_sha" "$release_bins"
python3 ci/verify-vm-archive.py --verify-provenance "$artifact_dir" "$source_sha"
```

Do not re-label an existing archive as a new build or substitute a diagnostic
revision. Local guest media must carry `source.json` along with the archive
and its checksum manifest. The artifact is an input to further testing, not a
publicly distributed package or stable release.

The **Lawn virtual DRM session qualification** workflow runs automatically after
a successful validation of current main. It can also be run manually with
a successful main validation workflow's run ID. It verifies the source
commit and archive contents and boots a fresh disposable Debian generic
guest under QEMU TCG. The official image SHA512 and package SHA256 are
recorded. The probe retains bounded launcher/client diagnostics with phase markers
and checks ordered frame request/callback evidence in both legacy and modern
libwayland trace syntax. The reader follows the client trace once with a monotonic
deadline; bounded failure evidence survives a timed-out service in the guest.
No host GPU, KVM, disk passthrough, real login credentials or
system package installation on the user's computer are needed. The VM uses
a virtual virtio GPU and actual guest libseat/GBM/DRM with an ordinary
synthetic user, not the headless backend or a mocked KMS device.

This compositor VM intentionally contains no external Panel/Dock packages
or pinned application builds. The independent assembled desktop RC acceptance
uses the actual selected component versions outside this CI; see
[native-shell-qualification.md](native-shell-qualification.md).

The VM checks installed file modes/licenses, real native launcher startup,
Wayland registry/output/seat, an actual Weston SHM client's xdg configure
and attached buffer plus a callback specifically requested by wl_surface.frame,
and advancing frame-submission KMS commits and unique presentation completions
on the same guest output between the pre-client baseline and post-callback
sample. The two samples corroborate virtual display progress in the client
interval, not the identity or pixel contents of an individual frame. The probe
also requires normal session termination/socket cleanup. It records serial logs and
only succeeds on the explicit guest PASS marker. A virtual KMS success is
not physical GPU/display qualification or a login-manager interaction test;
continue the physical eDP/HDMI, suspend, HDR, input, lock and multi-output
acceptance separately. No VM boot has been claimed by the source/staging
checks alone. No live PAM authentication of any real account is performed by
these CI gates.
