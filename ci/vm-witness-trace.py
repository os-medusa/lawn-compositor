#!/usr/bin/env python3
"""Ordinary-client continuity evidence for an isolated virtual guest.

Separate from the existing first-frame VM checker. The fixture supplies the
positive PID/start-time identity (captured before launch-test and at this
checkpoint) and a byte boundary captured after the Shell process exits.
The witness must request AND commit a new frame after that boundary, on the
original mapped XDG toplevel, and receive its callback for the current configure
epoch. Only explicitly requested baseline mode accepts boundary zero. No scanout
claim. Input is the actual libwayland trace of the one isolated
weston-simple-shm client; this is not a general Wayland protocol parser.
"""
import argparse
import re
import runpy
import sys
import time
import unittest
from pathlib import Path

LIMIT = 16 * 1024 * 1024
LINE_MAX = 65536
OBJ = r"[@#]"
TOPLEVEL = re.compile(r"xdg_surface" + OBJ + r"(\d+)\.get_toplevel\(new id xdg_toplevel" + OBJ + r"(\d+)\)")
SERIAL = re.compile(r"xdg_surface" + OBJ + r"(\d+)\.configure\((\d+)\)")
ACK = re.compile(r"xdg_surface" + OBJ + r"(\d+)\.ack_configure\((\d+)\)")
DESTROY = re.compile(r"(wl_surface|xdg_surface|xdg_toplevel)" + OBJ + r"(\d+)\.destroy\b")
CONFIG_CALL = re.compile(r"xdg_surface" + OBJ + r"(\d+)\.(configure|ack_configure)\b")
GET_XDG_CALL = re.compile(r"xdg_wm_base" + OBJ + r"\d+\.get_xdg_surface\b")
DELETE_ID_CALL = re.compile(r"wl_display" + OBJ + r"\d+\.delete_id\b")
DELETE_ID = re.compile(r"wl_display" + OBJ + r"\d+\.delete_id\(([0-9]+)\)")
ERROR = re.compile(r"wl_display" + OBJ + r"\d+\.error\(")
ROOT_CALL = re.compile(r"wl_surface" + OBJ + r"(\d+)\.(frame|attach|commit)\(")
ATTACH = re.compile(r"wl_surface" + OBJ + r"(\d+)\.attach\((wl_buffer" + OBJ
                    + r"[0-9]+|nil|null), -?[0-9]+, -?[0-9]+\)")
DONE = re.compile(r"wl_callback" + OBJ + r"(\d+)\.done\([0-9]+\)")
DONE_CALL = re.compile(r"wl_callback" + OBJ + r"(\d+)\.done\(")
PREFIX = re.compile(r"^\s*(?:\[[^\]\r\n]*\]\s*)?(?:\{[^}\r\n]*\}\s*)?")
IDENTITY = re.compile(r"[1-9][0-9]*:[1-9][0-9]*")


def existing_patterns():
    # Reuse the exact libwayland syntax and object-ID reuse handling premise of
    # the stable compositor's probe without changing its first-frame semantics.
    return runpy.run_path(str(Path(__file__).with_name("vm-client-trace.py")))


class Witness:
    def __init__(self, boundary, expected, observed, *, baseline=False):
        if ((boundary != 0 if baseline else boundary <= 0)
                or not IDENTITY.fullmatch(expected) or observed != expected):
            raise ValueError("invalid boundary or changed witness process identity")
        self.p = existing_patterns()
        self.boundary = boundary
        self.before = baseline
        self.crossed = False
        self.root = self.xdg = self.toplevel = None
        self.configure = None
        self.configure_epoch = 0
        self.seen_configures = {}
        self.ack_epoch = self.committed_epoch = None
        self.mapped = False
        self.attach = None
        self.requested, self.committed = {}, {}
        self.fresh_epoch = None

    def current(self):
        return (self.mapped and self.toplevel is not None
                and self.configure is not None
                and self.ack_epoch == self.committed_epoch == self.configure_epoch)

    def line(self, offset, end, line):
        # At a checkpoint only complete lines ending <= boundary were known.
        # A straddling line is not pre-boundary state or a fresh frame request.
        if not self.crossed and end > self.boundary:
            self.crossed = True
            if self.boundary != 0:
                self.before = self.current()
        p = self.p
        # Match the entire native protocol message, never a fragment from a
        # log message/title or a newline-terminated truncated call.
        body = PREFIX.sub("", line, count=1).strip()
        outgoing = body.startswith("-> ")
        if outgoing:
            body = body[3:].lstrip()
        if ERROR.match(body):
            raise ValueError("Wayland witness protocol error")
        if m := CONFIG_CALL.match(body):
            if m[1] == self.xdg:
                event = m[2] == "configure"
                checker = SERIAL if event else ACK
                if outgoing == event or not checker.fullmatch(body):
                    raise ValueError("malformed witness configure or acknowledgement")
        if m := DELETE_ID_CALL.match(body):
            deletion = DELETE_ID.fullmatch(body)
            if outgoing or deletion is None:
                raise ValueError("malformed witness deletion")
            if deletion[1] in (self.root, self.xdg, self.toplevel):
                raise ValueError("original witness role/object was deleted")
        if outgoing:
            if GET_XDG_CALL.match(body) and not p["GET_XDG"].fullmatch(body):
                raise ValueError("malformed witness XDG root request")
            if m := ROOT_CALL.match(body):
                checker = {"frame": p["FRAME"], "attach": ATTACH, "commit": p["COMMIT"]}[m[2]]
                if m[1] == self.root and not checker.fullmatch(body):
                    raise ValueError("malformed witness root call")
            # delete_id can precede dispatch of done across queues; actual NEW
            # object reuse, not delete_id, cancels old callback credit.
            for m in p["NEW_ID"].finditer(body):
                obj = m[1]
                if obj in (self.root, self.xdg, self.toplevel):
                    raise ValueError("original witness role/object ID reused")
                self.requested.pop(obj, None)
                self.committed.pop(obj, None)
            if m := p["GET_XDG"].fullmatch(body):
                if self.xdg is not None:
                    raise ValueError("original witness XDG root replaced")
                self.xdg, self.root = m[1], m[2]
            if m := TOPLEVEL.fullmatch(body):
                if m[1] != self.xdg or self.toplevel is not None:
                    raise ValueError("unexpected witness toplevel")
                self.toplevel = m[2]
            if m := DESTROY.match(body):
                if (m[1], m[2]) in (("wl_surface", self.root), ("xdg_surface", self.xdg),
                                     ("xdg_toplevel", self.toplevel)):
                    raise ValueError("original witness role destroyed")
            if m := ACK.fullmatch(body):
                if m[1] == self.xdg:
                    if m[2] not in self.seen_configures:
                        raise ValueError("witness acknowledged an unobserved configure")
                    epoch = self.seen_configures[m[2]]
                    if self.ack_epoch is not None and epoch <= self.ack_epoch:
                        raise ValueError("witness acknowledged consumed configure")
                    self.ack_epoch = epoch
            if m := p["FRAME"].fullmatch(body):
                if m[1] == self.root:
                    self.requested[m[2]] = offset
            if m := ATTACH.fullmatch(body):
                if m[1] == self.root:
                    if p["BUFFER"].fullmatch(m[2]):
                        self.attach = True
                    elif m[2] in ("nil", "null"):
                        self.attach = False
                    else:
                        raise ValueError("unknown witness attachment")
            if m := p["COMMIT"].fullmatch(body):
                if m[1] == self.root:
                    if self.attach is False and self.mapped:
                        raise ValueError("original witness root unmapped")
                    if self.attach is not None:
                        self.mapped = self.attach
                        self.attach = None
                    if self.configure is not None and self.ack_epoch == self.configure_epoch:
                        self.committed_epoch = self.configure_epoch
                    for callback, origin in self.requested.items():
                        if self.current():
                            self.committed[callback] = (origin, self.committed_epoch)
                    self.requested.clear()
            return
        if m := SERIAL.fullmatch(body):
            if m[1] == self.xdg:
                self.configure = m[2]
                self.configure_epoch += 1
                self.seen_configures[self.configure] = self.configure_epoch
        if m := DONE_CALL.match(body):
            if not DONE.fullmatch(body):
                raise ValueError("malformed witness callback event")
        if m := DONE.fullmatch(body):
            receipt = self.committed.pop(m[1], None)
            self.requested.pop(m[1], None)
            if (receipt is not None and receipt[0] >= self.boundary
                    and receipt[1] == self.committed_epoch
                    and offset >= self.boundary and self.current()):
                self.fresh_epoch = self.committed_epoch

    def passed(self):
        return (self.before and self.crossed and self.fresh_epoch == self.committed_epoch
                and self.current())


def observe(source, witness, wait):
    """One incremental read, bounded by bytes and monotonic time."""
    deadline = time.monotonic() + wait
    offset = 0
    partial = b""
    while True:
        chunk = source.readline(LINE_MAX + 1)
        if chunk:
            partial += chunk
            if offset + len(partial) > LIMIT or len(partial) > LINE_MAX:
                raise ValueError("oversized witness trace")
            if partial.endswith(b"\n"):
                witness.line(offset, offset + len(partial),
                             partial.decode("utf-8", errors="replace"))
                offset += len(partial)
                partial = b""
            continue
        # Check all complete lines through the current EOF before success.
        if not partial and witness.passed():
            return True
        if time.monotonic() >= deadline:
            return False
        time.sleep(min(0.05, max(0, deadline - time.monotonic())))


class ContinuityTests(unittest.TestCase):
    BASE = [
        " -> xdg_wm_base#2.get_xdg_surface(new id xdg_surface#7, wl_surface#3)",
        " -> xdg_surface#7.get_toplevel(new id xdg_toplevel#8)",
        " xdg_surface#7.configure(1)",
        " -> xdg_surface#7.ack_configure(1)",
        " -> wl_surface#3.attach(wl_buffer#9, 0, 0)",
        " -> wl_surface#3.frame(new id wl_callback#11)",
        " -> wl_surface#3.commit()",
        " wl_callback#11.done(12)",
    ]
    NEW = [
        " -> wl_surface#3.frame(new id wl_callback#11)",
        " -> wl_surface#3.attach(wl_buffer#12, 0, 0)",
        " -> wl_surface#3.commit()",
        " wl_callback#11.done(13)",
    ]

    def verify(self, after, before=None, identity="73:12345", boundary_delta=0,
               separator="#", modern=False):
        import io
        before = self.BASE if before is None else before
        def traced(lines):
            prefix = "[2985090.558] {Default Queue} " if modern else ""
            return ("\n".join(prefix + line.replace("#", separator) for line in lines) + "\n").encode()
        old = traced(before)
        new = traced(after)
        return observe(io.BytesIO(old + new),
                       Witness(len(old) + boundary_delta, "73:12345", identity), 0)

    def test_boundary_zero_requires_explicit_baseline(self):
        import io
        with self.assertRaises(ValueError):
            Witness(0, "73:12345", "73:12345")
        with self.assertRaises(ValueError):
            Witness(1, "73:12345", "73:12345", baseline=True)
        trace = ("\n".join(self.BASE) + "\n").encode()
        self.assertTrue(observe(io.BytesIO(trace),
                               Witness(0, "73:12345", "73:12345", baseline=True), 0))

    def test_fresh_same_mapped_root(self):
        for separator in ("@", "#"):
            for modern in (False, True):
                with self.subTest(separator=separator, modern=modern):
                    self.assertTrue(self.verify(self.NEW, separator=separator, modern=modern))

    def test_retained_buffer_and_delete_before_done(self):
        self.assertTrue(self.verify([self.NEW[0], self.NEW[2],
                                     " wl_display#1.delete_id(11)", self.NEW[3]]))

    def test_no_fresh_credit_from_old_done_or_pending_request(self):
        self.assertFalse(self.verify([]))
        self.assertFalse(self.verify([" wl_callback#11.done(13)"], self.BASE[:-1]))
        self.assertFalse(self.verify(self.NEW, boundary_delta=1))

    def test_sync_or_other_surface_is_not_witness(self):
        self.assertFalse(self.verify([" -> wl_display#1.sync(new id wl_callback#11)",
                                      " wl_callback#11.done(13)"]))
        self.assertFalse(self.verify([line.replace("wl_surface#3", "wl_surface#5")
                                      for line in self.NEW]))
        # Actual ID reuse cancels earlier committed callback credit.
        self.assertFalse(self.verify(self.NEW[:-1] + [
            " -> wl_display#1.sync(new id wl_callback#11)", self.NEW[-1]]))

    def test_no_credit_if_not_mapped_before_boundary(self):
        self.assertFalse(self.verify(self.BASE[4:], self.BASE[:4]))

    def test_boundary_inside_initial_mapping_commit_cannot_count_old_mapping(self):
        # The commit begins before the checkpoint, but its complete line (and
        # therefore pre-boundary mapped state) was not yet known.
        self.assertFalse(self.verify(self.BASE[6:] + self.NEW, self.BASE[:6],
                                     boundary_delta=1))
        self.assertTrue(self.verify(self.BASE[7:] + self.NEW, self.BASE[:7]))

    def test_process_replacement_and_role_replacement(self):
        with self.assertRaises(ValueError):
            self.verify(self.NEW, identity="74:12345")
        with self.assertRaises(ValueError):
            self.verify(self.NEW, identity="73:12346")
        with self.assertRaises(ValueError):
            self.verify(self.NEW + [
                " -> xdg_wm_base#2.get_xdg_surface(new id xdg_surface#17, wl_surface#13)"])
        with self.assertRaises(ValueError):
            self.verify(self.NEW + [" -> wl_surface#3.destroy()"])

    def test_current_configure_needs_fresh_receipt(self):
        reconfigure = [" xdg_surface#7.configure(2)", " -> xdg_surface#7.ack_configure(2)",
                       " -> wl_surface#3.commit()"]
        self.assertFalse(self.verify(self.NEW + reconfigure))
        self.assertTrue(self.verify(self.NEW + reconfigure + self.NEW))
        # Equality of a reused serial is not proof of the earlier epoch.
        repeated = [line.replace("(2)", "(1)") for line in reconfigure]
        self.assertFalse(self.verify(self.NEW + repeated))
        self.assertTrue(self.verify(self.NEW + repeated + self.NEW))

    def test_truncated_and_garbage_native_calls_rejected(self):
        for index, bad in (
            (0, " -> wl_surface#3.frame(new id wl_callback#11"),
            (0, self.NEW[0] + " garbage"),
            (1, " -> wl_surface#3.attach(wl_buffer#12,"),
            (1, " -> wl_surface#3.attach(wl_buffer#12, 0, garbage)"),
            (2, " -> wl_surface#3.commit("),
            (2, self.NEW[2] + " garbage"),
            (3, " wl_callback#11.done("),
            (3, " wl_callback#11.done(garbage)"),
            (3, self.NEW[3] + " garbage"),
        ):
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                altered = self.NEW.copy()
                altered[index] = bad
                self.verify(altered)
        self.assertFalse(self.verify([self.NEW[0], self.NEW[2],
                                      ' unrelated#15.note("wl_callback#11.done(13)")']))

    def test_ack_before_observed_configure_fails(self):
        early_initial = self.BASE.copy()
        early_initial[2], early_initial[3] = early_initial[3], early_initial[2]
        with self.assertRaisesRegex(ValueError, "unobserved configure"):
            self.verify(self.NEW, before=early_initial)
        with self.assertRaisesRegex(ValueError, "unobserved configure"):
            self.verify([" -> xdg_surface#7.ack_configure(2)", " xdg_surface#7.configure(2)"] + self.NEW)

    def test_malformed_original_roles_and_replacement_rejected(self):
        for bad in (
            " xdg_surface#7.configure(",
            " xdg_surface#7.configure(2) garbage",
            " -> xdg_surface#7.ack_configure(",
            " -> xdg_surface#7.ack_configure(2) garbage",
            " -> wl_surface#3.destroy",
            " -> xdg_surface#7.destroy garbage",
            " -> xdg_toplevel#8.destroy(",
            " -> wl_surface#3.destroy() garbage",
            " -> xdg_wm_base#2.get_xdg_surface(new id xdg_surface#17,",
            " -> xdg_wm_base#2.get_xdg_surface(new id xdg_surface#17, wl_surface#13) garbage",
        ):
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                self.verify(self.NEW + [bad])

    def test_original_role_deletion_not_callback_deletion(self):
        for role in (3, 7, 8):
            with self.subTest(role=role), self.assertRaises(ValueError):
                self.verify(self.NEW + [f" wl_display#1.delete_id({role})"])
        self.assertTrue(self.verify(self.NEW + [" wl_display#1.delete_id(11)"]))

    def test_duplicate_and_older_consumed_acknowledgements(self):
        with self.assertRaisesRegex(ValueError, "consumed configure"):
            self.verify([" -> xdg_surface#7.ack_configure(1)"] + self.NEW)
        newer = [" xdg_surface#7.configure(2)", " -> xdg_surface#7.ack_configure(2)",
                 " -> wl_surface#3.commit()"]
        self.assertTrue(self.verify(newer + self.NEW))
        with self.assertRaisesRegex(ValueError, "consumed configure"):
            self.verify(newer + [" -> xdg_surface#7.ack_configure(1)"] + self.NEW)
        with self.assertRaisesRegex(ValueError, "consumed configure"):
            self.verify(newer + [" -> xdg_surface#7.ack_configure(2)"] + self.NEW)

    def test_null_detach_and_stale_configure(self):
        with self.assertRaises(ValueError):
            self.verify(self.NEW + [" -> wl_surface#3.attach(nil, 0, 0)",
                                    " -> wl_surface#3.commit()"])
        self.assertFalse(self.verify([" xdg_surface#7.configure(2)"] + self.NEW))
        self.assertFalse(self.verify(self.NEW[:-1] + [
            " xdg_surface#7.configure(2)", " -> xdg_surface#7.ack_configure(2)", self.NEW[-1]]))
        self.assertFalse(self.verify(self.NEW[:-1] + [
            " xdg_surface#7.configure(2)", " -> xdg_surface#7.ack_configure(2)",
            " -> wl_surface#3.commit()", self.NEW[-1]]))


def main():
    if sys.argv[1:] == ["--self-test"]:
        unittest.main(argv=[sys.argv[0]], verbosity=2)
        return 0
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("trace", type=Path)
    parser.add_argument("boundary", type=int)
    parser.add_argument("expected")
    parser.add_argument("observed")
    parser.add_argument("--wait", type=float, default=0)
    parser.add_argument("--baseline", action="store_true", help="explicit initial proof; boundary must be zero")
    args = parser.parse_args()
    if not 0 <= args.wait <= 60:
        parser.error("wait must be in 0..60 seconds")
    try:
        witness = Witness(args.boundary, args.expected, args.observed, baseline=args.baseline)
        with args.trace.open("rb") as source:
            if observe(source, witness, args.wait):
                print(f"PASS WITNESS original_xdg={witness.xdg} root={witness.root} "
                      f"after_byte={args.boundary} process={args.expected}")
                return 0
        print("FAIL WITNESS no fresh rooted callback after boundary", file=sys.stderr)
    except (ValueError, OSError) as error:
        print(f"FAIL WITNESS {error}", file=sys.stderr)
    return 1


if __name__ == "__main__":
    sys.exit(main())
