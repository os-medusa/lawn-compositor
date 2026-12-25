// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
#![allow(unsafe_code)]
use glow::HasContext;
use lawn_compositor::{
    render::{
        egl_context::EglContext,
        egl_render_target::EglRenderTarget,
        egl_renderer::EglRenderer,
        gl_texture::{GlTexture, GlTextureUploader},
        output_render_context::OutputRenderContext,
        renderer::{Color, Renderer},
        texture::PixelFormat,
    },
    toolkit::panel_texture::{PanelFrameBackend, PanelTexture},
};
use lawn_toolkit::{
    base::{
        geometry::{Rect, Size},
        region::Region,
    },
    ui::{embedded_window::Frame, geometry::Rect as UiRect},
};
use std::{cell::RefCell, rc::Rc};
struct Host {
    frame: Frame,
    gpu: bool,
    available: bool,
    cpu_calls: usize,
    gpu_calls: usize,
    begun: usize,
    release: usize,
    keeps: Vec<bool>,
    render_hook: Option<Box<dyn FnMut()>>,
}
impl Host {
    fn new() -> Self {
        Self {
            frame: Frame {
                pixels: Some([255, 0, 0, 255].repeat(4)),
                width: 2,
                height: 2,
                stride: 8,
                damage: vec![UiRect {
                    x: 0,
                    y: 0,
                    width: 2,
                    height: 2,
                }],
            },
            gpu: false,
            available: false,
            cpu_calls: 0,
            gpu_calls: 0,
            begun: 0,
            release: 0,
            keeps: vec![],
            render_hook: None,
        }
    }
    fn pixels(&mut self, pixels: Vec<u8>, damage: UiRect) {
        self.frame.pixels = Some(pixels);
        self.frame.damage = vec![damage];
    }
}
impl PanelFrameBackend for Host {
    fn gpu_allowed(&self) -> bool {
        self.gpu
    }
    fn begin_frame(&mut self, _: u64) {
        self.begun += 1;
    }
    fn pixel_size(&self) -> Size {
        Size::new(self.frame.width, self.frame.height)
    }
    fn render_cpu(&mut self, _: u64) -> Option<(&Frame, f64)> {
        self.cpu_calls += 1;
        if let Some(hook) = &mut self.render_hook {
            hook();
        }
        Some((&self.frame, 1.))
    }
    fn current_gpu(&mut self, _: &Rc<EglContext>) -> bool {
        self.available
    }
    fn open_batch(&mut self) {}
    fn close_batch(&mut self) {}
    fn render_gpu(&mut self, texture: &GlTexture, keeps: bool, _: u64) -> Option<&Frame> {
        self.gpu_calls += 1;
        self.keeps.push(keeps);
        let damage = if keeps {
            Region::from_rects(
                &self
                    .frame
                    .damage
                    .iter()
                    .map(|r| Rect::new(r.x, r.y, r.width, r.height))
                    .collect::<Vec<_>>(),
            )
        } else {
            Region::from(Rect::from(self.pixel_size()))
        };
        let mut upload = GlTextureUploader::new(texture.context().clone());
        upload
            .update_damage(
                texture,
                self.frame.pixels.as_ref()?,
                self.frame.stride as i32,
                PixelFormat::Rgba8888,
                &damage,
            )
            .then_some(&self.frame)
    }
    fn release_gpu_resources(&mut self) {
        self.release += 1;
    }
}
struct Draw {
    renderer: EglRenderer,
    context: Rc<EglContext>,
    _target: Rc<RefCell<EglRenderTarget>>,
}
impl Draw {
    fn new() -> Self {
        let context = EglContext::create_surfaceless(8).unwrap();
        let size = Size::new(2, 2);
        let target = Rc::new(RefCell::new(
            EglRenderTarget::create_pbuffer(&context, size).unwrap(),
        ));
        let mut renderer = EglRenderer::new(context.clone());
        renderer.set_output_context(OutputRenderContext {
            output_id: "panel".into(),
            logical_viewport: Rect::from(size),
            native_target_size: size,
            ..Default::default()
        });
        assert!(renderer.begin_frame(target.clone()));
        Self {
            renderer,
            context,
            _target: target,
        }
    }
    fn draw(&mut self, texture: &dyn lawn_compositor::render::texture::Texture) {
        self.renderer.clear(Color::default());
        self.renderer
            .draw_texture(texture, Rect::new(0, 0, 2, 2), 1.);
    }
    fn pixel(&self, x: i32, y: i32) -> [u8; 4] {
        let mut pixel = [0; 4];
        let gl = self.context.gl().unwrap();
        unsafe {
            gl.read_pixels(
                x,
                1 - y,
                1,
                1,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut pixel)),
            );
        }
        pixel
    }
}
#[test]
fn panel_cpu_partial_damage_reuses_real_texture_and_ignores_pixels_outside_damage() {
    let mut draw = Draw::new();
    let mut host = Host::new();
    let mut panel = PanelTexture::default();
    let first = panel
        .shared_texture(&mut draw.renderer, &mut host, true)
        .unwrap();
    assert_eq!(panel.last_damage().bounding_rect(), Rect::new(0, 0, 2, 2));
    let mut next = [0, 255, 0, 255].repeat(4);
    next[0..4].copy_from_slice(&[0, 0, 255, 255]);
    host.pixels(
        next,
        UiRect {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
        },
    );
    let second = panel
        .shared_texture(&mut draw.renderer, &mut host, true)
        .unwrap();
    assert!(Rc::ptr_eq(&first, &second));
    assert_eq!(panel.last_damage().bounding_rect(), Rect::new(0, 0, 1, 1));
    draw.draw(second.as_ref());
    assert_eq!(draw.pixel(0, 0), [0, 0, 255, 255]);
    assert_eq!(draw.pixel(1, 1), [255, 0, 0, 255]);
    let third = panel
        .shared_texture(&mut draw.renderer, &mut host, false)
        .unwrap();
    assert!(Rc::ptr_eq(&second, &third));
    assert!(panel.last_damage().is_empty());
    assert_eq!(host.cpu_calls, 2);
}
#[test]
fn panel_gpu_transport_switch_and_cpu_image_behind_require_whole_update() {
    let mut draw = Draw::new();
    let mut host = Host::new();
    let mut panel = PanelTexture::default();
    let cpu = panel
        .shared_texture(&mut draw.renderer, &mut host, true)
        .unwrap();
    host.gpu = true;
    host.available = true;
    let gpu = panel
        .shared_texture(&mut draw.renderer, &mut host, true)
        .unwrap();
    assert!(!Rc::ptr_eq(&cpu, &gpu));
    assert!(panel.last_frame_on_gpu());
    assert_eq!(host.keeps, [false]);
    assert_eq!(panel.last_damage().bounding_rect(), Rect::new(0, 0, 2, 2));
    let same = panel
        .shared_texture(&mut draw.renderer, &mut host, false)
        .unwrap();
    assert!(Rc::ptr_eq(&gpu, &same));
    assert_eq!(host.gpu_calls, 1);
    host.pixels(
        [0, 255, 0, 255].repeat(4),
        UiRect {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
        },
    );
    let gpu2 = panel
        .shared_texture(&mut draw.renderer, &mut host, true)
        .unwrap();
    assert!(Rc::ptr_eq(&gpu, &gpu2));
    assert_eq!(host.keeps, [false, true]);
    assert_eq!(panel.last_damage().bounding_rect(), Rect::new(0, 0, 1, 1));
    host.available = false;
    let recovered = panel
        .shared_texture(&mut draw.renderer, &mut host, true)
        .unwrap();
    assert!(!panel.last_frame_on_gpu());
    assert_eq!(panel.last_damage().bounding_rect(), Rect::new(0, 0, 2, 2));
    draw.draw(recovered.as_ref());
    assert_eq!(draw.pixel(0, 0), [0, 255, 0, 255]);
    assert_eq!(draw.pixel(1, 1), [0, 255, 0, 255]);
    panel.release_render_resources(&mut host);
    assert_eq!(host.release, 1);
}

#[test]
fn panel_production_commits_native_shell_buffer_and_retains_damage() {
    use lawn_compositor::{
        compositor::fence_watch::SurfaceDispatcher,
        core::main_loop::MainLoop,
        input::seat::Seat,
        scene::scene::Scene,
        shell::shell_window_surface::ShellWindowSurface,
        wm::{types::WindowRole, window_manager::WindowManager},
    };
    use lawn_toolkit::ui::theme::Theme;

    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    scene.set_size(Size::new(2, 2));
    let dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let manager = WindowManager::new(
        dispatcher.clone(),
        main.event_loop().clone(),
        Some(Seat::new()),
    );
    let mut draw = Draw::new();
    let mut host = Host::new();
    let mut panel = PanelTexture::default();
    dispatcher
        .mutate(|t| {
            manager.set_output_bounds(t, Rect::new(0, 0, 2, 2));
            let mut shell =
                ShellWindowSurface::new(t, dispatcher.clone(), manager.clone(), 1, WindowRole::Osd)
                    .unwrap();
            shell.set_geometry(t, Rect::new(0, 0, 2, 2));
            shell.show(t);
            let id = shell.surface();
            let first = t.surface(id).unwrap().buffer().unwrap();
            assert!(first.shared_texture().is_none());
            assert!(shell.produce_panel_frame(
                t,
                &mut draw.renderer,
                &mut panel,
                &mut host,
                &Theme::light(),
                50,
            ));
            let attached = t.surface(id).unwrap().buffer().unwrap();
            assert!(Rc::ptr_eq(&first, &attached));
            let texture = attached.shared_texture().unwrap();
            assert!(t.update_surface_texture(id, &mut draw.renderer));
            draw.draw(texture.as_ref());
            assert_eq!(draw.pixel(1, 1), [255, 0, 0, 255]);
            host.pixels(
                [0, 0, 255, 255].repeat(4),
                UiRect {
                    x: 0,
                    y: 0,
                    width: 1,
                    height: 1,
                },
            );
            assert!(shell.produce_panel_frame(
                t,
                &mut draw.renderer,
                &mut panel,
                &mut host,
                &Theme::light(),
                75,
            ));
            let second = t.surface(id).unwrap().buffer().unwrap();
            assert!(Rc::ptr_eq(&attached, &second));
            assert!(Rc::ptr_eq(&texture, &second.shared_texture().unwrap()));
            assert!(t.update_surface_texture(id, &mut draw.renderer));
            draw.draw(texture.as_ref());
            assert_eq!(draw.pixel(0, 0), [0, 0, 255, 255]);
            assert_eq!(draw.pixel(1, 1), [255, 0, 0, 255]);
            shell.hide(t);
            assert!(!shell.produce_panel_frame(
                t,
                &mut draw.renderer,
                &mut panel,
                &mut host,
                &Theme::light(),
                100,
            ));
            assert!(t.surface(id).unwrap().buffer().is_none());
            assert_eq!(host.cpu_calls, 2);
        })
        .unwrap();
}

#[test]
fn native_panel_scheduler_batches_all_windows_and_render_induced_changes() {
    use lawn_compositor::{
        backend::drm::scene_output_host::SceneDrawCallbacks,
        compositor::fence_watch::SurfaceDispatcher,
        core::main_loop::MainLoop,
        input::seat::Seat,
        scene::scene::Scene,
        shell::{
            panel_runtime::{BatchHooks, ShellPanelRuntime},
            shell_window_surface::ShellWindowSurface,
            window_renderer::ShellWindowId,
        },
        wm::{types::WindowRole, window_manager::WindowManager},
    };
    use lawn_toolkit::ui::theme::Theme;
    use std::cell::Cell;
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    scene.set_size(Size::new(10, 2));
    let dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let manager = WindowManager::new(
        dispatcher.clone(),
        main.event_loop().clone(),
        Some(Seat::new()),
    );
    let mut draw = Draw::new();
    let starts = Rc::new(Cell::new(0));
    let ends = Rc::new(Cell::new(0));
    let runtime = ShellPanelRuntime::new(
        dispatcher.clone(),
        Rc::new(Theme::light),
        BatchHooks {
            begin: Rc::new({
                let n = starts.clone();
                move || n.set(n.get() + 1)
            }),
            end: Rc::new({
                let n = ends.clone();
                move || n.set(n.get() + 1)
            }),
        },
    );
    let mut callbacks = SceneDrawCallbacks::default();
    runtime.attach_callbacks(&mut callbacks);
    let ids = [ShellWindowId::new(1), ShellWindowId::new(2)];
    let windows = dispatcher
        .mutate(|t| {
            manager.set_output_bounds(t, Rect::new(0, 0, 10, 2));
            let make = |t: &mut _, id, x| {
                let mut window = ShellWindowSurface::new(
                    t,
                    dispatcher.clone(),
                    manager.clone(),
                    id,
                    WindowRole::Osd,
                )
                .unwrap();
                window.set_geometry(t, Rect::new(x, 0, 2, 2));
                window.show(t);
                Rc::new(RefCell::new(window))
            };
            [make(t, 1, 0), make(t, 2, 5)]
        })
        .unwrap();
    let mut first = Host::new();
    let weak = Rc::downgrade(&runtime);
    first.render_hook = Some(Box::new(move || {
        if let Some(runtime) = weak.upgrade() {
            runtime.request(ids[1]);
        }
    }));
    let mut second = Host::new();
    second.frame.pixels = Some([0, 0, 255, 255].repeat(4));
    assert!(runtime.register(ids[0], &windows[0], Box::new(first)));
    assert!(runtime.register(ids[1], &windows[1], Box::new(second)));
    runtime.request(ids[0]);
    runtime.request(ids[0]);
    assert!(callbacks.producer_pending.as_ref().unwrap()(Rect::new(
        0, 0, 2, 2
    )));
    assert!(!callbacks.producer_pending.as_ref().unwrap()(Rect::new(
        5, 0, 2, 2
    )));
    dispatcher
        .mutate(|t| {
            callbacks.produce_content.as_ref().unwrap()(t, &mut draw.renderer);
            for (index, window) in windows.iter().enumerate() {
                let id = window.borrow().surface();
                let buffer = t.surface(id).unwrap().buffer().unwrap();
                let texture = buffer.shared_texture().unwrap();
                assert!(t.update_surface_texture(id, &mut draw.renderer));
                draw.draw(texture.as_ref());
                assert_eq!(
                    draw.pixel(1, 1),
                    if index == 0 {
                        [255, 0, 0, 255]
                    } else {
                        [0, 0, 255, 255]
                    }
                );
            }
        })
        .unwrap();
    assert_eq!((starts.get(), ends.get()), (1, 1));
    assert!(!callbacks.producer_pending.as_ref().unwrap()(Rect::new(
        0, 0, 10, 2
    )));
    runtime.unregister(ids[1]);
    runtime.request(ids[1]);
    assert!(!callbacks.producer_pending.as_ref().unwrap()(Rect::new(
        0, 0, 10, 2
    )));
}
