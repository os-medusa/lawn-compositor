// Copyright 2026 Medusa OS contributors
// SPDX-License-Identifier: BSD-3-Clause
//! Vulkan/DRM external image interop on the renderer's *existing* logical device.
//!
//! This is deliberately not a second renderer, WSI swapchain, or KMS owner.
//! Initially support only explicit single-memory-plane, packed 8888 images.
//! Import capability is not an execution/ownership proof: a command batch must
//! acquire the producer's completion, transfer FOREIGN queue ownership, release
//! ownership again, and retain every sampled image until actual GPU completion.
//! A scanout export remains owned until both GPU and KMS retirement are proven.
#![allow(unsafe_code)]
#![forbid(unsafe_op_in_unsafe_fn)]

use super::{
    dmabuf::{DmaBufAttributes, DmaBufFormats, DmaBufPlane, DmaBufPlaneRef},
    texture::{PixelFormat, Texture, TextureMetadata},
    vulkan_device::VulkanDevice,
};
use ash::vk;
use lawn_toolkit::base::geometry::Size;
use smithay::backend::{
    allocator::{Fourcc, Modifier},
    vulkan::PhysicalDevice,
};
use std::{
    ffi::CStr,
    io,
    os::fd::{AsRawFd, BorrowedFd, FromRawFd, IntoRawFd, OwnedFd},
    rc::Rc,
};

#[derive(Debug)]
pub enum InteropError {
    Vk(vk::Result),
    Io(io::Error),
    Unsupported(&'static str),
    Invalid(&'static str),
    Poisoned,
}
impl From<vk::Result> for InteropError {
    fn from(error: vk::Result) -> Self {
        Self::Vk(error)
    }
}
impl From<io::Error> for InteropError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}
impl std::fmt::Display for InteropError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Vk(error) => write!(f, "Vulkan external image: {error:?}"),
            Self::Io(error) => write!(f, "DMA-BUF descriptor: {error}"),
            Self::Unsupported(reason) => write!(f, "Unsupported Vulkan interop: {reason}"),
            Self::Invalid(reason) => write!(f, "Invalid Vulkan interop input: {reason}"),
            Self::Poisoned => f.write_str("Vulkan device completion is unproved"),
        }
    }
}
impl std::error::Error for InteropError {}
type Result<T> = std::result::Result<T, InteropError>;

/// A successful native call is not inferred from a missing result. Every
/// fallible Vulkan interop call observes DEVICE_LOST at its actual error
/// boundary, before an importer can interpret failure as an unsupported
/// client modifier or try another allocation. Keep the original error for
/// route diagnostics; poison forbids later use of this logical device.
pub(super) fn checked_native_vk<T>(
    device: &VulkanDevice,
    result: std::result::Result<T, vk::Result>,
) -> Result<T> {
    result.map_err(|error| map_native_error(error, || device.poison()))
}
fn map_native_error(error: vk::Result, poison: impl FnOnce()) -> InteropError {
    if error == vk::Result::ERROR_DEVICE_LOST {
        poison();
    }
    InteropError::Vk(error)
}

const DMA_BUF: vk::ExternalMemoryHandleTypeFlags = vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT;
const MAX_MODIFIERS: usize = 4096;
const KNOWN_FORMATS: [Fourcc; 4] = [
    Fourcc::Argb8888,
    Fourcc::Xrgb8888,
    Fourcc::Abgr8888,
    Fourcc::Xbgr8888,
];

/// Device creation must enable these actual available extensions; a software
/// instance with only opaque-FD support is not a native interop device.
pub fn required_native_extensions() -> &'static [&'static CStr] {
    &[
        ash::ext::physical_device_drm::NAME,
        ash::ext::image_drm_format_modifier::NAME,
        ash::ext::external_memory_dma_buf::NAME,
        ash::khr::external_memory_fd::NAME,
        ash::ext::queue_family_foreign::NAME,
        ash::khr::external_semaphore_fd::NAME,
    ]
}

/// Match the actual already-owned libseat DRM descriptor, never a device name,
/// software adapter order, preferred vendor, or newly opened card.
pub fn matches_drm_device(physical: &PhysicalDevice, fd: BorrowedFd<'_>) -> bool {
    let Ok(stat) = rustix::fs::fstat(fd) else {
        return false;
    };
    if rustix::fs::FileType::from_raw_mode(stat.st_mode) != rustix::fs::FileType::CharacterDevice {
        return false;
    }
    [physical.primary_node(), physical.render_node()]
        .into_iter()
        .filter_map(std::result::Result::ok)
        .flatten()
        .any(|node| node.dev_id() == stat.st_rdev)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct PackedFormat {
    pub(super) vk: vk::Format,
    pub(super) pixels: PixelFormat,
}
pub(super) fn packed_format(fourcc: u32) -> Option<PackedFormat> {
    // DRM FourCC specifies packed little-endian byte order. Do not conflate
    // X with alpha or the DRM memory-plane count with Vulkan format planes.
    let (vk, pixels) = match Fourcc::try_from(fourcc).ok()? {
        Fourcc::Argb8888 => (vk::Format::B8G8R8A8_UNORM, PixelFormat::Bgra8888),
        Fourcc::Xrgb8888 => (vk::Format::B8G8R8A8_UNORM, PixelFormat::Bgrx8888),
        Fourcc::Abgr8888 => (vk::Format::R8G8B8A8_UNORM, PixelFormat::Rgba8888),
        Fourcc::Xbgr8888 => (vk::Format::R8G8B8A8_UNORM, PixelFormat::Rgbx8888),
        _ => return None,
    };
    Some(PackedFormat { vk, pixels })
}
fn extent(size: Size) -> Result<vk::Extent3D> {
    if size.is_empty() {
        return Err(InteropError::Invalid("empty image"));
    }
    Ok(vk::Extent3D {
        width: size.width as u32,
        height: size.height as u32,
        depth: 1,
    })
}
fn validate_usage(usage: vk::ImageUsageFlags) -> Result<()> {
    let permitted = vk::ImageUsageFlags::SAMPLED
        | vk::ImageUsageFlags::COLOR_ATTACHMENT
        | vk::ImageUsageFlags::TRANSFER_SRC
        | vk::ImageUsageFlags::TRANSFER_DST;
    if !permitted.contains(usage)
        || !usage.intersects(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::COLOR_ATTACHMENT)
    {
        return Err(InteropError::Unsupported("packed image usage"));
    }
    Ok(())
}
/// The shared Vulkan renderer uses linear sampling and premultiplied
/// blending. A usage bit alone is not evidence that a particular modifier
/// can support those pipeline operations. Require the modifier's actual
/// tiling feature bits as well as the exact external-format query.
fn required_modifier_features(usage: vk::ImageUsageFlags) -> vk::FormatFeatureFlags {
    let mut features = vk::FormatFeatureFlags::empty();
    if usage.contains(vk::ImageUsageFlags::SAMPLED) {
        features |= vk::FormatFeatureFlags::SAMPLED_IMAGE
            | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR;
    }
    if usage.contains(vk::ImageUsageFlags::COLOR_ATTACHMENT) {
        features |= vk::FormatFeatureFlags::COLOR_ATTACHMENT
            | vk::FormatFeatureFlags::COLOR_ATTACHMENT_BLEND;
    }
    if usage.contains(vk::ImageUsageFlags::TRANSFER_SRC) {
        features |= vk::FormatFeatureFlags::TRANSFER_SRC;
    }
    if usage.contains(vk::ImageUsageFlags::TRANSFER_DST) {
        features |= vk::FormatFeatureFlags::TRANSFER_DST;
    }
    features
}
/// A transfer-capable image is not automatically a legal linear blit
/// source. Vulkan specifies the BLIT_SRC and linear-filter format features
/// in addition to the actual image's TRANSFER_SRC usage.
fn modifier_linear_blit_source(
    usage: vk::ImageUsageFlags,
    features: vk::FormatFeatureFlags,
) -> bool {
    usage.contains(vk::ImageUsageFlags::TRANSFER_SRC)
        && features.contains(
            vk::FormatFeatureFlags::TRANSFER_SRC
                | vk::FormatFeatureFlags::BLIT_SRC
                | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR,
        )
}
fn valid_modifier(modifier: u64) -> bool {
    // The implicit modifier sentinel cannot identify a Vulkan image layout.
    modifier != u64::from(Modifier::Invalid)
}
fn validate_plane(
    size: Size,
    modifier: u64,
    offset: u32,
    stride: u32,
    storage_size: u64,
) -> Result<()> {
    let dims = extent(size)?;
    if !valid_modifier(modifier) || stride == 0 || u64::from(offset) >= storage_size {
        return Err(InteropError::Invalid("external plane layout"));
    }
    // Nonlinear modifier geometry must be validated by the Vulkan driver;
    // guessing bytes/pixel for compressed tiled memory would reject valid BOs.
    if modifier == u64::from(Modifier::Linear) {
        let row = u64::from(dims.width) * 4;
        let end = u64::from(stride)
            .checked_mul(u64::from(dims.height - 1))
            .and_then(|tail| tail.checked_add(row))
            .and_then(|tail| tail.checked_add(u64::from(offset)));
        if u64::from(stride) < row || end.is_none_or(|end| end > storage_size) {
            return Err(InteropError::Invalid("linear plane exceeds DMA-BUF"));
        }
    }
    Ok(())
}
fn dma_buf_size(fd: BorrowedFd<'_>) -> Result<u64> {
    // dma-buf permits only SEEK_END(0)/SEEK_SET(0), giving payload size.
    // This is not mapping or reading any client pixels.
    let size = rustix::fs::seek(fd, rustix::fs::SeekFrom::End(0)).map_err(io::Error::from)?;
    rustix::fs::seek(fd, rustix::fs::SeekFrom::Start(0)).map_err(io::Error::from)?;
    if size == 0 {
        return Err(InteropError::Invalid("zero-size DMA-BUF"));
    }
    Ok(size)
}
fn owned_fd(raw: i32) -> Result<OwnedFd> {
    if raw < 0 {
        return Err(InteropError::Invalid("Vulkan returned no descriptor"));
    }
    // SAFETY: caller provides a successful Vulkan export's newly owned fd.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    // Ensure no payload leaks to an exec'd program, even on a broken exporter.
    let flags = rustix::io::fcntl_getfd(&fd).map_err(io::Error::from)?;
    if !flags.contains(rustix::io::FdFlags::CLOEXEC) {
        rustix::io::fcntl_setfd(&fd, flags | rustix::io::FdFlags::CLOEXEC)
            .map_err(io::Error::from)?;
    }
    Ok(fd)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExternalDirection {
    Import,
    Export,
}
impl ExternalDirection {
    fn feature(self) -> vk::ExternalMemoryFeatureFlags {
        match self {
            Self::Import => vk::ExternalMemoryFeatureFlags::IMPORTABLE,
            Self::Export => vk::ExternalMemoryFeatureFlags::EXPORTABLE,
        }
    }
}

/// Non-owning native capability policy over the exact renderer device.
/// Texture/scanout objects retain their own strong device reference.
pub struct NativeInterop {
    device: Rc<VulkanDevice>,
}
impl NativeInterop {
    pub fn new(device: Rc<VulkanDevice>, drm: BorrowedFd<'_>) -> Result<Self> {
        if device.is_poisoned() {
            return Err(InteropError::Poisoned);
        }
        if !required_native_extensions()
            .iter()
            .all(|ext| device.extension_enabled(ext))
        {
            return Err(InteropError::Unsupported(
                "native DRM/external memory extensions not enabled",
            ));
        }
        if !matches_drm_device(device.physical(), drm) {
            return Err(InteropError::Unsupported(
                "Vulkan device is not the native DRM owner",
            ));
        }
        // Extension presence alone is insufficient: both binary SYNC_FD
        // directions must be supported for the native queue boundary.
        super::vulkan_sync_fd::check_sync_fd(&device)?;
        Ok(Self { device })
    }
    pub fn device(&self) -> &Rc<VulkanDevice> {
        &self.device
    }
    fn modifier_properties(
        &self,
        format: vk::Format,
    ) -> Result<Vec<vk::DrmFormatModifierPropertiesEXT>> {
        if self.device.is_poisoned() {
            return Err(InteropError::Poisoned);
        }
        let mut list = vk::DrmFormatModifierPropertiesListEXT::default();
        let mut props = vk::FormatProperties2::default().push_next(&mut list);
        // SAFETY: live matching physical device with enabled modifier extension.
        unsafe {
            self.device
                .instance()
                .get_physical_device_format_properties2(
                    self.device.physical_handle(),
                    format,
                    &mut props,
                );
        }
        let count = list.drm_format_modifier_count as usize;
        if count > MAX_MODIFIERS {
            return Err(InteropError::Unsupported("modifier count limit"));
        }
        if count == 0 {
            return Ok(Vec::new());
        }
        let mut out = vec![vk::DrmFormatModifierPropertiesEXT::default(); count];
        let mut list = vk::DrmFormatModifierPropertiesListEXT::default()
            .drm_format_modifier_properties(&mut out);
        let mut props = vk::FormatProperties2::default().push_next(&mut list);
        // SAFETY: the out slice and chain remain live for the native query.
        unsafe {
            self.device
                .instance()
                .get_physical_device_format_properties2(
                    self.device.physical_handle(),
                    format,
                    &mut props,
                );
        }
        let returned = list.drm_format_modifier_count as usize;
        if returned > count {
            return Err(InteropError::Unsupported("unstable modifier list"));
        }
        out.truncate(returned);
        Ok(out)
    }
    fn linear_blit_source(
        &self,
        format: vk::Format,
        modifier: u64,
        usage: vk::ImageUsageFlags,
    ) -> Result<bool> {
        if !usage.contains(vk::ImageUsageFlags::TRANSFER_SRC) {
            return Ok(false);
        }
        Ok(self.modifier_properties(format)?.iter().any(|item| {
            item.drm_format_modifier == modifier
                && item.drm_format_modifier_plane_count == 1
                && modifier_linear_blit_source(usage, item.drm_format_modifier_tiling_features)
        }))
    }
    fn supports(
        &self,
        size: Size,
        format: PackedFormat,
        modifier: u64,
        usage: vk::ImageUsageFlags,
        direction: ExternalDirection,
    ) -> Result<bool> {
        let dims = extent(size)?;
        validate_usage(usage)?;
        if !valid_modifier(modifier) {
            return Ok(false);
        }
        let features = required_modifier_features(usage);
        if !self.modifier_properties(format.vk)?.iter().any(|item| {
            item.drm_format_modifier == modifier
                && item.drm_format_modifier_plane_count == 1
                && item.drm_format_modifier_tiling_features.contains(features)
        }) {
            return Ok(false);
        }
        let mut drm = vk::PhysicalDeviceImageDrmFormatModifierInfoEXT::default()
            .drm_format_modifier(modifier)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        let mut external =
            vk::PhysicalDeviceExternalImageFormatInfo::default().handle_type(DMA_BUF);
        let info = vk::PhysicalDeviceImageFormatInfo2::default()
            .format(format.vk)
            .ty(vk::ImageType::TYPE_2D)
            .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
            .usage(usage)
            .push_next(&mut drm)
            .push_next(&mut external);
        let mut external_props = vk::ExternalImageFormatProperties::default();
        let mut props = vk::ImageFormatProperties2::default().push_next(&mut external_props);
        // SAFETY: exact create parameters and live pNext chains. Query only.
        match checked_native_vk(&self.device, unsafe {
            self.device
                .instance()
                .get_physical_device_image_format_properties2(
                    self.device.physical_handle(),
                    &info,
                    &mut props,
                )
        }) {
            Ok(()) => {}
            Err(InteropError::Vk(vk::Result::ERROR_FORMAT_NOT_SUPPORTED)) => return Ok(false),
            Err(error) => return Err(error),
        }
        let limit = props.image_format_properties;
        let external_props = external_props.external_memory_properties;
        Ok(external_props.compatible_handle_types.contains(DMA_BUF)
            && external_props
                .external_memory_features
                .contains(direction.feature())
            && limit.max_extent.width >= dims.width
            && limit.max_extent.height >= dims.height
            && limit.max_extent.depth >= 1
            && limit.max_mip_levels >= 1
            && limit.max_array_layers >= 1
            && limit.sample_counts.contains(vk::SampleCountFlags::TYPE_1))
    }
    /// Advertise only proven exact packed format/modifier/usage tuples. The
    /// caller intersects this with the target KMS plane's supported formats;
    /// an advertised tuple is not itself proof that the actual AddFB2 succeeds.
    pub fn formats(
        &self,
        size: Size,
        usage: vk::ImageUsageFlags,
        direction: ExternalDirection,
    ) -> Result<DmaBufFormats> {
        validate_usage(usage)?;
        let _ = extent(size)?;
        let mut result = DmaBufFormats::new();
        for fourcc in KNOWN_FORMATS {
            let format = packed_format(fourcc as u32).expect("known packed format");
            let mut supported = self
                .modifier_properties(format.vk)?
                .into_iter()
                .filter(|m| m.drm_format_modifier_plane_count == 1)
                .map(|m| m.drm_format_modifier)
                .collect::<Vec<_>>();
            supported.sort_unstable();
            supported.dedup();
            let mut checked = Vec::new();
            for modifier in supported {
                if self.supports(size, format, modifier, usage, direction)? {
                    checked.push(modifier);
                }
            }
            if !checked.is_empty() {
                result.insert(fourcc as u32, checked);
            }
        }
        Ok(result)
    }
    /// Validate this actual FD/layout using the same native checks for a
    /// fresh import and a different-inode positive GEM alias of an existing
    /// VkImage. Never treat the alias identity as permission to skip them.
    fn import_fd_properties(
        &self,
        attrs: &DmaBufAttributes,
        plane: DmaBufPlaneRef<'_>,
    ) -> Result<(u64, u32)> {
        super::vulkan_sync_fd::validate_dma_buf_fd(plane.fd)?;
        let storage_size = dma_buf_size(plane.fd)?;
        validate_plane(
            attrs.size(),
            attrs.modifier(),
            plane.offset,
            plane.stride,
            storage_size,
        )?;
        let mut fd_props = vk::MemoryFdPropertiesKHR::default();
        let memory_fd =
            ash::khr::external_memory_fd::Device::new(self.device.instance(), self.device.device());
        // SAFETY: the validated independent client descriptor remains live;
        // querying its external properties does not consume the descriptor.
        checked_native_vk(&self.device, unsafe {
            memory_fd.get_memory_fd_properties(DMA_BUF, plane.fd.as_raw_fd(), &mut fd_props)
        })?;
        Ok((storage_size, fd_props.memory_type_bits))
    }

    /// A positive same-GEM identity is supplied by the existing native
    /// importer/alias cache, not inferred here. Reuse only the exact
    /// original descriptor and memory type, with this FD's own positive
    /// DMA-BUF bounds/properties. No second VkImage or memory import.
    pub(crate) fn validate_existing_import_alias(
        &self,
        image: &ExternalImage,
        attrs: &DmaBufAttributes,
    ) -> Result<()> {
        let Some(layout) = image.imported_layout else {
            return Err(InteropError::Invalid("missing imported image layout"));
        };
        if self.device.is_poisoned() {
            return Err(InteropError::Poisoned);
        }
        if !Rc::ptr_eq(&image.device, &self.device)
            || image.exportable
            || !(image.usage == vk::ImageUsageFlags::SAMPLED
                || image.usage
                    == (vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST))
            || attrs.plane_count() != 1
            || attrs.size() != image.size
            || attrs.format() != image.fourcc
            || attrs.modifier() != image.modifier
            || attrs.y_inverted() != image.y_inverted
            || !self.supports(
                image.size,
                image.packed,
                image.modifier,
                image.usage,
                ExternalDirection::Import,
            )?
        {
            return Err(InteropError::Invalid(
                "incompatible imported image alias descriptor",
            ));
        }
        let plane = attrs
            .planes()
            .next()
            .ok_or(InteropError::Invalid("missing alias plane"))?;
        if plane.offset != layout.offset || plane.stride != layout.stride {
            return Err(InteropError::Invalid(
                "incompatible imported image alias layout",
            ));
        }
        let (storage_size, memory_types) = self.import_fd_properties(attrs, plane)?;
        let requirements = image.requirements();
        let bound_type = 1u32.checked_shl(layout.memory_type).unwrap_or(0);
        if requirements.size == 0
            || requirements.size > storage_size
            || requirements.memory_type_bits & memory_types & bound_type == 0
        {
            return Err(InteropError::Invalid(
                "alias FD cannot back the existing imported image",
            ));
        }
        Ok(())
    }

    /// Import the caller's existing DMA-BUF without consuming its plane fd.
    /// The imported image is external-owned, with its original contents;
    /// initialLayout=UNDEFINED at create is only a Vulkan placeholder. The
    /// first actual barrier must use FOREIGN acquisition, never discard bytes.
    pub fn import(
        &self,
        attrs: &DmaBufAttributes,
        usage: vk::ImageUsageFlags,
    ) -> Result<Rc<ExternalImage>> {
        validate_usage(usage)?;
        let size = attrs.size();
        let dims = extent(size)?;
        let packed = packed_format(attrs.format())
            .ok_or(InteropError::Unsupported("non-packed DRM format"))?;
        if attrs.plane_count() != 1
            || !self.supports(
                size,
                packed,
                attrs.modifier(),
                usage,
                ExternalDirection::Import,
            )?
        {
            return Err(InteropError::Unsupported(
                "external image format/modifier/plane count",
            ));
        }
        let plane = attrs
            .planes()
            .next()
            .ok_or(InteropError::Invalid("missing plane"))?;
        // The fresh import and a positive alias use exactly these native
        // FD/layout validation steps, not just a descriptor comparison.
        let (storage_size, memory_types) = self.import_fd_properties(attrs, plane)?;
        let plane_layouts = [vk::SubresourceLayout {
            offset: u64::from(plane.offset),
            row_pitch: u64::from(plane.stride),
            size: 0,
            array_pitch: 0,
            depth_pitch: 0,
        }];
        let mut drm = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
            .drm_format_modifier(attrs.modifier())
            .plane_layouts(&plane_layouts);
        let mut external = vk::ExternalMemoryImageCreateInfo::default().handle_types(DMA_BUF);
        let image_info = image_info(packed.vk, dims, usage)
            .push_next(&mut drm)
            .push_next(&mut external);
        let mut image = ExternalImage::create(
            self.device.clone(),
            &image_info,
            packed,
            size,
            attrs.format(),
            attrs.modifier(),
            usage,
            attrs.y_inverted(),
            false,
        )?;
        image.linear_blit_source = self.linear_blit_source(packed.vk, attrs.modifier(), usage)?;
        let requirements = image.requirements();
        if requirements.size > storage_size || requirements.size == 0 {
            return Err(InteropError::Invalid(
                "DMA-BUF smaller than Vulkan requirements",
            ));
        }
        let index = memory_type(&self.device, requirements.memory_type_bits & memory_types)?;
        let fd = plane.fd.try_clone_to_owned()?;
        let mut import = vk::ImportMemoryFdInfoKHR::default()
            .handle_type(DMA_BUF)
            .fd(fd.as_raw_fd());
        let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image.image);
        let allocation = vk::MemoryAllocateInfo::default()
            .allocation_size(requirements.size)
            .memory_type_index(index)
            .push_next(&mut import)
            .push_next(&mut dedicated);
        // SAFETY: requirements/FD intersection, dedicated image, exact external
        // handle type. Successful native call transfers the duplicate only.
        image.memory = checked_native_vk(&self.device, unsafe {
            self.device.device().allocate_memory(&allocation, None)
        })?;
        let _ = fd.into_raw_fd();
        image.bind_and_views()?;
        image.imported_layout = Some(ImportedPlaneLayout {
            offset: plane.offset,
            stride: plane.stride,
            memory_type: index,
        });
        Ok(Rc::new(image))
    }
    /// Allocate a Vulkan-owned export with a real explicit modifier selected
    /// from the caller's KMS-compatible allowlist. No GBM surface swap is used.
    /// The initial image has undefined contents and is owned locally.
    pub fn allocate_export(
        &self,
        size: Size,
        fourcc: u32,
        modifiers: &[u64],
        usage: vk::ImageUsageFlags,
    ) -> Result<Rc<ExternalImage>> {
        validate_usage(usage)?;
        let dims = extent(size)?;
        let packed =
            packed_format(fourcc).ok_or(InteropError::Unsupported("non-packed DRM format"))?;
        if modifiers.len() > MAX_MODIFIERS {
            return Err(InteropError::Invalid("modifier allowlist limit"));
        }
        let mut allowed = Vec::new();
        for &modifier in modifiers {
            if !allowed.contains(&modifier)
                && self.supports(size, packed, modifier, usage, ExternalDirection::Export)?
            {
                allowed.push(modifier);
            }
        }
        if allowed.is_empty() {
            return Err(InteropError::Unsupported("no common export modifier"));
        }
        let mut list =
            vk::ImageDrmFormatModifierListCreateInfoEXT::default().drm_format_modifiers(&allowed);
        let mut external = vk::ExternalMemoryImageCreateInfo::default().handle_types(DMA_BUF);
        let image_info = image_info(packed.vk, dims, usage)
            .push_next(&mut list)
            .push_next(&mut external);
        let mut image = ExternalImage::create(
            self.device.clone(),
            &image_info,
            packed,
            size,
            fourcc,
            allowed[0],
            usage,
            false,
            true,
        )?;
        let drm = ash::ext::image_drm_format_modifier::Device::new(
            self.device.instance(),
            self.device.device(),
        );
        let mut selected = vk::ImageDrmFormatModifierPropertiesEXT::default();
        // SAFETY: real image created with DRM_FORMAT_MODIFIER_EXT tiling.
        checked_native_vk(&self.device, unsafe {
            drm.get_image_drm_format_modifier_properties(image.image, &mut selected)
        })?;
        if !allowed.contains(&selected.drm_format_modifier) {
            return Err(InteropError::Invalid("driver chose unapproved modifier"));
        }
        image.modifier = selected.drm_format_modifier;
        image.linear_blit_source = self.linear_blit_source(packed.vk, image.modifier, usage)?;
        let requirements = image.requirements();
        let index = memory_type(&self.device, requirements.memory_type_bits)?;
        let mut export = vk::ExportMemoryAllocateInfo::default().handle_types(DMA_BUF);
        let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image.image);
        let allocation = vk::MemoryAllocateInfo::default()
            .allocation_size(requirements.size)
            .memory_type_index(index)
            .push_next(&mut export)
            .push_next(&mut dedicated);
        // SAFETY: exact dedicated external image and checked memory type.
        image.memory = checked_native_vk(&self.device, unsafe {
            self.device.device().allocate_memory(&allocation, None)
        })?;
        image.bind_and_views()?;
        Ok(Rc::new(image))
    }
}

fn image_info(
    format: vk::Format,
    extent: vk::Extent3D,
    usage: vk::ImageUsageFlags,
) -> vk::ImageCreateInfo<'static> {
    vk::ImageCreateInfo::default()
        .format(format)
        .image_type(vk::ImageType::TYPE_2D)
        .extent(extent)
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
        .usage(usage)
        .sharing_mode(vk::SharingMode::EXCLUSIVE)
        .initial_layout(vk::ImageLayout::UNDEFINED)
}
fn memory_type(device: &VulkanDevice, compatible: u32) -> Result<u32> {
    // Do not choose lazy or protected heaps for ordinary shared images.
    // SAFETY: physical device handle belongs to this instance.
    let properties = unsafe {
        device
            .instance()
            .get_physical_device_memory_properties(device.physical_handle())
    };
    let mut mask = compatible;
    for (i, ty) in properties
        .memory_types
        .iter()
        .take(properties.memory_type_count as usize)
        .enumerate()
    {
        if ty.property_flags.intersects(
            vk::MemoryPropertyFlags::PROTECTED | vk::MemoryPropertyFlags::LAZILY_ALLOCATED,
        ) {
            mask &= !(1 << i);
        }
    }
    device
        .find_memory_type(
            mask,
            vk::MemoryPropertyFlags::empty(),
            vk::MemoryPropertyFlags::DEVICE_LOCAL,
        )
        .map(|(index, _)| index)
        .ok_or(InteropError::Unsupported(
            "no compatible external memory type",
        ))
}

#[derive(Clone, Copy)]
struct ImportedPlaneLayout {
    offset: u32,
    stride: u32,
    memory_type: u32,
}

/// GPU image/view/memory ownership. An unsafe command recorder must retain
/// this object (and, for client content, its PreparedSample buffer claim)
/// until relevant queue operations have positively completed. Raw handle
/// getters do not submit work or transfer ownership.
pub struct ExternalImage {
    device: Rc<VulkanDevice>,
    image: vk::Image,
    memory: vk::DeviceMemory,
    sample_view: vk::ImageView,
    attachment_view: vk::ImageView,
    packed: PackedFormat,
    size: Size,
    fourcc: u32,
    modifier: u64,
    usage: vk::ImageUsageFlags,
    linear_blit_source: bool,
    y_inverted: bool,
    exportable: bool,
    imported_layout: Option<ImportedPlaneLayout>,
    metadata: TextureMetadata,
}
impl ExternalImage {
    #[allow(clippy::too_many_arguments)]
    fn create(
        device: Rc<VulkanDevice>,
        info: &vk::ImageCreateInfo<'_>,
        packed: PackedFormat,
        size: Size,
        fourcc: u32,
        modifier: u64,
        usage: vk::ImageUsageFlags,
        y_inverted: bool,
        exportable: bool,
    ) -> Result<Self> {
        // SAFETY: parameters were validated against real exact image properties.
        let image =
            checked_native_vk(&device, unsafe { device.device().create_image(info, None) })?;
        let metadata = TextureMetadata::default();
        metadata.content_opaque.set(!packed.pixels.has_alpha());
        Ok(Self {
            device,
            image,
            memory: vk::DeviceMemory::null(),
            sample_view: vk::ImageView::null(),
            attachment_view: vk::ImageView::null(),
            packed,
            size,
            fourcc,
            modifier,
            usage,
            linear_blit_source: false,
            y_inverted,
            exportable,
            imported_layout: None,
            metadata,
        })
    }
    fn requirements(&self) -> vk::MemoryRequirements {
        // SAFETY: valid nondisjoint live image, one memory plane.
        unsafe {
            self.device
                .device()
                .get_image_memory_requirements(self.image)
        }
    }
    fn bind_and_views(&mut self) -> Result<()> {
        // SAFETY: dedicated compatible memory at offset 0.
        checked_native_vk(&self.device, unsafe {
            self.device
                .device()
                .bind_image_memory(self.image, self.memory, 0)
        })?;
        if self.usage.contains(vk::ImageUsageFlags::SAMPLED) {
            let mut components = vk::ComponentMapping::default();
            if !self.packed.pixels.has_alpha() {
                components.a = vk::ComponentSwizzle::ONE;
            }
            self.sample_view = self.make_view(components, vk::ImageUsageFlags::SAMPLED)?;
        }
        if self.usage.contains(vk::ImageUsageFlags::COLOR_ATTACHMENT) {
            // Attachment views must use identity component swizzles. XRGB
            // alpha-one semantics belong to the separate sampled view.
            self.attachment_view = self.make_view(
                vk::ComponentMapping::default(),
                vk::ImageUsageFlags::COLOR_ATTACHMENT,
            )?;
        }
        Ok(())
    }
    fn make_view(
        &self,
        components: vk::ComponentMapping,
        usage: vk::ImageUsageFlags,
    ) -> Result<vk::ImageView> {
        let mut restricted = vk::ImageViewUsageCreateInfo::default().usage(usage);
        let info = vk::ImageViewCreateInfo::default()
            .image(self.image)
            .view_type(vk::ImageViewType::TYPE_2D)
            .format(self.packed.vk)
            .components(components)
            .subresource_range(color_range())
            .push_next(&mut restricted);
        // SAFETY: bound live image, exact view format, valid color aspect and usage subset.
        checked_native_vk(&self.device, unsafe {
            self.device.device().create_image_view(&info, None)
        })
    }
    pub fn device(&self) -> &Rc<VulkanDevice> {
        &self.device
    }
    pub fn image(&self) -> vk::Image {
        self.image
    }
    pub fn vk_format(&self) -> vk::Format {
        self.packed.vk
    }
    pub fn sample_view(&self) -> Option<vk::ImageView> {
        (self.sample_view != vk::ImageView::null()).then_some(self.sample_view)
    }
    pub fn attachment_view(&self) -> Option<vk::ImageView> {
        (self.attachment_view != vk::ImageView::null()).then_some(self.attachment_view)
    }
    pub fn modifier(&self) -> u64 {
        self.modifier
    }
    /// Receipt computed once from the exact selected DRM modifier (not the
    /// optimal/linear tiling features of a different image). The command
    /// owner still must prove acquisition and transition the image to the
    /// proper transfer layout. No per-frame native property query.
    pub fn supports_linear_blit_source(&self) -> bool {
        self.linear_blit_source && !self.device.is_poisoned()
    }
    pub fn y_inverted(&self) -> bool {
        self.y_inverted
    }
    /// Export only allocations originally created for export. New plane FD
    /// is an independently owned kernel reference; export itself does not
    /// prove content completion or FOREIGN ownership for KMS.
    pub fn export_attributes(&self) -> Result<DmaBufAttributes> {
        if self.device.is_poisoned() {
            return Err(InteropError::Poisoned);
        }
        if !self.exportable {
            return Err(InteropError::Unsupported(
                "image was imported, not allocated for export",
            ));
        }
        let memory_fd =
            ash::khr::external_memory_fd::Device::new(self.device.instance(), self.device.device());
        let info = vk::MemoryGetFdInfoKHR::default()
            .memory(self.memory)
            .handle_type(DMA_BUF);
        // SAFETY: live memory allocated with DMA_BUF export capability.
        let fd = owned_fd(checked_native_vk(&self.device, unsafe {
            memory_fd.get_memory_fd(&info)
        })?)?;
        let subresource = vk::ImageSubresource::default()
            .aspect_mask(vk::ImageAspectFlags::MEMORY_PLANE_0_EXT)
            .mip_level(0)
            .array_layer(0);
        // SAFETY: queried one-plane modifier and bound image.
        let layout = unsafe {
            self.device
                .device()
                .get_image_subresource_layout(self.image, subresource)
        };
        let offset = u32::try_from(layout.offset)
            .map_err(|_| InteropError::Unsupported("DRM plane offset exceeds u32"))?;
        let stride = u32::try_from(layout.row_pitch)
            .map_err(|_| InteropError::Unsupported("DRM plane stride exceeds u32"))?;
        validate_plane(
            self.size,
            self.modifier,
            offset,
            stride,
            dma_buf_size(std::os::fd::AsFd::as_fd(&fd))?,
        )?;
        Ok(DmaBufAttributes::new(
            self.size,
            self.fourcc,
            self.modifier,
            self.y_inverted,
            vec![DmaBufPlane { fd, offset, stride }],
        ))
    }
    /// This merely builds a barrier. For FOREIGN acquisition the caller must
    /// prove the corresponding external producer/release and exclude foreign
    /// access while Vulkan owns the image. Use NewlyAllocated only for freshly
    /// allocated, never published/exported storage, never client bytes.
    pub fn acquire_barrier(
        &self,
        origin: ImageOrigin,
        use_: ImageUse,
    ) -> Result<vk::ImageMemoryBarrier2<'static>> {
        if self.device.is_poisoned() {
            return Err(InteropError::Poisoned);
        }
        if !self.usage.contains(use_.usage())
            || (origin == ImageOrigin::NewlyAllocated && !self.exportable)
        {
            return Err(InteropError::Invalid("external image acquisition usage"));
        }
        let (stage, access, layout) = use_.scope();
        let (old, src, dst) = if origin == ImageOrigin::NewlyAllocated {
            (
                vk::ImageLayout::UNDEFINED,
                vk::QUEUE_FAMILY_IGNORED,
                vk::QUEUE_FAMILY_IGNORED,
            )
        } else {
            (
                vk::ImageLayout::GENERAL,
                vk::QUEUE_FAMILY_FOREIGN_EXT,
                self.device.queue_family(),
            )
        };
        Ok(vk::ImageMemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::NONE)
            .src_access_mask(vk::AccessFlags2::NONE)
            .dst_stage_mask(stage)
            .dst_access_mask(access)
            .old_layout(old)
            .new_layout(layout)
            .src_queue_family_index(src)
            .dst_queue_family_index(dst)
            .image(self.image)
            .subresource_range(color_range()))
    }
    /// Release to KMS/foreign API only after the matching GPU submission's
    /// completion (or attach its exported sync_file to KMS IN_FENCE_FD).
    pub fn release_barrier(&self, use_: ImageUse) -> Result<vk::ImageMemoryBarrier2<'static>> {
        if self.device.is_poisoned() {
            return Err(InteropError::Poisoned);
        }
        if !self.usage.contains(use_.usage()) {
            return Err(InteropError::Invalid("external image release usage"));
        }
        let (stage, access, layout) = use_.scope();
        Ok(vk::ImageMemoryBarrier2::default()
            .src_stage_mask(stage)
            .src_access_mask(access)
            .dst_stage_mask(vk::PipelineStageFlags2::NONE)
            .dst_access_mask(vk::AccessFlags2::NONE)
            .old_layout(layout)
            .new_layout(vk::ImageLayout::GENERAL)
            .src_queue_family_index(self.device.queue_family())
            .dst_queue_family_index(vk::QUEUE_FAMILY_FOREIGN_EXT)
            .image(self.image)
            .subresource_range(color_range()))
    }
}
impl Texture for ExternalImage {
    fn metadata(&self) -> &TextureMetadata {
        &self.metadata
    }
    fn size(&self) -> Size {
        self.size
    }
    fn format(&self) -> PixelFormat {
        self.packed.pixels
    }
}
impl Drop for ExternalImage {
    fn drop(&mut self) {
        let device = self.device.device();
        // SAFETY: all live asynchronous users are required to hold their own
        // Rc claim; partial construction may leave null handles. Destroy
        // views first, then image, then bound memory. No wait_idle in Drop.
        unsafe {
            if self.sample_view != vk::ImageView::null() {
                device.destroy_image_view(self.sample_view, None);
            }
            if self.attachment_view != vk::ImageView::null() {
                device.destroy_image_view(self.attachment_view, None);
            }
            device.destroy_image(self.image, None);
            if self.memory != vk::DeviceMemory::null() {
                device.free_memory(self.memory, None);
            }
        }
    }
}

fn color_range() -> vk::ImageSubresourceRange {
    vk::ImageSubresourceRange::default()
        .aspect_mask(vk::ImageAspectFlags::COLOR)
        .level_count(1)
        .layer_count(1)
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImageOrigin {
    NewlyAllocated,
    Foreign,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImageUse {
    Sampled,
    ColorAttachment,
    TransferRead,
    TransferWrite,
}
impl ImageUse {
    fn usage(self) -> vk::ImageUsageFlags {
        match self {
            Self::Sampled => vk::ImageUsageFlags::SAMPLED,
            Self::ColorAttachment => vk::ImageUsageFlags::COLOR_ATTACHMENT,
            Self::TransferRead => vk::ImageUsageFlags::TRANSFER_SRC,
            Self::TransferWrite => vk::ImageUsageFlags::TRANSFER_DST,
        }
    }
    fn scope(self) -> (vk::PipelineStageFlags2, vk::AccessFlags2, vk::ImageLayout) {
        match self {
            Self::Sampled => (
                vk::PipelineStageFlags2::FRAGMENT_SHADER,
                vk::AccessFlags2::SHADER_SAMPLED_READ,
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            ),
            Self::ColorAttachment => (
                vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
                vk::AccessFlags2::COLOR_ATTACHMENT_READ | vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
                vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            ),
            Self::TransferRead => (
                vk::PipelineStageFlags2::TRANSFER,
                vk::AccessFlags2::TRANSFER_READ,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            ),
            Self::TransferWrite => (
                vk::PipelineStageFlags2::TRANSFER,
                vk::AccessFlags2::TRANSFER_WRITE,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_blit_receipt_requires_usage_and_each_actual_modifier_feature() {
        let usage = vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC;
        let features = vk::FormatFeatureFlags::TRANSFER_SRC
            | vk::FormatFeatureFlags::BLIT_SRC
            | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR;
        assert!(modifier_linear_blit_source(usage, features));
        assert!(!modifier_linear_blit_source(
            vk::ImageUsageFlags::COLOR_ATTACHMENT,
            features
        ));
        for missing in [
            vk::FormatFeatureFlags::TRANSFER_SRC,
            vk::FormatFeatureFlags::BLIT_SRC,
            vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR,
        ] {
            assert!(!modifier_linear_blit_source(usage, features & !missing));
        }
    }
    #[test]
    fn native_device_loss_is_terminal_not_unsupported_modifier() {
        for (error, terminal) in [
            (vk::Result::ERROR_FORMAT_NOT_SUPPORTED, false),
            (vk::Result::ERROR_INVALID_EXTERNAL_HANDLE, false),
            (vk::Result::ERROR_OUT_OF_DEVICE_MEMORY, false),
            (vk::Result::ERROR_DEVICE_LOST, true),
        ] {
            let poisoned = std::cell::Cell::new(false);
            assert!(matches!(
                map_native_error(error, || poisoned.set(true)),
                InteropError::Vk(received) if received == error
            ));
            assert_eq!(poisoned.get(), terminal);
        }
    }

    #[test]
    fn packed_order_and_alpha_are_explicit() {
        assert_eq!(
            packed_format(Fourcc::Argb8888 as u32).unwrap().pixels,
            PixelFormat::Bgra8888
        );
        assert_eq!(
            packed_format(Fourcc::Xrgb8888 as u32).unwrap().pixels,
            PixelFormat::Bgrx8888
        );
        assert_eq!(
            packed_format(Fourcc::Abgr8888 as u32).unwrap().vk,
            vk::Format::R8G8B8A8_UNORM
        );
        assert!(
            !packed_format(Fourcc::Xbgr8888 as u32)
                .unwrap()
                .pixels
                .has_alpha()
        );
        assert!(packed_format(Fourcc::Nv12 as u32).is_none());
        assert!(packed_format(Fourcc::Xrgb2101010 as u32).is_none());
    }
    #[test]
    fn exact_linear_plane_bounds_and_implicit_rejection() {
        let linear = u64::from(Modifier::Linear);
        let size = Size::new(8, 4);
        assert!(validate_plane(size, linear, 16, 64, 240).is_ok());
        assert!(validate_plane(size, linear, 16, 64, 239).is_err());
        assert!(validate_plane(size, linear, 0, 31, 4096).is_err());
        assert!(validate_plane(size, u64::from(Modifier::Invalid), 0, 32, 4096).is_err());
        assert!(validate_plane(Size::new(0, 4), linear, 0, 32, 4096).is_err());
    }
    #[test]
    #[ignore = "requires an actual Vulkan loader; run explicitly in the private Mesa SDK"]
    fn offscreen_device_never_matches_unrelated_drm_fd() {
        use std::os::fd::AsFd;
        let device = VulkanDevice::open_offscreen().expect("actual Vulkan device");
        let file = std::fs::File::open("/dev/null").unwrap();
        assert!(!matches_drm_device(device.physical(), file.as_fd()));
        assert!(NativeInterop::new(device, file.as_fd()).is_err());
    }
    #[test]
    fn modifier_requires_actual_sampler_filter_blend_and_transfer_features() {
        let sampled = required_modifier_features(vk::ImageUsageFlags::SAMPLED);
        assert!(!vk::FormatFeatureFlags::SAMPLED_IMAGE.contains(sampled));
        assert!(sampled.contains(vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR));
        let rendered = required_modifier_features(
            vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC,
        );
        assert!(!vk::FormatFeatureFlags::COLOR_ATTACHMENT.contains(rendered));
        assert!(rendered.contains(
            vk::FormatFeatureFlags::COLOR_ATTACHMENT_BLEND | vk::FormatFeatureFlags::TRANSFER_SRC
        ));
    }
    #[test]
    fn only_real_texture_or_attachment_usages_admitted() {
        assert!(
            validate_usage(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_SRC)
                .is_ok()
        );
        assert!(validate_usage(vk::ImageUsageFlags::empty()).is_err());
        assert!(validate_usage(vk::ImageUsageFlags::TRANSFER_SRC).is_err());
        assert!(
            validate_usage(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::STORAGE).is_err()
        );
    }
}
