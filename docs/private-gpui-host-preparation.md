# Private hosted GPUI preparation

This is an **opt-in internal qualification** tool, not a public dependency
fork, production package recipe, or change to the normal locked compositor
build. Until the host extensions are available as authorized upstream
dependencies, the native host's explicit WGPU/Toolkit path sources need a
separate prepared qualification tree. Never enable a host build using a
silently modified registry or Git directory source.

The inputs are:

- Original published `gpui-fast-wgpu` 0.1.24 crate archive, SHA-256
  `7df1e27a9689cb0d26b5107473baacd1210dae6ef12913b98f5f253a683731e9`,
  also the original stock crate's Cargo.lock registry checksum. The tested
  offscreen renderer patch is in `ci/private-gpui-overlays/` and independently
  hash-pinned in the prep script. GPUI core 0.1.24 and other registry
  dependencies remain the exact registry checksums in the qualification
  lock. The external Panel and Dock's different GPUI Linux patches are **not**
  applied to this compositor-owned offscreen host.
- Exact Toolkit Git commit from the host candidate's stock lock, from an
  authenticated local Git checkout. The known overlay inputs are the original
  historical revision `6e6d8d84eb244cd2f2b67abc627f556a378a10b1`, tree
  `5832c79c7e534a72a787861ed41cee32886835b0`, and main branch lock
  `85f7dcd1fc710a57471da3f6140fc446ff237be4`, tree
  `6a1889549ae49ba350ee43c24b2823a1f18c05d2`. The main overlay's exact
  preferred-size native hitbox test passes on the locked Toolkit; this is not
  a complete compositor host qualification. Unknown revisions are rejected
  until their exact overlay is checked. The script obtains committed bytes with `git archive`,
  creates a **stock** directory source (both Toolkit and ICU package), then
  separately applies the exact preferred-size patch to the **path overlay**.
  The original Toolkit source/archive and its Git source replacement are
  never patched. This retains the verified native TextField behavior and
  its test while keeping ordinary Toolkit behavior unchanged by default.
- An exact committed compositor **host qualification** source candidate whose
  manifest and lock already contain the verified host feature/dependency
  graph. The candidate also needs the appropriate compositor-side host and
  Toolkit integration changes. The script does not inject those compositor
  changes, generate a new dependency resolution, or claim that a stock
  compositor checkout supports an offscreen host. It accepts the tested
  `gpui-cpu-proof` feature, or an explicitly prepared `gpui-native-host` feature
  once that candidate exists.

## Preparation

Use Python 3.12+, Git and the pinned Rust 1.101 toolchain in a disposable
software-renderer environment. Use a locally cached authenticated crate or
download the exact crate bytes over HTTPS; the prep script **always hashes
them before extraction**. For example, if necessary:

```sh
curl --proto '=https' --tlsv1.2 --fail --location \
  https://static.crates.io/crates/gpui-fast-wgpu/gpui-fast-wgpu-0.1.24.crate \
  -o gpui-fast-wgpu-0.1.24.crate
```

From the compositor repo containing this prep tool (all source/output paths
below are examples):

```sh
python3 ci/prepare-private-gpui.py \
  --candidate /path/to/exact-host-proof-checkout \
  --candidate-sha <full-verified-40-hex-commit> \
  --toolkit-checkout /path/to/toolkit-git-checkout \
  --wgpu-crate /path/to/gpui-fast-wgpu-0.1.24.crate \
  --feature gpui-cpu-proof \
  --output /separate/new/private-qualification-directory \
  --verify-metadata
```

The source checkouts and their Cargo.lock files are untouched. The output
contains a committed source archive and fresh `qualification/` source tree;
original Toolkit and WGPU archives; hash-verified stock Toolkit vendor and
separate path overlays; a **relative** `.cargo/config.toml`; original
`Cargo.lock.stock`; a **local qualification lock**; and provenance/file
manifests with hashes. The original GPUI source dependency graph is preserved:
only the explicit patched Toolkit and its ICU path member (and WGPU if it was
previously a stock registry identity) lose their old Git/registry source
identity in the local lock. Package names, versions, dependencies and all
unrelated checksums remain unchanged. Cargo's locked offline metadata verifies
that these three packages resolve to the prepared path overlays and that the
actual offscreen-renderer/Toolkit GPUI features are selected.

If required stock registry dependencies are not in Cargo's cache,
`--verify-metadata` fails without replacing or loosening the lock. Fetch the
locked dependencies from the prepared qualification directory with
`cargo fetch --locked` (if online fetching is authorized), then run the
verification again. Repeated preparations should use separate empty output
directories rather than overwrite previous evidence.

The complete output directory can be moved; the generated Cargo config paths
are relative to its root rather than a particular machine. Immediately
before a build, check it (and regenerate optional metadata at the new path):

```sh
python3 ci/prepare-private-gpui.py \
  --verify-prepared /path/to/private-qualification-directory \
  --candidate-sha <same-full-commit> --verify-metadata
cd /path/to/private-qualification-directory/qualification
export CARGO_TARGET_DIR=/separate/disposable-gpui-build-target
cargo test --locked --offline --features gpui-cpu-proof \
  --test gpui_cpu_widget -- --test-threads=1
```

Use the software Mesa ICD and isolated font/config/runtime inputs for the
actual host proof. Select `gpui-native-host` and its corresponding build/test
entry points only on a candidate containing that explicit feature; preparation
and metadata success are **not a production host runtime test**. Keep builds
outside `qualification/` so source drift verification remains meaningful.

The output and patches are internal until their publication is explicitly
authorized; do not upload private compositor/source archives or raw local
metadata externally. `metadata-local.json` is evidence containing machine-local
paths, not a checked-in lock. Reconstruct from the pinned original sources
and verified patch hashes for authoritative provenance; the generated manifests
also catch unintended changes before execution. Original crate/Toolkit license
and notice files are retained with their source. This procedure neither
publishes patched dependencies nor asserts a distributable release, physical
DRM/HDR/VRR qualification, or a running native desktop.

## Reproducibility check

The verified V15 proof source at `94b6972036cb69666ccd2a7633506073b094bce9`
was prepared with these exact patches. The original lock SHA-256 was
`0cb1b627cd4d7396bfdd1cc5c439f657e87698df9ad140883f0d1f56e304d78c` and the
qualification lock SHA-256
`baeee5466315ffb83710a5f87b6dea37455f45fd8e133ff46df44e58f81876bb`.
Locked offline metadata succeeded after preparation and after relocation.
Replacing the WGPU crate with a different archive or changing a prepared
Toolkit source file was rejected. These checks concern preparation and graph
identity, not a new compile/run of the widget test.
