#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
"""Independent byte-level gate for actual source GLES vs actual Vulkan RGBA8.

Both inputs are renderer-produced raw top-left RGBA8 files. No scaling,
masking, per-area tolerance or CPU synthesis: every channel of every pixel
must be within one integer code value. Preserve exact mismatch coordinates
and hashes, including missing or malformed evidence.
"""
import argparse
import hashlib
import json
import pathlib

EFFECTS = {
    "fractional-nested": (9, 9),
    "fractional-nested-private-readback": (3, 2),
    "crossfade-over": (32, 24),
    "crossfade-copy": (32, 24),
    "shadow-final": (13, 9),
    "prefix-plain-final": (32, 24),
    "prefix-glass-final": (32, 24),
    "prefix-frost-final": (32, 24),
    "raster-tie": (9, 9),
    "tint-final": (9, 9),
    "tint-clipped": (9, 9),
    "prefix-nested-final": (32, 24),
    "prefix-rotated-final": (24, 32),
    "grid-deformed": (32, 24),
    "grid-rotated": (24, 32),
    "grid-genie": (32, 24),
    "mipmap-draw-linear": (32, 24),
    "mipmap-draw-lod0": (32, 24),
    "mipmap-draw-lod1": (32, 24),
    "mipmap-draw-unlimited": (32, 24),
    "mipmap-ordered-versions": (32, 24),
    "mipmap-private-lod1": (5, 4),
    "mipmap-private-lod1-square": (5, 4),
    "mipmap-fractional-final": (27, 21),
    "mipmap-level-0": (17, 13),
    "mipmap-level-1": (8, 6),
    "mipmap-level-2": (4, 3),
    "mipmap-level-3": (2, 1),
    "mipmap-level-4": (1, 1),
}


def read_frame(path, size):
    data = path.read_bytes()
    if len(data) != size:
        raise ValueError(f"{path.name}: expected {size} B, got {len(data)}")
    return data, hashlib.sha256(data).hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("reference", type=pathlib.Path)
    parser.add_argument("actual", type=pathlib.Path, nargs="?")
    parser.add_argument("--reference-only", action="store_true")
    parser.add_argument("--report", type=pathlib.Path)
    args = parser.parse_args()
    if args.reference_only == (args.actual is not None):
        parser.error("use --reference-only or provide actual readback directory")
    refs = args.reference.resolve()
    actual = args.actual.resolve() if args.actual else None
    if actual == refs:
        parser.error("reference and actual readback directories must be distinct")
    results = {}
    for name, (width, height) in EFFECTS.items():
        item = {"width": width, "height": height, "channels": width * height * 4}
        results[name] = item
        try:
            src, item["reference_sha256"] = read_frame(refs / f"{name}.rgba", item["channels"])
            if args.reference_only:
                item["pass"] = True
                continue
            dst, item["actual_sha256"] = read_frame(actual / f"vulkan-{name}.rgba", item["channels"])
            diff = [abs(a - b) for a, b in zip(src, dst)]
            bad = []
            for i in range(0, len(diff), 4):
                maximum = max(diff[i:i+4])
                if maximum > 1:
                    bad.append({"x": i // 4 % width, "y": i // 4 // width,
                                "reference": list(src[i:i+4]), "actual": list(dst[i:i+4]),
                                "max": maximum})
            item.update({"max": max(diff), "changed_channels": sum(d > 0 for d in diff),
                         "mismatching_pixels": len(bad), "first_mismatches": bad[:32],
                         "pass": not bad})
        except (OSError, ValueError) as err:
            item.update({"pass": False, "error": str(err)})
    ok = all(item["pass"] for item in results.values())
    payload = {"pass": ok, "reference_only": args.reference_only,
               "comparison_count": len(results), "maximum_allowed_channel_delta": 1,
               "frames": results}
    rendered = json.dumps(payload, sort_keys=True, indent=2) + "\n"
    if args.report:
        args.report.write_text(rendered)
    print(rendered, end="")
    raise SystemExit(0 if ok else 1)


if __name__ == "__main__":
    main()
