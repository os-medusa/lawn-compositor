// Copyright 2018 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/ozone/platform/drm/gpu/drm_framebuffer.{h,cc}
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Original framebuffer import for both GBM-shared and unshared DRM files.
//! Preserve separate ownership paths; never close Mesa's handles through PRIME.
use super::drm_device_api::{
    AtomicCommitReceipt, AtomicCommitRequest, AtomicTestRequest, DrmFramebufferDevice,
    FramebufferParams,
};
use super::drm_multi_device_planner::MAXIMUM_CPU_COPY_PIXELS;
use super::dumb_buffer::DumbBufferStorage;
use super::gbm_import::SharedGbmBuffer;
use super::renderer_bo::{GbmAllocationLayout, RendererBo};
use crate::render::{
    dmabuf::{DmaBufAttributes, MAX_DMABUF_PLANES},
    scanout::{ScanoutBuffer, ScanoutDeviceId, ScanoutImport},
};
use lawn_toolkit::base::geometry::Size;
use smithay::backend::allocator::{Fourcc, Modifier};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    os::fd::BorrowedFd,
    rc::{Rc, Weak},
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FramebufferInfo {
    pub id: u32,
    pub size: Size,
    pub format: u32,
    /// Modifier used for successful KMS registration (INVALID for implicit).
    pub modifier: u64,
}

#[derive(Clone, Copy)]
enum RegistrationOrigin {
    Imported,
    Native(GbmAllocationLayout),
    DumbLinear,
}

struct Importer {
    device: Rc<dyn DrmFramebufferDevice>,
    id: ScanoutDeviceId,
    // drmPrimeFDToHandle reuses the same GEM handle for the same buffer.
    // A weak registry plus Rc guards implements the original per-device refcount.
    handles: RefCell<HashMap<u32, Weak<GemHandle>>>,
    import_failures: Cell<u64>,
}

struct GemHandle {
    handle: u32,
    owner: Rc<Importer>,
}
impl Drop for GemHandle {
    fn drop(&mut self) {
        self.owner.handles.borrow_mut().remove(&self.handle);
        self.owner.device.close_handle(self.handle);
    }
}
impl Importer {
    fn retain(self: &Rc<Self>, fd: BorrowedFd<'_>) -> Option<Rc<GemHandle>> {
        let handle = self.device.prime_fd_to_handle(fd)?;
        let mut handles = self.handles.borrow_mut();
        if let Some(existing) = handles.get(&handle).and_then(Weak::upgrade) {
            return Some(existing);
        }
        let owned = Rc::new(GemHandle {
            handle,
            owner: self.clone(),
        });
        handles.insert(handle, Rc::downgrade(&owned));
        Some(owned)
    }
}

/// Positive identity from this exact importer-owned PRIME handle. Clone
/// the existing guard, never import the fd again or manufacture a handle
/// from a framebuffer number. The guard prevents kernel handle reuse while
/// a provisional/accepted/unknown native plane owns this alias.
#[cfg(feature = "vulkan")]
#[derive(Clone)]
pub(crate) struct NativeGemAlias {
    key: crate::render::foreign_storage::ForeignGemKey,
    handle: Rc<GemHandle>,
}
#[cfg(feature = "vulkan")]
impl NativeGemAlias {
    pub(crate) fn key(&self) -> crate::render::foreign_storage::ForeignGemKey {
        self.key
    }
    pub(crate) fn same_receipt(&self, other: &Self) -> bool {
        self.key == other.key && Rc::ptr_eq(&self.handle, &other.handle)
    }
}

/// KMS framebuffer is dropped before the last GEM handle; the device lives
/// as long as any cached framebuffer or GEM handle references it.
pub struct DrmFramebuffer {
    info: FramebufferInfo,
    _handles: Vec<Rc<GemHandle>>,
    _shared_bo: Option<Box<dyn SharedGbmBuffer>>,
    dumb: Option<Box<dyn DumbBufferStorage>>,
    // Drop last: typed gbm BufferObject keeps a GBM pointer, not the DRM fd owner.
    owner: Rc<Importer>,
}
impl DrmFramebuffer {
    pub fn info(&self) -> FramebufferInfo {
        self.info
    }
    pub fn device_id(&self) -> ScanoutDeviceId {
        self.owner.id
    }
    pub fn is_dumb(&self) -> bool {
        self.dumb.is_some()
    }
    #[cfg(feature = "vulkan")]
    fn native_gem_alias(&self) -> Option<NativeGemAlias> {
        // Only the exact unshared single-memory-plane native import owns
        // this PRIME handle. Mesa shared GBM, dumb and multi-plane storage
        // keep their existing paths and are not this identity proof.
        let [handle] = self._handles.as_slice() else {
            return None;
        };
        if self._shared_bo.is_some()
            || self.dumb.is_some()
            || !Rc::ptr_eq(&handle.owner, &self.owner)
        {
            return None;
        }
        let key = crate::render::foreign_storage::ForeignGemKey::new(self.owner.id, handle.handle)?;
        Some(NativeGemAlias {
            key,
            handle: handle.clone(),
        })
    }
    /// Refill only after the previous scanout using this buffer is retired.
    pub fn fill(&mut self, pixels: &[u8], stride: u32) -> bool {
        let Some(dumb) = self.dumb.as_mut() else {
            return false;
        };
        let size = self.info.size;
        let info = dumb.info();
        let Some((row, height)) = pixel_layout(size, pixels, stride, self.info.format) else {
            return false;
        };
        let dst_stride = info.stride as usize;
        let Some(dst_span) = dst_stride.checked_mul(height) else {
            return false;
        };
        if dst_stride < row || (dst_span as u64) > info.size {
            return false;
        }
        dumb.with_mapping(&mut |dst| {
            if dst.len() < dst_span {
                return false;
            }
            for y in 0..height {
                let start = y * stride as usize;
                let end = y * dst_stride;
                dst[end..end + row].copy_from_slice(&pixels[start..start + row]);
            }
            true
        })
    }
}
impl ScanoutImport for DrmFramebuffer {}
impl Drop for DrmFramebuffer {
    fn drop(&mut self) {
        if self.info.id != 0 {
            self.owner.device.remove_framebuffer(self.info.id);
        }
        // Field drop then releases GEM references, after CLOSEFB/RMFB.
    }
}

/// Kernel property blob reference owned by a controller. The kernel also
/// holds its own reference to any blob currently installed on the CRTC.
pub(super) struct PropertyBlob {
    id: u32,
    owner: Rc<Importer>,
}
impl PropertyBlob {
    pub(super) fn framebuffer_importer(&self) -> DrmFramebufferImporter {
        DrmFramebufferImporter(self.owner.clone())
    }
    pub fn id(&self) -> u32 {
        self.id
    }
}
impl Drop for PropertyBlob {
    fn drop(&mut self) {
        self.owner.device.destroy_property_blob(self.id);
    }
}

fn pixel_layout(size: Size, pixels: &[u8], stride: u32, format: u32) -> Option<(usize, usize)> {
    if size.is_empty()
        || i64::from(size.width) * i64::from(size.height) > MAXIMUM_CPU_COPY_PIXELS
        || !matches!(
            Fourcc::try_from(format),
            Ok(Fourcc::Xrgb8888 | Fourcc::Argb8888)
        )
    {
        return None;
    }
    let row = (size.width as usize).checked_mul(4)?;
    let height = size.height as usize;
    let stride = stride as usize;
    if stride < row {
        return None;
    }
    let length = (height - 1).checked_mul(stride)?.checked_add(row)?;
    (pixels.len() >= length).then_some((row, height))
}

/// Create one for each DRM file; clones share device identity and
/// imported GEM handles across all controllers using that file.
#[derive(Clone)]
pub struct DrmFramebufferImporter(Rc<Importer>);
impl DrmFramebufferImporter {
    pub fn new(device: Rc<dyn DrmFramebufferDevice>) -> Self {
        Self(Rc::new(Importer {
            device,
            id: ScanoutDeviceId::new(),
            handles: RefCell::default(),
            import_failures: Cell::new(0),
        }))
    }
    pub fn invalidate_removed_device(&self) {
        self.0.device.invalidate();
    }
    pub fn device_id(&self) -> ScanoutDeviceId {
        self.0.id
    }
    pub(super) fn create_property_blob(&self, data: &mut [u8]) -> Option<PropertyBlob> {
        let id = self
            .0
            .device
            .create_property_blob(data)
            .filter(|id| *id != 0)?;
        Some(PropertyBlob {
            id,
            owner: self.0.clone(),
        })
    }
    pub(super) fn commit_atomic(
        &self,
        request: AtomicCommitRequest<'_>,
    ) -> Option<AtomicCommitReceipt> {
        self.0.device.commit_atomic(request)
    }
    pub(super) fn test_atomic(&self, request: AtomicTestRequest<'_>) -> bool {
        self.0.device.test_atomic(request)
    }
    pub fn export_crtc_framebuffer(&self, crtc: u32) -> Option<DmaBufAttributes> {
        self.0.device.export_crtc_framebuffer(crtc)
    }
    pub fn import_failures(&self) -> u64 {
        self.0.import_failures.get()
    }

    /// The DRM file alone cannot tell whether this buffer was allocated
    /// implicitly. A client import into shared GBM remains external.
    /// Only a proven local implicit or dumb allocation may retry.
    fn register(
        &self,
        size: Size,
        mut params: FramebufferParams,
        origin: RegistrationOrigin,
    ) -> Option<FramebufferInfo> {
        let invalid = u64::from(Modifier::Invalid);
        if params.modifier == invalid
            && matches!(
                origin,
                RegistrationOrigin::Native(GbmAllocationLayout::Explicit)
            )
        {
            return None;
        }
        let mut id = self.0.device.add_framebuffer(&params).filter(|id| *id != 0);
        if id.is_none()
            && params.modifier != invalid
            && matches!(
                origin,
                RegistrationOrigin::Native(GbmAllocationLayout::Implicit)
                    | RegistrationOrigin::DumbLinear
            )
        {
            params.modifier = invalid;
            id = self.0.device.add_framebuffer(&params).filter(|id| *id != 0);
        }
        Some(FramebufferInfo {
            id: id?,
            size,
            format: params.format,
            modifier: params.modifier,
        })
    }

    pub fn from_dma_buf(&self, attrs: &DmaBufAttributes) -> Option<DrmFramebuffer> {
        let size = attrs.size();
        if size.is_empty() || !(1..=MAX_DMABUF_PLANES).contains(&attrs.plane_count()) {
            return None;
        }
        let mut params = FramebufferParams {
            width: size.width as u32,
            height: size.height as u32,
            format: attrs.format(),
            modifier: attrs.modifier(),
            plane_count: attrs.plane_count(),
            ..Default::default()
        };
        let mut handles = Vec::with_capacity(params.plane_count);
        let shared_bo = if let Some(gbm) = self.0.device.shared_gbm() {
            // Mesa owns the GEM handles on a renderer-shared file. Never
            // import through PRIME or close these handles ourselves.
            let bo = gbm.import(attrs)?;
            for (i, plane) in attrs.planes().enumerate() {
                params.handles[i] = bo.plane_handle(i)?;
                params.strides[i] = plane.stride;
                params.offsets[i] = plane.offset;
            }
            Some(bo)
        } else {
            for (i, plane) in attrs.planes().enumerate() {
                let retained = self.0.retain(plane.fd)?;
                params.handles[i] = retained.handle;
                params.strides[i] = plane.stride;
                params.offsets[i] = plane.offset;
                handles.push(retained);
            }
            None
        };
        // Partial PRIME or AddFB2 failure releases the already retained
        // handles automatically, in the same ownership scope.
        let info = self.register(size, params, RegistrationOrigin::Imported)?;
        Some(DrmFramebuffer {
            owner: self.0.clone(),
            info,
            _handles: handles,
            _shared_bo: shared_bo,
            dumb: None,
        })
    }

    /// Source DrmFramebuffer::fromPixels: allocate a native dumb buffer,
    /// validate its returned layout, register AddFB2, then copy only row
    /// pixels. A failed map/copy destroys framebuffer before dumb handle.
    pub fn from_pixels(
        &self,
        size: Size,
        pixels: &[u8],
        stride: u32,
        format: u32,
    ) -> Option<DrmFramebuffer> {
        let (row, height) = pixel_layout(size, pixels, stride, format)?;
        let dumb = self.0.device.create_dumb_buffer(size)?;
        let info = dumb.info();
        if (info.stride as usize) < row || info.size < u64::from(info.stride) * height as u64 {
            return None;
        }
        let params = FramebufferParams {
            width: size.width as u32,
            height: size.height as u32,
            format,
            modifier: u64::from(Modifier::Linear),
            plane_count: 1,
            handles: [info.handle, 0, 0, 0],
            strides: [info.stride, 0, 0, 0],
            ..Default::default()
        };
        let info = self.register(size, params, RegistrationOrigin::DumbLinear)?;
        let mut fb = DrmFramebuffer {
            info,
            _handles: Vec::new(),
            _shared_bo: None,
            dumb: Some(dumb),
            owner: self.0.clone(),
        };
        if !fb.fill(pixels, stride) {
            return None;
        }
        Some(fb)
    }
    /// Original forBuffer: native GBM BO already belongs to this DRM file.
    /// Only the framebuffer reference is ours; Mesa owns its GEM handles.
    pub fn for_buffer(
        &self,
        bo: &mut impl RendererBo,
        allocation: GbmAllocationLayout,
    ) -> Option<FramebufferInfo> {
        if let Some(existing) = bo.framebuffer() {
            return Some(existing.info());
        }
        let params = bo.native_params()?;
        let info = self.register(bo.size(), params, RegistrationOrigin::Native(allocation))?;
        let fb = DrmFramebuffer {
            info,
            _handles: Vec::new(),
            _shared_bo: None,
            dumb: None,
            owner: self.0.clone(),
        };
        let info = fb.info();
        bo.keep(fb);
        Some(info)
    }
    /// Original importForBuffer: reuse only the BO's same-device native or
    /// imported framebuffer. Failure does not discard the old cached FB.
    pub fn import_for_buffer(&self, bo: &mut impl RendererBo) -> Option<FramebufferInfo> {
        if let Some(existing) = bo.framebuffer() {
            if existing.device_id() == self.device_id() && !existing.is_dumb() {
                return Some(existing.info());
            }
        }
        let attrs = bo.export_dma_buf()?;
        let fb = self.from_dma_buf(&attrs)?;
        let info = fb.info();
        bo.keep(fb);
        Some(info)
    }
    /// Original copyForBuffer: refill a compatible same-device dumb FB, or
    /// create and replace after success. BO is handed out only once its last
    /// scanout has retired, as required by the source.
    pub fn copy_for_buffer(
        &self,
        bo: &mut impl RendererBo,
        pixels: &[u8],
        stride: u32,
    ) -> Option<FramebufferInfo> {
        let size = bo.size();
        let format = bo.format();
        let (info, replacement) =
            self.copy_for_buffer_slot(bo.framebuffer_mut(), size, format, pixels, stride)?;
        if let Some(fb) = replacement {
            bo.keep(fb);
        }
        Some(info)
    }
    /// Shared copy policy for both direct pixel input and a live mapped GBM
    /// BO. The latter temporarily takes its typed userdata so the mapping
    /// can be borrowed independently, without another CPU frame copy.
    pub(super) fn copy_for_buffer_slot(
        &self,
        existing: Option<&mut DrmFramebuffer>,
        size: Size,
        format: u32,
        pixels: &[u8],
        stride: u32,
    ) -> Option<(FramebufferInfo, Option<DrmFramebuffer>)> {
        if let Some(existing) = existing {
            if existing.device_id() == self.device_id()
                && existing.is_dumb()
                && existing.info().size == size
                && existing.info().format == format
            {
                return existing
                    .fill(pixels, stride)
                    .then(|| (existing.info(), None));
            }
        }
        let fb = self.from_pixels(size, pixels, stride, format)?;
        Some((fb.info(), Some(fb)))
    }
    /// Optional positive alias proof at a new native Vulkan DMA-BUF import.
    /// The caller already validated the actual DMA-BUF kind. Use the same
    /// PRIME handle registry/DRM file as KMS and retain its actual guard.
    /// Never reject otherwise valid GPU import solely because PRIME identity
    /// is unavailable, and never borrow Mesa-owned shared GBM handles.
    #[cfg(feature = "vulkan")]
    pub(crate) fn retain_native_gem_alias(&self, fd: BorrowedFd<'_>) -> Option<NativeGemAlias> {
        if self.0.device.shared_gbm().is_some() {
            return None;
        }
        let handle = self.0.retain(fd)?;
        let key =
            crate::render::foreign_storage::ForeignGemKey::new(self.device_id(), handle.handle)?;
        Some(NativeGemAlias { key, handle })
    }
    /// Consult only the previously resolved framebuffer cache on this exact
    /// DRM file. This is read-only and performs no PRIME/AddFB2 ioctl.
    #[cfg(feature = "vulkan")]
    pub(super) fn cached_native_gem_alias(
        &self,
        buffer: &dyn ScanoutBuffer,
        expected: FramebufferInfo,
    ) -> Option<NativeGemAlias> {
        let import = buffer.scanout_imports().scanout_import(self.device_id())?;
        let framebuffer = import.downcast_ref::<DrmFramebuffer>()?;
        if framebuffer.info() != expected || !Rc::ptr_eq(&framebuffer.owner, &self.0) {
            return None;
        }
        framebuffer.native_gem_alias()
    }
    /// Source ScanoutController::framebufferFor: failed imports are cached
    /// as well as successful ones, and never disturb the renderer import.
    pub fn framebuffer_for(&self, buffer: &dyn ScanoutBuffer) -> Option<FramebufferInfo> {
        let cache = buffer.scanout_imports();
        if cache.scanout_import_failed(self.device_id()) {
            return None;
        }
        if let Some(import) = cache.scanout_import(self.device_id()) {
            return import
                .downcast_ref::<DrmFramebuffer>()
                .map(DrmFramebuffer::info);
        }
        let result = self.from_dma_buf(buffer.scanout_attributes());
        if result.is_none() {
            self.0.import_failures.set(self.0.import_failures.get() + 1);
        }
        let info = result.as_ref().map(DrmFramebuffer::info);
        cache.set_scanout_import(
            self.device_id(),
            result.map(|fb| Box::new(fb) as Box<dyn ScanoutImport>),
        );
        info
    }
}

#[cfg(all(test, feature = "vulkan"))]
mod foreign_storage_alias_tests {
    use super::*;
    use crate::{
        backend::drm::{
            scanout_controller::{PlaneContent, PlaneReservation},
            submitted_frame::{OutputFrames, SubmittedFrame},
        },
        render::{
            dmabuf::DmaBufPlane,
            foreign_storage::{ForeignPlaneRoute, ForeignStorageClaims, ForeignStorageKey},
            presentation::PresentationSubmission,
            scanout::ScanoutImports,
        },
    };
    use smithay::backend::allocator::Modifier;
    use std::os::fd::AsFd;

    #[derive(Default)]
    struct AliasDevice {
        primes: Cell<u32>,
        adds: Cell<u32>,
        removes: Cell<u32>,
        closes: Cell<u32>,
        fail_prime: Cell<bool>,
    }
    impl DrmFramebufferDevice for AliasDevice {
        fn prime_fd_to_handle(&self, _: BorrowedFd<'_>) -> Option<u32> {
            self.primes.set(self.primes.get() + 1);
            // Controlled kernel response: two distinct DMA-BUF object
            // identities can resolve to the same GEM handle on this file.
            (!self.fail_prime.get()).then_some(42)
        }
        fn close_handle(&self, handle: u32) -> bool {
            assert_eq!(handle, 42);
            self.closes.set(self.closes.get() + 1);
            true
        }
        fn add_framebuffer(&self, params: &FramebufferParams) -> Option<u32> {
            assert_eq!(params.plane_count, 1);
            assert_eq!(params.handles[0], 42);
            self.adds.set(self.adds.get() + 1);
            Some(100 + self.adds.get())
        }
        fn remove_framebuffer(&self, _: u32) -> bool {
            self.removes.set(self.removes.get() + 1);
            true
        }
    }

    struct Client {
        attrs: DmaBufAttributes,
        imports: ScanoutImports,
    }
    impl ScanoutBuffer for Client {
        fn scanout_attributes(&self) -> &DmaBufAttributes {
            &self.attrs
        }
        fn scanout_imports(&self) -> &ScanoutImports {
            &self.imports
        }
    }
    fn client(name: &str) -> (Client, ForeignStorageKey) {
        let fd = rustix::fs::memfd_create(name, rustix::fs::MemfdFlags::CLOEXEC).unwrap();
        rustix::fs::ftruncate(&fd, 4).unwrap();
        let key = ForeignStorageKey::from_fd(fd.as_fd()).unwrap();
        // Actual inode witness only. The controlled importer response does
        // not make memfd a valid native DMA-BUF or enable native promotion.
        assert!(ForeignStorageKey::validated_dma_buf(fd.as_fd()).is_err());
        (
            Client {
                attrs: DmaBufAttributes::new(
                    Size::new(1, 1),
                    Fourcc::Xrgb8888 as u32,
                    u64::from(Modifier::Linear),
                    false,
                    vec![DmaBufPlane {
                        fd,
                        offset: 0,
                        stride: 4,
                    }],
                ),
                imports: ScanoutImports::default(),
            },
            key,
        )
    }

    #[test]
    fn native_gem_alias_receipt_uses_cached_prime_handle_and_survives_kms_retirement() {
        let device = Rc::new(AliasDevice::default());
        let importer = DrmFramebufferImporter::new(device.clone());
        let (a, inode_a) = client("alias-a");
        let (b, inode_b) = client("alias-b");
        assert_ne!(inode_a, inode_b);

        let fb_a = importer.framebuffer_for(&a).unwrap();
        let fb_b = importer.framebuffer_for(&b).unwrap();
        assert_ne!(fb_a.id, fb_b.id);
        let alias_a = importer.cached_native_gem_alias(&a, fb_a).unwrap();
        let alias_b = importer.cached_native_gem_alias(&b, fb_b).unwrap();
        assert!(alias_a.same_receipt(&alias_b));
        let gem = alias_a.key();
        assert_eq!(gem, alias_b.key());
        assert!(importer.cached_native_gem_alias(&a, fb_b).is_none());
        assert!(
            DrmFramebufferImporter::new(Rc::new(AliasDevice::default()))
                .cached_native_gem_alias(&a, fb_a)
                .is_none()
        );
        assert_eq!(device.primes.get(), 2);
        assert_eq!(device.adds.get(), 2);
        // The new optional graphics import consults the actual same-file
        // PRIME registry, not another handle owner/cache.
        let gpu_alias = importer
            .retain_native_gem_alias(a.attrs.planes().next().unwrap().fd)
            .unwrap();
        assert!(gpu_alias.same_receipt(&alias_a));
        assert_eq!(device.primes.get(), 3);
        assert_eq!(device.adds.get(), 2);
        drop(gpu_alias);
        let failing = Rc::new(AliasDevice {
            fail_prime: Cell::new(true),
            ..Default::default()
        });
        let optional = DrmFramebufferImporter::new(failing.clone());
        assert!(
            optional
                .retain_native_gem_alias(a.attrs.planes().next().unwrap().fd)
                .is_none()
        );
        assert_eq!(failing.primes.get(), 1);
        assert_eq!(failing.closes.get(), 0); // no synthetic handle/identity

        let claims = Rc::new(ForeignStorageClaims::default());
        let route_a = ForeignPlaneRoute::new(importer.device_id(), 7);
        let route_b = ForeignPlaneRoute::new(importer.device_id(), 8);
        let mut claim_a = claims.acquire_plane(inode_a, route_a).unwrap();
        claim_a.bind_gem(gem).unwrap();
        assert!(claim_a.matches(&claims, inode_a, route_a, Some(gem)));
        assert!(!claim_a.matches(&claims, inode_a, route_a, None));
        let mut claim_b = claims.acquire_plane(inode_b, route_b).unwrap();
        // Same positive GEM alias excludes a competing plane across CRTCs
        // even when its DMA-BUF inode was distinct. Failed extension keeps
        // the exact provisional inode reservation until normal rollback.
        assert!(claim_b.bind_gem(alias_b.key()).is_err());
        assert!(claim_b.matches(&claims, inode_b, route_b, None));
        assert!(claims.acquire(inode_b).is_err());
        drop(claim_b);
        let mut wrong = claims
            .acquire_plane(inode_b, ForeignPlaneRoute::new(ScanoutDeviceId::new(), 7))
            .unwrap();
        assert!(wrong.bind_gem(gem).is_err());
        drop(wrong);

        let frame = SubmittedFrame::accepted(
            1,
            vec![PlaneContent {
                reservation: Some(PlaneReservation::test_foreign_gem_receipt(claim_a, alias_a)),
                ..Default::default()
            }],
            PresentationSubmission::default(),
            None,
            false,
        );
        let mut ledger = OutputFrames::for_route(importer.device_id(), 7);
        ledger.modeset_committed(
            frame,
            crate::backend::drm::presentation_tracker::PresentationCommitState::new(
                crate::render::refresh_mode::RefreshMode::Fixed,
                60.,
                None,
            ),
        );
        // Model a confirmed native KMS owner. Removing either cached FB
        // and every external alias reference cannot close/reuse its handle
        // while this exact accepted plane receipt is retained.
        drop(a);
        drop(b);
        drop(alias_b);
        assert_eq!(device.removes.get(), 2);
        assert_eq!(device.closes.get(), 0);
        let mut retry = claims.acquire_plane(inode_b, route_b).unwrap();
        assert!(retry.bind_gem(gem).is_err());
        drop(retry);
        assert!(claims.acquire(inode_a).is_err());
        ledger.release_scanout_buffers();
        assert_eq!(device.closes.get(), 1);
        assert!(claims.acquire(inode_a).is_ok());
        // No alias-only GPU admission is asserted. GPU canonicalization
        // must bind its own actual GEM receipt before promotion can qualify.
        assert_eq!(device.primes.get(), 3);
        // A new actual mocked import may reuse this handle number only
        // after the previous receipt closes. The old GEM index is gone.
        let (next, inode_next) = client("alias-reused");
        let next_fb = importer.framebuffer_for(&next).unwrap();
        let next_gem = importer.cached_native_gem_alias(&next, next_fb).unwrap();
        assert_eq!(next_gem.key(), gem);
        let mut next_claim = claims.acquire_plane(inode_next, route_b).unwrap();
        next_claim.bind_gem(next_gem.key()).unwrap();
        assert!(next_claim.matches(&claims, inode_next, route_b, Some(next_gem.key())));
        drop(next_claim);
        drop(next_gem);
        drop(next);
        assert_eq!(device.closes.get(), 2);
        assert_eq!(device.primes.get(), 4);
    }
}
