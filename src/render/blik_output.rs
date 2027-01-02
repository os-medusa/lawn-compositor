//! Blik's native output image boundary. Lawn still owns DRM authorization,
//! allocation, the framebuffer/plane lifecycle and presentation feedback.
//! This module never opens another node, issues KMS commits or substitutes
//! the existing Vulkan renderer when scene features are unavailable.
#![allow(unsafe_code)]

use super::{
    blik_samples::{BlikImportedTexture, SubmittedSamples},
    blik_scene::{BlikRecordedFrame, BlikSceneRecorder},
    dmabuf::{DmaBufAttributes, DmaBufFormats},
    foreign_storage::{ForeignStorageClaims, ForeignStorageKey},
    sync_fence::{FenceStatus, SyncFence},
    vulkan_dmabuf::packed_format,
    vulkan_sync_fd::{ReservationAccess, reservation_dependencies, validate_dma_buf_fd},
};
use ash::vk;
use blik_drm::{
    DmaBufSubmission, DrmColorFormat, DrmDevice, DrmImageFormat, DrmImageUsage, DrmNodeId,
    DrmSampleEncoding, ForeignAcquireLayout, ForeignReleaseLayout, PackedDmaBufLayout,
    ReleasedDmaBufImage, SyncFile, UnacquiredDmaBufImage,
};
use blik_runtime::{Atlas, DisplayList, TargetFrameRenderer, TextureFactory};
use lawn_toolkit::base::geometry::Size;
use smithay::backend::allocator::Modifier;
use std::{io, os::fd::BorrowedFd, rc::Rc};

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, reason)
}

fn color_format(fourcc: u32) -> Option<DrmColorFormat> {
    // XRGB/XBGR are valid *output* storage because KMS ignores the X byte.
    // No sampled input or alpha reinterpretation is authorized by this map.
    match packed_format(fourcc)?.vk {
        vk::Format::R8G8B8A8_UNORM => Some(DrmColorFormat::Rgba8),
        vk::Format::B8G8R8A8_UNORM => Some(DrmColorFormat::Bgra8),
        _ => None,
    }
}

fn target_extent(size: Size) -> io::Result<vk::Extent2D> {
    if size.is_empty() {
        return Err(invalid("empty Blik output"));
    }
    Ok(vk::Extent2D {
        width: size.width as u32,
        height: size.height as u32,
    })
}

fn eligible(cap: &DrmImageFormat, extent: vk::Extent2D) -> bool {
    cap.importable
        && cap.plane_count == 1
        && cap.modifier != u64::from(Modifier::Invalid)
        && cap.max_extent.width >= extent.width
        && cap.max_extent.height >= extent.height
        && cap.tiling_features.contains(
            vk::FormatFeatureFlags::COLOR_ATTACHMENT
                | vk::FormatFeatureFlags::COLOR_ATTACHMENT_BLEND,
        )
}

fn intersect_formats(
    plane: &DmaBufFormats,
    rgba: &[DrmImageFormat],
    bgra: &[DrmImageFormat],
    extent: vk::Extent2D,
) -> DmaBufFormats {
    plane
        .iter()
        .filter_map(|(&fourcc, modifiers)| {
            let candidates = match color_format(fourcc)? {
                DrmColorFormat::Rgba8 => rgba,
                DrmColorFormat::Bgra8 => bgra,
            };
            // No implicit modifier, multi-plane guess, or fallback to linear.
            let mut common: Vec<_> = modifiers
                .iter()
                .copied()
                .filter(|modifier| {
                    candidates
                        .iter()
                        .any(|cap| cap.modifier == *modifier && eligible(cap, extent))
                })
                .collect();
            common.sort_unstable();
            common.dedup();
            (!common.is_empty()).then_some((fourcc, common))
        })
        .collect()
}

fn producer_sync(attrs: &DmaBufAttributes, external: &SyncFence) -> io::Result<SyncFile> {
    // The caller provides the external producer/consumer proof (e.g. KMS
    // retirement). Reservation sync alone cannot prove that KMS no longer
    // uses the BO. Both dependencies are required for a full-image write.
    let reservation =
        reservation_dependencies(attrs, ReservationAccess::Write).map_err(io::Error::other)?;
    let sync = SyncFence::merge(vec![external.duplicate(), reservation]);
    match sync.status() {
        FenceStatus::Signaled => Ok(SyncFile::AlreadySignaled),
        FenceStatus::Failed => Err(invalid("failed Blik output producer fence")),
        // Adapter currently accepts a single native sync_file. A failed
        // kernel merge cannot authorize submitting only one dependency.
        FenceStatus::Pending => Ok(SyncFile::Fd(sync.try_clone_fd()?)),
    }
}

/// One Blik device/renderer per selected native GPU. The ordinary root
/// images are not allocated; the host supplies each exact output backing.
pub struct BlikOutputRenderer {
    drm: DrmDevice,
    renderer: TargetFrameRenderer,
    atlas: Atlas,
    foreign_claims: Rc<ForeignStorageClaims>,
}
impl BlikOutputRenderer {
    pub fn new(fd: BorrowedFd<'_>) -> io::Result<Self> {
        let stat = rustix::fs::fstat(fd)?;
        if rustix::fs::FileType::from_raw_mode(stat.st_mode)
            != rustix::fs::FileType::CharacterDevice
        {
            return Err(invalid("Blik requires an existing DRM character device"));
        }
        let drm = DrmDevice::new(DrmNodeId {
            major: libc::major(stat.st_rdev),
            minor: libc::minor(stat.st_rdev),
        })
        .map_err(io::Error::other)?;
        let renderer =
            TargetFrameRenderer::from_device(drm.device().clone()).map_err(io::Error::other)?;
        let atlas = renderer.create_atlas(1, 1, 1).map_err(io::Error::other)?;
        Ok(Self {
            drm,
            renderer,
            atlas,
            foreign_claims: Rc::new(ForeignStorageClaims::default()),
        })
    }

    pub fn texture_factory(&self) -> TextureFactory {
        self.renderer.texture_factory()
    }

    pub(crate) fn native_owner_live(&self) -> bool {
        !self.drm.device().is_lost() && !self.foreign_claims.is_withdrawn()
    }
    pub(crate) fn withdraw_native_owner(&self) {
        self.foreign_claims.withdraw();
    }
    pub(crate) fn drain(&mut self) -> io::Result<()> {
        self.renderer.drain().map_err(io::Error::other)
    }

    /// Scene recorder on this exact output/texture owner, sharing the
    /// existing native foreign storage arbiter.
    pub fn scene_recorder(&self) -> BlikSceneRecorder {
        BlikSceneRecorder::with_foreign_claims(self.texture_factory(), self.foreign_claims.clone())
    }

    /// Import only an independently identified trusted non-Vulkan sample
    /// producer. This is not general linux-dmabuf Wayland admission.
    ///
    /// # Safety
    /// Exact producer, FOREIGN/GENERAL synchronization agreement, actual
    /// accessible layout and distinct backing across unknown exporter aliases
    /// must be independently proved. Native producer/consumer owners retain
    /// storage throughout their operations; arbitrary client metadata alone
    /// is insufficient.
    pub unsafe fn import_trusted_sample_buffer(
        &self,
        attrs: DmaBufAttributes,
    ) -> io::Result<Rc<crate::compositor::dmabuf_buffer::DmaBufBuffer>> {
        if attrs.plane_count() != 1 || attrs.y_inverted() || attrs.size().is_empty() {
            return Err(invalid(
                "Blik trusted sample requires one non-inverted memory plane",
            ));
        }
        let packed = packed_format(attrs.format())
            .ok_or_else(|| invalid("unsupported sampled packed FourCC"))?;
        let format = color_format(attrs.format())
            .ok_or_else(|| invalid("unsupported sampled Vulkan color format"))?;
        let pixel_format = packed.pixels;
        let encoding = if pixel_format.has_alpha() {
            DrmSampleEncoding::Premultiplied
        } else {
            DrmSampleEncoding::Opaque
        };
        let plane = attrs
            .planes()
            .next()
            .ok_or_else(|| invalid("missing sample plane"))?;
        let key = ForeignStorageKey::validated_dma_buf(plane.fd).map_err(io::Error::other)?;
        let layout = PackedDmaBufLayout {
            extent: target_extent(attrs.size())?,
            modifier: attrs.modifier(),
            offset: plane.offset.into(),
            row_pitch: plane.stride.into(),
            usage: DrmImageUsage::Sampled,
        };
        // SAFETY: caller establishes actual provenance and exact layout;
        // the adapter verifies selected format/modifier and image requirements.
        let image = unsafe {
            self.drm.import_sampled_dma_buf(
                plane.fd.try_clone_to_owned()?,
                format,
                layout,
                encoding,
            )
        }
        .map_err(io::Error::other)?;
        let texture = BlikImportedTexture::new(
            image,
            self.foreign_claims.clone(),
            key,
            attrs.size(),
            pixel_format,
        );
        Ok(Rc::new(
            crate::compositor::dmabuf_buffer::DmaBufBuffer::from_imported_texture(
                Box::new(texture),
                attrs,
            ),
        ))
    }

    /// Intersection with the exact primary plane IN_FORMATS table, *not*
    /// proof of allocation or atomic scanout acceptance.
    pub fn output_formats(&self, plane: &DmaBufFormats, size: Size) -> io::Result<DmaBufFormats> {
        let extent = target_extent(size)?;
        let rgba = self
            .drm
            .drm_image_formats(DrmColorFormat::Rgba8, DrmImageUsage::ColorAttachment)
            .map_err(io::Error::other)?;
        let bgra = self
            .drm
            .drm_image_formats(DrmColorFormat::Bgra8, DrmImageUsage::ColorAttachment)
            .map_err(io::Error::other)?;
        Ok(intersect_formats(plane, &rgba, &bgra, extent))
    }

    /// Import a compositor-owned output BO from the qualified native
    /// producer, never arbitrary wl_buffer-provided metadata.
    ///
    /// # Safety
    /// The caller guarantees a trusted non-Vulkan producer on the selected
    /// compatible device, the precise single-plane layout and independent
    /// backing lifetime through all KMS/producer/consumer accesses. It
    /// must retain the BO/framebuffer until actual KMS retirement.
    pub unsafe fn import_output(
        &self,
        attrs: Rc<DmaBufAttributes>,
        plane: &DmaBufFormats,
    ) -> io::Result<BlikOutputImage> {
        if attrs.plane_count() != 1 || attrs.y_inverted() {
            return Err(invalid(
                "Blik output requires one non-inverted memory plane",
            ));
        }
        if !self
            .output_formats(plane, attrs.size())?
            .get(&attrs.format())
            .is_some_and(|mods| mods.contains(&attrs.modifier()))
        {
            return Err(invalid("Blik output format/modifier not qualified"));
        }
        let format = color_format(attrs.format()).ok_or_else(|| invalid("Blik output FourCC"))?;
        let p = attrs
            .planes()
            .next()
            .ok_or_else(|| invalid("Blik output plane"))?;
        validate_dma_buf_fd(p.fd).map_err(io::Error::other)?;
        let layout = PackedDmaBufLayout {
            extent: target_extent(attrs.size())?,
            modifier: attrs.modifier(),
            offset: u64::from(p.offset),
            row_pitch: u64::from(p.stride),
            usage: DrmImageUsage::ColorAttachment,
        };
        let fd = p.fd.try_clone_to_owned()?;
        // SAFETY: independently verified host allocation/provenance required
        // by this method; exact modifier and usage are further checked.
        let image = unsafe { self.drm.import_packed_dma_buf(fd, format, layout) }
            .map_err(io::Error::other)?;
        Ok(BlikOutputImage { attrs, image })
    }
}

/// Owns the imported binding and exact host descriptor, not a KMS frame.
pub struct BlikOutputImage {
    attrs: Rc<DmaBufAttributes>,
    image: UnacquiredDmaBufImage,
}
impl BlikOutputImage {
    /// # Safety
    /// Same independent native producer/consumer ownership contract as submit.
    pub unsafe fn submit_recorded(
        self,
        owner: &mut BlikOutputRenderer,
        mut recorded: BlikRecordedFrame,
        producer_release: &SyncFence,
    ) -> io::Result<BlikOutputSubmission> {
        if owner.foreign_claims.is_withdrawn() {
            return Err(invalid("Blik foreign graphics owner withdrawn"));
        }
        recorded.validate_for(&owner.texture_factory(), self.attrs.size())?;
        let graph = recorded.take_graph()?;
        if recorded.samples.is_empty() {
            if let Some(graph) = graph {
                let sync = producer_sync(&self.attrs, producer_release)?;
                // SAFETY: same exact native backing handoff as ordinary submit.
                let receipt = unsafe {
                    self.image.submit_graph(
                        &mut owner.renderer,
                        graph,
                        &owner.atlas,
                        sync,
                        ForeignAcquireLayout::DiscardContents,
                        ForeignReleaseLayout::General,
                    )
                }
                .map_err(io::Error::other)?;
                return Ok(BlikOutputSubmission {
                    attrs: self.attrs,
                    receipt,
                    exported: false,
                    samples: None,
                });
            }
            return unsafe { self.submit(owner, &recorded.list, producer_release) };
        }
        let sync = producer_sync(&self.attrs, producer_release)?;
        let samples = recorded.samples.take_for_submit()?;
        // SAFETY: all claims revalidated and retained, with the exact same
        // native target proof. Every nested and root read shares this issue.
        let (receipt, sample_receipt) = unsafe {
            match graph {
                Some(graph) => self.image.submit_graph_with_samples(
                    &mut owner.renderer,
                    graph,
                    &owner.atlas,
                    samples,
                    sync,
                    ForeignAcquireLayout::DiscardContents,
                    ForeignReleaseLayout::General,
                ),
                None => self.image.submit_with_samples(
                    &mut owner.renderer,
                    &recorded.list,
                    &owner.atlas,
                    samples,
                    sync,
                    ForeignAcquireLayout::DiscardContents,
                    ForeignReleaseLayout::General,
                ),
            }
        }
        .map_err(io::Error::other)?;
        Ok(BlikOutputSubmission {
            attrs: self.attrs,
            receipt,
            exported: false,
            samples: Some(SubmittedSamples::new(recorded.samples, sample_receipt)),
        })
    }

    /// # Safety
    /// Caller proves actual producer ownership, no concurrent backing
    /// access, permission to fully overwrite it and guaranteed successful
    /// producer completion. Native backing remains retained independently.
    pub unsafe fn submit(
        self,
        owner: &mut BlikOutputRenderer,
        list: &DisplayList,
        producer_release: &SyncFence,
    ) -> io::Result<BlikOutputSubmission> {
        let sync = producer_sync(&self.attrs, producer_release)?;
        // SAFETY: producer proof and full overwrite guaranteed by caller.
        let receipt = unsafe {
            self.image.submit(
                &mut owner.renderer,
                list,
                &owner.atlas,
                sync,
                ForeignAcquireLayout::DiscardContents,
                ForeignReleaseLayout::General,
            )
        }
        .map_err(io::Error::other)?;
        Ok(BlikOutputSubmission {
            attrs: self.attrs,
            receipt,
            exported: false,
            samples: None,
        })
    }
}

pub struct BlikOutputSubmission {
    attrs: Rc<DmaBufAttributes>,
    receipt: DmaBufSubmission,
    exported: bool,
    samples: Option<SubmittedSamples>,
}
impl BlikOutputSubmission {
    /// Actual accepted Vulkan write fence, not physical presentation or
    /// consumer retirement. Pass it to an explicit-fence native consumer.
    /// An error must not hand off the backing or retry the export.
    pub fn export_for_consumer(&mut self) -> io::Result<SyncFence> {
        if let Some(samples) = self.samples.as_mut() {
            samples.export()?;
        }
        let sync = self
            .receipt
            .export_release_sync()
            .map_err(io::Error::other)?;
        self.exported = true;
        Ok(match sync {
            SyncFile::AlreadySignaled => SyncFence::default(),
            SyncFile::Fd(fd) => SyncFence::new(fd),
        })
    }

    /// Recover the binding only after both a successful export and actual
    /// issuing GPU completion. Native consumer retirement is a separate proof.
    pub fn poll(
        &mut self,
        owner: &mut BlikOutputRenderer,
    ) -> io::Result<Option<BlikReleasedOutput>> {
        if !self.exported {
            return Err(invalid("Blik output release sync not exported"));
        }
        let ready = self
            .receipt
            .poll(&mut owner.renderer)
            .map_err(io::Error::other)?;
        if let Some(image) = ready {
            if let Some(samples) = self.samples.take() {
                samples.retire()?;
            }
            Ok(Some(BlikReleasedOutput {
                attrs: self.attrs.clone(),
                image,
            }))
        } else {
            Ok(None)
        }
    }

    /// Explicit qualification/teardown wait only. Ordinary output scheduling
    /// should poll to avoid serializing the renderer.
    pub fn wait(&mut self, owner: &mut BlikOutputRenderer) -> io::Result<BlikReleasedOutput> {
        if !self.exported {
            return Err(invalid("Blik output release sync not exported"));
        }
        let image = self
            .receipt
            .wait(&mut owner.renderer)
            .map_err(io::Error::other)?;
        if let Some(samples) = self.samples.take() {
            samples.retire()?;
        }
        Ok(BlikReleasedOutput {
            attrs: self.attrs.clone(),
            image,
        })
    }
}

pub struct BlikReleasedOutput {
    attrs: Rc<DmaBufAttributes>,
    image: ReleasedDmaBufImage,
}
impl BlikReleasedOutput {
    /// # Safety
    /// Fresh independent native consumer release of the target, as for submit.
    pub unsafe fn submit_recorded(
        self,
        owner: &mut BlikOutputRenderer,
        mut recorded: BlikRecordedFrame,
        consumer_release: &SyncFence,
    ) -> io::Result<BlikOutputSubmission> {
        if owner.foreign_claims.is_withdrawn() {
            return Err(invalid("Blik foreign graphics owner withdrawn"));
        }
        recorded.validate_for(&owner.texture_factory(), self.attrs.size())?;
        let graph = recorded.take_graph()?;
        if recorded.samples.is_empty() {
            if let Some(graph) = graph {
                let sync = producer_sync(&self.attrs, consumer_release)?;
                // SAFETY: same exact native backing handoff as ordinary submit.
                let receipt = unsafe {
                    self.image.submit_graph(
                        &mut owner.renderer,
                        graph,
                        &owner.atlas,
                        sync,
                        ForeignAcquireLayout::General,
                        ForeignReleaseLayout::General,
                    )
                }
                .map_err(io::Error::other)?;
                return Ok(BlikOutputSubmission {
                    attrs: self.attrs,
                    receipt,
                    exported: false,
                    samples: None,
                });
            }
            return unsafe { self.submit(owner, &recorded.list, consumer_release) };
        }
        let sync = producer_sync(&self.attrs, consumer_release)?;
        let samples = recorded.samples.take_for_submit()?;
        // SAFETY: all claims revalidated and retained, with the exact same
        // native target proof. Every nested and root read shares this issue.
        let (receipt, sample_receipt) = unsafe {
            match graph {
                Some(graph) => self.image.submit_graph_with_samples(
                    &mut owner.renderer,
                    graph,
                    &owner.atlas,
                    samples,
                    sync,
                    ForeignAcquireLayout::General,
                    ForeignReleaseLayout::General,
                ),
                None => self.image.submit_with_samples(
                    &mut owner.renderer,
                    &recorded.list,
                    &owner.atlas,
                    samples,
                    sync,
                    ForeignAcquireLayout::General,
                    ForeignReleaseLayout::General,
                ),
            }
        }
        .map_err(io::Error::other)?;
        Ok(BlikOutputSubmission {
            attrs: self.attrs,
            receipt,
            exported: false,
            samples: Some(SubmittedSamples::new(recorded.samples, sample_receipt)),
        })
    }

    /// # Safety
    /// The previous native consumer has released the exact backing (or its
    /// independent guaranteed-success release fence is provided), and the
    /// host retains it through all access. A Vulkan draw fence is NOT the
    /// native consumer release. No concurrent alias access is permitted.
    pub unsafe fn submit(
        self,
        owner: &mut BlikOutputRenderer,
        list: &DisplayList,
        consumer_release: &SyncFence,
    ) -> io::Result<BlikOutputSubmission> {
        let sync = producer_sync(&self.attrs, consumer_release)?;
        // SAFETY: new independent consumer proof supplied by caller.
        let receipt = unsafe {
            self.image.submit(
                &mut owner.renderer,
                list,
                &owner.atlas,
                sync,
                ForeignAcquireLayout::General,
                ForeignReleaseLayout::General,
            )
        }
        .map_err(io::Error::other)?;
        Ok(BlikOutputSubmission {
            attrs: self.attrs,
            receipt,
            exported: false,
            samples: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::dmabuf::DmaBufPlane;
    use blik_runtime::{Color, Quad, Rect, SpriteKind, TextureSprite};
    use smithay::{backend::allocator::Fourcc, reexports::gbm};
    use std::{fs::OpenOptions, os::fd::AsFd};

    fn cap(modifier: u64) -> DrmImageFormat {
        DrmImageFormat {
            modifier,
            plane_count: 1,
            tiling_features: vk::FormatFeatureFlags::COLOR_ATTACHMENT
                | vk::FormatFeatureFlags::COLOR_ATTACHMENT_BLEND,
            importable: true,
            exportable: false,
            dedicated_only: false,
            max_extent: vk::Extent2D {
                width: 128,
                height: 64,
            },
        }
    }

    #[test]
    fn output_intersection_keeps_channel_order_and_explicit_single_plane_modifiers() {
        let invalid = u64::from(Modifier::Invalid);
        let plane = DmaBufFormats::from([
            (Fourcc::Xrgb8888 as u32, vec![0, 1, 2, 3, 4, 0, invalid]),
            (Fourcc::Abgr8888 as u32, vec![0, 1]),
            (Fourcc::Nv12 as u32, vec![0]),
            (Fourcc::Argb8888 as u32, vec![]),
        ]);
        let mut multi = cap(2);
        multi.plane_count = 2;
        let mut too_small = cap(3);
        too_small.max_extent.width = 127;
        let mut no_blending = cap(4);
        no_blending.tiling_features = vk::FormatFeatureFlags::COLOR_ATTACHMENT;
        let common = intersect_formats(
            &plane,
            &[cap(1)],
            &[cap(0), multi, too_small, no_blending, cap(invalid)],
            vk::Extent2D {
                width: 128,
                height: 64,
            },
        );
        assert_eq!(
            common,
            DmaBufFormats::from([
                (Fourcc::Xrgb8888 as u32, vec![0]),
                (Fourcc::Abgr8888 as u32, vec![1]),
            ])
        );
    }

    #[test]
    fn rejects_non_drm_file_without_opening_a_fallback_device() {
        let file = std::fs::File::open("/dev/null").unwrap();
        assert!(BlikOutputRenderer::new(file.as_fd()).is_err());
        let file = std::fs::File::open("/etc/hosts").unwrap();
        assert!(BlikOutputRenderer::new(file.as_fd()).is_err());
    }

    /// Actual GPU + GBM on the explicitly supplied render node, no KMS
    /// master, compositor startup, display mode or active-session change.
    #[test]
    #[ignore = "requires an accessible real DRM render node; set BLIK_TEST_RENDER_NODE"]
    fn actual_packed_output_handoff_and_reuse() {
        let path =
            std::env::var_os("BLIK_TEST_RENDER_NODE").expect("explicit render node is required");
        let fd = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .unwrap();
        let mut renderer = BlikOutputRenderer::new(fd.as_fd()).unwrap();
        let gbm = gbm::Device::new(fd).unwrap();
        const W: u32 = 128;
        const H: u32 = 96;
        let size = Size::new(W as i32, H as i32);
        // Real immutable sampled texture, no CPU readback/reupload between
        // frames. The sample is intentionally colored, not a white-only quad.
        let texture = renderer
            .texture_factory()
            .create_immutable_texture(
                2,
                2,
                SpriteKind::ColorPremultiplied,
                &[255, 128, 0, 255].repeat(4),
            )
            .unwrap();
        for (fourcc, bgr) in [
            (Fourcc::Argb8888, true),
            (Fourcc::Xrgb8888, true),
            (Fourcc::Abgr8888, false),
            (Fourcc::Xbgr8888, false),
        ] {
            // XRGB/XBGR specify an unused byte. GBM can return zero there
            // even though Vulkan's attachment uses four channels. Only
            // RGB is meaningful for these output FourCCs.
            let channels = if matches!(fourcc, Fourcc::Xrgb8888 | Fourcc::Xbgr8888) {
                3
            } else {
                4
            };
            let bo = gbm
                .create_buffer_object_with_modifiers2::<()>(
                    W,
                    H,
                    fourcc,
                    [Modifier::Linear].into_iter(),
                    gbm::BufferObjectFlags::RENDERING,
                )
                .unwrap();
            assert_eq!(bo.format(), fourcc);
            assert_eq!(bo.modifier(), Modifier::Linear);
            assert_eq!(bo.plane_count(), 1);
            let attrs = Rc::new(DmaBufAttributes::new(
                size,
                fourcc as u32,
                u64::from(bo.modifier()),
                false,
                vec![DmaBufPlane {
                    fd: bo.fd().unwrap(),
                    offset: bo.offset(0),
                    stride: bo.stride_for_plane(0),
                }],
            ));
            // Render-only test: model the requested format list; actual GBM
            // and Vulkan modifier support proven, KMS plane not queried.
            let formats = DmaBufFormats::from([(fourcc as u32, vec![0])]);
            assert_eq!(renderer.output_formats(&formats, size).unwrap(), formats);
            assert!(
                unsafe { renderer.import_output(attrs.clone(), &DmaBufFormats::new()) }.is_err()
            );
            // SAFETY: this fresh BO is exclusively owned, exact metadata
            // from GBM, on the same render node; kept alive throughout.
            let mut initial =
                Some(unsafe { renderer.import_output(attrs.clone(), &formats) }.unwrap());
            let mut released: Option<BlikReleasedOutput> = None;
            let mut native_fences = 0;
            for i in 0..12 {
                let (background, bg) = if i % 2 == 0 {
                    (Color::rgb(1., 0., 0.), [255, 0, 0, 255])
                } else {
                    (Color::rgb(0., 0., 1.), [0, 0, 255, 255])
                };
                let mut list = DisplayList::new(background);
                list.push_quad(Quad::new(Rect::new(16., 16., 96., 64.), Color::WHITE));
                list.push_texture(TextureSprite::new(
                    texture.clone(),
                    Rect::new(32., 32., 64., 32.),
                ));
                // Independent previous consumer release: GBM mapping is
                // scoped and fully unmapped at the end of the last loop.
                let no_external_access = SyncFence::default();
                let mut tx = if let Some(new_image) = initial.take() {
                    unsafe { new_image.submit(&mut renderer, &list, &no_external_access) }.unwrap()
                } else {
                    unsafe {
                        released
                            .take()
                            .unwrap()
                            .submit(&mut renderer, &list, &no_external_access)
                    }
                    .unwrap()
                };
                assert!(tx.poll(&mut renderer).is_err()); // no export yet
                let fence = tx.export_for_consumer().unwrap();
                if fence.is_valid() {
                    native_fences += 1;
                }
                assert!(tx.export_for_consumer().is_err());
                assert!(fence.wait(5000), "external consumer fence");
                released = Some(tx.wait(&mut renderer).unwrap());
                assert!(tx.wait(&mut renderer).is_err());
                // Actual independent native BO mapping after the explicit
                // sync file completed. GBM unmaps before recycling.
                bo.map(0, 0, W, H, |map| {
                    let stride = map.stride() as usize;
                    let pixels = map.buffer();
                    for y in 0..H as usize {
                        for x in 0..W as usize {
                            let mut expected = if (32..96).contains(&x) && (32..64).contains(&y) {
                                [255, 128, 0, 255]
                            } else if (16..112).contains(&x) && (16..80).contains(&y) {
                                [255, 255, 255, 255]
                            } else {
                                bg
                            };
                            if bgr {
                                expected.swap(0, 2);
                            }
                            let offset = y * stride + x * 4;
                            assert_eq!(
                                &pixels[offset..offset + channels],
                                &expected[..channels],
                                "{fourcc:?} frame {i} pixel {x},{y}"
                            );
                        }
                    }
                })
                .unwrap();
            }
            assert!(native_fences > 0);
            // Actual existing compositor scene: applied Wayland SHM state,
            // guarded upload and scene paint through the Blik recorder.
            use crate::{
                compositor::{
                    fence_watch::SurfaceDispatcher, shm_pool::ShmPool, surface::SurfaceBuffer,
                },
                core::main_loop::MainLoop,
                render::{
                    blik_scene::BlikSceneRecorder,
                    output_render_context::OutputRenderContext,
                    renderer::{Color as LawnColor, Renderer},
                    texture::PixelFormat,
                },
                scene::scene::Scene,
            };
            use lawn_toolkit::base::geometry::{Point, Rect as LawnRect};
            let main = MainLoop::new().unwrap();
            let mut scene = Scene::default();
            scene.set_background(LawnColor {
                r: 1.,
                g: 0.,
                b: 0.,
                a: 1.,
            });
            scene.set_size(size);
            let compositor =
                SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
            let surface_size = Size::new(32, 24);
            let shm_fd =
                rustix::fs::memfd_create("blik-lawn-scene", rustix::fs::MemfdFlags::CLOEXEC)
                    .unwrap();
            let pixels = [255u8, 0, 0, 0].repeat(32 * 24); // BGRX: opaque blue, ignored X
            rustix::fs::ftruncate(&shm_fd, pixels.len() as u64).unwrap();
            assert_eq!(
                rustix::io::pwrite(&shm_fd, &pixels, 0).unwrap(),
                pixels.len()
            );
            let pool = ShmPool::create(shm_fd, pixels.len() as i32).unwrap();
            let surface_buffer: Rc<dyn SurfaceBuffer> = Rc::new(
                pool.create_buffer(surface_size, 0, 32 * 4, PixelFormat::Bgrx8888)
                    .unwrap(),
            );
            compositor
                .mutate(|tree| {
                    let id = tree.create_surface();
                    tree.set_surface_position(id, Point::new(7, 5));
                    let surface = tree.surface_mut(id).unwrap();
                    surface.attach(Some(&surface_buffer), Point::default());
                    surface.damage_buffer(LawnRect::from(surface_size));
                    tree.commit(id);
                })
                .unwrap();
            let mut recorder = BlikSceneRecorder::new(renderer.texture_factory());
            let context = OutputRenderContext {
                output_id: "blik-qualification".into(),
                logical_viewport: LawnRect::from(size),
                native_target_size: size,
                native_content_rect: LawnRect::from(size),
                ..Default::default()
            };
            recorder.begin(context.clone()).unwrap();
            compositor
                .mutate(|tree| tree.update_surface_textures(&mut recorder, None))
                .unwrap();
            scene.draw_tree(&mut recorder);
            let list = recorder.finish().unwrap();
            assert!(surface_buffer.buffer().is_released());
            // SAFETY: prior validated GBM CPU mapping already unmapped.
            let mut tx = unsafe {
                released
                    .take()
                    .unwrap()
                    .submit(&mut renderer, &list, &SyncFence::default())
            }
            .unwrap();
            assert!(tx.export_for_consumer().unwrap().wait(5000));
            released = Some(tx.wait(&mut renderer).unwrap());
            bo.map(0, 0, W, H, |map| {
                let stride = map.stride() as usize;
                for y in 0..H as usize {
                    for x in 0..W as usize {
                        let mut expected = if (7..39).contains(&x) && (5..29).contains(&y) {
                            [0, 0, 255, 255]
                        } else {
                            [255, 0, 0, 255]
                        };
                        if bgr {
                            expected.swap(0, 2);
                        }
                        let offset = y * stride + x * 4;
                        assert_eq!(
                            &map.buffer()[offset..offset + channels],
                            &expected[..channels],
                            "Lawn Scene {fourcc:?} pixel {x},{y}"
                        );
                    }
                }
            })
            .unwrap();
            // Fail closed: a missing effect must never become a successful
            // complete frame, even after a later supported command.
            recorder.begin(context).unwrap();
            recorder.render_to_image(Size::new(1, 1), &mut |_| {});
            recorder.clear(LawnColor::default());
            assert!(recorder.finish().is_err());
            println!(
                "{fourcc:?}: actual Lawn scene + SHM, {} checked pixels",
                W * H
            );
            println!(
                "{fourcc:?}: 12 real frames, {native_fences} SYNC_FD, {} checked pixels",
                12 * W * H
            );
            drop(released);
        }
    }
    #[test]
    #[ignore = "requires real GBM render node; no KMS, set BLIK_TEST_RENDER_NODE"]
    fn actual_trusted_lawn_imported_scene_and_independent_reader_retirement() {
        use crate::{
            compositor::{
                dmabuf_buffer::PreparedSample, fence_watch::SurfaceDispatcher,
                surface::SurfaceBuffer,
            },
            core::main_loop::MainLoop,
            render::{
                output_render_context::OutputRenderContext,
                renderer::{Color as LawnColor, Renderer},
            },
            scene::scene::Scene,
        };
        use lawn_toolkit::base::geometry::{Point, Rect as LawnRect};
        let path = std::env::var_os("BLIK_TEST_RENDER_NODE").expect("explicit render node");
        let fd = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .unwrap();
        let gbm = gbm::Device::new(fd).unwrap();
        const W: u32 = 128;
        const H: u32 = 96;
        let size = Size::new(W as i32, H as i32);
        let mut input_bo = gbm
            .create_buffer_object_with_modifiers2::<()>(
                32,
                24,
                Fourcc::Xrgb8888,
                [Modifier::Linear].into_iter(),
                gbm::BufferObjectFlags::RENDERING,
            )
            .unwrap();
        let output_bo = gbm
            .create_buffer_object_with_modifiers2::<()>(
                W,
                H,
                Fourcc::Argb8888,
                [Modifier::Linear].into_iter(),
                gbm::BufferObjectFlags::RENDERING,
            )
            .unwrap();
        let attrs = |bo: &gbm::BufferObject<()>| {
            assert_eq!(bo.plane_count(), 1);
            assert_eq!(bo.modifier(), Modifier::Linear);
            DmaBufAttributes::new(
                Size::new(bo.width() as i32, bo.height() as i32),
                bo.format() as u32,
                u64::from(bo.modifier()),
                false,
                vec![DmaBufPlane {
                    fd: bo.fd().unwrap(),
                    offset: bo.offset(0),
                    stride: bo.stride_for_plane(0),
                }],
            )
        };
        input_bo
            .map_mut(0, 0, 32, 24, |map| {
                let stride = map.stride() as usize;
                for y in 0..24usize {
                    for x in 0..32usize {
                        let offset = y * stride + x * 4;
                        // XRGB with X=0. Actual input should nevertheless be
                        // opaque blue, not transparent over red.
                        map.buffer_mut()[offset..offset + 4].copy_from_slice(&[255, 0, 0, 0]);
                    }
                }
            })
            .unwrap();
        // Allocate native buffers first; renderer drops/drains before their
        // GBM backing owners even on an unwinding failure.
        let mut renderer = BlikOutputRenderer::new(gbm.as_fd()).unwrap();
        // SAFETY: both distinct fresh trusted GBM allocations on this exact
        // node, independently retained, CPU mapping scope already closed.
        let buffer = unsafe { renderer.import_trusted_sample_buffer(attrs(&input_bo)) }.unwrap();
        let surface_buffer: Rc<dyn SurfaceBuffer> = buffer.clone();
        let formats = DmaBufFormats::from([(Fourcc::Argb8888 as u32, vec![0])]);
        let output =
            unsafe { renderer.import_output(Rc::new(attrs(&output_bo)), &formats) }.unwrap();
        let main = MainLoop::new().unwrap();
        let mut scene = Scene::default();
        scene.set_background(LawnColor {
            r: 1.,
            g: 0.,
            b: 0.,
            a: 1.,
        });
        scene.set_size(size);
        let compositor =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let ids = compositor
            .mutate(|tree| {
                [(7, 5), (50, 40)].map(|(x, y)| {
                    let id = tree.create_surface();
                    tree.set_surface_position(id, Point::new(x, y));
                    let surface = tree.surface_mut(id).unwrap();
                    surface.attach(Some(&surface_buffer), Point::default());
                    surface.damage_buffer(LawnRect::new(0, 0, 32, 24));
                    tree.commit(id);
                    id
                })
            })
            .unwrap();
        let context = OutputRenderContext {
            output_id: "blik-trusted-sample-qualification".into(),
            logical_viewport: LawnRect::from(size),
            native_target_size: size,
            native_content_rect: LawnRect::from(size),
            ..Default::default()
        };
        let mut recorder = renderer.scene_recorder();
        recorder.begin(context.clone()).unwrap();
        compositor
            .mutate(|tree| tree.update_surface_textures(&mut recorder, None))
            .unwrap();
        scene.draw_tree(&mut recorder);
        let cancelled = recorder.finish_recorded().unwrap();
        assert_eq!(cancelled.samples.test_counts(), (1, 2));
        // Another output recording cannot acquire the same physical
        // FOREIGN binding while the first frame owns its claim.
        let mut competing = renderer.scene_recorder();
        competing.begin(context.clone()).unwrap();
        scene.draw_tree(&mut competing);
        assert!(competing.finish_recorded().is_err());
        drop(cancelled); // actual pre-submit rollback must restore binding
        assert!(!buffer.buffer().is_released());
        recorder.begin(context.clone()).unwrap();
        let mut cached = None;
        assert!(recorder.render_to_texture(
            &mut cached,
            LawnRect::from(size),
            LawnRect::default(),
            &mut |r| scene.draw_tree(r)
        ));
        // Parent clear must discard only parent draws. The imported
        // sample owners used in the staged child still issue with the root.
        recorder.clear(LawnColor::default());
        recorder.draw_texture(cached.as_deref().unwrap(), LawnRect::from(size), 1.);
        let recorded = recorder.finish_recorded().unwrap();
        assert!(!recorder.can_reuse_texture(cached.as_deref().unwrap()));
        assert_eq!(recorded.samples.test_counts(), (1, 2));
        let mut tx =
            unsafe { output.submit_recorded(&mut renderer, recorded, &SyncFence::default()) }
                .unwrap();
        let release = tx.export_for_consumer().unwrap();
        // Remove both real attached consumers before positive GPU retirement.
        compositor
            .mutate(|tree| {
                for id in ids {
                    tree.surface_mut(id).unwrap().attach(None, Point::default());
                    tree.commit(id);
                }
                tree.update_surface_textures(&mut recorder, None);
            })
            .unwrap();
        assert!(
            !buffer.buffer().is_released(),
            "in-flight readers released a detached client"
        );
        assert!(release.wait(5000));
        assert!(
            !buffer.buffer().is_released(),
            "raw target fence is not host reader retirement"
        );
        let released = tx.wait(&mut renderer).unwrap();
        assert!(recorder.can_reuse_texture(cached.as_deref().unwrap()));
        buffer.buffer().poll_completion();
        assert!(
            buffer.buffer().is_released(),
            "all actual sample owners did not retire"
        );
        output_bo
            .map(0, 0, W, H, |map| {
                let stride = map.stride() as usize;
                for y in 0..H as usize {
                    for x in 0..W as usize {
                        let blue = ((7..39).contains(&x) && (5..29).contains(&y))
                            || ((50..82).contains(&x) && (40..64).contains(&y));
                        let expected = if blue {
                            [255, 0, 0, 255]
                        } else {
                            [0, 0, 255, 255]
                        };
                        let offset = y * stride + x * 4;
                        assert_eq!(
                            &map.buffer()[offset..offset + 4],
                            &expected,
                            "pixel {x},{y}"
                        );
                    }
                }
            })
            .unwrap();
        // Fresh independent native consumer release after the CPU read
        // above. Cache is now an owned Vulkan image; no external sample
        // claims are needed for this second nested graph.
        recorder.begin(context).unwrap();
        let mut next_cache = None;
        assert!(recorder.render_to_texture(
            &mut next_cache,
            LawnRect::from(size),
            LawnRect::default(),
            &mut |r| r.draw_texture(cached.as_deref().unwrap(), LawnRect::from(size), 1.)
        ));
        recorder.draw_texture(next_cache.as_deref().unwrap(), LawnRect::from(size), 1.);
        let recorded = recorder.finish_recorded().unwrap();
        assert!(recorded.samples.is_empty());
        let mut tx =
            unsafe { released.submit_recorded(&mut renderer, recorded, &SyncFence::default()) }
                .unwrap();
        assert!(tx.export_for_consumer().unwrap().wait(5000));
        assert!(!recorder.can_reuse_texture(next_cache.as_deref().unwrap()));
        let released = tx.wait(&mut renderer).unwrap();
        assert!(recorder.can_reuse_texture(next_cache.as_deref().unwrap()));
        output_bo
            .map(0, 0, W, H, |map| {
                let stride = map.stride() as usize;
                for y in 0..H as usize {
                    for x in 0..W as usize {
                        let blue = ((7..39).contains(&x) && (5..29).contains(&y))
                            || ((50..82).contains(&x) && (40..64).contains(&y));
                        let expected = if blue {
                            [255, 0, 0, 255]
                        } else {
                            [0, 0, 255, 255]
                        };
                        let o = y * stride + x * 4;
                        assert_eq!(
                            &map.buffer()[o..o + 4],
                            &expected,
                            "reused nested pixel {x},{y}"
                        );
                    }
                }
            })
            .unwrap();
        drop(released);

        // Exercise the exact existing buffer ledger with two independent
        // logical GPU-reader claims retiring out of order. These claims
        // model independently completed readers; this is NOT a second
        // concurrent FOREIGN acquisition or another GPU command.
        buffer.buffer().on_attach(false);
        let prepared = PreparedSample::new(&surface_buffer, Rc::new(SyncFence::default())).unwrap();
        let older = prepared.lease_gpu_reader();
        let newer = prepared.lease_gpu_reader();
        buffer.buffer().on_detach(false);
        drop(prepared);
        newer.complete(SyncFence::default());
        assert!(
            !buffer.buffer().is_released(),
            "newer reader retired older storage"
        );
        older.complete(SyncFence::default());
        assert!(buffer.buffer().is_released());
        println!(
            "actual trusted XRGB client scene: two nested graph frames, two attachments, {} exact output pixels and out-of-order reader ledger",
            2 * W * H
        );
    }
}
