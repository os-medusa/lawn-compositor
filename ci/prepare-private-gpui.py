#!/usr/bin/env python3
"""Create a disposable, checksum-verified hosted GPUI qualification source.

No normal repository file, global Cargo configuration or registry cache is
patched. The two overlays are explicit path sources, not altered registry or
Git packages represented as stock. No dependency version is re-resolved.
"""
import argparse
import copy
from dataclasses import dataclass
import hashlib
import json
from pathlib import Path, PurePosixPath
import re
import shutil
import subprocess
import tarfile
import tomllib

ROOT = Path(__file__).resolve().parent
PATCHES = ROOT / "private-gpui-overlays"
TOOLKIT_URL = "https://github.com/os-medusa/lawn-toolkit.git"
WGPU_VERSION = "0.1.24"
WGPU_NAME = "gpui-fast-wgpu"
WGPU_SHA256 = "7df1e27a9689cb0d26b5107473baacd1210dae6ef12913b98f5f253a683731e9"
GPUI_SHA256 = "f7124dfc2d1ac20f672de5723b8bbe9d13e25e7c099854c80f9e8f9a86324c69"
REGISTRY = "registry+https://github.com/rust-lang/crates.io-index"
WGPU_PATCH = ("gpui-fast-wgpu-0.1.24-offscreen.patch",
              "ebd62ed2db61599cd765bf60fb3935af2c79c22fe3112ec2204001e455110eab")


@dataclass(frozen=True)
class ToolkitInput:
    revision: str
    tree: str
    selector: str
    value: str
    patch: tuple

    @property
    def source(self):
        return f"git+{TOOLKIT_URL}?{self.selector}={self.value}#{self.revision}"


# Preserve the verified historical proof; admit a new Toolkit tree only when
# its exact preferred-size overlay has explicitly been prepared and checked.
TOOLKIT_INPUTS = (
    ToolkitInput("6e6d8d84eb244cd2f2b67abc627f556a378a10b1",
                 "5832c79c7e534a72a787861ed41cee32886835b0", "rev",
                 "6e6d8d84eb244cd2f2b67abc627f556a378a10b1",
                 ("lawn-toolkit-6e6d8d84-preferred-size.patch",
                  "3e777a9814d42be6ea269cd9af5f1ca9da57fe124aa057da5644d156af454826")),
    ToolkitInput("85f7dcd1fc710a57471da3f6140fc446ff237be4",
                 "6a1889549ae49ba350ee43c24b2823a1f18c05d2", "branch", "main",
                 ("lawn-toolkit-85f7dcd-preferred-size.patch",
                  "8c02da01b02cbc4f244676667b57d444b5416b6d79c486dead0a4c38aad6959d")),
)


def toolkit_input(lock):
    packages = tomllib.loads(lock.read_text())["package"]
    sources = []
    for name in ("lawn-toolkit", "lawn-locale-icu"):
        matches = [p for p in packages if p["name"] == name]
        require(len(matches) == 1, f"expected one stock {name} package")
        sources.append(matches[0].get("source"))
    matches = [item for item in TOOLKIT_INPUTS if sources == [item.source] * 2]
    require(len(matches) == 1, "Toolkit lock does not select one verified overlay input")
    return matches[0]


def source_config(inputs):
    return f"""# Disposable private qualification only. Never apply to the stock Cargo.lock.
[source.toolkit]
git = "{TOOLKIT_URL}"
{inputs.selector} = "{inputs.value}"
replace-with = "toolkit-stock"

[source.toolkit-stock]
directory = "stock-toolkit"

[patch.crates-io]
gpui-fast-wgpu = {{ path = "overlays/gpui-fast-wgpu" }}

[patch."{TOOLKIT_URL}"]
lawn-toolkit = {{ path = "overlays/lawn-toolkit" }}
"""


def digest(path):
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def require(assertion, message):
    if not assertion:
        raise ValueError(message)


def git(checkout, *args):
    return subprocess.check_output(["git", "-C", str(checkout), *args], text=True).strip()


def archive(checkout, revision, target):
    # Read the exact committed tree, not untracked content or local edits.
    with target.open("xb") as output:
        subprocess.run(["git", "-C", str(checkout), "archive", revision],
                       stdout=output, check=True)


CANDIDATE_LINKS = {
    "data/shell/controlcenter/dark/network-wired-symbolic.svg":
        "../../menubar/dark/network-wired-symbolic.svg",
    "data/shell/controlcenter/light/network-wired-symbolic.svg":
        "../../menubar/light/network-wired-symbolic.svg",
}


def unpack(path, dest, prefix=None, allowed_links=None):
    dest.mkdir()
    seen = set()
    with tarfile.open(path, "r:*") as tar:
        for member in tar:
            parsed = PurePosixPath(member.name)
            require(not parsed.is_absolute() and ".." not in parsed.parts,
                    f"unsafe archive path {member.name!r}")
            approved = (allowed_links or {}).get(parsed.as_posix())
            require(member.isfile() or member.isdir()
                    or (member.issym() and approved == member.linkname),
                    f"unexpected archive member {member.name!r}")
            if prefix is not None:
                require(parsed.parts and parsed.parts[0] == prefix,
                        f"unexpected registry crate member {member.name!r}")
                if len(parsed.parts) == 1:
                    require(member.isdir(), "crate root must be a directory")
                    continue
                parsed = PurePosixPath(*parsed.parts[1:])
            require(parsed.parts and parsed not in seen,
                    f"duplicate or empty archive path {member.name!r}")
            seen.add(parsed)
            target = copy.copy(member)
            target.name = parsed.as_posix()
            tar.extract(target, dest, filter="data")


def apply(directory, patch):
    path = PATCHES / patch[0]
    require(digest(path) == patch[1], f"unexpected patch checksum {path.name}")
    # Exact context, no fuzzy application or shell interpretation.
    subprocess.run(["git", "apply", "--check", str(path)], cwd=directory, check=True)
    subprocess.run(["git", "apply", str(path)], cwd=directory, check=True)


def file_manifest(directory):
    files = {}
    for path in sorted(directory.rglob("*")):
        require(not path.is_symlink(), f"unexpected source symlink: {path}")
        if path.is_file():
            files[path.relative_to(directory).as_posix()] = digest(path)
    return files


def qualification_manifest(directory):
    files = {}
    for path in sorted(directory.rglob("*")):
        name = path.relative_to(directory).as_posix()
        if path.is_symlink():
            require(CANDIDATE_LINKS.get(name) == str(path.readlink()),
                    f"unexpected qualification link: {name}")
            files[name] = ["symlink", str(path.readlink())]
        elif path.is_file():
            files[name] = ["file", digest(path)]
    return files


def write_manifest(path, manifest):
    path.write_text(json.dumps(manifest, sort_keys=True, indent=2) + "\n")
    return digest(path)


def stock_checksums(package):
    (package / ".cargo-checksum.json").write_text(
        json.dumps({"files": file_manifest(package), "package": None}, sort_keys=True) + "\n")


def qualification_lock(lock, toolkit):
    text = lock.read_text()
    old = tomllib.loads(text)
    entries = old["package"]
    # Names are unique, so dependency references need no source qualifier
    # rewriting. If this premise changes, stop rather than change the graph.
    for name, version, source in (
            ("lawn-toolkit", "0.1.0", toolkit.source),
            ("lawn-locale-icu", "0.1.0", toolkit.source),
            (WGPU_NAME, WGPU_VERSION, REGISTRY),
            ("gpui-fast", WGPU_VERSION, REGISTRY)):
        matching = [p for p in entries if p["name"] == name]
        require(len(matching) == 1 and matching[0]["version"] == version,
                f"qualification lock must already contain exact {name} {version}")
        p = matching[0]
        if name == "gpui-fast":
            require(p.get("source") == source and p.get("checksum") == GPUI_SHA256,
                    "stock gpui-fast identity changed")
        else:
            require(p.get("source") in (source, None), f"unexpected {name} source")
            if name == WGPU_NAME and p.get("source") == REGISTRY:
                require(p.get("checksum") == WGPU_SHA256, "WGPU stock checksum changed")
            else:
                require("checksum" not in p, f"unexpected checksum for {name} path/Git identity")
    allowed = {"lawn-toolkit", "lawn-locale-icu", WGPU_NAME}
    # Precise per-package line edits. Preserve all other lines and verify
    # the entire parsed lock graph is unchanged except these source identities.
    chunks = text.split("[[package]]\n")
    for index, chunk in enumerate(chunks[1:], 1):
        name = re.match(r'name = "([^"]+)"\n', chunk)
        if name and name[1] in allowed:
            lines = chunk.splitlines(keepends=True)
            chunks[index] = "".join(line for line in lines
                                    if not line.startswith(("source = ", "checksum = ")))
    result = "[[package]]\n".join(chunks)
    expected = copy.deepcopy(old)
    for package in expected["package"]:
        if package["name"] in allowed:
            package.pop("source", None)
            package.pop("checksum", None)
    require(tomllib.loads(result) == expected,
            "qualification lock changed beyond the three explicit overlay identities")
    lock.write_text(result)


def verify_metadata(out, feature):
    source = out / "qualification"
    metadata = subprocess.check_output(
        ["cargo", "metadata", "--locked", "--offline", "--format-version", "1",
         "--features", feature], cwd=source)
    data = json.loads(metadata)
    wanted = {"gpui-fast-wgpu": (out / "overlays/gpui-fast-wgpu/Cargo.toml", "offscreen-renderer"),
              "lawn-toolkit": (out / "overlays/lawn-toolkit/Cargo.toml", "gpui-fast"),
              "lawn-locale-icu": (out / "overlays/lawn-toolkit/native/lawn-locale-icu/Cargo.toml", None)}
    nodes = {p["id"]: p for p in data["resolve"]["nodes"]}
    for name, (manifest, active) in wanted.items():
        packages = [p for p in data["packages"] if p["name"] == name]
        require(len(packages) == 1 and packages[0]["source"] is None
                and Path(packages[0]["manifest_path"]).resolve() == manifest.resolve(),
                f"metadata selected wrong source for {name}")
        if active:
            require(active in nodes[packages[0]["id"]]["features"], f"missing actual {active}")
    (out / "metadata-local.json").write_bytes(metadata)


def verify_prepared(out, expected_sha, metadata):
    recorded = json.loads((out / "inputs.json").read_text())
    require(recorded["candidate"] == expected_sha, "prepared candidate SHA mismatch")
    toolkit = toolkit_input(out / "inputs/Cargo.lock.stock")
    require(recorded["toolkit"] == toolkit.revision and recorded["toolkit_tree"] == toolkit.tree,
            "prepared Toolkit provenance mismatch")
    require(recorded["patches"] == dict((WGPU_PATCH, toolkit.patch)), "prepared patch mismatch")
    require(all(digest(PATCHES / name) == checksum for name, checksum in recorded["patches"].items()),
            "prep source patch changed")
    source = out / "qualification"
    inputs = out / "inputs"
    for path, key in (
            (inputs / f"lawn-toolkit-{toolkit.revision}.tar", "toolkit_archive_sha256"),
            (inputs / f"compositor-{expected_sha}.tar", "candidate_archive_sha256"),
            (inputs / "Cargo.lock.stock", "stock_lock_sha256"),
            (source / "Cargo.lock", "qualification_lock_sha256")):
        require(digest(path) == recorded[key], f"changed prepared input: {path.name}")
    require(digest(inputs / f"{WGPU_NAME}-{WGPU_VERSION}.crate") == WGPU_SHA256
            and recorded["registry_crate_sha256"] == WGPU_SHA256,
            "changed registry archive")
    for name, actual in (
            ("overlay", file_manifest(out / "overlays")),
            ("stock", file_manifest(out / "stock-toolkit")),
            ("qualification", qualification_manifest(source))):
        manifest = out / f"{name}-files.json"
        require(digest(manifest) == recorded[f"{name}_manifest_sha256"]
                and json.loads(manifest.read_text()) == actual,
                f"changed prepared {name} tree")
    require((out / ".cargo/config.toml").read_text() == source_config(toolkit),
            "prepared source configuration changed")
    if metadata:
        verify_metadata(out, recorded["feature"])
    print("PASS: exact prepared qualification input trees, lock and config unchanged")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate", type=Path)
    parser.add_argument("--candidate-sha", required=True)
    parser.add_argument("--toolkit-checkout", type=Path)
    parser.add_argument("--wgpu-crate", type=Path)
    parser.add_argument("--feature", choices=("gpui-cpu-proof", "gpui-native-host"))
    parser.add_argument("--output", type=Path)
    parser.add_argument("--verify-prepared", type=Path,
                        help="validate an already prepared directory before a build")
    parser.add_argument("--verify-metadata", action="store_true",
                        help="also check the exact local lock/overlay graph offline; no build")
    args = parser.parse_args()
    require(re.fullmatch(r"[0-9a-f]{40}", args.candidate_sha), "full source SHA required")
    if args.verify_prepared:
        require(not any((args.candidate, args.toolkit_checkout, args.wgpu_crate,
                         args.feature, args.output)), "use verification arguments only")
        verify_prepared(args.verify_prepared.resolve(strict=True), args.candidate_sha, args.verify_metadata)
        return
    require(all((args.candidate, args.toolkit_checkout, args.wgpu_crate,
                 args.feature, args.output)), "all preparation arguments required")
    candidate = args.candidate.resolve(strict=True)
    checkout = args.toolkit_checkout.resolve(strict=True)
    require(git(candidate, "rev-parse", "--show-toplevel") == str(candidate),
            "candidate must be the Git checkout root")
    require(git(candidate, "rev-parse", "HEAD") == args.candidate_sha,
            "candidate SHA mismatch")
    require(not git(candidate, "status", "--porcelain"), "candidate checkout is modified")
    toolkit = toolkit_input(candidate / "Cargo.lock")
    require(git(checkout, "rev-parse", f"{toolkit.revision}^{{commit}}") == toolkit.revision
            and git(checkout, "rev-parse", f"{toolkit.revision}^{{tree}}") == toolkit.tree,
            "Toolkit exact committed revision/tree mismatch")
    require(digest(args.wgpu_crate) == WGPU_SHA256, "registry archive checksum mismatch")
    out = args.output.resolve()
    require(out != candidate and candidate not in out.parents
            and out != checkout and checkout not in out.parents
            and ROOT.parent not in out.parents,
            "output must be separate from both source checkouts and the prep repository")
    out.mkdir(mode=0o700)
    for name in ("inputs", "overlays", "stock-toolkit", ".cargo"):
        (out / name).mkdir()
    tk_archive = out / "inputs" / f"lawn-toolkit-{toolkit.revision}.tar"
    source_archive = out / "inputs" / f"compositor-{args.candidate_sha}.tar"
    crate = out / "inputs" / f"{WGPU_NAME}-{WGPU_VERSION}.crate"
    shutil.copyfile(args.wgpu_crate, crate)
    require(digest(crate) == WGPU_SHA256, "copied registry archive mismatch")
    archive(checkout, toolkit.revision, tk_archive)
    archive(candidate, args.candidate_sha, source_archive)
    unpack(tk_archive, out / "stock-toolkit/lawn-toolkit")
    shutil.copytree(out / "stock-toolkit/lawn-toolkit/native/lawn-locale-icu",
                    out / "stock-toolkit/lawn-locale-icu")
    for package in (out / "stock-toolkit").iterdir():
        stock_checksums(package)
    unpack(tk_archive, out / "overlays/lawn-toolkit")
    unpack(crate, out / "overlays/gpui-fast-wgpu", f"{WGPU_NAME}-{WGPU_VERSION}")
    apply(out / "overlays/lawn-toolkit", toolkit.patch)
    apply(out / "overlays/gpui-fast-wgpu", WGPU_PATCH)
    unpack(source_archive, out / "qualification", allowed_links=CANDIDATE_LINKS)
    source = out / "qualification"
    manifest = tomllib.loads((source / "Cargo.toml").read_text())
    deps = manifest["dependencies"]
    require(args.feature in manifest["features"], "candidate lacks requested private host feature")
    dependency = deps["lawn-toolkit"]
    require(dependency["git"] == TOOLKIT_URL
            and dependency.get(toolkit.selector) == toolkit.value
            and not (set(dependency) & ({"rev", "branch", "tag"} - {toolkit.selector})),
            "candidate's stock Toolkit selector changed")
    wgpu = deps["gpui-wgpu"]
    require(wgpu["package"] == WGPU_NAME and wgpu["version"] == "=" + WGPU_VERSION
            and "offscreen-renderer" in wgpu["features"], "candidate's host WGPU contract changed")
    lock = source / "Cargo.lock"
    original_lock = out / "inputs" / "Cargo.lock.stock"
    shutil.copyfile(lock, original_lock)
    qualification_lock(lock, toolkit)
    (out / ".cargo/config.toml").write_text(source_config(toolkit))
    # These manifests attest the actual reconstructed source, in addition to
    # the original source/archive and patch identities. Relative path keys.
    overlay_hash = write_manifest(out / "overlay-files.json", file_manifest(out / "overlays"))
    stock_hash = write_manifest(out / "stock-files.json", file_manifest(out / "stock-toolkit"))
    qualification_hash = write_manifest(out / "qualification-files.json", qualification_manifest(source))
    evidence = dict(candidate=args.candidate_sha,
                    candidate_tree=git(candidate, "rev-parse", "HEAD^{tree}"),
                    toolkit=toolkit.revision, toolkit_tree=toolkit.tree,
                    toolkit_archive_sha256=digest(tk_archive),
                    candidate_archive_sha256=digest(source_archive),
                    registry_crate_sha256=digest(crate),
                    patches=dict((WGPU_PATCH, toolkit.patch)),
                    stock_lock_sha256=digest(original_lock),
                    qualification_lock_sha256=digest(lock),
                    overlay_manifest_sha256=overlay_hash,
                    stock_manifest_sha256=stock_hash,
                    qualification_manifest_sha256=qualification_hash,
                    feature=args.feature)
    (out / "inputs.json").write_text(json.dumps(evidence, sort_keys=True, indent=2) + "\n")
    verify_prepared(out, args.candidate_sha, args.verify_metadata)
    require(digest(candidate / "Cargo.lock") == digest(original_lock),
            "original candidate lock was not preserved")
    print("PASS: exact private GPUI overlays prepared; no default source or lock edits")
    print("Qualification directory:", source)
    print("Offline metadata verified:", args.verify_metadata)


if __name__ == "__main__":
    main()
