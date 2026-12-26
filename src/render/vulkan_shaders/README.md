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
