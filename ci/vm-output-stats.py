#!/usr/bin/env python3
"""Require virtual KMS submission and completion progress around the SHM client."""
from pathlib import Path
import shlex
import sys
import unittest


FIELDS = ("KMS-commits", "unique-completions")


def output_record(row, fields=FIELDS):
    """Parse a single actual OutputStats row, preserving named output identity.

    Additional diagnostic fields may be selected by a separate comparison
    fixture; the ordinary VM progress gate still uses only FIELDS.
    """
    tokens = shlex.split(row) if isinstance(row, str) else row
    if (len(tokens) < 4 or tokens[:2] != ["Output", "scheduling"]
            or not tokens[2] or tokens[3] != "duration-ms"):
        raise ValueError("unexpected output statistics record")
    name = tokens[2]
    data = tokens[3:]
    counters = []
    for key in fields:
        if data.count(key) != 1:
            raise ValueError(f"expected exactly one {key} for {name!r}")
        i = data.index(key) + 1
        if i == len(data) or not data[i].isascii() or not data[i].isdecimal():
            raise ValueError(f"invalid {key} for {name!r}")
        counters.append(int(data[i]))
    return name, tuple(counters)


def snapshot(reply):
    # busctl --full call returns "as N", then N individually quoted strings.
    args = shlex.split(reply)
    if (len(args) < 3 or args[0] != "as" or not args[1].isascii()
            or not args[1].isdecimal() or int(args[1]) != len(args) - 2):
        raise ValueError("expected a nonempty OutputStats string array")
    outputs = {}
    for row in args[2:]:
        name, counters = output_record(row)
        if name in outputs:
            raise ValueError(f"duplicate output {name!r}")
        outputs[name] = counters
    return outputs


def progress(before, after):
    # The fixture never replaces its virtual outputs. Don't add unrelated
    # heads together or mistake an old startup completion for client progress.
    if before.keys() != after.keys():
        raise ValueError("virtual output set changed during the probe")
    advanced = []
    for name, old in before.items():
        delta = tuple(b - a for a, b in zip(old, after[name]))
        if min(delta) < 0:
            raise ValueError(f"counter reset for {name!r}: {old} -> {after[name]}")
        if min(delta) > 0:
            advanced.append((name, *delta))
    return advanced


class StatsTests(unittest.TestCase):
    # wire format and observed counter values from virtio VM run 51830397379
    old = r'as 1 "Output scheduling \"Virtual-1\" duration-ms 12731 renders 1 KMS-commits 1 normal-commits 1 unique-completions 1 requests 6"'
    new = r'as 1 "Output scheduling \"Virtual-1\" duration-ms 48400 renders 283 KMS-commits 283 normal-commits 283 unique-completions 282 requests 584"'

    def test_real_wire_records(self):
        self.assertEqual(progress(snapshot(self.old), snapshot(self.new)),
                         [("Virtual-1", 282, 281)])

    def test_submission_or_requests_without_completion_do_not_qualify(self):
        for field in ("KMS-commits", "unique-completions", "requests"):
            with self.subTest(field=field):
                self.assertFalse(progress(snapshot(self.old), snapshot(
                    self.old.replace(field + (" 6" if field == "requests" else " 1"), field + " 8"))))

    def test_never_sum_different_heads(self):
        replies = {k: (0, 0) for k in ("Virtual-1", "Virtual-2")}
        self.assertFalse(progress(replies, {"Virtual-1": (1, 0), "Virtual-2": (0, 1)}))
        with self.assertRaises(ValueError):
            progress(replies, {"Virtual-1": (2, 2)})

    def test_reset_or_malformed_reply_is_not_evidence(self):
        with self.assertRaises(ValueError):
            progress(snapshot(self.new), snapshot(self.old))
        for row in ("as 0", self.old.replace("as 1", "as 2"),
                    self.old.replace("KMS-commits", "requests"),
                    self.old.replace("unique-completions 1", "unique-completions -1"),
                    self.old.replace("normal-commits 1", "unique-completions 3"),
                    self.old.replace("as 1", "as 2") + " " + self.old.split(" ", 2)[2]):
            with self.subTest(row=row), self.assertRaises(ValueError):
                snapshot(row)


if __name__ == "__main__":
    if sys.argv[1:] == ["--self-test"]:
        unittest.main(argv=[sys.argv[0]])
    if len(sys.argv) != 3:
        sys.exit("usage: vm-output-stats.py BEFORE AFTER | --self-test")
    try:
        before, after = (snapshot(Path(f).read_text()) for f in sys.argv[1:])
        delta = progress(before, after)
    except (OSError, ValueError) as error:
        print(f"LAWN_VM_KMS FAIL: {error}", file=sys.stderr)
        sys.exit(2)
    if not delta:
        sys.exit(f"LAWN_VM_KMS no output advanced both counters: {before} -> {after}")
    for name, commits, completions in delta:
        print(f"LAWN_VM_KMS PASS {name!r}: KMS-commits +{commits}, unique-completions +{completions}")
