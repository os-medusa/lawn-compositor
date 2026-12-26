#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
"""Compare the actual production Vulkan fixture with the actual canonical GLES oracle."""
import argparse
import hashlib
from pathlib import Path

WIDTH, HEIGHT = 32, 24
LANDMARKS = {
    (0, 0): (16, 32, 64, 255),   # clear
    (2, 2): (255, 0, 0, 255),    # opaque color
    (18, 2): (255, 0, 0, 255),   # asymmetric texture top-left
    (25, 2): (0, 255, 0, 255),   # top-right
    (18, 9): (0, 0, 255, 255),   # bottom-left
    (2, 14): (16, 32, 64, 255),  # clipped outer corner
    (7, 14): (0, 255, 0, 255),   # opaque rounded clip interior
    (8, 18): (16, 32, 64, 255),  # exclusion hole
}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("gles", type=Path)
    parser.add_argument("vulkan", type=Path)
    args = parser.parse_args()
    gles, vulkan = args.gles.read_bytes(), args.vulkan.read_bytes()
    length = WIDTH * HEIGHT * 4
    if len(gles) != length or len(vulkan) != length:
        raise SystemExit(f"expected two {length}-byte top-left RGBA8 images")
    for label, data in (("GLES", gles), ("Vulkan", vulkan)):
        for (x, y), expected in LANDMARKS.items():
            i = (y * WIDTH + x) * 4
            actual = tuple(data[i:i + 4])
            if actual != expected:
                raise SystemExit(f"{label} landmark {(x, y)}: {actual} != {expected}")
        print(f"{label} SHA256 {hashlib.sha256(data).hexdigest()}")
    errors = [abs(a - b) for a, b in zip(gles, vulkan)]
    maximum = max(errors)
    changed = sum(bool(error) for error in errors)
    print(f"Compared {length} channels, changed={changed}, max={maximum}, "
          f"mean={sum(errors) / length:.6f}")
    if maximum > 1:
        i = errors.index(maximum)
        raise SystemExit(f"RGBA8 parity error at ({i // 4 % WIDTH},{i // 4 // WIDTH}), "
                         f"channel {i % 4}: {gles[i]} != {vulkan[i]}")
    print("PASS: exact landmarks; all channel differences at most one UNORM code")


if __name__ == "__main__":
    main()
