// SPDX-FileCopyrightText: 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! The first explicit Vulkan qualification runtime. Draw the existing scene
//! and applied SHM surfaces on real offscreen images before accepting the
//! virtual backend's frame callbacks. No native DRM, fake scanout or export
//! of private virtual-session pixels is provided by this mode.
use crate::{
    compositor::{fence_watch::SurfaceDispatcher, output::Output},
    display::output_frame_binding::render_context,
    render::{
        output_scheduler::monotonic_now, renderer::Renderer, vulkan_device::VulkanDevice,
        vulkan_image::VulkanTarget, vulkan_renderer::VulkanRenderer,
    },
    scene::scene::Scene,
    session::session_controller::SessionController,
};
use std::{cell::RefCell, io, rc::Rc};

pub(crate) struct VulkanHeadless {
    renderer: RefCell<VulkanRenderer>,
    targets: Vec<(Output, Rc<VulkanTarget>)>,
    compositor: SurfaceDispatcher,
    scene: Rc<Scene>,
    session: Rc<SessionController>,
}
impl VulkanHeadless {
    pub(crate) fn new(
        compositor: SurfaceDispatcher,
        scene: Rc<Scene>,
        session: Rc<SessionController>,
        outputs: &[Output],
    ) -> io::Result<Self> {
        if outputs.is_empty() || !session.allows_supervised_shell() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Vulkan headless requires an active nonsecure virtual session and at least one output",
            ));
        }
        let device = VulkanDevice::open_offscreen().map_err(io::Error::other)?;
        let renderer = VulkanRenderer::new(device.clone()).map_err(io::Error::other)?;
        let targets = outputs
            .iter()
            .map(|output| {
                VulkanTarget::new(&device, output.pixel_size)
                    .map(|target| (output.clone(), target))
                    .map_err(io::Error::other)
            })
            .collect::<io::Result<Vec<_>>>()?;
        crate::core::logging::cf_scene().log(crate::core::logging::LogLevel::Info, |log| {
            log.append(&format!(
                "Vulkan offscreen device: {}",
                device.physical().name()
            ));
        });
        Ok(Self {
            renderer: RefCell::new(renderer),
            targets,
            compositor,
            scene,
            session,
        })
    }

    pub(crate) fn render(&self, generation: u64) -> io::Result<()> {
        let epoch = self.session.transition_epoch();
        let allowed =
            || self.session.allows_supervised_shell() && self.session.transition_epoch() == epoch;
        if !allowed() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "offscreen Vulkan does not grant secure-session presentation authority",
            ));
        }
        let mut renderer = self
            .renderer
            .try_borrow_mut()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        for (output, target) in &self.targets {
            paint_head(
                &mut renderer,
                target.clone(),
                output,
                &self.compositor,
                &self.scene,
            )?;
            // The virtual backend has no scanout fence or page flip. Await
            // this submission's real Vulkan fence before virtual frame done;
            // physical/native rendering will instead retain asynchronous
            // storage and synchronization through the existing frame ledger.
            renderer
                .finish_frame()
                .and_then(|mut frame| frame.wait_for_completion())
                .map_err(io::Error::other)?;
            if !allowed() {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "headless session changed while rendering",
                ));
            }
        }
        if generation == 0 {
            crate::core::logging::cf_scene().log(crate::core::logging::LogLevel::Info, |log| {
                log.append(
                    "Vulkan offscreen initial GPU frame completed; no physical presentation",
                );
            });
        }
        Ok(())
    }
}

fn paint_head(
    renderer: &mut VulkanRenderer,
    target: Rc<VulkanTarget>,
    output: &Output,
    compositor: &SurfaceDispatcher,
    scene: &Scene,
) -> io::Result<()> {
    // Virtual offscreen drawing deliberately has no physical frame token.
    // The existing scene renderer can settle its standalone damage tracker,
    // but cannot create native KMS presentation feedback or secure credit.
    let mut context = render_context(output, 0);
    context.has_hdr_content = scene.has_color_managed_content(context.logical_viewport);
    renderer.set_output_context(context);
    if !renderer.begin_frame(target) {
        if renderer.in_frame() {
            renderer.cancel_frame();
        }
        return Err(io::Error::other("failed to begin Vulkan offscreen output"));
    }
    renderer.state_mut().frame_time = monotonic_now() as f64 / 1_000_000.;
    let updated = compositor.mutate(|tree| tree.update_surface_textures(renderer, None));
    if let Err(error) = updated {
        renderer.cancel_frame();
        return Err(error);
    }
    scene.render(renderer);
    renderer.state_mut().frame_time = -1.;
    // Do not manufacture success for a partial output. finish_frame is the
    // native submit owner and propagates the actual failed-draw reason.
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        compositor::{shm_pool::ShmPool, surface::SurfaceBuffer},
        core::main_loop::MainLoop,
        render::{renderer::Color, texture::PixelFormat},
    };
    use lawn_toolkit::base::geometry::{Point, Rect, Size};

    #[test]
    #[ignore = "requires an actual Vulkan ICD (run in the software Vulkan qualification lane)"]
    fn headless_runtime_paints_real_applied_shm_scene_pixels() {
        let main = MainLoop::new().unwrap();
        let mut scene = Scene::default();
        scene.set_background(Color {
            r: 1.,
            g: 0.,
            b: 0.,
            a: 1.,
        });
        let size = Size::new(32, 24);
        scene.set_size(size);
        let compositor =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let fd = rustix::fs::memfd_create("vulkan-headless-scene", rustix::fs::MemfdFlags::CLOEXEC)
            .unwrap();
        let surface_size = Size::new(8, 6);
        let pixels = [255u8, 0, 0, 255].repeat((surface_size.width * surface_size.height) as usize);
        rustix::fs::ftruncate(&fd, pixels.len() as u64).unwrap();
        assert_eq!(rustix::io::pwrite(&fd, &pixels, 0).unwrap(), pixels.len());
        let pool = ShmPool::create(fd, pixels.len() as i32).unwrap();
        let buffer: Rc<dyn SurfaceBuffer> = Rc::new(
            pool.create_buffer(
                surface_size,
                0,
                surface_size.width * 4,
                PixelFormat::Bgra8888,
            )
            .unwrap(),
        );
        compositor
            .mutate(|tree| {
                let id = tree.create_surface();
                tree.set_surface_position(id, Point::new(7, 5));
                let surface = tree.surface_mut(id).unwrap();
                surface.attach(Some(&buffer), Point::default());
                surface.damage_buffer(Rect::from(surface_size));
                tree.commit(id);
            })
            .unwrap();
        let device = VulkanDevice::open_offscreen().unwrap();
        let mut renderer = VulkanRenderer::new(device.clone()).unwrap();
        let target = VulkanTarget::new(&device, size).unwrap();
        let output = Output {
            name: "vulkan-qualification".into(),
            pixel_size: size,
            native_content_rect: Rect::from(size),
            ..Output::default()
        };
        paint_head(&mut renderer, target, &output, &compositor, &scene).unwrap();
        let image = renderer.finish_frame_readback().unwrap();
        assert_eq!(image.size(), size);
        for y in 0..size.height {
            for x in 0..size.width {
                let expected = if Rect::new(7, 5, 8, 6).contains(Point::new(x, y)) {
                    0xff0000ff
                } else {
                    0xffff0000
                };
                assert_eq!(image.pixel(x, y), expected, "pixel {x},{y}");
            }
        }
        assert!(buffer.buffer().is_released());
    }
}
