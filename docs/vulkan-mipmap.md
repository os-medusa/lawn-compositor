# Actual Vulkan local window mipmap filtering

The minimized-window and reduced Overview paths request source
trilinear filtering and texture maximum LOD. The Vulkan backend admits
compositor-owned rendered SDR textures on the exact local device with
actual optimal transfer, linear blit and sampled-image features. It keeps
an independent immutable mip-chain image version, copying the real base
and floor-halving each odd dimension to one with actual GPU linear blits.
Each subresource gets its own transfer/layout dependency; the complete chain
becomes shader-readable only as part of an accepted issuing graph. The
base is restored to shader-readable, and all image and sampler owners are
retained through the actual GPU submission proof.

Each draw snapshots the exact mip image and actual trilinear sampler/LOD.
Later LOD changes or rendered texture replacement cannot alter earlier
recorded samples. The sampler cache is bounded by the actual mip levels.
A canceled/unissued chain is not a sampleable image and may be rebuilt;
unsupported/unavailable generation retains source linear base sampling
rather than invalidating a normal frame. Uploaded/foreign textures are not
admitted to this rendered-target mip path. No external image ownership is
broadened. Independent private capture cannot mutate the parent's pending
mip state, and shared generation is charged to bounded root resources.

Actual software qualification: all eight new mip draw/private/fractional
vectors and all five actual GPU mip levels match the independently
regenerated real GLES raw bytes exactly, including the 17×13 odd-size chain,
LOD0/1/unlimited, earlier draws across a texture version replacement and
fractional 1.5x source content. The actual canceled/budget-fallback/rebuild
mip test and [WindowAnimation/Overview workflows](vulkan-animation-snapshot.md)
passed. The inherited error contract still rejects a genuinely unsupported
tagged HDR draw and verifies actual unchanged linear uploaded fallback.
The current software tests neither qualify physical modifiers/foreign
mipmap operations nor HDR output, and do not prove a physical-device crash
fix until the corresponding device/session is tested.
