// SPDX-FileCopyrightText: 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Actual first Vulkan SDR scene renderer. Recorded scene operations are
//! executed by Vulkan graphics pipelines, not a CPU rasterizer or EGL.
//! Full repaint only until buffer-age/effect paths are ported. Native KMS,
//! foreign samples, HDR and unimplemented effects must never publish a
//! deceptively successful frame. The existing GLES renderer remains default.
#![allow(unsafe_code)]
use super::{
    capture_renderer::{CaptureWriteOutcome, PendingCaptureWrite},
    color_description::ColorDescription,
    damage::{K_GAUSSIAN_MAX_REACH, backdrop_quality, backdrop_support},
    dmabuf::{DmaBufAttributes, DmaBufDevice, DmaBufFormats, DmaBufPlane},
    foreign_storage::ForeignGemKey,
    gaussian_kernel::GaussianKernel,
    glass::{BackdropItem, GlassParams, GlassRim},
    output_render_context::OutputRenderContext,
    presentation::{PresentationContent, PresentationSubmission},
    renderer::{
        AnimationLandingTexture, AnimationSnapshot, AnimationSnapshotCallback,
        AnimationSnapshotRequest, Color, MappedRect, RenderState, Renderer, ShadowLobe,
        TextureUploader, WindowCorners, opaque_backdrop,
    },
    rounded_shape::{RoundedShape, continuous_corners},
    shape_mask::{ShapeRaster, rasterize_shape},
    sync_fence::{FenceStatus, SyncFence},
    texture::{PixelFormat, Texture, TextureMetadata},
    vulkan_device::{
        ForeignStorageClaim, ForeignStorageKey, Result, VulkanCommand, VulkanDevice, VulkanError,
        VulkanFenceProof, VulkanSubmission,
    },
    vulkan_dmabuf::{
        ExternalDirection, ExternalImage, ImageOrigin, ImageUse, InteropError, NativeInterop,
        matches_drm_device,
    },
    vulkan_image::{
        GuardedPixels, LocalImageBarrier, TARGET_FORMAT, VulkanBuffer, VulkanImage, VulkanTarget,
        VulkanTexture, bitmap_from_rgba, byte_len, mip_chain_bytes, mip_levels, record_readback,
        record_staged_uploads, transition_image,
    },
    vulkan_pipeline::{Blend, DescriptorPool, Pipelines, Program},
    vulkan_shaders as shader,
    vulkan_sync_fd::{
        CompletionSemaphore, ReservationAccess, attach_reservation_completion,
        reservation_dependencies, validate_dma_buf_fd,
    },
};
use crate::{
    backend::drm::{
        drm_framebuffer::{DrmFramebufferImporter, NativeGemAlias},
        scene_output_host::{DrawCompletion, NativeFrameRenderer},
        vulkan_composited_target::VulkanPoolCoordinator,
        vulkan_scanout::{IssuedSlot, RecordingSlot, ScanoutError},
    },
    compositor::{
        buffer::SampledBufferLease,
        dmabuf_buffer::{ImportedTexture, PreparedSample, capture_write_ready},
        surface::SurfaceBuffer,
    },
    scene::{
        node::{Node, NodeView},
        preview_privacy,
        scene::Scene,
    },
};
use ash::vk;
use lawn_toolkit::{
    base::{
        geometry::{Point, PointF, Rect, RectF, Size},
        region::Region,
        transform::AffineTransform,
    },
    ui::{bitmap::Bitmap, path::Path},
};
use smithay::backend::allocator::Fourcc;
use std::{
    any::Any,
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet, VecDeque},
    ops::Range,
    os::fd::BorrowedFd,
    rc::{Rc, Weak},
};

type Vertex = [f32; 4];
const TRIANGLES: [usize; 6] = [0, 1, 2, 2, 1, 3];
const MAX_DRAWS: usize = 16384;
// The same sixteen-quad bound as the source mapped-slice batching path.
// Logical draws and the complete expanded vertex budget remain unchanged.
const MAX_ADJACENT_DRAW_VERTICES: usize = 16 * 6;
// Expanded source triangles are bounded independently from draw descriptors.
// One 128x128 Genie grid is 98,304 vertices (~1.5 MiB), not 16,384 draws.
const MAX_VERTICES: usize = 1_048_576;
const MAX_NESTED_PASSES: usize = 256;
const MAX_NESTED_BYTES: usize = 512 * 1024 * 1024;
const MAX_NESTING: usize = 16;
// Match the bounded source scratch-cache size, and cap the actual Vulkan
// allocation sizes (including tiling/alignment), independently of the live
// recording's existing nested target budget.
const MAX_BLUR_SCRATCH_TARGETS: usize = 8;
const MAX_BLUR_SCRATCH_BYTES: u64 = 16 * 1024 * 1024;
const TRANSPARENT: Color = Color {
    r: 0.,
    g: 0.,
    b: 0.,
    a: 0.,
};

#[derive(Clone, Copy, Debug, PartialEq)]
struct ImportDescriptor {
    size: Size,
    fourcc: u32,
    modifier: u64,
    offset: u32,
    stride: u32,
    y_inverted: bool,
}
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum ImportAliasKey {
    Inode(ForeignStorageKey),
    Gem(ForeignGemKey),
}
/// Exact per-inode wrapper receipt. Canonical storage remains shared;
/// a weak peer index expires when that inode's last source retires,
/// even if another alias keeps the canonical image alive.
struct ImportSource<T> {
    key: ForeignStorageKey,
    owner: Rc<T>,
}
enum ImportAliasRef<T> {
    Owner(Weak<T>),
    Peer(Weak<ImportSource<T>>),
}
struct ImportAlias<T> {
    descriptor: ImportDescriptor,
    image: ImportAliasRef<T>,
}
/// One weak alias cache, with the original inode key plus an optional
/// positive same-file GEM key. Never infer distinct storage from a
/// different GEM handle or turn a failed optional PRIME into a rejected
/// otherwise valid native GPU import.
struct ImportAliases<T> {
    entries: HashMap<ImportAliasKey, ImportAlias<T>>,
}
impl<T> Default for ImportAliases<T> {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
        }
    }
}
impl<T> ImportAliases<T> {
    fn prune(&mut self) {
        self.entries.retain(|_, entry| match &entry.image {
            ImportAliasRef::Owner(image) => image.strong_count() != 0,
            ImportAliasRef::Peer(source) => source.strong_count() != 0,
        });
    }
    fn compatible(
        &self,
        key: ImportAliasKey,
        descriptor: ImportDescriptor,
    ) -> Result<Option<&ImportAlias<T>>> {
        let Some(entry) = self.entries.get(&key) else {
            return Ok(None);
        };
        if entry.descriptor != descriptor {
            return Err(VulkanError::Unsupported(
                "incompatible live DMA-BUF descriptor alias",
            ));
        }
        Ok(Some(entry))
    }
    fn lookup(
        &mut self,
        key: ForeignStorageKey,
        descriptor: ImportDescriptor,
    ) -> Result<Option<Rc<ImportSource<T>>>> {
        self.prune();
        let Some(entry) = self.compatible(ImportAliasKey::Inode(key), descriptor)? else {
            return Ok(None);
        };
        Ok(match &entry.image {
            ImportAliasRef::Owner(image) => image
                .upgrade()
                .map(|owner| Rc::new(ImportSource { key, owner })),
            ImportAliasRef::Peer(source) => source.upgrade(),
        })
    }
    fn lookup_gem(
        &mut self,
        key: ForeignGemKey,
        descriptor: ImportDescriptor,
    ) -> Result<Option<Rc<T>>> {
        self.prune();
        let Some(entry) = self.compatible(ImportAliasKey::Gem(key), descriptor)? else {
            return Ok(None);
        };
        match &entry.image {
            ImportAliasRef::Owner(image) => Ok(image.upgrade()),
            ImportAliasRef::Peer(_) => Err(VulkanError::Invalid("GEM alias cache owner")),
        }
    }
    fn remember(
        &mut self,
        key: ForeignStorageKey,
        descriptor: ImportDescriptor,
        image: &Rc<T>,
        gem: Option<ForeignGemKey>,
    ) -> Rc<ImportSource<T>> {
        self.entries.insert(
            ImportAliasKey::Inode(key),
            ImportAlias {
                descriptor,
                image: ImportAliasRef::Owner(Rc::downgrade(image)),
            },
        );
        if let Some(gem) = gem {
            self.entries.insert(
                ImportAliasKey::Gem(gem),
                ImportAlias {
                    descriptor,
                    image: ImportAliasRef::Owner(Rc::downgrade(image)),
                },
            );
        }
        Rc::new(ImportSource {
            key,
            owner: image.clone(),
        })
    }
    fn remember_peer(
        &mut self,
        key: ForeignStorageKey,
        descriptor: ImportDescriptor,
        image: &Rc<T>,
    ) -> Rc<ImportSource<T>> {
        let source = Rc::new(ImportSource {
            key,
            owner: image.clone(),
        });
        self.entries.insert(
            ImportAliasKey::Inode(key),
            ImportAlias {
                descriptor,
                image: ImportAliasRef::Peer(Rc::downgrade(&source)),
            },
        );
        source
    }
}
/// One actual imported VkImage, its original inode, and optional pinned
/// same-file GEM guard. Every proved descriptor alias uses this owner.
struct ImportedImage {
    image: Rc<ExternalImage>,
    inode: ForeignStorageKey,
    gem: Option<ImportedGem>,
}
/// A proved canonical image retains its original external reservation too.
/// A new same-GEM DMA-BUF may have a different reservation object; never
/// validate/attach only the new alias and silently skip the bound FD.
struct ImportedGem {
    receipt: NativeGemAlias,
    canonical_attrs: DmaBufAttributes,
}
impl ImportedGem {
    fn new(receipt: NativeGemAlias, attrs: &DmaBufAttributes) -> Option<Self> {
        let plane = attrs.planes().next()?;
        let canonical_attrs = DmaBufAttributes::new(
            attrs.size(),
            attrs.format(),
            attrs.modifier(),
            attrs.y_inverted(),
            vec![DmaBufPlane {
                fd: plane.fd.try_clone_to_owned().ok()?,
                offset: plane.offset,
                stride: plane.stride,
            }],
        );
        Some(Self {
            receipt,
            canonical_attrs,
        })
    }
    fn key(&self) -> ForeignGemKey {
        self.receipt.key()
    }
}

/// DmaBufDevice for the exact authorized native DRM/Vulkan adapter. Import
/// advertises only verified packed, sampled format/modifier tuples and checks
/// the actual size/stride/planes again for each new buffer. No GLES textures
/// or offscreen software device can enter this importer.
pub struct VulkanDmaBufDevice {
    interop: NativeInterop,
    formats: DmaBufFormats,
    capture_formats: DmaBufFormats,
    main_device: libc::dev_t,
    scanout_device: libc::dev_t,
    native_importer: Option<DrmFramebufferImporter>,
    aliases: ImportAliases<ImportedImage>,
}
impl VulkanDmaBufDevice {
    pub fn new(
        interop: NativeInterop,
        drm: BorrowedFd<'_>,
        probe_size: Size,
    ) -> std::result::Result<Self, InteropError> {
        if !matches_drm_device(interop.device().physical(), drm) {
            return Err(InteropError::Unsupported(
                "DMA-BUF feedback DRM owner mismatch",
            ));
        }
        let stat = rustix::fs::fstat(drm).map_err(std::io::Error::from)?;
        let scanout_device = stat.st_rdev;
        let main_device = interop
            .device()
            .physical()
            .render_node()
            .ok()
            .flatten()
            .map_or(scanout_device, |node| node.dev_id());
        let formats = interop.formats(
            probe_size,
            vk::ImageUsageFlags::SAMPLED,
            ExternalDirection::Import,
        )?;
        if formats.is_empty() {
            return Err(InteropError::Unsupported(
                "no native Vulkan sampled DMA-BUF formats",
            ));
        }
        // Only the private renderer's exact packed RGBA alpha format is a
        // raw copy destination. Query combined usage: the existing wl_buffer
        // import remains the same VkImage for sampling and capture writes.
        // Optional capture cannot make the ordinary sampled importer fail.
        let mut capture_formats = interop
            .formats(
                probe_size,
                vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST,
                ExternalDirection::Import,
            )
            .unwrap_or_default();
        capture_formats.retain(|format, modifiers| {
            *format == Fourcc::Abgr8888 as u32 && {
                modifiers.retain(|m| formats.get(format).is_some_and(|f| f.contains(m)));
                !modifiers.is_empty()
            }
        });
        Ok(Self {
            interop,
            formats,
            capture_formats,
            main_device,
            scanout_device,
            native_importer: None,
            aliases: ImportAliases::default(),
        })
    }
    /// Only the actual NativeBackendDevice owner supplies its same DRM
    /// file's existing importer. No second DRM fd or import registry.
    pub(crate) fn with_native_importer(mut self, importer: DrmFramebufferImporter) -> Self {
        self.native_importer = Some(importer);
        self
    }
}
impl DmaBufDevice for VulkanDmaBufDevice {
    fn supports_implicit_modifier(&self) -> bool {
        false
    }
    fn dma_buf_formats(&self) -> &DmaBufFormats {
        &self.formats
    }
    fn dma_buf_main_device(&self) -> libc::dev_t {
        self.main_device
    }
    fn dma_buf_scanout_device(&self) -> libc::dev_t {
        self.scanout_device
    }
    fn import_dma_buf(&mut self, attrs: &DmaBufAttributes) -> Option<Box<dyn Texture>> {
        if self.interop.device().is_poisoned()
            || attrs.plane_count() != 1
            || !self
                .formats
                .get(&attrs.format())
                .is_some_and(|modifiers| modifiers.contains(&attrs.modifier()))
        {
            return None;
        }
        let plane = attrs.planes().next()?;
        // A cache hit still must prove this is an actual DMA-BUF, not a
        // raw FD-number/inode shortcut. Identical description plus a live
        // imported image pins the same validated kernel storage lifetime.
        validate_dma_buf_fd(plane.fd).ok()?;
        let key = ForeignStorageKey::from_fd(plane.fd).ok()?;
        let descriptor = ImportDescriptor {
            size: attrs.size(),
            fourcc: attrs.format(),
            modifier: attrs.modifier(),
            offset: plane.offset,
            stride: plane.stride,
            y_inverted: attrs.y_inverted(),
        };
        // Same inode remains the original exact live cache path. Do not
        // add a PRIME ioctl for every repeated wrapper/import of that source.
        match self.aliases.lookup(key, descriptor) {
            Ok(Some(source)) => return Some(Box::new(VulkanImportedTexture::new(source))),
            Ok(None) => {}
            Err(_) => return None,
        }
        // A new inode may positively resolve to an already pinned GEM
        // object on the native DRM file. Optional PRIME failure is not a
        // GPU import failure, nor evidence that its storage is disjoint.
        let gem = self
            .native_importer
            .as_ref()
            .and_then(|importer| importer.retain_native_gem_alias(plane.fd));
        if let Some(receipt) = gem.as_ref() {
            match self.aliases.lookup_gem(receipt.key(), descriptor) {
                Ok(Some(owner)) => {
                    // Same descriptor and actual live handle guard are
                    // necessary, and this new FD independently satisfies
                    // native layout/bounds/bound-memory-type checks.
                    if !owner
                        .gem
                        .as_ref()
                        .is_some_and(|original| original.receipt.same_receipt(receipt))
                    {
                        return None;
                    }
                    self.interop
                        .validate_existing_import_alias(&owner.image, attrs)
                        .ok()?;
                    let source = self.aliases.remember_peer(key, descriptor, &owner);
                    return Some(Box::new(VulkanImportedTexture::new(source)));
                }
                Ok(None) => {}
                Err(_) => return None,
            }
        }
        let can_write = gem.is_some()
            && !attrs.y_inverted()
            && self
                .capture_formats
                .get(&attrs.format())
                .is_some_and(|modifiers| modifiers.contains(&attrs.modifier()));
        let sampled = vk::ImageUsageFlags::SAMPLED;
        let image = if can_write {
            match self
                .interop
                .import(attrs, sampled | vk::ImageUsageFlags::TRANSFER_DST)
            {
                Ok(image) => Ok(image),
                // An actual FD can satisfy sampled access but not combined
                // usage. Preserve its existing valid sampled-only import.
                Err(error)
                    if !self.interop.device().is_poisoned()
                        && !matches!(error, InteropError::Vk(vk::Result::ERROR_DEVICE_LOST)) =>
                {
                    self.interop.import(attrs, sampled)
                }
                Err(error) => Err(error),
            }
        } else {
            self.interop.import(attrs, sampled)
        };
        let image = match image {
            Ok(image) => image,
            Err(error) => {
                if matches!(error, InteropError::Vk(vk::Result::ERROR_DEVICE_LOST)) {
                    self.interop.device().poison();
                }
                return None;
            }
        };
        // An optional identity must also retain the original reservation
        // descriptor. If cloning it fails, keep the otherwise-valid
        // original inode-only import; never advertise unpinned proof.
        let gem = gem.and_then(|receipt| ImportedGem::new(receipt, attrs));
        let owner = Rc::new(ImportedImage {
            image,
            inode: key,
            gem,
        });
        let source = self.aliases.remember(
            key,
            descriptor,
            &owner,
            owner.gem.as_ref().map(ImportedGem::key),
        );
        Some(Box::new(VulkanImportedTexture::new(source)))
    }
}
struct VulkanImportedTexture {
    source: Rc<ImportSource<ImportedImage>>,
    // SurfaceNode may mutate opacity/label independently for each
    // committed buffer. The shared actual VkImage is storage, not surface
    // metadata, especially for aliased wl_buffer objects.
    metadata: TextureMetadata,
}
impl VulkanImportedTexture {
    fn new(source: Rc<ImportSource<ImportedImage>>) -> Self {
        let metadata = TextureMetadata::default();
        metadata
            .content_opaque
            .set(!source.owner.image.format().has_alpha());
        Self { source, metadata }
    }
    fn image(&self) -> &Rc<ExternalImage> {
        &self.source.owner.image
    }
}
impl Texture for VulkanImportedTexture {
    fn metadata(&self) -> &TextureMetadata {
        &self.metadata
    }
    fn size(&self) -> Size {
        self.image().size()
    }
    fn format(&self) -> PixelFormat {
        self.image().format()
    }
}
enum SampledImage {
    Local(Rc<VulkanImage>),
    Nearest(Rc<VulkanImage>),
    /// Exact mip image version and actual immutable LOD sampler selected at
    /// draw recording, not the texture wrapper's later mutable LOD hint.
    Mipped {
        image: Rc<VulkanImage>,
        sampler: vk::Sampler,
    },
    Foreign(Rc<ExternalImage>),
}
impl SampledImage {
    fn view(&self) -> Option<vk::ImageView> {
        match self {
            Self::Local(image) | Self::Nearest(image) | Self::Mipped { image, .. } => {
                Some(image.view())
            }
            Self::Foreign(image) => image.sample_view(),
        }
    }
    fn local_image(&self) -> Option<&Rc<VulkanImage>> {
        match self {
            Self::Local(image) | Self::Nearest(image) | Self::Mipped { image, .. } => Some(image),
            Self::Foreign(_) => None,
        }
    }
    fn sampler(&self, pipelines: &Pipelines) -> vk::Sampler {
        match self {
            Self::Mipped { sampler, .. } => *sampler,
            Self::Nearest(_) => pipelines.nearest_sampler(),
            _ => pipelines.sampler(),
        }
    }
    // Only ordinary immutable local upload versions with the pass's default
    // sampler. Never compact foreign claims, rendered/captured/transition
    // images, private scratch, or independently selected nearest/LOD samplers.
    fn same_adjacent_upload(&self, other: &Self) -> bool {
        matches!((self, other), (Self::Local(a), Self::Local(b))
            if Rc::ptr_eq(a, b)
                && a.levels() == 1
                && a.usage() == (vk::ImageUsageFlags::SAMPLED
                    | vk::ImageUsageFlags::TRANSFER_DST
                    | vk::ImageUsageFlags::TRANSFER_SRC))
    }
    fn retain(&self, owners: &mut Vec<Rc<dyn Any>>) {
        match self {
            Self::Local(image) | Self::Nearest(image) | Self::Mipped { image, .. } => {
                owners.push(image.clone())
            }
            Self::Foreign(image) => owners.push(image.clone()),
        }
    }
}
/// Every accepted committed attachment retains its exact PreparedSample
/// (including client storage lease). Multiple aliases must never acquire
/// competing VkImage layouts for one DMA-BUF at once.
struct ForeignRead {
    key: ForeignStorageKey,
    image: Rc<ExternalImage>,
    samples: Vec<Rc<PreparedSample>>,
    _claim: ForeignStorageClaim,
    // This exact positive GEM receipt outlives its arbiter claim even
    // when the last per-inode source sample retires.
    storage: Rc<ImportedImage>,
}
fn prove_ready(
    fence: &SyncFence,
    pending: &mut Vec<SyncFence>,
    reason: &'static str,
) -> Result<()> {
    match fence.status() {
        FenceStatus::Signaled => Ok(()),
        FenceStatus::Failed => Err(VulkanError::Invalid(reason)),
        FenceStatus::Pending => {
            pending.push(fence.duplicate());
            Err(VulkanError::NotReady(reason))
        }
    }
}
fn prove_reservation(attrs: &DmaBufAttributes, pending: &mut Vec<SyncFence>) -> Result<()> {
    let dependencies = reservation_dependencies(attrs, ReservationAccess::Write)
        .map_err(|_| VulkanError::Invalid("unproven exclusive DMA-BUF reservation"))?;
    prove_ready(&dependencies, pending, "exclusive DMA-BUF reservation")
}
fn prove_sample(sample: &PreparedSample, pending: &mut Vec<SyncFence>) -> Result<()> {
    prove_ready(sample.acquire(), pending, "applied DMA-BUF acquire")?;
    prove_reservation(sample.attributes(), pending)
}
impl ForeignRead {
    fn extra_canonical_attrs(&self) -> Option<&DmaBufAttributes> {
        // The normal original-inode draw already supplies this reservation
        // via its exact sample. Only a different-inode alias needs the
        // retained canonical FD in addition to its own actual acquires.
        self.storage
            .gem
            .as_ref()
            .filter(|_| {
                !self.samples.iter().any(|sample| {
                    sample
                        .texture()
                        .downcast_ref::<VulkanImportedTexture>()
                        .is_some_and(|texture| texture.source.key == self.storage.inode)
                })
            })
            .map(|gem| &gem.canonical_attrs)
    }
    fn attributes(&self) -> impl Iterator<Item = &DmaBufAttributes> {
        self.samples
            .iter()
            .map(|sample| sample.attributes())
            .chain(self.extra_canonical_attrs())
    }
    fn validate(&self, pending: &mut Vec<SyncFence>) -> Result<()> {
        for sample in &self.samples {
            prove_sample(sample, pending)?;
        }
        if let Some(canonical) = self.extra_canonical_attrs() {
            prove_reservation(canonical, pending)?;
        }
        Ok(())
    }
}
enum VertexBatch {
    Quad([Vertex; 6]),
    Mesh(Box<[Vertex]>),
}
impl From<[Vertex; 6]> for VertexBatch {
    fn from(vertices: [Vertex; 6]) -> Self {
        Self::Quad(vertices)
    }
}
impl VertexBatch {
    fn as_slice(&self) -> &[Vertex] {
        match self {
            Self::Quad(vertices) => vertices,
            Self::Mesh(vertices) => vertices,
        }
    }
}
struct Draw {
    vertices: VertexBatch,
    program: Program,
    uniforms: Vec<u8>,
    // VulkanTexture's owned image remains alive across submission. The
    // trait-object wrapper's caller is free to drop it after recording.
    textures: Vec<SampledImage>,
    blend: Blend,
    factor: f32,
    scissor: Option<Rect>,
}
impl Draw {
    fn same_adjacent_state(&self, other: &Self) -> bool {
        // These ordinary shaders consume vertex attributes, not draw or
        // primitive indices. Their triangle list has no restart, depth or
        // shader side effects; attachment blending preserves primitive order.
        matches!(self.program, Program::Color | Program::Texture)
            && matches!(self.blend, Blend::Copy | Blend::SourceOver)
            && self.program == other.program
            && self.blend == other.blend
            && self.factor.to_bits() == other.factor.to_bits()
            && self.scissor == other.scissor
            && self.uniforms == other.uniforms
            && self.textures.len() == other.textures.len()
            && self
                .textures
                .iter()
                .zip(&other.textures)
                .all(|(a, b)| a.same_adjacent_upload(b))
    }
}
#[derive(Clone, Copy)]
struct AuraRegion {
    rect: RectF,
    radius: f32,
    opacity: f32,
}
struct MaterialDraw<'a> {
    rect: RectF,
    lens: RectF,
    radius: f32,
    coverage: Rect,
    valid: Size,
    scissor: Rect,
    glass: &'a GlassParams,
    opacity: f32,
    shape: Option<&'a dyn Texture>,
    circular: bool,
    aura: &'a [AuraRegion],
}
/// The existing privacy-filtered capture path never publishes a sampleable
/// texture. Only the fixed compositor-owned animation snapshot may retain its
/// own independent landing image as an ordered local producer.
#[derive(Clone, Copy)]
enum PrivateReadbackKind {
    Capture,
    Animation { landing: bool },
}
enum PrivateCaptureSink {
    Pixels(Rc<VulkanPendingCapture>, PrivateReadbackKind),
    Gpu(Rc<VulkanPendingGpuCapture>),
}
impl PrivateCaptureSink {
    fn bind_proof(&self, proof: Rc<VulkanFenceProof>) {
        match self {
            Self::Pixels(pending, _) => pending.bind_proof(proof),
            Self::Gpu(pending) => pending.bind_proof(proof),
        }
    }
}
enum Operation {
    Clear(Color),
    // The optional source scene/privacy grant applies only to ordinary root
    // paint; all other draws keep their original one-command execution.
    Draw(Box<Draw>, Option<(u64, u64)>),
    Child(Box<Recording>),
    /// Ordered immutable mip generation after its exact base producer.
    Mipmaps {
        base: Rc<VulkanImage>,
        chain: Rc<VulkanImage>,
    },
    Capture(Box<Recording>, PrivateCaptureSink),
    Prefix(Box<PrefixCapture>),
}
impl Operation {
    fn draw(&self) -> Option<&Draw> {
        match self {
            Self::Draw(draw, _) => Some(draw),
            _ => None,
        }
    }
}

/// Index consecutive compatible commands in a single pass's existing
/// operation list. Every non-draw operation (including Clear, child, capture,
/// mip and prefix) breaks the run. This is only buffer/descriptor packing:
/// no draw moves, no scene/effect graph is changed, no new vertex copy.
fn adjacent_draw_runs(operations: &[Operation]) -> Vec<Range<usize>> {
    let current = preview_privacy::current().map(|privacy| (Node::mutations(), privacy));
    let mut runs: Vec<Range<usize>> = Vec::new();
    let mut vertices = 0;
    for (index, operation) in operations.iter().enumerate() {
        let Operation::Draw(draw, epoch) = operation else {
            continue;
        };
        let count = draw.vertices.as_slice().len();
        if let Some(run) = runs.last_mut()
            && run.end == index
            && epoch.is_some()
            && *epoch == current
            && vertices + count <= MAX_ADJACENT_DRAW_VERTICES
            && let Operation::Draw(first, first_epoch) = &operations[run.start]
            && epoch == first_epoch
            && first.same_adjacent_state(draw)
        {
            run.end += 1;
            vertices += count;
        } else {
            runs.push(index..index + 1);
            vertices = count;
        }
    }
    runs
}

/// Actual read of the already-rendered prefix, never attachment feedback.
/// The command recorder suspends rendering, writes a distinct captured
/// image, executes its ordered filter graph, and resumes with LOAD.
struct PrefixLayer {
    texture: Box<dyn Texture>,
    rect: RectF,
    mapping: Option<AffineTransform>,
}
struct PrefixCopy {
    source_index: usize,
    source: Rect,
    reduced: Size,
    image: Rc<VulkanImage>,
}
struct PrefixCapture {
    copies: Vec<PrefixCopy>,
    passes: Vec<Recording>,
}
enum RecordingTarget {
    Local(Rc<VulkanTarget>),
    Scanout(RecordingSlot),
}
impl RecordingTarget {
    fn size(&self) -> Size {
        match self {
            Self::Local(target) => target.size(),
            Self::Scanout(slot) => slot.image().size(),
        }
    }
    fn format(&self) -> vk::Format {
        match self {
            Self::Local(target) => target.image.format(),
            Self::Scanout(slot) => slot.image().vk_format(),
        }
    }
    fn image(&self) -> vk::Image {
        match self {
            Self::Local(target) => target.image.raw(),
            Self::Scanout(slot) => slot.image().image(),
        }
    }
    fn opaque_alpha(&self) -> bool {
        matches!(self, Self::Scanout(slot) if !slot.image().format().has_alpha())
    }
    fn supports_linear_blit_source(&self, device: &VulkanDevice) -> bool {
        match self {
            Self::Local(target) => {
                let props = unsafe {
                    device.instance().get_physical_device_format_properties(
                        device.physical_handle(),
                        target.image.format(),
                    )
                };
                props.optimal_tiling_features.contains(
                    vk::FormatFeatureFlags::TRANSFER_SRC
                        | vk::FormatFeatureFlags::BLIT_SRC
                        | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR,
                )
            }
            Self::Scanout(slot) => slot.image().supports_linear_blit_source(),
        }
    }
    fn view(&self) -> Option<vk::ImageView> {
        match self {
            Self::Local(target) => Some(target.image.view()),
            Self::Scanout(slot) => slot.image().attachment_view(),
        }
    }
    fn available(&self, device: &Rc<VulkanDevice>) -> bool {
        match self {
            Self::Local(target) => target.image.belongs_to(device) && !target.busy.get(),
            Self::Scanout(slot) => {
                Rc::ptr_eq(slot.image().device(), device) && self.view().is_some()
            }
        }
    }
    fn release_unsubmitted(&self) {
        if let Self::Local(target) = self {
            target.busy.set(false);
        }
        // Scanout RecordingSlot's Drop cancels its exact unsubmitted ticket.
    }
}
/// Exact source pass geometry, including nested fractional texture content.
/// The source framebuffer stack scales each pass's logical offset by the
/// current backdrop raster scale, with oriented physical viewport extents.
#[derive(Clone, Copy)]
struct BackdropGeometry {
    origin: PointF,
    content: Rect,
    transform: u32,
    texture_content: Option<RectF>,
    opaque_alpha: bool,
    blit_source: bool,
}
impl BackdropGeometry {
    fn offset(self, scale: f64) -> PointF {
        self.origin * scale
    }
    fn source_rect(self, scale: f64) -> Result<Rect> {
        let offset = self.offset(scale);
        let origin = Point::new(offset.x.round() as i32, offset.y.round() as i32);
        let size = if self.transform % 2 != 0 {
            self.content.size().transposed()
        } else {
            self.content.size()
        };
        if size.is_empty()
            || origin.x.checked_add(size.width).is_none()
            || origin.y.checked_add(size.height).is_none()
        {
            return Err(VulkanError::Invalid("backdrop source geometry"));
        }
        Ok(Rect::from_origin_size(origin, size))
    }
    fn physical_rect(self, area: Rect, scale: f64) -> Result<Rect> {
        let source = self.source_rect(scale)?;
        if area.is_empty() || !source.contains_rect(area) {
            return Err(VulkanError::Invalid("backdrop source region"));
        }
        let r = Rect::new(
            area.x() - source.x(),
            area.y() - source.y(),
            area.width(),
            area.height(),
        );
        let layout = source.size();
        // Exact source BackdropSource::framebuffer_rect orientation, but
        // Vulkan framebuffer coordinates are already top-left (no final
        // GL bottom-origin y inversion).
        let turned = match self.transform {
            0 => r,
            1 => Rect::new(
                r.y(),
                layout.width - r.x() - r.width(),
                r.height(),
                r.width(),
            ),
            2 => Rect::new(
                layout.width - r.x() - r.width(),
                layout.height - r.y() - r.height(),
                r.width(),
                r.height(),
            ),
            3 => Rect::new(
                layout.height - r.y() - r.height(),
                r.x(),
                r.height(),
                r.width(),
            ),
            _ => return Err(VulkanError::Invalid("backdrop source transform")),
        };
        let result = turned.translated(self.content.x(), self.content.y());
        if !self.content.contains_rect(result) {
            return Err(VulkanError::Invalid("physical backdrop source region"));
        }
        Ok(result)
    }
}
struct Recording {
    target: RecordingTarget,
    pipelines: Rc<Pipelines>,
    content: Rect,
    operations: Vec<Operation>,
    origin: PointF,
    transform: u32,
    texture_content: Option<RectF>,
    scissor: Rect,
    // Same-image LOAD is allowed only for a proven native slot repair.
    // The existing distinct-image nested previous-copy path is separate.
    preserve_current_contents: bool,
    native_damage_forced: bool,
    previous: Option<Rc<VulkanImage>>,
    publish_sample: bool,
    native_route: bool,
    prefix_root: bool,
    foreign_reads: Vec<Rc<ForeignRead>>,
    draws: usize,
}

/// Apply the common physical repair rectangle to the actual recording.
/// Production callers must have an accepted-slot content receipt; local
/// software tests exercise the same attachment LOAD/clear/scissor path.
fn apply_slot_repair(
    recording: &mut Recording,
    state: &mut RenderState,
    context: &OutputRenderContext,
    repaint: Rect,
    preserve: bool,
) {
    recording.preserve_current_contents = preserve;
    if preserve {
        recording.scissor = repaint.intersected(recording.content);
        state.paint_clip = crate::render::damage::logical_repaint(
            recording.scissor,
            context,
            recording.target.size(),
        );
    } else {
        recording.scissor = recording.content;
        state.paint_clip = None;
    }
}

impl Recording {
    fn backdrop_geometry(&self, device: &VulkanDevice) -> BackdropGeometry {
        BackdropGeometry {
            origin: self.origin,
            content: self.content,
            transform: self.transform,
            texture_content: self.texture_content,
            opaque_alpha: self.target.opaque_alpha(),
            blit_source: self.target.supports_linear_blit_source(device),
        }
    }
}
/// Records scene draw commands using the existing Renderer and TextureUploader
/// interfaces. No window-system ownership or KMS success is implied.
pub struct VulkanRenderer {
    device: Rc<VulkanDevice>,
    pipelines: Vec<(vk::Format, Rc<Pipelines>)>,
    capture_formats: DmaBufFormats,
    capture_device: libc::dev_t,
    capture_coordinator: Weak<VulkanPoolCoordinator>,
    state: RenderState,
    recording: Option<Recording>,
    failure: Option<VulkanError>,
    pending_acquires: Vec<SyncFence>,
    pending_images: Vec<Rc<VulkanImage>>,
    ancestors: Vec<BackdropGeometry>,
    nested_depth: usize,
    total_draws: usize,
    total_vertices: usize,
    total_passes: usize,
    nested_bytes: usize,
    blur_scratch: VecDeque<Rc<VulkanTarget>>,
    // The native source owner authorizes the ordinary root paint, not a
    // retained image/capture. Both actual scene/privacy epochs must hold.
    blur_scratch_epoch: Option<(u64, u64)>,
    outline: RoundedShape,
    outline_width: f64,
}
impl VulkanRenderer {
    pub fn new(device: Rc<VulkanDevice>) -> Result<Self> {
        let pipelines = vec![(TARGET_FORMAT, Pipelines::new(&device, TARGET_FORMAT)?)];
        Ok(Self {
            device,
            pipelines,
            capture_formats: DmaBufFormats::new(),
            capture_device: 0,
            capture_coordinator: Weak::new(),
            state: Default::default(),
            recording: None,
            failure: None,
            pending_acquires: Vec::new(),
            pending_images: Vec::new(),
            ancestors: Vec::new(),
            nested_depth: 0,
            total_draws: 0,
            total_vertices: 0,
            total_passes: 0,
            nested_bytes: 0,
            blur_scratch: VecDeque::new(),
            blur_scratch_epoch: None,
            outline: Default::default(),
            outline_width: 0.,
        })
    }
    pub(crate) fn with_native_capture_destination(
        mut self,
        importer: &VulkanDmaBufDevice,
        coordinator: &Rc<VulkanPoolCoordinator>,
    ) -> Self {
        if Rc::ptr_eq(importer.interop.device(), &self.device)
            && importer.native_importer.is_some()
            && !importer.capture_formats.is_empty()
            && !self.device.is_poisoned()
        {
            self.capture_formats = importer.capture_formats.clone();
            self.capture_device = importer.main_device;
            self.capture_coordinator = Rc::downgrade(coordinator);
        }
        self
    }
    pub(crate) fn capture_destination_formats(&self) -> &DmaBufFormats {
        static NONE: std::sync::OnceLock<DmaBufFormats> = std::sync::OnceLock::new();
        if self.device.is_poisoned()
            || self
                .capture_coordinator
                .upgrade()
                .is_none_or(|c| !c.allows_native_issue())
        {
            NONE.get_or_init(DmaBufFormats::default)
        } else {
            &self.capture_formats
        }
    }
    pub(crate) fn capture_destination_device(&self) -> libc::dev_t {
        if self.capture_destination_formats().is_empty() {
            0
        } else {
            self.capture_device
        }
    }
    pub(crate) fn valid_capture_destination(
        &self,
        buffer: &Rc<dyn SurfaceBuffer>,
        size: Size,
    ) -> bool {
        let Some(attrs) = buffer.scanout_attributes() else {
            return false;
        };
        self.in_frame()
            && !self.frame_failed()
            && self.recording.as_ref().is_some_and(|r| r.native_route)
            && self
                .capture_destination_formats()
                .get(&attrs.format())
                .is_some_and(|modifiers| modifiers.contains(&attrs.modifier()))
            && capture_destination(&self.device, buffer, size).is_some()
    }
    pub fn device(&self) -> &Rc<VulkanDevice> {
        &self.device
    }
    pub fn in_frame(&self) -> bool {
        self.recording.is_some()
    }
    pub fn frame_failed(&self) -> bool {
        self.failure.is_some() || self.device.is_poisoned()
    }
    /// Only an unsubmitted readiness failure may be retried on actual
    /// dependency/completion readiness. Unknown GPU proof is never retryable.
    pub fn retryable_frame_failure(&self) -> bool {
        !self.device.is_poisoned()
            && self
                .failure
                .as_ref()
                .is_some_and(VulkanError::is_retryable_gpu_dependency)
    }
    pub fn failure(&self) -> Option<&VulkanError> {
        self.failure.as_ref()
    }
    /// The owner registers these exact existing fences (and any outstanding
    /// native pool completions) before retrying. No periodic wait/poll loop.
    pub fn take_pending_acquires(&mut self) -> Vec<SyncFence> {
        std::mem::take(&mut self.pending_acquires)
    }
    pub fn tint_frame(&mut self, transform: super::color_transform::ColorTransform) {
        // Source tint_sdr_frame acts on the complete encoded native target,
        // not the logical content viewport, and multiplies RGB without
        // touching destination alpha. The caller must fully repaint first.
        if transform.is_identity() || !self.in_frame() || self.frame_failed() {
            return;
        }
        if self.reject_if_invalid() {
            return;
        }
        if self.nested_depth != 0 {
            self.unsupported("nested output color tint");
            return;
        }
        if ![transform.red, transform.green, transform.blue]
            .iter()
            .all(|value| value.is_finite())
        {
            self.fail(VulkanError::Invalid("non-finite SDR output tint"));
            return;
        }
        let recording = self.recording.as_ref().expect("active tint frame");
        if recording.preserve_current_contents {
            self.invalidate_frame();
            self.fail(VulkanError::NotReady(
                "native slot repair cannot apply full output tint",
            ));
            return;
        }
        if recording.previous.is_some() {
            self.unsupported("partial output color tint");
            return;
        }
        let size = recording.target.size();
        let Some(mut uniforms) = self.uniforms() else {
            self.fail(VulkanError::Invalid("SDR tint rounded clips"));
            return;
        };
        // EGL changes the actual GL viewport before applying current clips.
        // The Vulkan command executor mirrors that per-draw viewport.
        floats_at(
            &mut uniforms,
            shader::VIEWPORT_RECT,
            &[0., 0., size.width as f32, size.height as f32],
        );
        floats_at(
            &mut uniforms,
            shader::COLOR,
            &[transform.red, transform.green, transform.blue, 1.],
        );
        let corners = [
            [-1., -1., 0., 0.],
            [1., -1., 0., 0.],
            [-1., 1., 0., 0.],
            [1., 1., 0., 0.],
        ];
        self.record_draw(Draw {
            vertices: TRIANGLES.map(|i| corners[i]).into(),
            program: Program::Color,
            uniforms: uniforms.to_vec(),
            textures: Vec::new(),
            blend: Blend::Multiply,
            factor: 1.,
            scissor: Some(Rect::from(size)),
        });
    }
    pub fn invalidate_frame(&mut self) {
        // Source full-repaint debt invalidates every old slot stamp in this
        // pool. Local standalone/nested targets keep their prior behavior.
        let mut too_late = false;
        if let Some(recording) = self.recording.as_mut()
            && let RecordingTarget::Scanout(slot) = &mut recording.target
        {
            too_late = recording.preserve_current_contents && !recording.operations.is_empty();
            slot.invalidate_damage();
            recording.preserve_current_contents = false;
            recording.native_damage_forced = true;
            recording.scissor = recording.content;
        }
        self.state.paint_clip = None;
        if too_late {
            // An already clipped graph cannot be widened after culling.
            // Abort before submission and let the existing full retry run.
            self.fail(VulkanError::NotReady(
                "native slot repair invalidated after recording",
            ));
        }
    }
    pub fn cancel_frame(&mut self) {
        // Nothing in a Recording was submitted. Local CPU upload versions
        // owned by surviving textures remain staged for the next actual draw
        // (possibly on another output), regardless of applied SHM dirty debt.
        if let Some(recording) = self.recording.take() {
            recording.target.release_unsubmitted();
        }
        self.pending_images.clear();
        self.total_vertices = 0;
        self.state.paint_clip = None;
        self.state.replace_rounded_clips(Vec::new());
        self.outline_width = 0.;
    }
    fn fail(&mut self, error: VulkanError) {
        if matches!(error, VulkanError::Vk(vk::Result::ERROR_DEVICE_LOST)) {
            self.device.poison();
        }
        if self.failure.is_none() {
            self.failure = Some(error);
        }
    }
    fn unsupported(&mut self, reason: &'static str) {
        self.fail(VulkanError::Unsupported(reason));
    }
    pub fn begin_frame(&mut self, target: Rc<VulkanTarget>) -> bool {
        self.begin_recording(RecordingTarget::Local(target))
    }
    /// Record directly into the exact reserved native output image. There
    /// is no EGL swap, WSI surface, readback or intermediate CPU copy.
    /// The caller still owns the route and KMS/presentation ledger; this
    /// operation does not select Vulkan as a running desktop backend.
    pub fn begin_scanout_frame(&mut self, slot: RecordingSlot) -> bool {
        self.begin_recording(RecordingTarget::Scanout(slot))
    }
    fn pipeline_for(&mut self, format: vk::Format) -> Result<Rc<Pipelines>> {
        if let Some((_, pipeline)) = self.pipelines.iter().find(|(f, _)| *f == format) {
            return Ok(pipeline.clone());
        }
        if !matches!(
            format,
            vk::Format::R8G8B8A8_UNORM | vk::Format::B8G8R8A8_UNORM
        ) {
            return Err(VulkanError::Unsupported("native SDR attachment format"));
        }
        let pipeline = Pipelines::new(&self.device, format)?;
        self.pipelines.push((format, pipeline.clone()));
        Ok(pipeline)
    }
    fn begin_recording(&mut self, target: RecordingTarget) -> bool {
        if self.in_frame() {
            self.fail(VulkanError::Invalid("nested begin_frame"));
            return false;
        }
        self.failure = None;
        self.pending_acquires.clear();
        self.pending_images.clear();
        self.ancestors.clear();
        self.total_draws = 0;
        self.total_vertices = 0;
        self.total_passes = 1;
        self.nested_bytes = 0;
        self.blur_scratch_epoch = None;
        let ctx = self.state.output_context();
        let transform = ctx.transform;
        let p = ctx.logical_viewport.top_left();
        let origin = PointF::new(f64::from(p.x), f64::from(p.y));
        let size = target.size();
        let content = if ctx.native_content_rect.is_empty() {
            Rect::from(size)
        } else {
            ctx.native_content_rect
        };
        if self.device.is_poisoned() || !target.available(&self.device) {
            self.fail(VulkanError::Invalid(
                "target unavailable or device poisoned",
            ));
            return false;
        }
        if content.is_empty()
            || !Rect::from(size).contains_rect(content)
            || (!ctx.native_target_size.is_empty() && ctx.native_target_size != size)
            || !self.state.raster_scale().is_finite()
            || self.state.raster_scale() <= 0.
            || ctx.transform > 3
        {
            self.fail(VulkanError::Invalid("output context"));
            return false;
        }
        if self.state.color_managed() {
            self.unsupported("managed/HDR output");
            return false;
        }
        self.state.auth_ui_painted = false;
        self.state.paint_clip = None;
        self.state.replace_rounded_clips(Vec::new());
        self.outline_width = 0.;
        let pipelines = match self.pipeline_for(target.format()) {
            Ok(pipelines) => pipelines,
            Err(error) => {
                self.fail(error);
                return false;
            }
        };
        if let RecordingTarget::Local(target) = &target {
            target.busy.set(true);
        }
        let native_route = matches!(&target, RecordingTarget::Scanout(_));
        self.recording = Some(Recording {
            target,
            pipelines,
            content,
            operations: Vec::new(),
            origin,
            transform,
            texture_content: None,
            scissor: content,
            preserve_current_contents: false,
            native_damage_forced: false,
            previous: None,
            publish_sample: false,
            native_route,
            prefix_root: true,
            foreign_reads: Vec::new(),
            draws: 0,
        });
        true
    }
    /// Submit without CPU readback. This is actual asynchronous GPU work; a
    /// caller must await/check the returned completion before reuse. It is
    /// not a DRM framebuffer or presentation event.
    pub fn finish_frame(&mut self) -> Result<VulkanRenderedFrame> {
        self.submit(false)
    }
    /// Qualification/screenshot-like local readback, not an output commit.
    pub fn finish_frame_readback(&mut self) -> Result<Bitmap<'static>> {
        let mut submitted = self.submit(true)?;
        submitted.wait_for_completion()?;
        let buffer = submitted
            .readback
            .as_ref()
            .ok_or(VulkanError::Invalid("missing readback"))?;
        // SAFETY: wait_for_completion proved this exact GPU submission's
        // final transfer. The readback buffer is private to this submission.
        let mut bytes = unsafe { buffer.read_after_proof() }?;
        if submitted.target.image.format() == vk::Format::B8G8R8A8_UNORM {
            // Readback is canonical RGBA for both real attachment formats.
            for pixel in bytes.chunks_exact_mut(4) {
                pixel.swap(0, 2);
            }
        }
        let bitmap = bitmap_from_rgba(submitted.target.size(), &bytes);
        if bitmap.is_null() {
            Err(VulkanError::Invalid("readback bitmap"))
        } else {
            Ok(bitmap)
        }
    }
    fn take_recording(&mut self) -> Result<Recording> {
        let Some(recording) = self.recording.take() else {
            return Err(VulkanError::Invalid("no active frame"));
        };
        self.pending_images.clear();
        self.state.paint_clip = None;
        // Unbalanced clips indicate an invalid scene owner, not permission to
        // present an unmodified or incompletely clipped desktop.
        if !self.state.rounded_clips().is_empty() {
            self.state.replace_rounded_clips(Vec::new());
            self.fail(VulkanError::Invalid("unbalanced rounded clips"));
        }
        if self.frame_failed() {
            // No commands from this Recording have been queued.
            recording.target.release_unsubmitted();
            return Err(self.failure.clone().unwrap_or(VulkanError::Poisoned));
        }
        Ok(recording)
    }
    fn submit(&mut self, readback: bool) -> Result<VulkanRenderedFrame> {
        let recording = self.take_recording()?;
        let RecordingTarget::Local(target) = &recording.target else {
            return Err(VulkanError::Invalid(
                "scanout recording requires native submit",
            ));
        };
        let target = target.clone();
        match execute(&self.device, recording, readback) {
            Ok(frame) => Ok(frame),
            Err(error) => {
                // A failed queue submission poisons the device and
                // quarantines target and resources instead of reusing them.
                if !self.device.is_poisoned() {
                    target.busy.set(false);
                }
                self.fail(error.clone());
                Err(error)
            }
        }
    }
    /// Actual native submit transfers the unique slot into the output
    /// owner's independent GPU/KMS ledger. The issued slot may require
    /// asynchronous completion before its primary plane can be prepared.
    pub fn finish_scanout_frame(&mut self) -> std::result::Result<IssuedSlot, ScanoutError> {
        let recording = self.take_recording()?;
        if !matches!(&recording.target, RecordingTarget::Scanout(_)) {
            recording.target.release_unsubmitted();
            return Err(VulkanError::Invalid("local recording requires local submit").into());
        }
        let result = (|| -> std::result::Result<IssuedSlot, ScanoutError> {
            // Validate before consuming the recording and again immediately
            // before issuing its exact command. A rejected batch has never
            // entered the queue and its local claims retire normally.
            for read in &recording.foreign_reads {
                read.validate(&mut self.pending_acquires)?;
            }
            let recorded = record_commands(&self.device, recording)?;
            for read in &recorded.foreign_reads {
                read.validate(&mut self.pending_acquires)?;
            }

            let RecordingTarget::Scanout(slot) = recorded.target else {
                unreachable!("checked exact target kind");
            };
            // SAFETY: the shared recorder drew the complete extent or
            // the exact admitted repair of a positively retired slot,
            // acquired and released this exact image, and retained all
            // descriptors, textures and pipeline owners.
            // No other target or queue receives this command.
            let attrs: Vec<_> = recorded
                .foreign_reads
                .iter()
                .flat_map(|read| read.attributes())
                .collect();
            let issued = unsafe {
                slot.submit(recorded.command, &[], &attrs, recorded.retained, || {
                    // Queue acceptance, not GPU or KMS proof. Even if native
                    // completion export subsequently fails, these immutable
                    // local byte versions already entered this exact queue.
                    for image in &recorded.produced {
                        image.accept_submitted_sample();
                    }
                })
            }?;
            let proof = issued.gpu_proof();
            for capture in recorded.captures {
                capture.bind_proof(proof.clone());
            }
            Ok(issued)
        })();
        if let Err(error) = &result {
            // Preserve the typed safe retry reason only when nothing was
            // submitted; unknown/interoperability errors stay terminal.
            match error {
                ScanoutError::Vulkan(error) => self.fail(error.clone()),
                _ => self.fail(VulkanError::Invalid("native frame submission failed")),
            }
        }
        result
    }
    fn reject_if_invalid(&mut self) -> bool {
        if self.frame_failed() {
            return true;
        }
        if !self.in_frame() {
            self.fail(VulkanError::Invalid("draw outside frame"));
            return true;
        }
        if self.state.color_managed() {
            self.unsupported("managed/HDR draw");
            return true;
        }
        false
    }
    fn origin(&self) -> PointF {
        self.recording
            .as_ref()
            .map_or(PointF::default(), |recording| recording.origin)
    }
    fn quad(
        &self,
        rect: RectF,
        geometry: &AffineTransform,
        mapping: &AffineTransform,
    ) -> Option<[Vertex; 6]> {
        let recording = self.recording.as_ref()?;
        let scale = self.state.raster_scale();
        let transform = self.state.output_context().transform;
        let size = recording.content.size();
        let (w, h) = if transform == 1 || transform == 3 {
            (size.height, size.width)
        } else {
            (size.width, size.height)
        };
        let origin = self.origin();
        let corners = [
            rect.top_left(),
            rect.top_right(),
            rect.bottom_left(),
            rect.bottom_right(),
        ];
        let mut verts = [[0.; 4]; 4];
        for (i, p) in corners.into_iter().enumerate() {
            let point = geometry.map(p) - origin;
            let (x, y) = (
                point.x * scale / f64::from(w),
                point.y * scale / f64::from(h),
            );
            let (x, y) = match transform {
                1 => (y, 1. - x),
                2 => (1. - x, 1. - y),
                3 => (1. - y, x),
                _ => (x, y),
            };
            let uv = mapping.map(PointF::new((i % 2) as f64, (i / 2) as f64));
            // Preserve EGL logical geometry; Vulkan's positive-height
            // top-left viewport needs y=-1 at the upper edge, not GLES +1.
            verts[i] = [
                (2. * x - 1.) as f32,
                (2. * y - 1.) as f32,
                uv.x as f32,
                uv.y as f32,
            ];
            if !verts[i].iter().all(|v| v.is_finite()) {
                return None;
            }
        }
        Self::preserve_source_horizontal_ties(
            &mut verts,
            size,
            self.device.physical().limits().sub_pixel_precision_bits,
        )?;
        Some(TRIANGLES.map(|i| verts[i]))
    }
    /// The source GLES framebuffer convention includes a horizontal edge
    /// at the physical *bottom* sample center, while a positive-height
    /// Vulkan viewport uses the physical *top* edge rule. This is observable
    /// for exact fractional-pixel boundaries (e.g. y=1.5), not for ordinary
    /// geometry. Move only such a raster-quantized horizontal tie to the next
    /// physical Y subpixel and maintain the original affine UV plane. Never
    /// translate the whole scene or change its non-tied sample coordinates.
    fn preserve_source_horizontal_ties(
        vertices: &mut [Vertex; 4],
        size: Size,
        precision_bits: u32,
    ) -> Option<()> {
        let width = f64::from(size.width);
        let height = f64::from(size.height);
        if width <= 0. || height <= 0. {
            return None;
        }
        // Vulkan's actual raster precision, bounded by our f32 vertex
        // representation. Framebuffer origin is an integer pixel offset.
        let grid = 2f64.powi(precision_bits.clamp(4, 24) as i32);
        let physical = vertices.map(|v| {
            [
                (f64::from(v[0]) + 1.) * width * 0.5,
                (f64::from(v[1]) + 1.) * height * 0.5,
                f64::from(v[2]),
                f64::from(v[3]),
            ]
        });
        let snapped = physical.map(|v| (v[1] * grid).round());
        let mut tied = [false; 4];
        for (a, b) in [(0, 1), (1, 3), (3, 2), (2, 0)] {
            if snapped[a] == snapped[b] && snapped[a].rem_euclid(grid) == grid * 0.5 {
                tied[a] = true;
                tied[b] = true;
            }
        }
        if !tied.into_iter().any(|v| v) {
            return Some(());
        }
        let dx1 = physical[1][0] - physical[0][0];
        let dy1 = physical[1][1] - physical[0][1];
        let dx2 = physical[2][0] - physical[0][0];
        let dy2 = physical[2][1] - physical[0][1];
        let determinant = dx1 * dy2 - dx2 * dy1;
        if determinant == 0. {
            // A degenerate quad has no covered sample, and no unique UV plane.
            return Some(());
        }
        let slope = |component: usize| {
            (dx1 * (physical[2][component] - physical[0][component])
                - dx2 * (physical[1][component] - physical[0][component]))
                / determinant
        };
        let du_dy = slope(2);
        let dv_dy = slope(3);
        for i in 0..4 {
            if !tied[i] {
                continue;
            }
            let desired = (snapped[i] + 1.) / grid;
            let mut y = (2. * desired / height - 1.) as f32;
            // f32 encoding may collapse extremely fine subpixel steps.
            // Find the smallest next representable value that genuinely
            // crosses the tie; reject rather than shifting another row.
            for _ in 0..4 {
                let actual = (f64::from(y) + 1.) * height * 0.5;
                if (actual * grid).round() > snapped[i] {
                    break;
                }
                y = y.next_up();
            }
            let actual = (f64::from(y) + 1.) * height * 0.5;
            let delta = actual - physical[i][1];
            if !delta.is_finite()
                || delta <= 0.
                || delta >= 0.5
                || (actual * grid).round() <= snapped[i]
            {
                return None;
            }
            vertices[i][1] = y;
            // Affine UV value at the moved vertex, so interpolation at
            // every original physical sample center remains unchanged.
            vertices[i][2] = (physical[i][2] + du_dy * delta) as f32;
            vertices[i][3] = (physical[i][3] + dv_dy * delta) as f32;
            if !vertices[i].iter().all(|f| f.is_finite()) {
                return None;
            }
        }
        Some(())
    }
    fn uniforms(&self) -> Option<[u8; shader::DRAW_UNIFORM_SIZE]> {
        let recording = self.recording.as_ref()?;
        let clips = self.state.rounded_clips();
        if clips.len() > 16 {
            return None;
        }
        let mut out = [0; shader::DRAW_UNIFORM_SIZE];
        let scale = self.state.raster_scale();
        let origin = self.origin();
        let device = |shape: &RoundedShape| -> [f32; 4] {
            [
                ((shape.bounds.x() - origin.x) * scale) as f32,
                ((shape.bounds.y() - origin.y) * scale) as f32,
                (shape.bounds.width() * scale) as f32,
                (shape.bounds.height() * scale) as f32,
            ]
        };
        let radii = |shape: &RoundedShape| -> [f32; 2] {
            [
                (shape.radius * shape.radius_scale.width * scale) as f32,
                (shape.radius * shape.radius_scale.height * scale) as f32,
            ]
        };
        i32_at(
            &mut out,
            shader::OUTPUT_TRANSFORM,
            self.state.output_context().transform as i32,
        );
        f32_at(
            &mut out,
            shader::CONTINUOUS_CORNERS,
            f32::from(continuous_corners()),
        );
        f32_at(&mut out, shader::OUTLINE_WIDTH, self.outline_width as f32);
        floats_at(
            &mut out,
            shader::VIEWPORT_RECT,
            &[
                recording.content.x() as f32,
                recording.content.y() as f32,
                recording.content.width() as f32,
                recording.content.height() as f32,
            ],
        );
        let mut count = 0i32;
        for shape in clips {
            let mut bounds = device(shape);
            let radius = radii(shape);
            if bounds.iter().chain(radius.iter()).any(|f| !f.is_finite()) {
                return None;
            }
            if shape.excluded {
                if bounds[2] <= 0. || bounds[3] <= 0. {
                    continue;
                }
                bounds[2] = -bounds[2];
            }
            floats_at(
                &mut out,
                shader::CLIPS + count as usize * shader::CLIP_ARRAY_STRIDE,
                &bounds,
            );
            floats_at(
                &mut out,
                shader::CLIP_RADII + count as usize * shader::CLIP_ARRAY_STRIDE,
                &radius,
            );
            count += 1;
        }
        i32_at(&mut out, shader::CLIP_COUNT, count);
        floats_at(&mut out, shader::OUTLINE_BOUNDS, &device(&self.outline));
        floats_at(&mut out, shader::OUTLINE_RADIUS, &radii(&self.outline));
        Some(out)
    }
    fn record_draw(&mut self, draw: Draw) {
        // Reuse the native output's existing conservative ordinary root
        // scene/privacy proof. A nested, protected, capture, authentication,
        // or mutated scene can never lend its draw to an adjacent run.
        let batch_epoch = self
            .blur_scratch_epoch
            .filter(|_| self.ordinary_blur_scratch_scope());
        if let Some(recording) = &mut self.recording {
            if self.total_draws >= MAX_DRAWS {
                self.fail(VulkanError::Invalid(
                    "too many draws in a single unsubmitted frame",
                ));
                return;
            }
            let count = draw.vertices.as_slice().len();
            let Some(total) = self
                .total_vertices
                .checked_add(count)
                .filter(|total| *total <= MAX_VERTICES && count != 0 && count.is_multiple_of(3))
            else {
                self.fail(VulkanError::Invalid("frame vertex budget"));
                return;
            };
            recording.draws += 1;
            self.total_draws += 1;
            self.total_vertices = total;
            recording
                .operations
                .push(Operation::Draw(Box::new(draw), batch_epoch));
        }
    }
    fn fill_color(&mut self, rect: RectF, color: Color) {
        if self.reject_if_invalid() || rect.is_empty() {
            return;
        }
        if ![color.r, color.g, color.b, color.a]
            .iter()
            .all(|v| v.is_finite())
        {
            self.fail(VulkanError::Invalid("non-finite color"));
            return;
        }
        let Some(vertices) = self.quad(
            rect,
            &AffineTransform::default(),
            &AffineTransform::default(),
        ) else {
            self.fail(VulkanError::Invalid("geometry"));
            return;
        };
        let Some(mut uniforms) = self.uniforms() else {
            self.fail(VulkanError::Invalid("rounded clip uniforms"));
            return;
        };
        floats_at(
            &mut uniforms,
            shader::COLOR,
            &[
                color.r * color.a,
                color.g * color.a,
                color.b * color.a,
                color.a,
            ],
        );
        let blend =
            if color.a < 1. || !self.state.rounded_clips().is_empty() || self.outline_width > 0. {
                Blend::SourceOver
            } else {
                Blend::Copy
            };
        self.record_draw(Draw {
            vertices: vertices.into(),
            program: Program::Color,
            uniforms: uniforms.to_vec(),
            textures: Vec::new(),
            blend,
            factor: 1.,
            scissor: None,
        });
    }
    fn sample_ready(&self, image: &Rc<VulkanImage>) -> bool {
        image.has_pending_upload()
            || image.layout() == vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
            || self
                .pending_images
                .iter()
                .any(|pending| Rc::ptr_eq(pending, image))
    }
    fn content_mapping(&self, texture: &dyn Texture) -> AffineTransform {
        if let Some(texture) = texture.downcast_ref::<VulkanTexture>() {
            let content = texture.content_pixels();
            if !content.is_empty() {
                let size = texture.size();
                return AffineTransform::new(
                    content.width() / f64::from(size.width),
                    0.,
                    0.,
                    content.height() / f64::from(size.height),
                    content.x() / f64::from(size.width),
                    content.y() / f64::from(size.height),
                );
            }
        }
        AffineTransform::default()
    }
    fn reserve_nested(&mut self, size: Size) -> Result<()> {
        if self.total_passes >= MAX_NESTED_PASSES || self.nested_depth >= MAX_NESTING {
            return Err(VulkanError::Invalid("nested pass count/depth"));
        }
        let total = self
            .nested_bytes
            .checked_add(byte_len(size)?)
            .filter(|n| *n <= MAX_NESTED_BYTES)
            .ok_or(VulkanError::Invalid("nested target byte budget"))?;
        self.total_passes += 1;
        self.nested_bytes = total;
        Ok(())
    }
    fn nested_target(&mut self, size: Size) -> Result<Rc<VulkanTarget>> {
        self.reserve_nested(size)?;
        VulkanTarget::new(&self.device, size)
    }
    fn configure_blur_scratch_scope(&mut self, ordinary: bool, scene: &Scene) {
        // This only restricts cache lifetime. Existing capture and scene
        // owners retain their own eligibility/visibility rules. Inactive
        // excluded leaf effects which paint nothing do not veto reuse.
        fn protected_paint(node: &NodeView, wrapped: bool) -> bool {
            if !wrapped && !node.is_visible() && !node.paints_when_hidden() {
                return false;
            }
            if node.is_excluded_from_capture() {
                // A wrapper may reveal a hidden child or paint its
                // retained image rather than call an inert leaf directly.
                return wrapped || !node.is_idle_render_leaf();
            }
            let wrapped = wrapped || node.paints_subtree();
            node.children().iter().any(|child| {
                child
                    .with(|node| protected_paint(node, wrapped))
                    .unwrap_or(true)
            })
        }
        let epoch = Node::mutations();
        let privacy = preview_privacy::current();
        self.blur_scratch_epoch = if ordinary
            && !self.state.capturing
            && self.nested_depth == 0
            && !protected_paint(scene.root(), false)
            && Node::mutations() == epoch
            && preview_privacy::current() == privacy
        {
            privacy.map(|privacy| (epoch, privacy))
        } else {
            None
        };
        if self.blur_scratch_epoch.is_none() {
            // Only the optional cache references retire. Actual recordings
            // and in-flight/failed commands independently retain their images.
            self.blur_scratch.clear();
        }
    }
    fn ordinary_blur_scratch_scope(&self) -> bool {
        self.nested_depth == 0
            && !self.state.capturing
            && !self.state.auth_ui_painted
            && !self.device.is_poisoned()
            && self.blur_scratch_epoch.is_some_and(|(scene, privacy)| {
                Node::mutations() == scene && preview_privacy::current() == Some(privacy)
            })
    }
    fn ordinary_blur_scratch_target(&mut self, size: Size) -> Result<Rc<VulkanTarget>> {
        self.reserve_nested(size)?;
        if let Some(index) = self.blur_scratch.iter().position(|target| {
            // Every Recording pins its target and sampled images; the
            // submitted command retains both until the exact fence, or
            // quarantines them on unproved completion. Unique ownership
            // here therefore excludes aliases in the live graph, wrapper
            // owners and still-retained submissions without polling/waiting.
            Rc::strong_count(target) == 1
                && Rc::strong_count(&target.image) == 1
                && !target.busy()
                && target.size() == size
                && target.image.belongs_to(&self.device)
                && target.image.format() == TARGET_FORMAT
                && target.image.usage() == VulkanTarget::image_usage()
                && target.image.levels() == 1
                && target.image.is_private_blur_scratch()
                && !target.image.has_pending_upload()
                && matches!(
                    target.image.layout(),
                    vk::ImageLayout::UNDEFINED | vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
                )
        }) {
            let target = self.blur_scratch.remove(index).expect("matched scratch");
            self.blur_scratch.push_front(target.clone());
            return Ok(target);
        }
        let target = VulkanTarget::private_blur_scratch(&self.device, size)?;
        let bytes = target.image.allocation_bytes();
        if bytes <= MAX_BLUR_SCRATCH_BYTES {
            while self.blur_scratch.len() >= MAX_BLUR_SCRATCH_TARGETS
                || self
                    .blur_scratch
                    .iter()
                    .map(|t| t.image.allocation_bytes())
                    .sum::<u64>()
                    + bytes
                    > MAX_BLUR_SCRATCH_BYTES
            {
                self.blur_scratch.pop_back();
            }
            self.blur_scratch.push_front(target.clone());
        }
        Ok(target)
    }
    fn record_texture_pass(
        &mut self,
        texture: &mut Option<Box<dyn Texture>>,
        bounds: Rect,
        repaint: Rect,
        paint: &mut dyn FnMut(&mut dyn Renderer),
    ) -> Result<()> {
        if self.reject_if_invalid() || bounds.is_empty() {
            return Err(VulkanError::Invalid("invalid nested texture bounds"));
        }
        let scale = self.state.raster_scale();
        if !scale.is_finite() || scale <= 0. {
            return Err(VulkanError::Invalid("nested raster scale"));
        }
        // Source GlRenderPass fractional allocation and pixel-aligned
        // coverage, independent of current native output transform.
        let origin = self.state.output_context().logical_viewport.top_left();
        let origin = PointF::new(f64::from(origin.x), f64::from(origin.y));
        let device_rect = RectF::new(
            (f64::from(bounds.x()) - origin.x) * scale,
            (f64::from(bounds.y()) - origin.y) * scale,
            f64::from(bounds.width()) * scale,
            f64::from(bounds.height()) * scale,
        );
        let coverage = device_rect.to_enclosing_rect();
        let fractional = i32::from(scale != scale.floor());
        let size = Size::new(
            ((f64::from(bounds.width()) * scale).ceil() as i32)
                .checked_add(fractional)
                .ok_or(VulkanError::Invalid("nested texture width"))?,
            ((f64::from(bounds.height()) * scale).ceil() as i32)
                .checked_add(fractional)
                .ok_or(VulkanError::Invalid("nested texture height"))?,
        );
        let mut scissor = Rect::from(size);
        let mut previous = None;
        if !repaint.is_empty()
            && let Some(old) = texture
                .as_deref()
                .and_then(|t| t.downcast_ref::<VulkanTexture>())
            && old.rendered_target()
            && old.size() == size
            && old.image().belongs_to(&self.device)
            && self.sample_ready(&old.image())
        {
            let partial = RectF::new(
                (f64::from(repaint.x()) - origin.x) * scale,
                (f64::from(repaint.y()) - origin.y) * scale,
                f64::from(repaint.width()) * scale,
                f64::from(repaint.height()) * scale,
            )
            .to_enclosing_rect()
            .translated(-coverage.x(), -coverage.y())
            .intersected(scissor);
            if !partial.is_empty() && partial != scissor {
                scissor = partial;
                previous = Some(old.image());
            }
        }
        let target = self.nested_target(size)?;
        let image = target.image.clone();
        let mut output = self.state.output_context().clone();
        output.transform = 0;
        output.scale = scale;
        let clip = if previous.is_none() {
            bounds
        } else {
            bounds.intersected(repaint.adjusted(-1, -1, 1, 1))
        };
        let texture_content =
            device_rect.translated(-f64::from(coverage.x()), -f64::from(coverage.y()));
        let spec = NestedSpec {
            target,
            output,
            content: Rect::from(size),
            texture_content: Some(texture_content),
            origin: origin
                + PointF::new(
                    f64::from(coverage.x()) / scale,
                    f64::from(coverage.y()) / scale,
                ),
            scissor,
            clip: Some(clip),
            previous,
            publish_sample: true,
            isolated: false,
            share_foreign: false,
            clear_clips: false,
        };
        let child = self.record_nested(spec, |r| {
            paint(r);
            Ok(())
        })?;
        self.recording
            .as_mut()
            .ok_or(VulkanError::Invalid("lost parent pass"))?
            .operations
            .push(Operation::Child(Box::new(child)));
        self.pending_images.push(image.clone());
        *texture = Some(VulkanTexture::rendered(image, texture_content));
        Ok(())
    }
    fn record_nested(
        &mut self,
        spec: NestedSpec,
        paint: impl FnOnce(&mut Self) -> Result<()>,
    ) -> Result<Recording> {
        let mut guard = NestedGuard::new(self, spec, false)?;
        guard.renderer.clear(TRANSPARENT);
        paint(guard.renderer)?;
        guard.finish()
    }
    fn read_nested_image(
        &mut self,
        size: Size,
        paint: &mut dyn FnMut(&mut dyn Renderer),
    ) -> Result<Bitmap<'static>> {
        if self.reject_if_invalid() {
            return Err(VulkanError::Invalid("invalid private nested image"));
        }
        // Synchronous bitmap API: execute only an independent private GPU
        // graph. Do not flush or read the parent attachment, and never import
        // foreign client storage through this otherwise unscoped API.
        if self.recording.as_ref().is_some_and(|p| p.native_route) {
            return Err(VulkanError::Unsupported(
                "native capture requires the authorized capture owner",
            ));
        }
        let target = self.nested_target(size)?;
        let mut output = self.state.output_context().clone();
        output.transform = 0;
        output.scale = 1.;
        output.logical_viewport = Rect::from(size);
        output.native_target_size = size;
        output.native_content_rect = Rect::from(size);
        let recording = self.record_nested(
            NestedSpec {
                target,
                output,
                content: Rect::from(size),
                texture_content: None,
                origin: PointF::new(0., 0.),
                scissor: Rect::from(size),
                clip: None,
                previous: None,
                publish_sample: false,
                isolated: true,
                share_foreign: false,
                clear_clips: true,
            },
            |r| {
                paint(r);
                Ok(())
            },
        )?;
        let mut frame = execute(&self.device, recording, true)?;
        frame.wait_for_completion()?;
        let buffer = frame
            .readback
            .as_ref()
            .ok_or(VulkanError::Invalid("missing nested image readback"))?;
        let bytes = unsafe { buffer.read_after_proof() }?;
        let bitmap = bitmap_from_rgba(size, &bytes);
        if bitmap.is_null() {
            Err(VulkanError::Invalid("nested image readback bitmap"))
        } else {
            Ok(bitmap)
        }
    }
    /// Existing privacy-filtered painter only, never parent attachment
    /// copy/export. Native pending capture joins the *same* actual output
    /// command with shared committed sample/FOREIGN claims and uses its
    /// independent real VkFence receipt. Local qualification can retain a
    /// separately proved private submission. No client DMA destination.
    pub(crate) fn capture_owned_image_later(
        &mut self,
        output: &OutputRenderContext,
        size: Size,
        explicit: bool,
        mut paint: impl FnMut(&mut Self),
    ) -> Option<Rc<VulkanPendingCapture>> {
        if !self.in_frame() || self.frame_failed() || self.nested_depth != 0 {
            return None;
        }
        if self.recording.as_ref().is_some_and(|p| p.native_route) {
            return self
                .record_capture_in_frame(output, size, explicit, &mut paint)
                .ok();
        }
        let isolated = CaptureIsolation::new(self, false);
        let result = (|| -> Result<Rc<VulkanPendingCapture>> {
            let recording = isolated
                .renderer
                .record_owned_capture(output, size, explicit, false, &mut paint)?;
            let mut frame = execute(&isolated.renderer.device, recording, true)?;
            frame.wait_for_completion()?;
            let buffer = frame
                .readback
                .as_ref()
                .ok_or(VulkanError::Invalid("missing private readback"))?
                .clone();
            let pending = Rc::new(VulkanPendingCapture::new(buffer, size));
            pending.bind_proof(frame.submission.proof());
            Ok(pending)
        })();
        result.ok()
    }
    fn record_capture_in_frame(
        &mut self,
        output: &OutputRenderContext,
        size: Size,
        explicit: bool,
        paint: &mut dyn FnMut(&mut Self),
    ) -> Result<Rc<VulkanPendingCapture>> {
        if !self.in_frame() || self.frame_failed() || self.nested_depth != 0 {
            return Err(VulkanError::Invalid("private capture outside parent frame"));
        }
        let mut isolated = CaptureIsolation::new(self, true);
        let result = (|| -> Result<Rc<VulkanPendingCapture>> {
            // Allocate all fallible private storage before borrowing/moving
            // parent committed sample claims into the isolated painter.
            let bytes = byte_len(size)?;
            isolated.renderer.nested_bytes = isolated
                .renderer
                .nested_bytes
                .checked_add(bytes)
                .filter(|n| *n <= MAX_NESTED_BYTES)
                .ok_or(VulkanError::Invalid("private capture byte budget"))?;
            let buffer = VulkanBuffer::host(
                &isolated.renderer.device,
                bytes,
                vk::BufferUsageFlags::TRANSFER_DST,
            )?;
            let recording = isolated
                .renderer
                .record_owned_capture(output, size, explicit, true, paint)?;
            let pending = Rc::new(VulkanPendingCapture::new(buffer, size));
            // No further fallible work here: the exact capture graph and
            // additional applied reads retire or issue with parent frame.
            isolated
                .renderer
                .recording
                .as_mut()
                .expect("live capture parent")
                .operations
                .push(Operation::Capture(
                    Box::new(recording),
                    PrivateCaptureSink::Pixels(pending.clone(), PrivateReadbackKind::Capture),
                ));
            Ok(pending)
        })();
        if result.is_ok() {
            isolated.keep_budget = true;
        }
        result
    }
    pub(crate) fn record_capture_write(
        &mut self,
        output: &OutputRenderContext,
        size: Size,
        paint: impl FnOnce(&mut Self),
    ) -> Result<Rc<VulkanPendingGpuCapture>> {
        if !self.in_frame()
            || self.frame_failed()
            || self.nested_depth != 0
            || !self.recording.as_ref().is_some_and(|r| r.native_route)
        {
            return Err(VulkanError::Invalid(
                "native private write source outside output frame",
            ));
        }
        let mut isolated = CaptureIsolation::new(self, true);
        let mut paint = Some(paint);
        let recording =
            isolated
                .renderer
                .record_owned_capture(output, size, true, true, &mut |r| {
                    (paint.take().expect("one private capture painter"))(r)
                })?;
        let RecordingTarget::Local(target) = &recording.target else {
            unreachable!("private capture target");
        };
        let pending = Rc::new(VulkanPendingGpuCapture::new(
            isolated.renderer.device.clone(),
            target.image.clone(),
            isolated.renderer.capture_coordinator.clone(),
        ));
        isolated
            .renderer
            .recording
            .as_mut()
            .expect("live capture parent")
            .operations
            .push(Operation::Capture(
                Box::new(recording),
                PrivateCaptureSink::Gpu(pending.clone()),
            ));
        isolated.keep_budget = true;
        Ok(pending)
    }
    fn record_owned_capture(
        &mut self,
        output: &OutputRenderContext,
        size: Size,
        explicit: bool,
        share_foreign: bool,
        paint: &mut dyn FnMut(&mut Self),
    ) -> Result<Recording> {
        let content = if output.native_content_rect.is_empty() {
            Rect::from(size)
        } else {
            output.native_content_rect
        };
        if size.is_empty()
            || content.is_empty()
            || !Rect::from(size).contains_rect(content)
            || (!output.native_target_size.is_empty() && output.native_target_size != size)
            || !output.scale.is_finite()
            || output.scale <= 0.
            || output.transform > 3
            || output.has_hdr_content
            || output.color_mode != super::color_description::OutputColorMode::Sdr
        {
            return Err(VulkanError::Unsupported("private capture output context"));
        }
        let target = self.nested_target(size)?;
        let origin = output.logical_viewport.top_left();
        self.record_nested(
            NestedSpec {
                target,
                output: output.clone(),
                content,
                texture_content: None,
                origin: PointF::new(f64::from(origin.x), f64::from(origin.y)),
                scissor: content,
                clip: None,
                previous: None,
                publish_sample: false,
                isolated: true,
                share_foreign,
                clear_clips: explicit,
            },
            |r| {
                r.state.capturing = true;
                paint(r);
                Ok(())
            },
        )
    }
    /// CaptureRuntime's existing authorized, all-lit-head desk screenshotter
    /// invokes this only through the configured native output host. Unlike
    /// public screenshot capture this returns one compositor-owned GPU
    /// texture for the desk effect, does not read the current scanout image
    /// or allocate a display slot, and supplies no presentation authority.
    pub(crate) fn capture_transition_texture(
        &mut self,
        mut output: OutputRenderContext,
        paint: &mut dyn FnMut(&mut Self),
    ) -> Result<Box<dyn Texture>> {
        if self.device.is_poisoned() {
            return Err(VulkanError::Poisoned);
        }
        if self.in_frame() || self.nested_depth != 0 {
            return Err(VulkanError::Invalid(
                "desk capture while recording another frame",
            ));
        }
        if output.logical_viewport.is_empty() || output.transform > 3 {
            return Err(VulkanError::Invalid("desk capture output geometry"));
        }
        if output.has_hdr_content
            || output.color_mode != super::color_description::OutputColorMode::Sdr
        {
            return Err(VulkanError::Unsupported("managed desk transition capture"));
        }
        // Exact source upright snapshot geometry; use the actual native
        // content extent, not the monitor overscan margins or swapped axes.
        let mut size = if output.native_content_rect.is_empty() {
            output.native_target_size
        } else {
            if !Rect::from(output.native_target_size).contains_rect(output.native_content_rect) {
                return Err(VulkanError::Invalid("desk capture content rectangle"));
            }
            output.native_content_rect.size()
        };
        if output.transform % 2 != 0 {
            size = size.transposed();
        }
        output.native_target_size = size;
        output.native_content_rect = Rect::from(size);
        output.transform = 0;
        output.frame = 0;
        let target = VulkanTarget::new(&self.device, size)?;
        let guard = TransitionGuard::new(self);
        let r = &mut *guard.isolated.renderer;
        r.state.set_output_context(output);
        r.state
            .set_source_color_description(ColorDescription::default());
        r.state.capturing = true;
        if !r.begin_frame(target) {
            return Err(r.failure().cloned().unwrap_or(VulkanError::Poisoned));
        }
        // Same validated native importer, actual read claim and PRIVATE
        // root as ordinary scene recording, not a fabricated KMS target.
        let recording = r.recording.as_mut().expect("began private transition");
        recording.native_route = true;
        recording.publish_sample = true;
        r.clear(TRANSPARENT);
        paint(r);
        let recording = r.take_recording()?;
        // The standalone snapshot must finish before returning to the
        // input/desk operation. In particular, do not expose an unsubmitted
        // image or a foreign source claim to a later frame transaction.
        let image = execute_transition(&r.device, recording)?;
        Ok(VulkanTexture::transition(image))
    }
    /// Internal minimized-window readback only. The painter is deliberately
    /// fixed to one admitted compositor-owned rendered image, not to an
    /// arbitrary scene closure, output framebuffer, foreign surface or
    /// public capture destination. Its preceding local producer may live in
    /// this same root command; no parent attachment ancestor is readable.
    fn record_animation_snapshot(
        &mut self,
        texture: &dyn Texture,
        request: AnimationSnapshotRequest,
        on_ready: AnimationSnapshotCallback,
    ) -> Result<AnimationSnapshot> {
        if !<Self as Renderer>::animation_snapshot_available(self) {
            return Err(VulkanError::Invalid(
                "animation snapshot outside presented root",
            ));
        }
        let local = texture
            .downcast_ref::<VulkanTexture>()
            .filter(|texture| texture.rendered_target())
            .ok_or(VulkanError::Invalid(
                "animation snapshot requires compositor render target",
            ))?;
        let image = local.image();
        if !image.belongs_to(&self.device) || !self.sample_ready(&image) {
            return Err(VulkanError::Invalid("unproven animation snapshot source"));
        }
        let mut isolated = CaptureIsolation::new(self, true);
        let result = (|| -> Result<AnimationSnapshot> {
            let size = request.size;
            let bytes = byte_len(size)?;
            let r = &mut *isolated.renderer;
            r.nested_bytes = r
                .nested_bytes
                .checked_add(bytes)
                .filter(|n| *n <= MAX_NESTED_BYTES)
                .ok_or(VulkanError::Invalid("animation readback byte budget"))?;
            let buffer = VulkanBuffer::host(&r.device, bytes, vk::BufferUsageFlags::TRANSFER_DST)?;
            let target = r.nested_target(size)?;
            let landing_image = target.image.clone();
            let mut output = r.state.output_context().clone();
            output.transform = 0;
            output.scale = 1.;
            output.logical_viewport = Rect::from(size);
            output.native_target_size = size;
            output.native_content_rect = Rect::from(size);
            let child = {
                let mut guard = NestedGuard::new(
                    r,
                    NestedSpec {
                        target,
                        output,
                        content: Rect::from(size),
                        texture_content: None,
                        origin: PointF::new(0., 0.),
                        scissor: Rect::from(size),
                        clip: None,
                        previous: None,
                        publish_sample: false,
                        isolated: true,
                        share_foreign: false,
                        clear_clips: true,
                    },
                    true,
                )?;
                guard.renderer.clear(TRANSPARENT);
                guard.renderer.push_rounded_clip(request.body);
                guard.renderer.draw_texture_f(texture, request.target, 1.);
                guard.renderer.pop_rounded_clip();
                guard.finish()?
            };
            let pending = Rc::new(VulkanPendingCapture::new(buffer, size));
            // The native root will bind this exact private buffer to only
            // the actual accepted root VkFence. The landing version is
            // sampleable in this issuing graph only until matching present.
            let (landing, acceptance) = if request.landing {
                let texture =
                    VulkanTexture::rendered(landing_image.clone(), RectF::from(Rect::from(size)));
                let (landing, acceptance) = AnimationLandingTexture::pending(texture);
                r.pending_images.push(landing_image);
                (Some(landing), Some(acceptance))
            } else {
                (None, None)
            };
            r.recording
                .as_mut()
                .expect("animation snapshot root")
                .operations
                .push(Operation::Capture(
                    Box::new(child),
                    PrivateCaptureSink::Pixels(
                        pending.clone(),
                        PrivateReadbackKind::Animation {
                            landing: request.landing,
                        },
                    ),
                ));
            let participation = Rc::new(PresentationContent::default());
            participation.add(move |result| {
                // Invalid/discarded KMS generation must never map or publish
                // this private buffer. Valid presentation alone is not GPU
                // proof: take checks the exact accepted issuing VkFence.
                let delivered = if result.valid() {
                    let image = pending.take();
                    !image.is_null() && on_ready(&image)
                } else {
                    false
                };
                if let Some(acceptance) = acceptance {
                    acceptance.set(Some(delivered));
                }
            });
            r.state
                .presentation_submission
                .as_mut()
                .expect("animation snapshot presentation owner")
                .add(Some(&participation), false);
            Ok(AnimationSnapshot {
                immediate: None,
                landing,
            })
        })();
        if result.is_ok() {
            isolated.keep_budget = true;
        }
        result
    }
    /// The current source only requests mipmaps for compositor-owned window
    /// render targets (minimize/scale/landing). Uploaded/foreign textures
    /// retain their linear base rather than fabricating external mip support.
    fn mip_mutation_allowed(&self) -> bool {
        self.in_frame()
            && !self.frame_failed()
            && !self.state.capturing
            && !(self.nested_depth > 0
                && self.recording.as_ref().is_some_and(|pass| pass.prefix_root))
    }
    fn generate_local_mips(&mut self, texture: &dyn Texture) -> Result<()> {
        // An isolated private graph has its own pending producer set. It
        // must never clear a chain merely because an ordinary parent marker
        // is deliberately invisible, or change the parent's selected LOD.
        if !self.mip_mutation_allowed() {
            return Ok(());
        }
        let Some(local) = texture
            .downcast_ref::<VulkanTexture>()
            .filter(|t| t.rendered_target())
        else {
            return Ok(());
        };
        let base = local.image();
        if !base.belongs_to(&self.device)
            || !self.sample_ready(&base)
            || base.levels() != 1
            || !base.usage().contains(vk::ImageUsageFlags::TRANSFER_SRC)
        {
            return Ok(());
        }
        if let Some(existing) = local.mip_image() {
            if self.sample_ready(&existing) {
                return Ok(());
            }
            // A canceled/unissued marker never published shader-read layout.
            // The original base remains valid; a fresh request may rebuild.
            local.clear_mips();
        }
        let levels = mip_levels(base.size())?;
        if levels.len() < 2 {
            return Ok(()); // GL one-pixel chain equals base linear sampling.
        }
        if self.total_passes >= MAX_NESTED_PASSES || self.nested_depth >= MAX_NESTING {
            return Err(VulkanError::Invalid("mip generation pass budget"));
        }
        let bytes = self
            .nested_bytes
            .checked_add(mip_chain_bytes(base.size())?)
            .filter(|bytes| *bytes <= MAX_NESTED_BYTES)
            .ok_or(VulkanError::Invalid("mip generation byte budget"))?;
        let chain = VulkanImage::mip_chain(&self.device, &base)?;
        let recording = self
            .recording
            .as_mut()
            .ok_or(VulkanError::Invalid("mip generation without frame"))?;
        // Prove an actual trilinear sampler before admitting the marker. A
        // later draw selects/clamps its own immutable maximum LOD sampler.
        recording.pipelines.mip_sampler(chain.levels() - 1)?;
        recording.operations.push(Operation::Mipmaps {
            base,
            chain: chain.clone(),
        });
        self.total_passes += 1;
        self.nested_bytes = bytes;
        self.pending_images.push(chain.clone());
        local.install_mips(chain);
        Ok(())
    }
    fn sampled_texture(&self, texture: &dyn Texture) -> Result<(SampledImage, bool)> {
        if let Some(local) = texture.downcast_ref::<VulkanTexture>() {
            let image = local.image();
            if !image.belongs_to(&self.device) || !self.sample_ready(&image) {
                return Err(VulkanError::Invalid(
                    "texture owner or shader-readable layout",
                ));
            }
            if let Some(chain) = local
                .mip_image()
                .filter(|chain| chain.belongs_to(&self.device) && self.sample_ready(chain))
            {
                if let Some(recording) = &self.recording {
                    match recording.pipelines.mip_sampler(local.mip_max_lod(&chain)) {
                        Ok(sampler) => {
                            return Ok((
                                SampledImage::Mipped {
                                    image: chain,
                                    sampler,
                                },
                                false,
                            ));
                        }
                        Err(_) if self.device.is_poisoned() => return Err(VulkanError::Poisoned),
                        // Source generate/filter failure leaves linear base.
                        Err(_) => (),
                    }
                }
            }
            let sample = if local.nearest() {
                SampledImage::Nearest(image)
            } else {
                SampledImage::Local(image)
            };
            Ok((sample, false))
        } else if let Some(imported) = texture.downcast_ref::<VulkanImportedTexture>() {
            if !self.recording.as_ref().is_some_and(|recording| {
                recording
                    .foreign_reads
                    .iter()
                    .any(|read| Rc::ptr_eq(&read.image, imported.image()))
            }) {
                return Err(VulkanError::Invalid(
                    "external draw without applied sample claim",
                ));
            }
            Ok((
                SampledImage::Foreign(imported.image().clone()),
                imported.image().y_inverted(),
            ))
        } else {
            Err(VulkanError::Unsupported(
                "texture not owned by Vulkan backend",
            ))
        }
    }
    fn local_sample(&self, texture: &dyn Texture) -> Result<Rc<VulkanImage>> {
        let local = texture
            .downcast_ref::<VulkanTexture>()
            .ok_or(VulkanError::Unsupported(
                "effect requires local sampled texture",
            ))?;
        let image = local.image();
        if !image.belongs_to(&self.device) || !self.sample_ready(&image) {
            return Err(VulkanError::Invalid("effect sampled image has no producer"));
        }
        Ok(image)
    }
    #[allow(clippy::too_many_arguments)]
    fn record_crossfade(
        &mut self,
        from: &dyn Texture,
        from_target: RectF,
        to: &dyn Texture,
        to_target: RectF,
        blend: f32,
        alpha: f32,
        blend_mode: Blend,
    ) -> Result<()> {
        if self.reject_if_invalid()
            || self.state.source_color_description() != ColorDescription::default()
        {
            return Err(VulkanError::Unsupported("managed or invalid crossfade"));
        }
        if !blend.is_finite()
            || !alpha.is_finite()
            || from_target.is_empty()
            || to_target.is_empty()
        {
            return Err(VulkanError::Invalid("crossfade parameters"));
        }
        let (from_image, from_inverted) = self.sampled_texture(from)?;
        let (to_image, to_inverted) = self.sampled_texture(to)?;
        let bounds = from_target.united(to_target);
        let vertices = self
            .quad(
                bounds,
                &AffineTransform::default(),
                &AffineTransform::default(),
            )
            .ok_or(VulkanError::Invalid("crossfade geometry"))?;
        let rounded = self
            .uniforms()
            .ok_or(VulkanError::Invalid("crossfade rounded clips"))?;
        let mut uniforms = vec![0; shader::CROSSFADE_UNIFORM_SIZE];
        uniforms[..shader::FROM_TRANSFORM].copy_from_slice(&rounded[..shader::FROM_TRANSFORM]);
        let layer = |texture: &dyn Texture, target: RectF, inverted: bool| {
            let size = texture.size();
            let content = texture
                .downcast_ref::<VulkanTexture>()
                .map(|t| t.content_pixels())
                .unwrap_or_default();
            let (cx, cy, cw, ch) = if content.is_empty() {
                (0., 0., 1., 1.)
            } else {
                (
                    content.x() / f64::from(size.width),
                    content.y() / f64::from(size.height),
                    content.width() / f64::from(size.width),
                    content.height() / f64::from(size.height),
                )
            };
            let sx = (bounds.width() / target.width() * cw) as f32;
            let sy = (bounds.height() / target.height() * ch) as f32;
            let ox = ((bounds.x() - target.x()) / target.width() * cw + cx) as f32;
            let oy = ((bounds.y() - target.y()) / target.height() * ch + cy) as f32;
            if inverted {
                (
                    [sx, -sy, ox, 1. - oy],
                    [
                        cx as f32,
                        (1. - cy - ch) as f32,
                        (cx + cw) as f32,
                        (1. - cy) as f32,
                    ],
                )
            } else {
                (
                    [sx, sy, ox, oy],
                    [cx as f32, cy as f32, (cx + cw) as f32, (cy + ch) as f32],
                )
            }
        };
        let (ft, fb) = layer(from, from_target, from_inverted);
        let (tt, tb) = layer(to, to_target, to_inverted);
        if ft
            .iter()
            .chain(fb.iter())
            .chain(tt.iter())
            .chain(tb.iter())
            .any(|f| !f.is_finite())
        {
            return Err(VulkanError::Invalid("crossfade layer geometry"));
        }
        floats_at(&mut uniforms, shader::FROM_TRANSFORM, &ft);
        floats_at(&mut uniforms, shader::TO_TRANSFORM, &tt);
        floats_at(&mut uniforms, shader::FROM_BOUNDS, &fb);
        floats_at(&mut uniforms, shader::TO_BOUNDS, &tb);
        floats_at(
            &mut uniforms,
            shader::CROSSFADE_FLAGS,
            &[
                0.,
                f32::from(from.format().has_alpha() && !from.metadata().content_opaque.get()),
                0.,
                f32::from(to.format().has_alpha() && !to.metadata().content_opaque.get()),
            ],
        );
        f32_at(&mut uniforms, shader::CROSSFADE_BLEND, blend.clamp(0., 1.));
        f32_at(&mut uniforms, shader::CROSSFADE_ALPHA, alpha);
        self.record_draw(Draw {
            vertices: vertices.into(),
            program: Program::Crossfade,
            uniforms,
            textures: vec![from_image, to_image],
            blend: blend_mode,
            factor: 1.,
            scissor: None,
        });
        Ok(())
    }
    fn physical_sample_pass(
        &mut self,
        size: Size,
        paint: impl FnOnce(&mut Self) -> Result<()>,
    ) -> Result<Box<dyn Texture>> {
        let (child, texture) = self.physical_sample_recording(size, false, paint)?;
        self.recording
            .as_mut()
            .ok_or(VulkanError::Invalid("missing shadow parent"))?
            .operations
            .push(Operation::Child(Box::new(child)));
        Ok(texture)
    }
    fn physical_sample_recording(
        &mut self,
        size: Size,
        disposable_blur_intermediate: bool,
        paint: impl FnOnce(&mut Self) -> Result<()>,
    ) -> Result<(Recording, Box<dyn Texture>)> {
        let target = if disposable_blur_intermediate && self.ordinary_blur_scratch_scope() {
            self.ordinary_blur_scratch_target(size)?
        } else {
            self.nested_target(size)?
        };
        let image = target.image.clone();
        let mut output = self.state.output_context().clone();
        output.transform = 0;
        output.scale = 1.;
        output.logical_viewport = Rect::from(size);
        output.native_target_size = size;
        output.native_content_rect = Rect::from(size);
        let child = self.record_nested(
            NestedSpec {
                target,
                output,
                content: Rect::from(size),
                texture_content: Some(RectF::from(Rect::from(size))),
                origin: PointF::new(0., 0.),
                scissor: Rect::from(size),
                clip: Some(Rect::from(size)),
                previous: None,
                publish_sample: true,
                isolated: false,
                share_foreign: false,
                clear_clips: true,
            },
            paint,
        )?;
        self.pending_images.push(image.clone());
        Ok((
            child,
            VulkanTexture::rendered(image, RectF::from(Rect::from(size))),
        ))
    }
    fn record_blur(
        &mut self,
        texture: &dyn Texture,
        rect: RectF,
        extent: PointF,
        kernel: &GaussianKernel,
        step: [f32; 2],
        blend: Blend,
    ) -> Result<()> {
        let mapping = AffineTransform::new(extent.x, 0., 0., extent.y, 0., 1. - extent.y);
        self.record_clamped_blur(
            texture,
            rect,
            &mapping,
            kernel,
            step,
            [0., 0., 1., 1.],
            blend,
        )
    }
    #[allow(clippy::too_many_arguments)]
    fn record_clamped_blur(
        &mut self,
        texture: &dyn Texture,
        rect: RectF,
        mapping: &AffineTransform,
        kernel: &GaussianKernel,
        step: [f32; 2],
        clamp: [f32; 4],
        blend: Blend,
    ) -> Result<()> {
        if self.reject_if_invalid()
            || rect.is_empty()
            || kernel.count > 15
            || !kernel.center.is_finite()
            || step.iter().any(|v| !v.is_finite())
        {
            return Err(VulkanError::Invalid("invalid Gaussian pass"));
        }
        let image = self.local_sample(texture)?;
        let vertices = self
            .quad(rect, &AffineTransform::default(), mapping)
            .ok_or(VulkanError::Invalid("Gaussian pass geometry"))?;
        let mut uniforms = vec![0; shader::BLUR_UNIFORM_SIZE];
        floats_at(&mut uniforms, shader::BLUR_STEP, &step);
        f32_at(&mut uniforms, shader::BLUR_CENTER_WEIGHT, kernel.center);
        i32_at(&mut uniforms, shader::BLUR_TAP_COUNT, kernel.count as i32);
        floats_at(&mut uniforms, shader::BLUR_CLAMP, &clamp);
        for (i, tap) in kernel.taps[..2 * kernel.count].chunks_exact(2).enumerate() {
            floats_at(
                &mut uniforms,
                shader::BLUR_TAPS + i * shader::BLUR_TAP_STRIDE,
                tap,
            );
        }
        self.record_draw(Draw {
            vertices: vertices.into(),
            program: Program::Blur,
            uniforms,
            textures: vec![SampledImage::Local(image)],
            blend,
            factor: 1.,
            scissor: None,
        });
        Ok(())
    }
    #[allow(clippy::too_many_arguments)]
    fn prefix_filter(
        &mut self,
        input: &dyn Texture,
        input_valid: Size,
        output: Size,
        output_valid: Size,
        sigma: f32,
        horizontal: bool,
        disposable: bool,
        passes: &mut Vec<Recording>,
    ) -> Result<Box<dyn Texture>> {
        let source = input.size();
        if !Rect::from(source).contains_rect(Rect::from(input_valid))
            || !Rect::from(output).contains_rect(Rect::from(output_valid))
        {
            return Err(VulkanError::Invalid("backdrop valid filter extent"));
        }
        let step = if horizontal {
            [1. / source.width as f32, 0.]
        } else {
            [0., 1. / source.height as f32]
        };
        let kernel = GaussianKernel::new(sigma, K_GAUSSIAN_MAX_REACH);
        // Source GL valid rectangle is at the physical top of allocation;
        // canonical Vulkan images already use that top-left convention.
        let clamp = super::gaussian_kernel::gaussian_clamp(Rect::from(input_valid), source);
        let mapping = AffineTransform::from_scale(
            f64::from(input_valid.width) / f64::from(source.width),
            f64::from(input_valid.height) / f64::from(source.height),
        );
        let (recording, texture) = self.physical_sample_recording(output, disposable, |r| {
            r.record_clamped_blur(
                input,
                RectF::from(Rect::from(output_valid)),
                &mapping,
                &kernel,
                step,
                clamp,
                Blend::Copy,
            )
        })?;
        passes.push(recording);
        Ok(texture)
    }
    fn prefix_frost(
        &mut self,
        capture: &dyn Texture,
        reduced: Size,
        texel_sigma: f32,
        passes: &mut Vec<Recording>,
    ) -> Result<Box<dyn Texture>> {
        let factor = 2.max((texel_sigma / 6.).ceil() as i32);
        let ceil_div = |n: i32| 1 + (n - 1) / factor;
        let size = Size::new(ceil_div(reduced.width), ceil_div(reduced.height));
        let wide = Size::new(size.width, reduced.height);
        let prefilter = factor as f32 / 2.;
        let rest = (texel_sigma * texel_sigma - prefilter * prefilter)
            .max(0.)
            .sqrt()
            / factor as f32;
        let h = self.prefix_filter(capture, reduced, wide, wide, prefilter, true, true, passes)?;
        // The first vertical reduction is consumed only by the following
        // horizontal blur, just like the two disposable horizontal passes.
        // It is not the final material result and never escapes this graph.
        let v = self.prefix_filter(h.as_ref(), wide, size, size, prefilter, false, true, passes)?;
        let rh = self.prefix_filter(v.as_ref(), size, size, size, rest, true, true, passes)?;
        self.prefix_filter(rh.as_ref(), size, size, size, rest, false, false, passes)
    }
    fn record_material(&mut self, source: &dyn Texture, spec: MaterialDraw<'_>) -> Result<()> {
        if spec.rect.is_empty() || spec.scissor.is_empty() {
            return Ok(());
        }
        let scale = self.state.raster_scale();
        let image = self.local_sample(source)?;
        let shape = match spec.shape {
            Some(shape) => self.local_sample(shape)?,
            None => image.clone(),
        };
        let size = source.size();
        if spec.valid.is_empty()
            || !Rect::from(size).contains_rect(Rect::from(spec.valid))
            || !finite_glass(spec.glass)
        {
            return Err(VulkanError::Invalid(
                "invalid backdrop material image/parameters",
            ));
        }
        let rect = spec.rect.scaled(1. / scale);
        let vertices = self
            .quad(
                rect,
                &AffineTransform::default(),
                &AffineTransform::default(),
            )
            .ok_or(VulkanError::Invalid("backdrop geometry"))?;
        // Source adds rounded geometry for glass only when no custom shape
        // is present; mask shader handles its own plain rounded coverage.
        let added_clip = spec.glass.enabled && spec.shape.is_none();
        if added_clip {
            self.push_rounded_clip(RoundedShape {
                bounds: rect,
                radius: f64::from(spec.radius) / scale,
                ..Default::default()
            });
        }
        let clip_uniforms = self.uniforms();
        if added_clip {
            self.pop_rounded_clip();
        }
        let clip_uniforms = clip_uniforms.ok_or(VulkanError::Invalid("backdrop rounded clips"))?;
        let material = spec.glass;
        let share = [
            spec.valid.width as f32 / size.width as f32,
            spec.valid.height as f32 / size.height as f32,
        ];
        let sample = [
            ((spec.rect.x() - f64::from(spec.coverage.x())) as f32 / spec.coverage.width() as f32)
                * share[0],
            ((spec.rect.y() - f64::from(spec.coverage.y())) as f32 / spec.coverage.height() as f32)
                * share[1],
            spec.rect.width() as f32 / spec.coverage.width() as f32 * share[0],
            spec.rect.height() as f32 / spec.coverage.height() as f32 * share[1],
        ];
        let program = if material.enabled {
            Program::Glass
        } else {
            Program::Mask
        };
        let mut uniforms = vec![0; program.uniform_size()];
        uniforms[..shader::MASK_SAMPLE_RECT]
            .copy_from_slice(&clip_uniforms[..shader::MASK_SAMPLE_RECT]);
        if spec.circular {
            f32_at(&mut uniforms, shader::CONTINUOUS_CORNERS, 0.);
        }
        let shape_flag = f32::from(spec.shape.is_some());
        let dims = [spec.rect.width() as f32, spec.rect.height() as f32];
        if material.enabled {
            floats_at(&mut uniforms, shader::GLASS_SAMPLE_RECT, &sample);
            floats_at(&mut uniforms, shader::GLASS_SAMPLE_LIMIT, &share);
            floats_at(&mut uniforms, shader::GLASS_SIZE, &dims);
            floats_at(
                &mut uniforms,
                shader::GLASS_COVERAGE,
                &[spec.coverage.width() as f32, spec.coverage.height() as f32],
            );
            floats_at(
                &mut uniforms,
                shader::GLASS_BACKDROP_SIZE,
                &[spec.valid.width as f32, spec.valid.height as f32],
            );
            f32_at(&mut uniforms, shader::GLASS_RADIUS, spec.radius);
            f32_at(
                &mut uniforms,
                shader::GLASS_BEVEL,
                (f64::from(material.bevel.max(0.)) * scale) as f32,
            );
            f32_at(
                &mut uniforms,
                shader::GLASS_DEPTH,
                (f64::from(material.depth.max(0.)) * scale) as f32,
            );
            f32_at(
                &mut uniforms,
                shader::GLASS_ETA,
                1. / material.ior.max(1.001),
            );
            f32_at(
                &mut uniforms,
                shader::GLASS_PROFILE,
                material.profile.max(1.01),
            );
            f32_at(
                &mut uniforms,
                shader::GLASS_DISPLACEMENT,
                (f64::from(material.displacement) * scale) as f32,
            );
            f32_at(
                &mut uniforms,
                shader::GLASS_CHROMA,
                material.chroma.clamp(0., 1.),
            );
            let angle = (f64::from(material.light_angle) * std::f64::consts::PI / 180.) as f32;
            let light = [angle.cos(), angle.sin(), 0.38];
            let length = (light[0] * light[0] + light[1] * light[1] + light[2] * light[2]).sqrt();
            floats_at(
                &mut uniforms,
                shader::GLASS_LIGHT,
                &[light[0] / length, light[1] / length, light[2] / length],
            );
            floats_at(
                &mut uniforms,
                shader::GLASS_SPECULAR,
                &[
                    material.specular_intensity.max(0.),
                    material.shininess.max(1.),
                    material.sheen.max(0.),
                ],
            );
            floats_at(
                &mut uniforms,
                shader::GLASS_AMBIENT,
                &[
                    material.ambient_occlusion.clamp(0., 1.),
                    (f64::from(material.ambient_occlusion_radius.max(0.001)) * scale) as f32,
                ],
            );
            f32_at(
                &mut uniforms,
                shader::GLASS_SATURATION,
                material.saturation.max(0.),
            );
            floats_at(
                &mut uniforms,
                shader::GLASS_RIM,
                &[material.rim.clamp(0., 1.), 1f32.max(scale as f32)],
            );
            f32_at(
                &mut uniforms,
                shader::GLASS_RIM_REFLECTS,
                f32::from(material.rim_style == GlassRim::Reflection),
            );
            f32_at(
                &mut uniforms,
                shader::GLASS_OPACITY,
                spec.opacity.clamp(0., 1.),
            );
            floats_at(
                &mut uniforms,
                shader::GLASS_TINT,
                &[
                    material.tint_red,
                    material.tint_green,
                    material.tint_blue,
                    material.tint_alpha.clamp(0., 1.),
                ],
            );
            floats_at(
                &mut uniforms,
                shader::GLASS_LENS,
                &[
                    (spec.lens.x() - spec.rect.x()) as f32,
                    (spec.lens.y() - spec.rect.y()) as f32,
                    spec.lens.width() as f32,
                    spec.lens.height() as f32,
                ],
            );
            f32_at(&mut uniforms, shader::GLASS_HAS_SHAPE, shape_flag);
        } else {
            floats_at(&mut uniforms, shader::MASK_SAMPLE_RECT, &sample);
            floats_at(&mut uniforms, shader::MASK_SIZE, &dims);
            f32_at(&mut uniforms, shader::MASK_RADIUS, spec.radius);
            f32_at(
                &mut uniforms,
                shader::MASK_OPACITY,
                spec.opacity.clamp(0., 1.),
            );
            let clamp = super::gaussian_kernel::gaussian_clamp(Rect::from(spec.valid), size);
            floats_at(&mut uniforms, shader::MASK_CLAMP, &clamp);
            f32_at(&mut uniforms, shader::MASK_HAS_SHAPE, shape_flag);
            f32_at(
                &mut uniforms,
                shader::MASK_FILL_MODE,
                material.fill_mode as f32,
            );
            floats_at(&mut uniforms, shader::MASK_FILL_TINT, &material.fill_tint);
            floats_at(&mut uniforms, shader::MASK_FILL_COLOR, &material.fill_color);
            i32_at(
                &mut uniforms,
                shader::MASK_AURA_COUNT,
                spec.aura.len() as i32,
            );
            f32_at(
                &mut uniforms,
                shader::MASK_AURA_SPREAD,
                (f64::from(material.aura_spread) * scale) as f32,
            );
            for (i, region) in spec.aura.iter().enumerate() {
                floats_at(
                    &mut uniforms,
                    shader::MASK_AURA_RECTS + i * shader::MASK_AURA_STRIDE,
                    &[
                        region.rect.x() as f32,
                        region.rect.y() as f32,
                        region.rect.width() as f32,
                        region.rect.height() as f32,
                    ],
                );
                floats_at(
                    &mut uniforms,
                    shader::MASK_AURA_PARAMS + i * shader::MASK_AURA_STRIDE,
                    &[region.radius, region.opacity],
                );
            }
        }
        self.record_draw(Draw {
            vertices: vertices.into(),
            program,
            uniforms,
            textures: vec![SampledImage::Local(image), SampledImage::Local(shape)],
            blend: Blend::SourceOver,
            factor: 1.,
            scissor: Some(spec.scissor),
        });
        Ok(())
    }
    fn prefix_copy_image(
        &mut self,
        source_index: usize,
        source: Rect,
        reduced: Size,
        allocated: Size,
        opaque_alpha: bool,
        copies: &mut Vec<PrefixCopy>,
    ) -> Result<Rc<VulkanImage>> {
        self.reserve_nested(allocated)?;
        let image = VulkanImage::sampled_capture(&self.device, allocated, opaque_alpha)?;
        self.pending_images.push(image.clone());
        copies.push(PrefixCopy {
            source_index,
            source,
            reduced,
            image: image.clone(),
        });
        Ok(image)
    }
    fn capture_prefix_stack(
        &mut self,
        sources: &[BackdropGeometry],
        scale: f64,
        coverage: Rect,
        reduced: Size,
        allocated: Size,
        copies: &mut Vec<PrefixCopy>,
        passes: &mut Vec<Recording>,
    ) -> Result<Box<dyn Texture>> {
        let root = *sources
            .first()
            .ok_or(VulkanError::Invalid("empty backdrop source stack"))?;
        if sources.len() == 1 && root.transform == 0 && root.texture_content.is_none() {
            if !root.blit_source {
                return Err(VulkanError::Unsupported(
                    "backdrop target has no exact linear blit source receipt",
                ));
            }
            let physical = root.physical_rect(coverage, scale)?;
            let image =
                self.prefix_copy_image(0, physical, reduced, allocated, root.opaque_alpha, copies)?;
            return Ok(VulkanTexture::rendered(
                image,
                RectF::from(Rect::from(reduced)),
            ));
        }
        // The root/source stack is in scene order. Suspend all active
        // ancestor attachments and copy a distinct immutable version of
        // each required prefix; subsequent parent/child paints can no
        // longer affect this capture. Compose actual source texture
        // contents upright with the original source-over geometry.
        let sx = f64::from(reduced.width) / f64::from(coverage.width());
        let sy = f64::from(reduced.height) / f64::from(coverage.height());
        let mut layers = Vec::with_capacity(sources.len());
        for (index, &source) in sources.iter().enumerate() {
            let source_rect = source.source_rect(scale)?;
            let area = coverage.intersected(source_rect);
            if area.is_empty() {
                continue;
            }
            if !source.blit_source {
                return Err(VulkanError::Unsupported(
                    "ancestor has no exact linear blit source receipt",
                ));
            }
            let layer = if index == 0
                && source.transform == 0
                && source.texture_content.is_none()
                && source_rect.contains_rect(coverage)
            {
                // Source GL fast root reduced blit, then overlay the
                // following actual nested framebuffer sources.
                let image = self.prefix_copy_image(
                    index,
                    source.physical_rect(coverage, scale)?,
                    reduced,
                    reduced,
                    source.opaque_alpha,
                    copies,
                )?;
                PrefixLayer {
                    texture: VulkanTexture::rendered(image, RectF::from(Rect::from(reduced))),
                    rect: RectF::from(Rect::from(reduced)),
                    mapping: None,
                }
            } else if source.transform == 0 && source.texture_content.is_some() {
                // Original BackdropCapture directly draws the nested FBO
                // texture using its fractional valid content. Snapshot the
                // full actual allocation before any later ancestor draws.
                let mut content = source.texture_content.expect("checked child texture");
                if content.is_empty() {
                    content = RectF::from(Rect::from(source.content.size()));
                }
                let size = source.content.size();
                let image = self.prefix_copy_image(
                    index,
                    source.content,
                    size,
                    size,
                    source.opaque_alpha,
                    copies,
                )?;
                let offset = source.offset(scale);
                let rect = RectF::new(
                    (offset.x + content.x() - f64::from(coverage.x())) * sx,
                    (offset.y + content.y() - f64::from(coverage.y())) * sy,
                    content.width() * sx,
                    content.height() * sy,
                );
                PrefixLayer {
                    texture: VulkanTexture::rendered(image, content),
                    rect,
                    mapping: None,
                }
            } else {
                // Exact physical crop of this unrotated or rotated source;
                // rotate the normalized UV plane back to upright capture
                // coordinates instead of a negative-height FBO assumption.
                let physical = source.physical_rect(area, scale)?;
                let size = physical.size();
                let image = self.prefix_copy_image(
                    index,
                    physical,
                    size,
                    size,
                    source.opaque_alpha,
                    copies,
                )?;
                let mapping = match source.transform {
                    0 => AffineTransform::default(),
                    1 => AffineTransform::new(0., -1., 1., 0., 0., 1.),
                    2 => AffineTransform::new(-1., 0., 0., -1., 1., 1.),
                    3 => AffineTransform::new(0., 1., -1., 0., 1., 0.),
                    _ => return Err(VulkanError::Invalid("ancestor source rotation")),
                };
                let rect = RectF::new(
                    f64::from(area.x() - coverage.x()) * sx,
                    f64::from(area.y() - coverage.y()) * sy,
                    f64::from(area.width()) * sx,
                    f64::from(area.height()) * sy,
                );
                PrefixLayer {
                    texture: VulkanTexture::rendered(image, RectF::from(Rect::from(size))),
                    rect,
                    mapping: Some(mapping),
                }
            };
            layers.push(layer);
        }
        if layers.is_empty() {
            return Err(VulkanError::Invalid("backdrop has no copied source"));
        }
        let (composition, texture) = self.physical_sample_recording(allocated, false, |r| {
            for layer in &layers {
                if let Some(mapping) = &layer.mapping {
                    r.texture_quad(
                        layer.texture.as_ref(),
                        layer.rect,
                        &AffineTransform::default(),
                        mapping,
                        1.,
                    );
                } else {
                    r.draw_texture_f(layer.texture.as_ref(), layer.rect, 1.);
                }
            }
            Ok(())
        })?;
        passes.push(composition);
        Ok(texture)
    }
    fn root_backdrop(
        &mut self,
        bounds: Rect,
        radius: i32,
        clip: Rect,
        glass: &GlassParams,
        shape: &Path,
        items: &[BackdropItem],
    ) -> Result<()> {
        if bounds.is_empty() || clip.is_empty() {
            return Ok(());
        }
        if self.reject_if_invalid() || !finite_glass(glass) {
            return Err(VulkanError::Unsupported(
                "invalid/managed backdrop material",
            ));
        }
        let scale = self.state.raster_scale();
        let current = self
            .recording
            .as_ref()
            .ok_or(VulkanError::Invalid("missing backdrop attachment"))?;
        if current.prefix_root != self.ancestors.is_empty() {
            return Err(VulkanError::Invalid(
                "backdrop ancestor recording stack mismatch",
            ));
        }
        let current_geometry = current.backdrop_geometry(&self.device);
        let mut sources = self.ancestors.clone();
        sources.push(current_geometry);
        let output = sources[0].source_rect(scale)?;
        let clip_origin = PointF::new(f64::from(clip.x()), f64::from(clip.y()));
        let snap = self.state.pixel_aligned(clip_origin) - clip_origin;
        let exact_lens = RectF::from(bounds).translated(snap.x, snap.y).scaled(scale);
        let lens = exact_lens.to_enclosing_rect();
        let shape = shape.translated(snap.x, snap.y);
        let shaped = !shape.is_empty();
        let shape_bounds: RectF = if shaped {
            shape.bounding_rect().into()
        } else {
            RectF::default()
        };
        let exact_bounds = if glass.enabled && shaped {
            exact_lens.united(shape_bounds.scaled(scale))
        } else {
            exact_lens
        };
        let bounds = if glass.enabled && shaped {
            lens.united(shape_bounds.scaled(scale).to_enclosing_rect())
        } else {
            lens
        };
        let clip = RectF::from(clip).scaled(scale).to_enclosing_rect();
        let visible = bounds.intersected(clip).intersected(output);
        let scissor = backdrop_scissor(current, current_geometry, scale, clip)?;
        if visible.is_empty() || scissor.is_empty() {
            return Ok(());
        }
        let mut captured = visible.size();
        if scale != scale.floor() {
            captured = captured.expanded_to(Size::new(
                (exact_bounds.width().ceil() as i32).saturating_add(1),
                (exact_bounds.height().ceil() as i32).saturating_add(1),
            ));
        }
        let halo = (f64::from(backdrop_support(glass)) * scale).ceil() as i32;
        let mut coverage = Rect::new(
            visible.x().saturating_sub(halo),
            visible.y().saturating_sub(halo),
            captured.width.saturating_add(halo.saturating_mul(2)),
            captured.height.saturating_add(halo.saturating_mul(2)),
        );
        coverage.move_left(
            coverage.left().clamp(
                output.left(),
                output
                    .left()
                    .max(output.right().saturating_sub(coverage.width())),
            ),
        );
        coverage.move_top(
            coverage.top().clamp(
                output.top(),
                output
                    .top()
                    .max(output.bottom().saturating_sub(coverage.height())),
            ),
        );
        coverage = coverage.intersected(output);
        if coverage.is_empty() {
            return Ok(());
        }
        let opaque = if glass.ignores_opaque_backdrop {
            None
        } else {
            opaque_backdrop()
        };
        let quality = backdrop_quality(glass, scale);
        if !quality.is_finite() || quality <= 0. {
            return Err(VulkanError::Invalid("backdrop quality"));
        }
        let reduced = if opaque.is_some() {
            Size::new(8, 8)
        } else {
            Size::new(
                1.max((coverage.width() as f32 * quality).ceil() as i32),
                1.max((coverage.height() as f32 * quality).ceil() as i32),
            )
        };
        let step_up = |v: i32| v.saturating_add(63) / 64 * 64;
        let allocated = if glass.enabled || opaque.is_some() {
            reduced
        } else {
            Size::new(step_up(reduced.width), step_up(reduced.height))
        };
        let device_items: Vec<_> = items
            .iter()
            .map(|item| BackdropItem {
                rect: item.rect.translated(snap.x, snap.y).scaled(scale),
                radius: item.radius * scale,
                opacity: item.opacity,
                circular: item.circular,
                glass: item.glass,
                clip: if item.clip.is_empty() {
                    RectF::default()
                } else {
                    item.clip.translated(snap.x, snap.y).scaled(scale)
                },
            })
            .collect();
        let finite_rect = |rect: RectF| {
            [rect.x(), rect.y(), rect.width(), rect.height()]
                .into_iter()
                .all(f64::is_finite)
        };
        if !finite_rect(exact_bounds)
            || device_items.iter().any(|item| {
                !item.radius.is_finite()
                    || !item.opacity.is_finite()
                    || !finite_rect(item.rect)
                    || !finite_rect(item.clip)
                    || item.glass.as_ref().is_some_and(|g| !finite_glass(g))
            })
        {
            return Err(VulkanError::Invalid("invalid backdrop item"));
        }
        let mut frost = None;
        let result = if let Some(color) = opaque {
            let byte = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
            let texel = [byte(color.r), byte(color.g), byte(color.b), 255];
            self.reserve_nested(reduced)?;
            self.create_owned_texture(reduced, &texel.repeat(64), 32, PixelFormat::Rgba8888)
                .ok_or(VulkanError::Invalid("opaque backdrop texture"))?
        } else {
            let mut copies = Vec::new();
            let mut passes = Vec::new();
            let captured = self.capture_prefix_stack(
                &sources,
                scale,
                coverage,
                reduced,
                allocated,
                &mut copies,
                &mut passes,
            )?;
            let sigma = ((if glass.enabled {
                glass.blur_sigma.max(0.05)
            } else {
                glass.plain_sigma.max(0.05)
            }) as f64
                * scale) as f32;
            if !sigma.is_finite() {
                return Err(VulkanError::Invalid("backdrop sigma"));
            }
            let horizontal = self.prefix_filter(
                captured.as_ref(),
                reduced,
                allocated,
                reduced,
                sigma * (reduced.width as f32 / coverage.width() as f32),
                true,
                true,
                &mut passes,
            )?;
            let result = self.prefix_filter(
                horizontal.as_ref(),
                reduced,
                allocated,
                reduced,
                sigma * (reduced.height as f32 / coverage.height() as f32),
                false,
                false,
                &mut passes,
            )?;
            if glass.enabled
                && glass.aura_sigma > 0.
                && glass.aura_spread > 0.
                && !device_items.is_empty()
                && glass.aura_opacity > 0.001
            {
                let texel_sigma = glass.aura_sigma * scale as f32 * reduced.width as f32
                    / coverage.width() as f32;
                if !texel_sigma.is_finite() {
                    return Err(VulkanError::Invalid("backdrop frost sigma"));
                }
                frost = Some(self.prefix_frost(
                    captured.as_ref(),
                    reduced,
                    texel_sigma,
                    &mut passes,
                )?);
            }
            self.recording
                .as_mut()
                .expect("live root backdrop parent")
                .operations
                .push(Operation::Prefix(Box::new(PrefixCapture {
                    copies,
                    passes,
                })));
            result
        };
        // Source custom path mask uses existing Toolkit AA rasterization,
        // not a synthetic rectangle or CPU-generated backdrop.
        let mask = if shaped && device_items.is_empty() {
            let origin = shape_bounds.top_left();
            let raster = ShapeRaster {
                scale,
                offset: PointF::new(
                    origin.x * scale - f64::from(bounds.x()),
                    origin.y * scale - f64::from(bounds.y()),
                ),
                size: bounds.size(),
            };
            self.reserve_nested(bounds.size())?;
            let image = rasterize_shape(&shape.translated(-origin.x, -origin.y), &raster);
            if image.is_null() {
                return Err(VulkanError::Invalid("backdrop shape raster"));
            }
            Some(
                self.create_owned_texture(
                    image.size(),
                    image.bits(),
                    image.stride() as i32,
                    PixelFormat::Rgba8888,
                )
                .ok_or(VulkanError::Invalid("backdrop shape texture"))?,
            )
        } else {
            None
        };
        if device_items.is_empty() {
            let radius = (f64::from(radius) * scale)
                .round()
                .clamp(0., f64::from(lens.width().min(lens.height()) / 2))
                as f32;
            return self.record_material(
                result.as_ref(),
                MaterialDraw {
                    rect: RectF::from(bounds),
                    lens: RectF::from(lens),
                    radius,
                    coverage,
                    valid: reduced,
                    scissor,
                    glass,
                    opacity: glass.opacity,
                    shape: mask.as_deref(),
                    circular: false,
                    aura: &[],
                },
            );
        }
        if glass.aura_spread > 0. && opaque.is_none() {
            let aura = source_aura(&device_items, bounds, glass);
            if !aura.is_empty() {
                let tint = glass.aura_tint[3].clamp(0., 1.);
                let material = GlassParams {
                    enabled: false,
                    fill_tint: [
                        glass.aura_tint[0] * tint,
                        glass.aura_tint[1] * tint,
                        glass.aura_tint[2] * tint,
                        tint,
                    ],
                    fill_mode: 0,
                    fill_color: [0.; 4],
                    ..*glass
                };
                let (source, valid) = frost
                    .as_deref()
                    .map_or((result.as_ref(), reduced), |image| (image, image.size()));
                self.record_material(
                    source,
                    MaterialDraw {
                        rect: RectF::from(bounds),
                        lens: RectF::from(bounds),
                        radius: 0.,
                        coverage,
                        valid,
                        scissor,
                        glass: &material,
                        opacity: glass.opacity,
                        shape: None,
                        circular: false,
                        aura: &aura,
                    },
                )?;
            }
        }
        let (source, valid) = if glass.items_read_aura {
            frost
                .as_deref()
                .map_or((result.as_ref(), reduced), |image| (image, image.size()))
        } else {
            (result.as_ref(), reduced)
        };
        for item in &device_items {
            let opacity = (glass.opacity * item.opacity).clamp(0., 1.);
            if opacity <= 0.001 || item.rect.is_empty() {
                continue;
            }
            let item_scissor = if item.clip.is_empty() {
                scissor
            } else {
                scissor.intersected(backdrop_scissor(
                    self.recording.as_ref().expect("live root backdrop parent"),
                    current_geometry,
                    scale,
                    item.clip.to_enclosing_rect(),
                )?)
            };
            if item_scissor.is_empty() {
                continue;
            }
            let radius = item
                .radius
                .clamp(0., item.rect.width().min(item.rect.height()) * 0.5)
                as f32;
            let material = if glass.enabled {
                item.glass.as_ref().filter(|g| g.enabled).unwrap_or(glass)
            } else {
                glass
            };
            self.record_material(
                source,
                MaterialDraw {
                    rect: item.rect,
                    lens: item.rect,
                    radius,
                    coverage,
                    valid,
                    scissor: item_scissor,
                    glass: material,
                    opacity,
                    shape: None,
                    circular: item.circular,
                    aura: &[],
                },
            )?;
        }
        Ok(())
    }
    fn shadow_passes(
        &mut self,
        size: Size,
        lobes: &[ShadowLobe],
        paint: &mut dyn FnMut(&mut dyn Renderer),
    ) -> Result<Box<dyn Texture>> {
        if self.reject_if_invalid() || size.is_empty() {
            return Err(VulkanError::Invalid("invalid shadow caster"));
        }
        // Same original DropShadow lobe hierarchy, GaussianKernel::new,
        // ceil-halving, 3*sigma reach and outer caster subtraction. All
        // target writes happen in ordered GPU passes, no CPU alpha filter.
        let caster = self.physical_sample_pass(size, |r| {
            paint(r);
            Ok(())
        })?;
        let mut levels = vec![caster];
        let identity = GaussianKernel::new(0., K_GAUSSIAN_MAX_REACH);
        let mut blurred = Vec::new();
        for lobe in lobes {
            if lobe.opacity <= 0. {
                continue;
            }
            if !lobe.opacity.is_finite() || !lobe.sigma.is_finite() {
                return Err(VulkanError::Invalid("non-finite shadow lobe"));
            }
            let mut level = 0usize;
            let mut sigma = lobe.sigma.max(0.);
            while sigma > 8. {
                sigma /= 2.;
                level += 1;
            }
            let factor = 1i32
                .checked_shl(level as u32)
                .filter(|&f| f > 0)
                .ok_or(VulkanError::Invalid("shadow downsample factor"))?;
            while levels.len() <= level {
                let source = levels.last().expect("shadow caster");
                let source_size = source.size();
                let half = Size::new((source_size.width + 1) / 2, (source_size.height + 1) / 2);
                let extent = PointF::new(
                    2. * f64::from(half.width) / f64::from(source_size.width),
                    2. * f64::from(half.height) / f64::from(source_size.height),
                );
                let reduced = self.physical_sample_pass(half, |r| {
                    r.record_blur(
                        source.as_ref(),
                        RectF::from(Rect::from(half)),
                        extent,
                        &identity,
                        [0., 0.],
                        Blend::Copy,
                    )
                })?;
                levels.push(reduced);
            }
            let source = &levels[level];
            let reduced = source.size();
            let rect = RectF::from(Rect::from(reduced));
            let kernel = GaussianKernel::new(sigma, (3. * sigma).ceil() as i32);
            let horizontal = self.physical_sample_pass(reduced, |r| {
                r.record_blur(
                    source.as_ref(),
                    rect,
                    PointF::new(1., 1.),
                    &kernel,
                    [1. / reduced.width as f32, 0.],
                    Blend::Copy,
                )
            })?;
            let vertical = self.physical_sample_pass(reduced, |r| {
                r.record_blur(
                    horizontal.as_ref(),
                    rect,
                    PointF::new(1., 1.),
                    &kernel,
                    [0., 1. / reduced.height as f32],
                    Blend::Copy,
                )
            })?;
            blurred.push((vertical, factor, *lobe));
        }
        self.physical_sample_pass(size, |r| {
            for (texture, factor, lobe) in &blurred {
                let covered = texture.size();
                let factor = f64::from(*factor);
                let width = f64::from(covered.width) * factor;
                let height = f64::from(covered.height) * factor;
                let mut opacity = identity.clone();
                opacity.center = lobe.opacity;
                // GL destination rect used -offset.y from lower edge; the
                // identical top-left destination also accounts odd extent.
                let rect = RectF::new(
                    f64::from(lobe.offset.x),
                    f64::from(size.height) + f64::from(lobe.offset.y) - height,
                    width,
                    height,
                );
                r.record_blur(
                    texture.as_ref(),
                    rect,
                    PointF::new(1., 1.),
                    &opacity,
                    [0., 0.],
                    Blend::SourceOver,
                )?;
            }
            r.record_blur(
                levels[0].as_ref(),
                RectF::from(Rect::from(size)),
                PointF::new(1., 1.),
                &identity,
                [0., 0.],
                Blend::Subtract,
            )
        })
    }
    fn texture_quad(
        &mut self,
        texture: &dyn Texture,
        target: RectF,
        geometry: &AffineTransform,
        mapping: &AffineTransform,
        alpha: f32,
    ) {
        if self.reject_if_invalid() || target.is_empty() {
            return;
        }
        let Some(vertices) = self.quad(target, geometry, mapping) else {
            self.fail(VulkanError::Invalid("texture geometry"));
            return;
        };
        self.record_texture_vertices(texture, vertices.into(), alpha);
    }
    fn record_texture_vertices(
        &mut self,
        texture: &dyn Texture,
        mut vertices: VertexBatch,
        alpha: f32,
    ) {
        if self.state.source_color_description() != ColorDescription::default() {
            self.unsupported("tagged color-managed texture");
            return;
        }
        let (image, inverted) = match self.sampled_texture(texture) {
            Ok(sample) => sample,
            Err(error) => {
                self.fail(error);
                return;
            }
        };
        if !alpha.is_finite() {
            self.fail(VulkanError::Invalid("non-finite texture alpha"));
            return;
        }
        if inverted {
            let slice: &mut [Vertex] = match &mut vertices {
                VertexBatch::Quad(v) => v,
                VertexBatch::Mesh(v) => v,
            };
            for vertex in slice {
                vertex[3] = 1. - vertex[3];
            }
        }
        let has_alpha = texture.format().has_alpha() && !texture.metadata().content_opaque.get();
        self.record_sampled_texture(vertices, image, has_alpha, alpha);
    }
    fn record_sampled_texture(
        &mut self,
        vertices: VertexBatch,
        image: SampledImage,
        has_alpha: bool,
        alpha: f32,
    ) {
        let Some(mut uniforms) = self.uniforms() else {
            self.fail(VulkanError::Invalid("rounded clip uniforms"));
            return;
        };
        let opaque = !has_alpha
            && (alpha >= 1. || self.state.overwrite_opaque)
            && self.state.rounded_clips().is_empty()
            && self.outline_width <= 0.;
        let darken = opaque && alpha < 1.;
        f32_at(
            &mut uniforms,
            shader::ALPHA,
            if darken { 1. } else { alpha },
        );
        // Local uploads have already converted source byte ordering to
        // Vulkan's canonical RGBA8. No second GL-style channel swizzle.
        f32_at(&mut uniforms, shader::SWIZZLE, 0.);
        f32_at(&mut uniforms, shader::HAS_ALPHA, f32::from(has_alpha));
        let blend = if darken {
            Blend::Darken
        } else if opaque {
            Blend::Copy
        } else {
            Blend::SourceOver
        };
        self.record_draw(Draw {
            vertices,
            program: Program::Texture,
            uniforms: uniforms.to_vec(),
            textures: vec![image],
            blend,
            factor: alpha,
            scissor: None,
        });
    }
    fn align_texture_draw(
        &self,
        size: Size,
        target: RectF,
        mapping: &AffineTransform,
    ) -> (RectF, AffineTransform) {
        // Source egl_renderer_draw::align_texture_draw: same texel geometry
        // for client-buffer mapping at fractional output scales.
        let scale = self.state.raster_scale();
        let mut aligned = target;
        let mut texel = mapping.clone();
        if scale > 0. && !target.is_empty() {
            let point = |p| {
                let uv = mapping.map(p);
                PointF::new(uv.x * f64::from(size.width), uv.y * f64::from(size.height))
            };
            let source = point(PointF::new(0., 0.));
            let horizontal = point(PointF::new(1., 0.)) - source;
            let vertical = point(PointF::new(0., 1.)) - source;
            let sw = horizontal.x.hypot(horizontal.y);
            let sh = vertical.x.hypot(vertical.y);
            let dw = (target.width() * scale).round();
            let dh = (target.height() * scale).round();
            let equal = |a: f64, b: f64| (a - b).abs() < 0.001;
            let near = |a: f64, b: f64| equal(a, a.round()) && (a - b).abs() < 1.001;
            if sw > 0.
                && sh > 0.
                && near(sw, dw)
                && near(sh, dh)
                && equal(source.x, source.x.round())
                && equal(source.y, source.y.round())
            {
                if !equal(sw, dw) || !equal(sh, dh) {
                    texel = AffineTransform::from_scale(dw / sw, dh / sh) * mapping.clone();
                }
                let top = self.state.pixel_aligned(target.top_left());
                return (RectF::new(top.x, top.y, dw / scale, dh / scale), texel);
            }
            if mapping.m12() == 0.
                && mapping.m21() == 0.
                && target.width() > 0.
                && target.height() > 0.
            {
                let outer = self.state.pixels_around(target);
                let to_target = AffineTransform::new(
                    outer.width() / target.width(),
                    0.,
                    0.,
                    outer.height() / target.height(),
                    (outer.x() - target.x()) / target.width(),
                    (outer.y() - target.y()) / target.height(),
                );
                texel = to_target * mapping.clone();
                aligned = outer;
            }
        }
        (aligned, texel)
    }
}
impl Drop for VulkanRenderer {
    fn drop(&mut self) {
        self.cancel_frame();
    }
}
fn f32_at(bytes: &mut [u8], offset: usize, value: f32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_ne_bytes());
}
fn i32_at(bytes: &mut [u8], offset: usize, value: i32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_ne_bytes());
}
fn floats_at(bytes: &mut [u8], offset: usize, values: &[f32]) {
    for (i, value) in values.iter().enumerate() {
        f32_at(bytes, offset + i * 4, *value);
    }
}
impl Renderer for VulkanRenderer {
    fn state(&self) -> &RenderState {
        &self.state
    }
    fn state_mut(&mut self) -> &mut RenderState {
        &mut self.state
    }
    fn viewport_size(&self) -> Size {
        self.recording
            .as_ref()
            .map_or(Size::default(), |frame| frame.content.size())
    }
    fn fail_frame(&mut self) {
        self.fail(VulkanError::Invalid("frame failed"));
    }
    fn clear(&mut self, color: Color) {
        if self.reject_if_invalid() {
            return;
        }
        if ![color.r, color.g, color.b, color.a]
            .iter()
            .all(|v| v.is_finite())
        {
            self.fail(VulkanError::Invalid("non-finite clear color"));
            return;
        }
        if let Some(recording) = &mut self.recording {
            recording.operations.push(Operation::Clear(color));
        }
    }
    fn fill_rect(&mut self, rect: Rect, color: Color) {
        self.fill_color(RectF::from(rect), color);
    }
    fn fill_rect_f(&mut self, rect: RectF, color: Color) {
        self.fill_color(rect, color);
    }
    fn draw_texture(&mut self, texture: &dyn Texture, target: Rect, alpha: f32) {
        self.draw_texture_f(texture, RectF::from(target), alpha);
    }
    fn draw_texture_f(&mut self, texture: &dyn Texture, target: RectF, alpha: f32) {
        self.draw_texture_transformed(texture, target, &AffineTransform::default(), alpha);
    }
    fn draw_texture_transformed(
        &mut self,
        texture: &dyn Texture,
        target: RectF,
        geometry: &AffineTransform,
        alpha: f32,
    ) {
        let mapping = self.content_mapping(texture);
        self.texture_quad(texture, target, geometry, &mapping, alpha);
    }
    fn draw_texture_mapped(
        &mut self,
        texture: &dyn Texture,
        target: Rect,
        alpha: f32,
        mapping: &AffineTransform,
    ) {
        let (target, mapping) =
            self.align_texture_draw(texture.size(), RectF::from(target), mapping);
        self.texture_quad(
            texture,
            target,
            &AffineTransform::default(),
            &mapping,
            alpha,
        );
    }
    fn draw_texture_mapped_rects(
        &mut self,
        texture: &dyn Texture,
        rects: &[MappedRect],
        alpha: f32,
    ) {
        if rects.is_empty() || self.reject_if_invalid() {
            return;
        }
        // Cutefish EglRenderer::drawTextureMappedRects batches 16 *nonempty*
        // quads in source order. Window decoration shadow slices share one
        // texture and draw state; do not charge a descriptor/draw per slice.
        const BATCH: usize = 16;
        let mut vertices = Vec::with_capacity(rects.len().min(BATCH) * 6);
        for rect in rects {
            let (target, mapping) =
                self.align_texture_draw(texture.size(), rect.target, &rect.mapping);
            if target.is_empty() {
                continue;
            }
            let Some(quad) = self.quad(target, &AffineTransform::default(), &mapping) else {
                self.fail(VulkanError::Invalid("texture geometry"));
                return;
            };
            vertices.extend_from_slice(&quad);
            if vertices.len() == BATCH * 6 {
                self.record_texture_vertices(
                    texture,
                    VertexBatch::Mesh(std::mem::take(&mut vertices).into_boxed_slice()),
                    alpha,
                );
                if self.frame_failed() {
                    return;
                }
            }
        }
        if !vertices.is_empty() {
            self.record_texture_vertices(
                texture,
                VertexBatch::Mesh(vertices.into_boxed_slice()),
                alpha,
            );
        }
    }
    fn draw_rounded_outline(&mut self, shape: RoundedShape, color: Color, width: f64) {
        if width <= 0. || self.state.raster_scale() <= 0. {
            return;
        }
        self.outline = shape;
        self.outline_width = width;
        let scale = self.state.raster_scale();
        let fringe = 0.5 / scale;
        let bounds = shape.bounds.adjusted(-fringe, -fringe, fringe, fringe);
        let bx = (bounds.width() / 2.)
            .min((shape.radius * shape.radius_scale.width).max(width / scale) + 2. * fringe);
        let by = (bounds.height() / 2.)
            .min((shape.radius * shape.radius_scale.height).max(width / scale) + 2. * fringe);
        for rect in [
            RectF::new(bounds.x(), bounds.y(), bounds.width(), by),
            RectF::new(bounds.x(), bounds.bottom() - by, bounds.width(), by),
            RectF::new(bounds.x(), bounds.y() + by, bx, bounds.height() - 2. * by),
            RectF::new(
                bounds.right() - bx,
                bounds.y() + by,
                bx,
                bounds.height() - 2. * by,
            ),
        ] {
            self.fill_color(rect, color);
        }
        self.outline_width = 0.;
    }
    fn prepare_scene_damage(&mut self, damage: &Region, samples: &[Rect], allow_sparse: bool) {
        self.state.paint_clip = None;
        let context = self.state.output_context().clone();
        let Some(recording) = self.recording.as_mut() else {
            return;
        };
        let RecordingTarget::Scanout(slot) = &mut recording.target else {
            return;
        };
        if slot.has_prepared_damage() {
            // A second native scene pass is not a proof for the first
            // partial graph. Ordinary single-pass scene preparation is
            // the only supported repair admission.
            if slot.preserves_contents() {
                self.invalidate_frame();
                self.fail(VulkanError::NotReady("native slot repair prepared twice"));
            }
            return;
        }
        // An ordinary paint, not prefix sampling or earlier recorded
        // content production, may use the old image. Other frames keep
        // the established full pass.
        let size = slot.image().size();
        let origin = context.logical_viewport.top_left();
        let content = if context.native_content_rect.is_empty() {
            Rect::from(size)
        } else {
            context.native_content_rect
        };
        let geometry_matches = !context.logical_viewport.is_empty()
            && context.native_target_size == size
            && context.scale.is_finite()
            && context.scale > 0.
            && context.transform <= 3
            && recording.origin == PointF::new(f64::from(origin.x), f64::from(origin.y))
            && recording.content == content
            && recording.transform == context.transform;
        let safe = allow_sparse
            && samples.is_empty()
            && recording.operations.is_empty()
            && !recording.native_damage_forced
            && geometry_matches;
        let repaint = slot.prepare_damage(&context, damage, safe);
        let preserve = slot.preserves_contents();
        apply_slot_repair(recording, &mut self.state, &context, repaint, preserve);
    }
    fn prepare_damage(&mut self, _: &Region, _: &[Rect]) {
        // Existing retry/overlay callers explicitly request conservative
        // full repaint; don't later reinterpret that debt as sparse.
        self.invalidate_frame();
    }
    fn repaints(&self, logical: Rect) -> bool {
        self.recording.as_ref().is_none_or(|recording| {
            !recording.preserve_current_contents || self.state.draws_into(logical)
        })
    }
    fn can_reuse_texture(&self, texture: &dyn Texture) -> bool {
        texture
            .downcast_ref::<VulkanTexture>()
            .is_some_and(|texture| {
                let image = texture.image();
                image.belongs_to(&self.device) && self.sample_ready(&image)
            })
    }
    fn texture_cache_set_ready(&self, set: &super::renderer::TextureSet) -> bool {
        // An applied SHM upload, a producer in this exact command graph,
        // or a positively submitted same-device sample may be reused. A
        // dropped/isolated producer is none of these. In particular, don't
        // persist failed transient allocation results as an empty shadow.
        !self.frame_failed()
            && set
                .iter()
                .flatten()
                .all(|t| self.can_reuse_texture(t.as_ref()))
    }
    fn create_owned_texture(
        &mut self,
        size: Size,
        pixels: &[u8],
        stride: i32,
        format: PixelFormat,
    ) -> Option<Box<dyn Texture>> {
        match VulkanTexture::upload(&self.device, size, pixels, stride, format) {
            Ok(texture) => Some(texture),
            Err(error) => {
                self.fail(error);
                None
            }
        }
    }
    fn update_owned_texture(
        &mut self,
        texture: &dyn Texture,
        pixels: &[u8],
        stride: i32,
        format: PixelFormat,
        damage: &Region,
    ) -> bool {
        if damage.is_empty() {
            return true;
        }
        let Some(texture) = compatible_copied_texture(&self.device, texture, format) else {
            return false;
        };
        match texture.replace(&self.device, pixels, stride, format, damage) {
            Ok(()) => true,
            Err(error) => {
                self.fail(error);
                false
            }
        }
    }
    fn draw_texture_grid(
        &mut self,
        texture: &dyn Texture,
        points: &[PointF],
        columns: i32,
        rows: i32,
        alpha: f32,
    ) {
        if self.reject_if_invalid() || columns < 1 || rows < 1 {
            return;
        }
        let (columns, rows) = (columns as usize, rows as usize);
        let Some(count) = (columns + 1)
            .checked_mul(rows + 1)
            .filter(|&n| n == points.len())
        else {
            // Source ignores malformed grid dimensions.
            return;
        };
        if !alpha.is_finite() || points.iter().any(|p| !p.x.is_finite() || !p.y.is_finite()) {
            self.fail(VulkanError::Invalid("non-finite texture grid"));
            return;
        }
        if count > u16::MAX as usize {
            // Exact source bounding-box fallback only beyond its indexed
            // grid limit, not for an ordinary valid window mesh.
            let (mut left, mut right, mut top, mut bottom) =
                (points[0].x, points[0].x, points[0].y, points[0].y);
            for point in points {
                left = left.min(point.x);
                right = right.max(point.x);
                top = top.min(point.y);
                bottom = bottom.max(point.y);
            }
            self.draw_texture_f(texture, RectF::from_edges(left, top, right, bottom), alpha);
            return;
        }
        if self.state.source_color_description() != ColorDescription::default() {
            self.unsupported("tagged color-managed texture grid");
            return;
        }
        let Some(expanded) = columns.checked_mul(rows).and_then(|n| n.checked_mul(6)) else {
            self.fail(VulkanError::Invalid("texture grid vertex count"));
            return;
        };
        if self
            .total_vertices
            .checked_add(expanded)
            .is_none_or(|n| n > MAX_VERTICES)
        {
            self.fail(VulkanError::Invalid("frame texture grid vertex budget"));
            return;
        }
        let (image, inverted) = match self.sampled_texture(texture) {
            Ok(sample) => sample,
            Err(error) => {
                self.fail(error);
                return;
            }
        };
        let recording = self.recording.as_ref().expect("active grid frame");
        let scale = self.state.raster_scale();
        let transform = self.state.output_context().transform;
        let size = recording.content.size();
        let (w, h) = if transform % 2 == 1 {
            (size.height, size.width)
        } else {
            (size.width, size.height)
        };
        let origin = self.origin();
        let mapping = self.content_mapping(texture);
        let mut vertices = Vec::with_capacity(count);
        for (i, point) in points.iter().enumerate() {
            let point = *point - origin;
            let (x, y) = (
                point.x * scale / f64::from(w),
                point.y * scale / f64::from(h),
            );
            let (x, y) = match transform {
                1 => (y, 1. - x),
                2 => (1. - x, 1. - y),
                3 => (1. - y, x),
                _ => (x, y),
            };
            let uv = mapping.map(PointF::new(
                (i % (columns + 1)) as f64 / columns as f64,
                (i / (columns + 1)) as f64 / rows as f64,
            ));
            vertices.push([
                (2. * x - 1.) as f32,
                (2. * y - 1.) as f32,
                uv.x as f32,
                if inverted {
                    (1. - uv.y) as f32
                } else {
                    uv.y as f32
                },
            ]);
        }
        let Some(vertices) = grid_triangle_vertices(
            &vertices,
            columns,
            rows,
            size,
            self.device.physical().limits().sub_pixel_precision_bits,
        ) else {
            self.fail(VulkanError::Invalid("texture grid geometry"));
            return;
        };
        if vertices.is_empty() {
            return;
        }
        let has_alpha = texture.format().has_alpha() && !texture.metadata().content_opaque.get();
        self.record_sampled_texture(VertexBatch::Mesh(vertices), image, has_alpha, alpha);
    }
    fn draw_cross_fade(
        &mut self,
        from: &dyn Texture,
        from_target: RectF,
        to: &dyn Texture,
        to_target: RectF,
        blend: f32,
        alpha: f32,
    ) {
        if from_target.is_empty() || to_target.is_empty() {
            // Source fallback for an empty layer. Every admitted packed
            // Vulkan image is sampled 2D; nonempty unsupported pairs fail
            // rather than silently changing the premultiplied overlap.
            self.draw_texture_f(to, to_target, alpha);
            if blend < 1. {
                self.draw_texture_f(from, from_target, alpha * (1. - blend));
            }
            return;
        }
        if let Err(error) = self.record_crossfade(
            from,
            from_target,
            to,
            to_target,
            blend,
            alpha,
            Blend::SourceOver,
        ) {
            self.fail(error);
        }
    }
    fn render_to_texture(
        &mut self,
        texture: &mut Option<Box<dyn Texture>>,
        bounds: Rect,
        repaint: Rect,
        paint: &mut dyn FnMut(&mut dyn Renderer),
    ) -> bool {
        match self.record_texture_pass(texture, bounds, repaint, paint) {
            Ok(()) => true,
            Err(error) => {
                self.fail(error);
                false
            }
        }
    }
    fn render_to_image(
        &mut self,
        size: Size,
        paint: &mut dyn FnMut(&mut dyn Renderer),
    ) -> Bitmap<'static> {
        match self.read_nested_image(size, paint) {
            Ok(image) => image,
            Err(error) => {
                self.fail(error);
                Bitmap::default()
            }
        }
    }
    fn render_shadow(
        &mut self,
        size: Size,
        lobes: &[ShadowLobe],
        paint: &mut dyn FnMut(&mut dyn Renderer),
    ) -> Option<Box<dyn Texture>> {
        if size.is_empty() {
            return None;
        }
        match self.shadow_passes(size, lobes, paint) {
            Ok(texture) => Some(texture),
            Err(error) => {
                self.fail(error);
                None
            }
        }
    }
    fn draw_background_blur(
        &mut self,
        bounds: Rect,
        radius: i32,
        clip: Rect,
        glass: &GlassParams,
        shape: &Path,
        _owner: u64,
    ) {
        if let Err(error) = self.root_backdrop(bounds, radius, clip, glass, shape, &[]) {
            self.fail(error);
        }
    }
    fn draw_background_blur_items(
        &mut self,
        bounds: Rect,
        items: &[BackdropItem],
        clip: Rect,
        glass: &GlassParams,
        _owner: u64,
    ) {
        if items.is_empty() || bounds.is_empty() {
            return;
        }
        if let Err(error) = self.root_backdrop(bounds, 0, clip, glass, &Path::new(), items) {
            self.fail(error);
        }
    }
    fn wait_fence(&mut self, fence: &super::sync_fence::SyncFence) -> bool {
        // Local surfaces use the empty already-proven fence. An unknown or
        // pending imported acquire must not silently skip its surface and
        // let the renderer publish the rest of the scene as successful.
        match prove_ready(fence, &mut self.pending_acquires, "external acquire fence") {
            Ok(()) => true,
            Err(error) => {
                self.fail(error);
                false
            }
        }
    }
    fn retain_gpu_sample(&mut self, sample: &Rc<PreparedSample>) -> bool {
        let result = (|| -> Result<()> {
            let recording = self
                .recording
                .as_mut()
                .ok_or(VulkanError::Invalid("external sample outside frame"))?;
            if !recording.native_route {
                return Err(VulkanError::Unsupported(
                    "external sampling requires native ownership route",
                ));
            }
            let texture = sample
                .texture()
                .downcast_ref::<VulkanImportedTexture>()
                .ok_or(VulkanError::Invalid(
                    "external sample not owned by Vulkan importer",
                ))?;
            if !Rc::ptr_eq(texture.image().device(), &self.device)
                || texture.image().sample_view().is_none()
                || sample.attributes().plane_count() != 1
            {
                return Err(VulkanError::Invalid(
                    "external sample device, usage, plane or acquire",
                ));
            }
            prove_sample(sample, &mut self.pending_acquires)?;
            let fd = sample
                .attributes()
                .planes()
                .next()
                .ok_or(VulkanError::Invalid("missing DMA-BUF plane"))?
                .fd;
            let actual_key = ForeignStorageKey::from_fd(fd)?;
            if actual_key != texture.source.key {
                return Err(VulkanError::Invalid(
                    "foreign sample descriptor source changed",
                ));
            }
            // Alias wrappers share the original image owner's canonical
            // inode and optional pinned GEM guard. Preserve each distinct
            // source acquire/reservation proof while claiming one image.
            let storage = &texture.source.owner;
            let key = storage.inode;
            if let Some(read) = recording
                .foreign_reads
                .iter_mut()
                .find(|read| read.key == key)
            {
                if !Rc::ptr_eq(&read.image, texture.image()) || !Rc::ptr_eq(&read.storage, storage)
                {
                    return Err(VulkanError::Unsupported(
                        "distinct VkImages alias one foreign storage",
                    ));
                }
                let read = Rc::get_mut(read)
                    .ok_or(VulkanError::Invalid("shared unsubmitted foreign claim"))?;
                if !read.samples.iter().any(|s| Rc::ptr_eq(s, sample)) {
                    read.samples.push(sample.clone());
                }
            } else {
                let claim = if let Some(gem) = storage.gem.as_ref() {
                    self.device.claim_foreign_storage_with_gem(key, gem.key())?
                } else {
                    self.device.claim_foreign_storage(key)?
                };
                recording.foreign_reads.push(Rc::new(ForeignRead {
                    key,
                    image: texture.image().clone(),
                    samples: vec![sample.clone()],
                    _claim: claim,
                    storage: storage.clone(),
                }));
            }
            Ok(())
        })();
        if let Err(error) = result {
            self.fail(error);
            false
        } else {
            true
        }
    }
    fn animation_snapshot_available(&self) -> bool {
        self.in_frame()
            && !self.frame_failed()
            && self.nested_depth == 0
            && !self.state.capturing
            && self.state.presentation_submission.is_some()
    }
    fn animation_snapshot_texture_ready(
        &self,
        texture: &dyn Texture,
        issuing_frame_only: bool,
    ) -> bool {
        if self.device.is_poisoned() {
            return false;
        }
        let Some(local) = texture
            .downcast_ref::<VulkanTexture>()
            .filter(|texture| texture.rendered_target())
        else {
            return false;
        };
        let image = local.image();
        image.belongs_to(&self.device)
            && if issuing_frame_only {
                self.pending_images
                    .iter()
                    .any(|pending| Rc::ptr_eq(pending, &image))
            } else {
                self.sample_ready(&image)
            }
    }
    fn snapshot_animation_texture(
        &mut self,
        texture: &dyn Texture,
        request: AnimationSnapshotRequest,
        on_ready: AnimationSnapshotCallback,
    ) -> Option<AnimationSnapshot> {
        self.record_animation_snapshot(texture, request, on_ready)
            .ok()
    }
    fn enable_trilinear_filtering(&mut self, texture: &dyn Texture) {
        // Exact source fallback on unavailable/failed mip generation is its
        // original base with linear filtering, not a failed ordinary frame.
        // Device-lost still poisons the shared owner at the checked Vk call.
        let _ = self.generate_local_mips(texture);
    }
    fn limit_mipmap_level(&mut self, texture: &dyn Texture, level: i32) {
        if !self.mip_mutation_allowed() {
            return;
        }
        if let Some(local) = texture
            .downcast_ref::<VulkanTexture>()
            .filter(|texture| texture.rendered_target())
            && local
                .mip_image()
                .is_some_and(|chain| chain.belongs_to(&self.device) && self.sample_ready(&chain))
        {
            local.limit_mips(level);
        }
    }
}

impl NativeFrameRenderer for VulkanRenderer {
    fn uses_native_readiness() -> bool {
        true
    }
    fn take_pending_acquires(&mut self) -> Vec<SyncFence> {
        Self::take_pending_acquires(self)
    }
    fn fatal_error(&self) -> Option<String> {
        if self.device.is_poisoned() {
            Some(VulkanError::Poisoned.to_string())
        } else if self.retryable_frame_failure() {
            None
        } else {
            self.failure.as_ref().map(ToString::to_string)
        }
    }
    fn frame_failed(&self) -> bool {
        Self::frame_failed(self)
    }
    fn in_frame(&self) -> bool {
        Self::in_frame(self)
    }
    fn cancel_frame(&mut self) {
        Self::cancel_frame(self);
    }
    fn invalidate_frame(&mut self) {
        Self::invalidate_frame(self);
    }
    fn tint_frame(&mut self, transform: super::color_transform::ColorTransform) {
        Self::tint_frame(self, transform);
    }
    fn configure_private_blur_scratch(&mut self, ordinary: bool, scene: &Scene) {
        self.configure_blur_scratch_scope(ordinary, scene);
    }
    fn before_target_finish(&mut self) -> DrawCompletion {
        // Vulkan commands have not been submitted yet. The native target
        // returns the actual GPU completion proof from its issuing slot.
        DrawCompletion::default()
    }
}

fn finite_glass(g: &GlassParams) -> bool {
    [
        g.blur_sigma,
        g.bevel,
        g.depth,
        g.ior,
        g.profile,
        g.displacement,
        g.chroma,
        g.light_angle,
        g.specular_intensity,
        g.shininess,
        g.sheen,
        g.ambient_occlusion,
        g.ambient_occlusion_radius,
        g.saturation,
        g.rim,
        g.tint_red,
        g.tint_green,
        g.tint_blue,
        g.tint_alpha,
        g.opacity,
        g.plain_sigma,
        g.aura_spread,
        g.aura_sigma,
        g.aura_opacity,
        g.sample_reach,
    ]
    .into_iter()
    .chain(g.fill_tint)
    .chain(g.fill_color)
    .chain(g.aura_tint)
    .all(f32::is_finite)
        && g.blur_sigma >= 0.
        && g.plain_sigma >= 0.
        && g.aura_sigma >= 0.
}
fn backdrop_scissor(
    recording: &Recording,
    geometry: BackdropGeometry,
    scale: f64,
    absolute: Rect,
) -> Result<Rect> {
    let area = absolute.intersected(geometry.source_rect(scale)?);
    if area.is_empty() {
        return Ok(Rect::default());
    }
    Ok(geometry
        .physical_rect(area, scale)?
        .intersected(recording.scissor))
}
fn source_aura(items: &[BackdropItem], bounds: Rect, glass: &GlassParams) -> Vec<AuraRegion> {
    let mut result = Vec::new();
    for item in items {
        if result.len() >= 24 {
            break;
        }
        let opacity = item.opacity.clamp(0., 1.) * glass.aura_opacity.clamp(0., 1.);
        let visible = if item.clip.is_empty() {
            item.rect
        } else {
            item.rect.intersected(item.clip)
        };
        if opacity <= 0.001 || visible.is_empty() {
            continue;
        }
        let radius = item
            .radius
            .clamp(0., visible.width().min(visible.height()) * 0.5) as f32;
        result.push(AuraRegion {
            rect: visible.translated(-f64::from(bounds.x()), -f64::from(bounds.y())),
            radius,
            opacity,
        });
    }
    if glass.aura_joined && result.len() > 1 {
        let mut joined = result[0];
        for region in &result[1..] {
            joined.rect = joined.rect.united(region.rect);
            joined.radius = joined.radius.max(region.radius);
            joined.opacity = joined.opacity.max(region.opacity);
        }
        result.clear();
        result.push(joined);
    }
    result
}
/// Capture failure is not an ordinary output draw failure. Keep its
/// independent local budget/failure/readiness state, restoring the parent's
/// exact recording on cancellation or unsupported capture. Device poison
/// remains global and is never hidden.
struct CaptureIsolation<'a> {
    renderer: &'a mut VulkanRenderer,
    failure: Option<VulkanError>,
    pending_acquires: Vec<SyncFence>,
    total_draws: usize,
    total_vertices: usize,
    total_passes: usize,
    nested_bytes: usize,
    keep_budget: bool,
}
impl<'a> CaptureIsolation<'a> {
    fn new(renderer: &'a mut VulkanRenderer, shared: bool) -> Self {
        let failure = renderer.failure.take();
        let pending_acquires = std::mem::take(&mut renderer.pending_acquires);
        let total_draws = renderer.total_draws;
        let total_vertices = renderer.total_vertices;
        let total_passes = renderer.total_passes;
        let nested_bytes = renderer.nested_bytes;
        if !shared {
            renderer.total_draws = 0;
            renderer.total_vertices = 0;
            renderer.total_passes = 0;
            renderer.nested_bytes = 0;
        }
        Self {
            renderer,
            failure,
            pending_acquires,
            total_draws,
            total_vertices,
            total_passes,
            nested_bytes,
            keep_budget: false,
        }
    }
}
impl Drop for CaptureIsolation<'_> {
    fn drop(&mut self) {
        self.renderer.failure = self.failure.take();
        self.renderer.pending_acquires = std::mem::take(&mut self.pending_acquires);
        if !self.keep_budget {
            self.renderer.total_draws = self.total_draws;
            self.renderer.total_vertices = self.total_vertices;
            self.renderer.total_passes = self.total_passes;
            self.renderer.nested_bytes = self.nested_bytes;
        }
        if std::thread::panicking() {
            self.renderer
                .fail(VulkanError::Invalid("private capture painter unwound"));
        }
    }
}
struct NestedSpec {
    target: Rc<VulkanTarget>,
    output: OutputRenderContext,
    content: Rect,
    texture_content: Option<RectF>,
    origin: PointF,
    scissor: Rect,
    clip: Option<Rect>,
    previous: Option<Rc<VulkanImage>>,
    publish_sample: bool,
    isolated: bool,
    share_foreign: bool,
    clear_clips: bool,
}
struct NestedState {
    output: OutputRenderContext,
    scale: f64,
    source: ColorDescription,
    presentation: Option<PresentationSubmission>,
    capturing: bool,
    backdrop_scope: u64,
    paint_clip: Option<Rect>,
    auth_painted: bool,
    rounded: Vec<RoundedShape>,
    outline: RoundedShape,
    outline_width: f64,
    window_corners: Option<WindowCorners>,
    opacity: f32,
    overwrite: bool,
    suppress_outlines: bool,
    suppress_blur: bool,
    reveal_hidden: bool,
}
impl NestedState {
    fn take(renderer: &mut VulkanRenderer) -> Self {
        Self {
            output: renderer.state.output_context().clone(),
            scale: renderer.state.raster_scale(),
            source: renderer.state.source_color_description(),
            presentation: renderer.state.presentation_submission.take(),
            capturing: renderer.state.capturing,
            backdrop_scope: std::mem::take(&mut renderer.state.backdrop_scope),
            paint_clip: renderer.state.paint_clip.take(),
            auth_painted: renderer.state.auth_ui_painted,
            rounded: renderer.state.rounded_clips().to_vec(),
            outline: renderer.outline,
            outline_width: renderer.outline_width,
            window_corners: renderer.state.window_corners,
            opacity: renderer.state.opacity_scale,
            overwrite: renderer.state.overwrite_opaque,
            suppress_outlines: renderer.state.suppress_window_outlines,
            suppress_blur: renderer.state.suppress_background_blur,
            reveal_hidden: renderer.state.reveal_hidden_surfaces,
        }
    }
    fn restore(&mut self, renderer: &mut VulkanRenderer) {
        renderer.state.set_output_context(self.output.clone());
        renderer.state.set_raster_scale(self.scale);
        renderer.state.set_source_color_description(self.source);
        renderer.state.presentation_submission = self.presentation.take();
        renderer.state.capturing = self.capturing;
        renderer.state.backdrop_scope = self.backdrop_scope;
        renderer.state.paint_clip = self.paint_clip;
        renderer.state.auth_ui_painted = self.auth_painted;
        renderer
            .state
            .replace_rounded_clips(std::mem::take(&mut self.rounded));
        renderer.outline = self.outline;
        renderer.outline_width = self.outline_width;
        renderer.state.window_corners = self.window_corners;
        renderer.state.opacity_scale = self.opacity;
        renderer.state.overwrite_opaque = self.overwrite;
        renderer.state.suppress_window_outlines = self.suppress_outlines;
        renderer.state.suppress_background_blur = self.suppress_blur;
        renderer.state.reveal_hidden_surfaces = self.reveal_hidden;
    }
}
/// Root desk-capture guard; reuse the ordinary nested state snapshot but
/// keep the actual renderer identity, texture cache and logical device.
struct TransitionGuard<'a> {
    isolated: CaptureIsolation<'a>,
    state: NestedState,
}
impl<'a> TransitionGuard<'a> {
    fn new(renderer: &'a mut VulkanRenderer) -> Self {
        let state = NestedState::take(renderer);
        Self {
            isolated: CaptureIsolation::new(renderer, false),
            state,
        }
    }
}
impl Drop for TransitionGuard<'_> {
    fn drop(&mut self) {
        let renderer = &mut *self.isolated.renderer;
        if renderer.in_frame() {
            renderer.cancel_frame();
        }
        self.state.restore(renderer);
    }
}
/// Owns the parent recording and renderer state while a child records.
/// Dropping an aborted/panicking child restores the exact parent and never
/// promotes its authentication or presentation proof.
struct NestedGuard<'a> {
    renderer: &'a mut VulkanRenderer,
    parent: Option<Recording>,
    state: NestedState,
    separate_pending: Option<Vec<Rc<VulkanImage>>>,
    separate_ancestors: Option<Vec<BackdropGeometry>>,
    prior_ancestor_len: usize,
    prior_pending_len: usize,
    share_foreign: bool,
    rollback_foreign: Option<Vec<usize>>,
    clear_clips: bool,
    kept_child: bool,
}
impl<'a> NestedGuard<'a> {
    fn new(
        renderer: &'a mut VulkanRenderer,
        spec: NestedSpec,
        allow_owned_parent_samples: bool,
    ) -> Result<Self> {
        if allow_owned_parent_samples
            && (!spec.isolated || spec.share_foreign || spec.publish_sample)
        {
            return Err(VulkanError::Invalid(
                "owned snapshot must isolate foreign and ancestor state",
            ));
        }
        let pipelines = renderer.pipeline_for(spec.target.image.format())?;
        let mut parent = renderer
            .recording
            .take()
            .ok_or(VulkanError::Invalid("nested pass has no parent"))?;
        let share_foreign = !spec.isolated || spec.share_foreign;
        let rollback_foreign = if spec.isolated && share_foreign {
            Some(
                parent
                    .foreign_reads
                    .iter()
                    .map(|read| read.samples.len())
                    .collect(),
            )
        } else {
            None
        };
        let (native_route, foreign_reads) = if share_foreign {
            (
                parent.native_route,
                std::mem::take(&mut parent.foreign_reads),
            )
        } else {
            (false, Vec::new())
        };
        // Ordinary private capture retains an independent pending producer
        // graph. Only the fixed owned-animation painter may sample its one
        // preceding parent-local version; the ancestor attachment stack is
        // still isolated, and the original FOREIGN ledger never moves.
        let separate_pending = (spec.isolated && !allow_owned_parent_samples)
            .then(|| std::mem::take(&mut renderer.pending_images));
        let prior_pending_len = renderer.pending_images.len();
        let prior_ancestor_len = renderer.ancestors.len();
        let separate_ancestors = if spec.isolated {
            Some(std::mem::take(&mut renderer.ancestors))
        } else {
            renderer
                .ancestors
                .push(parent.backdrop_geometry(&renderer.device));
            None
        };
        let state = NestedState::take(renderer);
        let transform = spec.output.transform;
        renderer.state.set_output_context(spec.output);
        renderer
            .state
            .set_source_color_description(ColorDescription::default());
        if spec.clear_clips {
            renderer.state.replace_rounded_clips(Vec::new());
        }
        renderer.state.paint_clip = spec.clip;
        renderer.state.auth_ui_painted = false;
        renderer.outline_width = 0.;
        renderer.nested_depth += 1;
        renderer.recording = Some(Recording {
            target: RecordingTarget::Local(spec.target),
            pipelines,
            content: spec.content,
            operations: Vec::new(),
            origin: spec.origin,
            transform,
            texture_content: spec.texture_content,
            scissor: spec.scissor,
            preserve_current_contents: false,
            native_damage_forced: false,
            previous: spec.previous,
            publish_sample: spec.publish_sample,
            native_route,
            prefix_root: spec.isolated,
            foreign_reads,
            draws: 0,
        });
        Ok(Self {
            renderer,
            parent: Some(parent),
            state,
            separate_pending,
            separate_ancestors,
            prior_ancestor_len,
            prior_pending_len,
            share_foreign,
            rollback_foreign,
            clear_clips: spec.clear_clips,
            kept_child: false,
        })
    }
    fn finish(&mut self) -> Result<Recording> {
        // Nested texture passes preserve existing parent clips while
        // independent private images start with no clipping.
        let expected = if self.clear_clips {
            &[][..]
        } else {
            self.state.rounded.as_slice()
        };
        if self.renderer.state.rounded_clips() != expected {
            self.renderer
                .fail(VulkanError::Invalid("unbalanced nested rounded clips"));
        }
        if self.renderer.frame_failed() {
            return Err(self
                .renderer
                .failure
                .clone()
                .unwrap_or(VulkanError::Poisoned));
        }
        let mut child = self
            .renderer
            .recording
            .take()
            .ok_or(VulkanError::Invalid("missing nested recording"))?;
        if self.share_foreign {
            self.parent
                .as_mut()
                .expect("nested parent owner")
                .foreign_reads = std::mem::take(&mut child.foreign_reads);
        }
        self.kept_child = true;
        Ok(child)
    }
}
fn rollback_unsubmitted_claims<T>(
    claims: &mut Vec<Rc<T>>,
    lengths: &[usize],
    mut truncate: impl FnMut(&mut T, usize),
) {
    assert!(
        claims.len() >= lengths.len(),
        "unsubmitted capture read ledger"
    );
    claims.truncate(lengths.len());
    for (entry, &count) in claims.iter_mut().zip(lengths) {
        let read = Rc::get_mut(entry).expect("unsubmitted capture read claim is exclusive");
        truncate(read, count);
    }
}
impl Drop for NestedGuard<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() && !self.kept_child {
            self.renderer
                .fail(VulkanError::Invalid("nested painter unwound"));
        }
        if let Some(mut child) = self.renderer.recording.take() {
            if self.share_foreign {
                if let Some(lengths) = self.rollback_foreign.take() {
                    // No command from the failed private painter entered
                    // the issuing graph. Keep only exact pre-existing
                    // parent sample claims, not newly added capture reads.
                    rollback_unsubmitted_claims(
                        &mut child.foreign_reads,
                        &lengths,
                        |read, count| {
                            assert!(
                                read.samples.len() >= count,
                                "unsubmitted capture sample ledger"
                            );
                            read.samples.truncate(count);
                        },
                    );
                }
                self.parent
                    .as_mut()
                    .expect("nested parent owner")
                    .foreign_reads = std::mem::take(&mut child.foreign_reads);
            }
        } else if !self.kept_child && self.share_foreign {
            // An internal typed painter that cancels the whole child can
            // have dropped the moved-away FOREIGN claims. Never restore
            // a parent recording whose exact committed-read ledger may
            // have vanished, even if capture failure isolation later
            // restores a benign failure flag. This parent was unsubmitted.
            if let Some(parent) = self.parent.take() {
                parent.target.release_unsubmitted();
            }
            self.renderer.fail(VulkanError::Invalid(
                "nested recording lost shared sample claims",
            ));
        }
        if let Some(pending) = self.separate_pending.take() {
            self.renderer.pending_images = pending;
        } else if !self.kept_child {
            self.renderer
                .pending_images
                .truncate(self.prior_pending_len);
        }
        if let Some(ancestors) = self.separate_ancestors.take() {
            self.renderer.ancestors = ancestors;
        } else {
            self.renderer.ancestors.truncate(self.prior_ancestor_len);
        }
        self.renderer.recording = self.parent.take();
        self.renderer.nested_depth -= 1;
        self.state.restore(self.renderer);
    }
}

/// The same nonfatal incompatibility decision for owned and guarded copies:
/// the surface caller may create a replacement when the texture is not ours.
fn compatible_copied_texture<'a>(
    device: &Rc<VulkanDevice>,
    texture: &'a dyn Texture,
    format: PixelFormat,
) -> Option<&'a VulkanTexture> {
    let texture = texture.downcast_ref::<VulkanTexture>()?;
    (!texture.rendered_target() && texture.format() == format && texture.image().belongs_to(device))
        .then_some(texture)
}
impl TextureUploader for VulkanRenderer {
    unsafe fn create_texture(
        &mut self,
        size: Size,
        pixels: *const u8,
        len: usize,
        stride: i32,
        format: PixelFormat,
    ) -> Option<Box<dyn Texture>> {
        let pixels = match unsafe { GuardedPixels::copy(size, pixels, len, stride, format) } {
            Ok(pixels) => pixels,
            Err(error) => {
                self.fail(error);
                return None;
            }
        };
        match VulkanTexture::upload_guarded(&self.device, pixels) {
            Ok(texture) => Some(texture),
            Err(error) => {
                self.fail(error);
                None
            }
        }
    }
    unsafe fn update_texture(
        &mut self,
        texture: &dyn Texture,
        pixels: *const u8,
        len: usize,
        stride: i32,
        format: PixelFormat,
        damage: &Region,
    ) -> bool {
        if damage.is_empty() {
            return true;
        }
        let size = texture.size();
        let pixels = match unsafe {
            GuardedPixels::copy_damage(size, pixels, len, stride, format, damage)
        } {
            Ok(pixels) => pixels,
            Err(error) => {
                self.fail(error);
                return false;
            }
        };
        // As before, validate the guarded native span and consume readable
        // selected pixels before the incompatible-texture fallback.
        let Some(texture) = compatible_copied_texture(&self.device, texture, format) else {
            return false;
        };
        match texture.replace_guarded(&self.device, pixels) {
            Ok(()) => true,
            Err(error) => {
                self.fail(error);
                false
            }
        }
    }
}

/// Actual private transfer buffer and optional proof of its exact issuing
/// root command. No user destination/presentation permission. The command
/// owner independently retains the actual buffer even if this revocable
/// protocol handle disappears before submission or completion.
pub(crate) struct VulkanPendingCapture {
    buffer: Rc<VulkanBuffer>,
    size: Size,
    proof: RefCell<Option<Rc<VulkanFenceProof>>>,
    taken: Cell<bool>,
    image: RefCell<Bitmap<'static>>,
}
impl VulkanPendingCapture {
    fn new(buffer: Rc<VulkanBuffer>, size: Size) -> Self {
        Self {
            buffer,
            size,
            proof: RefCell::new(None),
            taken: Cell::new(false),
            image: RefCell::new(Bitmap::default()),
        }
    }
    fn bind_proof(&self, proof: Rc<VulkanFenceProof>) {
        assert!(
            self.proof.borrow().is_none(),
            "private readback issued only once"
        );
        self.proof.replace(Some(proof));
    }
    pub(crate) fn take(&self) -> Bitmap<'static> {
        if self.taken.replace(true) {
            return self.image.borrow().clone();
        }
        let Some(proof) = self.proof.borrow().clone() else {
            return Bitmap::default();
        };
        // Called only by the existing authorized matching-frame owner.
        // Pending proof is not success; wait only bounded, and a timeout
        // leaves the actual submission owner/resource tracker intact.
        if !proof.wait(250_000_000).unwrap_or(false) {
            return Bitmap::default();
        }
        let Ok(bytes) = (unsafe { self.buffer.read_after_proof() }) else {
            return Bitmap::default();
        };
        let image = bitmap_from_rgba(self.size, &bytes);
        self.image.replace(image.clone());
        image
    }
}
/// Capture only the actual imported source owner. Never build a second
/// aliased VkImage with different usage or assume a distinct FD is disjoint.
fn capture_destination(
    device: &Rc<VulkanDevice>,
    buffer: &Rc<dyn SurfaceBuffer>,
    size: Size,
) -> Option<(Rc<ImportedTexture>, Rc<ImportedImage>, bool)> {
    let imported = buffer.imported_texture()?;
    let attrs = buffer.scanout_attributes()?;
    let texture = imported.texture().downcast_ref::<VulkanImportedTexture>()?;
    let storage = &texture.source.owner;
    let image = &storage.image;
    if device.is_poisoned()
        || size.is_empty()
        || buffer.size() != size
        || !std::ptr::eq(imported.attributes(), attrs)
        || attrs.size() != size
        || attrs.format() != Fourcc::Abgr8888 as u32
        || attrs.y_inverted()
        || attrs.plane_count() != 1
        || !Rc::ptr_eq(image.device(), device)
        || image.vk_format() != TARGET_FORMAT
        || image.size() != size
        || image.y_inverted()
        || image.modifier() != attrs.modifier()
        || storage.gem.is_none()
        || ForeignStorageKey::from_fd(attrs.planes().next()?.fd).ok()? != texture.source.key
        || image
            .acquire_barrier(ImageOrigin::Foreign, ImageUse::TransferWrite)
            .is_err()
    {
        return None;
    }
    let alias = texture.source.key != storage.inode;
    let storage = storage.clone();
    Some((imported, storage, alias))
}

/// The actual queue owner retains this exact reservation on acceptance or
/// uncertain submission. If no command is issued it drops normally. If
/// issued, VulkanSubmission drops retained owners ONLY upon exact fence
/// proof; an unproved submit/drop quarantines them instead. Thus Drop never
/// guesses completion or releases this destination on protocol cancellation.
struct CaptureDestinationReservation {
    _claim: ForeignStorageClaim,
    storage: Rc<ImportedImage>,
    imported: Rc<ImportedTexture>,
    alias: bool,
    _buffer: Rc<dyn SurfaceBuffer>,
    lease: Option<SampledBufferLease>,
    failed_after_proof: RefCell<Option<Box<dyn FnOnce()>>>,
}
impl CaptureDestinationReservation {
    fn attributes(&self) -> impl Iterator<Item = &DmaBufAttributes> {
        let canonical = self.storage.gem.as_ref().expect("positive alias receipt");
        let source = self.imported.attributes();
        let extra = self.alias.then_some(&canonical.canonical_attrs);
        std::iter::once(source).chain(extra)
    }
    fn ready(&self) -> bool {
        self.attributes().all(capture_write_ready)
    }
}
impl Drop for CaptureDestinationReservation {
    fn drop(&mut self) {
        if let Some(lease) = self.lease.take() {
            lease.complete(SyncFence::default());
        }
        if let Some(retired) = self.failed_after_proof.borrow_mut().take() {
            retired();
        }
    }
}

/// Private producer image and exact VkFence receipt. It has no renderer
/// texture API and remains TRANSFER_SRC after the producer. No user storage
/// is acquired or written by the output command itself.
pub(crate) struct VulkanPendingGpuCapture {
    device: Rc<VulkanDevice>,
    image: Rc<VulkanImage>,
    coordinator: Weak<VulkanPoolCoordinator>,
    proof: RefCell<Option<Rc<VulkanFenceProof>>>,
    taken: Cell<bool>,
}
impl VulkanPendingGpuCapture {
    fn new(
        device: Rc<VulkanDevice>,
        image: Rc<VulkanImage>,
        coordinator: Weak<VulkanPoolCoordinator>,
    ) -> Self {
        Self {
            device,
            image,
            coordinator,
            proof: RefCell::new(None),
            taken: Cell::new(false),
        }
    }
    fn bind_proof(&self, proof: Rc<VulkanFenceProof>) {
        assert!(
            self.proof.borrow().is_none(),
            "private GPU capture issued only once"
        );
        self.proof.replace(Some(proof));
    }
}
/// Exact same-format, whole-image GPU transfer. The caller owns both
/// images, pins them through the queue proof, and establishes transfer
/// layouts/ownership on the selected destination before recording.
unsafe fn record_capture_copy(
    device: &VulkanDevice,
    command: &VulkanCommand,
    source: &VulkanImage,
    destination: vk::Image,
) {
    let size = source.size();
    let layers = vk::ImageSubresourceLayers::default()
        .aspect_mask(vk::ImageAspectFlags::COLOR)
        .layer_count(1);
    let copy = [vk::ImageCopy::default()
        .src_subresource(layers)
        .dst_subresource(layers)
        .extent(vk::Extent3D {
            width: size.width as u32,
            height: size.height as u32,
            depth: 1,
        })];
    unsafe {
        device.device().cmd_copy_image(
            command.handle(),
            source.raw(),
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            destination,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            &copy,
        );
    }
}
impl PendingCaptureWrite for VulkanPendingGpuCapture {
    fn write(
        &self,
        buffer: &Rc<dyn SurfaceBuffer>,
        authorize_write: &dyn Fn() -> bool,
        failed_after_proof: Box<dyn FnOnce()>,
    ) -> CaptureWriteOutcome {
        use CaptureWriteOutcome::*;
        if self.taken.replace(true) || self.device.is_poisoned() {
            return Rejected;
        }
        let Some(proof) = self.proof.borrow().clone() else {
            return Rejected;
        };
        // The matched presentation generation alone is never GPU proof.
        // No client destination lease or command exists if this fails.
        if !proof.wait(250_000_000).unwrap_or(false) {
            return Rejected;
        }
        if !authorize_write() {
            return Revoked;
        }
        let Some(coordinator) = self.coordinator.upgrade() else {
            return Rejected;
        };
        // Retire only actual completed sample submissions through the same
        // drm/Vulkan pool owner. This can notify callbacks, hence a further
        // authority check remains mandatory immediately before submit.
        if !coordinator.allows_native_issue()
            || coordinator.reap_completed().is_err()
            || !coordinator.allows_native_issue()
        {
            return Rejected;
        }
        if !authorize_write() {
            return Revoked;
        }
        let size = self.image.size();
        let Some((imported, storage, alias)) = capture_destination(&self.device, buffer, size)
        else {
            return Rejected;
        };
        let gem = storage
            .gem
            .as_ref()
            .expect("validated destination GEM identity");
        let Ok(claim) = self
            .device
            .claim_capture_destination(storage.inode, gem.key())
        else {
            // Known retained plane ownership and GPU conflicts are not
            // permission to overwrite another owner's storage.
            return Rejected;
        };
        let Some(lease) = buffer.buffer().try_lease_capture_write() else {
            return Rejected;
        };
        let reservation = Rc::new(CaptureDestinationReservation {
            _claim: claim,
            storage,
            imported,
            alias,
            _buffer: buffer.clone(),
            lease: Some(lease),
            failed_after_proof: RefCell::new(None),
        });
        if !reservation.ready() {
            return Rejected;
        }
        let dest = &reservation.storage.image;
        let Ok(acquire) = dest.acquire_barrier(ImageOrigin::Foreign, ImageUse::TransferWrite)
        else {
            return Rejected;
        };
        let Ok(release) = dest.release_barrier(ImageUse::TransferWrite) else {
            return Rejected;
        };
        let Ok(command) = self.device.command() else {
            return Rejected;
        };
        let Ok(completion) = CompletionSemaphore::new(&self.device) else {
            return Rejected;
        };
        let raw = self.device.device();
        unsafe {
            raw.cmd_pipeline_barrier2(
                command.handle(),
                &vk::DependencyInfo::default().image_memory_barriers(&[acquire]),
            );
            record_capture_copy(&self.device, &command, &self.image, dest.image());
            raw.cmd_pipeline_barrier2(
                command.handle(),
                &vk::DependencyInfo::default().image_memory_barriers(&[release]),
            );
        }
        // The private image has a positively proved producer, same exact
        // RGBA format, upright rows and no parent attachment ancestry.
        // Recheck external access followed by manager authority immediately
        // before the first possible client write (the actual queue submit).
        if !reservation.ready() {
            return Rejected;
        }
        if !authorize_write() {
            return Revoked;
        }
        if !coordinator.allows_native_issue() {
            return Rejected;
        }
        let signals = [vk::SemaphoreSubmitInfo::default()
            .semaphore(completion.raw())
            .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
        let retained: Vec<Rc<dyn Any>> =
            vec![self.image.clone(), reservation.clone(), completion.clone()];
        let mut submission = match unsafe { command.submit_with(&[], &signals, retained) } {
            Ok(submitted) => submitted,
            Err(_) if self.device.is_poisoned() => {
                reservation
                    .failed_after_proof
                    .replace(Some(failed_after_proof));
                return Unproven;
            }
            Err(_) => return Rejected,
        };
        let bridge = match unsafe { completion.export_submitted() } {
            Ok(proof) => {
                let mut attached = true;
                for attrs in reservation.attributes() {
                    attached &=
                        attach_reservation_completion(attrs, ReservationAccess::Write, &proof)
                            .is_ok();
                }
                attached
            }
            Err(_) => false,
        };
        if submission.wait_for_proof().is_err() {
            reservation
                .failed_after_proof
                .replace(Some(failed_after_proof));
            // The actual submission retains or permanently quarantines the
            // destination if proof remains unavailable, including cancellation.
            return Unproven;
        }
        if bridge && !self.device.is_poisoned() {
            Complete
        } else {
            // Actual completion was proved, so it is safe to fail rather
            // than claim success after an incomplete implicit-sync bridge.
            Rejected
        }
    }
}
/// Real Vulkan completion, not a presentation timestamp. Target storage is
/// unavailable for reuse through this handle until the actual fence signals.
pub struct VulkanRenderedFrame {
    target: Rc<VulkanTarget>,
    submission: VulkanSubmission,
    readback: Option<Rc<VulkanBuffer>>,
    complete: bool,
}
impl VulkanRenderedFrame {
    pub fn poll(&mut self) -> Result<bool> {
        if self.complete {
            return Ok(true);
        }
        if self.submission.poll()? {
            self.complete = true;
            self.target.busy.set(false);
        }
        Ok(self.complete)
    }
    pub fn wait(&mut self, timeout_ns: u64) -> Result<bool> {
        if self.complete {
            return Ok(true);
        }
        if self.submission.wait(timeout_ns)? {
            self.complete = true;
            self.target.busy.set(false);
        }
        Ok(self.complete)
    }
    pub fn wait_for_completion(&mut self) -> Result<()> {
        if self.wait(5_000_000_000)? {
            Ok(())
        } else {
            Err(VulkanError::Timeout)
        }
    }
}
impl Drop for VulkanRenderedFrame {
    fn drop(&mut self) {
        // If callers retire this handle before proof, the submission's Drop
        // quarantines the GPU resources. Do not advertise target reuse then.
        let _ = self.poll();
    }
}
/// Source row-major grid indices, exact two-triangle diagonal per cell.
fn grid_cells(columns: usize, rows: usize) -> impl Iterator<Item = [usize; 6]> {
    (0..rows).flat_map(move |row| {
        (0..columns).map(move |column| {
            let a = row * (columns + 1) + column;
            let b = a + 1;
            let c = a + columns + 1;
            [a, b, c, c, b, c + 1]
        })
    })
}

/// The source GLES horizontal half-pixel raster tie is the same convention
/// used by ordinary quads. For a non-affine mesh, move a shared vertex once
/// for the entire mesh and compensate each triangle's own affine UV plane.
/// Never move opposite copies of a shared edge independently.
fn grid_triangle_vertices(
    vertices: &[Vertex],
    columns: usize,
    rows: usize,
    size: Size,
    precision_bits: u32,
) -> Option<Box<[Vertex]>> {
    let count = columns.checked_add(1)?.checked_mul(rows.checked_add(1)?)?;
    let expanded = columns.checked_mul(rows)?.checked_mul(6)?;
    if columns == 0
        || rows == 0
        || count != vertices.len()
        || count > u16::MAX as usize
        || expanded > MAX_VERTICES
        || size.is_empty()
        || vertices.iter().flatten().any(|value| !value.is_finite())
    {
        return None;
    }
    let width = f64::from(size.width);
    let height = f64::from(size.height);
    let grid = 2f64.powi(precision_bits.clamp(4, 24) as i32);
    let physical: Vec<_> = vertices
        .iter()
        .map(|v| {
            [
                (f64::from(v[0]) + 1.) * width * 0.5,
                (f64::from(v[1]) + 1.) * height * 0.5,
                f64::from(v[2]),
                f64::from(v[3]),
            ]
        })
        .collect();
    let snapped: Vec<_> = physical.iter().map(|v| (v[1] * grid).round()).collect();
    let mut tied = vec![false; count];
    for cell in grid_cells(columns, rows) {
        for tri in cell.chunks_exact(3) {
            for (a, b) in [(tri[0], tri[1]), (tri[1], tri[2]), (tri[2], tri[0])] {
                if snapped[a] == snapped[b] && snapped[a].rem_euclid(grid) == grid * 0.5 {
                    tied[a] = true;
                    tied[b] = true;
                }
            }
        }
    }
    let mut moved_y = vec![None; count];
    for i in 0..count {
        if !tied[i] {
            continue;
        }
        let desired = (snapped[i] + 1.) / grid;
        let mut y = (2. * desired / height - 1.) as f32;
        for _ in 0..4 {
            let actual = (f64::from(y) + 1.) * height * 0.5;
            if (actual * grid).round() > snapped[i] {
                break;
            }
            y = y.next_up();
        }
        let actual = (f64::from(y) + 1.) * height * 0.5;
        let delta = actual - physical[i][1];
        if !delta.is_finite()
            || delta <= 0.
            || delta >= 0.5
            || (actual * grid).round() <= snapped[i]
        {
            return None;
        }
        moved_y[i] = Some((y, delta));
    }
    let mut result = Vec::with_capacity(expanded);
    for cell in grid_cells(columns, rows) {
        for tri in cell.chunks_exact(3) {
            let [a, b, c] = [physical[tri[0]], physical[tri[1]], physical[tri[2]]];
            let dx1 = b[0] - a[0];
            let dy1 = b[1] - a[1];
            let dx2 = c[0] - a[0];
            let dy2 = c[1] - a[1];
            let determinant = dx1 * dy2 - dx2 * dy1;
            if determinant == 0. {
                // Degenerate source triangles cover nothing; moving only
                // one vertex could otherwise create spurious fragments.
                continue;
            }
            let slope = |component: usize| {
                (dx1 * (c[component] - a[component]) - dx2 * (b[component] - a[component]))
                    / determinant
            };
            let du_dy = slope(2);
            let dv_dy = slope(3);
            for &index in tri {
                let mut vertex = vertices[index];
                if let Some((y, delta)) = moved_y[index] {
                    vertex[1] = y;
                    vertex[2] = (physical[index][2] + du_dy * delta) as f32;
                    vertex[3] = (physical[index][3] + dv_dy * delta) as f32;
                }
                if !vertex.iter().all(|value| value.is_finite()) {
                    return None;
                }
                result.push(vertex);
            }
        }
    }
    Some(result.into_boxed_slice())
}

fn rect2d(rect: Rect) -> vk::Rect2D {
    vk::Rect2D {
        offset: vk::Offset2D {
            x: rect.x(),
            y: rect.y(),
        },
        extent: vk::Extent2D {
            width: rect.width() as u32,
            height: rect.height() as u32,
        },
    }
}
struct RecordedCommands {
    target: RecordingTarget,
    command: VulkanCommand,
    retained: Vec<Rc<dyn Any>>,
    foreign_reads: Vec<Rc<ForeignRead>>,
    produced: Vec<Rc<VulkanImage>>,
    captures: Vec<PrivateCaptureSink>,
}
/// Find each immutable uploaded image version actually sampled anywhere in
/// this command. Distinct versions of one wrapper remain distinct Rc
/// identities; rendered/nested producers preserve their existing order.
/// A different output may already have issued a version while this graph
/// was being recorded, so query pending state here, not at draw recording.
fn collect_staged_uploads(recording: &Recording) -> Vec<Rc<VulkanImage>> {
    fn visit(
        recording: &Recording,
        seen: &mut HashSet<*const VulkanImage>,
        images: &mut Vec<Rc<VulkanImage>>,
    ) {
        for operation in &recording.operations {
            match operation {
                Operation::Draw(draw, _) => {
                    for sample in &draw.textures {
                        if let Some(image) = sample.local_image()
                            && image.has_pending_upload()
                            && seen.insert(Rc::as_ptr(image))
                        {
                            images.push(image.clone());
                        }
                    }
                }
                Operation::Child(child) | Operation::Capture(child, _) => {
                    visit(child, seen, images);
                }
                Operation::Prefix(prefix) => {
                    for pass in &prefix.passes {
                        visit(pass, seen, images);
                    }
                }
                Operation::Clear(_) | Operation::Mipmaps { .. } => (),
            }
        }
    }
    let mut images = Vec::new();
    visit(recording, &mut HashSet::new(), &mut images);
    images
}

fn record_commands(
    device: &Rc<VulkanDevice>,
    mut recording: Recording,
) -> Result<RecordedCommands> {
    let foreign_reads = std::mem::take(&mut recording.foreign_reads);
    let command = device.command()?;
    let mut retained: Vec<Rc<dyn Any>> = Vec::new();
    let requested_uploads = collect_staged_uploads(&recording);
    let mut produced = record_staged_uploads(device, &command, &requested_uploads, &mut retained)?;
    let mut captures = Vec::new();
    let raw = device.device();
    // Shared native sample acquisition spans every ordered nested pass and
    // the final target. No foreign layout transfer inside dynamic rendering.
    if !foreign_reads.is_empty() {
        let barriers: Vec<_> = foreign_reads
            .iter()
            .map(|read| {
                read.image
                    .acquire_barrier(ImageOrigin::Foreign, ImageUse::Sampled)
            })
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|_| VulkanError::Invalid("native sample acquire"))?;
        unsafe {
            raw.cmd_pipeline_barrier2(
                command.handle(),
                &vk::DependencyInfo::default().image_memory_barriers(&barriers),
            );
        }
    }
    let target = record_pass(
        device,
        &command,
        recording,
        &mut retained,
        &mut produced,
        &mut captures,
        &[],
    )?;
    if !foreign_reads.is_empty() {
        let barriers: Vec<_> = foreign_reads
            .iter()
            .map(|read| read.image.release_barrier(ImageUse::Sampled))
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|_| VulkanError::Invalid("native sample release"))?;
        unsafe {
            raw.cmd_pipeline_barrier2(
                command.handle(),
                &vk::DependencyInfo::default().image_memory_barriers(&barriers),
            );
        }
        for read in &foreign_reads {
            retained.push(read.clone());
        }
    }
    Ok(RecordedCommands {
        target,
        command,
        retained,
        foreign_reads,
        produced,
        captures,
    })
}
/// Begin/resume the same actual attachment. Every prefix suspension ends
/// rendering first, stores all previous writes, and resumes with LOAD.
#[allow(clippy::too_many_arguments)]
unsafe fn begin_color_pass(
    raw: &ash::Device,
    command: &VulkanCommand,
    view: vk::ImageView,
    render_area: Rect,
    content: Rect,
    scissor: Rect,
    load: vk::AttachmentLoadOp,
    vertices: Option<&VulkanBuffer>,
) {
    let attachment = [vk::RenderingAttachmentInfo::default()
        .image_view(view)
        .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
        .load_op(load)
        .store_op(vk::AttachmentStoreOp::STORE)
        .clear_value(vk::ClearValue {
            color: vk::ClearColorValue {
                float32: [0., 0., 0., 0.],
            },
        })];
    let rendering = vk::RenderingInfo::default()
        .render_area(rect2d(render_area))
        .layer_count(1)
        .color_attachments(&attachment);
    let viewport = [vk::Viewport::default()
        .x(content.x() as f32)
        .y(content.y() as f32)
        .width(content.width() as f32)
        .height(content.height() as f32)
        .min_depth(0.)
        .max_depth(1.)];
    unsafe {
        raw.cmd_begin_rendering(command.handle(), &rendering);
        raw.cmd_set_viewport(command.handle(), 0, &viewport);
        raw.cmd_set_scissor(command.handle(), 0, &[rect2d(scissor)]);
        if let Some(vertex) = vertices {
            raw.cmd_bind_vertex_buffers(command.handle(), 0, &[vertex.raw()], &[0]);
        }
    }
}
fn continue_color_attachment(
    device: &VulkanDevice,
    command: &VulkanCommand,
    target: &RecordingTarget,
) {
    // Dynamic rendering provides no implicit inter-pass dependency. A
    // child may never read this parent at all; its next LOAD must still
    // follow the actual previous attachment writes.
    let barriers = [vk::ImageMemoryBarrier2::default()
        .image(target.image())
        .subresource_range(
            vk::ImageSubresourceRange::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .level_count(1)
                .layer_count(1),
        )
        .old_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
        .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .src_stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)
        .src_access_mask(vk::AccessFlags2::COLOR_ATTACHMENT_WRITE)
        .dst_stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)
        .dst_access_mask(
            vk::AccessFlags2::COLOR_ATTACHMENT_READ | vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
        )];
    unsafe {
        device.device().cmd_pipeline_barrier2(
            command.handle(),
            &vk::DependencyInfo::default().image_memory_barriers(&barriers),
        );
    }
}
#[derive(Clone, Copy)]
struct ActivePrefixSource {
    image: vk::Image,
    size: Size,
    blit_source: bool,
}
impl ActivePrefixSource {
    fn new(target: &RecordingTarget, device: &VulkanDevice) -> Self {
        Self {
            image: target.image(),
            size: target.size(),
            blit_source: target.supports_linear_blit_source(device),
        }
    }
}
fn copy_prefix(
    device: &Rc<VulkanDevice>,
    command: &VulkanCommand,
    target: ActivePrefixSource,
    copy: PrefixCopy,
    retained: &mut Vec<Rc<dyn Any>>,
    produced: &mut Vec<Rc<VulkanImage>>,
) -> Result<()> {
    let source = copy.source;
    if source.is_empty() || !Rect::from(target.size).contains_rect(source) || !target.blit_source {
        return Err(VulkanError::Unsupported("unproven linear backdrop source"));
    }
    let destination_features = unsafe {
        device
            .instance()
            .get_physical_device_format_properties(device.physical_handle(), copy.image.format())
    }
    .optimal_tiling_features;
    if !destination_features
        .contains(vk::FormatFeatureFlags::BLIT_DST | vk::FormatFeatureFlags::TRANSFER_DST)
        || copy.image.layout() != vk::ImageLayout::UNDEFINED
    {
        return Err(VulkanError::Unsupported(
            "unproven backdrop blit destination",
        ));
    }
    let raw = device.device();
    let barrier = |old, new, src_stage, src_access, dst_stage, dst_access| {
        [vk::ImageMemoryBarrier2::default()
            .image(target.image)
            .subresource_range(
                vk::ImageSubresourceRange::default()
                    .aspect_mask(vk::ImageAspectFlags::COLOR)
                    .level_count(1)
                    .layer_count(1),
            )
            .old_layout(old)
            .new_layout(new)
            .src_stage_mask(src_stage)
            .src_access_mask(src_access)
            .dst_stage_mask(dst_stage)
            .dst_access_mask(dst_access)
            // A native slot is already acquired to this logical queue.
            // No FOREIGN release occurs during a backdrop suspension.
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)]
    };
    let size = copy.reduced;
    if size.is_empty() || !Rect::from(copy.image.size()).contains_rect(Rect::from(size)) {
        return Err(VulkanError::Invalid("backdrop capture extent"));
    }
    let layers = vk::ImageSubresourceLayers::default()
        .aspect_mask(vk::ImageAspectFlags::COLOR)
        .layer_count(1);
    let regions = [vk::ImageBlit::default()
        .src_subresource(layers)
        .dst_subresource(layers)
        .src_offsets([
            vk::Offset3D {
                x: source.x(),
                y: source.y(),
                z: 0,
            },
            vk::Offset3D {
                x: source.right(),
                y: source.bottom(),
                z: 1,
            },
        ])
        .dst_offsets([
            vk::Offset3D { x: 0, y: 0, z: 0 },
            vk::Offset3D {
                x: size.width,
                y: size.height,
                z: 1,
            },
        ])];
    unsafe {
        let before = barrier(
            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
            vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
            vk::PipelineStageFlags2::TRANSFER,
            vk::AccessFlags2::TRANSFER_READ,
        );
        raw.cmd_pipeline_barrier2(
            command.handle(),
            &vk::DependencyInfo::default().image_memory_barriers(&before),
        );
        transition_image(
            device,
            command,
            &copy.image,
            LocalImageBarrier {
                old: vk::ImageLayout::UNDEFINED,
                new: vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                src_stage: vk::PipelineStageFlags2::NONE,
                src_access: vk::AccessFlags2::NONE,
                dst_stage: vk::PipelineStageFlags2::TRANSFER,
                dst_access: vk::AccessFlags2::TRANSFER_WRITE,
            },
        );
        if size != copy.image.size() {
            let range = [vk::ImageSubresourceRange::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .level_count(1)
                .layer_count(1)];
            raw.cmd_clear_color_image(
                command.handle(),
                copy.image.raw(),
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &vk::ClearColorValue {
                    float32: [0., 0., 0., 0.],
                },
                &range,
            );
            transition_image(
                device,
                command,
                &copy.image,
                LocalImageBarrier {
                    old: vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    new: vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    src_stage: vk::PipelineStageFlags2::TRANSFER,
                    src_access: vk::AccessFlags2::TRANSFER_WRITE,
                    dst_stage: vk::PipelineStageFlags2::TRANSFER,
                    dst_access: vk::AccessFlags2::TRANSFER_WRITE,
                },
            );
        }
        raw.cmd_blit_image(
            command.handle(),
            target.image,
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            copy.image.raw(),
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            &regions,
            if source.size() == size {
                vk::Filter::NEAREST
            } else {
                vk::Filter::LINEAR
            },
        );
        transition_image(
            device,
            command,
            &copy.image,
            LocalImageBarrier {
                old: vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                new: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                src_stage: vk::PipelineStageFlags2::TRANSFER,
                src_access: vk::AccessFlags2::TRANSFER_WRITE,
                dst_stage: vk::PipelineStageFlags2::FRAGMENT_SHADER,
                dst_access: vk::AccessFlags2::SHADER_SAMPLED_READ,
            },
        );
        let after = barrier(
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            vk::PipelineStageFlags2::TRANSFER,
            vk::AccessFlags2::TRANSFER_READ,
            vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
            vk::AccessFlags2::COLOR_ATTACHMENT_READ | vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
        );
        raw.cmd_pipeline_barrier2(
            command.handle(),
            &vk::DependencyInfo::default().image_memory_barriers(&after),
        );
    }
    retained.push(copy.image.clone());
    produced.push(copy.image);
    Ok(())
}
/// Record a distinct immutable, optimal local mip chain after a real
/// preceding base producer. Individual subresources have separate layouts
/// until the chain is complete; no view samples an active attachment or
/// partially generated chain. Accepted submission publishes all levels.
fn record_mip_chain(
    device: &Rc<VulkanDevice>,
    command: &VulkanCommand,
    base: Rc<VulkanImage>,
    chain: Rc<VulkanImage>,
    retained: &mut Vec<Rc<dyn Any>>,
    produced: &mut Vec<Rc<VulkanImage>>,
) -> Result<()> {
    let sizes = mip_levels(base.size())?;
    let levels = sizes.len() as u32;
    if levels < 2
        || base.levels() != 1
        || chain.levels() != levels
        || !base.belongs_to(device)
        || !chain.belongs_to(device)
        || Rc::ptr_eq(&base, &chain)
        || chain.size() != base.size()
        || chain.format() != base.format()
        || !base.usage().contains(vk::ImageUsageFlags::TRANSFER_SRC)
        || !chain.usage().contains(
            vk::ImageUsageFlags::TRANSFER_SRC
                | vk::ImageUsageFlags::TRANSFER_DST
                | vk::ImageUsageFlags::SAMPLED,
        )
        || chain.layout() != vk::ImageLayout::UNDEFINED
        || (base.layout() != vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
            && !produced.iter().any(|done| Rc::ptr_eq(done, &base)))
    {
        return Err(VulkanError::Invalid("unproven local mip source or target"));
    }
    let raw = device.device();
    let transfer_barrier = |level: u32, count: u32, old, new, src, dst, dst_stage| {
        vk::ImageMemoryBarrier2::default()
            .src_stage_mask(if old == vk::ImageLayout::UNDEFINED {
                vk::PipelineStageFlags2::NONE
            } else {
                vk::PipelineStageFlags2::TRANSFER
            })
            .src_access_mask(src)
            .dst_stage_mask(dst_stage)
            .dst_access_mask(dst)
            .old_layout(old)
            .new_layout(new)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .image(chain.raw())
            .subresource_range(
                vk::ImageSubresourceRange::default()
                    .aspect_mask(vk::ImageAspectFlags::COLOR)
                    .base_mip_level(level)
                    .level_count(count)
                    .layer_count(1),
            )
    };
    let submit_barrier = |barrier| unsafe {
        raw.cmd_pipeline_barrier2(
            command.handle(),
            &vk::DependencyInfo::default().image_memory_barriers(&[barrier]),
        );
    };
    let layer = |mip_level| {
        vk::ImageSubresourceLayers::default()
            .aspect_mask(vk::ImageAspectFlags::COLOR)
            .mip_level(mip_level)
            .layer_count(1)
    };
    let offsets = |size: Size| {
        [
            vk::Offset3D::default(),
            vk::Offset3D {
                x: size.width,
                y: size.height,
                z: 1,
            },
        ]
    };
    unsafe {
        transition_image(
            device,
            command,
            &base,
            LocalImageBarrier {
                old: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                new: vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                src_stage: vk::PipelineStageFlags2::ALL_COMMANDS,
                src_access: vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE,
                dst_stage: vk::PipelineStageFlags2::TRANSFER,
                dst_access: vk::AccessFlags2::TRANSFER_READ,
            },
        );
    }
    submit_barrier(transfer_barrier(
        0,
        levels,
        vk::ImageLayout::UNDEFINED,
        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
        vk::AccessFlags2::NONE,
        vk::AccessFlags2::TRANSFER_WRITE,
        vk::PipelineStageFlags2::TRANSFER,
    ));
    let size = base.size();
    let copy = [vk::ImageCopy::default()
        .src_subresource(layer(0))
        .dst_subresource(layer(0))
        .extent(vk::Extent3D {
            width: size.width as u32,
            height: size.height as u32,
            depth: 1,
        })];
    unsafe {
        raw.cmd_copy_image(
            command.handle(),
            base.raw(),
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            chain.raw(),
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            &copy,
        );
        transition_image(
            device,
            command,
            &base,
            LocalImageBarrier {
                old: vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                new: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                src_stage: vk::PipelineStageFlags2::ALL_COMMANDS,
                src_access: vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE,
                dst_stage: vk::PipelineStageFlags2::FRAGMENT_SHADER,
                dst_access: vk::AccessFlags2::SHADER_SAMPLED_READ,
            },
        );
    }
    for i in 1..levels {
        let prior = i - 1;
        submit_barrier(transfer_barrier(
            prior,
            1,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            vk::AccessFlags2::TRANSFER_WRITE,
            vk::AccessFlags2::TRANSFER_READ,
            vk::PipelineStageFlags2::TRANSFER,
        ));
        let blit = [vk::ImageBlit::default()
            .src_subresource(layer(prior))
            .dst_subresource(layer(i))
            .src_offsets(offsets(sizes[prior as usize]))
            .dst_offsets(offsets(sizes[i as usize]))];
        unsafe {
            raw.cmd_blit_image(
                command.handle(),
                chain.raw(),
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                chain.raw(),
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &blit,
                vk::Filter::LINEAR,
            );
        }
        submit_barrier(transfer_barrier(
            prior,
            1,
            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            vk::AccessFlags2::TRANSFER_READ | vk::AccessFlags2::TRANSFER_WRITE,
            vk::AccessFlags2::SHADER_SAMPLED_READ,
            vk::PipelineStageFlags2::FRAGMENT_SHADER,
        ));
    }
    submit_barrier(transfer_barrier(
        levels - 1,
        1,
        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        vk::AccessFlags2::TRANSFER_WRITE,
        vk::AccessFlags2::SHADER_SAMPLED_READ,
        vk::PipelineStageFlags2::FRAGMENT_SHADER,
    ));
    retained.push(base);
    retained.push(chain.clone());
    produced.push(chain);
    Ok(())
}
fn record_prefix(
    device: &Rc<VulkanDevice>,
    command: &VulkanCommand,
    sources: &[ActivePrefixSource],
    prefix: PrefixCapture,
    retained: &mut Vec<Rc<dyn Any>>,
    produced: &mut Vec<Rc<VulkanImage>>,
    captures: &mut Vec<PrivateCaptureSink>,
) -> Result<()> {
    if prefix.copies.is_empty() {
        return Err(VulkanError::Invalid("missing backdrop prefix sources"));
    }
    for copy in prefix.copies {
        let target = *sources
            .get(copy.source_index)
            .ok_or(VulkanError::Invalid("backdrop ancestor source index"))?;
        copy_prefix(device, command, target, copy, retained, produced)?;
    }
    for pass in prefix.passes {
        if !pass.publish_sample
            || !matches!(&pass.target, RecordingTarget::Local(_))
            || !pass.foreign_reads.is_empty()
        {
            return Err(VulkanError::Invalid("invalid backdrop filter pass"));
        }
        record_pass(device, command, pass, retained, produced, captures, &[])?;
    }
    Ok(())
}
/// Each child executes at its exact recorded position. The enclosing
/// attachment is suspended with STORE while descendants capture its prefix;
/// no child samples an active color attachment and no later parent draw can
/// contaminate an earlier ancestor snapshot. Every continuation uses LOAD.
fn record_pass(
    device: &Rc<VulkanDevice>,
    command: &VulkanCommand,
    recording: Recording,
    retained: &mut Vec<Rc<dyn Any>>,
    produced: &mut Vec<Rc<VulkanImage>>,
    captures: &mut Vec<PrivateCaptureSink>,
    ancestors: &[ActivePrefixSource],
) -> Result<RecordingTarget> {
    let target = recording.target;
    let pipelines = recording.pipelines;
    let size = target.size();
    let preserve = recording.preserve_current_contents;
    let private_blur =
        matches!(&target, RecordingTarget::Local(target) if target.image.is_private_blur_scratch());
    if private_blur
        && (!recording.publish_sample
            || recording.prefix_root
            || preserve
            || recording.previous.is_some()
            || recording.content != Rect::from(size)
            || recording.scissor != Rect::from(size)
            || recording.operations.iter().any(|op| !matches!(op, Operation::Clear(_))
                && !matches!(op, Operation::Draw(draw, _) if matches!(draw.program, Program::Blur) && matches!(draw.blend, Blend::Copy))))
    {
        return Err(VulkanError::Invalid(
            "private blur scratch requires full clear producer",
        ));
    }
    if matches!(&target, RecordingTarget::Scanout(slot) if slot.preserves_contents() != preserve) {
        return Err(VulkanError::Invalid(
            "native LOAD requires exact slot content receipt",
        ));
    }
    if preserve {
        if recording.scissor.is_empty()
            || !Rect::from(size).contains_rect(recording.scissor)
            || matches!(&target, RecordingTarget::Local(local) if local.image.layout() == vk::ImageLayout::UNDEFINED)
        {
            return Err(VulkanError::Invalid(
                "repair of uninitialized or invalid attachment",
            ));
        }
        // A foreign prefix/capture/child could read an old final pixel as
        // if it were this frame's lower layers. Do not issue this graph.
        // The driver keeps debt and retries full instead.
        if recording
            .operations
            .iter()
            .any(|op| !matches!(op, Operation::Draw(..) | Operation::Clear(_)))
        {
            return Err(VulkanError::NotReady(
                "slot repair requires ordinary draw operations",
            ));
        }
    }
    let render_area = if preserve {
        recording.scissor
    } else {
        Rect::from(size)
    };
    let draw_runs = adjacent_draw_runs(&recording.operations);
    let count = draw_runs.len();
    debug_assert_eq!(
        draw_runs.iter().map(|run| run.len()).sum::<usize>(),
        recording.draws
    );
    retained.push(pipelines.clone());
    match &target {
        RecordingTarget::Local(target) => retained.push(target.clone()),
        RecordingTarget::Scanout(slot) => retained.push(slot.image().clone()),
    }
    let mut vertices = None;
    let mut vertex_ranges = Vec::with_capacity(count);
    let mut sets = Vec::new();
    if count > 0 {
        let align = (device
            .physical()
            .limits()
            .min_uniform_buffer_offset_alignment as usize)
            .max(1);
        let uniform_stride = shader::MASK_UNIFORM_SIZE.div_ceil(align) * align;
        let mut vertex_data = Vec::with_capacity(recording.draws * 6 * 16);
        let mut uniform_data = vec![0; count * uniform_stride];
        let mut layouts = Vec::with_capacity(count);
        let mut textured = 0;
        for (i, run) in draw_runs.iter().enumerate() {
            let draw = recording.operations[run.start].draw().expect("draw run");
            let first = vertex_data.len() / 16;
            // Append the original triangle lists directly into the existing
            // packed vertex buffer, in exactly their recorded primitive order.
            for operation in &recording.operations[run.clone()] {
                let draw = operation.draw().expect("draw run member");
                let batch = draw.vertices.as_slice();
                let total = (vertex_data.len() / 16)
                    .checked_add(batch.len())
                    .filter(|total| *total <= MAX_VERTICES)
                    .ok_or(VulkanError::Invalid("recorded pass vertex budget"))?;
                if batch.is_empty() || !batch.len().is_multiple_of(3) {
                    return Err(VulkanError::Invalid("recorded draw vertex count"));
                }
                for vertex in batch {
                    for value in vertex {
                        vertex_data.extend_from_slice(&value.to_ne_bytes());
                    }
                }
                debug_assert_eq!(vertex_data.len(), total * 16);
            }
            let vertex_count = u32::try_from(vertex_data.len() / 16 - first)
                .map_err(|_| VulkanError::Invalid("draw vertex count"))?;
            let first =
                u32::try_from(first).map_err(|_| VulkanError::Invalid("first vertex index"))?;
            vertex_ranges.push((first, vertex_count));
            let uniform_len = draw.program.uniform_size();
            if draw.uniforms.len() != uniform_len
                || draw.textures.len() != draw.program.sampler_count()
            {
                return Err(VulkanError::Invalid("effect descriptor ABI"));
            }
            uniform_data[i * uniform_stride..i * uniform_stride + uniform_len]
                .copy_from_slice(&draw.uniforms);
            layouts.push(pipelines.pipeline(draw.program, draw.blend)?.descriptors);
            textured += draw.textures.len() as u32;
        }
        let vertex = VulkanBuffer::host(
            device,
            vertex_data.len(),
            vk::BufferUsageFlags::VERTEX_BUFFER,
        )?;
        vertex.write(&vertex_data)?;
        let uniform = VulkanBuffer::host(
            device,
            uniform_data.len(),
            vk::BufferUsageFlags::UNIFORM_BUFFER,
        )?;
        uniform.write(&uniform_data)?;
        let pool = DescriptorPool::new(device, count as u32, textured)?;
        sets = pool.allocate(&layouts)?;
        for (i, run) in draw_runs.iter().enumerate() {
            let draw = recording.operations[run.start].draw().expect("draw run");
            let buffers = [vk::DescriptorBufferInfo::default()
                .buffer(uniform.raw())
                .offset((i * uniform_stride) as u64)
                .range(draw.program.uniform_size() as u64)];
            let ubo = vk::WriteDescriptorSet::default()
                .dst_set(sets[i])
                .dst_binding(0)
                .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
                .buffer_info(&buffers);
            unsafe { device.device().update_descriptor_sets(&[ubo], &[]) };
            for (index, texture) in draw.textures.iter().enumerate() {
                let images = [vk::DescriptorImageInfo::default()
                    .sampler(texture.sampler(&pipelines))
                    .image_view(
                        texture
                            .view()
                            .ok_or(VulkanError::Invalid("missing sampled view"))?,
                    )
                    .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
                let sampler = vk::WriteDescriptorSet::default()
                    .dst_set(sets[i])
                    .dst_binding(index as u32 + 1)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .image_info(&images);
                unsafe { device.device().update_descriptor_sets(&[sampler], &[]) };
                texture.retain(retained);
            }
        }
        vertices = Some(vertex.clone());
        retained.extend([vertex as Rc<dyn Any>, uniform, pool]);
    }
    let raw = device.device();
    // All resource and pipeline owners are pinned by the returned command.
    // The local image is exclusive, and a native slot carries the exact
    // previous layout/ownership origin (never UNDEFINED for a reused slot).
    match &target {
        RecordingTarget::Local(target) => {
            let old = if let Some(previous) = &recording.previous {
                if !recording.publish_sample
                    || previous.size() != size
                    || previous.format() != target.image.format()
                    || Rc::ptr_eq(previous, &target.image)
                    || (previous.layout() != vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
                        && !produced.iter().any(|done| Rc::ptr_eq(done, previous)))
                {
                    return Err(VulkanError::Invalid("unproven nested previous image"));
                }
                // Source image is retained even when the caller replaced
                // the old snapshot. Copy before LOAD, never clear its
                // untouched pixels or modify any earlier recorded version.
                unsafe {
                    transition_image(
                        device,
                        command,
                        previous,
                        LocalImageBarrier {
                            old: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                            new: vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                            src_stage: vk::PipelineStageFlags2::ALL_COMMANDS,
                            src_access: vk::AccessFlags2::MEMORY_READ
                                | vk::AccessFlags2::MEMORY_WRITE,
                            dst_stage: vk::PipelineStageFlags2::TRANSFER,
                            dst_access: vk::AccessFlags2::TRANSFER_READ,
                        },
                    );
                    transition_image(
                        device,
                        command,
                        &target.image,
                        LocalImageBarrier {
                            old: vk::ImageLayout::UNDEFINED,
                            new: vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                            src_stage: vk::PipelineStageFlags2::NONE,
                            src_access: vk::AccessFlags2::NONE,
                            dst_stage: vk::PipelineStageFlags2::TRANSFER,
                            dst_access: vk::AccessFlags2::TRANSFER_WRITE,
                        },
                    );
                    let layers = vk::ImageSubresourceLayers::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .layer_count(1);
                    let region = [vk::ImageCopy::default()
                        .src_subresource(layers)
                        .dst_subresource(layers)
                        .extent(vk::Extent3D {
                            width: size.width as u32,
                            height: size.height as u32,
                            depth: 1,
                        })];
                    raw.cmd_copy_image(
                        command.handle(),
                        previous.raw(),
                        vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                        target.image.raw(),
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        &region,
                    );
                    transition_image(
                        device,
                        command,
                        previous,
                        LocalImageBarrier {
                            old: vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                            new: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                            src_stage: vk::PipelineStageFlags2::TRANSFER,
                            src_access: vk::AccessFlags2::TRANSFER_READ,
                            dst_stage: vk::PipelineStageFlags2::FRAGMENT_SHADER,
                            dst_access: vk::AccessFlags2::SHADER_SAMPLED_READ,
                        },
                    );
                }
                retained.push(previous.clone());
                vk::ImageLayout::TRANSFER_DST_OPTIMAL
            } else {
                target.image.layout()
            };
            let (src_stage, src_access) = match old {
                vk::ImageLayout::UNDEFINED => {
                    (vk::PipelineStageFlags2::NONE, vk::AccessFlags2::NONE)
                }
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL => (
                    vk::PipelineStageFlags2::TRANSFER,
                    vk::AccessFlags2::TRANSFER_READ,
                ),
                vk::ImageLayout::TRANSFER_DST_OPTIMAL => (
                    vk::PipelineStageFlags2::TRANSFER,
                    vk::AccessFlags2::TRANSFER_WRITE,
                ),
                vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL => (
                    vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
                    vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
                ),
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL if private_blur => (
                    vk::PipelineStageFlags2::ALL_COMMANDS,
                    vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE,
                ),
                _ => return Err(VulkanError::Invalid("unexpected render target layout")),
            };
            unsafe {
                transition_image(
                    device,
                    command,
                    &target.image,
                    LocalImageBarrier {
                        old,
                        new: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                        src_stage,
                        src_access,
                        dst_stage: vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
                        dst_access: vk::AccessFlags2::COLOR_ATTACHMENT_READ
                            | vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
                    },
                );
            }
        }
        RecordingTarget::Scanout(slot) => {
            let barriers = [slot
                .image()
                .acquire_barrier(slot.origin(), ImageUse::ColorAttachment)
                .map_err(|_| VulkanError::Invalid("native attachment acquire"))?];
            unsafe {
                raw.cmd_pipeline_barrier2(
                    command.handle(),
                    &vk::DependencyInfo::default().image_memory_barriers(&barriers),
                );
            }
        }
    }
    let view = target
        .view()
        .ok_or(VulkanError::Invalid("missing attachment view"))?;
    let content = recording.content;
    unsafe {
        begin_color_pass(
            raw,
            command,
            view,
            render_area,
            content,
            recording.scissor,
            if preserve || recording.previous.is_some() {
                vk::AttachmentLoadOp::LOAD
            } else {
                vk::AttachmentLoadOp::CLEAR
            },
            vertices.as_deref(),
        );
        let mut index = 0usize;
        for (operation_index, operation) in recording.operations.into_iter().enumerate() {
            match operation {
                Operation::Clear(color) => {
                    let attachment = [vk::ClearAttachment::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .color_attachment(0)
                        .clear_value(vk::ClearValue {
                            color: vk::ClearColorValue {
                                float32: [color.r, color.g, color.b, color.a],
                            },
                        })];
                    let rectangles = [vk::ClearRect::default()
                        .rect(rect2d(if preserve || recording.previous.is_some() {
                            recording.scissor
                        } else {
                            Rect::from(size)
                        }))
                        .layer_count(1)];
                    raw.cmd_clear_attachments(command.handle(), &attachment, &rectangles);
                }
                Operation::Child(child) => {
                    if !child.publish_sample
                        || !matches!(&child.target, RecordingTarget::Local(_))
                        || !child.foreign_reads.is_empty()
                    {
                        return Err(VulkanError::Invalid("invalid ordered nested pass"));
                    }
                    raw.cmd_end_rendering(command.handle());
                    let mut sources = ancestors.to_vec();
                    sources.push(ActivePrefixSource::new(&target, device));
                    record_pass(
                        device, command, *child, retained, produced, captures, &sources,
                    )?;
                    continue_color_attachment(device, command, &target);
                    begin_color_pass(
                        raw,
                        command,
                        view,
                        render_area,
                        content,
                        recording.scissor,
                        vk::AttachmentLoadOp::LOAD,
                        vertices.as_deref(),
                    );
                }
                Operation::Mipmaps { base, chain } => {
                    if matches!(&target, RecordingTarget::Local(target) if Rc::ptr_eq(&target.image, &base))
                    {
                        return Err(VulkanError::Invalid("active attachment mip source"));
                    }
                    raw.cmd_end_rendering(command.handle());
                    record_mip_chain(device, command, base, chain, retained, produced)?;
                    continue_color_attachment(device, command, &target);
                    begin_color_pass(
                        raw,
                        command,
                        view,
                        render_area,
                        content,
                        recording.scissor,
                        vk::AttachmentLoadOp::LOAD,
                        vertices.as_deref(),
                    );
                }
                Operation::Capture(child, sink) => {
                    if child.publish_sample
                        || !child.prefix_root
                        || !child.foreign_reads.is_empty()
                        || !matches!(&child.target, RecordingTarget::Local(_))
                    {
                        return Err(VulkanError::Invalid("invalid private capture recording"));
                    }
                    raw.cmd_end_rendering(command.handle());
                    // Independent privacy-filtered capture root: deliberately
                    // empty ancestor stack, never sample parent prefix.
                    let captured =
                        record_pass(device, command, *child, retained, produced, captures, &[])?;
                    let RecordingTarget::Local(captured) = captured else {
                        return Err(VulkanError::Invalid("private capture target kind"));
                    };
                    match &sink {
                        PrivateCaptureSink::Pixels(pending, _)
                            if captured.size() != pending.size =>
                        {
                            return Err(VulkanError::Invalid("private capture readback extent"));
                        }
                        PrivateCaptureSink::Gpu(pending)
                            if !Rc::ptr_eq(&captured.image, &pending.image) =>
                        {
                            return Err(VulkanError::Invalid(
                                "private capture GPU source identity",
                            ));
                        }
                        _ => (),
                    }
                    transition_image(
                        device,
                        command,
                        &captured.image,
                        LocalImageBarrier {
                            old: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                            new: vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                            src_stage: vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
                            src_access: vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
                            dst_stage: vk::PipelineStageFlags2::TRANSFER,
                            dst_access: vk::AccessFlags2::TRANSFER_READ,
                        },
                    );
                    if let PrivateCaptureSink::Pixels(pending, kind) = &sink {
                        record_readback(device, command, &captured.image, &pending.buffer);
                        if matches!(kind, PrivateReadbackKind::Animation { landing: true }) {
                            // The local landing image is produced by this exact
                            // private pass, never from a mapped CPU bitmap or
                            // parent attachment. Its recorded sample use follows
                            // the actual transfer and explicit shader layout.
                            transition_image(
                                device,
                                command,
                                &captured.image,
                                LocalImageBarrier {
                                    old: vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                                    new: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                                    src_stage: vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT
                                        | vk::PipelineStageFlags2::TRANSFER,
                                    src_access: vk::AccessFlags2::COLOR_ATTACHMENT_WRITE
                                        | vk::AccessFlags2::TRANSFER_READ,
                                    dst_stage: vk::PipelineStageFlags2::FRAGMENT_SHADER,
                                    dst_access: vk::AccessFlags2::SHADER_SAMPLED_READ,
                                },
                            );
                            produced.push(captured.image.clone());
                        }
                        retained.push(pending.buffer.clone());
                    }
                    // Actual queue owner independently holds the private
                    // source and its exact sink even when authorization
                    // revokes. A GPU sink never becomes a sampleable texture.
                    retained.push(captured.image.clone());
                    captures.push(sink);
                    continue_color_attachment(device, command, &target);
                    begin_color_pass(
                        raw,
                        command,
                        view,
                        render_area,
                        content,
                        recording.scissor,
                        vk::AttachmentLoadOp::LOAD,
                        vertices.as_deref(),
                    );
                }
                Operation::Prefix(prefix) => {
                    raw.cmd_end_rendering(command.handle());
                    let mut sources = ancestors.to_vec();
                    sources.push(ActivePrefixSource::new(&target, device));
                    record_prefix(
                        device, command, &sources, *prefix, retained, produced, captures,
                    )?;
                    continue_color_attachment(device, command, &target);
                    begin_color_pass(
                        raw,
                        command,
                        view,
                        render_area,
                        content,
                        recording.scissor,
                        vk::AttachmentLoadOp::LOAD,
                        vertices.as_deref(),
                    );
                }
                Operation::Draw(draw, _) => {
                    // A run's first member owns its exact common descriptor
                    // and packed vertex range. Later members contributed
                    // vertices only, not an additional GPU command.
                    if draw_runs
                        .get(index)
                        .is_none_or(|run| run.start != operation_index)
                    {
                        continue;
                    }
                    for source in &draw.textures {
                        if let Some(image) = source.local_image() {
                            // A recycled scratch's old accepted layout is
                            // not its current graph's Gaussian producer.
                            if (image.is_private_blur_scratch()
                                || image.has_pending_upload()
                                || image.layout() != vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                                && !produced.iter().any(|done| Rc::ptr_eq(done, image))
                            {
                                return Err(VulkanError::Invalid(
                                    "sample image has no ordered producer",
                                ));
                            }
                            if matches!(&target, RecordingTarget::Local(target) if Rc::ptr_eq(&target.image, image))
                            {
                                return Err(VulkanError::Invalid(
                                    "attachment feedback is unsupported",
                                ));
                            }
                        }
                    }

                    let full_tint = draw.blend == Blend::Multiply;
                    if full_tint {
                        raw.cmd_set_viewport(
                            command.handle(),
                            0,
                            &[vk::Viewport::default()
                                .width(size.width as f32)
                                .height(size.height as f32)
                                .min_depth(0.)
                                .max_depth(1.)],
                        );
                    }
                    let draw_scissor = draw.scissor.unwrap_or(recording.scissor);
                    let draw_scissor = if preserve {
                        draw_scissor.intersected(recording.scissor)
                    } else {
                        draw_scissor
                    };
                    raw.cmd_set_scissor(command.handle(), 0, &[rect2d(draw_scissor)]);
                    let pipeline = pipelines.pipeline(draw.program, draw.blend)?;
                    raw.cmd_bind_pipeline(
                        command.handle(),
                        vk::PipelineBindPoint::GRAPHICS,
                        pipeline.handle,
                    );
                    raw.cmd_bind_descriptor_sets(
                        command.handle(),
                        vk::PipelineBindPoint::GRAPHICS,
                        pipeline.layout,
                        0,
                        &[sets[index]],
                        &[],
                    );
                    raw.cmd_set_blend_constants(
                        command.handle(),
                        &[draw.factor, draw.factor, draw.factor, 1.],
                    );
                    let (first, vertex_count) = vertex_ranges[index];
                    raw.cmd_draw(command.handle(), vertex_count, 1, first, 0);
                    if full_tint {
                        raw.cmd_set_viewport(
                            command.handle(),
                            0,
                            &[vk::Viewport::default()
                                .x(content.x() as f32)
                                .y(content.y() as f32)
                                .width(content.width() as f32)
                                .height(content.height() as f32)
                                .min_depth(0.)
                                .max_depth(1.)],
                        );
                    }
                    index += 1;
                }
            }
        }
        debug_assert_eq!(index, draw_runs.len());
        raw.cmd_end_rendering(command.handle());
    }
    if let RecordingTarget::Scanout(slot) = &target {
        let barriers = [slot
            .image()
            .release_barrier(ImageUse::ColorAttachment)
            .map_err(|_| VulkanError::Invalid("native attachment release"))?];
        unsafe {
            raw.cmd_pipeline_barrier2(
                command.handle(),
                &vk::DependencyInfo::default().image_memory_barriers(&barriers),
            );
        }
    }
    if recording.publish_sample {
        let RecordingTarget::Local(local) = &target else {
            return Err(VulkanError::Invalid("nested target is not local storage"));
        };
        unsafe {
            transition_image(
                device,
                command,
                &local.image,
                LocalImageBarrier {
                    old: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                    new: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                    src_stage: vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
                    src_access: vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
                    dst_stage: vk::PipelineStageFlags2::FRAGMENT_SHADER,
                    dst_access: vk::AccessFlags2::SHADER_SAMPLED_READ,
                },
            );
        }
        produced.push(local.image.clone());
    }
    Ok(target)
}
fn execute_transition(device: &Rc<VulkanDevice>, recording: Recording) -> Result<Rc<VulkanImage>> {
    if !recording.publish_sample
        || !recording.prefix_root
        || !matches!(&recording.target, RecordingTarget::Local(_))
    {
        return Err(VulkanError::Invalid(
            "transition is not a private sample target",
        ));
    }
    let mut pending = Vec::new();
    for read in &recording.foreign_reads {
        read.validate(&mut pending)?;
    }
    let RecordedCommands {
        target,
        command,
        mut retained,
        foreign_reads,
        produced,
        captures,
    } = record_commands(device, recording)?;
    let RecordingTarget::Local(target) = target else {
        return Err(VulkanError::Invalid("transition target kind"));
    };
    if !captures.is_empty() {
        return Err(VulkanError::Invalid(
            "nested private delivery in desk transition",
        ));
    }
    // Actual foreign reservation/acquire proof must remain valid immediately
    // before issuing. This is a separate synchronous PRIVATE command, not
    // the ordinary scanout slot submission, and never reads a display target.
    let completion = if foreign_reads.is_empty() {
        None
    } else {
        Some(
            CompletionSemaphore::new(device)
                .map_err(|_| VulkanError::Invalid("transition completion semaphore"))?,
        )
    };
    for read in &foreign_reads {
        read.validate(&mut pending)?;
    }
    let mut submission = if let Some(completion) = &completion {
        retained.push(completion.clone());
        let signals = [vk::SemaphoreSubmitInfo::default()
            .semaphore(completion.raw())
            .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)];
        // SAFETY: recorded graph fully retains the actual imported sample
        // claims, private attachment, dependencies and fresh binary signal.
        unsafe { command.submit_with(&[], &signals, retained) }?
    } else {
        command.submit(retained)?
    };
    // Only actual accepted queue work advances pending CPU versions and
    // immutable local image layouts. No animation publishes this yet.
    for image in produced {
        image.accept_submitted_sample();
    }
    let mut bridge_complete = true;
    if let Some(completion) = &completion {
        match unsafe { completion.export_submitted() } {
            Ok(proof) => {
                for read in &foreign_reads {
                    for attrs in read.attributes() {
                        bridge_complete &=
                            attach_reservation_completion(attrs, ReservationAccess::Write, &proof)
                                .is_ok();
                    }
                }
            }
            Err(_) => bridge_complete = false,
        }
    }
    // This is an exceptional, synchronous owner (no scanout slot can
    // retain the command after return). Use the same bounded proof wait as
    // the existing synchronous private paths: cold shader compilation on
    // software Mesa can exceed a normal output/capture-delivery deadline.
    // Still publish nothing without positive completion. Unproved timeout
    // or error retains the actual resources via submission quarantine.
    submission.wait_for_proof()?;
    if !bridge_complete || device.is_poisoned() {
        return Err(VulkanError::Invalid(
            "unproved transition reservation bridge",
        ));
    }
    target.busy.set(false);
    Ok(target.image.clone())
}

fn execute(
    device: &Rc<VulkanDevice>,
    recording: Recording,
    readback: bool,
) -> Result<VulkanRenderedFrame> {
    let RecordedCommands {
        target,
        command,
        mut retained,
        foreign_reads: _,
        produced,
        captures,
    } = record_commands(device, recording)?;
    let RecordingTarget::Local(target) = target else {
        return Err(VulkanError::Invalid(
            "native target requires scanout submit",
        ));
    };
    let size = target.size();
    let buffer = if readback {
        let buffer =
            VulkanBuffer::host(device, byte_len(size)?, vk::BufferUsageFlags::TRANSFER_DST)?;
        unsafe {
            transition_image(
                device,
                &command,
                &target.image,
                LocalImageBarrier {
                    old: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                    new: vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    src_stage: vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
                    src_access: vk::AccessFlags2::COLOR_ATTACHMENT_WRITE,
                    dst_stage: vk::PipelineStageFlags2::TRANSFER,
                    dst_access: vk::AccessFlags2::TRANSFER_READ,
                },
            );
            record_readback(device, &command, &target.image, &buffer);
        }
        retained.push(buffer.clone());
        Some(buffer)
    } else {
        None
    };
    let submission = command.submit(retained)?;
    let proof = submission.proof();
    for capture in captures {
        capture.bind_proof(proof.clone());
    }
    for image in produced {
        image.accept_submitted_sample();
    }
    target.image.set_submitted_layout(if readback {
        vk::ImageLayout::TRANSFER_SRC_OPTIMAL
    } else {
        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL
    });
    Ok(VulkanRenderedFrame {
        target,
        submission,
        readback: buffer,
        complete: false,
    })
}

#[cfg(test)]
mod transition_capture_tests {
    use super::*;
    use crate::{
        compositor::{fence_watch::SurfaceDispatcher, shm_pool::ShmPool, surface::SurfaceBuffer},
        core::main_loop::MainLoop,
        scene::scene::Scene,
    };

    fn context(size: Size) -> OutputRenderContext {
        OutputRenderContext {
            output_id: "ordinary".into(),
            logical_viewport: Rect::from(size),
            native_content_rect: Rect::from(size),
            native_target_size: size,
            ..Default::default()
        }
    }
    fn color(r: f32, g: f32, b: f32) -> Color {
        Color { r, g, b, a: 1. }
    }

    #[test]
    fn actual_desk_transition_upright_shm_scene_and_nearest_owned_texture() {
        let device = VulkanDevice::open_offscreen().expect("actual Vulkan ICD");
        let mut renderer = VulkanRenderer::new(device.clone()).unwrap();
        let prior_context = context(Size::new(24, 12));
        renderer.set_output_context(prior_context.clone());
        let target = VulkanTarget::new(&device, prior_context.native_target_size).unwrap();
        assert!(renderer.begin_frame(target.clone()));
        renderer.clear(color(1., 0., 1.));
        renderer.finish_frame_readback().unwrap();
        let main = MainLoop::new().unwrap();
        let mut scene = Scene::default();
        scene.set_background(color(0., 0., 1.));
        scene.set_size(Size::new(4, 2));
        let compositor =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let fd = rustix::fs::memfd_create("desk-transition-shm", rustix::fs::MemfdFlags::CLOEXEC)
            .unwrap();
        let pixels = [0u8, 255, 0, 255].repeat(4);
        rustix::fs::ftruncate(&fd, pixels.len() as u64).unwrap();
        assert_eq!(rustix::io::pwrite(&fd, &pixels, 0).unwrap(), pixels.len());
        let pool = ShmPool::create(fd, pixels.len() as i32).unwrap();
        let surface_size = Size::new(2, 2);
        let buffer: Rc<dyn SurfaceBuffer> = Rc::new(
            pool.create_buffer(surface_size, 0, 8, PixelFormat::Bgra8888)
                .unwrap(),
        );
        compositor
            .mutate(|tree| {
                let id = tree.create_surface();
                tree.set_surface_position(id, Point::default());
                let surface = tree.surface_mut(id).unwrap();
                surface.attach(Some(&buffer), Point::default());
                surface.damage_buffer(Rect::from(surface_size));
                tree.commit(id);
            })
            .unwrap();

        // Physical content is rotated with nonzero margins, but the desk
        // animation receives an upright (4x2) independent local GPU image.
        let output = OutputRenderContext {
            output_id: "rotated".into(),
            logical_viewport: Rect::new(0, 0, 4, 2),
            native_content_rect: Rect::new(1, 2, 2, 4),
            native_target_size: Size::new(5, 8),
            transform: 1,
            frame: 87,
            ..Default::default()
        };
        let activity = device.queue_activity();
        let snapshot = renderer
            .capture_transition_texture(output, &mut |r| {
                assert!(r.state.capturing);
                assert_eq!(r.viewport_size(), Size::new(4, 2));
                assert_eq!(r.state.output_context().transform, 0);
                assert_eq!(
                    r.state.output_context().native_content_rect,
                    Rect::new(0, 0, 4, 2)
                );
                assert_eq!(r.state.output_context().frame, 0);
                assert!(r.state.presentation_submission.is_none());
                compositor
                    .mutate(|tree| tree.update_surface_textures(r, None))
                    .unwrap();
                scene.render(r);
            })
            .expect("actual approved desk capture");
        assert_eq!(device.queue_activity(), (activity.0 + 1, activity.1 + 1));
        assert!(buffer.buffer().is_released());
        assert_eq!(snapshot.size(), Size::new(4, 2));
        let owned = snapshot.downcast_ref::<VulkanTexture>().unwrap();
        assert!(owned.nearest() && owned.rendered_target());
        assert_eq!(
            owned.image().layout(),
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
        );
        assert_eq!(
            renderer.state.output_context().output_id,
            prior_context.output_id
        );
        assert!(!renderer.state.capturing && !renderer.in_frame());
        // Sample transition through the production texture pipeline with
        // magnification, verifying no edge interpolation.
        assert!(renderer.begin_frame(target));
        renderer.clear(TRANSPARENT);
        renderer.draw_texture(snapshot.as_ref(), Rect::new(3, 2, 12, 6), 1.);
        let image = renderer.finish_frame_readback().unwrap();
        for y in 0..12 {
            for x in 0..24 {
                let expected = if (2..8).contains(&y) && (3..9).contains(&x) {
                    0xff00ff00
                } else if (2..8).contains(&y) && (9..15).contains(&x) {
                    0xff0000ff
                } else {
                    0
                };
                assert_eq!(image.pixel(x, y), expected, "desk capture pixel {x},{y}");
            }
        }
    }

    #[test]
    fn failed_or_busy_desk_capture_cannot_submit_and_restores_original_state() {
        let device = VulkanDevice::open_offscreen().expect("actual Vulkan ICD");
        let mut renderer = VulkanRenderer::new(device.clone()).unwrap();
        let context = context(Size::new(8, 6));
        renderer.set_output_context(context.clone());
        let target = VulkanTarget::new(&device, context.native_target_size).unwrap();
        assert!(renderer.begin_frame(target.clone()));
        assert!(
            renderer
                .capture_transition_texture(context.clone(), &mut |_| panic!("busy painter"))
                .is_err()
        );
        assert!(renderer.in_frame());
        renderer.cancel_frame();

        renderer.state.presentation_submission = Some(PresentationSubmission::default());
        renderer.state.auth_ui_painted = true;
        renderer.state.backdrop_scope = 42;
        renderer.state.paint_clip = Some(Rect::new(2, 3, 1, 1));
        renderer.state.set_raster_scale(1.5);
        let activity = device.queue_activity();
        assert!(
            renderer
                .capture_transition_texture(context.clone(), &mut |r| {
                    assert!(r.state.presentation_submission.is_none());
                    assert!(!r.state.auth_ui_painted);
                    r.fill_rect(Rect::new(0, 0, 8, 6), color(1., 0., 0.));
                    r.fail_frame(); // captures must fail closed, independent of output
                })
                .is_err()
        );
        assert!(!renderer.in_frame() && !renderer.frame_failed());
        assert!(renderer.state.auth_ui_painted);
        assert!(renderer.state.presentation_submission.is_some());
        assert_eq!(renderer.state.backdrop_scope, 42);
        assert_eq!(renderer.state.paint_clip, Some(Rect::new(2, 3, 1, 1)));
        assert_eq!(renderer.state.raster_scale(), 1.5);
        assert_eq!(device.queue_activity(), activity);

        // Explicit cancellation is also not an issued capture.
        assert!(
            renderer
                .capture_transition_texture(context.clone(), &mut |r| r.cancel_frame())
                .is_err()
        );
        assert_eq!(device.queue_activity(), activity);
        assert!(!renderer.in_frame() && !renderer.frame_failed());
        renderer.set_output_context(context);
        assert!(renderer.begin_frame(target));
        renderer.clear(color(0., 1., 0.));
        assert_eq!(
            renderer.finish_frame_readback().unwrap().pixel(0, 0),
            0xff00ff00
        );
    }
}

#[cfg(test)]
mod private_capture_tests {
    use super::*;
    fn color(r: f32, g: f32, b: f32, a: f32) -> Color {
        Color { r, g, b, a }
    }
    fn frame() -> (VulkanRenderer, Rc<VulkanTarget>) {
        let device = VulkanDevice::open_offscreen().expect("actual private Vulkan ICD");
        let target = VulkanTarget::new(&device, Size::new(8, 6)).unwrap();
        let mut renderer = VulkanRenderer::new(device).unwrap();
        renderer.set_output_context(OutputRenderContext {
            logical_viewport: Rect::new(0, 0, 8, 6),
            native_target_size: Size::new(8, 6),
            native_content_rect: Rect::new(0, 0, 8, 6),
            ..Default::default()
        });
        assert!(renderer.begin_frame(target.clone()));
        renderer.clear(color(1., 0., 0., 1.));
        (renderer, target)
    }
    #[test]
    fn actual_private_capture_uses_typed_context_not_parent_pixels_and_restores_parent() {
        let (mut renderer, _target) = frame();
        renderer.fill_rect(Rect::new(0, 0, 1, 1), color(1., 0., 0., 1.));
        let parent_vertices = renderer.total_vertices;
        assert_eq!(parent_vertices, 6);
        let parent_context = renderer.state.output_context().clone();
        let output = OutputRenderContext {
            logical_viewport: Rect::new(100, 200, 4, 3),
            native_target_size: Size::new(6, 6),
            native_content_rect: Rect::new(1, 2, 4, 3),
            ..Default::default()
        };
        let pending = renderer
            .capture_owned_image_later(&output, Size::new(6, 6), true, |r| {
                assert!(r.state.capturing);
                assert_eq!(r.state.output_context(), &output);
                assert_eq!(r.total_vertices, 0, "standalone capture fresh budget");
                r.fill_rect(Rect::new(100, 200, 4, 1), color(0., 0., 1., 1.));
                r.fill_rect(Rect::new(100, 201, 4, 2), color(1., 1., 0., 1.));
                assert_eq!(r.total_vertices, 12);
                r.state.auth_ui_painted = true;
            })
            .expect("actual proved private capture");
        assert_eq!(renderer.state.output_context(), &parent_context);
        assert_eq!(
            renderer.total_vertices, parent_vertices,
            "standalone proved capture restores budget"
        );
        assert!(!renderer.state.capturing);
        assert!(!renderer.state.auth_ui_painted);
        assert!(!renderer.frame_failed());
        // Parent continues real own draws after private capture; red
        // protected parent pixels never enter the private scene.
        renderer.fill_rect(Rect::new(6, 4, 2, 2), color(0., 1., 0., 1.));
        let live = renderer.finish_frame_readback().unwrap();
        assert_eq!(live.pixel(1, 2), 0xffff0000);
        assert_eq!(live.pixel(7, 5), 0xff00ff00);
        let captured = pending.take();
        assert_eq!(captured.size(), Size::new(6, 6));
        assert_eq!(captured.pixel(0, 0), 0);
        assert_eq!(captured.pixel(1, 2), 0xff0000ff);
        assert_eq!(captured.pixel(4, 4), 0xffffff00);
        assert_eq!(captured.pixel(5, 5), 0);
        assert_eq!(captured.bits(), pending.take().bits());
    }
    #[test]
    fn actual_private_capture_revoke_or_failed_painter_does_not_poison_safe_parent() {
        let (mut renderer, _target) = frame();
        let output = renderer.state.output_context().clone();
        let pending = renderer
            .capture_owned_image_later(&output, Size::new(8, 6), false, |r| {
                r.fill_rect(Rect::new(0, 0, 8, 6), color(0., 0., 1., 1.));
            })
            .unwrap();
        // Simulate authorization revoked before delivery. This handle has
        // actual checked completion, so dropping it cannot poison device or
        // force release of an unknown GPU resource.
        drop(pending);
        assert!(!renderer.device.is_poisoned());
        assert!(
            renderer
                .capture_owned_image_later(&output, Size::new(8, 6), false, |r| {
                    r.clear(color(0., 1., 0., 1.));
                    r.fail_frame();
                })
                .is_none()
        );
        assert!(!renderer.frame_failed());
        assert!(!renderer.state.capturing);
        let parent = renderer.finish_frame_readback().unwrap();
        assert_eq!(parent.pixel(2, 3), 0xffff0000);
    }
    #[test]
    fn actual_same_submit_private_capture_binds_only_accepted_fence_and_survives_revoke() {
        let (mut renderer, target) = frame();
        let output = renderer.state.output_context().clone();
        let size = target.size();
        // Same command path as native capture, but this is explicitly a
        // local Vulkan target, not a simulated DRM slot/foreign import.
        let pending = renderer
            .record_capture_in_frame(&output, size, false, &mut |r| {
                assert!(r.state.capturing);
                r.fill_rect(Rect::new(0, 0, 8, 6), color(0., 0., 1., 1.));
            })
            .unwrap();
        assert!(pending.proof.borrow().is_none(), "not yet accepted");
        let revoked = renderer
            .record_capture_in_frame(&output, size, false, &mut |r| {
                r.fill_rect(Rect::from(size), color(1., 1., 0., 1.));
            })
            .unwrap();
        drop(revoked);
        assert!(!renderer.device.is_poisoned());
        renderer.fill_rect(Rect::new(6, 4, 2, 2), color(0., 1., 0., 1.));
        let live = renderer.finish_frame_readback().unwrap();
        assert_eq!(live.pixel(2, 2), 0xffff0000);
        assert_eq!(live.pixel(7, 5), 0xff00ff00);
        assert!(pending.proof.borrow().as_ref().unwrap().poll().unwrap());
        let image = pending.take();
        assert_eq!(image.pixel(2, 2), 0xff0000ff);
        assert_eq!(image.pixel(7, 5), 0xff0000ff);
        assert!(!renderer.device.is_poisoned());
    }
    #[test]
    fn actual_private_gpu_capture_deferred_source_and_exclusive_copy() {
        use crate::{
            compositor::shm_pool::ShmPool,
            render::{foreign_storage::ForeignPlaneRoute, scanout::ScanoutDeviceId},
        };
        use std::os::fd::AsFd;
        let (mut renderer, target) = frame();
        let output = renderer.state.output_context().clone();
        let size = target.size();
        let device = renderer.device.clone();
        let coordinator = VulkanPoolCoordinator::new(device.clone());
        renderer.capture_coordinator = Rc::downgrade(&coordinator);
        assert!(coordinator.allows_native_issue());
        // Local target exercises the production private source/transfer
        // path; it is NOT a physical DMA-BUF, native KMS or proof of modifiers.
        renderer.recording.as_mut().unwrap().native_route = true;
        let pending = renderer
            .record_capture_write(&output, size, |r| {
                r.fill_rect(Rect::new(0, 0, 8, 2), color(0., 0., 1., 1.));
                r.fill_rect(Rect::new(0, 2, 8, 4), color(1., 1., 0., 1.));
            })
            .unwrap();
        assert!(pending.proof.borrow().is_none());
        let fd =
            rustix::fs::memfd_create("deferred-capture-proof", rustix::fs::MemfdFlags::CLOEXEC)
                .unwrap();
        rustix::fs::ftruncate(&fd, (size.width * size.height * 4) as u64).unwrap();
        let pool = ShmPool::create(fd, size.width * size.height * 4).unwrap();
        let shm: Rc<dyn SurfaceBuffer> = Rc::new(
            pool.create_buffer(size, 0, size.width * 4, PixelFormat::Bgra8888)
                .unwrap(),
        );
        let activity = device.queue_activity();
        assert_eq!(
            pending.write(
                &shm,
                &|| panic!("unissued source must reject before authority"),
                Box::new(|| panic!("no issued write"))
            ),
            CaptureWriteOutcome::Rejected
        );
        assert_eq!(device.queue_activity(), activity);
        // A distinct source receipt remains eligible after exact submission.
        let pending = renderer
            .record_capture_write(&output, size, |r| {
                r.fill_rect(Rect::new(0, 0, 8, 2), color(0., 0., 1., 1.));
                r.fill_rect(Rect::new(0, 2, 8, 4), color(1., 1., 0., 1.));
            })
            .unwrap();
        let denied = renderer
            .record_capture_write(&output, size, |r| {
                r.fill_rect(Rect::from(size), color(0., 1., 0., 1.));
            })
            .unwrap();
        let retired = renderer
            .record_capture_write(&output, size, |r| {
                r.fill_rect(Rect::from(size), color(0., 1., 0., 1.));
            })
            .unwrap();
        let live = renderer.finish_frame_readback().unwrap();
        assert_eq!(live.pixel(3, 0), 0xffff0000);
        assert_eq!(live.pixel(3, 5), 0xffff0000);
        assert!(pending.proof.borrow().as_ref().unwrap().poll().unwrap());
        let activity = device.queue_activity().0;
        assert_eq!(
            denied.write(&shm, &|| false, Box::new(|| panic!("no issued write"))),
            CaptureWriteOutcome::Revoked
        );
        assert_eq!(device.queue_activity().0, activity);
        assert!(!device.is_poisoned());
        assert!(renderer.capture_destination_formats().is_empty());
        assert_eq!(renderer.capture_destination_device(), 0);

        // Actual queue + shared arbiter proof: no new capture write from an
        // arbitrary disjoint-looking inode while any foreign owner remains.
        let a = rustix::fs::memfd_create("capture-foreign-owner", rustix::fs::MemfdFlags::CLOEXEC)
            .unwrap();
        let b = rustix::fs::memfd_create("capture-destination", rustix::fs::MemfdFlags::CLOEXEC)
            .unwrap();
        let a = ForeignStorageKey::from_fd(a.as_fd()).unwrap();
        let b = ForeignStorageKey::from_fd(b.as_fd()).unwrap();
        let route = ScanoutDeviceId::new();
        let gem = ForeignGemKey::new(route, 31).unwrap();
        let graphics = device.claim_foreign_storage(a).unwrap();
        assert!(device.claim_capture_destination(b, gem).is_err());
        drop(graphics);
        let lease = Rc::new(device.claim_capture_destination(b, gem).unwrap());
        assert!(device.claim_foreign_storage(a).is_err());
        assert!(
            device
                .foreign_storage_claims()
                .acquire_plane(a, ForeignPlaneRoute::new(route, 17))
                .is_err()
        );

        // Actual software transfer using the exact production VkImageCopy,
        // but a private local receiving image, not foreign storage.
        let destination = VulkanTarget::new(&device, size).unwrap();
        let bytes = VulkanBuffer::host(
            &device,
            byte_len(size).unwrap(),
            vk::BufferUsageFlags::TRANSFER_DST,
        )
        .unwrap();
        let command = device.command().unwrap();
        unsafe {
            transition_image(
                &device,
                &command,
                &destination.image,
                LocalImageBarrier {
                    old: vk::ImageLayout::UNDEFINED,
                    new: vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    src_stage: vk::PipelineStageFlags2::NONE,
                    src_access: vk::AccessFlags2::NONE,
                    dst_stage: vk::PipelineStageFlags2::TRANSFER,
                    dst_access: vk::AccessFlags2::TRANSFER_WRITE,
                },
            );
            record_capture_copy(&device, &command, &pending.image, destination.image.raw());
            transition_image(
                &device,
                &command,
                &destination.image,
                LocalImageBarrier {
                    old: vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    new: vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    src_stage: vk::PipelineStageFlags2::TRANSFER,
                    src_access: vk::AccessFlags2::TRANSFER_WRITE,
                    dst_stage: vk::PipelineStageFlags2::TRANSFER,
                    dst_access: vk::AccessFlags2::TRANSFER_READ,
                },
            );
            record_readback(&device, &command, &destination.image, &bytes);
        }
        let mut submission = command
            .submit(vec![
                pending.image.clone(),
                destination.clone(),
                bytes.clone(),
                lease.clone(),
            ])
            .unwrap();
        drop(lease);
        assert!(device.claim_foreign_storage(a).is_err());
        submission.wait_for_proof().unwrap();
        let captured = bitmap_from_rgba(size, &unsafe { bytes.read_after_proof() }.unwrap());
        assert_eq!(captured.pixel(3, 0), 0xff0000ff);
        assert_eq!(captured.pixel(3, 5), 0xffffff00);
        drop(submission);
        assert!(device.claim_foreign_storage(a).is_ok());

        // A retained positive producer receipt cannot issue on a normally
        // withdrawn (non-poisoned) native owner, even with matching authority.
        let activity = device.queue_activity().0;
        coordinator.retire_all();
        assert!(coordinator.fatal_error().is_none());
        assert!(!coordinator.allows_native_issue());
        assert_eq!(
            retired.write(&shm, &|| true, Box::new(|| panic!("no issued write"))),
            CaptureWriteOutcome::Rejected
        );
        assert_eq!(device.queue_activity().0, activity);
    }

    #[test]
    fn actual_abandoned_or_failed_same_submit_capture_cannot_publish_and_restores_budget() {
        let (mut renderer, target) = frame();
        renderer.fill_rect(Rect::new(0, 0, 1, 1), color(1., 0., 0., 1.));
        let output = renderer.state.output_context().clone();
        let size = target.size();
        let prior = (
            renderer.total_draws,
            renderer.total_passes,
            renderer.nested_bytes,
            renderer.total_vertices,
        );
        assert_eq!(prior.3, 6);
        let operation_count = renderer.recording.as_ref().unwrap().operations.len();
        use crate::render::{foreign_storage::ForeignPlaneRoute, scanout::ScanoutDeviceId};
        use std::os::fd::AsFd;
        // Controlled actual arbiter claim, not a real native FB. The
        // isolated painter must reject the known KMS-owner conflict without
        // publishing a private image or retiring the unrelated owner.
        let fd =
            rustix::fs::memfd_create("capture-plane-conflict", rustix::fs::MemfdFlags::CLOEXEC)
                .unwrap();
        let key = ForeignStorageKey::from_fd(fd.as_fd()).unwrap();
        assert!(ForeignStorageKey::validated_dma_buf(fd.as_fd()).is_err());
        let claims = renderer.device.foreign_storage_claims().clone();
        let plane = claims
            .acquire_plane(key, ForeignPlaneRoute::new(ScanoutDeviceId::new(), 7))
            .unwrap();
        assert!(
            renderer
                .record_capture_in_frame(&output, size, false, &mut |r| {
                    assert_eq!(
                        r.total_vertices, prior.3,
                        "shared capture starts with parent budget"
                    );
                    r.fill_rect(Rect::from(size), color(0., 1., 0., 1.));
                    assert_eq!(r.total_vertices, prior.3 + 6);
                    let conflict = match r.device.claim_foreign_storage(key) {
                        Err(error) => error,
                        Ok(_) => panic!("capture entered retained plane storage"),
                    };
                    assert!(matches!(&conflict, VulkanError::ForeignPlaneOwned));
                    assert!(!conflict.is_retryable_gpu_dependency());
                    r.fail(conflict);
                })
                .is_err()
        );
        assert_eq!(
            prior,
            (
                renderer.total_draws,
                renderer.total_passes,
                renderer.nested_bytes,
                renderer.total_vertices,
            )
        );
        assert_eq!(
            operation_count,
            renderer.recording.as_ref().unwrap().operations.len()
        );
        assert!(!renderer.frame_failed());
        assert!(matches!(
            renderer.device.claim_foreign_storage(key),
            Err(VulkanError::ForeignPlaneOwned)
        ));
        drop(plane); // never-issued controlled reservation, not fake KMS retirement
        assert!(renderer.device.claim_foreign_storage(key).is_ok());
        let pending = renderer
            .record_capture_in_frame(&output, size, false, &mut |r| {
                r.fill_rect(Rect::from(size), color(0., 1., 0., 1.));
            })
            .unwrap();
        assert!(
            renderer.total_draws > prior.0
                && renderer.total_passes > prior.1
                && renderer.nested_bytes > prior.2
        );
        assert_eq!(
            renderer.total_vertices,
            prior.3 + 6,
            "accepted shared capture charges aggregate budget"
        );
        renderer.cancel_frame();
        assert!(
            pending.take().is_null(),
            "unissued private capture is not proven"
        );
        assert!(!renderer.device.is_poisoned());
        assert!(renderer.begin_frame(target));
        renderer.clear(color(1., 0., 0., 1.));
        assert_eq!(
            renderer.finish_frame_readback().unwrap().pixel(2, 2),
            0xffff0000
        );
    }
    #[test]
    fn actual_same_submit_revoked_after_issue_retains_private_transfer_buffer() {
        let (mut renderer, target) = frame();
        let output = renderer.state.output_context().clone();
        let pending = renderer
            .record_capture_in_frame(&output, target.size(), false, &mut |r| {
                r.fill_rect(Rect::from(target.size()), color(0., 0., 1., 1.));
            })
            .unwrap();
        let weak = Rc::downgrade(&pending.buffer);
        let mut owner = renderer.finish_frame().unwrap();
        assert!(
            pending.proof.borrow().is_some(),
            "actual accepted submission"
        );
        drop(pending);
        assert!(
            weak.upgrade().is_some(),
            "actual issuing owner retains private GPU buffer"
        );
        assert!(!renderer.device.is_poisoned());
        owner.wait_for_completion().unwrap();
        drop(owner);
        assert!(
            weak.upgrade().is_none(),
            "retired actual private buffer after proof"
        );
        assert!(!renderer.device.is_poisoned());
    }
    #[test]
    fn internal_capture_cancel_cannot_restore_parent_with_missing_shared_claims() {
        let (mut renderer, target) = frame();
        let output = renderer.state.output_context().clone();
        // Internal typed painter misuse, not an ordinary protocol revoke.
        // Root must discard its unsubmitted command rather than restore a
        // potentially missing FOREIGN read ledger.
        assert!(
            renderer
                .record_capture_in_frame(&output, target.size(), false, &mut |r| {
                    r.cancel_frame();
                })
                .is_err()
        );
        assert!(!renderer.in_frame());
        assert!(!target.busy());
        assert!(renderer.finish_frame().is_err());
        assert!(!renderer.device.is_poisoned());
        assert!(renderer.begin_frame(target));
        renderer.clear(color(1., 0., 0., 1.));
        assert_eq!(
            renderer.finish_frame_readback().unwrap().pixel(2, 3),
            0xffff0000
        );
    }
    #[test]
    fn failed_capture_rollback_keeps_only_exact_original_claims() {
        // Exact production rollback helper with independent ownership
        // tokens; this deterministic ledger test is not a fake DMA-BUF.
        let original = Rc::new(());
        let added = Rc::new(());
        let new_read = Rc::new(());
        let mut claims = vec![
            Rc::new(vec![original.clone(), added.clone()]),
            Rc::new(vec![new_read.clone()]),
        ];
        assert_eq!(Rc::strong_count(&original), 2);
        assert_eq!(Rc::strong_count(&added), 2);
        assert_eq!(Rc::strong_count(&new_read), 2);
        rollback_unsubmitted_claims(&mut claims, &[1], |read, count| read.truncate(count));
        assert_eq!(claims.len(), 1);
        assert!(Rc::ptr_eq(&claims[0][0], &original));
        assert_eq!(Rc::strong_count(&original), 2);
        assert_eq!(Rc::strong_count(&added), 1);
        assert_eq!(Rc::strong_count(&new_read), 1);
    }
}

#[cfg(test)]
mod import_alias_tests {
    use super::*;
    use std::os::fd::AsFd;
    #[test]
    fn exact_live_inode_layout_alias_reuses_one_owner_incompatible_is_refused() {
        // Actual fd alias identity test only; memfd is NOT a DMA-BUF and
        // the production importer rejects it at validate_dma_buf_fd above.
        let fd = rustix::fs::memfd_create("vulkan-import-alias", rustix::fs::MemfdFlags::CLOEXEC)
            .unwrap();
        let duplicate = fd.try_clone().unwrap();
        let independent =
            rustix::fs::memfd_create("vulkan-import-alias", rustix::fs::MemfdFlags::CLOEXEC)
                .unwrap();
        let key = ForeignStorageKey::from_fd(fd.as_fd()).unwrap();
        let alias = ForeignStorageKey::from_fd(duplicate.as_fd()).unwrap();
        let other = ForeignStorageKey::from_fd(independent.as_fd()).unwrap();
        let descriptor = ImportDescriptor {
            size: Size::new(4, 4),
            fourcc: 123,
            modifier: 7,
            offset: 0,
            stride: 16,
            y_inverted: false,
        };
        let incompatible = ImportDescriptor {
            stride: 32,
            ..descriptor
        };
        let mut cache = ImportAliases::default();
        assert!(cache.lookup(key, descriptor).unwrap().is_none());
        let owner = Rc::new(());
        let _ = cache.remember(key, descriptor, &owner, None);
        let same = cache.lookup(alias, descriptor).unwrap().unwrap();
        assert!(Rc::ptr_eq(&owner, &same.owner));
        assert!(cache.lookup(alias, incompatible).is_err());
        assert!(cache.lookup(other, incompatible).unwrap().is_none());
        drop(owner);
        assert!(cache.lookup(alias, incompatible).is_err());
        drop(same);
        assert!(cache.lookup(alias, incompatible).unwrap().is_none());
        assert!(cache.entries.is_empty());
    }
    #[test]
    fn positive_gem_alias_reuses_one_exact_owner_and_preserves_inode_fallback() {
        use crate::render::scanout::ScanoutDeviceId;
        let make_key = || {
            let fd =
                rustix::fs::memfd_create("controlled-gem-key", rustix::fs::MemfdFlags::CLOEXEC)
                    .unwrap();
            let key = ForeignStorageKey::from_fd(fd.as_fd()).unwrap();
            assert!(ForeignStorageKey::validated_dma_buf(fd.as_fd()).is_err());
            (fd, key)
        };
        let (_a, a) = make_key();
        let (_b, b) = make_key();
        let (_fallback_fd, fallback) = make_key();
        assert_ne!(a, b);
        let gem = ForeignGemKey::new(ScanoutDeviceId::new(), 42).unwrap();
        let descriptor = ImportDescriptor {
            size: Size::new(4, 4),
            fourcc: 123,
            modifier: 7,
            offset: 0,
            stride: 16,
            y_inverted: false,
        };
        let incompatible = ImportDescriptor {
            offset: 4,
            ..descriptor
        };
        let mut aliases = ImportAliases::default();
        // Missing optional alias proof retains the original inode cache,
        // with an independent actual owner. No inferred GEM binding.
        let fallback_owner = Rc::new(());
        let fallback_source = aliases.remember(fallback, descriptor, &fallback_owner, None);
        assert!(aliases.lookup_gem(gem, descriptor).unwrap().is_none());
        assert!(Rc::ptr_eq(
            &aliases.lookup(fallback, descriptor).unwrap().unwrap().owner,
            &fallback_owner
        ));

        let canonical_owner = Rc::new(());
        let original = aliases.remember(a, descriptor, &canonical_owner, Some(gem));
        assert!(aliases.lookup_gem(gem, incompatible).is_err());
        let proved = aliases.lookup_gem(gem, descriptor).unwrap().unwrap();
        assert!(Rc::ptr_eq(&proved, &canonical_owner));
        let peer = aliases.remember_peer(b, descriptor, &proved);
        assert_eq!(peer.key, b);
        assert!(Rc::ptr_eq(&peer.owner, &original.owner));
        assert!(aliases.lookup(b, incompatible).is_err());
        let repeat = aliases.lookup(b, descriptor).unwrap().unwrap();
        assert!(Rc::ptr_eq(&peer, &repeat));
        // Retiring peer wrappers does not grow a dead per-inode index.
        // Original inode/GEM still resolve the retained actual owner.
        drop(peer);
        drop(repeat);
        assert!(aliases.lookup(b, descriptor).unwrap().is_none());
        assert!(Rc::ptr_eq(
            &aliases.lookup(a, descriptor).unwrap().unwrap().owner,
            &canonical_owner
        ));
        assert!(Rc::ptr_eq(
            &aliases.lookup_gem(gem, descriptor).unwrap().unwrap(),
            &proved
        ));
        drop(original);
        drop(proved);
        drop(canonical_owner);
        assert!(aliases.lookup_gem(gem, descriptor).unwrap().is_none());
        assert!(aliases.lookup(a, descriptor).unwrap().is_none());
        drop(fallback_source);
        drop(fallback_owner);
        assert!(aliases.lookup(fallback, descriptor).unwrap().is_none());
        assert!(aliases.entries.is_empty());
    }
}

#[cfg(test)]
mod blur_scratch_tests {
    use super::*;

    #[test]
    fn actual_private_blur_scratch_reuses_only_retired_storage_and_current_pixels() {
        let size = Size::new(32, 24);
        let device = VulkanDevice::open_offscreen().expect("actual Mesa Vulkan device");
        let mut renderer = VulkanRenderer::new(device.clone()).unwrap();
        let target = VulkanTarget::new(&device, size).unwrap();
        let scene = Scene::default();
        scene.set_size(size);
        renderer.set_output_context(OutputRenderContext {
            native_target_size: size,
            logical_viewport: Rect::from(size),
            native_content_rect: Rect::from(size),
            ..Default::default()
        });
        let material = GlassParams {
            plain_sigma: 3.,
            opacity: 0.9,
            ..Default::default()
        };
        let blur = |r: &mut VulkanRenderer| {
            r.draw_background_blur(
                Rect::new(5, 4, 22, 16),
                4,
                Rect::from(size),
                &material,
                &Path::new(),
                0,
            );
        };
        let paint_prefix = |r: &mut VulkanRenderer, alternate: bool| {
            let red = if alternate { 0. } else { 1. };
            let green = if alternate { 1. } else { 0. };
            r.clear(Color {
                r: red,
                g: green,
                b: 0.,
                a: 1.,
            });
            r.fill_rect(
                Rect::new(16, 0, 16, 24),
                Color {
                    r: green,
                    g: 0.,
                    b: red,
                    a: 1.,
                },
            );
        };
        let paint = |r: &mut VulkanRenderer, alternate: bool| {
            paint_prefix(r, alternate);
            blur(r);
            // Foreground follows the sampled prefix, not vice versa.
            r.fill_rect(
                Rect::new(12, 10, 3, 3),
                Color {
                    r: 1.,
                    g: 0.,
                    b: 1.,
                    a: 1.,
                },
            );
        };
        let begin_ordinary = |r: &mut VulkanRenderer| {
            assert!(r.begin_frame(target.clone()));
            r.configure_private_blur_scratch(true, &scene);
            assert!(r.ordinary_blur_scratch_scope());
        };
        assert!(renderer.begin_frame(target.clone()));
        paint(&mut renderer, false);
        let reference = renderer.finish_frame_readback().unwrap();
        assert!(renderer.blur_scratch.is_empty(), "no ordinary source grant");
        assert_eq!(reference.pixel(0, 0), 0xffff0000);
        assert_ne!(
            reference.pixel(15, 8),
            0xffff0000,
            "actual Gaussian filtered pixels"
        );
        assert_eq!(reference.pixel(12, 10), 0xffff00ff);

        begin_ordinary(&mut renderer);
        paint(&mut renderer, true);
        assert_eq!(renderer.blur_scratch.len(), 1);
        let first = renderer.blur_scratch[0].image.raw();
        let alternate = renderer.finish_frame_readback().unwrap();
        assert_ne!(alternate.bits(), reference.bits());
        assert_eq!(
            renderer.blur_scratch[0].image.layout(),
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
        );
        assert_eq!(Rc::strong_count(&renderer.blur_scratch[0]), 1);
        assert_eq!(Rc::strong_count(&renderer.blur_scratch[0].image), 1);
        begin_ordinary(&mut renderer);
        paint(&mut renderer, false);
        assert_eq!(renderer.blur_scratch.len(), 1);
        assert_eq!(
            renderer.blur_scratch[0].image.raw(),
            first,
            "actual retired Vulkan allocation reused"
        );
        let reused = renderer.finish_frame_readback().unwrap();
        assert_eq!(
            reused.bits(),
            reference.bits(),
            "no stale alternate prefix or padding"
        );

        // Two writes in the same live graph must acquire distinct scratch
        // storage. Even a positively completed submission keeps its exact
        // retained resources until that owner is discharged.
        begin_ordinary(&mut renderer);
        paint(&mut renderer, true);
        assert_eq!(renderer.blur_scratch[0].image.raw(), first);
        blur(&mut renderer);
        assert_eq!(renderer.blur_scratch.len(), 2);
        let second = renderer.blur_scratch[0].image.raw();
        assert_ne!(second, first);
        let mut held = renderer.finish_frame().unwrap();
        held.wait_for_completion().unwrap();
        assert!(
            renderer
                .blur_scratch
                .iter()
                .all(|t| Rc::strong_count(t) > 1)
        );
        begin_ordinary(&mut renderer);
        paint(&mut renderer, false);
        assert_eq!(renderer.blur_scratch.len(), 3);
        let third = renderer.blur_scratch[0].image.raw();
        assert_ne!(third, first);
        assert_ne!(third, second);
        assert_eq!(
            renderer.finish_frame_readback().unwrap().bits(),
            reference.bits()
        );
        drop(held);
        assert!(
            renderer
                .blur_scratch
                .iter()
                .all(|t| Rc::strong_count(t) == 1 && Rc::strong_count(&t.image) == 1)
        );
        assert!(
            renderer
                .blur_scratch
                .iter()
                .map(|t| t.image.allocation_bytes())
                .sum::<u64>()
                <= MAX_BLUR_SCRATCH_BYTES
        );

        // Frost has three genuinely temporary passes (H, V reduction, RH)
        // in addition to the ordinary backdrop H. Both final vertical
        // material results and the source prefix remain independently owned.
        let frost_material = GlassParams {
            enabled: true,
            opacity: 0.8,
            aura_sigma: 7.,
            aura_spread: 3.,
            aura_tint: [0.3, 0.15, 0.1, 0.25],
            aura_opacity: 0.75,
            aura_joined: false,
            items_read_aura: true,
            ..Default::default()
        };
        let items = [BackdropItem {
            rect: RectF::new(7., 6., 8., 9.),
            radius: 3.,
            opacity: 0.9,
            ..Default::default()
        }];
        let paint_frost = |r: &mut VulkanRenderer, alternate: bool| {
            paint_prefix(r, alternate);
            r.draw_background_blur_items(
                Rect::new(5, 4, 22, 16),
                &items,
                Rect::from(size),
                &frost_material,
                0,
            );
        };
        let intermediates = |r: &VulkanRenderer| {
            let prefix = r
                .recording
                .as_ref()
                .unwrap()
                .operations
                .iter()
                .find_map(|op| {
                    if let Operation::Prefix(prefix) = op {
                        Some(prefix)
                    } else {
                        None
                    }
                })
                .expect("actual ordered frost prefix");
            assert_eq!(prefix.passes.len(), 6);
            let mut temporary = HashSet::new();
            for (index, pass) in prefix.passes.iter().enumerate() {
                let RecordingTarget::Local(target) = &pass.target else {
                    panic!("private local Gaussian pass")
                };
                let disposable = matches!(index, 0 | 2 | 3 | 4);
                assert_eq!(
                    target.image.is_private_blur_scratch(),
                    disposable,
                    "frost pass {index}"
                );
                if disposable {
                    assert!(
                        temporary.insert(target.image.raw()),
                        "no same-graph scratch alias"
                    );
                }
            }
            assert!(
                prefix
                    .copies
                    .iter()
                    .all(|copy| !copy.image.is_private_blur_scratch())
            );
            temporary
        };
        assert!(renderer.begin_frame(target.clone()));
        renderer.configure_private_blur_scratch(false, &scene);
        paint_frost(&mut renderer, false);
        let frost_reference = renderer.finish_frame_readback().unwrap();
        assert!(renderer.blur_scratch.is_empty());
        begin_ordinary(&mut renderer);
        paint_frost(&mut renderer, true);
        let frost_allocations = intermediates(&renderer);
        assert_eq!(frost_allocations.len(), 4);
        assert_eq!(renderer.blur_scratch.len(), 4);
        assert_ne!(
            renderer.finish_frame_readback().unwrap().bits(),
            frost_reference.bits()
        );
        begin_ordinary(&mut renderer);
        paint_frost(&mut renderer, false);
        assert_eq!(
            intermediates(&renderer),
            frost_allocations,
            "all four actual retired temporary images, including first V, reused without allocation"
        );
        assert_eq!(renderer.blur_scratch.len(), 4);
        assert_eq!(
            renderer.finish_frame_readback().unwrap().bits(),
            frost_reference.bits()
        );

        // The actual privacy provenance is independent of scene damage.
        // An excluded source revokes eligibility without manufacturing a
        // paint or changing the output. No private scratch is exposed there.
        begin_ordinary(&mut renderer);
        scene.root().set_excluded_from_capture(true);
        assert!(!renderer.ordinary_blur_scratch_scope());
        renderer.configure_private_blur_scratch(true, &scene);
        assert!(renderer.blur_scratch.is_empty());
        paint(&mut renderer, false);
        assert!(renderer.blur_scratch.is_empty());
        assert_eq!(
            renderer.finish_frame_readback().unwrap().bits(),
            reference.bits()
        );
    }
}

#[cfg(test)]
mod mapped_batch_tests {
    use super::*;
    use crate::decoration::{
        raster::Corners,
        shadow::{ShadowGeometry, ShadowLayer, paint_shadow},
    };

    fn fixture(size: Size) -> (VulkanRenderer, Rc<VulkanTarget>) {
        let device = VulkanDevice::open_offscreen().expect("real Vulkan ICD");
        let target = VulkanTarget::new(&device, size).unwrap();
        let mut renderer = VulkanRenderer::new(device).unwrap();
        renderer.set_output_context(OutputRenderContext {
            logical_viewport: Rect::from(size),
            native_target_size: size,
            native_content_rect: Rect::from(size),
            ..Default::default()
        });
        (renderer, target)
    }

    #[test]
    fn actual_adjacent_draw_runs_reduce_commands_without_changing_order_or_pixels() {
        let size = Size::new(48, 32);
        let (mut renderer, target) = fixture(size);
        let scene = Scene::default();
        scene.set_size(size);
        let texture = renderer
            .create_owned_texture(
                Size::new(2, 1),
                &[128, 0, 0, 128, 0, 64, 0, 64],
                8,
                PixelFormat::Rgba8888,
            )
            .unwrap();
        let distinct = renderer
            .create_owned_texture(
                Size::new(2, 1),
                &[0, 0, 128, 128, 64, 0, 0, 64],
                8,
                PixelFormat::Rgba8888,
            )
            .unwrap();
        let blue = Color {
            r: 0.,
            g: 0.,
            b: 1.,
            a: 1.,
        };
        let paint = |r: &mut VulkanRenderer| {
            r.clear(TRANSPARENT);
            // Real same-state solid frame sides, with a clear between two
            // otherwise compatible runs.
            r.fill_rect(Rect::new(0, 0, 2, 5), blue);
            r.fill_rect(Rect::new(2, 0, 2, 5), blue);
            r.clear(TRANSPARENT);
            r.fill_rect(Rect::new(0, 0, 2, 5), blue);
            r.fill_rect(Rect::new(2, 0, 2, 5), blue);

            // Eighteen independently recorded, overlapping source-over
            // quads. Alternating sampled colors makes primitive order matter;
            // the source sixteen-quad bound splits this into two GPU draws.
            for i in 0..18 {
                let uv =
                    AffineTransform::new(0., 0., 0., 0., if i % 2 == 0 { 0.25 } else { 0.75 }, 0.5);
                r.draw_texture_mapped(texture.as_ref(), Rect::new(4 + i % 3, 3, 12, 8), 0.75, &uv);
            }

            // Same pipeline/geometry is not enough: different immutable
            // image, blend constants, and rounded clip cannot merge.
            let rect = Rect::new(20, 4, 8, 8);
            r.draw_texture(distinct.as_ref(), rect, 0.75);
            r.draw_texture(texture.as_ref(), rect, 0.75);
            r.draw_texture(texture.as_ref(), rect, 0.5);
            r.push_rounded_clip(RoundedShape {
                bounds: RectF::from(rect),
                radius: 3.,
                ..Default::default()
            });
            r.draw_texture(texture.as_ref(), rect, 0.5);
            r.pop_rounded_clip();

            // An actual ordered producer separates otherwise identical
            // solid draws. Nested draws and its render-target samples
            // retain their one-command execution.
            r.fill_rect(Rect::new(32, 0, 4, 4), blue);
            let child = r
                .physical_sample_pass(Size::new(4, 4), |r| {
                    r.fill_rect(Rect::new(0, 0, 2, 4), blue);
                    r.fill_rect(Rect::new(2, 0, 2, 4), blue);
                    Ok(())
                })
                .unwrap();
            r.fill_rect(Rect::new(36, 0, 4, 4), blue);
            r.draw_texture(child.as_ref(), Rect::new(32, 8, 4, 4), 1.);
            r.draw_texture(child.as_ref(), Rect::new(36, 8, 4, 4), 1.);

            let translucent = Color { a: 0.5, ..blue };
            r.fill_rect(Rect::new(20, 20, 8, 6), translucent);
            r.fill_rect(Rect::new(24, 22, 8, 6), translucent);
            assert!(!r.frame_failed());
        };
        let runs = |r: &VulkanRenderer| {
            let frame = r.recording.as_ref().unwrap();
            adjacent_draw_runs(&frame.operations)
                .iter()
                .map(|run| run.len())
                .collect::<Vec<_>>()
        };
        assert!(renderer.begin_frame(target.clone()));
        paint(&mut renderer);
        let logical = renderer.recording.as_ref().unwrap().draws;
        let vertices = renderer.total_vertices;
        assert_eq!(logical, 32);
        assert_eq!(runs(&renderer), vec![1; logical]);
        let reference = renderer.finish_frame_readback().unwrap();

        assert!(renderer.begin_frame(target.clone()));
        renderer.configure_private_blur_scratch(true, &scene);
        assert!(renderer.ordinary_blur_scratch_scope());
        paint(&mut renderer);
        assert_eq!(renderer.recording.as_ref().unwrap().draws, logical);
        assert_eq!(renderer.total_vertices, vertices);
        // This is the exact run index used for packed descriptors and
        // vkCmdDraw dispatch, not a separate estimate of batching.
        assert_eq!(runs(&renderer), [2, 2, 16, 2, 1, 1, 1, 1, 1, 1, 1, 1, 2]);
        let frame = renderer.recording.as_ref().unwrap();
        let child = frame
            .operations
            .iter()
            .find_map(|op| match op {
                Operation::Child(child) => Some(child),
                _ => None,
            })
            .unwrap();
        assert_eq!(child.draws, 2);
        assert_eq!(adjacent_draw_runs(&child.operations).len(), 2);
        let actual = renderer.finish_frame_readback().unwrap();
        assert_eq!(actual.bits(), reference.bits());
        assert_ne!(actual.pixel(8, 6) & 0x00ff0000, 0);
        assert_ne!(actual.pixel(8, 6) & 0x0000ff00, 0);
        assert_eq!(actual.pixel(33, 9), 0xff0000ff);
        assert_eq!(actual.pixel(47, 31), 0);

        // A source privacy mutation after recording revokes the ordinary
        // root grant before packing. No old run survives that boundary.
        assert!(renderer.begin_frame(target));
        renderer.configure_private_blur_scratch(true, &scene);
        paint(&mut renderer);
        scene.root().set_excluded_from_capture(true);
        assert!(!renderer.ordinary_blur_scratch_scope());
        assert_eq!(runs(&renderer), vec![1; logical]);
        assert_eq!(
            renderer.finish_frame_readback().unwrap().bits(),
            reference.bits()
        );
    }

    #[test]
    fn actual_mapped_batches_preserve_order_mapping_alpha_and_empty_slices() {
        let (mut renderer, target) = fixture(Size::new(24, 12));
        let texture = renderer
            .create_owned_texture(
                Size::new(2, 1),
                &[128, 0, 0, 128, 0, 64, 0, 64],
                8,
                PixelFormat::Rgba8888,
            )
            .unwrap();
        let mut rects = Vec::new();
        for i in 0..33 {
            // Interleave empties, overlap adjacent primaries, include fractional
            // geometry and alternate UV selection: order matters for source-over.
            rects.push(MappedRect {
                target: RectF::default(),
                mapping: AffineTransform::default(),
            });
            rects.push(MappedRect {
                target: RectF::new((i % 10) as f64 + 0.25, (i / 10) as f64 + 1.5, 9., 5.),
                mapping: AffineTransform::new(
                    0.,
                    0.,
                    0.,
                    0.,
                    if i % 2 == 0 { 0.25 } else { 0.75 },
                    0.5,
                ),
            });
        }
        let geometry = AffineTransform::default();
        assert!(renderer.begin_frame(target.clone()));
        renderer.clear(TRANSPARENT);
        let size = texture.size();
        for rect in &rects {
            let (aligned, mapping) = renderer.align_texture_draw(size, rect.target, &rect.mapping);
            renderer.texture_quad(texture.as_ref(), aligned, &geometry, &mapping, 0.75);
        }
        assert_eq!(renderer.recording.as_ref().unwrap().draws, 33);
        let reference = renderer.finish_frame_readback().unwrap();
        assert!(renderer.begin_frame(target));
        renderer.clear(TRANSPARENT);
        renderer.draw_texture_mapped_rects(texture.as_ref(), &rects, 0.75);
        let frame = renderer.recording.as_ref().unwrap();
        let counts: Vec<_> = frame
            .operations
            .iter()
            .filter_map(|op| match op {
                Operation::Draw(draw, _) => Some(draw.vertices.as_slice().len()),
                _ => None,
            })
            .collect();
        assert_eq!(counts, [96, 96, 6]); // 16+16+1 nonempty quads
        assert_eq!(frame.draws, 3);
        assert_eq!(renderer.total_vertices, 33 * 6);
        drop(texture); // exact sampled image retained by the recorded draws
        let actual = renderer.finish_frame_readback().unwrap();
        assert_eq!(actual.bits(), reference.bits());
        assert_ne!(actual.pixel(7, 4), 0);
        assert_eq!(actual.pixel(23, 11), 0);
    }

    #[test]
    fn actual_window_shadow_submits_eight_mapped_slices_as_one_draw() {
        let (mut renderer, target) = fixture(Size::new(80, 64));
        let g = ShadowGeometry::new(
            Size::new(48, 32),
            4,
            [
                ShadowLayer {
                    sigma: 2.,
                    offset: Point::new(0, 2),
                    opacity: 0.8,
                },
                ShadowLayer::default(),
                ShadowLayer::default(),
            ],
            1,
            Corners::all(),
            Path::new(),
        );
        assert!(renderer.begin_frame(target));
        renderer.clear(TRANSPARENT);
        paint_shadow(&mut renderer, &g, Point::new(16, 12), 1., PointF::default());
        let frame = renderer.recording.as_ref().unwrap();
        let counts: Vec<_> = frame
            .operations
            .iter()
            .filter_map(|op| match op {
                Operation::Draw(draw, _) => Some(draw.vertices.as_slice().len()),
                _ => None,
            })
            .collect();
        // Excludes nested passes which produce the real native shadow texture.
        assert_eq!(counts, [8 * 6]);
        let rendered = renderer.finish_frame_readback().unwrap();
        assert_eq!(rendered.pixel(40, 28), 0); // nine-slice omits window interior
        assert!(rendered.pixel(40, 45) >> 24 > 0); // below original window
    }
    #[test]
    fn actual_cancelled_shadow_cache_rebuilds_only_unissued_producer() {
        let (mut renderer, target) = fixture(Size::new(80, 64));
        let g = ShadowGeometry::new(
            Size::new(48, 32),
            4,
            [
                ShadowLayer {
                    sigma: 2.,
                    offset: Point::new(0, 2),
                    opacity: 0.8,
                },
                ShadowLayer::default(),
                ShadowLayer::default(),
            ],
            1,
            Corners::all(),
            Path::new(),
        );
        let paint = |r: &mut VulkanRenderer| {
            r.clear(TRANSPARENT);
            paint_shadow(r, &g, Point::new(16, 12), 1., PointF::default());
            assert!(!r.frame_failed());
        };
        assert!(renderer.begin_frame(target.clone()));
        paint(&mut renderer);
        assert_eq!(renderer.state.texture_cache_misses(), 1);
        renderer.cancel_frame(); // No GPU submission, but key and VkImage still cached.
        assert!(renderer.begin_frame(target.clone()));
        paint(&mut renderer);
        assert_eq!(renderer.state.texture_cache_misses(), 2);
        let regenerated = renderer.finish_frame_readback().unwrap();
        assert!(regenerated.pixel(40, 45) >> 24 > 0);
        assert!(renderer.begin_frame(target));
        paint(&mut renderer);
        assert_eq!(renderer.state.texture_cache_misses(), 2); // accepted producer is reused
        assert_eq!(
            renderer.finish_frame_readback().unwrap().bits(),
            regenerated.bits()
        );
    }
}

#[cfg(test)]
mod grid_geometry_tests {
    use super::*;
    #[test]
    fn mesh_source_indices_and_shared_half_tie() {
        assert_eq!(
            grid_cells(2, 1).collect::<Vec<_>>(),
            vec![[0, 1, 3, 3, 1, 4], [1, 2, 4, 4, 2, 5]]
        );
        let points = [
            [0., 1.5, 0., 0.],
            [4., 1.5, 0.5, 0.],
            [8., 2.25, 1., 0.],
            [0., 5.5, 0., 1.],
            [4., 5.5, 0.5, 1.],
            [8., 6.25, 1., 1.],
        ];
        let vertices = points.map(|[x, y, u, v]| [2. * x / 8. - 1., 2. * y / 8. - 1., u, v]);
        let mesh = grid_triangle_vertices(&vertices, 2, 1, Size::new(8, 8), 8).unwrap();
        assert_eq!(mesh.len(), 12);
        // Two cells and both triangle copies retain identical moved XY.
        assert_eq!(&mesh[1][..2], &mesh[4][..2]);
        assert_eq!(&mesh[1][..2], &mesh[6][..2]);
        assert_eq!(&mesh[5][..2], &mesh[8][..2]);
        assert!(mesh[1][1] > vertices[1][1]);
        assert!(mesh.iter().flatten().all(|v| v.is_finite()));
    }
    #[test]
    fn mesh_maximum_source_genie_is_one_bounded_vertex_batch() {
        let points: Vec<_> = (0..=128)
            .flat_map(|row| {
                (0..=128).map(move |col| {
                    let (x, y) = (col as f32 / 128., row as f32 / 128.);
                    [2. * x - 1., 2. * y - 1., x, y]
                })
            })
            .collect();
        let mesh = grid_triangle_vertices(&points, 128, 128, Size::new(256, 256), 8).unwrap();
        assert_eq!(mesh.len(), 128 * 128 * 6);
        assert!(mesh.len() < MAX_VERTICES);
        assert!(grid_triangle_vertices(&points, 129, 128, Size::new(256, 256), 8).is_none());
        let degenerate = [[0., 0., 0., 0.]; 4];
        assert!(
            grid_triangle_vertices(&degenerate, 1, 1, Size::new(8, 8), 8)
                .unwrap()
                .is_empty()
        );
    }
}

#[cfg(test)]
mod animation_snapshot_tests {
    use super::*;
    use crate::render::presentation::PresentationResult;

    fn color(r: f32, g: f32, b: f32, a: f32) -> Color {
        Color { r, g, b, a }
    }
    fn frame() -> (VulkanRenderer, Rc<VulkanTarget>) {
        let device = VulkanDevice::open_offscreen().expect("actual animation Vulkan ICD");
        let size = Size::new(8, 6);
        let target = VulkanTarget::new(&device, size).unwrap();
        let mut renderer = VulkanRenderer::new(device).unwrap();
        renderer.set_output_context(OutputRenderContext {
            logical_viewport: Rect::from(size),
            native_target_size: size,
            native_content_rect: Rect::from(size),
            ..Default::default()
        });
        assert!(renderer.begin_frame(target.clone()));
        renderer.clear(color(1., 0., 0., 1.));
        renderer.state.presentation_submission = Some(PresentationSubmission::default());
        (renderer, target)
    }
    fn owned_source(renderer: &mut VulkanRenderer) -> Box<dyn Texture> {
        let mut texture = None;
        let rect = Rect::new(0, 0, 4, 4);
        assert!(
            renderer.render_to_texture(&mut texture, rect, Rect::default(), &mut |r| {
                r.fill_rect(Rect::new(0, 0, 4, 2), color(0., 0., 1., 1.));
                r.fill_rect(Rect::new(0, 2, 4, 2), color(0., 1., 0., 1.));
            })
        );
        let texture = texture.unwrap();
        let local = texture.downcast_ref::<VulkanTexture>().unwrap();
        assert!(local.rendered_target());
        assert_eq!(
            local.image().layout(),
            vk::ImageLayout::UNDEFINED,
            "source is a preceding unsubmitted local producer"
        );
        texture
    }
    fn request() -> AnimationSnapshotRequest {
        let size = Size::new(4, 4);
        let rect = RectF::from(Rect::from(size));
        AnimationSnapshotRequest {
            size,
            target: rect,
            body: RoundedShape {
                bounds: rect,
                ..Default::default()
            },
            landing: true,
        }
    }
    #[test]
    fn actual_owned_animation_snapshot_samples_preceding_producer_and_requires_matching_present() {
        let (mut renderer, _) = frame();
        let texture = owned_source(&mut renderer);
        let delivered: Rc<RefCell<Option<Bitmap<'static>>>> = Rc::new(RefCell::new(None));
        let snapshot = renderer
            .snapshot_animation_texture(
                texture.as_ref(),
                request(),
                Rc::new({
                    let delivered = delivered.clone();
                    move |image| {
                        assert!(delivered.borrow().is_none());
                        delivered.replace(Some(Bitmap::copy_of(
                            image.bits(),
                            image.width(),
                            image.height(),
                            image.stride(),
                            image.format(),
                        )));
                        true
                    }
                }),
            )
            .expect("actual same-submit owned animation snapshot");
        assert!(snapshot.immediate.is_none());
        assert!(delivered.borrow().is_none());
        let landing = snapshot.landing.unwrap();
        let image = landing
            .texture_if_ready(&renderer)
            .expect("exact issuing frame producer");
        renderer.draw_texture(image, Rect::new(4, 2, 4, 4), 1.);
        let output = renderer.finish_frame_readback().unwrap();
        assert_eq!(output.pixel(1, 2), 0xffff0000);
        assert_eq!(output.pixel(5, 2), 0xff0000ff);
        assert_eq!(output.pixel(5, 5), 0xff00ff00);
        assert!(
            delivered.borrow().is_none(),
            "actual GPU alone cannot publish thumbnail"
        );
        assert!(
            landing.texture_if_ready(&renderer).is_none(),
            "not yet matching presentation"
        );
        // The independent local GPU fixture explicitly models presentation
        // acknowledgement; it does not manufacture a physical KMS receipt.
        let mut presented = renderer.state.presentation_submission.take().unwrap();
        presented.complete(PresentationResult {
            presented: true,
            nanoseconds: 1,
            ..Default::default()
        });
        let image = delivered.borrow().as_ref().unwrap().clone();
        assert_eq!(image.pixel(1, 0), 0xff0000ff);
        assert_eq!(image.pixel(1, 3), 0xff00ff00);
        assert!(landing.texture_if_ready(&renderer).is_some());
    }
    #[test]
    fn actual_owned_animation_snapshot_rejects_uploaded_source_and_discarded_or_unissued_landing() {
        // Canceled before issue, issued but discarded, issued/presented
        // after the owning animation request became stale.
        for (issue, stale) in [(false, false), (true, false), (true, true)] {
            let (mut renderer, _) = frame();
            let uploaded = renderer
                .create_owned_texture(
                    Size::new(1, 1),
                    &[255, 255, 255, 255],
                    4,
                    PixelFormat::Rgba8888,
                )
                .unwrap();
            let denied = renderer.snapshot_animation_texture(
                uploaded.as_ref(),
                request(),
                Rc::new(|_| panic!("unowned snapshot delivered")),
            );
            assert!(denied.is_none());
            assert!(!renderer.frame_failed());
            let texture = owned_source(&mut renderer);
            let checked = Rc::new(Cell::new(false));
            let snapshot = renderer
                .snapshot_animation_texture(
                    texture.as_ref(),
                    request(),
                    Rc::new({
                        let checked = checked.clone();
                        move |image| {
                            assert!(stale, "unissued or discarded bitmap reached callback");
                            assert_eq!(image.pixel(1, 0), 0xff0000ff);
                            checked.set(true);
                            // Generation guard rejected this late result: no
                            // thumbnail publication and no accepted landing.
                            false
                        }
                    }),
                )
                .unwrap();
            let landing = snapshot.landing.unwrap();
            assert!(landing.texture_if_ready(&renderer).is_some());
            if issue {
                // Actual GPU completion plus discarded display generation is
                // not enough for the thumbnail or a later landing texture.
                renderer.finish_frame_readback().unwrap();
            } else {
                renderer.cancel_frame();
            }
            assert!(landing.texture_if_ready(&renderer).is_none());
            renderer
                .state
                .presentation_submission
                .take()
                .unwrap()
                .complete(PresentationResult {
                    presented: stale,
                    nanoseconds: 1,
                    ..Default::default()
                });
            assert_eq!(checked.get(), stale);
            assert!(landing.texture_if_ready(&renderer).is_none());
            assert!(!renderer.device.is_poisoned());
        }
    }
}

#[cfg(test)]
mod mipmap_tests {
    use super::*;

    fn frame() -> (VulkanRenderer, Rc<VulkanTarget>) {
        let device = VulkanDevice::open_offscreen().expect("actual Vulkan mip ICD");
        let size = Size::new(32, 24);
        let target = VulkanTarget::new(&device, size).unwrap();
        let mut renderer = VulkanRenderer::new(device).unwrap();
        renderer.set_output_context(OutputRenderContext {
            logical_viewport: Rect::from(size),
            native_content_rect: Rect::from(size),
            native_target_size: size,
            ..Default::default()
        });
        (renderer, target)
    }
    fn base(renderer: &mut VulkanRenderer) -> Box<dyn Texture> {
        let mut pixels = Vec::new();
        for y in 0..13_u32 {
            for x in 0..17_u32 {
                let a = 64 + (x * 17 + y * 29) % 192;
                pixels.extend([
                    (((x * 43 + y * 7) % 256) * a / 255) as u8,
                    (((x * 11 + y * 53) % 256) * a / 255) as u8,
                    (if (x + y) % 2 != 0 { a } else { 20 * a / 255 }) as u8,
                    a as u8,
                ]);
            }
        }
        let input = renderer
            .create_owned_texture(Size::new(17, 13), &pixels, 17 * 4, PixelFormat::Rgba8888)
            .unwrap();
        let rect = Rect::new(0, 0, 17, 13);
        let mut texture = None;
        assert!(
            renderer.render_to_texture(&mut texture, rect, Rect::default(), &mut |r| {
                r.draw_texture_f(input.as_ref(), RectF::from(rect), 1.);
            })
        );
        texture.unwrap()
    }
    fn exact_chain(texture: &dyn Texture) -> Rc<VulkanImage> {
        texture
            .downcast_ref::<VulkanTexture>()
            .unwrap()
            .mip_image()
            .expect("actual selected mip chain")
    }
    fn compare_level(name: &str, bytes: &[u8]) {
        use std::path::PathBuf;
        if let Some(path) = std::env::var_os("LAWN_VULKAN_EVIDENCE_DIR").map(PathBuf::from) {
            assert!(path.is_absolute());
            std::fs::create_dir_all(&path).unwrap();
            std::fs::write(path.join(format!("vulkan-{name}.rgba")), bytes).unwrap();
        }
        if let Some(path) =
            std::env::var_os("LAWN_VULKAN_GLES_EFFECTS_ORACLE_DIR").map(PathBuf::from)
        {
            let expected = std::fs::read(path.join(format!("{name}.rgba"))).unwrap();
            assert_eq!(expected.len(), bytes.len());
            let max = expected
                .iter()
                .zip(bytes)
                .map(|(a, b)| a.abs_diff(*b))
                .max()
                .unwrap();
            assert!(
                max <= 1,
                "{name}: actual GLES/Vulkan max observable level difference {max}"
            );
            eprintln!("{name}: actual source GLES/Vulkan max={max}");
        }
    }
    #[test]
    fn actual_mip_chain_odd_extent_each_independent_source_level() {
        let (mut renderer, target) = frame();
        assert!(renderer.begin_frame(target));
        renderer.clear(TRANSPARENT);
        let texture = base(&mut renderer);
        renderer.enable_trilinear_filtering(texture.as_ref());
        let chain = exact_chain(texture.as_ref());
        let sizes = mip_levels(chain.size()).unwrap();
        assert_eq!(
            sizes,
            vec![
                Size::new(17, 13),
                Size::new(8, 6),
                Size::new(4, 3),
                Size::new(2, 1),
                Size::new(1, 1)
            ]
        );
        assert_eq!(chain.levels(), 5);
        assert_eq!(chain.layout(), vk::ImageLayout::UNDEFINED);
        renderer.finish_frame_readback().unwrap();
        assert_eq!(chain.layout(), vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
        // Independent test-only actual GPU copy from each known shader-read
        // subresource after positive first submission proof. Restore layouts.
        let device = renderer.device.clone();
        let raw = device.device();
        let command = device.command().unwrap();
        let mut retained: Vec<Rc<dyn Any>> = vec![chain.clone()];
        let mut buffers = Vec::new();
        for (level, size) in sizes.into_iter().enumerate() {
            let level = level as u32;
            let buffer = VulkanBuffer::host(
                &device,
                byte_len(size).unwrap(),
                vk::BufferUsageFlags::TRANSFER_DST,
            )
            .unwrap();
            let range = vk::ImageSubresourceRange::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .base_mip_level(level)
                .level_count(1)
                .layer_count(1);
            let before = [vk::ImageMemoryBarrier2::default()
                .image(chain.raw())
                .subresource_range(range)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .old_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                .src_access_mask(vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .dst_access_mask(vk::AccessFlags2::TRANSFER_READ)];
            let region = [vk::BufferImageCopy::default()
                .image_subresource(
                    vk::ImageSubresourceLayers::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .mip_level(level)
                        .layer_count(1),
                )
                .image_extent(vk::Extent3D {
                    width: size.width as u32,
                    height: size.height as u32,
                    depth: 1,
                })];
            let after = [before[0]
                .old_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                .src_access_mask(vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::FRAGMENT_SHADER)
                .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)];
            let host = [vk::BufferMemoryBarrier2::default()
                .buffer(buffer.raw())
                .offset(0)
                .size(vk::WHOLE_SIZE)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .src_stage_mask(vk::PipelineStageFlags2::TRANSFER)
                .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::HOST)
                .dst_access_mask(vk::AccessFlags2::HOST_READ)];
            unsafe {
                raw.cmd_pipeline_barrier2(
                    command.handle(),
                    &vk::DependencyInfo::default().image_memory_barriers(&before),
                );
                raw.cmd_copy_image_to_buffer(
                    command.handle(),
                    chain.raw(),
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    buffer.raw(),
                    &region,
                );
                raw.cmd_pipeline_barrier2(
                    command.handle(),
                    &vk::DependencyInfo::default()
                        .image_memory_barriers(&after)
                        .buffer_memory_barriers(&host),
                );
            }
            retained.push(buffer.clone());
            buffers.push(buffer);
        }
        let mut submitted = command.submit(retained).unwrap();
        submitted.wait_for_proof().unwrap();
        for (level, buffer) in buffers.iter().enumerate() {
            let bytes = unsafe { buffer.read_after_proof() }.unwrap();
            compare_level(&format!("mipmap-level-{level}"), &bytes);
        }
    }
    #[test]
    fn actual_cancelled_mip_marker_falls_back_and_rebuilds_immutable_version_after_budget() {
        let (mut renderer, target) = frame();
        assert!(renderer.begin_frame(target.clone()));
        renderer.clear(TRANSPARENT);
        let texture = base(&mut renderer);
        let uploaded = renderer
            .create_owned_texture(Size::new(2, 2), &[255; 16], 8, PixelFormat::Rgba8888)
            .unwrap();
        renderer.enable_trilinear_filtering(uploaded.as_ref());
        renderer.limit_mipmap_level(uploaded.as_ref(), 1);
        assert!(
            uploaded
                .downcast_ref::<VulkanTexture>()
                .unwrap()
                .mip_image()
                .is_none()
        );
        assert!(!renderer.frame_failed());
        renderer.finish_frame_readback().unwrap();
        assert!(renderer.begin_frame(target.clone()));
        renderer.enable_trilinear_filtering(texture.as_ref());
        let cancelled = exact_chain(texture.as_ref());
        assert_eq!(cancelled.layout(), vk::ImageLayout::UNDEFINED);
        renderer.cancel_frame();
        assert_eq!(cancelled.layout(), vk::ImageLayout::UNDEFINED);
        assert!(renderer.begin_frame(target.clone()));
        renderer.clear(TRANSPARENT);
        assert!(matches!(
            renderer.sampled_texture(texture.as_ref()).unwrap().0,
            SampledImage::Local(_)
        ));
        renderer.nested_bytes = MAX_NESTED_BYTES;
        renderer.enable_trilinear_filtering(texture.as_ref());
        assert!(
            texture
                .downcast_ref::<VulkanTexture>()
                .unwrap()
                .mip_image()
                .is_none()
        );
        assert!(!renderer.frame_failed(), "source linear budget fallback");
        renderer.draw_texture(texture.as_ref(), Rect::new(2, 2, 5, 4), 1.);
        renderer.finish_frame_readback().unwrap();
        assert!(renderer.begin_frame(target));
        renderer.clear(TRANSPARENT);
        renderer.enable_trilinear_filtering(texture.as_ref());
        let next = exact_chain(texture.as_ref());
        assert!(!Rc::ptr_eq(&next, &cancelled));
        renderer.limit_mipmap_level(texture.as_ref(), 0);
        let SampledImage::Mipped { sampler: first, .. } =
            renderer.sampled_texture(texture.as_ref()).unwrap().0
        else {
            panic!("actual mip sampler");
        };
        renderer.draw_texture(texture.as_ref(), Rect::new(2, 2, 5, 4), 1.);
        renderer.limit_mipmap_level(texture.as_ref(), 1);
        let SampledImage::Mipped {
            sampler: second, ..
        } = renderer.sampled_texture(texture.as_ref()).unwrap().0
        else {
            panic!("actual mip sampler");
        };
        assert_ne!(first, second);
        let output = renderer.state.output_context().clone();
        let pending = renderer
            .record_capture_in_frame(&output, Size::new(32, 24), false, &mut |r| {
                assert!(r.state.capturing);
                // Its separate producer set cannot see the ordinary parent's
                // unissued chain. Sampling an accepted base is safe, but these
                // requests must not mutate the ordinary texture wrapper.
                r.enable_trilinear_filtering(texture.as_ref());
                r.limit_mipmap_level(texture.as_ref(), 0);
                assert!(matches!(
                    r.sampled_texture(texture.as_ref()).unwrap().0,
                    SampledImage::Local(_)
                ));
                r.draw_texture(texture.as_ref(), Rect::new(1, 1, 5, 4), 1.);
            })
            .unwrap();
        assert!(Rc::ptr_eq(&next, &exact_chain(texture.as_ref())));
        let SampledImage::Mipped {
            sampler: after_capture,
            ..
        } = renderer.sampled_texture(texture.as_ref()).unwrap().0
        else {
            panic!("parent mip sampler")
        };
        assert_eq!(second, after_capture);
        drop(pending);
        renderer.draw_texture(texture.as_ref(), Rect::new(10, 2, 5, 4), 1.);
        renderer.finish_frame_readback().unwrap();
        assert_eq!(next.layout(), vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
        assert_eq!(cancelled.layout(), vk::ImageLayout::UNDEFINED);
        assert!(!renderer.device.is_poisoned());
    }
}

#[cfg(test)]
mod staged_upload_tests {
    use super::*;
    use crate::render::output_render_context::OutputRenderContext;

    fn fixture(device: &Rc<VulkanDevice>, size: Size) -> (VulkanRenderer, Rc<VulkanTarget>) {
        let mut renderer = VulkanRenderer::new(device.clone()).unwrap();
        renderer.set_output_context(OutputRenderContext {
            native_content_rect: Rect::from(size),
            logical_viewport: Rect::from(size),
            native_target_size: size,
            ..Default::default()
        });
        (renderer, VulkanTarget::new(device, size).unwrap())
    }
    #[test]
    fn actual_native_slot_age_repair_load_keeps_undamaged_pixels() {
        use crate::backend::drm::vulkan_scanout::NativeDamageHistory;

        let size = Size::new(8, 6);
        let full = Rect::from(size);
        let device = VulkanDevice::open_offscreen().expect("actual Vulkan ICD");
        let (mut renderer, a) = fixture(&device, size);
        let b = VulkanTarget::new(&device, size).unwrap();
        let context = renderer.state.output_context().clone();
        let mut history = NativeDamageHistory::default();
        let red = Color {
            r: 1.,
            ..Color::default()
        };
        let green = Color {
            g: 1.,
            ..Color::default()
        };
        let blue = Color {
            b: 1.,
            ..Color::default()
        };
        let yellow = Color {
            r: 1.,
            g: 1.,
            ..Color::default()
        };
        let white = Color {
            r: 1.,
            g: 1.,
            b: 1.,
            ..Color::default()
        };
        let left = Rect::new(0, 0, 1, 1);
        let right = Rect::new(7, 5, 1, 1);
        let changed_green = Rect::new(2, 2, 1, 1);
        let changed_blue = Rect::new(4, 3, 1, 1);
        let changed_yellow = Rect::new(5, 3, 1, 1);
        let mut stamps = [None, None];
        for (frame, slot, damage, expected_repair) in [
            (1, 0, full, full),
            (2, 1, changed_green, full),
            (3, 0, changed_blue, Rect::new(2, 2, 3, 2)),
            (4, 1, changed_yellow, Rect::new(4, 3, 2, 1)),
        ] {
            let target = if slot == 0 { a.clone() } else { b.clone() };
            let plan = history.prepare(stamps[slot], &context, &Region::from(damage), size, true);
            assert_eq!(plan.repaint(), expected_repair);
            assert_eq!(plan.preserves_contents(), frame >= 3);
            assert!(renderer.begin_frame(target));
            // Offscreen storage is not a KMS claim. The separate native
            // ledger test covers foreign retirement; this uses the actual
            // Vulkan recording and fence-proven same-image LOAD path.
            apply_slot_repair(
                renderer.recording.as_mut().unwrap(),
                &mut renderer.state,
                &context,
                plan.repaint(),
                plan.preserves_contents(),
            );
            renderer.clear(red);
            if frame >= 3 {
                assert!(!renderer.repaints(left));
                assert!(!renderer.repaints(right));
            }
            for (since, rect, color) in [
                (1, left, white),
                (1, right, yellow),
                (2, changed_green, green),
                (3, changed_blue, blue),
                (4, changed_yellow, yellow),
            ] {
                if frame >= since && renderer.repaints(rect) {
                    renderer.fill_rect(rect, color);
                }
            }
            // Real queue completion must precede the reuse/stamp witness.
            let pixels = renderer.finish_frame_readback().unwrap();
            stamps[slot] = history.accepted(plan, stamps[slot]);
            assert!(stamps[slot].is_some());
            for y in 0..size.height {
                for x in 0..size.width {
                    let expected = match (x, y) {
                        (0, 0) => 0xffffffff,
                        (7, 5) => 0xffffff00,
                        (2, 2) if frame >= 2 => 0xff00ff00,
                        (4, 3) if frame >= 3 => 0xff0000ff,
                        (5, 3) if frame >= 4 => 0xffffff00,
                        _ => 0xffff0000,
                    };
                    assert_eq!(pixels.pixel(x, y), expected, "frame {frame}, {x},{y}");
                }
            }
        }
        assert!(!device.is_poisoned());
    }

    fn image(texture: &dyn Texture) -> Rc<VulkanImage> {
        texture.downcast_ref::<VulkanTexture>().unwrap().image()
    }
    fn submit_readback(frame: &mut VulkanRenderedFrame) -> Bitmap<'static> {
        frame.wait_for_completion().unwrap();
        let bytes = unsafe { frame.readback.as_ref().unwrap().read_after_proof() }.unwrap();
        bitmap_from_rgba(frame.target.size(), &bytes)
    }
    fn upload_buffers(frame: &VulkanRenderedFrame) -> Vec<Weak<VulkanBuffer>> {
        frame
            .submission
            .retained_resources()
            .iter()
            .filter_map(|owner| owner.clone().downcast::<VulkanBuffer>().ok())
            .filter(|buffer| buffer.usage() == vk::BufferUsageFlags::TRANSFER_SRC)
            .map(|buffer| Rc::downgrade(&buffer))
            .collect()
    }

    fn guarded_shm(
        size: Size,
        offset: i32,
        stride: i32,
        format: PixelFormat,
        pixels: &[u8],
    ) -> (
        Rc<dyn crate::compositor::surface::SurfaceBuffer>,
        std::fs::File,
        Rc<crate::compositor::shm_pool::ShmPool>,
    ) {
        use crate::compositor::shm_pool::ShmPool;
        use std::{fs::File, os::unix::fs::FileExt};

        let span = stride * (size.height - 1) + size.width * 4;
        assert_eq!(pixels.len(), span as usize);
        let length = offset + span;
        let fd = rustix::fs::memfd_create("vulkan-guarded-fused", rustix::fs::MemfdFlags::CLOEXEC)
            .unwrap();
        rustix::fs::ftruncate(&fd, length as u64).unwrap();
        let file = File::from(fd);
        file.write_all_at(pixels, offset as u64).unwrap();
        let pool = ShmPool::create(file.try_clone().unwrap().into(), length).unwrap();
        let buffer = pool.create_buffer(size, offset, stride, format).unwrap();
        (Rc::new(buffer), file, pool)
    }

    #[test]
    fn actual_guarded_fused_upload_preserves_all_four_formats_and_cow_versions() {
        use crate::{
            compositor::sub_surface::SurfaceHierarchy,
            scene::{scene::Scene, surface_node::SurfaceNode},
        };
        use std::os::unix::fs::FileExt;

        let size = Size::new(2, 2);
        let output = Size::new(4, 2);
        let stride = 11;
        let offset = 3;
        // Distinct channels and valid premultiplied pixels, including an
        // actual partial-alpha pixel and arbitrary ignored X bytes.
        let first = [
            [16, 64, 32, 128],
            [5, 11, 13, 255],
            [0, 0, 0, 0],
            [101, 22, 77, 192],
        ];
        let second = [
            [32, 8, 96, 128],
            [3, 19, 43, 255],
            [1, 2, 3, 4],
            [65, 77, 39, 96],
        ];
        let device = VulkanDevice::open_offscreen().expect("actual Vulkan ICD");
        for format in [
            PixelFormat::Rgba8888,
            PixelFormat::Rgbx8888,
            PixelFormat::Bgra8888,
            PixelFormat::Bgrx8888,
        ] {
            // No last-row padding is available and every row is unaligned.
            let client_bytes = |colors: [[u8; 4]; 4]| {
                let mut bytes = vec![0x9b; 19];
                for (i, [r, g, b, a]) in colors.into_iter().enumerate() {
                    let x = i % 2;
                    let y = i / 2;
                    let start = y * stride as usize + x * 4;
                    bytes[start..start + 4].copy_from_slice(&if format.is_bgr() {
                        [b, g, r, a]
                    } else {
                        [r, g, b, a]
                    });
                }
                bytes
            };
            let scene = Scene::default();
            scene.set_size(output);
            let mut tree = SurfaceHierarchy::with_surface_container(scene.root());
            let id = tree.create_surface();
            let (mut renderer, target) = fixture(&device, output);
            let before = device.queue_activity();
            let released = Rc::new(Cell::new(0));

            let (a, file, pool) = guarded_shm(size, offset, stride, format, &client_bytes(first));
            a.buffer().set_release_callback({
                let released = released.clone();
                move || released.set(released.get() + 1)
            });
            tree.surface_mut(id)
                .unwrap()
                .attach(Some(&a), Point::default());
            tree.surface_mut(id)
                .unwrap()
                .damage_buffer(Rect::from(size));
            tree.commit(id);
            assert!(!a.buffer().is_released());
            assert!(renderer.begin_frame(target));
            renderer.clear(TRANSPARENT);
            assert!(tree.update_surface_texture(id, &mut renderer));
            assert!(a.buffer().is_released());
            assert!(!pool.faulted());
            assert_eq!(released.get(), 1);
            let texture = tree
                .surface_node(id)
                .unwrap()
                .with(|n| n.behavior::<SurfaceNode>().unwrap().texture().unwrap())
                .unwrap();
            assert_eq!(texture.texture().format(), format);
            assert_eq!(device.pending_upload_bytes(), 16);
            let old = image(texture.texture());
            // Client may recycle its mapped bytes as soon as the CPU copy
            // has been consumed. The exact old GPU draw must survive.
            file.write_all_at(&[0; 19], offset as u64).unwrap();
            renderer.draw_texture(texture.texture(), Rect::from(size), 1.);

            let (b, file, pool) = guarded_shm(size, offset, stride, format, &client_bytes(second));
            b.buffer().set_release_callback({
                let released = released.clone();
                move || released.set(released.get() + 1)
            });
            tree.surface_mut(id)
                .unwrap()
                .attach(Some(&b), Point::default());
            tree.surface_mut(id)
                .unwrap()
                .damage_buffer(Rect::new(0, 0, 1, 1));
            tree.commit(id);
            assert!(tree.update_surface_texture(id, &mut renderer));
            assert!(b.buffer().is_released());
            assert!(!pool.faulted());
            assert_eq!(released.get(), 2);
            let updated = tree
                .surface_node(id)
                .unwrap()
                .with(|n| n.behavior::<SurfaceNode>().unwrap().texture().unwrap())
                .unwrap();
            assert!(std::ptr::eq(texture.texture(), updated.texture()));
            let new = image(updated.texture());
            assert!(!Rc::ptr_eq(&old, &new));
            assert_eq!(
                device.pending_upload_bytes(),
                20,
                "old full image + exactly one RGBA damage pixel"
            );
            file.write_all_at(&[0; 19], offset as u64).unwrap();
            renderer.draw_texture(updated.texture(), Rect::new(2, 0, 2, 2), 1.);
            assert_eq!(device.queue_activity(), before);
            let frame = renderer.finish_frame_readback().unwrap();
            let expected: Vec<u8> = (0..2)
                .flat_map(|y| {
                    [
                        first[y * 2],
                        first[y * 2 + 1],
                        if y == 0 { second[0] } else { first[y * 2] },
                        first[y * 2 + 1],
                    ]
                })
                .flat_map(|[r, g, b, a]| [r, g, b, if format.has_alpha() { a } else { 255 }])
                .collect();
            assert_eq!(frame.bits(), expected.as_slice(), "{format:?}");
            assert_eq!(device.pending_upload_bytes(), 0);
            assert_eq!(device.queue_activity(), (before.0 + 1, before.1 + 1));
            assert_eq!(released.get(), 2);
        }
    }

    #[test]
    fn actual_guarded_fused_upload_validates_span_before_compatibility_and_unsupported() {
        let device = VulkanDevice::open_offscreen().expect("actual Vulkan ICD");
        let size = Size::new(1, 1);
        let (mut renderer, target) = fixture(&device, size);
        let pixels = [0, 255, 0, 255];
        let damage = Region::from(Rect::from(size));
        let texture = renderer
            .create_owned_texture(size, &pixels, 4, PixelFormat::Rgba8888)
            .unwrap();
        let old = image(texture.as_ref());

        // Empty damage bypasses even invalid layout/pointer metadata.
        assert!(unsafe {
            renderer.update_texture(
                texture.as_ref(),
                std::ptr::null(),
                0,
                -1,
                PixelFormat::Xrgb2101010,
                &Region::default(),
            )
        });
        assert!(!renderer.frame_failed());

        for (bad_size, len, stride) in [
            (Size::new(0, 1), 4, 4),
            (Size::new(-1, 1), 4, 4),
            (size, 3, 4),
            (size, 4, 3),
            (size, 4, -1),
            (Size::new(1, 2), 4, 4),
        ] {
            assert!(renderer.begin_frame(target.clone()));
            assert!(
                unsafe {
                    renderer.create_texture(
                        bad_size,
                        pixels.as_ptr(),
                        len,
                        stride,
                        PixelFormat::Rgba8888,
                    )
                }
                .is_none()
            );
            assert!(matches!(renderer.failure(), Some(VulkanError::Invalid(_))));
            renderer.cancel_frame();
        }
        assert!(renderer.begin_frame(target.clone()));
        assert!(
            unsafe { renderer.create_texture(size, std::ptr::null(), 0, 4, PixelFormat::Rgba8888) }
                .is_none()
        );
        assert!(matches!(
            renderer.failure(),
            Some(VulkanError::Invalid("client byte range"))
        ));
        renderer.cancel_frame();

        // An invalid range must fail before an incompatible update would
        // return false to request recreation, even for unsupported 10-bit.
        assert!(renderer.begin_frame(target.clone()));
        assert!(!unsafe {
            renderer.update_texture(
                texture.as_ref(),
                pixels.as_ptr(),
                3,
                4,
                PixelFormat::Xrgb2101010,
                &damage,
            )
        });
        assert!(matches!(
            renderer.failure(),
            Some(VulkanError::Invalid("client byte range"))
        ));
        renderer.cancel_frame();

        // Valid but mismatched format is the original benign update
        // refusal. No conversion/unsupported error or image publication.
        assert!(renderer.begin_frame(target.clone()));
        assert!(!unsafe {
            renderer.update_texture(
                texture.as_ref(),
                pixels.as_ptr(),
                4,
                4,
                PixelFormat::Xrgb2101010,
                &damage,
            )
        });
        assert!(!renderer.frame_failed());
        assert!(Rc::ptr_eq(&old, &image(texture.as_ref())));

        // A rendered target and a separate actual logical device also
        // cannot adopt the raw-copy update, even with matching format.
        let mut rendered = None;
        assert!(renderer.render_to_texture(
            &mut rendered,
            Rect::from(size),
            Rect::default(),
            &mut |r| r.clear(TRANSPARENT),
        ));
        assert!(!unsafe {
            renderer.update_texture(
                rendered.as_deref().unwrap(),
                pixels.as_ptr(),
                4,
                4,
                PixelFormat::Rgba8888,
                &damage,
            )
        });
        assert!(!renderer.frame_failed());
        let other_device = VulkanDevice::open_offscreen().expect("separate logical device");
        let (mut other, _) = fixture(&other_device, size);
        assert!(!unsafe {
            other.update_texture(
                texture.as_ref(),
                pixels.as_ptr(),
                4,
                4,
                PixelFormat::Rgba8888,
                &damage,
            )
        });
        assert!(!other.frame_failed());
        assert_eq!(other_device.pending_upload_bytes(), 0);

        // Unlike a mismatched update, creating 10-bit remains unsupported
        // after the full valid guarded range was captured.
        assert!(
            unsafe {
                renderer.create_texture(size, pixels.as_ptr(), 4, 4, PixelFormat::Xrgb2101010)
            }
            .is_none()
        );
        assert!(matches!(
            renderer.failure(),
            Some(VulkanError::Unsupported("10-bit texture conversion"))
        ));
        renderer.cancel_frame();
        assert_eq!(device.pending_upload_bytes(), 4);
        assert_eq!(device.queue_activity(), (0, 0));

        // Actual recovery and unchanged old owned-helper pixels.
        assert!(renderer.begin_frame(target));
        renderer.clear(TRANSPARENT);
        renderer.draw_texture(texture.as_ref(), Rect::from(size), 1.);
        assert_eq!(renderer.finish_frame_readback().unwrap().bits(), &pixels);
        assert_eq!(device.pending_upload_bytes(), 0);
        assert_eq!(device.queue_activity(), (1, 1));

        // Fault-injected local terminal policy, not a hardware device-loss
        // assertion: compatible replacement must still return Poisoned.
        device.poison();
        assert!(!unsafe {
            renderer.update_texture(
                texture.as_ref(),
                pixels.as_ptr(),
                4,
                4,
                PixelFormat::Rgba8888,
                &damage,
            )
        });
        assert!(matches!(renderer.failure(), Some(VulkanError::Poisoned)));
        assert!(Rc::ptr_eq(&old, &image(texture.as_ref())));
        assert_eq!(device.pending_upload_bytes(), 0);
    }

    #[test]
    fn actual_guarded_fused_upload_reads_last_ignored_x_and_rejects_sigbus() {
        use crate::{
            compositor::sub_surface::SurfaceHierarchy,
            scene::{scene::Scene, surface_node::SurfaceNode},
        };

        let page = i32::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap();
        assert!(page > 16);
        let size = Size::new(1, 2);
        let output = Size::new(2, 2);
        let stride = 7;
        // Last row RGB bytes are still backed, but the final X byte is
        // precisely the first byte of a wholly truncated page.
        let offset = page - stride - 3;
        assert_eq!(offset + stride + 3, page);
        let device = VulkanDevice::open_offscreen().expect("actual Vulkan ICD");
        for format in [PixelFormat::Bgrx8888, PixelFormat::Rgbx8888] {
            for with_previous in [false, true] {
                let scene = Scene::default();
                scene.set_size(output);
                let mut tree = SurfaceHierarchy::with_surface_container(scene.root());
                let id = tree.create_surface();
                let (mut renderer, target) = fixture(&device, output);
                assert!(renderer.begin_frame(target));
                renderer.clear(TRANSPARENT);
                let before = device.queue_activity();

                if with_previous {
                    // Record a valid previous version first. If the failed
                    // update is discarded, that already recorded immutable
                    // sample must not be silently replaced by faulted bytes.
                    let (old, _, _) = guarded_shm(size, 0, 4, format, &[255; 8]);
                    tree.surface_mut(id)
                        .unwrap()
                        .attach(Some(&old), Point::default());
                    tree.surface_mut(id)
                        .unwrap()
                        .damage_buffer(Rect::from(size));
                    tree.commit(id);
                    assert!(tree.update_surface_texture(id, &mut renderer));
                    assert!(old.buffer().is_released());
                    let texture = tree
                        .surface_node(id)
                        .unwrap()
                        .with(|n| n.behavior::<SurfaceNode>().unwrap().texture().unwrap())
                        .unwrap();
                    renderer.draw_texture(texture.texture(), Rect::from(size), 1.);
                }
                let (faulted, file, pool) = guarded_shm(size, offset, stride, format, &[23; 11]);
                let faults = Rc::new(Cell::new(0));
                let releases = Rc::new(Cell::new(0));
                faulted.buffer().set_fault_callback({
                    let faults = faults.clone();
                    move || faults.set(faults.get() + 1)
                });
                faulted.buffer().set_release_callback({
                    let releases = releases.clone();
                    move || releases.set(releases.get() + 1)
                });
                tree.surface_mut(id)
                    .unwrap()
                    .attach(Some(&faulted), Point::default());
                tree.surface_mut(id)
                    .unwrap()
                    .damage_buffer(Rect::from(size));
                tree.commit(id);
                assert!(!faulted.buffer().is_released());
                assert!(!pool.faulted());
                file.set_len(page as u64).unwrap();
                assert!(!tree.update_surface_texture(id, &mut renderer));
                assert!(pool.faulted(), "even ignored X must be read");
                assert_eq!(faults.get(), 1);
                assert_eq!(releases.get(), 1);
                assert!(faulted.buffer().is_released());
                assert!(
                    tree.surface_node(id)
                        .unwrap()
                        .with(|n| { n.behavior::<SurfaceNode>().unwrap().texture().is_none() })
                        .unwrap()
                );
                assert!(!tree.update_surface_texture(id, &mut renderer));
                assert_eq!(releases.get(), 1);
                assert_eq!(faults.get(), 1);
                assert_eq!(device.queue_activity(), before);
                assert_eq!(
                    device.pending_upload_bytes(),
                    if with_previous { 8 } else { 0 }
                );

                if with_previous {
                    let pixels = renderer.finish_frame_readback().unwrap();
                    assert_eq!(
                        pixels.bits(),
                        &[
                            255, 255, 255, 255, 0, 0, 0, 0, 255, 255, 255, 255, 0, 0, 0, 0
                        ]
                    );
                    assert_eq!(device.queue_activity(), (before.0 + 1, before.1 + 1));
                } else {
                    renderer.cancel_frame();
                    assert_eq!(device.queue_activity(), before);
                }
                assert_eq!(device.pending_upload_bytes(), 0);
            }
        }
        // A mismatched update still reads all guarded bytes, even if
        // the requested format is unsupported and no new image can exist.
        // The existing caller may recreate; incompatibility itself is not
        // a fatal rendering error. Only the real SHM guard reports the fault.
        let (mut renderer, _) = fixture(&device, output);
        let texture = renderer
            .create_owned_texture(size, &[255; 8], 4, PixelFormat::Rgba8888)
            .unwrap();
        let old = image(texture.as_ref());
        let before = device.queue_activity();
        let (faulted, file, pool) =
            guarded_shm(size, offset, stride, PixelFormat::Xrgb2101010, &[23; 11]);
        let faults = Rc::new(Cell::new(0));
        faulted.buffer().set_fault_callback({
            let faults = faults.clone();
            move || faults.set(faults.get() + 1)
        });
        file.set_len(page as u64).unwrap();
        let access = faulted.with_pixel_access(&mut |pixels, len| {
            assert!(!unsafe {
                renderer.update_texture(
                    texture.as_ref(),
                    pixels,
                    len,
                    stride,
                    PixelFormat::Xrgb2101010,
                    &Region::from(Rect::from(size)),
                )
            });
            assert!(!renderer.frame_failed());
        });
        assert_eq!(access, Some(false));
        assert!(pool.faulted());
        assert_eq!(faults.get(), 1);
        assert!(Rc::ptr_eq(&old, &image(texture.as_ref())));
        assert_eq!(device.pending_upload_bytes(), 8);
        assert_eq!(device.queue_activity(), before);
        drop(texture);
        drop(old);
        assert_eq!(device.pending_upload_bytes(), 0);
        assert!(!device.is_poisoned());
    }

    #[test]
    fn actual_shm_staging_survives_cancel_late_rejection_and_cross_output_versions() {
        let device = VulkanDevice::open_offscreen().expect("actual Vulkan ICD");
        let size = Size::new(4, 2);
        let (mut a, target_a) = fixture(&device, size);
        let (mut b, target_b) = fixture(&device, size);
        let tex_size = Size::new(2, 2);
        let rect = Rect::from(tex_size);
        let damage = Region::from(rect);

        // Actual volatile TextureUploader path reads padded BGRX bytes
        // before returning. The client storage is freely overwritten now:
        // no deferred command may retain its pointer or trust its padding.
        let mut client = [
            0, 0, 255, 0, 0, 0, 255, 7, 99, 88, 77, 66, 0, 0, 255, 0, 0, 0, 255, 7, 33, 44, 55, 66,
        ];
        let texture = unsafe {
            a.create_texture(
                tex_size,
                client.as_ptr(),
                client.len(),
                12,
                PixelFormat::Bgrx8888,
            )
        }
        .unwrap();
        client.fill(0);
        let red = image(texture.as_ref());
        assert!(red.has_pending_upload());
        assert_eq!(red.layout(), vk::ImageLayout::UNDEFINED);
        assert_eq!(device.pending_upload_bytes(), 16);
        assert!(a.can_reuse_texture(texture.as_ref()));
        assert_eq!(device.queue_activity(), (0, 0));

        assert!(a.begin_frame(target_a.clone()));
        a.draw_texture(texture.as_ref(), rect, 1.);
        a.cancel_frame();
        assert!(red.has_pending_upload());
        assert_eq!(red.layout(), vk::ImageLayout::UNDEFINED);
        assert_eq!(device.pending_upload_bytes(), 16);
        assert_eq!(device.queue_activity(), (0, 0));

        // Record the actual copied staging commands without submitting, as
        // on a late FOREIGN readiness recheck refusal. Resource rollback
        // must NOT discard the texture's already-copied SHM transaction.
        assert!(a.begin_frame(target_a.clone()));
        a.draw_texture(texture.as_ref(), rect, 1.);
        let recording = a.take_recording().unwrap();
        let recorded = record_commands(&device, recording).unwrap();
        assert_eq!(recorded.produced.len(), 1);
        let staged = recorded
            .retained
            .iter()
            .find_map(|owner| {
                let buffer = owner.clone().downcast::<VulkanBuffer>().ok()?;
                (buffer.usage() == vk::BufferUsageFlags::TRANSFER_SRC)
                    .then(|| Rc::downgrade(&buffer))
            })
            .unwrap();
        assert!(staged.upgrade().is_some());
        recorded.target.release_unsubmitted();
        drop(recorded);
        assert!(staged.upgrade().is_none());
        assert!(red.has_pending_upload());
        assert_eq!(red.layout(), vk::ImageLayout::UNDEFINED);
        assert_eq!(device.pending_upload_bytes(), 16);
        assert_eq!(device.queue_activity(), (0, 0));

        // Two real output renderer instances share the same device and
        // exact pending version. The second output may issue it first.
        assert!(a.begin_frame(target_a.clone()));
        a.clear(TRANSPARENT);
        a.draw_texture(texture.as_ref(), rect, 1.);
        assert!(b.begin_frame(target_b.clone()));
        b.clear(TRANSPARENT);
        b.draw_texture(texture.as_ref(), rect, 1.);
        b.draw_texture(texture.as_ref(), Rect::new(2, 0, 2, 2), 1.);
        let mut first = b.submit(true).unwrap();
        let staging = upload_buffers(&first);
        assert_eq!(staging.len(), 1, "deduplicate both reads in one buffer");
        assert!(!red.has_pending_upload());
        assert_eq!(red.layout(), vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
        assert_eq!(device.pending_upload_bytes(), 0);
        assert_eq!(device.queue_activity(), (1, 0), "accepted, not host-waited");

        // Client commits green while the exact red version is still a
        // retained reader in another unsubmitted graph and first GPU owner.
        for row in client.chunks_exact_mut(12) {
            row[..8].copy_from_slice(&[0, 255, 0, 1, 0, 255, 0, 2]);
        }
        assert!(unsafe {
            b.update_texture(
                texture.as_ref(),
                client.as_ptr(),
                client.len(),
                12,
                PixelFormat::Bgrx8888,
                &damage,
            )
        });
        client.fill(255);
        let green = image(texture.as_ref());
        assert!(!Rc::ptr_eq(&red, &green));
        assert!(green.has_pending_upload());
        assert_eq!(green.layout(), vk::ImageLayout::UNDEFINED);
        assert_eq!(device.pending_upload_bytes(), 16);
        assert_eq!(device.queue_activity(), (1, 0));
        a.draw_texture(texture.as_ref(), Rect::new(2, 0, 2, 2), 1.);
        let queued = collect_staged_uploads(a.recording.as_ref().unwrap());
        assert_eq!(queued.len(), 1, "red has already been queued by output B");
        assert!(Rc::ptr_eq(&queued[0], &green));
        drop(queued);
        let second = a.finish_frame_readback().unwrap();
        for y in 0..2 {
            assert_eq!(second.pixel(0, y), 0xffff0000);
            assert_eq!(second.pixel(1, y), 0xffff0000);
            assert_eq!(second.pixel(2, y), 0xff00ff00);
            assert_eq!(second.pixel(3, y), 0xff00ff00);
        }
        assert_eq!(device.queue_activity(), (2, 1));
        let first_pixels = submit_readback(&mut first);
        for y in 0..2 {
            for x in 0..4 {
                assert_eq!(first_pixels.pixel(x, y), 0xffff0000);
            }
        }
        assert!(
            staging[0].upgrade().is_some(),
            "observer does not retire owner"
        );
        drop(first);
        assert!(staging[0].upgrade().is_none());
        assert!(!green.has_pending_upload());
        drop(red);
        assert_eq!(device.pending_upload_bytes(), 0);
        let unique_handle = green.raw();
        drop(green);

        // When nobody still reads the old version, compatible storage can
        // be reused; EMPTY damage leaves the accepted version unchanged.
        assert!(unsafe {
            a.update_texture(
                texture.as_ref(),
                client.as_ptr(),
                client.len(),
                12,
                PixelFormat::Bgrx8888,
                &Region::default(),
            )
        });
        assert!(!image(texture.as_ref()).has_pending_upload());
        let before = device.queue_activity();
        for row in client.chunks_exact_mut(12) {
            row[..8].copy_from_slice(&[255, 0, 0, 1, 255, 0, 0, 2]);
        }
        assert!(unsafe {
            a.update_texture(
                texture.as_ref(),
                client.as_ptr(),
                client.len(),
                12,
                PixelFormat::Bgrx8888,
                &damage,
            )
        });
        assert_eq!(image(texture.as_ref()).raw(), unique_handle);
        assert!(image(texture.as_ref()).has_pending_upload());
        assert_eq!(device.queue_activity(), before);
        assert!(a.begin_frame(target_a));
        a.draw_texture(texture.as_ref(), rect, 1.);
        let blue = a.finish_frame_readback().unwrap();
        assert_eq!(blue.pixel(0, 0), 0xff0000ff);
        assert_eq!(blue.pixel(1, 1), 0xff0000ff);
        assert!(!image(texture.as_ref()).has_pending_upload());
        assert!(!device.is_poisoned());
    }

    #[test]
    fn actual_sparse_upload_preserves_pinned_accepted_base_and_coalesces_unchanged_pixels() {
        let device = VulkanDevice::open_offscreen().expect("actual Vulkan ICD");
        let size = Size::new(4, 4);
        let rect = Rect::from(size);
        let (mut a, target_a) = fixture(&device, size);
        let (mut b, target_b) = fixture(&device, size);
        let red = [255, 0, 0, 255].repeat(16);
        let green = [0, 255, 0, 255].repeat(16);
        let blue = [0, 0, 255, 255].repeat(16);
        let yellow = [255, 255, 0, 255].repeat(16);
        let texture = a
            .create_owned_texture(size, &red, 16, PixelFormat::Rgba8888)
            .unwrap();
        let old = image(texture.as_ref());
        assert!(a.begin_frame(target_a.clone()));
        a.draw_texture(texture.as_ref(), rect, 1.);
        let mut first = a.submit(true).unwrap();
        assert_eq!(device.queue_activity(), (1, 0));
        assert!(!old.has_pending_upload());

        // New bytes deliberately disagree at every undamaged pixel. The
        // first GPU submission still owns the accepted old image.
        let damage = Region::from_rects(&[Rect::new(0, 0, 1, 1), Rect::new(3, 3, 1, 1)]);
        assert!(b.update_owned_texture(
            texture.as_ref(),
            &green,
            16,
            PixelFormat::Rgba8888,
            &damage
        ));
        let raw = image(texture.as_ref()).raw();
        assert_ne!(raw, old.raw());
        assert_eq!(device.pending_upload_bytes(), 8);
        assert_eq!(device.queue_activity(), (1, 0));

        // A real recorded-but-unsubmitted seed/patch must leave both
        // versions and the CPU damage unchanged. No queue/host proof yet.
        assert!(b.begin_frame(target_b.clone()));
        b.draw_texture(texture.as_ref(), rect, 1.);
        let recorded = record_commands(&device, b.take_recording().unwrap()).unwrap();
        assert_eq!(recorded.produced.len(), 1);
        assert!(
            recorded
                .retained
                .iter()
                .filter_map(|owner| owner.clone().downcast::<VulkanImage>().ok())
                .any(|owner| Rc::ptr_eq(&owner, &old))
        );
        recorded.target.release_unsubmitted();
        drop(recorded);
        assert_eq!(device.pending_upload_bytes(), 8);
        assert_eq!(image(texture.as_ref()).layout(), vk::ImageLayout::UNDEFINED);
        assert_eq!(old.layout(), vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
        assert_eq!(device.queue_activity(), (1, 0));

        // Unique pending image merges exact damage, including an overlapping
        // later commit, without copying/uploading any other client bytes.
        let later = Region::from_rects(&[Rect::new(0, 0, 1, 1), Rect::new(1, 2, 2, 1)]);
        assert!(b.update_owned_texture(texture.as_ref(), &blue, 16, PixelFormat::Rgba8888, &later));
        assert_eq!(image(texture.as_ref()).raw(), raw);
        assert_eq!(
            device.pending_upload_bytes(),
            16,
            "one retained green and three latest blue pixels"
        );
        assert!(b.begin_frame(target_b.clone()));
        b.draw_texture(texture.as_ref(), rect, 1.);
        let mut second = b.submit(true).unwrap();
        let staging = upload_buffers(&second);
        assert_eq!(staging.len(), 1);
        assert_eq!(
            staging[0].upgrade().unwrap().byte_size(),
            16,
            "actual GPU staging bytes"
        );
        assert!(
            second
                .submission
                .retained_resources()
                .iter()
                .filter_map(|owner| owner.clone().downcast::<VulkanImage>().ok())
                .any(|owner| Rc::ptr_eq(&owner, &old))
        );
        assert_eq!(device.pending_upload_bytes(), 0);
        assert_eq!(device.queue_activity(), (2, 0));
        let result = submit_readback(&mut second);
        let original = submit_readback(&mut first);
        let expected = |x: i32, y: i32| {
            if (x, y) == (3, 3) {
                0xff00ff00
            } else if (x, y) == (0, 0) || (y == 2 && (1..3).contains(&x)) {
                0xff0000ff
            } else {
                0xffff0000
            }
        };
        for y in 0..4 {
            for x in 0..4 {
                assert_eq!(
                    original.pixel(x, y),
                    0xffff0000,
                    "immutable earlier actual GPU reader"
                );
                assert_eq!(
                    result.pixel(x, y),
                    expected(x, y),
                    "sparse accepted-base update"
                );
            }
        }
        drop(first);
        drop(second);
        drop(old);

        // With no earlier image owner, reuse current accepted storage.
        // Clip rectangles at texture edges; a wholly external declaration
        // introduces no pixel upload at all.
        let outside = Region::from(Rect::new(20, 20, 3, 3));
        assert!(b.update_owned_texture(
            texture.as_ref(),
            &yellow,
            16,
            PixelFormat::Rgba8888,
            &outside
        ));
        assert_eq!(device.pending_upload_bytes(), 0);
        let clipped = Region::from_rects(&[
            Rect::new(-2, -2, 3, 3),
            Rect::new(3, 0, 3, 1),
            Rect::new(20, 20, 3, 3),
        ]);
        assert!(b.update_owned_texture(
            texture.as_ref(),
            &yellow,
            16,
            PixelFormat::Rgba8888,
            &clipped
        ));
        assert_eq!(image(texture.as_ref()).raw(), raw);
        assert_eq!(device.pending_upload_bytes(), 8);
        assert!(b.begin_frame(target_b));
        b.draw_texture(texture.as_ref(), rect, 1.);
        let mut third = b.submit(true).unwrap();
        let staging = upload_buffers(&third);
        assert_eq!(staging.len(), 1);
        assert_eq!(staging[0].upgrade().unwrap().byte_size(), 8);
        let result = submit_readback(&mut third);
        for y in 0..4 {
            for x in 0..4 {
                assert_eq!(
                    result.pixel(x, y),
                    if y == 0 && (x == 0 || x == 3) {
                        0xffffff00
                    } else {
                        expected(x, y)
                    }
                );
            }
        }
        assert_eq!(device.pending_upload_bytes(), 0);
        assert!(!device.is_poisoned());
        eprintln!(
            "actual Vulkan sparse upload: accepted old immutable + 16-byte merged patch + 8-byte unique clipped patch; unchanged pixels preserved"
        );
    }

    #[test]
    fn actual_guarded_sparse_damage_does_not_touch_undamaged_truncated_page() {
        let page = i32::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).unwrap();
        let size = Size::new(1, 2);
        let rect = Rect::from(size);
        let stride = 7;
        let offset = page - stride - 3;
        // The ignored X byte of the second, undamaged row would SIGBUS
        // with a whole-range read. The first selected pixel is readable.
        assert_eq!(offset + stride + 3, page);
        let device = VulkanDevice::open_offscreen().expect("actual Vulkan ICD");
        let (mut renderer, target) = fixture(&device, size);
        let texture = renderer
            .create_owned_texture(size, &[0, 0, 255, 0].repeat(2), 4, PixelFormat::Bgrx8888)
            .unwrap();
        assert!(renderer.begin_frame(target.clone()));
        renderer.draw_texture(texture.as_ref(), rect, 1.);
        let initial = renderer.finish_frame_readback().unwrap();
        assert_eq!(initial.pixel(0, 0), 0xffff0000);
        assert_eq!(initial.pixel(0, 1), 0xffff0000);

        let (buffer, file, pool) = guarded_shm(
            size,
            offset,
            stride,
            PixelFormat::Bgrx8888,
            &[0, 255, 0, 17, 11, 12, 13, 255, 0, 0, 99],
        );
        file.set_len(page as u64).unwrap();
        let damage = Region::from(Rect::new(0, 0, 1, 1));
        let access = buffer.with_pixel_access(&mut |pixels, len| {
            assert!(unsafe {
                renderer.update_texture(
                    texture.as_ref(),
                    pixels,
                    len,
                    stride,
                    PixelFormat::Bgrx8888,
                    &damage,
                )
            });
        });
        assert_eq!(access, Some(true));
        assert!(!pool.faulted(), "no access to undamaged unavailable X byte");
        assert_eq!(device.pending_upload_bytes(), 4);
        assert!(renderer.begin_frame(target));
        renderer.draw_texture(texture.as_ref(), rect, 1.);
        let image = renderer.finish_frame_readback().unwrap();
        assert_eq!(image.pixel(0, 0), 0xff00ff00);
        assert_eq!(image.pixel(0, 1), 0xffff0000);
        assert_eq!(device.pending_upload_bytes(), 0);
        assert!(!device.is_poisoned());
    }

    #[test]
    fn actual_sparse_upload_pressure_proves_pending_base_before_new_version() {
        let device = VulkanDevice::open_offscreen().expect("actual Vulkan ICD");
        // Only one damage pixel may remain staged. A larger initial image
        // and a later dependent partial copy use the existing pressure proof.
        device.set_pending_upload_limit(4);
        let size = Size::new(2, 2);
        let (mut renderer, target) = fixture(&device, Size::new(6, 2));
        let texture = renderer
            .create_owned_texture(size, &[255, 0, 0, 255].repeat(4), 8, PixelFormat::Rgba8888)
            .unwrap();
        assert_eq!(device.queue_activity(), (1, 1));
        assert!(renderer.begin_frame(target));
        renderer.draw_texture(texture.as_ref(), Rect::from(size), 1.);
        assert!(renderer.update_owned_texture(
            texture.as_ref(),
            &[0, 255, 0, 255].repeat(4),
            8,
            PixelFormat::Rgba8888,
            &Region::from(Rect::new(0, 0, 1, 1))
        ));
        assert_eq!(device.pending_upload_bytes(), 4);
        let green = image(texture.as_ref());
        renderer.draw_texture(texture.as_ref(), Rect::new(2, 0, 2, 2), 1.);
        assert!(renderer.update_owned_texture(
            texture.as_ref(),
            &[0, 0, 255, 255].repeat(4),
            8,
            PixelFormat::Rgba8888,
            &Region::from(Rect::new(1, 1, 1, 1))
        ));
        // The new version could not charge another 4 bytes: exactly one
        // same-queue pressure proof records the prior pending seed+patch and
        // the new copy, without modifying already recorded old versions.
        assert_eq!(device.queue_activity(), (2, 2));
        assert_eq!(device.pending_upload_bytes(), 0);
        assert!(!green.has_pending_upload());
        assert_eq!(green.layout(), vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
        assert!(!image(texture.as_ref()).has_pending_upload());
        renderer.draw_texture(texture.as_ref(), Rect::new(4, 0, 2, 2), 1.);
        let pixels = renderer.finish_frame_readback().unwrap();
        for y in 0..2 {
            for x in 0..2 {
                assert_eq!(pixels.pixel(x, y), 0xffff0000);
                let old = if (x, y) == (0, 0) {
                    0xff00ff00
                } else {
                    0xffff0000
                };
                assert_eq!(pixels.pixel(2 + x, y), old);
                assert_eq!(
                    pixels.pixel(4 + x, y),
                    if (x, y) == (1, 1) { 0xff0000ff } else { old }
                );
            }
        }
        assert_eq!(device.queue_activity(), (3, 3));
        assert!(!device.is_poisoned());
    }

    #[test]
    fn actual_staged_uploads_nested_private_dedup_and_storage_proof() {
        let device = VulkanDevice::open_offscreen().expect("actual Vulkan ICD");
        let size = Size::new(8, 8);
        let (mut renderer, target) = fixture(&device, size);
        let make = |r: &mut VulkanRenderer, rgba: [u8; 4]| {
            r.create_owned_texture(Size::new(1, 1), &rgba, 4, PixelFormat::Rgba8888)
                .unwrap()
        };
        let red = make(&mut renderer, [255, 0, 0, 255]);
        let green = make(&mut renderer, [0, 255, 0, 255]);
        let invisible = make(&mut renderer, [0, 0, 255, 255]);
        assert!(renderer.begin_frame(target));
        renderer.clear(TRANSPARENT);
        let mut child = None;
        let child_rect = Rect::new(0, 0, 4, 4);
        assert!(
            renderer.render_to_texture(&mut child, child_rect, Rect::default(), &mut |r| {
                r.draw_texture(red.as_ref(), child_rect, 1.);
                r.draw_texture(red.as_ref(), child_rect, 1.);
            },)
        );
        renderer.draw_texture(child.as_deref().unwrap(), child_rect, 1.);
        renderer.draw_texture(red.as_ref(), Rect::new(4, 0, 4, 4), 1.);
        let output = OutputRenderContext {
            native_content_rect: child_rect,
            logical_viewport: child_rect,
            native_target_size: child_rect.size(),
            ..Default::default()
        };
        let rejected =
            renderer.record_capture_in_frame(&output, child_rect.size(), false, &mut |r| {
                r.draw_texture(invisible.as_ref(), child_rect, 1.);
                r.fail_frame();
            });
        assert!(rejected.is_err());
        assert!(!renderer.frame_failed());
        assert!(image(red.as_ref()).has_pending_upload());
        assert!(image(invisible.as_ref()).has_pending_upload());
        let capture = renderer
            .record_capture_in_frame(&output, Size::new(4, 4), false, &mut |r| {
                r.draw_texture(green.as_ref(), Rect::new(0, 0, 4, 4), 1.);
            })
            .unwrap();
        let chosen = collect_staged_uploads(renderer.recording.as_ref().unwrap());
        assert_eq!(chosen.len(), 2, "ordered child + private + root dedup");
        assert!(chosen.iter().any(|i| Rc::ptr_eq(i, &image(red.as_ref()))));
        assert!(chosen.iter().any(|i| Rc::ptr_eq(i, &image(green.as_ref()))));
        drop(chosen);
        assert_eq!(device.queue_activity(), (0, 0));
        assert_eq!(device.pending_upload_bytes(), 12);
        let weak_red = Rc::downgrade(&image(red.as_ref()));
        let weak_green = Rc::downgrade(&image(green.as_ref()));
        let mut issued = renderer.submit(true).unwrap();
        let buffers = upload_buffers(&issued);
        assert_eq!(
            buffers.len(),
            1,
            "both distinct CPU versions use one GPU buffer"
        );
        assert!(!image(red.as_ref()).has_pending_upload());
        assert!(!image(green.as_ref()).has_pending_upload());
        assert!(
            image(invisible.as_ref()).has_pending_upload(),
            "no invisible upload"
        );
        assert_eq!(device.queue_activity(), (1, 0));
        drop(red);
        drop(green);
        drop(child);
        assert!(weak_red.upgrade().is_some());
        assert!(weak_green.upgrade().is_some());
        let root_pixels = submit_readback(&mut issued);
        for x in 0..8 {
            for y in 0..4 {
                assert_eq!(root_pixels.pixel(x, y), 0xffff0000);
                assert_eq!(root_pixels.pixel(x, y + 4), 0x00000000);
            }
        }
        let private_pixels = capture.take();
        assert_eq!(private_pixels.pixel(2, 2), 0xff00ff00);
        assert!(
            buffers[0].upgrade().is_some(),
            "GPU/private proof is not retirement"
        );
        drop(issued);
        assert!(buffers[0].upgrade().is_none());
        assert!(weak_red.upgrade().is_none());
        assert!(weak_green.upgrade().is_none());
        assert_eq!(
            device.pending_upload_bytes(),
            4,
            "only invisible CPU payload remains"
        );
        drop(invisible);
        assert_eq!(device.pending_upload_bytes(), 0);
        assert!(!device.is_poisoned());
    }

    #[test]
    fn actual_applied_shm_transaction_remains_visible_after_aborted_output() {
        use crate::{
            compositor::{
                shm_pool::ShmPool, sub_surface::SurfaceHierarchy, surface::SurfaceBuffer,
            },
            scene::{scene::Scene, surface_node::SurfaceNode},
        };
        use std::{fs::File, os::unix::fs::FileExt};
        let device = VulkanDevice::open_offscreen().expect("actual Vulkan ICD");
        let size = Size::new(8, 8);
        let scene = Scene::default();
        scene.set_size(size);
        let mut tree = SurfaceHierarchy::with_surface_container(scene.root());
        let id = tree.create_surface();
        tree.set_surface_position(id, Point::new(2, 2));
        let tex_size = Size::new(4, 4);
        let buffer = |rgba: [u8; 4]| -> (Rc<dyn SurfaceBuffer>, File) {
            let fd =
                rustix::fs::memfd_create("vulkan-applied-shm", rustix::fs::MemfdFlags::CLOEXEC)
                    .unwrap();
            let pixels = rgba.repeat(16);
            rustix::fs::ftruncate(&fd, pixels.len() as u64).unwrap();
            let file = File::from(fd);
            file.write_all_at(&pixels, 0).unwrap();
            let pool =
                ShmPool::create(file.try_clone().unwrap().into(), pixels.len() as i32).unwrap();
            (
                Rc::new(
                    pool.create_buffer(tex_size, 0, 16, PixelFormat::Bgra8888)
                        .unwrap(),
                ),
                file,
            )
        };
        let (red, file) = buffer([0, 0, 255, 255]);
        let surface = tree.surface_mut(id).unwrap();
        surface.attach(Some(&red), Point::default());
        surface.damage_buffer(Rect::from(tex_size));
        tree.commit(id);
        assert!(!red.buffer().is_released());
        let (mut renderer, target_a) = fixture(&device, size);
        let target_b = VulkanTarget::new(&device, size).unwrap();
        assert!(renderer.begin_frame(target_a.clone()));
        tree.update_surface_textures(&mut renderer, None);
        assert!(red.buffer().is_released());
        let node = tree.surface_node(id).unwrap();
        let texture = node
            .with(|n| n.behavior::<SurfaceNode>().unwrap().texture().unwrap())
            .unwrap();
        assert!(image(texture.texture()).has_pending_upload());
        assert!(
            !tree.update_surface_texture(id, &mut renderer),
            "applied dirty claim is consumed"
        );
        // Client is free to recycle/destroy its old bytes at release.
        file.write_all_at(&[0; 64], 0).unwrap();
        renderer.cancel_frame();
        assert_eq!(device.queue_activity(), (0, 0));
        assert!(renderer.begin_frame(target_b.clone()));
        assert!(!tree.update_surface_texture(id, &mut renderer));
        renderer.clear(TRANSPARENT);
        scene.root().render(&mut renderer);
        let first = renderer.finish_frame_readback().unwrap();
        assert_eq!(first.pixel(3, 3), 0xffff0000);
        assert_eq!(first.pixel(0, 0), 0);
        assert!(!image(texture.texture()).has_pending_upload());
        assert_eq!(device.queue_activity(), (1, 1));

        // Another real applied transaction with small source damage.
        // The client changed every backing byte deliberately, but only
        // the declared one pixel can replace the already accepted red.
        // Aborting a drawing attempt preserves that exact sparse intent.
        let (green, file) = buffer([0, 255, 0, 255]);
        let surface = tree.surface_mut(id).unwrap();
        surface.attach(Some(&green), Point::default());
        surface.damage_buffer(Rect::new(0, 0, 1, 1));
        tree.commit(id);
        assert!(!green.buffer().is_released());
        assert!(renderer.begin_frame(target_b));
        tree.update_surface_textures(&mut renderer, None);
        assert!(green.buffer().is_released());
        assert!(!tree.update_surface_texture(id, &mut renderer));
        assert_eq!(device.pending_upload_bytes(), 4, "one declared pixel");
        file.write_all_at(&[0; 64], 0).unwrap();
        renderer.cancel_frame();
        assert_eq!(
            device.pending_upload_bytes(),
            4,
            "aborted draw retains applied sparse intent"
        );
        assert_eq!(device.queue_activity(), (1, 1));
        assert!(renderer.begin_frame(target_a));
        assert!(!tree.update_surface_texture(id, &mut renderer));
        renderer.clear(TRANSPARENT);
        scene.root().render(&mut renderer);
        let second = renderer.finish_frame_readback().unwrap();
        for y in 0..8 {
            for x in 0..8 {
                assert_eq!(
                    second.pixel(x, y),
                    if (x, y) == (2, 2) {
                        0xff00ff00
                    } else if Rect::new(2, 2, 4, 4).contains(Point::new(x, y)) {
                        0xffff0000
                    } else {
                        0
                    },
                    "applied sparse transaction at ({x}, {y})",
                );
            }
        }
        assert_eq!(device.queue_activity(), (2, 2));
        assert_eq!(device.pending_upload_bytes(), 0);
        assert!(!device.is_poisoned());
    }

    #[test]
    fn actual_staged_upload_device_budget_pressure_preserves_previous_version() {
        let device = VulkanDevice::open_offscreen().expect("actual Vulkan ICD");
        // Tiny real shared budget for a deterministic pressure test without
        // allocating hundreds of MiB of software Vulkan memory.
        device.set_pending_upload_limit(8);
        let size = Size::new(4, 1);
        let (mut a, target) = fixture(&device, size);
        let (mut b, _) = fixture(&device, size);
        let one = Size::new(1, 1);
        let damage = Region::from(Rect::from(one));
        let make = |r: &mut VulkanRenderer, bytes: [u8; 4]| {
            r.create_owned_texture(one, &bytes, 4, PixelFormat::Rgba8888)
                .unwrap()
        };
        let changing = make(&mut a, [255, 0, 0, 255]);
        let green = make(&mut b, [0, 255, 0, 255]);
        assert_eq!(device.pending_upload_bytes(), 8, "one limit for both heads");
        let raw = image(changing.as_ref()).raw();
        assert!(a.update_owned_texture(
            changing.as_ref(),
            &[0, 0, 255, 255],
            4,
            PixelFormat::Rgba8888,
            &damage,
        ));
        assert_eq!(image(changing.as_ref()).raw(), raw);
        assert_eq!(
            device.pending_upload_bytes(),
            8,
            "unique coalescing retains its charge"
        );
        assert_eq!(device.queue_activity(), (0, 0));

        // The next texture is genuinely over budget: preserve full-copy
        // behavior via one actual bounded checked synchronous transfer.
        let yellow = make(&mut b, [255, 255, 0, 255]);
        assert!(!image(yellow.as_ref()).has_pending_upload());
        assert_eq!(
            image(yellow.as_ref()).layout(),
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
        );
        assert_eq!(device.pending_upload_bytes(), 8);
        assert_eq!(device.queue_activity(), (1, 1));

        assert!(a.begin_frame(target));
        a.clear(TRANSPARENT);
        a.draw_texture(changing.as_ref(), Rect::new(0, 0, 1, 1), 1.);
        // A live graph pins the old blue version/charge. The red
        // replacement pressure fallback must be an entirely new VkImage.
        assert!(b.update_owned_texture(
            changing.as_ref(),
            &[255, 0, 0, 255],
            4,
            PixelFormat::Rgba8888,
            &damage,
        ));
        assert_ne!(image(changing.as_ref()).raw(), raw);
        assert!(!image(changing.as_ref()).has_pending_upload());
        assert_eq!(device.pending_upload_bytes(), 8);
        assert_eq!(device.queue_activity(), (2, 2));
        a.draw_texture(changing.as_ref(), Rect::new(1, 0, 1, 1), 1.);
        a.draw_texture(green.as_ref(), Rect::new(2, 0, 1, 1), 1.);
        a.draw_texture(yellow.as_ref(), Rect::new(3, 0, 1, 1), 1.);
        let result = a.finish_frame_readback().unwrap();
        for (x, expected) in [0xff0000ff, 0xffff0000, 0xff00ff00, 0xffffff00]
            .into_iter()
            .enumerate()
        {
            assert_eq!(result.pixel(x as i32, 0), expected);
        }
        assert_eq!(device.queue_activity(), (3, 3));
        assert_eq!(
            device.pending_upload_bytes(),
            0,
            "accepted batch releases exact CPU charges"
        );
        let unseen = make(&mut b, [255; 4]);
        assert_eq!(device.pending_upload_bytes(), 4);
        drop(unseen);
        assert_eq!(
            device.pending_upload_bytes(),
            0,
            "unissued owner drop releases charge"
        );
        assert_eq!(device.queue_activity(), (3, 3));
        assert!(!device.is_poisoned());
    }

    #[test]
    fn actual_staged_upload_batch_reduces_submissions_and_host_waits() {
        // Actual GPU microbenchmark of synthetic full uploads. The reference
        // deliberately recreates the former one-copy/submit/wait cadence,
        // using the same image/bytes and copy primitive; both render the
        // same real final frame. Wall times are evidence only, not a
        // portable performance assertion or a battery/power measurement.
        const COUNT: usize = 24;
        const SIDE: usize = 256;
        let device = VulkanDevice::open_offscreen().expect("actual Vulkan ICD");
        let size = Size::new(24, 16);
        let (mut renderer, target) = fixture(&device, size);
        let texture_size = Size::new(SIDE as i32, SIDE as i32);
        let pixels: Vec<_> = (0..COUNT)
            .map(|i| [i as u8 * 7, 255 - i as u8 * 5, i as u8 * 3, 255].repeat(SIDE * SIDE))
            .collect();
        // Warm the actual draw pipeline once, outside measured intervals.
        assert!(renderer.begin_frame(target.clone()));
        renderer.clear(TRANSPARENT);
        let warm = renderer
            .create_owned_texture(Size::new(1, 1), &[255; 4], 4, PixelFormat::Rgba8888)
            .unwrap();
        renderer.draw_texture(warm.as_ref(), Rect::from(size), 1.);
        renderer.finish_frame_readback().unwrap();
        drop(warm);

        let mut run = |separate: bool| {
            let before = device.queue_activity();
            let start = std::time::Instant::now();
            assert!(renderer.begin_frame(target.clone()));
            let textures: Vec<_> = pixels
                .iter()
                .map(|pixels| {
                    let texture = renderer
                        .create_owned_texture(
                            texture_size,
                            pixels,
                            SIDE as i32 * 4,
                            PixelFormat::Rgba8888,
                        )
                        .unwrap();
                    if separate {
                        let image = image(texture.as_ref());
                        let command = device.command().unwrap();
                        let mut retained = Vec::new();
                        let produced = record_staged_uploads(
                            &device,
                            &command,
                            std::slice::from_ref(&image),
                            &mut retained,
                        )
                        .unwrap();
                        let mut submitted = command.submit(retained).unwrap();
                        for image in produced {
                            image.accept_submitted_sample();
                        }
                        submitted.wait_for_proof().unwrap();
                    }
                    texture
                })
                .collect();
            let preparation = start.elapsed();
            let prepared = device.queue_activity();
            renderer.clear(TRANSPARENT);
            for (i, texture) in textures.iter().enumerate() {
                renderer.draw_texture(
                    texture.as_ref(),
                    Rect::new((i % 6) as i32 * 4, (i / 6) as i32 * 4, 4, 4),
                    1.,
                );
            }
            let result = renderer.finish_frame_readback().unwrap();
            let total = start.elapsed();
            let after = device.queue_activity();
            eprintln!(
                "actual full-copy cadence={} pixel_bytes={} prep_us={} total_us={} prep_queue_submits={} prep_host_waits={} total_queue_submits={} total_host_waits={}",
                if separate { "separate" } else { "batched" },
                COUNT * SIDE * SIDE * 4,
                preparation.as_micros(),
                total.as_micros(),
                prepared.0 - before.0,
                prepared.1 - before.1,
                after.0 - before.0,
                after.1 - before.1,
            );
            let extra = if separate { COUNT as u64 } else { 0 };
            assert_eq!(
                (prepared.0 - before.0, prepared.1 - before.1),
                (extra, extra)
            );
            assert_eq!(
                (after.0 - before.0, after.1 - before.1),
                (extra + 1, extra + 1)
            );
            result
        };
        let separate = run(true);
        let batched = run(false);
        assert_eq!(separate.bits(), batched.bits());
        for (i, data) in pixels.iter().enumerate() {
            let expected = u32::from_be_bytes([255, data[0], data[1], data[2]]);
            assert_eq!(
                batched.pixel((i % 6) as i32 * 4 + 1, (i / 6) as i32 * 4 + 1),
                expected
            );
        }
        assert!(!device.is_poisoned());
    }
}
