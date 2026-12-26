# Vulkan shader interface (initial SDR primitives)

The canonical effect math remains the existing BSD-3-Clause GLES sources in
`../shaders/`. The Vulkan adapter assembles the same rounded coverage and
unmanaged texture/color functions, replacing only the incompatible GLSL
interface and framebuffer coordinate origin. No other implementation is used.

Vertex position location 0 is already in Vulkan NDC (top left -1,-1 with a
positive-height viewport), texture coordinates location 1 are image-native
(normalized top-left for uploaded images). Do not flip Y again in the shader.
The renderer owns texture orientation, damage scissors, sampler choice,
premultiplied blend (ONE, ONE_MINUS_SRC_ALPHA), attachment color space and
image barriers. The output viewport in the UBO is top-left device coordinates;
the existing clip output-transform logic is otherwise unchanged.

Fragment descriptor set 0 binding 0 is the explicitly laid out std140 block;
binding 1 for textured draws is a combined image sampler. The block is 608
bytes, including padding and 16-byte radius-array stride. Use a Vulkan UBO
offset satisfying the physical device's minUniformBufferOffsetAlignment.
Unsupported effects must not silently route through a basic texture shader.

The checked-in u32 modules are offline-compiled from the adapter and canonical
GLES text. Runtime shader compilation is not required. Build and validate using
`python3 ci/compile-vulkan-shaders.py`; use `--check` for byte comparison with
the pinned generator toolchain (Glslang 15.2.0 / SPIR-V Tools 2025.1-rc1).
`--validate-existing` independently validates the checked-in modules and
checks descriptors, entry points and std140 offsets against SPIR-V assembly.

## Prepared unbound effect fragments

The same offline assembler also produces and validates ordinary SDR crossfade
and separable blur fragments. They share `TEXTURE_VERTEX`. Crossfade extends
the ordinary clip prefix (first 576 bytes) with transforms, bounds, flags,
blend and opacity; samplers at set0/bindings1 (from) and2 (to). Blur's separate
272-byte block contains step, center weight, count, clamp and 15 vec2 paired
taps with a 16-byte std140 stride. The Gaussian weights remain the existing
`GaussianKernel`, not another approximation. The renderer must explicitly
implement copy/source-over and caster subtraction, correct image layouts,
pass ownership and source UV/orientation before enabling these effects.

The independent test-only GLES fixture `ci/vulkan-gles-effects-oracle.c`
compiles the actual existing effect shader bodies. `ci/vulkan-gaussian-fixture.py`
extracts and compiles the backend-free **canonical** GaussianKernel source
using the current Rust toolchain, then emits its two actual kernel vectors;
it does not reimplement Gaussian arithmetic. Compile the C fixture next to
`ci/vulkan-gles-oracle.c` with the existing EGL/GLES SDK and run in isolated
surfaceless software EGL. Outputs are raw top-left RGBA8. Crossfade cases
are 32x24: transparent Copy and opaque backdrop SourceOver. Shadow uses a
13x9 asymmetric partial-alpha caster; the intermediate half image is 7x5;
lobe sigma1.5 full resolution, sigma10 at factor2 (kernel sigma5), offsets
(-2,+1) and (+1,-2), opacity .6/.4 and the original caster-alpha subtraction.
The source GL FBO is bottom-origin: odd downsample vertical UV excess is at
the physical top; Vulkan top-left UV requires an offset 1−extent, and final
shadow upsample top is targetHeight + offsetY − coveredHeight*factor.
This fixture is an actual GLES reference, not proof of Vulkan effect parity.

## Prepared unbound backdrop/shape/glass fragments

The offline assembler additionally emits the canonical blur-mask/aura and
glass-lens fragments, using the shared textured vertex shader. Both extend
the 576-byte clip prefix; mask block 1456 bytes (24 vec4 aura rects and 24
vec2 aura params, std140 stride16), glass block 768 bytes (explicit vec3
alignment for lighting/specular). Set0 binding1 is the actual captured
background, binding2 the actual shape alpha view (bind a valid fallback
sampler if unused). Do **not** sample the current color write attachment.
A single-channel shape must expose its coverage as alpha (component
mapping), not assume the default alpha of an R8 image is meaningful.

The only source adaptation beyond GLSL interface and clip framebuffer origin
is the captured-image UV: canonical GLES reads FBO `(u,1-v)`; Vulkan uses a
canonical top-left capture, hence `(u,v)`. Shape UV is unchanged. CPU-side
mask clamp must be in that same top-left captured image space; convert both
bounds if carrying over a bottom-origin crop. Sample-limit, lens, refraction,
aura blend, tint, rim and rounded coverage equations are otherwise unchanged.

The independent effect oracle adds real 32x24 GLES renders of rounded mask,
custom shape mask, two-item aura mask, displaced/chromatic glass with
reflective rim, and a shaped zero-displacement conventional rim. The backdrop
is deliberately asymmetric 19x13, with an asymmetric valid crop; source mask
alpha has distinct horizontal/vertical values. Pixel outputs are raw
top-left RGBA8, not a mockup or CPU approximation. The actual Vulkan
capture/pass/cache owner and output comparison remain separate qualification.
