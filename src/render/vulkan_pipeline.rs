// SPDX-FileCopyrightText: 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Actual SDR dynamic-rendering graphics pipelines using the source-derived,
//! offline-compiled SPIR-V. Each object is retained by its real submission.
#![allow(unsafe_code)]
use super::{
    vulkan_device::{Result, VulkanDevice, VulkanError},
    vulkan_image::TARGET_FORMAT,
    vulkan_shaders as shader,
};
use ash::vk;
use std::rc::Rc;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Blend {
    Copy,
    SourceOver,
    /// Source opaque fade uses RGB CONSTANT_COLOR/ZERO, alpha ONE/ZERO.
    Darken,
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
    color_layout: vk::PipelineLayout,
    texture_layout: vk::PipelineLayout,
    color_copy: vk::Pipeline,
    color_blend: vk::Pipeline,
    texture_copy: vk::Pipeline,
    texture_blend: vk::Pipeline,
    texture_darken: vk::Pipeline,
    sampler: vk::Sampler,
}
impl Pipelines {
    pub(crate) fn new(owner: &Rc<VulkanDevice>) -> Result<Rc<Self>> {
        if owner.physical().limits().max_uniform_buffer_range < shader::DRAW_UNIFORM_SIZE as u32 {
            return Err(VulkanError::Unsupported("shader uniform block size"));
        }
        let mut result = Self {
            owner: owner.clone(),
            color_desc: vk::DescriptorSetLayout::null(),
            texture_desc: vk::DescriptorSetLayout::null(),
            color_layout: vk::PipelineLayout::null(),
            texture_layout: vk::PipelineLayout::null(),
            color_copy: vk::Pipeline::null(),
            color_blend: vk::Pipeline::null(),
            texture_copy: vk::Pipeline::null(),
            texture_blend: vk::Pipeline::null(),
            texture_darken: vk::Pipeline::null(),
            sampler: vk::Sampler::null(),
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
        result.color_desc = unsafe {
            device.create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&color),
                None,
            )
        }?;
        result.texture_desc = unsafe {
            device.create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&textures),
                None,
            )
        }?;
        let color = [result.color_desc];
        let textures = [result.texture_desc];
        result.color_layout = unsafe {
            device.create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default().set_layouts(&color),
                None,
            )
        }?;
        result.texture_layout = unsafe {
            device.create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default().set_layouts(&textures),
                None,
            )
        }?;
        let sampler_info = vk::SamplerCreateInfo::default()
            .mag_filter(vk::Filter::LINEAR)
            .min_filter(vk::Filter::LINEAR)
            .mipmap_mode(vk::SamplerMipmapMode::NEAREST)
            .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
            .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
            .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
            .min_lod(0.)
            .max_lod(0.);
        result.sampler = unsafe { device.create_sampler(&sampler_info, None) }?;
        let color_vertex = Module::new(owner, shader::COLOR_VERTEX)?;
        let color_fragment = Module::new(owner, shader::COLOR_FRAGMENT)?;
        let texture_vertex = Module::new(owner, shader::TEXTURE_VERTEX)?;
        let texture_fragment = Module::new(owner, shader::TEXTURE_FRAGMENT)?;
        result.color_copy = create_pipeline(
            owner,
            result.color_layout,
            &color_vertex,
            &color_fragment,
            false,
            Blend::Copy,
        )?;
        result.color_blend = create_pipeline(
            owner,
            result.color_layout,
            &color_vertex,
            &color_fragment,
            false,
            Blend::SourceOver,
        )?;
        result.texture_copy = create_pipeline(
            owner,
            result.texture_layout,
            &texture_vertex,
            &texture_fragment,
            true,
            Blend::Copy,
        )?;
        result.texture_blend = create_pipeline(
            owner,
            result.texture_layout,
            &texture_vertex,
            &texture_fragment,
            true,
            Blend::SourceOver,
        )?;
        result.texture_darken = create_pipeline(
            owner,
            result.texture_layout,
            &texture_vertex,
            &texture_fragment,
            true,
            Blend::Darken,
        )?;
        Ok(Rc::new(result))
    }
    pub(crate) fn pipeline(&self, textured: bool, blend: Blend) -> Pipeline {
        if textured {
            let handle = match blend {
                Blend::Copy => self.texture_copy,
                Blend::SourceOver => self.texture_blend,
                Blend::Darken => self.texture_darken,
            };
            Pipeline {
                handle,
                layout: self.texture_layout,
                descriptors: self.texture_desc,
            }
        } else {
            let handle = match blend {
                Blend::Copy => self.color_copy,
                // The source only darkens opaque textures, not color fills.
                Blend::SourceOver | Blend::Darken => self.color_blend,
            };
            Pipeline {
                handle,
                layout: self.color_layout,
                descriptors: self.color_desc,
            }
        }
    }
    pub(crate) fn sampler(&self) -> vk::Sampler {
        self.sampler
    }
}
impl Drop for Pipelines {
    fn drop(&mut self) {
        let device = self.owner.device();
        unsafe {
            for pipeline in [
                self.color_copy,
                self.color_blend,
                self.texture_copy,
                self.texture_blend,
                self.texture_darken,
            ] {
                if pipeline != vk::Pipeline::null() {
                    device.destroy_pipeline(pipeline, None);
                }
            }
            if self.sampler != vk::Sampler::null() {
                device.destroy_sampler(self.sampler, None);
            }
            for layout in [self.color_layout, self.texture_layout] {
                if layout != vk::PipelineLayout::null() {
                    device.destroy_pipeline_layout(layout, None);
                }
            }
            for descriptors in [self.color_desc, self.texture_desc] {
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
        let handle = unsafe { owner.device().create_shader_module(&info, None) }?;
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
    let formats = [TARGET_FORMAT];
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
            Err(error.into())
        }
    }
}

pub(crate) struct DescriptorPool {
    owner: Rc<VulkanDevice>,
    handle: vk::DescriptorPool,
}
impl DescriptorPool {
    pub(crate) fn new(owner: &Rc<VulkanDevice>, draws: u32, textures: u32) -> Result<Rc<Self>> {
        if draws == 0 {
            return Err(VulkanError::Invalid("no descriptors"));
        }
        let mut sizes = vec![
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::UNIFORM_BUFFER)
                .descriptor_count(draws),
        ];
        if textures > 0 {
            sizes.push(
                vk::DescriptorPoolSize::default()
                    .ty(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .descriptor_count(textures),
            );
        }
        let info = vk::DescriptorPoolCreateInfo::default()
            .max_sets(draws)
            .pool_sizes(&sizes);
        let handle = unsafe { owner.device().create_descriptor_pool(&info, None) }?;
        Ok(Rc::new(Self {
            owner: owner.clone(),
            handle,
        }))
    }
    pub(crate) fn allocate(
        &self,
        layouts: &[vk::DescriptorSetLayout],
    ) -> Result<Vec<vk::DescriptorSet>> {
        let info = vk::DescriptorSetAllocateInfo::default()
            .descriptor_pool(self.handle)
            .set_layouts(layouts);
        Ok(unsafe { self.owner.device().allocate_descriptor_sets(&info) }?)
    }
}
impl Drop for DescriptorPool {
    fn drop(&mut self) {
        unsafe {
            self.owner
                .device()
                .destroy_descriptor_pool(self.handle, None)
        };
    }
}
