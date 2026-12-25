#!/usr/bin/env python3
"""Check ordered real wl_surface.frame requests and callback events in a client trace."""
import re
import sys
import unittest

OBJECT = r"[@#]"
FRAME = re.compile(r"wl_surface" + OBJECT + r"(\d+)\.frame\(new id wl_callback" + OBJECT + r"(\d+)\)")
ATTACH = re.compile(r"wl_surface" + OBJECT + r"(\d+)\.attach\(wl_buffer" + OBJECT + r"\d+")
GET_XDG = re.compile(r"xdg_wm_base" + OBJECT + r"\d+\.get_xdg_surface\(new id xdg_surface" + OBJECT + r"(\d+), wl_surface" + OBJECT + r"(\d+)\)")
CONFIGURE = re.compile(r"xdg_surface" + OBJECT + r"(\d+)\.configure\(")
DONE = re.compile(r"wl_callback" + OBJECT + r"(\d+)\.done\(")
DELETE = re.compile(r"wl_display" + OBJECT + r"\d+\.delete_id\((\d+)\)")


def qualifies(lines):
    requested = {}
    attached = set()
    xdg_surfaces = {}
    configured = set()
    for line in lines:
        if re.search(r"(?:^|\s)->\s", line):
            if match := GET_XDG.search(line):
                xdg_surfaces[match[1]] = match[2]
            if match := FRAME.search(line):
                requested[match[2]] = match[1]
            if match := ATTACH.search(line):
                attached.add(match[1])
            continue
        if match := CONFIGURE.search(line):
            if match[1] in xdg_surfaces:
                configured.add(xdg_surfaces[match[1]])
        if match := DONE.search(line):
            surface = requested.pop(match[1], None)
            if surface in configured and surface in attached:
                return True
        if match := DELETE.search(line):
            requested.pop(match[1], None)
    return False


class TraceTests(unittest.TestCase):
    def trace(self, sep):
        return [
            f"[0]  -> xdg_wm_base{sep}2.get_xdg_surface(new id xdg_surface{sep}7, wl_surface{sep}3)",
            f"[1] xdg_surface{sep}7.configure(1)",
            f"[2]  -> wl_surface{sep}3.attach(wl_buffer{sep}9, 0, 0)",
            f"[3]  -> wl_surface{sep}3.frame(new id wl_callback{sep}11)",
            f"[4] wl_callback{sep}11.done(12)",
        ]

    def test_legacy_and_modern(self):
        for sep in ("@", "#"):
            self.assertTrue(qualifies(self.trace(sep)))

    def test_sync_and_reused_id_are_not_a_frame(self):
        trace = self.trace("#")
        self.assertFalse(qualifies([*trace[:3], trace[4], trace[3]]))
        self.assertFalse(qualifies([*trace[:3], trace[3].replace("wl_surface#3.frame", "wl_display#1.sync"), trace[4]]))
        self.assertFalse(qualifies([*trace[:4], "[3.5] wl_display#1.delete_id(11)", trace[4]]))

    def test_no_configure_or_wrong_surface_or_no_done(self):
        trace = self.trace("#")
        self.assertFalse(qualifies(trace[1:]))
        self.assertFalse(qualifies([trace[0], *trace[2:]]))
        self.assertFalse(qualifies([*trace[:2], trace[2].replace("surface#3", "surface#4"), *trace[3:]]))
        self.assertFalse(qualifies(trace[:-1]))


if __name__ == "__main__":
    if sys.argv[1:] == ["--self-test"]:
        unittest.main(argv=[sys.argv[0]])
    elif len(sys.argv) == 2:
        with open(sys.argv[1], encoding="utf-8", errors="replace") as source:
            sys.exit(0 if qualifies(source) else 1)
    else:
        sys.exit("usage: vm-client-trace.py TRACE | --self-test")
