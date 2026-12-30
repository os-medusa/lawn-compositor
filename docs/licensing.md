# License and source notices

As of 2026-12-26, the Lawn Compositor combined work is distributed under the
GNU General Public License version 3 only (SPDX: GPL-3.0-only). The full
license text is in [LICENSE](../LICENSE). This change applies to the current
Lawn distribution; it does not assert ownership of third-party copyrights,
revoke previously granted licenses, or change the licenses of independent
Lawn repositories.

The original Cutefish BSD-3-Clause text is preserved verbatim in
[LICENSE.cutefish](../LICENSE.cutefish). Historical source headers referring
to the original BSD text in `LICENSE` refer to that preserved notice.
Other original notices, including Chromium, Sommelier, MIT and Apache-2.0
notices, remain in their respective LICENSE files and source headers.
Repeated historical Reion Wong notices and standalone BSD boilerplate were
consolidated into [SOURCE-NOTICES.txt](../SOURCE-NOTICES.txt), which
preserves the exact removed text and original file/line associations. These
historical notices do not imply authorship of the Rust port or later Lawn
changes. Independent copyright notices, vendored patches and protocol
license texts remain in place. The original grants remain available under
their original terms; the inventory accompanies the corresponding source, while the staged
package retains the unchanged full license texts.

The Apple APSL-2.0 derived custom pointer acceleration implementation and its
reference fixtures have been removed from the current source. Mouse speed
and acceleration settings now select libinput's Adaptive or Flat profile;
this is intentionally not a claim of numerical equivalence to the former
curve. The historical BSD/APSL source and its original license remain in
Git history under their original terms. The historical port-status and source
inventory entries for pointer_acceleration and its oracle describe the
previous port; those entries are superseded by this migration.

Corresponding source for binaries is identified by the exact compositor
source revision in the package metadata and the companion public
[Medusium packaging repository](https://github.com/repo-medusa/medusium).
The locked build inputs, build/installation scripts, and exact component
revisions must remain available under their applicable licenses when
distributing binaries; preserve the package's source revision and notices.
