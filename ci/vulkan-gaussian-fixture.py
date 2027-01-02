#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
"""Compile the exact backend-free GaussianKernel source for the GLES oracle.
No separate Gaussian algorithm is implemented by the fixture."""
import pathlib
import re
import sys
import subprocess
import tempfile

root = pathlib.Path(__file__).resolve().parent.parent
source = (root / "src/render/gaussian_kernel.rs").read_text()
damage = (root / "src/render/damage.rs").read_text()
match = re.search(r"K_GAUSSIAN_MAX_REACH\s*:\s*i32\s*=\s*(\d+)\s*;", damage)
if not match:
    raise SystemExit("canonical Gaussian reach constant changed")
begin = source.index("#[derive(Debug, Clone, PartialEq)]")
end = source.index("// SAFETY:", begin)
kernel = source[begin:end]
fixtures = {
    "shadow": ("1.5_f32, 5.0_f32", "(3.0 * sigma).ceil() as i32"),
    "prefix": ("3.0_f32 * 11.0/32.0, 3.0_f32 * 8.0/24.0, 1.2_f32", "K_GAUSSIAN_MAX_REACH"),
    "frost": ("1.0_f32, (7.0_f32*7.0-1.0).sqrt()/2.0, 1.2_f32", "K_GAUSSIAN_MAX_REACH"),
}
if len(sys.argv) != 2 or sys.argv[1] not in fixtures:
    raise SystemExit(f"usage: {sys.argv[0]} {{{','.join(fixtures)}}}")
sigmas, reach = fixtures[sys.argv[1]]
main = '''
fn main() {
    for sigma in [SIGMA_FIXTURE] {
        let k = GaussianKernel::new(sigma, REACH_FIXTURE);
        print!("{} {}", k.center, k.count);
        for value in &k.taps[..2*k.count] { print!(" {}", value); }
        println!();
    }
}
'''.replace("SIGMA_FIXTURE", sigmas).replace("REACH_FIXTURE", reach)
with tempfile.TemporaryDirectory(prefix="lawn-gaussian-fixture-") as directory:
    path = pathlib.Path(directory)
    src = path / "main.rs"
    src.write_text(f"const K_GAUSSIAN_MAX_REACH: i32={match.group(1)};\n"
                   "const REACH:usize=K_GAUSSIAN_MAX_REACH as usize;\n" + kernel + main)
    subprocess.run(["rustc", "--edition=2024", "-D", "warnings", str(src), "-o", str(path / "kernel")],
                   check=True)
    subprocess.run([str(path / "kernel")], check=True)
