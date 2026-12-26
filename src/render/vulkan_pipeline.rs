// SPDX-FileCopyrightText: 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Actual SDR dynamic-rendering graphics pipelines using the source-derived,
//! offline-compiled SPIR-V. Each object is retained by its real submission.
#![allow(unsafe_code)]
use super::{
    vulkan_device::{Result, VulkanDevice, VulkanError},
    vulkan_shaders as shader,
};
use ash::vk;
use std::{cell::RefCell, collections::BTreeMap, rc::Rc};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Blend {
    Copy,
    SourceOver,
    /// Source opaque fade uses RGB CONSTANT_COLOR/ZERO, alpha ONE/ZERO.
    Darken,
    /// Source encoded SDR tint: RGB ZERO/SRC_COLOR, alpha ZERO/ONE.
    Multiply,
    Subtract,
}
impl Blend {
    fn attachment(self) -> vk::PipelineColorBlendAttachmentState {
        let base = vk::PipelineColorBlendAttachmentState::default()
            .color_write_mask(vk::ColorComponentFlags::RGBA)
            .color_blend_op(vk::BlendOp::ADD)
            .alpha_blend_op(vk::BlendOp::ADD);
        match self {
            Self::Copy => base.blend_enable(false),
            Self::SourceOver => base
                .blend_enable(true)
                .src_color_blend_factor(vk::BlendFactor::ONE)
                .dst_color_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
                .src_alpha_blend_factor(vk::BlendFactor::ONE)
                .dst_alpha_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA),
            Self::Darken => base
                .blend_enable(true)
                .src_color_blend_factor(vk::BlendFactor::CONSTANT_COLOR)
                .dst_color_blend_factor(vk::BlendFactor::ZERO)
                .src_alpha_blend_factor(vk::BlendFactor::ONE)
                .dst_alpha_blend_factor(vk::BlendFactor::ZERO),
            Self::Multiply => base
                .blend_enable(true)
                .src_color_blend_factor(vk::BlendFactor::ZERO)
                .dst_color_blend_factor(vk::BlendFactor::SRC_COLOR)
                .src_alpha_blend_factor(vk::BlendFactor::ZERO)
                .dst_alpha_blend_factor(vk::BlendFactor::ONE),
            Self::Subtract => base
                .blend_enable(true)
                .src_color_blend_factor(vk::BlendFactor::ZERO)
                .dst_color_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
                .src_alpha_blend_factor(vk::BlendFactor::ZERO)
                .dst_alpha_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA),
        }
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Program {
    Color,
    Texture,
    Crossfade,
    Blur,
    Mask,
    Glass,
}
impl Program {
    pub(crate) fn uniform_size(self) -> usize {
        match self {
            Self::Color | Self::Texture => shader::DRAW_UNIFORM_SIZE,
            Self::Crossfade => shader::CROSSFADE_UNIFORM_SIZE,
            Self::Blur => shader::BLUR_UNIFORM_SIZE,
            Self::Mask => shader::MASK_UNIFORM_SIZE,
            Self::Glass => shader::GLASS_UNIFORM_SIZE,
        }
    }
    pub(crate) fn sampler_count(self) -> usize {
        match self {
            Self::Color => 0,
            Self::Texture | Self::Blur => 1,
            Self::Crossfade | Self::Mask | Self::Glass => 2,
        }
    }
}
#[derive(Clone, Copy)]
pub(crate) struct Pipeline {
    pub handle: vk::Pipeline,
    pub layout: vk::PipelineLayout,
    pub descriptors: vk::DescriptorSetLayout,
}
pub(crate) struct Pipelines {
    owner: Rc<VulkanDevice>,
    color_desc: vk::DescriptorSetLayout,
    texture_desc: vk::DescriptorSetLayout,
    cross_desc: vk::DescriptorSetLayout,
    color_layout: vk::PipelineLayout,
    texture_layout: vk::PipelineLayout,
    cross_layout: vk::PipelineLayout,
    color_copy: vk::Pipeline,
    color_blend: vk::Pipeline,
    color_multiply: vk::Pipeline,
    texture_copy: vk::Pipeline,
    texture_blend: vk::Pipeline,
    texture_darken: vk::Pipeline,
    cross_copy: vk::Pipeline,
    cross_blend: vk::Pipeline,
    blur_copy: vk::Pipeline,
    blur_blend: vk::Pipeline,
    blur_subtract: vk::Pipeline,
    mask: vk::Pipeline,
    glass: vk::Pipeline,
    sampler: vk::Sampler,
    nearest_sampler: vk::Sampler,
    mip_samplers: RefCell<BTreeMap<u32, vk::Sampler>>,
}
impl Pipelines {
    pub(crate) fn new(owner: &Rc<VulkanDevice>, format: vk::Format) -> Result<Rc<Self>> {
        if owner.is_poisoned() {
            return Err(VulkanError::Poisoned);
        }
        if owner.physical().limits().max_uniform_buffer_range < shader::MASK_UNIFORM_SIZE as u32 {
            return Err(VulkanError::Unsupported("shader uniform block size"));
        }
        let mut result = Self {
            owner: owner.clone(),
            color_desc: vk::DescriptorSetLayout::null(),
            texture_desc: vk::DescriptorSetLayout::null(),
            cross_desc: vk::DescriptorSetLayout::null(),
            color_layout: vk::PipelineLayout::null(),
            texture_layout: vk::PipelineLayout::null(),
            cross_layout: vk::PipelineLayout::null(),
            color_copy: vk::Pipeline::null(),
            color_blend: vk::Pipeline::null(),
            color_multiply: vk::Pipeline::null(),
            texture_copy: vk::Pipeline::null(),
            texture_blend: vk::Pipeline::null(),
            texture_darken: vk::Pipeline::null(),
            cross_copy: vk::Pipeline::null(),
            cross_blend: vk::Pipeline::null(),
            blur_copy: vk::Pipeline::null(),
            blur_blend: vk::Pipeline::null(),
            blur_subtract: vk::Pipeline::null(),
            mask: vk::Pipeline::null(),
            glass: vk::Pipeline::null(),
            sampler: vk::Sampler::null(),
            nearest_sampler: vk::Sampler::null(),
            mip_samplers: RefCell::new(BTreeMap::new()),
        };
        let device = owner.device();
        let ubo = vk::DescriptorSetLayoutBinding::default()
            .binding(0)
            .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::FRAGMENT);
        let sampler = vk::DescriptorSetLayoutBinding::default()
            .binding(1)
            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::FRAGMENT);
        let color = [ubo];
        let textures = [ubo, sampler];
        let cross = [ubo, sampler, sampler.binding(2)];
        result.color_desc = owner.check_vk(unsafe {
            device.create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&color),
                None,
            )
        })?;
        result.texture_desc = owner.check_vk(unsafe {
            device.create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&textures),
                None,
            )
        })?;
        result.cross_desc = owner.check_vk(unsafe {
            device.create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&cross),
                None,
            )
        })?;
        let color = [result.color_desc];
        let textures = [result.texture_desc];
        result.color_layout = owner.check_vk(unsafe {
            device.create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default().set_layouts(&color),
                None,
            )
        })?;
        result.texture_layout = owner.check_vk(unsafe {
            device.create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default().set_layouts(&textures),
                None,
            )
        })?;
        let cross = [result.cross_desc];
        result.cross_layout = owner.check_vk(unsafe {
            device.create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default().set_layouts(&cross),
                None,
            )
        })?;
        let sampler_info = vk::SamplerCreateInfo::default()
            .mag_filter(vk::Filter::LINEAR)
            .min_filter(vk::Filter::LINEAR)
            .mipmap_mode(vk::SamplerMipmapMode::NEAREST)
            .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
            .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
            .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
            .min_lod(0.)
            .max_lod(0.);
        result.sampler = owner.check_vk(unsafe { device.create_sampler(&sampler_info, None) })?;
        let nearest = sampler_info
            .mag_filter(vk::Filter::NEAREST)
            .min_filter(vk::Filter::NEAREST);
        result.nearest_sampler =
            owner.check_vk(unsafe { device.create_sampler(&nearest, None) })?;
        let color_vertex = Module::new(owner, shader::COLOR_VERTEX)?;
        let color_fragment = Module::new(owner, shader::COLOR_FRAGMENT)?;
        let texture_vertex = Module::new(owner, shader::TEXTURE_VERTEX)?;
        let texture_fragment = Module::new(owner, shader::TEXTURE_FRAGMENT)?;
        result.color_copy = create_pipeline(
            owner,
            format,
            result.color_layout,
            &color_vertex,
            &color_fragment,
            false,
            Blend::Copy,
        )?;
        result.color_blend = create_pipeline(
            owner,
            format,
            result.color_layout,
            &color_vertex,
            &color_fragment,
            false,
            Blend::SourceOver,
        )?;
        result.color_multiply = create_pipeline(
            owner,
            format,
            result.color_layout,
            &color_vertex,
            &color_fragment,
            false,
            Blend::Multiply,
        )?;
        result.texture_copy = create_pipeline(
            owner,
            format,
            result.texture_layout,
            &texture_vertex,
            &texture_fragment,
            true,
            Blend::Copy,
        )?;
        result.texture_blend = create_pipeline(
            owner,
            format,
            result.texture_layout,
            &texture_vertex,
            &texture_fragment,
            true,
            Blend::SourceOver,
        )?;
        result.texture_darken = create_pipeline(
            owner,
            format,
            result.texture_layout,
            &texture_vertex,
            &texture_fragment,
            true,
            Blend::Darken,
        )?;
        let cross = Module::new(owner, shader::CROSSFADE_FRAGMENT)?;
        let blur = Module::new(owner, shader::BLUR_FRAGMENT)?;
        let mask = Module::new(owner, shader::MASK_FRAGMENT)?;
        let glass = Module::new(owner, shader::GLASS_FRAGMENT)?;
        for (handle, layout, fragment, blend) in [
            (
                &mut result.cross_copy,
                result.cross_layout,
                &cross,
                Blend::Copy,
            ),
            (
                &mut result.cross_blend,
                result.cross_layout,
                &cross,
                Blend::SourceOver,
            ),
            (
                &mut result.blur_copy,
                result.texture_layout,
                &blur,
                Blend::Copy,
            ),
            (
                &mut result.blur_blend,
                result.texture_layout,
                &blur,
                Blend::SourceOver,
            ),
            (
                &mut result.blur_subtract,
                result.texture_layout,
                &blur,
                Blend::Subtract,
            ),
        ] {
            *handle = create_pipeline(
                owner,
                format,
                layout,
                &texture_vertex,
                fragment,
                true,
                blend,
            )?;
        }
        result.mask = create_pipeline(
            owner,
            format,
            result.cross_layout,
            &texture_vertex,
            &mask,
            true,
            Blend::SourceOver,
        )?;
        result.glass = create_pipeline(
            owner,
            format,
            result.cross_layout,
            &texture_vertex,
            &glass,
            true,
            Blend::SourceOver,
        )?;
        Ok(Rc::new(result))
    }
    pub(crate) fn pipeline(&self, program: Program, blend: Blend) -> Result<Pipeline> {
        let (handle, layout, descriptors) = match program {
            Program::Color => {
                let handle = match blend {
                    Blend::Copy => self.color_copy,
                    Blend::SourceOver => self.color_blend,
                    Blend::Multiply => self.color_multiply,
                    _ => return Err(VulkanError::Invalid("color blend mode")),
                };
                (handle, self.color_layout, self.color_desc)
            }
            Program::Texture => {
                let handle = match blend {
                    Blend::Copy => self.texture_copy,
                    Blend::SourceOver => self.texture_blend,
                    Blend::Darken => self.texture_darken,
                    _ => return Err(VulkanError::Invalid("texture blend mode")),
                };
                (handle, self.texture_layout, self.texture_desc)
            }
            Program::Crossfade => {
                let handle = match blend {
                    Blend::Copy => self.cross_copy,
                    Blend::SourceOver => self.cross_blend,
                    _ => return Err(VulkanError::Invalid("crossfade blend mode")),
                };
                (handle, self.cross_layout, self.cross_desc)
            }
            Program::Mask | Program::Glass => {
                if blend != Blend::SourceOver {
                    return Err(VulkanError::Invalid("backdrop blend mode"));
                }
                let handle = if program == Program::Mask {
                    self.mask
                } else {
                    self.glass
                };
                (handle, self.cross_layout, self.cross_desc)
            }
            Program::Blur => {
                let handle = match blend {
                    Blend::Copy => self.blur_copy,
                    Blend::SourceOver => self.blur_blend,
                    Blend::Subtract => self.blur_subtract,
                    _ => return Err(VulkanError::Invalid("blur blend mode")),
                };
                (handle, self.texture_layout, self.texture_desc)
            }
        };
        Ok(Pipeline {
            handle,
            layout,
            descriptors,
        })
    }
    pub(crate) fn sampler(&self) -> vk::Sampler {
        self.sampler
    }
    pub(crate) fn nearest_sampler(&self) -> vk::Sampler {
        self.nearest_sampler
    }
    /// Exact source GL_LINEAR_MIPMAP_LINEAR / TEXTURE_MAX_LOD. The
    /// per-draw immutable sampler identity survives later LOD changes; this
    /// pipeline owner (including the bounded cache) is retained by the GPU.
    pub(crate) fn mip_sampler(&self, last: u32) -> Result<vk::Sampler> {
        if last == 0 {
            return Ok(self.sampler);
        }
        if self.owner.is_poisoned() {
            return Err(VulkanError::Poisoned);
        }
        if last > 30 {
            return Err(VulkanError::Invalid("mip sampler level"));
        }
        if let Some(sampler) = self.mip_samplers.borrow().get(&last).copied() {
            return Ok(sampler);
        }
        let info = vk::SamplerCreateInfo::default()
            .mag_filter(vk::Filter::LINEAR)
            .min_filter(vk::Filter::LINEAR)
            .mipmap_mode(vk::SamplerMipmapMode::LINEAR)
            .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
            .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
            .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
            .min_lod(0.)
            .max_lod(last as f32);
        let sampler = self
            .owner
            .check_vk(unsafe { self.owner.device().create_sampler(&info, None) })?;
        self.mip_samplers.borrow_mut().insert(last, sampler);
        Ok(sampler)
    }
}
impl Drop for Pipelines {
    fn drop(&mut self) {
        let device = self.owner.device();
        unsafe {
            for pipeline in [
                self.color_copy,
                self.color_blend,
                self.color_multiply,
                self.texture_copy,
                self.texture_blend,
                self.texture_darken,
                self.cross_copy,
                self.cross_blend,
                self.blur_copy,
                self.blur_blend,
                self.blur_subtract,
                self.mask,
                self.glass,
            ] {
                if pipeline != vk::Pipeline::null() {
                    device.destroy_pipeline(pipeline, None);
                }
            }
            for sampler in self.mip_samplers.get_mut().values() {
                device.destroy_sampler(*sampler, None);
            }
            for sampler in [self.sampler, self.nearest_sampler] {
                if sampler != vk::Sampler::null() {
                    device.destroy_sampler(sampler, None);
                }
            }
            for layout in [self.color_layout, self.texture_layout, self.cross_layout] {
                if layout != vk::PipelineLayout::null() {
                    device.destroy_pipeline_layout(layout, None);
                }
            }
            for descriptors in [self.color_desc, self.texture_desc, self.cross_desc] {
                if descriptors != vk::DescriptorSetLayout::null() {
                    device.destroy_descriptor_set_layout(descriptors, None);
                }
            }
        }
    }
}
struct Module {
    owner: Rc<VulkanDevice>,
    handle: vk::ShaderModule,
}
impl Module {
    fn new(owner: &Rc<VulkanDevice>, code: &[u32]) -> Result<Self> {
        let info = vk::ShaderModuleCreateInfo::default().code(code);
        let handle = owner.check_vk(unsafe { owner.device().create_shader_module(&info, None) })?;
        Ok(Self {
            owner: owner.clone(),
            handle,
        })
    }
}
impl Drop for Module {
    fn drop(&mut self) {
        unsafe { self.owner.device().destroy_shader_module(self.handle, None) };
    }
}
fn create_pipeline(
    owner: &VulkanDevice,
    format: vk::Format,
    layout: vk::PipelineLayout,
    vertex: &Module,
    fragment: &Module,
    textured: bool,
    blend: Blend,
) -> Result<vk::Pipeline> {
    let stages = [
        vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::VERTEX)
            .module(vertex.handle)
            .name(c"main"),
        vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::FRAGMENT)
            .module(fragment.handle)
            .name(c"main"),
    ];
    // Interleaved [position.xy, uv.xy], matching the checked shader ABI.
    let bindings = [vk::VertexInputBindingDescription::default()
        .binding(0)
        .stride(16)
        .input_rate(vk::VertexInputRate::VERTEX)];
    let attributes = [
        vk::VertexInputAttributeDescription::default()
            .location(0)
            .binding(0)
            .format(vk::Format::R32G32_SFLOAT)
            .offset(0),
        vk::VertexInputAttributeDescription::default()
            .location(1)
            .binding(0)
            .format(vk::Format::R32G32_SFLOAT)
            .offset(8),
    ];
    let input = vk::PipelineVertexInputStateCreateInfo::default()
        .vertex_binding_descriptions(&bindings)
        .vertex_attribute_descriptions(if textured {
            &attributes
        } else {
            &attributes[..1]
        });
    let assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
        .topology(vk::PrimitiveTopology::TRIANGLE_LIST);
    let viewport = vk::PipelineViewportStateCreateInfo::default()
        .viewport_count(1)
        .scissor_count(1);
    let raster = vk::PipelineRasterizationStateCreateInfo::default()
        .polygon_mode(vk::PolygonMode::FILL)
        .cull_mode(vk::CullModeFlags::NONE)
        .front_face(vk::FrontFace::COUNTER_CLOCKWISE)
        .line_width(1.);
    let multisample = vk::PipelineMultisampleStateCreateInfo::default()
        .rasterization_samples(vk::SampleCountFlags::TYPE_1);
    let attachments = [blend.attachment()];
    let color = vk::PipelineColorBlendStateCreateInfo::default().attachments(&attachments);
    let states = [
        vk::DynamicState::VIEWPORT,
        vk::DynamicState::SCISSOR,
        vk::DynamicState::BLEND_CONSTANTS,
    ];
    let dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&states);
    let formats = [format];
    let mut rendering =
        vk::PipelineRenderingCreateInfo::default().color_attachment_formats(&formats);
    let info = [vk::GraphicsPipelineCreateInfo::default()
        .stages(&stages)
        .vertex_input_state(&input)
        .input_assembly_state(&assembly)
        .viewport_state(&viewport)
        .rasterization_state(&raster)
        .multisample_state(&multisample)
        .color_blend_state(&color)
        .dynamic_state(&dynamic)
        .layout(layout)
        .push_next(&mut rendering)];
    // SAFETY: Each shader module was created from checked Vulkan SPIR-V.
    // Pipeline/layout descriptors reflect the shader bindings. The only
    // attachment is a supported local RGBA8 color image.
    match unsafe {
        owner
            .device()
            .create_graphics_pipelines(vk::PipelineCache::null(), &info, None)
    } {
        Ok(mut pipelines) => pipelines
            .pop()
            .ok_or(VulkanError::Invalid("pipeline not returned")),
        Err((pipelines, error)) => {
            for pipeline in pipelines {
                if pipeline != vk::Pipeline::null() {
                    unsafe { owner.device().destroy_pipeline(pipeline, None) };
                }
            }
            owner.check_vk(Err(error))
        }
    }
}

pub(crate) struct DescriptorPool {
    owner: Rc<VulkanDevice>,
    handle: vk::DescriptorPool,
    draws: u32,
    textures: u32,
}
impl DescriptorPool {
    pub(crate) fn new(owner: &Rc<VulkanDevice>, draws: u32, textures: u32) -> Result<Rc<Self>> {
        let handle = owner.lease_descriptor_pool(draws, textures)?;
        Ok(Rc::new(Self {
            owner: owner.clone(),
            handle,
            draws,
            textures,
        }))
    }
    pub(crate) fn allocate(
        &self,
        layouts: &[vk::DescriptorSetLayout],
    ) -> Result<Vec<vk::DescriptorSet>> {
        if self.owner.is_poisoned() {
            return Err(VulkanError::Poisoned);
        }
        let info = vk::DescriptorSetAllocateInfo::default()
            .descriptor_pool(self.handle)
            .set_layouts(layouts);
        self.owner
            .check_vk(unsafe { self.owner.device().allocate_descriptor_sets(&info) })
    }
}
impl Drop for DescriptorPool {
    fn drop(&mut self) {
        // Production record_pass retains this exact pool before using its
        // sets in any command. VulkanSubmission destroys its retained
        // resources only after actual fence proof; an uncertain command
        // leaks/quarantines its command and resources instead. On graph
        // setup failure no command referring to the pool will be issued.
        unsafe {
            self.owner
                .recycle_descriptor_pool(self.handle, self.draws, self.textures)
        };
    }
}

#[cfg(test)]
mod descriptor_pool_tests {
    use super::*;
    use crate::render::{
        output_render_context::OutputRenderContext,
        renderer::{Color, Renderer},
        texture::PixelFormat,
        vulkan_device::{MAX_IDLE_DESCRIPTOR_POOLS, MAX_IDLE_DESCRIPTOR_SLOTS},
        vulkan_image::{VulkanTarget, VulkanTexture},
        vulkan_renderer::VulkanRenderer,
    };
    use lawn_toolkit::base::geometry::{Rect, Size};

    #[test]
    fn actual_descriptor_pool_reuse_requires_retired_owner_and_fresh_bindings() {
        let device = VulkanDevice::open_offscreen().expect("actual Vulkan software device");
        let size = Size::new(4, 3);
        let mut renderer = VulkanRenderer::new(device.clone()).unwrap();
        renderer.set_output_context(OutputRenderContext {
            logical_viewport: Rect::from(size),
            native_target_size: size,
            native_content_rect: Rect::from(size),
            ..Default::default()
        });
        let a = VulkanTarget::new(&device, size).unwrap();
        let b = VulkanTarget::new(&device, size).unwrap();
        let texture = |rgba: [u8; 4]| {
            VulkanTexture::upload(
                &device,
                size,
                &rgba.repeat(size.width as usize * size.height as usize),
                size.width * 4,
                PixelFormat::Rgba8888,
            )
            .unwrap()
        };
        let red = texture([255, 0, 0, 255]);
        let green = texture([0, 255, 0, 255]);
        let blue = texture([0, 0, 255, 255]);
        let draw =
            |renderer: &mut VulkanRenderer, target: Rc<VulkanTarget>, texture: &VulkanTexture| {
                assert!(renderer.begin_frame(target));
                renderer.clear(Color {
                    r: 0.,
                    g: 0.,
                    b: 0.,
                    a: 1.,
                });
                renderer.draw_texture(texture, Rect::from(size), 1.);
            };
        draw(&mut renderer, a.clone(), red.as_ref());
        let mut held = renderer.finish_frame().unwrap();
        assert_eq!(device.descriptor_pool_activity(), (1, 0, 0, 0));
        // Actual positive queue proof does not return the descriptor pool
        // while its exact submission still owns the live command/sets.
        held.wait_for_completion().unwrap();
        assert_eq!(device.descriptor_pool_activity(), (1, 0, 0, 0));

        draw(&mut renderer, b.clone(), green.as_ref());
        assert_eq!(
            renderer.finish_frame_readback().unwrap().pixel(2, 1),
            0xff00ff00
        );
        assert_eq!(device.descriptor_pool_activity(), (2, 0, 1, 2));
        drop(held);
        assert_eq!(device.descriptor_pool_activity(), (2, 0, 2, 4));

        // The third exact-capacity pass reuses one reset pool, but creates
        // and writes fresh descriptors for different image/uniform buffers.
        draw(&mut renderer, a, blue.as_ref());
        let pixels = renderer.finish_frame_readback().unwrap();
        assert_eq!(pixels.pixel(0, 0), 0xff0000ff);
        assert_eq!(pixels.pixel(3, 2), 0xff0000ff);
        assert_eq!(device.descriptor_pool_activity(), (2, 1, 2, 4));
        assert_eq!(
            device.queue_activity(),
            (3, 3),
            "no extra cache submission/wait"
        );

        // Idle storage is bounded across cancelled/unsubmitted graph
        // allocations, and capacities are exact, not inferred from layout.
        let small = (0..MAX_IDLE_DESCRIPTOR_POOLS + 3)
            .map(|_| DescriptorPool::new(&device, 1, 0).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(device.descriptor_pool_activity().1, 1);
        assert_eq!(
            device.descriptor_pool_activity().2,
            2,
            "live leases not cached"
        );
        drop(small);
        assert_eq!(
            device.descriptor_pool_activity().2,
            MAX_IDLE_DESCRIPTOR_POOLS
        );
        assert_eq!(
            device.descriptor_pool_activity().3,
            MAX_IDLE_DESCRIPTOR_POOLS as u32
        );

        let cap = DescriptorPool::new(
            &device,
            MAX_IDLE_DESCRIPTOR_SLOTS / 2,
            MAX_IDLE_DESCRIPTOR_SLOTS / 2,
        )
        .unwrap();
        drop(cap);
        assert_eq!(device.descriptor_pool_activity().2, 1);
        assert_eq!(
            device.descriptor_pool_activity().3,
            MAX_IDLE_DESCRIPTOR_SLOTS
        );
        assert_eq!(
            device.queue_activity(),
            (3, 3),
            "idle capacity management issues no GPU work"
        );
        // Controlled terminal invalidation, not a physical GPU-loss test.
        // Only already-reset idle handles are dropped, never unknown owners.
        device.poison();
        assert_eq!(device.descriptor_pool_activity().2, 0);
        assert_eq!(device.descriptor_pool_activity().3, 0);
        assert!(matches!(
            DescriptorPool::new(&device, 1, 1),
            Err(VulkanError::Poisoned)
        ));
    }
}
