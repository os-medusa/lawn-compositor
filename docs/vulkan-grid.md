# Actual Vulkan texture-grid and Genie deformation

The renderer admits the existing source texture grid for local and previously
admitted same-device packed imported textures. The source row-major triangle
indices, logical-to-physical projection, output rotation, texture content
mapping/inversion, premultiplied blend, rounded clips and opacity are retained.
The shared vertex raster adjustment only addresses source horizontal half-pixel
ties and moves each shared position once; UVs compensate each triangle's actual
affine interpolation. A source degenerate triangle covers nothing, and the
original vertex-index-limit bounding rectangle fallback remains. The ordinary
quad path remains fixed six vertices.

A real maximum source 128×128-cell Genie mesh has 98,304 expanded vertices,
not 16,384 descriptor allocations/draw calls. One mesh is one bounded vertex
batch, descriptor set and Vulkan draw. Checked first/count ranges preserve
subsequent ordinary draws. The 1,048,576 aggregate vertex budget applies to the
actual root submission, all nested children and accepted shared private capture
children; failed shared capture restores the prior exact counts. Independently
proved local capture has its own fresh budget and restores its parent's counts.
All actual draw resources remain retained by the issuing GPU owner.

Real Mesa software qualification passed all 21 renderer tests, including a
maximum-size mesh followed by an ordinary quad, and all 16 independent source
effect comparisons. Three new vectors (deformed grid 32×24, rotated grid
24×32, actual source Genie geometry 32×24) match within one RGBA8 channel level;
the canonical base renderer comparison remains exact. The two geometry/budget
policy tests and the seven private capture tests (including actual standalone
versus shared budget isolation) passed, with no unexpected Khronos validation
errors. The source oracle compiles the actual original Genie geometry using the
locked build's unique Toolkit artifact, generates actual GLES pixels and checks
the exact dimensions and per-channel tolerance, not a stored reference image.

The texture mesh primitive now also participates in the separately qualified
[trilinear mipmap](vulkan-mipmap.md) and [owned animation thumbnail/landing](vulkan-animation-snapshot.md)
software workflows. Managed/HDR output remains separate work. No physical
DRM/native GPU or KMS qualification is inferred; GLES remains default.
