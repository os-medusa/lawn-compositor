# Ordered actual ancestor and rotated Vulkan backdrop source stack

Layer on the qualified root prefix/mask/glass renderer and source horizontal
raster convention correction. The integrated software qualification uses
real Vulkan commands and independent real Mesa GLES pixel oracles: all 20
Vulkan renderer tests and 13 mandatory source-effect comparisons passed;
nested depths one and two and the rotated backdrop differ by at most one
RGBA8 channel level, with no unexpected Khronos validation errors. This is
not a qualification of physical native Vulkan/KMS.

- Record every ordinary nested target at its exact operation position rather
  than hoisting it before its enclosing output's draws. Suspend the parent
  dynamic rendering instance (STORE), execute the child's actual graph,
  resume the original target with LOAD and an explicit color attachment
  write/read dependency. Prior/later texture versions and partial COW remain
  independent, and every sampler is checked against its actual ordered
  image producer.
- Record exact logical offset, oriented physical viewport/content, output
  transform and fractional child texture content rectangle for each active
  ancestor. Backdrop source coverage uses the root output source rectangle
  and actual current child scissor. Existing source snap/quality/halo,
  reduced/allocated geometry, blur/frost/material and source opaque policy
  are unchanged. Keep the previously qualified single unrotated root fast
  blit exactly.
- For nested/rotated captures, snapshot each required suspended actual
  ancestor/current color attachment into separate private GPU sampled
  storage, preserving current native queue ownership and exact source
  selected modifier transfer/blit feature receipt. Rasterized child
  content uses its actual fractional source mapping, source premult alpha
  over the root reduced image, and exact upright UV rotation for all four
  output transforms. No current active attachment read/feedback, no later
  parent draw contaminates earlier capture. Restore every source's
  attachment layout then compose captured sources in scene order into an
  independent reduced/allocated target, then execute the existing Gaussian
  and material pass. Explicit continuation barrier also covers ordinary
  children which do not copy an ancestor.
- Independent private capture starts a new source stack; it must not read
  an ordinary output ancestor, keeping the existing authorized painter
  boundary. Native foreign sample/capture proof is a distinct subsequent
  integration; this graph does not provide additional capture authority.

Actual fixture requirements: prior root plain/glass/frost, partial snapshot,
fractional nested and raster-tie strict source oracle tests remain unchanged
except existing nested-unsupported test now becomes actual custom mask
coverage plus actual nested-root/rotated-prefix tests. New source GLES
vectors from the exact canonical shader/filter/root/child order:
prefix-nested-final (32x24, includes half-alpha child prefix and foreground)
and prefix-rotated-final (physical24x32 upright source capture). Transparent
extra nested ancestor retains root source pixels. Source/direct real oracle
strict <=1 observable channel difference; save actual raw on any mismatch.
No physical native presentation, no HDR or external capture grant inferred
from these local reference tests.
