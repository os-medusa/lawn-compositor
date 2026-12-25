#!/usr/bin/env python3
"""Check ordered real wl_surface.frame requests and callback events in a client trace."""
import re
import sys
import time
import tempfile
import threading
import unittest

OBJECT = r"[@#]"
FRAME = re.compile(r"wl_surface" + OBJECT + r"(\d+)\.frame\(new id wl_callback" + OBJECT + r"(\d+)\)")
ATTACH = re.compile(r"wl_surface" + OBJECT + r"(\d+)\.attach\(([^,]+),")
BUFFER = re.compile(r"wl_buffer" + OBJECT + r"\d+")
COMMIT = re.compile(r"wl_surface" + OBJECT + r"(\d+)\.commit\(\)")
NEW_ID = re.compile(r"new id [^\s,()]+" + OBJECT + r"(\d+)")
GET_XDG = re.compile(r"xdg_wm_base" + OBJECT + r"\d+\.get_xdg_surface\(new id xdg_surface" + OBJECT + r"(\d+), wl_surface" + OBJECT + r"(\d+)\)")
CONFIGURE = re.compile(r"xdg_surface" + OBJECT + r"(\d+)\.configure\(")
DONE = re.compile(r"wl_callback" + OBJECT + r"(\d+)\.done\(")


def qualifies(lines, stats=None):
    if stats is None:
        stats = {}
    stats.update(lines=0, xdg=0, configure=0, attach=0, frame=0, done=0, matched_done=0)
    requested = {}
    committed = {}
    pending_attachment = {}
    mapped = set()
    xdg_surfaces = {}
    configured = set()
    for line in lines:
        stats["lines"] += 1
        if re.search(r"(?:^|\s)->\s", line):
            # libwayland dispatches Display Queue delete_id before queued
            # Default Queue done. A deletion alone is not ID reuse: retain
            # a committed callback until done, or until a NEW object actually
            # takes that ID (including a wl_display.sync callback).
            for new_id in NEW_ID.finditer(line):
                obj = new_id[1]
                requested.pop(obj, None)
                committed.pop(obj, None)
                pending_attachment.pop(obj, None)
                mapped.discard(obj)
                configured.discard(obj)
                xdg_surfaces = {
                    xdg: surface for xdg, surface in xdg_surfaces.items()
                    if xdg != obj and surface != obj
                }
            if match := GET_XDG.search(line):
                xdg_surfaces[match[1]] = match[2]
                stats["xdg"] += 1
            if match := FRAME.search(line):
                requested[match[2]] = match[1]
                stats["frame"] += 1
            if match := ATTACH.search(line):
                pending_attachment[match[1]] = BUFFER.fullmatch(match[2]) is not None
                if pending_attachment[match[1]]:
                    stats["attach"] += 1
            if match := COMMIT.search(line):
                surface = match[1]
                if surface in pending_attachment:
                    if pending_attachment.pop(surface):
                        mapped.add(surface)
                    else:
                        mapped.discard(surface)
                for callback, target in list(requested.items()):
                    if target == surface:
                        del requested[callback]
                        if surface in configured and surface in mapped:
                            committed[callback] = surface
            continue
        if match := CONFIGURE.search(line):
            if match[1] in xdg_surfaces:
                configured.add(xdg_surfaces[match[1]])
                stats["configure"] += 1
        if match := DONE.search(line):
            stats["done"] += 1
            requested.pop(match[1], None)
            if committed.pop(match[1], None) is not None:
                stats["matched_done"] += 1
                return True
    return False

def follow(source, seconds):
    """Yield complete lines once, stopping at an absolute monotonic deadline."""
    deadline = time.monotonic() + seconds
    partial = ""
    read_chars = 0
    while time.monotonic() < deadline and read_chars < 16 * 1024 * 1024:
        line = source.readline(65536)
        read_chars += len(line)
        if not line:
            time.sleep(0.05)
            continue
        partial += line
        if len(partial) > 65536:
            raise ValueError("oversized Wayland client trace line")
        if partial.endswith("\n"):
            yield partial
            partial = ""


class TraceTests(unittest.TestCase):
    def trace(self, sep):
        return [
            f"[0]  -> xdg_wm_base{sep}2.get_xdg_surface(new id xdg_surface{sep}7, wl_surface{sep}3)",
            f"[1] xdg_surface{sep}7.configure(1)",
            f"[2]  -> wl_surface{sep}3.attach(wl_buffer{sep}9, 0, 0)",
            f"[3]  -> wl_surface{sep}3.frame(new id wl_callback{sep}11)",
            f"[4]  -> wl_surface{sep}3.commit()",
            f"[5] wl_callback{sep}11.done(12)",
        ]

    def test_legacy_and_modern(self):
        for sep in ("@", "#"):
            self.assertTrue(qualifies(self.trace(sep)))

    def test_sync_and_reused_id_are_not_a_frame(self):
        trace = self.trace("#")
        delete = "[4.1] {Display Queue} wl_display#1.delete_id(11)"
        reuse = "[4.2] {Default Queue}  -> wl_display#1.sync(new id wl_callback#11)"
        self.assertFalse(qualifies([*trace[:3], trace[-1], *trace[3:-1]]))
        self.assertFalse(qualifies([*trace[:3], trace[3].replace("wl_surface#3.frame", "wl_display#1.sync"), *trace[4:]]))
        self.assertFalse(qualifies([*trace[:-1], delete, reuse, trace[-1]]))
        self.assertFalse(qualifies([*trace[:-1], delete, "[4.2]  -> wl_registry#2.bind(1, \"wl_compositor\", 1, new id [unknown]#11)", trace[-1]]))

    def test_no_configure_or_wrong_surface_or_no_done(self):
        trace = self.trace("#")
        self.assertFalse(qualifies(trace[1:]))
        self.assertFalse(qualifies([trace[0], *trace[2:]]))
        self.assertFalse(qualifies([*trace[:2], trace[2].replace("surface#3", "surface#4"), *trace[3:]]))
        self.assertFalse(qualifies(trace[:-1]))

    def test_requires_frame_commit_with_attached_buffer(self):
        trace = self.trace("#")
        self.assertFalse(qualifies([*trace[:4], trace[-1]]))
        self.assertFalse(qualifies([*trace[:4], "[3.5]  -> wl_surface#3.attach(nil, 0, 0)", *trace[4:]]))
        self.assertFalse(qualifies([*trace[:3], trace[4], trace[3], trace[-1]]))

    def test_actual_libwayland_display_queue_delete_before_default_queue_done(self):
        # Retained trace from the native virtio-DRM VM (run 51830397379).
        trace = [
            "[2985047.758] {Default Queue}  -> wl_compositor#4.create_surface(new id wl_surface#3)",
            "[2985047.815] {Default Queue}  -> xdg_wm_base#7.get_xdg_surface(new id xdg_surface#9, wl_surface#3)",
            "[2985047.994] {Default Queue}  -> wl_surface#3.commit()",
            "[2985084.136] {Default Queue} xdg_surface#9.configure(1)",
            "[2985084.358] {Default Queue}  -> xdg_surface#9.ack_configure(1)",
            "[2985090.558] {Default Queue}  -> wl_surface#3.attach(wl_buffer#12, 0, 0)",
            "[2985090.759] {Default Queue}  -> wl_surface#3.frame(new id wl_callback#13)",
            "[2985090.800] {Default Queue}  -> wl_surface#3.commit()",
            "[2985135.527] {Display Queue} wl_display#1.delete_id(11)",
            "[2985136.065] {Default Queue} xdg_surface#9.configure(4)",
            "[2985145.854] {Default Queue} wl_buffer#12.release()",
            "[3006377.384] {Display Queue} wl_display#1.delete_id(13)",
            "[3006377.831] {Default Queue} wl_callback#13.done(287747)",
        ]
        stats = {}
        self.assertTrue(qualifies(trace, stats))
        self.assertEqual(stats["matched_done"], 1)
        self.assertFalse(qualifies(trace[:-1]))
        self.assertFalse(qualifies([
            *trace[:-1],
            "[3006377.500] {Default Queue}  -> wl_display#1.sync(new id wl_callback#13)",
            trace[-1],
        ]))

    def test_follow_partial_append_and_bounded_empty_trace(self):
        trace = "\n".join(self.trace("#")) + "\n"
        with tempfile.TemporaryFile(mode="w+", encoding="utf-8") as source:
            # Use a separate descriptor for the writer so offsets stay independent.
            with open(f"/proc/self/fd/{source.fileno()}", "w", encoding="utf-8") as writer:
                def append():
                    writer.write(trace[:40])
                    writer.flush()
                    time.sleep(0.08)
                    writer.write(trace[40:])
                    writer.flush()
                thread = threading.Thread(target=append)
                thread.start()
                stats = {}
                try:
                    self.assertTrue(qualifies(follow(source, 1), stats))
                    self.assertEqual(stats["matched_done"], 1)
                finally:
                    thread.join()
            self.assertFalse(qualifies(follow(source, 0.1)))


if __name__ == "__main__":
    if sys.argv[1:] == ["--self-test"]:
        unittest.main(argv=[sys.argv[0]])
    elif len(sys.argv) == 4 and sys.argv[1] == "--wait":
        seconds = float(sys.argv[2])
        if not 0 < seconds <= 60:
            sys.exit("wait must be in (0, 60] seconds")
        stats = {}
        with open(sys.argv[3], encoding="utf-8", errors="replace") as source:
            passed = qualifies(follow(source, seconds), stats)
        print("LAWN_VM_TRACE", "PASS" if passed else "FAIL", stats, flush=True)
        sys.exit(0 if passed else 1)
    elif len(sys.argv) == 2:
        with open(sys.argv[1], encoding="utf-8", errors="replace") as source:
            sys.exit(0 if qualifies(source) else 1)
    else:
        sys.exit("usage: vm-client-trace.py TRACE | --wait SECONDS TRACE | --self-test")
