//! Blik's native output image boundary. Lawn still owns DRM authorization,
//! allocation, the framebuffer/plane lifecycle and presentation feedback.
//! This module never opens another node, issues KMS commits or substitutes
//! the existing Vulkan renderer when scene features are unavailable.
#![allow(unsafe_code)]

use super::{
    dmabuf::{DmaBufAttributes, DmaBufFormats},
    sync_fence::{FenceStatus, SyncFence},
    vulkan_dmabuf::packed_format,
    vulkan_sync_fd::{ReservationAccess, reservation_dependencies, validate_dma_buf_fd},
};
use ash::vk;
use blik_drm::{
    DmaBufSubmission, DrmColorFormat, DrmDevice, DrmImageFormat, DrmImageUsage, DrmNodeId,
    ForeignAcquireLayout, ForeignReleaseLayout, PackedDmaBufLayout, ReleasedDmaBufImage, SyncFile,
    UnacquiredDmaBufImage,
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
        })
    }

    pub fn texture_factory(&self) -> TextureFactory {
        self.renderer.texture_factory()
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
        })
    }
}

pub struct BlikOutputSubmission {
    attrs: Rc<DmaBufAttributes>,
    receipt: DmaBufSubmission,
    exported: bool,
}
impl BlikOutputSubmission {
    /// Actual accepted Vulkan write fence, not physical presentation or
    /// consumer retirement. Pass it to an explicit-fence native consumer.
    /// An error must not hand off the backing or retry the export.
    pub fn export_for_consumer(&mut self) -> io::Result<SyncFence> {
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
        self.receipt
            .poll(&mut owner.renderer)
            .map(|ready| {
                ready.map(|image| BlikReleasedOutput {
                    attrs: self.attrs.clone(),
                    image,
                })
            })
            .map_err(io::Error::other)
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
            recorder.draw_rounded_outline(Default::default(), LawnColor::default(), 1.);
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
}
