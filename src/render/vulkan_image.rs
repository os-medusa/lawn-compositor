//! Actual Vulkan device-local renderer images and host-visible staging buffers.
//! Imported/exported DRM modifier images have a separate explicit ownership
//! contract; ordinary local images are never advertised for KMS.
#![allow(unsafe_code)]

use super::{
    texture::{PixelFormat, Texture, TextureMetadata},
    vulkan_device::{PendingUploadCharge, Result, VulkanCommand, VulkanDevice, VulkanError},
};
use ash::vk;
use lawn_toolkit::{
    base::{
        geometry::{Rect, RectF, Size},
        region::Region,
    },
    ui::bitmap::{Bitmap, Format},
};
use std::{
    any::Any,
    cell::{Cell, RefCell},
    collections::HashSet,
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
/// Original GL mip geometry: floor halve each odd dimension, clamp to one.
pub(crate) fn mip_levels(size: Size) -> Result<Vec<Size>> {
    byte_len(size)?;
    let mut size = size;
    let mut levels = vec![size];
    while size.width > 1 || size.height > 1 {
        size = Size::new((size.width / 2).max(1), (size.height / 2).max(1));
        levels.push(size);
    }
    Ok(levels)
}
pub(crate) fn mip_chain_bytes(size: Size) -> Result<usize> {
    mip_levels(size)?
        .into_iter()
        .try_fold(0usize, |sum, level| {
            sum.checked_add(byte_len(level)?)
                .ok_or(VulkanError::Invalid("mip image byte range"))
        })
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
    #[cfg(test)]
    usage: vk::BufferUsageFlags,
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
        let buffer = owner.check_vk(unsafe { device.create_buffer(&info, None) })?;
        // Partial construction is also an owner: errors free in reverse order.
        let mut result = Self {
            owner: owner.clone(),
            buffer,
            memory: vk::DeviceMemory::null(),
            size,
            allocation_size: 0,
            flags: vk::MemoryPropertyFlags::empty(),
            #[cfg(test)]
            usage,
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
        result.memory = owner.check_vk(unsafe { device.allocate_memory(&alloc, None) })?;
        result.allocation_size = req.size;
        result.flags = flags;
        owner.check_vk(unsafe { device.bind_buffer_memory(buffer, result.memory, 0) })?;
        Ok(Rc::new(result))
    }
    #[cfg(test)]
    pub(crate) fn usage(&self) -> vk::BufferUsageFlags {
        self.usage
    }
    #[cfg(test)]
    pub(crate) fn byte_size(&self) -> usize {
        self.size
    }
    pub(crate) fn raw(&self) -> vk::Buffer {
        self.buffer
    }
    pub(crate) fn write(&self, bytes: &[u8]) -> Result<()> {
        self.write_parts(&[bytes])
    }
    /// Pack immutable CPU upload versions into one mapped transfer buffer,
    /// without building a second contiguous CPU copy of the batch.
    pub(crate) fn write_parts(&self, parts: &[&[u8]]) -> Result<()> {
        if self.owner.is_poisoned() {
            return Err(VulkanError::Poisoned);
        }
        let length = parts
            .iter()
            .try_fold(0usize, |size, bytes| size.checked_add(bytes.len()));
        if length != Some(self.size) {
            return Err(VulkanError::Invalid("staging write length"));
        }
        let device = self.owner.device();
        // SAFETY: This private buffer is newly allocated or otherwise only
        // written before its owner submits a command referencing it. The
        // validated mapping covers size, no GPU/CPU accesses overlap.
        let mapped = self.owner.check_vk(unsafe {
            device.map_memory(
                self.memory,
                0,
                self.allocation_size,
                vk::MemoryMapFlags::empty(),
            )
        })?;
        let mut offset = 0;
        for bytes in parts {
            unsafe {
                ptr::copy_nonoverlapping(
                    bytes.as_ptr(),
                    mapped.cast::<u8>().add(offset),
                    bytes.len(),
                )
            };
            offset += bytes.len();
        }
        let result = if self.flags.contains(vk::MemoryPropertyFlags::HOST_COHERENT) {
            Ok(())
        } else {
            let range = [vk::MappedMemoryRange::default()
                .memory(self.memory)
                .offset(0)
                .size(vk::WHOLE_SIZE)];
            self.owner
                .check_vk(unsafe { device.flush_mapped_memory_ranges(&range) })
        };
        unsafe { device.unmap_memory(self.memory) };
        result
    }
    /// # Safety
    /// A real completion proof covers every prior device write to this
    /// buffer, and the caller will not submit another write during the map.
    pub(crate) unsafe fn read_after_proof(&self) -> Result<Vec<u8>> {
        if self.owner.is_poisoned() {
            return Err(VulkanError::Poisoned);
        }
        let device = self.owner.device();
        let mapped = self.owner.check_vk(unsafe {
            device.map_memory(
                self.memory,
                0,
                self.allocation_size,
                vk::MemoryMapFlags::empty(),
            )
        })?;
        let result = (|| {
            if !self.flags.contains(vk::MemoryPropertyFlags::HOST_COHERENT) {
                let ranges = [vk::MappedMemoryRange::default()
                    .memory(self.memory)
                    .offset(0)
                    .size(vk::WHOLE_SIZE)];
                self.owner
                    .check_vk(unsafe { device.invalidate_mapped_memory_ranges(&ranges) })?;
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

/// Canonical RGBA bytes for disjoint, clipped texture-coordinate rectangles.
/// The packed offsets are implicit (each rectangle's rows are tightly packed).
struct UploadPixels {
    rects: Vec<Rect>,
    pixels: Vec<u8>,
}
fn rect_bytes(rect: Rect) -> usize {
    // Every rectangle here is validated inside a byte_len-limited image.
    rect.width() as usize * rect.height() as usize * 4
}
fn clipped_upload_rects(size: Size, damage: &Region) -> Vec<Rect> {
    damage
        .intersected(&Region::from(Rect::from(size)))
        .rects()
        .to_vec()
}
impl UploadPixels {
    fn full(size: Size, pixels: Vec<u8>) -> Self {
        Self {
            rects: vec![Rect::from(size)],
            pixels,
        }
    }
    fn is_full(&self, size: Size) -> bool {
        // Disjoint clipped rectangles may cover the image without being one
        // rectangle. No old storage is needed if every pixel is supplied.
        byte_len(size).is_ok_and(|bytes| bytes == self.pixels.len())
    }
    fn packed_full(&self, size: Size) -> bool {
        self.rects.as_slice() == [Rect::from(size)]
    }
    fn copies(&self, base_offset: vk::DeviceSize) -> Vec<vk::BufferImageCopy> {
        let mut offset = base_offset;
        self.rects
            .iter()
            .map(|&rect| {
                let copy = vk::BufferImageCopy::default()
                    .buffer_offset(offset)
                    .image_subresource(color_layers())
                    .image_offset(vk::Offset3D {
                        x: rect.x(),
                        y: rect.y(),
                        z: 0,
                    })
                    .image_extent(extent(rect.size()));
                offset += rect_bytes(rect) as vk::DeviceSize;
                copy
            })
            .collect()
    }
    /// Update a still unobserved full staging allocation without growing its
    /// CPU charge, including multiple partial client commits before a draw.
    fn patch_full(&mut self, size: Size, patch: &Self) {
        debug_assert!(self.packed_full(size));
        let image_stride = size.width as usize * 4;
        let mut offset = 0;
        for &rect in &patch.rects {
            let width = rect.width() as usize * 4;
            for y in rect.y()..rect.bottom() {
                let dst = y as usize * image_stride + rect.x() as usize * 4;
                self.pixels[dst..dst + width]
                    .copy_from_slice(&patch.pixels[offset..offset + width]);
                offset += width;
            }
        }
    }
    /// Keep only the old sparse bytes not superseded by the newer damage.
    /// Recording uses disjoint rectangles, so Vulkan copy regions have no
    /// unordered overlapping destinations.
    fn merged_len(&self, patch: &Self) -> usize {
        let overlap =
            Region::from_rects(&self.rects).intersected(&Region::from_rects(&patch.rects));
        self.pixels.len() + patch.pixels.len()
            - overlap
                .rects()
                .iter()
                .map(|&rect| rect_bytes(rect))
                .sum::<usize>()
    }
    fn merged(&self, patch: &Self, len: usize) -> Self {
        let changed = Region::from_rects(&patch.rects);
        let mut rects = vec![];
        let mut pixels = Vec::with_capacity(len);
        let mut offset = 0;
        for &old in &self.rects {
            let old_stride = old.width() as usize * 4;
            for &remaining in Region::from(old).subtracted(&changed).rects() {
                let width = remaining.width() as usize * 4;
                for y in remaining.y()..remaining.bottom() {
                    let src = offset
                        + (y - old.y()) as usize * old_stride
                        + (remaining.x() - old.x()) as usize * 4;
                    pixels.extend_from_slice(&self.pixels[src..src + width]);
                }
                rects.push(remaining);
            }
            offset += rect_bytes(old);
        }
        pixels.extend_from_slice(&patch.pixels);
        rects.extend_from_slice(&patch.rects);
        assert_eq!(pixels.len(), len, "exact disjoint pending upload bytes");
        Self { rects, pixels }
    }
}
struct PendingUpload {
    patch: UploadPixels,
    // Shared older immutable version, only for a partial update into a NEW
    // image. The root upload records its pending producer before the copy.
    base: Option<Rc<VulkanImage>>,
    // A charge belongs to the immutable CPU version itself, independent of
    // how many graph/image owners retain it. None is allowed only inside
    // stage_new_image's local synchronous pressure fallback, never a
    // CPU-staged texture published to a wrapper.
    charge: Option<PendingUploadCharge>,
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
    format: vk::Format,
    usage: vk::ImageUsageFlags,
    levels: u32,
    allocation_bytes: u64,
    // Permanent provenance of an internal disposable Gaussian intermediate.
    // A previous accepted layout is never permission to sample its old pixels.
    private_blur_scratch: bool,
    layout: Cell<vk::ImageLayout>,
    // CPU-side immutable RGBA version. It is independent of any output or
    // unsubmitted command. Only a positively accepted same-queue upload
    // consumes it, after the command has retained its own staging storage.
    pending_upload: RefCell<Option<Rc<PendingUpload>>>,
}
impl VulkanImage {
    pub(crate) fn new(
        owner: &Rc<VulkanDevice>,
        size: Size,
        usage: vk::ImageUsageFlags,
    ) -> Result<Rc<Self>> {
        Self::with_format(owner, size, usage, TARGET_FORMAT)
    }
    pub(crate) fn with_format(
        owner: &Rc<VulkanDevice>,
        size: Size,
        usage: vk::ImageUsageFlags,
        format: vk::Format,
    ) -> Result<Rc<Self>> {
        Self::create(owner, size, usage, format, false, 1)
    }
    /// Private GPU-only parent-prefix capture. The source native XRGB
    /// attachment has no meaningful alpha channel; sample its captured RGB
    /// with an alpha-one component mapping, like the source RGB FBO.
    pub(crate) fn sampled_capture(
        owner: &Rc<VulkanDevice>,
        size: Size,
        opaque: bool,
    ) -> Result<Rc<Self>> {
        Self::create(
            owner,
            size,
            vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST,
            TARGET_FORMAT,
            opaque,
            1,
        )
    }
    /// Distinct immutable mip version of a local rendered SDR image. No
    /// output/sampled foreign usage and no storage alias with the base image.
    pub(crate) fn mip_chain(owner: &Rc<VulkanDevice>, base: &VulkanImage) -> Result<Rc<Self>> {
        if !base.belongs_to(owner)
            || !base.usage.contains(vk::ImageUsageFlags::TRANSFER_SRC)
            || base.levels != 1
        {
            return Err(VulkanError::Unsupported("local mip source usage"));
        }
        let levels = mip_levels(base.size)?.len() as u32;
        if levels < 2 {
            return Err(VulkanError::Unsupported("single-level mip source"));
        }
        Self::create(
            owner,
            base.size,
            vk::ImageUsageFlags::SAMPLED
                | vk::ImageUsageFlags::TRANSFER_SRC
                | vk::ImageUsageFlags::TRANSFER_DST,
            base.format,
            false,
            levels,
        )
    }
    fn create(
        owner: &Rc<VulkanDevice>,
        size: Size,
        usage: vk::ImageUsageFlags,
        format: vk::Format,
        opaque_sample: bool,
        levels: u32,
    ) -> Result<Rc<Self>> {
        if owner.is_poisoned() {
            return Err(VulkanError::Poisoned);
        }
        if !matches!(
            format,
            vk::Format::R8G8B8A8_UNORM | vk::Format::B8G8R8A8_UNORM
        ) {
            return Err(VulkanError::Unsupported("SDR image format"));
        }
        byte_len(size)?;
        if levels == 0 || (levels > 1 && levels > mip_levels(size)?.len() as u32) {
            return Err(VulkanError::Invalid("image mip level count"));
        }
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
                .get_physical_device_format_properties(owner.physical_handle(), format)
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
        if levels > 1 {
            // glGenerateMipmap fallback is linear base sampling if the actual
            // selected local format cannot support a linear blit chain.
            required |= vk::FormatFeatureFlags::BLIT_SRC
                | vk::FormatFeatureFlags::BLIT_DST
                | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR;
            let image_properties = owner.check_vk(unsafe {
                owner
                    .instance()
                    .get_physical_device_image_format_properties(
                        owner.physical_handle(),
                        format,
                        vk::ImageType::TYPE_2D,
                        vk::ImageTiling::OPTIMAL,
                        usage,
                        vk::ImageCreateFlags::empty(),
                    )
            })?;
            if image_properties.max_mip_levels < levels
                || image_properties.max_extent.width < size.width as u32
                || image_properties.max_extent.height < size.height as u32
            {
                return Err(VulkanError::Unsupported("optimal mip image extent/levels"));
            }
        }
        if !properties.optimal_tiling_features.contains(required) {
            return Err(VulkanError::Unsupported(
                "required SDR optimal image format features",
            ));
        }
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(format)
            .extent(extent(size))
            .mip_levels(levels)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        let device = owner.device();
        let image = owner.check_vk(unsafe { device.create_image(&info, None) })?;
        let mut result = Self {
            owner: owner.clone(),
            image,
            memory: vk::DeviceMemory::null(),
            view: vk::ImageView::null(),
            size,
            format,
            usage,
            levels,
            allocation_bytes: 0,
            private_blur_scratch: false,
            layout: Cell::new(vk::ImageLayout::UNDEFINED),
            pending_upload: RefCell::default(),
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
        result.memory = owner.check_vk(unsafe { device.allocate_memory(&allocate, None) })?;
        result.allocation_bytes = req.size;
        owner.check_vk(unsafe { device.bind_image_memory(image, result.memory, 0) })?;
        let mut components = vk::ComponentMapping::default();
        if opaque_sample {
            components.a = vk::ComponentSwizzle::ONE;
        }
        let view_info = vk::ImageViewCreateInfo::default()
            .image(image)
            .view_type(vk::ImageViewType::TYPE_2D)
            .format(format)
            .components(components)
            .subresource_range(color_range().level_count(levels));
        result.view = owner.check_vk(unsafe { device.create_image_view(&view_info, None) })?;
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
    pub(crate) fn format(&self) -> vk::Format {
        self.format
    }
    pub(crate) fn levels(&self) -> u32 {
        self.levels
    }
    pub(crate) fn usage(&self) -> vk::ImageUsageFlags {
        self.usage
    }
    pub(crate) fn layout(&self) -> vk::ImageLayout {
        self.layout.get()
    }
    pub(crate) fn set_submitted_layout(&self, layout: vk::ImageLayout) {
        self.layout.set(layout);
    }
    pub(crate) fn allocation_bytes(&self) -> u64 {
        self.allocation_bytes
    }
    pub(crate) fn is_private_blur_scratch(&self) -> bool {
        self.private_blur_scratch
    }
    pub(crate) fn has_pending_upload(&self) -> bool {
        self.pending_upload.borrow().is_some()
    }
    fn pending_pixels(&self) -> Option<Rc<PendingUpload>> {
        self.pending_upload.borrow().clone()
    }
    fn stage_unique_patch(&mut self, patch: UploadPixels) -> std::result::Result<(), UploadPixels> {
        let pending = self.pending_upload.get_mut();
        if let Some(old) = pending.as_mut() {
            let Some(old) = Rc::get_mut(old) else {
                return Err(patch);
            };
            if old.patch.packed_full(self.size) {
                // Exact same-size whole allocation, with no recorded or
                // in-flight consumers. A full replacement can still move
                // its owned bytes; a sparse edit patches in place.
                if patch.packed_full(self.size) {
                    old.patch = patch;
                } else {
                    old.patch.patch_full(self.size, &patch);
                }
                debug_assert!(old.charge.is_some());
                return Ok(());
            }
            if patch.is_full(self.size) {
                if !old
                    .charge
                    .as_mut()
                    .is_some_and(|charge| charge.resize(patch.pixels.len()))
                {
                    return Err(patch);
                }
                old.patch = patch;
                old.base = None;
                return Ok(());
            }
            let merged_len = old.patch.merged_len(&patch);
            if !old
                .charge
                .as_mut()
                .is_some_and(|charge| charge.resize(merged_len))
            {
                return Err(patch);
            }
            let merged = old.patch.merged(&patch, merged_len);
            if merged.is_full(self.size) {
                old.base = None;
            }
            old.patch = merged;
            return Ok(());
        }
        let Some(charge) = self.owner.reserve_pending_upload(patch.pixels.len()) else {
            return Err(patch);
        };
        // Reusing a unique accepted image preserves its unchanged storage.
        // Undefined images always have a full upload or a seeding base.
        debug_assert_eq!(self.layout.get(), vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
        *pending = Some(Rc::new(PendingUpload {
            patch,
            base: None,
            charge: Some(charge),
        }));
        Ok(())
    }
    /// Publish queue-ordered sampleability after actual accepted submit,
    /// not CPU/GPU completion or permission to present. The GPU staging
    /// allocation is independently retained by the issuing submission.
    pub(crate) fn accept_submitted_sample(&self) {
        self.set_submitted_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
        self.pending_upload.take();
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
        Self::with_format(owner, size, TARGET_FORMAT)
    }
    /// Actual local GPU target for either native packed SDR attachment
    /// format; this does not create a DMA-BUF or imply scanout capability.
    pub fn with_format(
        owner: &Rc<VulkanDevice>,
        size: Size,
        format: vk::Format,
    ) -> Result<Rc<Self>> {
        let image = VulkanImage::with_format(owner, size, Self::image_usage(), format)?;
        Ok(Rc::new(Self {
            image,
            busy: Cell::new(false),
        }))
    }
    pub(crate) fn image_usage() -> vk::ImageUsageFlags {
        vk::ImageUsageFlags::COLOR_ATTACHMENT
            | vk::ImageUsageFlags::TRANSFER_SRC
            | vk::ImageUsageFlags::TRANSFER_DST
            | vk::ImageUsageFlags::SAMPLED
    }
    /// Only a freshly allocated local target can acquire this provenance.
    /// Imported, wrapped, retained and output images never enter the pool.
    pub(crate) fn private_blur_scratch(owner: &Rc<VulkanDevice>, size: Size) -> Result<Rc<Self>> {
        let mut image = VulkanImage::new(owner, size, Self::image_usage())?;
        Rc::get_mut(&mut image)
            .expect("fresh private scratch image")
            .private_blur_scratch = true;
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
            rgba.extend_from_slice(&canonical_rgba(
                [pixel[0], pixel[1], pixel[2], pixel[3]],
                format,
            ));
        }
    }
    Ok(rgba)
}

fn owned_damage_pixels(
    size: Size,
    pixels: &[u8],
    stride: i32,
    format: PixelFormat,
    damage: &Region,
) -> Result<UploadPixels> {
    byte_len(size)?;
    if format == PixelFormat::Xrgb2101010 {
        return Err(VulkanError::Unsupported("10-bit texture conversion"));
    }
    let row_bytes = size.width as usize * 4;
    let stride = usize::try_from(stride).map_err(|_| VulkanError::Invalid("pixel stride"))?;
    let required = (size.height as usize - 1)
        .checked_mul(stride)
        .and_then(|n| n.checked_add(row_bytes))
        .ok_or(VulkanError::Invalid("pixel byte range"))?;
    if stride < row_bytes || pixels.len() < required {
        return Err(VulkanError::Invalid("pixel stride or length"));
    }
    let rects = clipped_upload_rects(size, damage);
    let mut rgba = Vec::with_capacity(rects.iter().map(|&rect| rect_bytes(rect)).sum());
    for &rect in &rects {
        for y in rect.y()..rect.bottom() {
            let from = y as usize * stride + rect.x() as usize * 4;
            let to = from + rect.width() as usize * 4;
            for pixel in pixels[from..to].chunks_exact(4) {
                rgba.extend_from_slice(&canonical_rgba(
                    [pixel[0], pixel[1], pixel[2], pixel[3]],
                    format,
                ));
            }
        }
    }
    Ok(UploadPixels {
        rects,
        pixels: rgba,
    })
}

fn canonical_rgba(pixel: [u8; 4], format: PixelFormat) -> [u8; 4] {
    let (r, b) = if format.is_bgr() {
        (pixel[2], pixel[0])
    } else {
        (pixel[0], pixel[2])
    };
    [
        r,
        pixel[1],
        b,
        if format.has_alpha() { pixel[3] } else { 255 },
    ]
}

/// A synchronous owned capture of the scoped TextureUploader pointer.
/// Validate the entire declared span, then read only the clipped damage.
/// Unsupported formats still consume all four bytes of each selected pixel
/// under the guard (no interpreted upload); full creation selects all pixels.
pub(crate) struct GuardedPixels {
    size: Size,
    format: PixelFormat,
    patch: Option<UploadPixels>,
}
impl GuardedPixels {
    /// # Safety
    /// Same native pointer and access-guard contract as TextureUploader.
    /// No references into client storage are formed or retained.
    pub(crate) unsafe fn copy(
        size: Size,
        pixels: *const u8,
        len: usize,
        stride: i32,
        format: PixelFormat,
    ) -> Result<Self> {
        unsafe {
            Self::copy_damage(
                size,
                pixels,
                len,
                stride,
                format,
                &Region::from(Rect::from(size)),
            )
        }
    }
    /// # Safety
    /// Guarded native source span remains readable throughout this call.
    pub(crate) unsafe fn copy_damage(
        size: Size,
        pixels: *const u8,
        len: usize,
        stride: i32,
        format: PixelFormat,
        damage: &Region,
    ) -> Result<Self> {
        byte_len(size)?;
        let row = size.width as usize * 4;
        let stride = usize::try_from(stride).map_err(|_| VulkanError::Invalid("client stride"))?;
        let height = size.height as usize;
        let end = (height - 1)
            .checked_mul(stride)
            .and_then(|n| n.checked_add(row))
            .ok_or(VulkanError::Invalid("client byte range"))?;
        if pixels.is_null() || stride < row || len < end || end > isize::MAX as usize {
            return Err(VulkanError::Invalid("client byte range"));
        }
        let rects = clipped_upload_rects(size, damage);
        let mut rgba = (format != PixelFormat::Xrgb2101010)
            .then(|| Vec::with_capacity(rects.iter().map(|&rect| rect_bytes(rect)).sum()));
        for &rect in &rects {
            for y in rect.y()..rect.bottom() {
                for x in rect.x()..rect.right() {
                    // SAFETY: clipped pixel in the checked span, with the
                    // caller's SIGBUS guard. Read all four individual bytes,
                    // including the ignored X byte, no padding/wider loads.
                    let pixel = unsafe {
                        let p = pixels.add(y as usize * stride + x as usize * 4);
                        [
                            ptr::read_volatile(p),
                            ptr::read_volatile(p.add(1)),
                            ptr::read_volatile(p.add(2)),
                            ptr::read_volatile(p.add(3)),
                        ]
                    };
                    if let Some(rgba) = &mut rgba {
                        rgba.extend_from_slice(&canonical_rgba(pixel, format));
                    }
                }
            }
        }
        Ok(Self {
            size,
            format,
            patch: rgba.map(|pixels| UploadPixels { rects, pixels }),
        })
    }
    /// Reuse the exact existing guarded SHM conversion for Blik. Only a
    /// full, tightly packed, canonical premultiplied RGBA image can escape.
    #[cfg(feature = "blik")]
    pub(super) fn into_full_rgba(self) -> Result<Vec<u8>> {
        let size = self.size;
        let patch = self.into_patch()?;
        if patch.rects != [Rect::from(size)] || patch.pixels.len() != byte_len(size)? {
            return Err(VulkanError::Invalid("incomplete SHM image"));
        }
        Ok(patch.pixels)
    }

    fn into_patch(self) -> Result<UploadPixels> {
        self.patch
            .ok_or(VulkanError::Unsupported("10-bit texture conversion"))
    }
}

pub(crate) struct VulkanTexture {
    // A recorded draw snapshots an Rc to the actual image version. Texture
    // updates before frame submission must not change that earlier draw.
    image: RefCell<Rc<VulkanImage>>,
    format: PixelFormat,
    metadata: TextureMetadata,
    content_pixels: RectF,
    rendered: bool,
    nearest: bool,
    mips: RefCell<Option<Rc<VulkanImage>>>,
    max_lod: Cell<i32>,
}
impl VulkanTexture {
    pub(crate) fn rendered(image: Rc<VulkanImage>, content_pixels: RectF) -> Box<Self> {
        Box::new(Self {
            image: RefCell::new(image),
            format: PixelFormat::Rgba8888,
            metadata: Default::default(),
            content_pixels,
            rendered: true,
            nearest: false,
            mips: RefCell::new(None),
            max_lod: Cell::new(-1),
        })
    }
    /// Source capture_texture allocates a private GL_NEAREST texture.
    pub(crate) fn transition(image: Rc<VulkanImage>) -> Box<Self> {
        let mut texture = Self::rendered(image, RectF::default());
        texture.nearest = true;
        texture
    }
    pub(crate) fn nearest(&self) -> bool {
        self.nearest
    }
    pub(crate) fn mip_image(&self) -> Option<Rc<VulkanImage>> {
        self.mips.borrow().clone()
    }
    pub(crate) fn install_mips(&self, chain: Rc<VulkanImage>) {
        self.mips.replace(Some(chain));
        self.max_lod.set(-1);
    }
    pub(crate) fn clear_mips(&self) {
        self.mips.replace(None);
        self.max_lod.set(-1);
    }
    pub(crate) fn limit_mips(&self, level: i32) {
        self.max_lod.set(level);
    }
    pub(crate) fn mip_max_lod(&self, chain: &VulkanImage) -> u32 {
        let last = chain.levels() - 1;
        if self.max_lod.get() < 0 {
            last
        } else {
            (self.max_lod.get() as u32).min(last)
        }
    }
    pub(crate) fn rendered_target(&self) -> bool {
        self.rendered
    }
    pub(crate) fn content_pixels(&self) -> RectF {
        self.content_pixels
    }
    pub(crate) fn upload(
        owner: &Rc<VulkanDevice>,
        size: Size,
        pixels: &[u8],
        stride: i32,
        format: PixelFormat,
    ) -> Result<Box<Self>> {
        let rgba = rgba_pixels(size, pixels, stride, format)?;
        Self::upload_patch(owner, size, format, UploadPixels::full(size, rgba))
    }

    pub(crate) fn upload_guarded(
        owner: &Rc<VulkanDevice>,
        pixels: GuardedPixels,
    ) -> Result<Box<Self>> {
        let (size, format) = (pixels.size, pixels.format);
        Self::upload_patch(owner, size, format, pixels.into_patch()?)
    }

    fn upload_patch(
        owner: &Rc<VulkanDevice>,
        size: Size,
        format: PixelFormat,
        patch: UploadPixels,
    ) -> Result<Box<Self>> {
        if !patch.is_full(size) {
            return Err(VulkanError::Invalid("initial upload must cover image"));
        }
        let image = stage_new_image(owner, size, patch, None)?;
        let texture = Box::new(Self {
            image: RefCell::new(image),
            format,
            metadata: Default::default(),
            content_pixels: RectF::default(),
            rendered: false,
            nearest: false,
            mips: RefCell::new(None),
            max_lod: Cell::new(-1),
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
        damage: &Region,
    ) -> Result<()> {
        self.replace_using(owner, format, |size| {
            owned_damage_pixels(size, pixels, stride, format, damage)
        })
    }

    pub(crate) fn replace_guarded(
        &self,
        owner: &Rc<VulkanDevice>,
        pixels: GuardedPixels,
    ) -> Result<()> {
        self.replace_using(owner, pixels.format, |size| {
            if size != pixels.size {
                return Err(VulkanError::Invalid("texture size"));
            }
            pixels.into_patch()
        })
    }

    fn replace_using(
        &self,
        owner: &Rc<VulkanDevice>,
        format: PixelFormat,
        upload: impl FnOnce(Size) -> Result<UploadPixels>,
    ) -> Result<()> {
        let mut current = self.image.borrow_mut();
        if owner.is_poisoned() {
            return Err(VulkanError::Poisoned);
        }
        if self.rendered || format != self.format || !current.belongs_to(owner) {
            return Err(VulkanError::Invalid("texture owner or format"));
        }
        let size = current.size();
        let mut patch = upload(size)?;
        if patch.rects.is_empty() {
            return Ok(());
        }
        if let Some(unique) = Rc::get_mut(&mut current) {
            // No recorded draw, issuing submission or other image owner
            // can see this change. Keep unchanged storage and coalesce
            // pending edits only under unique ownership.
            match unique.stage_unique_patch(patch) {
                Ok(()) => {
                    drop(current);
                    self.clear_mips();
                    return Ok(());
                }
                Err(pixels) => patch = pixels,
            }
        }
        // Earlier graphs pin the old image. A partial replacement seeds a
        // distinct image from that exact immutable version on the GPU,
        // then patches only supplied pixels. A complete replacement needs
        // no old contents. The old Rc stays independently owned until the
        // accepted copy's actual submission retires.
        let base = (!patch.is_full(size)).then(|| current.clone());
        drop(current);
        // Device loss may synchronously notify the native owner; never hold
        // a texture RefCell borrow over this fallible Vulkan work.
        let replacement = stage_new_image(owner, size, patch, base)?;
        self.image.replace(replacement);
        self.clear_mips();
        Ok(())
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
// Bound dependency chain depth independently of tiny individual damage
// payloads. Normally all copies are fused in the consuming root submission;
// an exceptionally deep unobserved chain uses the existing proved pressure
// path, not recursion or unbounded old image retention.
const MAX_UPLOAD_BASES: usize = 32;

fn stage_new_image(
    owner: &Rc<VulkanDevice>,
    size: Size,
    patch: UploadPixels,
    base: Option<Rc<VulkanImage>>,
) -> Result<Rc<VulkanImage>> {
    let image = VulkanImage::new(
        owner,
        size,
        vk::ImageUsageFlags::SAMPLED
            | vk::ImageUsageFlags::TRANSFER_DST
            | vk::ImageUsageFlags::TRANSFER_SRC,
    )?;
    let charge = owner.reserve_pending_upload(patch.pixels.len());
    let mut depth = 0;
    let mut previous = base.clone();
    while let Some(old) = previous {
        depth += 1;
        previous = old.pending_pixels().and_then(|upload| upload.base.clone());
    }
    let pressure = charge.is_none() || depth >= MAX_UPLOAD_BASES;
    image.pending_upload.replace(Some(Rc::new(PendingUpload {
        patch,
        base,
        charge,
    })));
    if pressure {
        // Exceptional CPU budget/dependency pressure: the distinct
        // replacement remains unpublished until an actual bounded proof.
        // Every older pending producer and copied base is retained by this
        // exact command; no earlier recorded draw changes contents.
        let command = owner.command()?;
        let mut retained = Vec::new();
        let produced =
            record_staged_uploads(owner, &command, std::slice::from_ref(&image), &mut retained)?;
        let mut submitted = match command.submit(retained) {
            Ok(submitted) => submitted,
            Err(error) => {
                // Unpublished pressure bytes need not survive an unknown
                // queue submit. Actual GPU image/base/staging resources
                // remain quarantined independently by the issuing command.
                image.pending_upload.take();
                return Err(error);
            }
        };
        for image in produced {
            image.accept_submitted_sample();
        }
        submitted.wait_for_proof()?;
    }
    Ok(image)
}

/// Pack small versions together. A single admitted large texture may have
/// its own larger buffer (the existing byte_len cap still applies); all
/// chunks are recorded into the SAME root command and share its real fence.
/// This bounds the size of intermediate allocation/mapping, not the number
/// of legitimate distinct textures an output may draw.
const UPLOAD_CHUNK_BYTES: usize = 32 * 1024 * 1024;

/// Order the exact older pending base before every dependent version.
/// Follow bounded immutable chains iteratively, deduplicating across all
/// sampled roots and branches. An already accepted base needs no upload.
fn staged_upload_order(images: &[Rc<VulkanImage>]) -> Result<Vec<Rc<VulkanImage>>> {
    let mut ordered = vec![];
    let mut done = HashSet::new();
    for root in images {
        let mut chain = vec![];
        let mut current = Some(root.clone());
        while let Some(image) = current {
            if done.contains(&Rc::as_ptr(&image)) {
                break;
            }
            let Some(upload) = image.pending_pixels() else {
                if chain.is_empty() {
                    return Err(VulkanError::Invalid("missing staged upload"));
                }
                break;
            };
            if chain.len() > MAX_UPLOAD_BASES {
                return Err(VulkanError::Invalid("staged upload dependency depth"));
            }
            current = upload.base.clone();
            chain.push(image);
        }
        for image in chain.into_iter().rev() {
            if done.insert(Rc::as_ptr(&image)) {
                ordered.push(image);
            }
        }
    }
    Ok(ordered)
}

/// Record only immutable, deduplicated CPU upload versions actually used by
/// the complete graph (including older copy sources). No submit or wait.
/// Return precisely the produced images, so the caller clears their pending
/// CPU bytes and publishes layouts ONLY after actual accepted submission.
pub(crate) fn record_staged_uploads(
    owner: &Rc<VulkanDevice>,
    command: &VulkanCommand,
    images: &[Rc<VulkanImage>],
    retained: &mut Vec<Rc<dyn Any>>,
) -> Result<Vec<Rc<VulkanImage>>> {
    if !Rc::ptr_eq(command.device(), owner) {
        return Err(VulkanError::Invalid("upload command device"));
    }
    let ordered = staged_upload_order(images)?;
    let mut chunks = Vec::new();
    let mut total = 0;
    let mut recorded = HashSet::new();
    for image in &ordered {
        let pixels = image
            .pending_pixels()
            .ok_or(VulkanError::Invalid("missing staged upload"))?;
        let len = pixels.patch.pixels.len();
        let size = image.size();
        let bounds = Rect::from(size);
        if !image.belongs_to(owner)
            || image.format() != TARGET_FORMAT
            || image.levels() != 1
            || !image
                .usage()
                .contains(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST)
            || len == 0
            || len > byte_len(size)?
            || pixels
                .patch
                .rects
                .iter()
                .any(|&rect| rect.is_empty() || !bounds.contains_rect(rect))
            || pixels
                .patch
                .rects
                .iter()
                .map(|&rect| rect_bytes(rect))
                .sum::<usize>()
                != len
            || !matches!(
                image.layout(),
                vk::ImageLayout::UNDEFINED | vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
            )
        {
            return Err(VulkanError::Invalid("staged upload image or byte range"));
        }
        if let Some(base) = &pixels.base {
            // Complete any independent uploads first, including a base
            // produced earlier in this root graph. Its accepted layout is
            // not changed yet: recorded identity proves the local order.
            if total != 0 {
                record_upload_chunk(owner, command, &chunks, total, retained)?;
                chunks.clear();
                total = 0;
            }
            if image.layout() != vk::ImageLayout::UNDEFINED
                || Rc::ptr_eq(image, base)
                || !base.belongs_to(owner)
                || base.size() != size
                || base.format() != TARGET_FORMAT
                || base.levels() != 1
                || !base
                    .usage()
                    .contains(vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::SAMPLED)
                || (base.has_pending_upload() && !recorded.contains(&Rc::as_ptr(base)))
                || (!base.has_pending_upload()
                    && base.layout() != vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
            {
                return Err(VulkanError::Invalid("staged immutable copy source"));
            }
            record_seeded_upload(owner, command, image, base, &pixels.patch, retained)?;
        } else {
            // Uninitialized storage without a base must receive every pixel.
            if image.layout() == vk::ImageLayout::UNDEFINED && !pixels.patch.is_full(size) {
                return Err(VulkanError::Invalid("partial upload has no old storage"));
            }
            if total != 0 && total + len > UPLOAD_CHUNK_BYTES {
                record_upload_chunk(owner, command, &chunks, total, retained)?;
                chunks.clear();
                total = 0;
            }
            chunks.push((image.clone(), pixels));
            total += len;
        }
        recorded.insert(Rc::as_ptr(image));
    }
    if total != 0 {
        record_upload_chunk(owner, command, &chunks, total, retained)?;
    }
    Ok(ordered)
}

fn record_upload_chunk(
    owner: &Rc<VulkanDevice>,
    command: &VulkanCommand,
    uploads: &[(Rc<VulkanImage>, Rc<PendingUpload>)],
    bytes: usize,
    retained: &mut Vec<Rc<dyn Any>>,
) -> Result<()> {
    let staging = VulkanBuffer::host(owner, bytes, vk::BufferUsageFlags::TRANSFER_SRC)?;
    let parts: Vec<_> = uploads
        .iter()
        .map(|(_, upload)| upload.patch.pixels.as_slice())
        .collect();
    staging.write_parts(&parts)?;
    let range = color_range();
    let mut before = Vec::with_capacity(uploads.len());
    let mut after = Vec::with_capacity(uploads.len());
    for (image, _) in uploads {
        let (src_stage, src_access) = match image.layout() {
            vk::ImageLayout::UNDEFINED => (vk::PipelineStageFlags2::NONE, vk::AccessFlags2::NONE),
            // Unique compatible storage may be reused only when no prior
            // actual submission or unsubmitted consumer retains the image.
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL => (
                vk::PipelineStageFlags2::ALL_COMMANDS,
                vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE,
            ),
            _ => return Err(VulkanError::Invalid("staged upload layout")),
        };
        let barrier = vk::ImageMemoryBarrier2::default()
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .image(image.raw())
            .subresource_range(range);
        before.push(
            barrier
                .src_stage_mask(src_stage)
                .src_access_mask(src_access)
                .old_layout(image.layout())
                .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE),
        );
        after.push(
            barrier
                .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                .dst_stage_mask(vk::PipelineStageFlags2::FRAGMENT_SHADER)
                .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ),
        );
    }
    // SAFETY: all images are distinct local packed RGBA versions on this
    // exact graphics queue. Their subresource layouts are the last accepted
    // states, all byte offsets are texel-aligned, host writes/flush precede
    // queue submit, and this command independently retains every resource.
    unsafe {
        owner.device().cmd_pipeline_barrier2(
            command.handle(),
            &vk::DependencyInfo::default().image_memory_barriers(&before),
        );
        let mut offset = 0;
        for (image, pixels) in uploads {
            record_sparse_copies(
                owner,
                command,
                staging.as_ref(),
                image,
                &pixels.patch,
                offset,
            );
            offset += pixels.patch.pixels.len() as vk::DeviceSize;
            retained.push(image.clone());
        }
        owner.device().cmd_pipeline_barrier2(
            command.handle(),
            &vk::DependencyInfo::default().image_memory_barriers(&after),
        );
    }
    retained.push(staging);
    Ok(())
}
/// # Safety
/// Image is the exact local transfer destination in this command. Packed
/// staging bytes are already mapped/written/flushed, all rectangles are
/// clipped and disjoint. Caller retains staging and image through the fence.
unsafe fn record_sparse_copies(
    owner: &VulkanDevice,
    command: &VulkanCommand,
    staging: &VulkanBuffer,
    image: &VulkanImage,
    patch: &UploadPixels,
    offset: vk::DeviceSize,
) {
    let regions = patch.copies(offset);
    // Keep one bounded command region list at a time; never widen damage.
    for batch in regions.chunks(4096) {
        unsafe {
            owner.device().cmd_copy_buffer_to_image(
                command.handle(),
                staging.raw(),
                image.raw(),
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                batch,
            );
        }
    }
}

/// Seed the NEW image from the exact immutable old sampled version using
/// the same graphics queue, then overwrite only the selected CPU pixels.
/// The old layout is restored before any actual sampled draw in this root.
fn record_seeded_upload(
    owner: &Rc<VulkanDevice>,
    command: &VulkanCommand,
    image: &Rc<VulkanImage>,
    base: &Rc<VulkanImage>,
    patch: &UploadPixels,
    retained: &mut Vec<Rc<dyn Any>>,
) -> Result<()> {
    let staging = VulkanBuffer::host(
        owner,
        patch.pixels.len(),
        vk::BufferUsageFlags::TRANSFER_SRC,
    )?;
    staging.write(&patch.pixels)?;
    use vk::{AccessFlags2 as Access, ImageLayout as Layout, PipelineStageFlags2 as Stage};
    // SAFETY: validated distinct same-device single-level local images.
    // Base is either accepted read-only or produced by an earlier ordered
    // upload in this command. Queue/barriers cover old sample/transfer use,
    // preserve the base, and serialize seed writes before patch writes.
    unsafe {
        transition_image(
            owner,
            command,
            base,
            LocalImageBarrier {
                old: Layout::SHADER_READ_ONLY_OPTIMAL,
                new: Layout::TRANSFER_SRC_OPTIMAL,
                src_stage: Stage::ALL_COMMANDS,
                src_access: Access::MEMORY_READ | Access::MEMORY_WRITE,
                dst_stage: Stage::TRANSFER,
                dst_access: Access::TRANSFER_READ,
            },
        );
        transition_image(
            owner,
            command,
            image,
            LocalImageBarrier {
                old: Layout::UNDEFINED,
                new: Layout::TRANSFER_DST_OPTIMAL,
                src_stage: Stage::NONE,
                src_access: Access::NONE,
                dst_stage: Stage::TRANSFER,
                dst_access: Access::TRANSFER_WRITE,
            },
        );
        let copy = [vk::ImageCopy::default()
            .src_subresource(color_layers())
            .dst_subresource(color_layers())
            .extent(extent(image.size()))];
        owner.device().cmd_copy_image(
            command.handle(),
            base.raw(),
            Layout::TRANSFER_SRC_OPTIMAL,
            image.raw(),
            Layout::TRANSFER_DST_OPTIMAL,
            &copy,
        );
        transition_image(
            owner,
            command,
            image,
            LocalImageBarrier {
                old: Layout::TRANSFER_DST_OPTIMAL,
                new: Layout::TRANSFER_DST_OPTIMAL,
                src_stage: Stage::TRANSFER,
                src_access: Access::TRANSFER_WRITE,
                dst_stage: Stage::TRANSFER,
                dst_access: Access::TRANSFER_WRITE,
            },
        );
        record_sparse_copies(owner, command, &staging, image, patch, 0);
        transition_image(
            owner,
            command,
            base,
            LocalImageBarrier {
                old: Layout::TRANSFER_SRC_OPTIMAL,
                new: Layout::SHADER_READ_ONLY_OPTIMAL,
                src_stage: Stage::TRANSFER,
                src_access: Access::TRANSFER_READ,
                dst_stage: Stage::FRAGMENT_SHADER,
                dst_access: Access::SHADER_SAMPLED_READ,
            },
        );
        transition_image(
            owner,
            command,
            image,
            LocalImageBarrier {
                old: Layout::TRANSFER_DST_OPTIMAL,
                new: Layout::SHADER_READ_ONLY_OPTIMAL,
                src_stage: Stage::TRANSFER,
                src_access: Access::TRANSFER_WRITE,
                dst_stage: Stage::FRAGMENT_SHADER,
                dst_access: Access::SHADER_SAMPLED_READ,
            },
        );
    }
    retained.push(base.clone());
    retained.push(image.clone());
    retained.push(staging);
    Ok(())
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
