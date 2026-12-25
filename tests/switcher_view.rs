// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source tests/switcher_view_test.cpp plus native scene paint of the original
// switcher panel. No session/window switch outside these private fixtures.
use lawn_compositor::{
    compositor::fence_watch::SurfaceDispatcher,
    core::main_loop::MainLoop,
    input::seat::Seat,
    render::{renderer::Renderer, texture::Texture},
    scene::{node::Node, scene::Scene},
    switcher::{
        application_info::{ApplicationInfo, ApplicationInfoCache, FALLBACK_ICON},
        switcher_view::{Metrics, SwitcherContentHost, SwitcherView, pixel_step},
    },
    wm::{
        window::Window,
        window_cycle_controller::{Direction, WindowCycleController, WindowCycleView},
        window_manager::{WindowInit, WindowManager},
    },
};
use lawn_toolkit::{
    base::{
        file::TemporaryDirectory,
        geometry::{PointF, Rect, Size, SizeF},
    },
    ui::{bitmap::Bitmap, embedded_window::EmbeddedWindow},
};
use std::{
    cell::{Cell, RefCell},
    fs,
    rc::Rc,
    time::{Duration, Instant},
};
#[test]
fn application_lookup_exact_class_user_precedence_and_cached_misses() {
    let tmp = TemporaryDirectory::new().unwrap();
    let user = tmp.path().join("user");
    let system = tmp.path().join("system");
    fs::create_dir(&user).unwrap();
    fs::create_dir(&system).unwrap();
    let write = |dir: &std::path::Path, file: &str, body: &str| {
        fs::write(
            dir.join(file),
            format!("[Desktop Entry]\nType=Application\n{body}"),
        )
        .unwrap()
    };
    write(
        &user,
        "org.example.Editor.desktop",
        "Name=Editor\nIcon=editor-icon\n",
    );
    write(
        &system,
        "viewer.desktop",
        "Name=Viewer\nIcon=viewer-icon\nStartupWMClass=ViewerWindow\n",
    );
    write(
        &user,
        "viewer-local.desktop",
        "Name=Local Viewer\nIcon=local-icon\nStartupWMClass=ViewerWindow\n",
    );
    let mut cache = ApplicationInfoCache::new(vec![user.clone(), system.clone()]);
    assert_eq!(
        cache.lookup("org.example.Editor", "x"),
        ApplicationInfo {
            name: "Editor".into(),
            icon: "editor-icon".into()
        }
    );
    assert_eq!(cache.lookup("viewerwindow", "x").name, "Local Viewer");
    assert_eq!(cache.lookup("paint", "x").name, "paint");
    assert_eq!(cache.lookup("", "Untitled").name, "Untitled");
    std::thread::sleep(Duration::from_millis(20));
    write(&user, "paint.desktop", "Name=Paint\nIcon=paint-icon\n");
    assert_eq!(cache.lookup("paint", "x").name, "paint");
    cache.refresh();
    assert_eq!(cache.lookup("paint", "x").name, "Paint");
    write(
        tmp.path(),
        "outside.desktop",
        "Name=Must not read outside\n",
    );
    assert_eq!(cache.lookup("../outside", "x").name, "../outside");
}
#[test]
fn source_row_geometry_and_fractional_pixel_alignment() {
    let area = Rect::new(0, 0, 1000, 800);
    let m = Metrics::new(2, area, 1.);
    assert_eq!(m.bounds, Rect::new(376, 328, 248, 144));
    assert_eq!(m.selection_bounds(1), Rect::new(505, 351, 98, 98));
    assert_eq!(m.entry_at(PointF::new(402., 356.)), 0);
    assert_eq!(m.entry_at(PointF::new(510., 356.)), 1);
    assert_eq!(m.entry_at(PointF::new(402., 464.)), -1);
    assert!(m.contains(PointF::new(624., 472.)));
    assert_eq!(m.entry_at(PointF::new(624., 472.)), -1);
    let f = Metrics::new(15, area, 1.25);
    assert_eq!(pixel_step(1.25), 4);
    assert_eq!(f.icon_pixels(), 120);
    assert!(f.cell_size < 108.);
    assert!(f.bounds.width() <= area.width() - 80 + 4);
    for n in [
        f.bounds.x(),
        f.bounds.y(),
        f.bounds.width(),
        f.bounds.height(),
    ] {
        assert_eq!(n % 4, 0);
    }
    let label = f.name_rect(14, SizeF::new(500., 16.));
    assert!(label.right() <= f64::from(f.bounds.width()) - 16. + 1e-9);
}
struct Fixture {
    main: MainLoop,
    _scene: Scene,
    tree: SurfaceDispatcher,
    manager: Rc<WindowManager>,
    container: lawn_compositor::scene::node::NodeRef,
    tmp: TemporaryDirectory,
}
impl Fixture {
    fn new(size: Size) -> Self {
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        scene.set_size(size);
        let container = scene.root().add_child(Node::new("switcher")).unwrap();
        let tree =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let manager =
            WindowManager::new(tree.clone(), main.event_loop().clone(), Some(Seat::new()));
        tree.mutate(|t| manager.set_output_bounds(t, Rect::from(size)))
            .unwrap();
        Self {
            main,
            _scene: scene,
            tree,
            manager,
            container,
            tmp: TemporaryDirectory::new().unwrap(),
        }
    }
    fn window(&self, app: &str, title: &str) -> Rc<Window> {
        self.tree
            .mutate(|t| {
                let root = t.create_surface();
                self.manager
                    .create_window(
                        t,
                        Some(root),
                        WindowInit {
                            application_id: app.into(),
                            title: title.into(),
                            requested_size: Size::new(200, 100),
                            ..Default::default()
                        },
                    )
                    .unwrap()
            })
            .unwrap()
    }
    fn view(
        &self,
        host: Option<Rc<dyn SwitcherContentHost>>,
        bundle: Option<Rc<dyn Fn(u64) -> Option<ApplicationInfo>>>,
    ) -> Rc<SwitcherView> {
        SwitcherView::new(
            self.main.event_loop(),
            self.container.clone(),
            &self.manager,
            None,
            bundle,
            ApplicationInfoCache::new(vec![self.tmp.path().to_owned()]),
            self.tmp.path().join("services.conf"),
            host,
        )
    }
    fn dispatch_for(&self, time: Duration) {
        let end = Instant::now() + time;
        while Instant::now() < end {
            self.main.event_loop().dispatch().unwrap();
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}
#[test]
fn actual_existing_window_cycle_view_and_live_preload() {
    let f = Fixture::new(Size::new(1000, 800));
    let one = f.window("one", "One");
    let two = f.window("two", "Two");
    let bundle = Rc::new(Cell::new(false));
    let b = bundle.clone();
    let id = one.id();
    let view = f.view(
        None,
        Some(Rc::new(move |w| {
            if b.get() && w == id {
                Some(ApplicationInfo {
                    name: "Bundle".into(),
                    icon: "bundle-icon".into(),
                })
            } else {
                None
            }
        })),
    );
    assert_eq!(view.application_info(&one).name, "one");
    bundle.set(true);
    assert_eq!(view.application_info(&one).name, "Bundle");
    assert_eq!(view.application_info(&two).icon, FALLBACK_ICON);
    f.tree
        .mutate(|t| f.manager.activation().activate(t, Some(&one)))
        .unwrap();
    let cycle = WindowCycleController::new(&f.manager);
    let v: Rc<dyn WindowCycleView> = view.clone();
    cycle.set_view(Some(&v));
    f.tree
        .mutate(|t| cycle.handle_cycle_window(t, Direction::Forward))
        .unwrap();
    cycle.show_view_now_for_testing();
    assert_eq!(view.entries().len(), 2);
    assert!(view.window_cycle_view_contains(PointF::new(500., 400.)));
    let selected = view.selection_bounds();
    assert!(!selected.is_empty());
    view.preload_after(Duration::from_millis(1));
    f.dispatch_for(Duration::from_millis(30));
    assert_eq!(view.selection_bounds(), selected);
    f.tree
        .mutate(|t| cycle.handle_cycle_window(t, Direction::Forward))
        .unwrap();
    assert_ne!(view.selection_bounds(), selected);
    f.tree.mutate(|t| cycle.cancel_cycling(t)).unwrap();
    assert!(!view.window_cycle_view_contains(PointF::new(500., 400.)));
    assert!(view.render_image().is_null());
    drop(v);
    drop(view);
    assert!(f.container.with(|p| p.children().is_empty()).unwrap());
}
struct Host {
    tex: RefCell<Option<Rc<dyn Texture>>>,
    selected: Cell<i32>,
    layouts: RefCell<Vec<Metrics>>,
    entries: RefCell<Vec<ApplicationInfo>>,
    warm: RefCell<Vec<String>>,
    dirty: RefCell<Vec<bool>>,
}
impl Default for Host {
    fn default() -> Self {
        Self {
            tex: Default::default(),
            selected: Cell::new(-1),
            layouts: Default::default(),
            entries: Default::default(),
            warm: Default::default(),
            dirty: Default::default(),
        }
    }
}
impl SwitcherContentHost for Host {
    fn layout(
        &self,
        w: &mut EmbeddedWindow,
        e: &[ApplicationInfo],
        selected: i32,
        m: Metrics,
        _: bool,
        _: &str,
    ) {
        assert_eq!(
            w.pixel_width(),
            (f64::from(m.bounds.width()) * m.scale).round() as i32
        );
        self.layouts.borrow_mut().push(m);
        self.entries.replace(e.to_vec());
        self.selected.set(selected);
    }
    fn select(&self, s: i32) {
        self.selected.set(s);
    }
    fn texture(&self, _: &mut dyn Renderer, dirty: bool) -> Option<Rc<dyn Texture>> {
        self.dirty.borrow_mut().push(dirty);
        self.tex.borrow().clone()
    }
    fn render_image(&self) -> Bitmap<'static> {
        Bitmap::default()
    }
    fn image(&self) -> Bitmap<'static> {
        Bitmap::default()
    }
    fn release_render_resources(&self) {
        self.tex.take();
    }
    fn preload_icon(&self, _: &str, name: &str, _: i32) -> bool {
        self.warm.borrow_mut().push(name.into());
        true
    }
}
#[test]
fn native_scene_panel_hosts_texture_and_renders_real_glass_in_mesa() {
    use glow::HasContext;
    use lawn_compositor::render::{
        egl_context::EglContext, egl_render_target::EglRenderTarget, egl_renderer::EglRenderer,
        output_render_context::OutputRenderContext, renderer::Color, texture::PixelFormat,
    };
    let size = Size::new(400, 300);
    let f = Fixture::new(size);
    let one = f.window("one", "One");
    let two = f.window("two", "Two");
    let host = Rc::new(Host::default());
    let view = f.view(Some(host.clone()), None);
    view.show_window_cycle(&[one, two], 1, "");
    let m = view.metrics();
    assert_eq!(m.bounds.size(), Size::new(248, 144));
    let context = EglContext::create_surfaceless(8).unwrap();
    let target = Rc::new(RefCell::new(
        EglRenderTarget::create_pbuffer(&context, size).unwrap(),
    ));
    let mut r = EglRenderer::new(context.clone());
    r.set_output_context(OutputRenderContext {
        output_id: "switcher-test".into(),
        logical_viewport: Rect::from(size),
        native_target_size: size,
        ..Default::default()
    });
    assert!(r.begin_frame(target.clone()));
    // Transparent fixture texture with a small opaque red marker. This is a
    // host-supplied native texture, not proposed production icons/text.
    let s = m.bounds.size();
    let mut bytes = vec![0u8; (s.width * s.height * 4) as usize];
    for y in 24..30 {
        for x in 24..30 {
            let i = ((y * s.width + x) * 4) as usize;
            bytes[i..i + 4].copy_from_slice(&[0, 0, 255, 255]);
        }
    }
    let texture: Rc<dyn Texture> = Rc::from(
        r.uploader()
            .create(s, &bytes, s.width * 4, PixelFormat::Bgra8888)
            .unwrap() as Box<dyn Texture>,
    );
    host.tex.replace(Some(texture));
    let pixel = |x: i32, y: i32| {
        let mut data = [0u8; 4];
        let gl = context.gl().unwrap();
        // SAFETY: four writable bytes for one RGBA/UNSIGNED_BYTE pixel.
        #[allow(unsafe_code)]
        unsafe {
            gl.read_pixels(
                x,
                size.height - y - 1,
                1,
                1,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut data)),
            );
            assert_eq!(gl.get_error(), glow::NO_ERROR);
        }
        data
    };
    let draw = |r: &mut EglRenderer| {
        r.clear(Color {
            r: 0.1,
            g: 0.2,
            b: 0.35,
            a: 1.,
        });
        f.container.with(|n| n.render(r));
    };
    draw(&mut r);
    let a = m.selection_bounds(0).center();
    let b = m.selection_bounds(1).center();
    let p1 = pixel(a.x, a.y);
    let p2 = pixel(b.x, b.y);
    let marker = pixel(m.bounds.x() + 26, m.bounds.y() + 26);
    assert!(marker[0] > 240 && marker[1] < 15 && marker[2] < 15);
    assert!(
        p1[0] > p2[0],
        "selection's dark tint should change native pixels: {p1:?}, {p2:?}"
    );
    assert!(r.end_frame(&target));
    view.select_window_cycle_entry(0);
    assert!(r.begin_frame(target.clone()));
    draw(&mut r);
    let p1b = pixel(a.x, a.y);
    let p2b = pixel(b.x, b.y);
    assert!(p2b[0] > p1b[0]);
    assert_eq!(host.selected.get(), 0);
    assert_eq!(*host.dirty.borrow(), [true, true]);
    assert!(r.end_frame(&target));
    view.hide_window_cycle();
    assert!(r.begin_frame(target.clone()));
    draw(&mut r);
    let plain = pixel(a.x, a.y);
    assert!(plain[0] < p1b[0]);
    assert!(r.end_frame(&target));
    view.release_render_resources();
}

#[test]
fn native_shadow_role_resize_preload_and_cleanup() {
    use lawn_compositor::{
        decoration::{decoration_theme::Theme, shadow_node::ShadowNode},
        wm::shadow_types::ShadowElevation,
    };
    let f = Fixture::new(Size::new(1000, 800));
    let host = Rc::new(Host::default());
    let theme = Rc::new(Theme::default());
    let view = SwitcherView::new(
        f.main.event_loop(),
        f.container.clone(),
        &f.manager,
        Some(theme.clone()),
        None,
        ApplicationInfoCache::new(vec![f.tmp.path().to_owned()]),
        f.tmp.path().join("services.conf"),
        Some(host.clone()),
    );
    let a = f.window("one", "One");
    let b = f.window("two", "Two");
    let c = f.window("three", "Three");
    view.show_window_cycle(&[a.clone()], 0, "");
    assert_eq!(view.bounds().size(), Size::new(140, 144));
    let children = f.container.with(|n| n.children()).unwrap();
    assert_eq!(children.len(), 2);
    children[0]
        .with(|s| {
            assert!(s.is_visible());
            let role = s.behavior::<ShadowNode>().unwrap();
            assert_eq!(role.elevation(), ShadowElevation::Active);
            assert_eq!(role.radius(), 36);
            assert!(s.absolute_geometry().contains_rect(view.bounds()));
        })
        .unwrap();
    view.hide_window_cycle();
    assert!(
        children
            .iter()
            .all(|c| !c.with(|n| n.is_visible()).unwrap())
    );
    view.show_window_cycle(&[a, b, c], 1, "");
    assert_eq!(view.bounds().size(), Size::new(356, 144));
    assert_eq!(
        host.layouts
            .borrow()
            .iter()
            .map(|m| m.bounds.size())
            .collect::<Vec<_>>(),
        [Size::new(140, 144), Size::new(356, 144)]
    );
    view.preload_after(Duration::from_millis(1));
    f.dispatch_for(Duration::from_millis(30));
    assert_eq!(host.layouts.borrow().len(), 2);
    assert_eq!(host.warm.borrow().len(), 3);
    drop(view);
    assert!(f.container.with(|p| p.children().is_empty()).unwrap());
    f._scene.root().release_render_resources();
}

#[test]
fn native_switcher_content_loads_actual_icons_and_uploads_selected_label() {
    use glow::HasContext;
    use lawn_compositor::{
        render::{
            egl_context::EglContext, egl_render_target::EglRenderTarget, egl_renderer::EglRenderer,
            output_render_context::OutputRenderContext, renderer::Color,
        },
        switcher::native_content::NativeSwitcherContent,
    };
    let size = Size::new(640, 480);
    let f = Fixture::new(size);
    let red = f.tmp.path().join("red.svg");
    let green = f.tmp.path().join("green.svg");
    for (path, fill) in [(&red, "#ff0000"), (&green, "#00ff00")] {
        fs::write(path, format!(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64" width="64" height="64"><rect width="64" height="64" fill="{fill}"/></svg>"#)).unwrap();
    }
    let one = f.window("one", "One");
    let two = f.window("two", "Two");
    let id_one = one.id();
    let host = NativeSwitcherContent::new(f.main.event_loop());
    let view = f.view(
        Some(host.clone()),
        Some(Rc::new(move |id| {
            Some(if id == id_one {
                ApplicationInfo {
                    name: "First application".into(),
                    icon: red.to_string_lossy().into(),
                }
            } else {
                ApplicationInfo {
                    name: "Second application".into(),
                    icon: green.to_string_lossy().into(),
                }
            })
        })),
    );
    let completed = Rc::new(Cell::new(false));
    host.set_changed(Some(Rc::new({
        let weak = Rc::downgrade(&view);
        let completed = completed.clone();
        move || {
            completed.set(true);
            if let Some(view) = weak.upgrade() {
                view.mark_dirty();
            }
        }
    })));
    view.show_window_cycle(&[one, two], 0, "");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !completed.get() {
        f.main.event_loop().dispatch().unwrap();
        assert!(
            Instant::now() < deadline,
            "native icons did not finish rasterizing"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    let m = view.metrics();
    let center = |index| {
        let r = m.icon_rect(index);
        PointF::new(r.x() + r.width() / 2., r.y() + r.height() / 2.)
    };
    let p = center(0);
    let q = center(1);
    let image = view.render_image();
    assert_eq!(image.pixel(p.x as i32, p.y as i32), 0xffff0000);
    assert_eq!(image.pixel(q.x as i32, q.y as i32), 0xff00ff00);
    // Actual Mesa texture upload and native scene glass/selection compositing.
    let egl = EglContext::create_surfaceless(8).unwrap();
    let target = Rc::new(RefCell::new(
        EglRenderTarget::create_pbuffer(&egl, size).unwrap(),
    ));
    let mut renderer = EglRenderer::new(egl.clone());
    renderer.set_output_context(OutputRenderContext {
        output_id: "native-switcher-test".into(),
        logical_viewport: Rect::from(size),
        native_target_size: size,
        ..Default::default()
    });
    assert!(renderer.begin_frame(target.clone()));
    renderer.clear(Color {
        a: 1.,
        ..Default::default()
    });
    f.container.with(|n| n.render(&mut renderer));
    let mut pixel = [0u8; 4];
    #[allow(unsafe_code)]
    // SAFETY: read the exact pixel from the current fixture target into 4 bytes.
    unsafe {
        egl.gl().unwrap().read_pixels(
            m.bounds.x() + p.x as i32,
            size.height - m.bounds.y() - p.y as i32 - 1,
            1,
            1,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelPackData::Slice(Some(&mut pixel)),
        );
    }
    assert!(
        pixel[0] > 240 && pixel[1] < 15 && pixel[2] < 15,
        "{pixel:?}"
    );
    assert!(renderer.end_frame(&target));
    view.select_window_cycle_entry(1);
    let selected = view.render_image();
    assert_ne!(
        image.bits(),
        selected.bits(),
        "selected application label must actually change"
    );
    view.hide_window_cycle();
    assert!(view.render_image().is_null());
}
