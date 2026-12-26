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
    // These texture witnesses draw into a 2x2 pbuffer. Supply the actual
    // logical output viewport to the producer, then restore the local pixel
    // sampling context (the production OutputFrameBinding supplies it).
    fn produce_in_viewport<T>(
        &mut self,
        viewport: Rect,
        produce: impl FnOnce(&mut EglRenderer) -> T,
    ) -> T {
        let previous = self.renderer.state().output_context().clone();
        let mut context = previous.clone();
        context.logical_viewport = viewport;
        self.renderer.set_output_context(context);
        let result = produce(&mut self.renderer);
        self.renderer.set_output_context(previous);
        result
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
fn toolkit_theme_commits_with_produced_shell_texture_not_before() {
    use lawn_compositor::{
        compositor::{
            fence_watch::SurfaceDispatcher,
            sub_surface::{SurfaceHierarchy, SurfaceId},
            surface_observer::SurfaceObserver,
        },
        core::main_loop::MainLoop,
        input::seat::Seat,
        scene::scene::Scene,
        shell::{shell_data::popup_glass, shell_window_surface::ShellWindowSurface},
        wm::{types::WindowRole, window_manager::WindowManager},
    };
    use lawn_toolkit::ui::{embedded_host::NoHost, geometry::RectF, theme::Theme};
    use std::cell::Cell;

    #[derive(Default)]
    struct Commits(Cell<usize>);
    impl SurfaceObserver for Commits {
        fn on_surface_destroying(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {}
        fn on_surface_commit(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {
            self.0.set(self.0.get() + 1);
        }
    }

    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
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
        .mutate(|tree| {
            manager.set_output_bounds(tree, Rect::new(0, 0, 2, 2));
            let mut shell = ShellWindowSurface::new(
                tree,
                dispatcher.clone(),
                manager.clone(),
                1,
                WindowRole::Picker,
            )
            .unwrap();
            shell.set_geometry(tree, Rect::new(0, 0, 2, 2));
            shell.embedded_window().borrow_mut().set_blur(
                &mut NoHost,
                RectF {
                    x: 0.,
                    y: 0.,
                    width: 2.,
                    height: 2.,
                },
                1.,
            );
            shell.sync_toolkit_blur(tree, &Theme::light());
            shell.show(tree);
            let id = shell.surface();
            let commits = Rc::new(Commits::default());
            let observer: Rc<dyn SurfaceObserver> = commits.clone();
            tree.add_surface_observer(id, &observer).unwrap();
            let light = popup_glass(1., 1., 1., 0.6);
            let dark = popup_glass(0.17, 0.17, 0.19, 0.6);
            assert_eq!(tree.surface(id).unwrap().glass(), &light);

            // Changing theme during frameStarting sets pending blur. With no
            // frame returned, neither the new material nor a commit is visible.
            let pixels = host.frame.pixels.take();
            assert!(!shell.produce_panel_frame(
                tree,
                &mut draw.renderer,
                &mut panel,
                &mut host,
                &Theme::dark(),
                10,
            ));
            let s = tree.surface(id).unwrap();
            assert_eq!(commits.0.get(), 0);
            assert_eq!(s.pending_glass(), &dark);
            assert_eq!(s.glass(), &light);
            assert!(s.buffer().unwrap().shared_texture().is_none());

            // The same pending material and the first real texture appear in
            // one commit. A later out-of-frame change still commits normally.
            host.frame.pixels = pixels;
            assert!(shell.produce_panel_frame(
                tree,
                &mut draw.renderer,
                &mut panel,
                &mut host,
                &Theme::dark(),
                20,
            ));
            assert_eq!(commits.0.get(), 1);
            assert_eq!(tree.surface(id).unwrap().glass(), &dark);
            let texture = tree
                .surface(id)
                .unwrap()
                .buffer()
                .unwrap()
                .shared_texture()
                .unwrap();
            draw.draw(texture.as_ref());
            assert_eq!(draw.pixel(1, 1), [255, 0, 0, 255]);
            shell.sync_toolkit_blur(tree, &Theme::light());
            assert_eq!(commits.0.get(), 2);
            assert_eq!(tree.surface(id).unwrap().glass(), &light);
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
    // Both were shown before attaching the real producers. Source show
    // requires their first pass regardless of the Toolkit request latch.
    dispatcher
        .mutate(|t| {
            draw.produce_in_viewport(Rect::new(0, 0, 10, 2), |renderer| {
                callbacks.produce_content.as_ref().unwrap()(t, renderer)
            })
        })
        .unwrap();
    assert_eq!((starts.get(), ends.get()), (1, 1));
    assert!(!callbacks.producer_pending.as_ref().unwrap()(Rect::new(
        0, 0, 10, 2
    )));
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
            draw.produce_in_viewport(Rect::new(0, 0, 10, 2), |renderer| {
                callbacks.produce_content.as_ref().unwrap()(t, renderer)
            });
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
    assert_eq!((starts.get(), ends.get()), (2, 2));
    assert!(!callbacks.producer_pending.as_ref().unwrap()(Rect::new(
        0, 0, 10, 2
    )));
    runtime.unregister(ids[1]);
    runtime.request(ids[1]);
    assert!(!callbacks.producer_pending.as_ref().unwrap()(Rect::new(
        0, 0, 10, 2
    )));
}

/// Drive the real retained Toolkit frame lifecycle for the exact existing
/// embedded window. Known fixture pixels are submitted through its native
/// Frame API and sampled with the real Mesa renderer, not a fake scene node.
struct EmbeddedFixtureBackend {
    embedded: Rc<RefCell<lawn_toolkit::ui::embedded_window::EmbeddedWindow>>,
    frame: Frame,
    color: Rc<std::cell::Cell<[u8; 4]>>,
    renders: Rc<std::cell::Cell<usize>>,
    releases: Rc<std::cell::Cell<usize>>,
    hook: Option<Box<dyn FnMut()>>,
}
impl PanelFrameBackend for EmbeddedFixtureBackend {
    fn gpu_allowed(&self) -> bool {
        false
    }
    fn begin_frame(&mut self, _: u64) {}
    fn pixel_size(&self) -> Size {
        let w = self.embedded.borrow();
        Size::new(w.pixel_width(), w.pixel_height())
    }
    fn render_cpu(&mut self, time: u64) -> Option<(&Frame, f64)> {
        let mut w = self.embedded.borrow_mut();
        if !w.begin_render(time, |_| {}) {
            return None;
        }
        self.renders.set(self.renders.get() + 1);
        let width = w.pixel_width();
        let height = w.pixel_height();
        let scale = w.scale();
        let frame = w
            .finish_render(
                Some(self.color.get().repeat((width * height) as usize)),
                (width * 4) as usize,
                vec![UiRect {
                    x: 0,
                    y: 0,
                    width,
                    height,
                }],
            )
            .unwrap();
        self.frame = Frame {
            pixels: frame.pixels.clone(),
            width: frame.width,
            height: frame.height,
            stride: frame.stride,
            damage: frame.damage.clone(),
        };
        drop(w);
        if let Some(hook) = &mut self.hook {
            hook();
        }
        Some((&self.frame, scale))
    }
    fn current_gpu(&mut self, _: &Rc<EglContext>) -> bool {
        false
    }
    fn open_batch(&mut self) {}
    fn close_batch(&mut self) {}
    fn render_gpu(&mut self, _: &GlTexture, _: bool, _: u64) -> Option<&Frame> {
        None
    }
    fn release_gpu_resources(&mut self) {
        self.releases.set(self.releases.get() + 1);
    }
}

#[test]
fn actual_embedded_panel_early_latch_hide_remap_and_retirement() {
    use lawn_compositor::{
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
    scene.set_size(Size::new(2, 2));
    let dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let manager = WindowManager::new(
        dispatcher.clone(),
        main.event_loop().clone(),
        Some(Seat::new()),
    );
    let make_runtime = |dispatcher| {
        ShellPanelRuntime::new(
            dispatcher,
            Rc::new(Theme::light),
            BatchHooks {
                begin: Rc::new(|| {}),
                end: Rc::new(|| {}),
            },
        )
    };
    let runtime = make_runtime(dispatcher.clone());
    let mut draw = Draw::new();
    let viewport = Rect::new(0, 0, 2, 2);
    let id = ShellWindowId::new(41);
    let shell = dispatcher
        .mutate(|tree| {
            manager.set_output_bounds(tree, viewport);
            let mut shell = ShellWindowSurface::new(
                tree,
                dispatcher.clone(),
                manager.clone(),
                id.get(),
                WindowRole::Osd,
            )
            .unwrap();
            shell.set_geometry(tree, viewport);
            shell.embedded_window().borrow_mut().set_has_content(true);
            Rc::new(RefCell::new(shell))
        })
        .unwrap();
    let surface = shell.borrow().surface();
    let embedded = shell.borrow().embedded_window().clone();
    assert!(
        embedded.borrow().needs_render(),
        "latch set before registration"
    );
    let render_count = Rc::new(Cell::new(0));
    let release_count = Rc::new(Cell::new(0));
    let color = Rc::new(Cell::new([255, 0, 0, 255]));
    let make_backend = || EmbeddedFixtureBackend {
        embedded: embedded.clone(),
        frame: Frame::default(),
        color: color.clone(),
        renders: render_count.clone(),
        releases: release_count.clone(),
        hook: None,
    };
    let wrong = make_runtime(SurfaceDispatcher::new(main.event_loop().clone()));
    assert!(!wrong.register(id, &shell, Box::new(make_backend())));
    assert!(runtime.register(id, &shell, Box::new(make_backend())));
    assert!(!runtime.register(ShellWindowId::new(42), &shell, Box::new(make_backend())));
    let duplicate = make_runtime(dispatcher.clone());
    assert!(!duplicate.register(id, &shell, Box::new(make_backend())));
    assert_eq!(
        release_count.get(),
        0,
        "unadmitted backend cannot release live resources"
    );
    assert!(!runtime.has_pending_content(viewport));

    assert!(Rc::ptr_eq(shell.borrow().embedded_window(), &embedded));
    let mut paint = |expected: [u8; 4]| {
        dispatcher
            .mutate(|tree| {
                runtime.produce_content(tree, &mut draw.renderer);
                let texture = tree
                    .surface(surface)
                    .unwrap()
                    .buffer()
                    .unwrap()
                    .shared_texture()
                    .unwrap();
                draw.draw(texture.as_ref());
                assert_eq!(draw.pixel(1, 1), expected);
            })
            .unwrap();
    };
    dispatcher
        .mutate(|tree| shell.borrow_mut().show(tree))
        .unwrap();
    assert!(
        runtime.has_pending_content(viewport),
        "show wakes prelatched content"
    );
    paint([255, 0, 0, 255]);
    assert_eq!(render_count.get(), 1);
    assert!(!embedded.borrow().needs_render());

    // Cancel an actual pending render before the output pass, then invalidate
    // while hidden; its Toolkit latch may never have been consumed.
    embedded.borrow_mut().invalidate();
    assert!(runtime.has_pending_content(viewport));
    dispatcher
        .mutate(|tree| shell.borrow_mut().hide(tree))
        .unwrap();
    embedded.borrow_mut().invalidate_full();
    assert!(embedded.borrow().needs_render());
    assert!(!runtime.has_pending_content(viewport));
    dispatcher.read(|tree| assert!(tree.surface(surface).unwrap().buffer().is_none()));

    color.set([0, 0, 255, 255]);
    dispatcher
        .mutate(|tree| shell.borrow_mut().show(tree))
        .unwrap();
    assert!(
        runtime.has_pending_content(viewport),
        "remap wakes hidden latch"
    );
    paint([0, 0, 255, 255]);
    assert_eq!(render_count.get(), 2);
    runtime.unregister(id);
    assert_eq!(release_count.get(), 1);

    // Re-register the same exact window. Its clean Toolkit frame still
    // needs the newly attached host backend; cancel during actual rendering
    // before its old texture can be committed.
    let mut backend = make_backend();
    let weak = Rc::downgrade(&runtime);
    backend.hook = Some(Box::new(move || {
        weak.upgrade().unwrap().unregister(id);
    }));
    color.set([0, 255, 0, 255]);
    assert!(runtime.register(id, &shell, Box::new(backend)));
    assert!(runtime.has_pending_content(viewport));
    // Old attached blue texture must survive retirement; newly generated
    // green pixels must never be attached by the cancelled registration.
    paint([0, 0, 255, 255]);
    assert_eq!(render_count.get(), 3);
    assert_eq!(release_count.get(), 2);
    assert!(!runtime.has_pending_content(viewport));

    assert!(runtime.register(id, &shell, Box::new(make_backend())));
    paint([0, 255, 0, 255]);
    assert_eq!(render_count.get(), 4);
    embedded.borrow_mut().invalidate();
    drop(shell);
    assert_eq!(
        release_count.get(),
        3,
        "source retire releases exact backend"
    );
    assert!(!runtime.has_pending_content(viewport));
    // Reset Toolkit's existing render-request latch to prove a fresh
    // invalidation actually reaches the retired weak callback.
    assert!(embedded.borrow_mut().begin_render(1, |_| {}));
    embedded.borrow_mut().invalidate();
    assert!(
        !runtime.has_pending_content(viewport),
        "retired callback is inert"
    );
    dispatcher.read(|tree| assert!(tree.surface(surface).is_none()));
}

/// A native output's producer callback is the same source WindowRenderer
/// pass on Vulkan and EGL. Use actual Toolkit windows and their retained
/// Frame API with the real opt-in Vulkan offscreen renderer; no DRM device
/// or synthetic renderer is needed.
#[cfg(feature = "vulkan")]
#[test]
fn actual_vulkan_native_panel_callbacks_share_source_pass_and_textures() {
    use lawn_compositor::{
        backend::drm::scene_output_host::SceneDrawCallbacks,
        compositor::fence_watch::SurfaceDispatcher,
        core::main_loop::MainLoop,
        input::seat::Seat,
        render::{
            vulkan_device::VulkanDevice, vulkan_image::VulkanTarget,
            vulkan_renderer::VulkanRenderer,
        },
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

    let size = Size::new(10, 2);
    let viewport = Rect::from(size);
    let bounds = [Rect::new(0, 0, 2, 2), Rect::new(5, 0, 2, 2)];
    let ids = [ShellWindowId::new(1), ShellWindowId::new(2)];
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    scene.set_size(size);
    let dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let manager = WindowManager::new(
        dispatcher.clone(),
        main.event_loop().clone(),
        Some(Seat::new()),
    );
    let starts = Rc::new(Cell::new(0));
    let ends = Rc::new(Cell::new(0));
    let runtime = ShellPanelRuntime::new(
        dispatcher.clone(),
        Rc::new(Theme::light),
        BatchHooks {
            begin: Rc::new({
                let starts = starts.clone();
                move || starts.set(starts.get() + 1)
            }),
            end: Rc::new({
                let ends = ends.clone();
                move || ends.set(ends.get() + 1)
            }),
        },
    );
    // Two mirror destinations share one logical viewport/renderer owner.
    let mut first_output = SceneDrawCallbacks::<VulkanRenderer>::default();
    let mut second_output = SceneDrawCallbacks::<VulkanRenderer>::default();
    runtime.attach_callbacks(&mut first_output);
    runtime.attach_callbacks(&mut second_output);
    let device = VulkanDevice::open_offscreen().expect("real Vulkan 1.3 ICD");
    let target = VulkanTarget::new(&device, size).unwrap();
    let mut renderer = VulkanRenderer::new(device).unwrap();
    renderer.set_output_context(OutputRenderContext {
        logical_viewport: viewport,
        native_content_rect: viewport,
        native_target_size: size,
        ..Default::default()
    });
    let windows = dispatcher
        .mutate(|tree| {
            manager.set_output_bounds(tree, viewport);
            [0, 1].map(|i| {
                let mut window = ShellWindowSurface::new(
                    tree,
                    dispatcher.clone(),
                    manager.clone(),
                    ids[i].get(),
                    WindowRole::Osd,
                )
                .unwrap();
                window.set_geometry(tree, bounds[i]);
                window.embedded_window().borrow_mut().set_has_content(true);
                window.show(tree);
                Rc::new(RefCell::new(window))
            })
        })
        .unwrap();
    let surfaces = windows.each_ref().map(|window| window.borrow().surface());
    let colors = [
        Rc::new(Cell::new([255, 0, 0, 255])),
        Rc::new(Cell::new([0, 0, 255, 255])),
    ];
    let renders = [Rc::new(Cell::new(0)), Rc::new(Cell::new(0))];
    let releases = [Rc::new(Cell::new(0)), Rc::new(Cell::new(0))];
    for i in 0..2 {
        assert!(runtime.register(
            ids[i],
            &windows[i],
            Box::new(EmbeddedFixtureBackend {
                embedded: windows[i].borrow().embedded_window().clone(),
                frame: Frame::default(),
                color: colors[i].clone(),
                renders: renders[i].clone(),
                releases: releases[i].clone(),
                hook: None,
            })
        ));
    }
    let pending_first = first_output.producer_pending.as_ref().unwrap();
    let pending_second = second_output.producer_pending.as_ref().unwrap();
    assert!(pending_first(bounds[0]));
    assert!(pending_second(bounds[1]));

    let mut paint = |callbacks: &SceneDrawCallbacks<VulkanRenderer>, first_frame: bool| {
        assert!(renderer.begin_frame(target.clone()));
        renderer.state_mut().frame_time = if first_frame { 1. } else { 2. };
        renderer.clear(Color {
            r: 0.,
            g: 0.,
            b: 0.,
            a: 1.,
        });
        let textures = dispatcher
            .mutate(|tree| {
                callbacks.produce_content.as_ref().unwrap()(tree, &mut renderer);
                [0, 1].map(|i| {
                    let buffer = tree.surface(surfaces[i]).unwrap().buffer().unwrap();
                    let texture = buffer.shared_texture().unwrap();
                    // Install the real producer texture through the source
                    // Surface's update path. The untouched second window
                    // keeps its existing scene texture on the refresh.
                    assert_eq!(
                        tree.update_surface_texture(surfaces[i], &mut renderer),
                        first_frame || i == 0
                    );
                    assert!(renderer.can_reuse_texture(texture.as_ref()));
                    renderer.draw_texture(texture.as_ref(), bounds[i], 1.);
                    (buffer, texture)
                })
            })
            .unwrap();
        let image = renderer.finish_frame_readback().unwrap();
        assert_eq!(
            image.pixel(1, 1),
            if first_frame { 0xffff0000 } else { 0xff00ff00 }
        );
        assert_eq!(image.pixel(6, 1), 0xff0000ff);
        assert_eq!(image.pixel(3, 1), 0xff000000);
        textures
    };

    // The first mirror destination asks for the shared logical viewport;
    // both source windows intersect it and are produced in one batch.
    let initial = paint(&first_output, true);
    assert_eq!((starts.get(), ends.get()), (1, 1));
    assert_eq!((renders[0].get(), renders[1].get()), (1, 1));
    assert!(!pending_second(viewport));

    // The other mirror destination can service this same logical viewport.
    // A new frame refreshes native pixel storage without replacing the panel buffer or
    // texture wrapper, and does not re-render the unaffected window.
    colors[0].set([0, 255, 0, 255]);
    windows[0]
        .borrow()
        .embedded_window()
        .borrow_mut()
        .invalidate_full();
    assert!(pending_first(bounds[0]));
    assert!(!pending_second(bounds[1]));
    let refreshed = paint(&second_output, false);
    assert_eq!((starts.get(), ends.get()), (2, 2));
    assert_eq!((renders[0].get(), renders[1].get()), (2, 1));
    for i in 0..2 {
        assert!(Rc::ptr_eq(&initial[i].0, &refreshed[i].0));
        assert!(Rc::ptr_eq(&initial[i].1, &refreshed[i].1));
    }
    assert!(!pending_first(viewport));
    drop(paint);

    // Now select disjoint logical output viewports on the exact same
    // native Vulkan renderer. The first output must not execute the other
    // producer, and the second still uses its original shared texture.
    let left = Rect::new(0, 0, 5, 2);
    let right = Rect::new(5, 0, 5, 2);
    colors[0].set([255, 0, 255, 255]);
    colors[1].set([255, 255, 0, 255]);
    for window in &windows {
        window
            .borrow()
            .embedded_window()
            .borrow_mut()
            .invalidate_full();
    }
    assert!(pending_first(left) && pending_second(right));
    let mut local = |callbacks: &SceneDrawCallbacks<VulkanRenderer>, viewport: Rect, time: f64| {
        renderer.set_output_context(OutputRenderContext {
            logical_viewport: viewport,
            native_content_rect: Rect::from(size),
            native_target_size: size,
            ..Default::default()
        });
        assert!(renderer.begin_frame(target.clone()));
        renderer.state_mut().frame_time = time;
        renderer.clear(Color::default());
        dispatcher
            .mutate(|tree| callbacks.produce_content.as_ref().unwrap()(tree, &mut renderer))
            .unwrap();
        renderer.finish_frame_readback().unwrap();
    };
    local(&first_output, left, 3.);
    assert_eq!((renders[0].get(), renders[1].get()), (3, 1));
    assert!(!pending_first(left) && pending_second(right));
    local(&first_output, left, 4.);
    assert_eq!((starts.get(), ends.get()), (3, 3));
    local(&second_output, right, 5.);
    assert_eq!((renders[0].get(), renders[1].get()), (3, 2));
    assert_eq!((starts.get(), ends.get()), (4, 4));
    assert!(!pending_first(left) && !pending_second(right));
    drop(local);
    renderer.set_output_context(OutputRenderContext {
        logical_viewport: viewport,
        native_content_rect: viewport,
        native_target_size: size,
        ..Default::default()
    });
    assert!(renderer.begin_frame(target.clone()));
    renderer.clear(Color::default());
    dispatcher
        .mutate(|tree| {
            for i in 0..2 {
                let buffer = tree.surface(surfaces[i]).unwrap().buffer().unwrap();
                let texture = buffer.shared_texture().unwrap();
                assert!(Rc::ptr_eq(&initial[i].0, &buffer));
                assert!(Rc::ptr_eq(&initial[i].1, &texture));
                assert!(tree.update_surface_texture(surfaces[i], &mut renderer));
                renderer.draw_texture(texture.as_ref(), bounds[i], 1.);
            }
        })
        .unwrap();
    let image = renderer.finish_frame_readback().unwrap();
    assert_eq!(image.pixel(1, 1), 0xffff00ff);
    assert_eq!(image.pixel(6, 1), 0xffffff00);
    drop(windows);
    assert_eq!((releases[0].get(), releases[1].get()), (1, 1));
    dispatcher.read(|tree| {
        assert!(surfaces.iter().all(|&id| tree.surface(id).is_none()));
    });
    drop(runtime);
    assert!(!pending_second(viewport), "weak output callback retired");
}

#[test]
fn actual_source_panel_demand_follows_real_output_geometry_scale_and_hide() {
    use lawn_compositor::{
        backend::{
            drm::scene_output_host::SceneDrawCallbacks, headless::headless_backend::HeadlessBackend,
        },
        compositor::{fence_watch::SurfaceDispatcher, output::Output, output_scale::OutputScale},
        core::main_loop::MainLoop,
        display::{display_manager::DisplayManager, display_runtime::initialize_virtual},
        input::{input_manager::InputManager, seat::Seat},
        scene::scene::Scene,
        shell::{
            panel_runtime::{BatchHooks, ShellPanelRuntime},
            shell_window_surface::ShellWindowSurface,
            window_renderer::ShellWindowId,
        },
        wm::{types::WindowRole, window_manager::WindowManager},
    };
    use lawn_toolkit::{base::geometry::Point, ui::theme::Theme};
    use std::cell::Cell;

    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    scene.set_size(Size::new(3200, 1080));
    let dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let seat = Seat::new();
    let input = InputManager::new(seat.clone(), dispatcher.clone(), main.event_loop().clone());
    let manager = WindowManager::new(dispatcher.clone(), main.event_loop().clone(), Some(seat));
    let display = Rc::new(DisplayManager::default());
    let backend = HeadlessBackend::new(dispatcher.clone(), main.event_loop(), 2);
    let mut first = Output::default();
    let additional = backend.create_outputs(&mut first);
    let mut models = vec![first];
    models.extend(additional);
    models[1].position = Point::new(1920, 0);
    models[1].scale = OutputScale::from_numerator(180).unwrap();
    dispatcher
        .mutate(|tree| {
            manager.set_display_manager(tree, Some(&display));
            assert!(initialize_virtual(
                &display,
                &mut models,
                "producer-local",
                &[],
                tree,
                &input
            ));
        })
        .unwrap();
    let left = models[0].logical_bounds();
    let right = models[1].logical_bounds();
    assert_eq!(left, Rect::new(0, 0, 1920, 1080));
    assert_eq!(right, Rect::new(1920, 0, 1280, 720));
    let ids = [ShellWindowId::new(101), ShellWindowId::new(102)];
    let color = [
        Rc::new(Cell::new([255, 0, 0, 255])),
        Rc::new(Cell::new([0, 0, 255, 255])),
    ];
    let renders = [Rc::new(Cell::new(0)), Rc::new(Cell::new(0))];
    let releases = [Rc::new(Cell::new(0)), Rc::new(Cell::new(0))];
    let windows = dispatcher
        .mutate(|tree| {
            [0, 1].map(|i| {
                let mut window = ShellWindowSurface::new(
                    tree,
                    dispatcher.clone(),
                    manager.clone(),
                    ids[i].get(),
                    WindowRole::Osd,
                )
                .unwrap();
                let viewport = [left, right][i];
                window.set_geometry(tree, Rect::new(viewport.x() + 10, 10, 2, 2));
                window.embedded_window().borrow_mut().set_has_content(true);
                window.show(tree);
                Rc::new(RefCell::new(window))
            })
        })
        .unwrap();
    assert_eq!(windows[0].borrow().embedded_window().borrow().scale(), 1.);
    assert_eq!(windows[1].borrow().embedded_window().borrow().scale(), 1.5);
    let surfaces = windows.each_ref().map(|window| window.borrow().surface());
    let repaints = Rc::new(Cell::new(0));
    let _repaint = dispatcher.read(|tree| {
        tree.repaint_needed.connect({
            let count = repaints.clone();
            move |_| count.set(count.get() + 1)
        })
    });
    let batches = Rc::new(Cell::new(0));
    let runtime = ShellPanelRuntime::new(
        dispatcher.clone(),
        Rc::new(Theme::light),
        BatchHooks {
            begin: Rc::new({
                let count = batches.clone();
                move || count.set(count.get() + 1)
            }),
            end: Rc::new(|| {}),
        },
    );
    let mut callbacks = SceneDrawCallbacks::default();
    runtime.attach_callbacks(&mut callbacks);
    for i in 0..2 {
        assert!(runtime.register(
            ids[i],
            &windows[i],
            Box::new(EmbeddedFixtureBackend {
                embedded: windows[i].borrow().embedded_window().clone(),
                frame: Frame::default(),
                color: color[i].clone(),
                renders: renders[i].clone(),
                releases: releases[i].clone(),
                hook: None,
            })
        ));
    }
    assert_eq!(
        repaints.get(),
        2,
        "one wake per newly pending actual producer"
    );
    for _ in 0..16 {
        runtime.request(ids[0]);
        runtime.request(ids[1]);
    }
    assert_eq!(
        repaints.get(),
        2,
        "duplicate pending work is not another wake"
    );
    let pending = callbacks.producer_pending.as_ref().unwrap();
    let mut draw = Draw::new();
    let time = Cell::new(1u64);
    let paint = |draw: &mut Draw, viewport: Rect| {
        dispatcher
            .mutate(|tree| {
                draw.renderer.state_mut().frame_time = time.get() as f64;
                time.set(time.get() + 1);
                draw.produce_in_viewport(viewport, |renderer| {
                    callbacks.produce_content.as_ref().unwrap()(tree, renderer)
                });
            })
            .unwrap();
    };
    let sample = |draw: &mut Draw, index, expected, pixels| {
        let texture = dispatcher.read(|tree| {
            tree.surface(surfaces[index])
                .unwrap()
                .buffer()
                .unwrap()
                .shared_texture()
                .unwrap()
        });
        assert_eq!(texture.size(), pixels);
        draw.draw(texture.as_ref());
        assert_eq!(draw.pixel(1, 1), expected);
    };
    assert!(pending(left) && pending(right));
    paint(&mut draw, left);
    assert_eq!([renders[0].get(), renders[1].get()], [1, 0]);
    assert_eq!(batches.get(), 1);
    assert!(!pending(left) && pending(right));
    sample(&mut draw, 0, [255, 0, 0, 255], Size::new(2, 2));
    paint(&mut draw, left);
    assert_eq!(batches.get(), 1);
    paint(&mut draw, right);
    assert_eq!([renders[0].get(), renders[1].get()], [1, 1]);
    sample(&mut draw, 1, [0, 0, 255, 255], Size::new(3, 3));

    // A pending producer follows the actual source window to the other
    // output, including its real fractional pixel-scale change, while the
    // outer wrapper is mutably borrowed during placement.
    color[0].set([0, 255, 0, 255]);
    windows[0]
        .borrow()
        .embedded_window()
        .borrow_mut()
        .invalidate_full();
    assert!(pending(left) && !pending(right));
    dispatcher
        .mutate(|tree| {
            windows[0]
                .borrow_mut()
                .set_position(tree, Point::new(1930, 10))
        })
        .unwrap();
    assert_eq!(windows[0].borrow().embedded_window().borrow().scale(), 1.5);
    assert!(!pending(left) && pending(right));
    paint(&mut draw, left);
    assert_eq!([renders[0].get(), renders[1].get()], [1, 1]);
    paint(&mut draw, right);
    assert_eq!([renders[0].get(), renders[1].get()], [2, 1]);
    sample(&mut draw, 0, [0, 255, 0, 255], Size::new(3, 3));

    // The same 2px source spans two physical output viewports. It has one
    // pending generation, one shared native texture, and renders only once.
    dispatcher
        .mutate(|tree| {
            windows[0]
                .borrow_mut()
                .set_position(tree, Point::new(1919, 10))
        })
        .unwrap();
    assert_eq!(windows[0].borrow().embedded_window().borrow().scale(), 1.);
    assert!(pending(left) && pending(right));
    paint(&mut draw, right);
    assert!(!pending(left) && !pending(right));
    paint(&mut draw, left);
    assert_eq!([renders[0].get(), renders[1].get()], [3, 1]);
    sample(&mut draw, 0, [0, 255, 0, 255], Size::new(2, 2));

    windows[0]
        .borrow()
        .embedded_window()
        .borrow_mut()
        .invalidate_full();
    assert!(pending(left) && pending(right));
    dispatcher
        .mutate(|tree| windows[0].borrow_mut().hide(tree))
        .unwrap();
    assert!(!pending(left) && !pending(right));
    paint(&mut draw, left);
    paint(&mut draw, right);
    assert_eq!([renders[0].get(), renders[1].get()], [3, 1]);
    dispatcher.read(|tree| assert!(tree.surface(surfaces[0]).unwrap().buffer().is_none()));
    dispatcher
        .mutate(|tree| windows[0].borrow_mut().show(tree))
        .unwrap();
    assert!(pending(left) && pending(right));
    paint(&mut draw, left);
    paint(&mut draw, right);
    assert_eq!([renders[0].get(), renders[1].get()], [4, 1]);
    assert!(!pending(left) && !pending(right));

    // A toolkit invalidation can queue a producer wake while the native
    // source transaction owns the hierarchy. If its exact registration is
    // retired before that transaction releases, there is no demand left
    // to publish when the deferred wake runs.  The still-mapped source
    // surface itself is unchanged, so no scene repaint masks the witness.
    let before_retire = repaints.get();
    dispatcher
        .mutate(|_| {
            windows[0]
                .borrow()
                .embedded_window()
                .borrow_mut()
                .invalidate_full();
            assert!(pending(left) && pending(right));
            runtime.unregister(ids[0]);
            assert!(!pending(left) && !pending(right));
        })
        .unwrap();
    assert_eq!(
        repaints.get(),
        before_retire,
        "retired pending wake is inert"
    );
    drop(windows);
    assert_eq!([releases[0].get(), releases[1].get()], [1, 1]);
}
