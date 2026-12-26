// SPDX-FileCopyrightText: 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Actual Vulkan device-local renderer images and host-visible staging buffers.
//! Imported/exported DRM modifier images have a separate explicit ownership
//! contract; ordinary local images are never advertised for KMS.
#![allow(unsafe_code)]

use super::{
    texture::{PixelFormat, Texture, TextureMetadata},
    vulkan_device::{Result, VulkanCommand, VulkanDevice, VulkanError},
};
use ash::vk;
use lawn_toolkit::{
    base::geometry::Size,
    ui::bitmap::{Bitmap, Format},
};
use std::{
    any::Any,
    cell::{Cell, RefCell},
    ptr,
    rc::Rc,
};

pub(crate) const TARGET_FORMAT: vk::Format = vk::Format::R8G8B8A8_UNORM;

pub(crate) fn byte_len(size: Size) -> Result<usize> {
    let width = usize::try_from(size.width).map_err(|_| VulkanError::Invalid("image width"))?;
    let height = usize::try_from(size.height).map_err(|_| VulkanError::Invalid("image height"))?;
    width
        .checked_mul(height)
        .and_then(|n| n.checked_mul(4))
        .filter(|&n| n != 0 && n <= 256 * 1024 * 1024)
        .ok_or(VulkanError::Invalid("image byte range"))
}
pub(crate) fn extent(size: Size) -> vk::Extent3D {
    vk::Extent3D {
        width: size.width as u32,
        height: size.height as u32,
        depth: 1,
    }
}
pub(crate) fn color_range() -> vk::ImageSubresourceRange {
    vk::ImageSubresourceRange::default()
        .aspect_mask(vk::ImageAspectFlags::COLOR)
        .level_count(1)
        .layer_count(1)
}
fn color_layers() -> vk::ImageSubresourceLayers {
    vk::ImageSubresourceLayers::default()
        .aspect_mask(vk::ImageAspectFlags::COLOR)
        .layer_count(1)
}

pub(crate) struct VulkanBuffer {
    owner: Rc<VulkanDevice>,
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    size: usize,
    allocation_size: vk::DeviceSize,
    flags: vk::MemoryPropertyFlags,
}
impl VulkanBuffer {
    pub(crate) fn host(
        owner: &Rc<VulkanDevice>,
        size: usize,
        usage: vk::BufferUsageFlags,
    ) -> Result<Rc<Self>> {
        if owner.is_poisoned() {
            return Err(VulkanError::Poisoned);
        }
        if size == 0 || size > isize::MAX as usize {
            return Err(VulkanError::Invalid("buffer size"));
        }
        let device = owner.device();
        let info = vk::BufferCreateInfo::default()
            .size(size as vk::DeviceSize)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        let buffer = unsafe { device.create_buffer(&info, None) }?;
        // Partial construction is also an owner: errors free in reverse order.
        let mut result = Self {
            owner: owner.clone(),
            buffer,
            memory: vk::DeviceMemory::null(),
            size,
            allocation_size: 0,
            flags: vk::MemoryPropertyFlags::empty(),
        };
        let req = unsafe { device.get_buffer_memory_requirements(buffer) };
        let (index, flags) = owner
            .find_memory_type(
                req.memory_type_bits,
                vk::MemoryPropertyFlags::HOST_VISIBLE,
                vk::MemoryPropertyFlags::HOST_COHERENT,
            )
            .ok_or(VulkanError::Unsupported("host-visible staging memory"))?;
        let alloc = vk::MemoryAllocateInfo::default()
            .allocation_size(req.size)
            .memory_type_index(index);
        result.memory = unsafe { device.allocate_memory(&alloc, None) }?;
        result.allocation_size = req.size;
        result.flags = flags;
        unsafe { device.bind_buffer_memory(buffer, result.memory, 0) }?;
        Ok(Rc::new(result))
    }
    pub(crate) fn raw(&self) -> vk::Buffer {
        self.buffer
    }
    pub(crate) fn write(&self, bytes: &[u8]) -> Result<()> {
        if bytes.len() != self.size {
            return Err(VulkanError::Invalid("staging write length"));
        }
        let device = self.owner.device();
        // SAFETY: This private buffer is newly allocated or otherwise only
        // written before its owner submits a command referencing it. The
        // validated mapping covers size, no GPU/CPU accesses overlap.
        let mapped = unsafe {
            device.map_memory(
                self.memory,
                0,
                self.allocation_size,
                vk::MemoryMapFlags::empty(),
            )
        }?;
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), mapped.cast::<u8>(), bytes.len()) };
        let result = if self.flags.contains(vk::MemoryPropertyFlags::HOST_COHERENT) {
            Ok(())
        } else {
            let range = [vk::MappedMemoryRange::default()
                .memory(self.memory)
                .offset(0)
                .size(vk::WHOLE_SIZE)];
            unsafe { device.flush_mapped_memory_ranges(&range) }.map_err(VulkanError::from)
        };
        unsafe { device.unmap_memory(self.memory) };
        result
    }
    /// # Safety
    /// A real completion proof covers every prior device write to this
    /// buffer, and the caller will not submit another write during the map.
    pub(crate) unsafe fn read_after_proof(&self) -> Result<Vec<u8>> {
        let device = self.owner.device();
        let mapped = unsafe {
            device.map_memory(
                self.memory,
                0,
                self.allocation_size,
                vk::MemoryMapFlags::empty(),
            )
        }?;
        let result = (|| {
            if !self.flags.contains(vk::MemoryPropertyFlags::HOST_COHERENT) {
                let ranges = [vk::MappedMemoryRange::default()
                    .memory(self.memory)
                    .offset(0)
                    .size(vk::WHOLE_SIZE)];
                unsafe { device.invalidate_mapped_memory_ranges(&ranges) }?;
            }
            let mut bytes = vec![0; self.size];
            unsafe {
                ptr::copy_nonoverlapping(mapped.cast::<u8>(), bytes.as_mut_ptr(), bytes.len())
            };
            Ok(bytes)
        })();
        unsafe { device.unmap_memory(self.memory) };
        result
    }
}
impl Drop for VulkanBuffer {
    fn drop(&mut self) {
        unsafe {
            self.owner.device().destroy_buffer(self.buffer, None);
            if self.memory != vk::DeviceMemory::null() {
                self.owner.device().free_memory(self.memory, None);
            }
        }
    }
}

/// A renderer-local optimal tiling image. Layout tracks the last **accepted
/// submission's** final layout (queue ordering handles subsequent use). Never
/// update it while recording abandoned commands.
pub(crate) struct VulkanImage {
    owner: Rc<VulkanDevice>,
    image: vk::Image,
    memory: vk::DeviceMemory,
    view: vk::ImageView,
    size: Size,
    layout: Cell<vk::ImageLayout>,
}
impl VulkanImage {
    pub(crate) fn new(
        owner: &Rc<VulkanDevice>,
        size: Size,
        usage: vk::ImageUsageFlags,
    ) -> Result<Rc<Self>> {
        if owner.is_poisoned() {
            return Err(VulkanError::Poisoned);
        }
        byte_len(size)?;
        let limits = owner.physical().limits();
        if size.width as u32 > limits.max_image_dimension2_d
            || size.height as u32 > limits.max_image_dimension2_d
        {
            return Err(VulkanError::Unsupported(
                "image extent exceeds Vulkan limits",
            ));
        }
        let properties = unsafe {
            owner
                .instance()
                .get_physical_device_format_properties(owner.physical_handle(), TARGET_FORMAT)
        };
        let mut required = vk::FormatFeatureFlags::empty();
        if usage.contains(vk::ImageUsageFlags::SAMPLED) {
            required |= vk::FormatFeatureFlags::SAMPLED_IMAGE
                | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR;
        }
        if usage.contains(vk::ImageUsageFlags::COLOR_ATTACHMENT) {
            required |= vk::FormatFeatureFlags::COLOR_ATTACHMENT
                | vk::FormatFeatureFlags::COLOR_ATTACHMENT_BLEND;
        }
        if usage.contains(vk::ImageUsageFlags::TRANSFER_SRC) {
            required |= vk::FormatFeatureFlags::TRANSFER_SRC;
        }
        if usage.contains(vk::ImageUsageFlags::TRANSFER_DST) {
            required |= vk::FormatFeatureFlags::TRANSFER_DST;
        }
        if !properties.optimal_tiling_features.contains(required) {
            return Err(VulkanError::Unsupported(
                "required RGBA8 optimal image format features",
            ));
        }
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(TARGET_FORMAT)
            .extent(extent(size))
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        let device = owner.device();
        let image = unsafe { device.create_image(&info, None) }?;
        let mut result = Self {
            owner: owner.clone(),
            image,
            memory: vk::DeviceMemory::null(),
            view: vk::ImageView::null(),
            size,
            layout: Cell::new(vk::ImageLayout::UNDEFINED),
        };
        let req = unsafe { device.get_image_memory_requirements(image) };
        let (index, _) = owner
            .find_memory_type(
                req.memory_type_bits,
                vk::MemoryPropertyFlags::DEVICE_LOCAL,
                vk::MemoryPropertyFlags::DEVICE_LOCAL,
            )
            .ok_or(VulkanError::Unsupported("device-local image memory"))?;
        let allocate = vk::MemoryAllocateInfo::default()
            .allocation_size(req.size)
            .memory_type_index(index);
        result.memory = unsafe { device.allocate_memory(&allocate, None) }?;
        unsafe { device.bind_image_memory(image, result.memory, 0) }?;
        let view_info = vk::ImageViewCreateInfo::default()
            .image(image)
            .view_type(vk::ImageViewType::TYPE_2D)
            .format(TARGET_FORMAT)
            .subresource_range(color_range());
        result.view = unsafe { device.create_image_view(&view_info, None) }?;
        Ok(Rc::new(result))
    }
    pub(crate) fn raw(&self) -> vk::Image {
        self.image
    }
    pub(crate) fn view(&self) -> vk::ImageView {
        self.view
    }
    pub(crate) fn size(&self) -> Size {
        self.size
    }
    pub(crate) fn layout(&self) -> vk::ImageLayout {
        self.layout.get()
    }
    pub(crate) fn set_submitted_layout(&self, layout: vk::ImageLayout) {
        self.layout.set(layout);
    }
    pub(crate) fn belongs_to(&self, owner: &Rc<VulkanDevice>) -> bool {
        Rc::ptr_eq(&self.owner, owner)
    }
}
impl Drop for VulkanImage {
    fn drop(&mut self) {
        unsafe {
            if self.view != vk::ImageView::null() {
                self.owner.device().destroy_image_view(self.view, None);
            }
            self.owner.device().destroy_image(self.image, None);
            if self.memory != vk::DeviceMemory::null() {
                self.owner.device().free_memory(self.memory, None);
            }
        }
    }
}

pub(crate) struct LocalImageBarrier {
    pub old: vk::ImageLayout,
    pub new: vk::ImageLayout,
    pub src_stage: vk::PipelineStageFlags2,
    pub src_access: vk::AccessFlags2,
    pub dst_stage: vk::PipelineStageFlags2,
    pub dst_access: vk::AccessFlags2,
}
/// # Safety
/// Caller records on this image's device/queue, specifies the preceding
/// layout and access correctly and retains the image through the submission.
pub(crate) unsafe fn transition_image(
    owner: &VulkanDevice,
    command: &VulkanCommand,
    image: &VulkanImage,
    barrier: LocalImageBarrier,
) {
    let image_barriers = [vk::ImageMemoryBarrier2::default()
        .src_stage_mask(barrier.src_stage)
        .src_access_mask(barrier.src_access)
        .dst_stage_mask(barrier.dst_stage)
        .dst_access_mask(barrier.dst_access)
        .old_layout(barrier.old)
        .new_layout(barrier.new)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .image(image.raw())
        .subresource_range(color_range())];
    let dep = vk::DependencyInfo::default().image_memory_barriers(&image_barriers);
    unsafe { owner.device().cmd_pipeline_barrier2(command.handle(), &dep) };
}
/// # Safety
/// Image is in TRANSFER_SRC_OPTIMAL, buffer is fresh transfer-destination
/// storage of size byte_len(image), both on the command's device/queue.
pub(crate) unsafe fn record_readback(
    owner: &VulkanDevice,
    command: &VulkanCommand,
    image: &VulkanImage,
    buffer: &VulkanBuffer,
) {
    let regions = [vk::BufferImageCopy::default()
        .image_subresource(color_layers())
        .image_extent(extent(image.size))];
    unsafe {
        owner.device().cmd_copy_image_to_buffer(
            command.handle(),
            image.raw(),
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            buffer.raw(),
            &regions,
        )
    };
    let barriers = [vk::BufferMemoryBarrier2::default()
        .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
        .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
        .dst_stage_mask(vk::PipelineStageFlags2::HOST)
        .dst_access_mask(vk::AccessFlags2::HOST_READ)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .buffer(buffer.raw())
        .offset(0)
        .size(vk::WHOLE_SIZE)];
    let dependency = vk::DependencyInfo::default().buffer_memory_barriers(&barriers);
    unsafe {
        owner
            .device()
            .cmd_pipeline_barrier2(command.handle(), &dependency)
    };
}

/// Explicit renderer-local target. No DMA-BUF export or KMS route is
/// implied. A submitted frame owns/retains it through actual GPU proof.
pub struct VulkanTarget {
    pub(crate) image: Rc<VulkanImage>,
    pub(crate) busy: Cell<bool>,
}
impl VulkanTarget {
    pub fn new(owner: &Rc<VulkanDevice>, size: Size) -> Result<Rc<Self>> {
        let image = VulkanImage::new(
            owner,
            size,
            vk::ImageUsageFlags::COLOR_ATTACHMENT
                | vk::ImageUsageFlags::TRANSFER_SRC
                | vk::ImageUsageFlags::TRANSFER_DST
                | vk::ImageUsageFlags::SAMPLED,
        )?;
        Ok(Rc::new(Self {
            image,
            busy: Cell::new(false),
        }))
    }
    pub fn size(&self) -> Size {
        self.image.size()
    }
    pub fn busy(&self) -> bool {
        self.busy.get()
    }
}

/// Upload source byte ordering into a canonical RGBA8888 Vulkan image.
/// Input alpha is already premultiplied. RGBX ignores the source padding.
pub(crate) fn rgba_pixels(
    size: Size,
    pixels: &[u8],
    stride: i32,
    format: PixelFormat,
) -> Result<Vec<u8>> {
    let bytes = byte_len(size)?;
    if format == PixelFormat::Xrgb2101010 {
        return Err(VulkanError::Unsupported("10-bit texture conversion"));
    }
    let row_bytes = size.width as usize * 4;
    let stride = usize::try_from(stride).map_err(|_| VulkanError::Invalid("pixel stride"))?;
    let rows = size.height as usize;
    let required = (rows - 1)
        .checked_mul(stride)
        .and_then(|n| n.checked_add(row_bytes))
        .ok_or(VulkanError::Invalid("pixel byte range"))?;
    if stride < row_bytes || pixels.len() < required {
        return Err(VulkanError::Invalid("pixel stride or length"));
    }
    let mut rgba = Vec::with_capacity(bytes);
    for row in 0..rows {
        for pixel in pixels[row * stride..row * stride + row_bytes].chunks_exact(4) {
            let (r, b) = if format.is_bgr() {
                (pixel[2], pixel[0])
            } else {
                (pixel[0], pixel[2])
            };
            rgba.extend_from_slice(&[
                r,
                pixel[1],
                b,
                if format.has_alpha() { pixel[3] } else { 255 },
            ]);
        }
    }
    Ok(rgba)
}

pub(crate) struct VulkanTexture {
    // A recorded draw snapshots an Rc to the actual image version. Texture
    // updates before frame submission must not change that earlier draw.
    image: RefCell<Rc<VulkanImage>>,
    format: PixelFormat,
    metadata: TextureMetadata,
}
impl VulkanTexture {
    pub(crate) fn upload(
        owner: &Rc<VulkanDevice>,
        size: Size,
        pixels: &[u8],
        stride: i32,
        format: PixelFormat,
    ) -> Result<Box<Self>> {
        let rgba = rgba_pixels(size, pixels, stride, format)?;
        let image = VulkanImage::new(
            owner,
            size,
            vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST,
        )?;
        upload_rgba(owner, &image, &rgba)?;
        let texture = Box::new(Self {
            image: RefCell::new(image),
            format,
            metadata: Default::default(),
        });
        texture.metadata().content_opaque.set(!format.has_alpha());
        Ok(texture)
    }
    pub(crate) fn replace(
        &self,
        owner: &Rc<VulkanDevice>,
        pixels: &[u8],
        stride: i32,
        format: PixelFormat,
    ) -> Result<()> {
        let current = self.image.borrow();
        if format != self.format || !current.belongs_to(owner) {
            return Err(VulkanError::Invalid("texture owner or format"));
        }
        let rgba = rgba_pixels(current.size(), pixels, stride, format)?;
        if Rc::strong_count(&current) > 1 {
            // A previously recorded or submitted draw owns this exact
            // version. Allocate a new compatible image and publish it only
            // after its own transfer proof; old draws keep old pixels.
            let replacement = VulkanImage::new(
                owner,
                current.size(),
                vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST,
            )?;
            upload_rgba(owner, &replacement, &rgba)?;
            drop(current);
            self.image.replace(replacement);
            Ok(())
        } else {
            upload_rgba(owner, &current, &rgba)
        }
    }
    pub(crate) fn image(&self) -> Rc<VulkanImage> {
        self.image.borrow().clone()
    }
}
impl Texture for VulkanTexture {
    fn metadata(&self) -> &TextureMetadata {
        &self.metadata
    }
    fn size(&self) -> Size {
        self.image.borrow().size()
    }
    fn format(&self) -> PixelFormat {
        self.format
    }
}
fn upload_rgba(owner: &Rc<VulkanDevice>, image: &Rc<VulkanImage>, pixels: &[u8]) -> Result<()> {
    let staging = VulkanBuffer::host(owner, pixels.len(), vk::BufferUsageFlags::TRANSFER_SRC)?;
    staging.write(pixels)?;
    let command = owner.command()?;
    let old = image.layout();
    let (src_stage, src_access) = match old {
        vk::ImageLayout::UNDEFINED => (vk::PipelineStageFlags2::NONE, vk::AccessFlags2::NONE),
        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL => (
            vk::PipelineStageFlags2::FRAGMENT_SHADER,
            vk::AccessFlags2::SHADER_SAMPLED_READ,
        ),
        _ => return Err(VulkanError::Invalid("unexpected local texture layout")),
    };
    // SAFETY: The private image and staging buffer are on this device.
    // Queue ordering plus the barriers cover previous samples before an
    // in-place upload and all subsequent shader reads. Both are retained.
    unsafe {
        transition_image(
            owner,
            &command,
            image,
            LocalImageBarrier {
                old,
                new: vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                src_stage,
                src_access,
                dst_stage: vk::PipelineStageFlags2::TRANSFER,
                dst_access: vk::AccessFlags2::TRANSFER_WRITE,
            },
        );
        let regions = [vk::BufferImageCopy::default()
            .image_subresource(color_layers())
            .image_extent(extent(image.size()))];
        owner.device().cmd_copy_buffer_to_image(
            command.handle(),
            staging.raw(),
            image.raw(),
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            &regions,
        );
        transition_image(
            owner,
            &command,
            image,
            LocalImageBarrier {
                old: vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                new: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                src_stage: vk::PipelineStageFlags2::TRANSFER,
                src_access: vk::AccessFlags2::TRANSFER_WRITE,
                dst_stage: vk::PipelineStageFlags2::FRAGMENT_SHADER,
                dst_access: vk::AccessFlags2::SHADER_SAMPLED_READ,
            },
        );
    }
    let retained: Vec<Rc<dyn Any>> = vec![staging, image.clone()];
    let mut submitted = command.submit(retained)?;
    image.set_submitted_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
    // This synchronous staging upload is the initial qualification path.
    // Production will stage uploads in the transactional frame submission
    // instead of waiting one fence for each dirty texture.
    submitted.wait_for_proof()
}
pub(crate) fn bitmap_from_rgba(size: Size, pixels: &[u8]) -> Bitmap<'static> {
    Bitmap::copy_of(
        pixels,
        size.width,
        size.height,
        size.width as usize * 4,
        Format::Rgba8888Premultiplied,
    )
}
