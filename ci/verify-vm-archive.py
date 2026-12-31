#!/usr/bin/env python3
"""Verify the internal **default GLES** stage before disposable guest extraction."""
import hashlib
import io
import json
from pathlib import Path, PurePosixPath
import posixpath
import re
import subprocess
import struct
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "packaging"))
from package_metadata import (BASE_NOTICES, COMMAND_LINKS, EXECUTABLES, LEDGER, LICENSE_DIR,
                              ROOT, base_notice_hashes, parse_ledger, require,
                              valid_native_elf)

required = EXECUTABLES | {
    "etc/pam.d/lawn-auth",
    "usr/share/wayland-sessions/lawn.desktop",
    "usr/share/lawn-compositor/reference-assets.tsv",
    "usr/share/lawn-compositor/install-manifest.tsv",
    LEDGER,
    f"{LICENSE_DIR}/wlr-layer-shell-unstable-v1.xml",
    f"{LICENSE_DIR}/wlr-data-control-unstable-v1.xml",
    f"{LICENSE_DIR}/xwayland-shell-v1.xml",
} | {f"{LICENSE_DIR}/{name}" for name in BASE_NOTICES}
allowed_links = {
    **COMMAND_LINKS,
    "usr/share/lawn-compositor/shell/controlcenter/dark/network-wired-symbolic.svg":
        "../../menubar/dark/network-wired-symbolic.svg",
    "usr/share/lawn-compositor/shell/controlcenter/light/network-wired-symbolic.svg":
        "../../menubar/light/network-wired-symbolic.svg",
}


def verify_archive(path):
    notice_hashes = base_notice_hashes()
    names = set()
    regular = {}
    indexed = None
    with tarfile.open(path, mode="r:gz") as archive:
        for member in archive:
            name = member.name
            path = PurePosixPath(name)
            require(not path.is_absolute() and ".." not in path.parts and path.parts
                    and path.as_posix() == name and path.parts[0] in ("usr", "etc")
                    and name not in names
                    and not any(str(parent) in allowed_links for parent in path.parents),
                    f"Unexpected archive path: {name}")
            names.add(name)
            require(member.uid == 0 and member.gid == 0 and not member.mode & 0o6000,
                    f"Unexpected package owner or elevated mode: {name}")
            require(name not in required or member.isfile(),
                    f"Required archive file isn't regular: {name}")
            if member.issym() or name in allowed_links:
                require(member.issym() and allowed_links.get(name) == member.linkname,
                        f"Unexpected symbolic link: {name}")
                target = posixpath.normpath(posixpath.join(str(path.parent), member.linkname))
                require(not target.startswith(("../", "/")),
                        f"Symbolic link escapes package tree: {name}")
                continue
            require(member.isfile() or member.isdir(), f"Unexpected archive entry type: {name}")
            if name in EXECUTABLES:
                require(member.mode == 0o755, f"Executable must be ordinary mode 0755: {name}")
            if name == "etc/pam.d/lawn-auth":
                require(member.mode == 0o644, "PAM config must be ordinary mode 0644")
            if name in notice_hashes:
                require(member.mode == 0o644, f"Base notice must be ordinary mode 0644: {name}")
            if not member.isfile():
                continue
            with archive.extractfile(member) as file:
                if name == LEDGER:
                    require(member.size <= 4 * 1024 * 1024, "Oversized file checksum ledger")
                    indexed = parse_ledger(file.read().decode("utf-8"))
                    continue
                digest = hashlib.sha256()
                header = file.read(20)
                require(name not in EXECUTABLES or valid_native_elf(header),
                        f"Not an x86_64 ELF executable: {name}")
                digest.update(header)
                while chunk := file.read(1024 * 1024):
                    digest.update(chunk)
                regular[name] = digest.hexdigest()
                if name in notice_hashes:
                    require(regular[name] == notice_hashes[name], f"Wrong original base notice: {name}")
    require(required <= names and set(allowed_links) <= names, "Incomplete staged package")
    for name, link in allowed_links.items():
        target = posixpath.normpath(posixpath.join(str(PurePosixPath(name).parent), link))
        require(target in regular, f"Missing regular compatibility or artwork link target: {name}")
    require({n for n in names if n.startswith(f"{LICENSE_DIR}/LICENSE")} == set(notice_hashes),
            "Incorrect exact GLES base notice inventory")
    require("usr/share/wayland-sessions/lawn-vulkan.desktop" not in names,
            "Default GLES archive has unexpected Vulkan entry")
    require(indexed == regular, "Archive file checksum ledger coverage or content mismatch")
    return regular


ARCHIVE = "lawn-stage.tar.gz"
SOURCE = "source.json"
SUMS = "SHA256SUMS"


def regular_file(path):
    require(not path.is_symlink() and path.is_file(), f"expected regular file: {path.name}")
    return path


def file_hash(path):
    with regular_file(path).open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def source_identity(sha, root=ROOT):
    require(re.fullmatch(r"[0-9a-f]{40}", sha) is not None,
            "expected an exact compositor source SHA")

    def git(*args):
        return subprocess.check_output(["git", "-C", str(root), *args], text=True).strip()

    require(git("rev-parse", "HEAD") == sha, "compositor source commit mismatch")
    require(not git("status", "--porcelain", "--untracked-files=no"),
            "compositor tracked source is not clean")
    return {"source_commit": sha, "source_tree": git("rev-parse", "HEAD^{tree}"),
            "cargo_lock_sha256": file_hash(root / "Cargo.lock")}


def package_source(directory, sha, bins=None):
    # This records the trusted build runner's exact inputs and bytes, not a
    # cryptographic attestation of arbitrary third-party binaries. Compare the
    # actual staged artifacts with all five release outputs at creation time.
    require(directory.is_dir() and not directory.is_symlink(), "expected package directory")
    source = source_identity(sha)
    archive = regular_file(directory / ARCHIVE)
    archive_hash = file_hash(archive)
    regular = verify_archive(archive)
    binaries = {name: regular[name] for name in sorted(EXECUTABLES)}
    if bins is not None:
        for name, digest in binaries.items():
            require(file_hash(bins / Path(name).name) == digest,
                    f"staged executable differs from release output: {name}")
    record = {"schema": 1, "profile": "debian-gles", **source,
              "archive_sha256": archive_hash, "binaries_sha256": binaries}
    serial = (json.dumps(record, sort_keys=True, indent=2) + "\n").encode()
    manifest = (f"{archive_hash}  {ARCHIVE}\n"
                f"{hashlib.sha256(serial).hexdigest()}  {SOURCE}\n").encode()
    return serial, manifest


def write_provenance(directory, sha, bins):
    require({p.name for p in directory.iterdir()} == {ARCHIVE},
            "source record requires a fresh, unlabelled archive directory")
    serial, manifest = package_source(directory, sha, bins)
    with (directory / SOURCE).open("xb") as f:
        f.write(serial)
    with (directory / SUMS).open("xb") as f:
        f.write(manifest)


def verify_provenance(directory, sha):
    require({p.name for p in directory.iterdir()} == {ARCHIVE, SOURCE, SUMS},
            "incomplete or unexpected internal package source record")
    serial, manifest = package_source(directory, sha)
    # Exact canonical bytes also reject duplicate JSON fields, ambiguous
    # checksum paths, unknown fields and mismatched profile/commit/lock/binary.
    require(regular_file(directory / SOURCE).read_bytes() == serial,
            "package source/lock/binary/archive provenance mismatch")
    require(regular_file(directory / SUMS).read_bytes() == manifest,
            "package archive/source checksum manifest mismatch")


class Tests(unittest.TestCase):
    @staticmethod
    def fixture(path, mutation=None, ledger_mutation=None):
        # Synthetic metadata test only; not a runnable stage or real binary.
        elf = b"\x7fELF\x02\x01\x01" + bytes(9) + struct.pack("<HH", 3, 62)
        files = {name: b"fixture" for name in required - {LEDGER}}
        modes = {name: 0o644 for name in files}
        for name in EXECUTABLES:
            files[name], modes[name] = elf, 0o755
        for name in BASE_NOTICES:
            files[f"{LICENSE_DIR}/{name}"] = (ROOT / name).read_bytes()
        for name, link in allowed_links.items():
            target = posixpath.normpath(posixpath.join(str(PurePosixPath(name).parent), link))
            files.setdefault(target, b"fixture")
            modes.setdefault(target, 0o644)
        directories = set()
        links = dict(allowed_links)
        if mutation:
            mutation(files, modes, directories, links)
        ledger = "".join(f"{hashlib.sha256(content).hexdigest()}  ./{name}\n"
                         for name, content in sorted(files.items())).encode()
        if ledger_mutation:
            ledger = ledger_mutation(ledger)
        files[LEDGER], modes[LEDGER] = ledger, 0o644
        with tarfile.open(path, "w:gz") as archive:
            for name, data in files.items():
                member = tarfile.TarInfo(name)
                member.size, member.mode = len(data), modes[name]
                archive.addfile(member, io.BytesIO(data))
            for name in directories:
                member = tarfile.TarInfo(name)
                member.type, member.mode = tarfile.DIRTYPE, 0o755
                archive.addfile(member)
            for name, link in links.items():
                member = tarfile.TarInfo(name)
                member.type, member.linkname, member.mode = tarfile.SYMTYPE, link, 0o777
                archive.addfile(member)

    def test_exact_gles_inventory(self):
        with tempfile.TemporaryDirectory() as directory:
            p = Path(directory) / "stage.tar.gz"
            self.fixture(p)
            verify_archive(p)

    def test_canonical_compositor_and_exact_legacy_alias(self):
        # Exercise the migration inventory through the actual archive verifier.
        def renamed(files, modes, directories, links):
            old = "usr/bin/lawn-compositor"
            new = "usr/bin/compositor"
            if old in files:
                files[new], modes[new] = files.pop(old), modes.pop(old)
            links[old] = "compositor"

        with tempfile.TemporaryDirectory() as directory:
            p = Path(directory) / "stage.tar.gz"
            self.fixture(p, renamed)
            verify_archive(p)

            def without_alias(files, modes, directories, links):
                renamed(files, modes, directories, links)
                links.pop("usr/bin/lawn-compositor")

            def wrong_alias(files, modes, directories, links):
                renamed(files, modes, directories, links)
                links["usr/bin/lawn-compositor"] = "lawn-session"

            def noncanonical_alias(files, modes, directories, links):
                renamed(files, modes, directories, links)
                links["usr/bin/lawn-compositor"] = "./compositor"

            def duplicate_binary(files, modes, directories, links):
                without_alias(files, modes, directories, links)
                files["usr/bin/lawn-compositor"] = files["usr/bin/compositor"]
                modes["usr/bin/lawn-compositor"] = 0o755

            for mutation in (without_alias, wrong_alias, noncanonical_alias, duplicate_binary):
                with self.subTest(mutation=mutation.__name__), self.assertRaises(ValueError):
                    self.fixture(p, mutation)
                    verify_archive(p)

    def test_reject_incomplete_or_changed_checksum_ledger(self):
        with tempfile.TemporaryDirectory() as directory:
            p = Path(directory) / "stage.tar.gz"
            for mutation in (lambda ledger: ledger.split(b"\n", 1)[1],
                             lambda ledger: b"0" * 64 + ledger[64:]):
                with self.assertRaises(ValueError):
                    self.fixture(p, ledger_mutation=mutation)
                    verify_archive(p)

    def test_reject_wrong_notice_and_native_targets(self):
        compat = "usr/lib/lawn-compositor/bin/cutefish-displayctl"
        notice = f"{LICENSE_DIR}/LICENSE.gpui-fast-linux"

        def missing_compat(files, modes, directories, links):
            files.pop(compat)

        def directory_compat(files, modes, directories, links):
            files.pop(compat)
            directories.add(compat)

        def substitution(files, modes, directories, links):
            files.pop(notice)
            name = f"{LICENSE_DIR}/LICENSE.unexpected"
            files[name], modes[name] = b"not original", 0o644

        def regular_link(files, modes, directories, links):
            name = "usr/bin/lawn-displayctl"
            links.pop(name)
            files[name], modes[name] = b"not a link", 0o755

        mutations = (
            missing_compat, directory_compat, substitution, regular_link,
            lambda files, modes, d, l: modes.update({compat: 0o644}),
            lambda files, modes, d, l: files.update({compat: b"#!/bin/sh"}),
            lambda files, modes, d, l: files.update({notice: b"changed notice"}),
        )
        with tempfile.TemporaryDirectory() as directory:
            p = Path(directory) / "stage.tar.gz"
            for mutation in mutations:
                with self.subTest(mutation=mutation.__name__), self.assertRaises(ValueError):
                    self.fixture(p, mutation)
                    verify_archive(p)


    def test_source_identity_rejects_wrong_revision_and_tracked_changes(self):
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory)
            def git(*args):
                return subprocess.check_output(["git", "-C", str(source), *args],
                                               text=True, stderr=subprocess.DEVNULL).strip()
            git("init", "-q")
            (source / "Cargo.lock").write_text("locked fixture\n")
            git("add", "Cargo.lock")
            git("-c", "user.name=Metadata Fixture", "-c", "user.email=fixture@example.invalid",
                "-c", "commit.gpgsign=false", "commit", "-qm", "fixture")
            sha = git("rev-parse", "HEAD")
            self.assertEqual(source_identity(sha, source), {
                "source_commit": sha, "source_tree": git("rev-parse", "HEAD^{tree}"),
                "cargo_lock_sha256": file_hash(source / "Cargo.lock")})
            with self.assertRaises(ValueError):
                source_identity("0" * 40, source)
            (source / "Cargo.lock").write_text("uncommitted change\n")
            with self.assertRaises(ValueError):
                source_identity(sha, source)

    def test_record_binds_all_actual_release_output_bytes(self):
        sha = "a" * 40
        identity = {"source_commit": sha, "source_tree": "b" * 40,
                    "cargo_lock_sha256": "c" * 64}
        with tempfile.TemporaryDirectory() as directory, patch(__name__ + ".source_identity",
                                                               return_value=identity):
            root = Path(directory)
            stage, bins = root / "stage", root / "release"
            stage.mkdir()
            bins.mkdir()
            archive = stage / ARCHIVE
            self.fixture(archive)
            # Only artificial metadata fixtures: these are not executable
            # programs and cannot qualify any real release.
            with tarfile.open(archive, "r:gz") as tar:
                for name in EXECUTABLES:
                    (bins / Path(name).name).write_bytes(tar.extractfile(name).read())
            binary = bins / "lawn-session"
            original = binary.read_bytes()
            binary.write_bytes(original + b"wrong release output")
            with self.assertRaises(ValueError):
                write_provenance(stage, sha, bins)
            self.assertEqual({p.name for p in stage.iterdir()}, {ARCHIVE})
            binary.write_bytes(original)
            write_provenance(stage, sha, bins)
            verify_provenance(stage, sha)
            serial = (stage / SOURCE).read_bytes()
            manifest = (stage / SUMS).read_bytes()
            # Existing labelled stages may not be re-labelled as a new build.
            with self.assertRaises(ValueError):
                write_provenance(stage, sha, bins)
            for mutation in (dict(identity, source_commit="d" * 40),
                             dict(identity, source_tree="d" * 40),
                             dict(identity, cargo_lock_sha256="d" * 64)):
                with patch(__name__ + ".source_identity", return_value=mutation), self.assertRaises(ValueError):
                    verify_provenance(stage, sha)
            # Re-signing the changed JSON checksum cannot hide a wrong field.
            record = json.loads(serial)
            record["binaries_sha256"]["usr/bin/lawn-session"] = "e" * 64
            altered = (json.dumps(record, sort_keys=True, indent=2) + "\n").encode()
            (stage / SOURCE).write_bytes(altered)
            (stage / SUMS).write_text(f"{file_hash(archive)}  {ARCHIVE}\n"
                                     f"{file_hash(stage / SOURCE)}  {SOURCE}\n")
            with self.assertRaises(ValueError):
                verify_provenance(stage, sha)
            (stage / SOURCE).write_bytes(serial)
            (stage / SUMS).write_bytes(manifest)
            # A different, internally self-consistent archive is still not
            # the one recorded by the release build.
            self.fixture(archive, lambda files, modes, d, links:
                         files.update({"usr/bin/lawn-session": original + b"other archive"}))
            verify_archive(archive)
            with self.assertRaises(ValueError):
                verify_provenance(stage, sha)


if __name__ == "__main__":
    if sys.argv[1:] == ["--self-test"]:
        unittest.main(argv=[sys.argv[0]])
    args = sys.argv[1:]
    try:
        if len(args) == 4 and args[0] == "--write-provenance":
            write_provenance(Path(args[1]), args[2], Path(args[3]))
            print("PASS: exact clean source, lock, and all five release executable bytes recorded against archive")
        elif len(args) == 3 and args[0] == "--verify-provenance":
            verify_provenance(Path(args[1]), args[2])
            print("PASS: package source, lock, binary and archive hashes verified before guest extraction")
        elif len(args) == 1 and not args[0].startswith("-"):
            verify_archive(args[0])
            print("PASS: internal package guest extraction paths, ownership, modes, links, full hash ledger and exact original license bundle")
        else:
            sys.exit("usage: verify-vm-archive.py ARCHIVE | --write-provenance DIR SHA RELEASE_BINS | "
                     "--verify-provenance DIR SHA | --self-test")
    except (OSError, ValueError, tarfile.TarError, subprocess.CalledProcessError) as error:
        sys.exit(str(error))
