#!/usr/bin/env python3
"""Exercise the normal lock selector and private overlay input boundaries."""
from pathlib import Path
import runpy
import tempfile
import tomllib
import unittest

ROOT = Path(__file__).resolve().parent
locked_revision = runpy.run_path(str(ROOT / "toolkit-lock.py"))["locked_revision"]
prep = runpy.run_path(str(ROOT / "prepare-private-gpui.py"))
current = prep["TOOLKIT_INPUTS"][1]
historical = prep["TOOLKIT_INPUTS"][0]


class ToolkitLockTests(unittest.TestCase):
    def lock(self, sources):
        lock = Path(self.tmp.name) / "Cargo.lock"
        lock.write_text("version = 4\n" + "".join(
            f'[[package]]\nname = "{name}"\nversion = "0.1.0"\nsource = "{source}"\n'
            for name, source in sources))
        return lock

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)

    def test_main_commit(self):
        # Normal selection follows newly resolved main locks; not a second pin.
        source = current.source[:-40] + "a" * 40
        self.assertEqual(locked_revision(self.lock([
            ("lawn-toolkit", source), ("lawn-locale-icu", source)])), "a" * 40)

    def test_wrong_source_is_rejected(self):
        for other in (historical.source, current.source[:-40] + "b" * 40):
            with self.assertRaises(ValueError):
                locked_revision(self.lock([
                    ("lawn-toolkit", current.source), ("lawn-locale-icu", other)]))

    def test_duplicate_is_rejected(self):
        with self.assertRaises(ValueError):
            locked_revision(self.lock([
                ("lawn-toolkit", current.source), ("lawn-toolkit", current.source),
                ("lawn-locale-icu", current.source)]))

    def test_qualified_overlays_keep_exact_inputs(self):
        for expected in (historical, current):
            lock = self.lock([("lawn-toolkit", expected.source),
                              ("lawn-locale-icu", expected.source)])
            self.assertEqual(prep["toolkit_input"](lock), expected)
            self.assertIn(f'{expected.selector} = "{expected.value}"',
                          prep["source_config"](expected))
            patch, digest = expected.patch
            self.assertEqual(prep["digest"](ROOT / "private-gpui-overlays" / patch), digest)

    def test_qualification_lock_changes_only_overlay_identities(self):
        for expected in (historical, current):
            lock = self.lock([("lawn-toolkit", expected.source),
                              ("lawn-locale-icu", expected.source)])
            with lock.open("a") as file:
                for name, checksum in (("gpui-fast", prep["GPUI_SHA256"]),
                                       (prep["WGPU_NAME"], prep["WGPU_SHA256"])):
                    file.write(f'[[package]]\nname = "{name}"\nversion = "{prep["WGPU_VERSION"]}"\n'
                               f'source = "{prep["REGISTRY"]}"\nchecksum = "{checksum}"\n')
            stock = tomllib.loads(lock.read_text())
            prep["qualification_lock"](lock, expected)
            for package in stock["package"]:
                if package["name"] != "gpui-fast":
                    package.pop("source", None)
                    package.pop("checksum", None)
            self.assertEqual(tomllib.loads(lock.read_text()), stock)

    def test_unknown_main_overlay_is_rejected(self):
        source = current.source[:-40] + "a" * 40
        with self.assertRaises(ValueError):
            prep["toolkit_input"](self.lock([
                ("lawn-toolkit", source), ("lawn-locale-icu", source)]))


if __name__ == "__main__":
    unittest.main()
