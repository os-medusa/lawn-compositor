// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source: shell/clipboard_picker_test and accelerator_dispatch_test's paste cases.
// A synthetic in-memory panel frame lets the real shell role map; these tests
// exercise window/seat/state behavior and intentionally make no visual claim.
use lawn_compositor::{
    compositor::{
        fence_watch::SurfaceDispatcher,
        shell_buffer::ShellBitmapBuffer,
        sub_surface::{SurfaceHierarchy, SurfaceId},
        surface::SurfaceBuffer,
    },
    core::main_loop::MainLoop,
    input::{
        evdev_codes as ev,
        keyboard::Keyboard,
        keyboard_delegate::{KeyboardDelegate, PressedKeys},
        seat::Seat,
        types::{KeyRepeatSettings, KeyboardModifiers, Timestamp},
    },
    scene::scene::Scene,
    shell::{
        clipboard::{
            clipboard_history::ClipboardHistory,
            clipboard_picker::{ClipboardPicker, HEIGHT, WIDTH, geometry},
            clipboard_store::DEFAULT_LIMIT,
        },
        shell_data::popup_glass,
        shell_window_surface::ShellWindowSurface,
    },
    wm::{types::WindowRole, window_manager::WindowManager},
};
use lawn_toolkit::{
    base::{file::TemporaryDirectory, geometry::Rect, region::Region},
    ui::{
        bitmap::{Bitmap, Format},
        event::{KeyEvent, SHIFT_MODIFIER},
        geometry::PointF,
        keys,
        theme::Theme,
    },
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::{Duration, Instant},
};
#[derive(Default)]
struct Recorder(RefCell<Vec<(u32, bool)>>);
impl KeyboardDelegate for Recorder {
    fn can_accept_keyboard_events_for_surface(&self, _: SurfaceId) -> bool {
        true
    }
    fn on_keyboard_enter(&self, _: SurfaceId, _: &PressedKeys) {}
    fn on_keyboard_leave(&self, _: SurfaceId) {}
    fn on_keyboard_key(&self, _: Timestamp, code: u32, pressed: bool) -> u32 {
        self.0.borrow_mut().push((code, pressed));
        1
    }
    fn on_keyboard_modifiers(&self, _: KeyboardModifiers) {}
    fn on_key_repeat_settings_changed(&self, _: KeyRepeatSettings) {}
    fn on_keyboard_layout_updated(&self, _: &str) {}
}
fn frame(w: i32, h: i32) -> Rc<dyn SurfaceBuffer> {
    ShellBitmapBuffer::new(Bitmap::new(w, h, Format::Argb32Premultiplied))
}
fn show_normal(
    t: &mut SurfaceHierarchy,
    dispatcher: &SurfaceDispatcher,
    manager: &Rc<WindowManager>,
    token: u64,
) -> ShellWindowSurface {
    let mut w = ShellWindowSurface::new(
        t,
        dispatcher.clone(),
        manager.clone(),
        token,
        WindowRole::Normal,
    )
    .unwrap();
    w.set_geometry(t, Rect::new(100, 100, 300, 200));
    w.set_buffer(t, frame(300, 200), &Region::default());
    w.show(t);
    manager.activation().activate(t, w.window().as_deref());
    w
}
struct Fixture {
    m: MainLoop,
    _scene: Scene,
    d: SurfaceDispatcher,
    seat: Rc<Seat>,
    wm: Rc<WindowManager>,
    _tmp: TemporaryDirectory,
    h: Rc<ClipboardHistory>,
    p: Rc<ClipboardPicker>,
    app: ShellWindowSurface,
    rec: Rc<Recorder>,
    _kb: Rc<Keyboard>,
    dark: Rc<Cell<bool>>,
}
impl Fixture {
    fn new() -> Self {
        let m = MainLoop::new().unwrap();
        let scene = Scene::default();
        let d = SurfaceDispatcher::with_surface_container(m.event_loop().clone(), scene.root());
        let seat = Seat::new();
        let wm = WindowManager::new(d.clone(), m.event_loop().clone(), Some(seat.clone()));
        let tmp = TemporaryDirectory::new().unwrap();
        let h = ClipboardHistory::new(
            m.event_loop(),
            None,
            seat.selection(),
            tmp.path().join("history"),
            DEFAULT_LIMIT,
        );
        let rt = Rc::new(Recorder::default());
        let dark = Rc::new(Cell::new(false));
        let k = dark.clone();
        let (app, p, kb) = d
            .mutate(|t| {
                wm.set_output_bounds(t, Rect::new(0, 0, 1280, 800));
                let app = show_normal(t, &d, &wm, 101);
                let kb = Keyboard::new(t, &seat, rt.clone());
                let p = ClipboardPicker::new(
                    t,
                    d.clone(),
                    wm.clone(),
                    102,
                    h.clone(),
                    Rc::new(move || Theme {
                        dark_mode: k.get(),
                        ..Default::default()
                    }),
                )
                .unwrap();
                p.window()
                    .borrow_mut()
                    .set_buffer(t, frame(WIDTH, HEIGHT), &Region::default());
                (app, p, kb)
            })
            .unwrap();
        let f = Self {
            m,
            _scene: scene,
            d,
            seat,
            wm,
            _tmp: tmp,
            h,
            p,
            app,
            rec: rt,
            _kb: kb,
            dark,
        };
        f.until(|| f.h.store().is_loaded());
        f
    }
    fn until(&self, p: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(4);
        while !p() {
            self.m.event_loop().dispatch().unwrap();
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    fn entries(&self) {
        for (i, s) in ["alpha", "beta", "gamma"].into_iter().enumerate() {
            assert!(
                self.h
                    .store()
                    .add(&vec![(b"text/plain".to_vec(), s.as_bytes().to_vec())], None)
            );
            self.until(|| self.h.model().count() == i + 1);
        }
    }
    fn key(&self, code: u32, shift: bool) {
        assert!(self.p.handle_key(&KeyEvent {
            key: code,
            modifiers: if shift { SHIFT_MODIFIER } else { 0 },
            ..Default::default()
        }));
    }
}
#[test]
fn native_window_borrows_keyboard_and_pastes_after_close() {
    let f = Fixture::new();
    f.entries();
    f.h.toggle();
    assert!(f.p.is_open());
    assert_eq!(f.p.geometry(), Rect::new(280, 180, 720, 440));
    assert_eq!(geometry(None), Rect::new(0, 0, 720, 440));
    assert_eq!(f.seat.focused_surface(), Some(f.p.surface()));
    assert!(f.seat.focus_is_borrowed());
    assert!(Rc::ptr_eq(
        &f.wm.activation().active_window().unwrap(),
        &f.app.window().unwrap()
    ));
    f.d.read(|t| {
        let s = t.surface(f.p.surface()).unwrap();
        assert_eq!(s.background_blur_radius(), 18);
        assert_eq!(s.glass(), &popup_glass(0.90, 0.90, 0.92, 0.72));
    });
    f.dark.set(true);
    f.d.mutate(|t| f.p.apply_glass(t)).unwrap();
    f.d.read(|t| {
        assert_eq!(
            t.surface(f.p.surface()).unwrap().glass(),
            &popup_glass(0.10, 0.10, 0.11, 0.75)
        )
    });
    f.key(keys::DOWN, false);
    assert_eq!(f.p.state.preview_text().as_deref(), Some("beta"));
    f.key(keys::RETURN, false);
    f.until(|| !f.p.is_open());
    assert_eq!(f.seat.focused_surface(), Some(f.app.surface()));
    assert!(!f.seat.focus_is_borrowed());
    assert_eq!(f.h.model().title(0), "beta");
    assert_eq!(
        *f.rec.0.borrow(),
        [
            (ev::KEY_LEFTCTRL, true),
            (ev::KEY_V, true),
            (ev::KEY_V, false),
            (ev::KEY_LEFTCTRL, false)
        ]
    );
    f.rec.0.borrow_mut().clear();
    f.h.toggle();
    f.key(keys::END, false);
    f.key(keys::RETURN, true);
    f.until(|| !f.p.is_open());
    assert!(f.rec.0.borrow().is_empty());
}
#[test]
fn picker_filter_navigation_clear_and_focus_loss() {
    let f = Fixture::new();
    f.entries();
    f.h.toggle();
    let state = &f.p.state;
    assert!(!state.pointer_moved(PointF { x: 5., y: 3. }));
    assert!(!state.pointer_moved(PointF { x: 5., y: 3. }));
    assert!(state.pointer_moved(PointF { x: 5., y: 4. }));
    f.key(keys::PAGE_DOWN, false);
    assert_eq!(state.current_index(), 2);
    f.key(keys::DOWN, false);
    assert_eq!(state.current_index(), 2);
    f.key(keys::PAGE_UP, false);
    assert_eq!(state.current_index(), 0);
    state.set_filter("be");
    assert_eq!(state.preview_text().as_deref(), Some("beta"));
    state.set_filter("nomatch");
    assert_eq!(state.empty_label().as_deref(), Some("No Results"));
    f.key(keys::ESCAPE, false);
    assert_eq!(f.h.model().count(), 3);
    assert!(f.p.is_open());
    f.key(keys::DOWN, false);
    f.key(keys::DELETE, false);
    assert_eq!(f.h.model().count(), 2);
    assert_eq!(state.current_index(), 1);
    f.key(keys::DELETE, true);
    assert!(state.is_confirming_clear());
    f.key(keys::ESCAPE, false);
    assert!(!state.is_confirming_clear());
    assert_eq!(f.h.model().count(), 2);
    f.key(keys::DELETE, true);
    f.key(keys::RETURN, false);
    assert_eq!(state.empty_label().as_deref(), Some("Clipboard Is Empty"));
    assert!(!state.is_confirming_clear());
    f.d.mutate(|t| f.seat.set_focused_surface(t, Some(f.app.surface()), false))
        .unwrap();
    assert!(!f.p.is_open());
}
#[test]
fn manager_waits_for_held_keys_and_matches_terminal_shortcut() {
    let f = Fixture::new();
    f.seat
        .key_translator()
        .set_terminal_provider(Some(Box::new(|| true)));
    f.seat.on_key(1, 28 /* KEY_ENTER */, true);
    f.rec.0.borrow_mut().clear();
    f.wm.send_paste();
    assert!(f.rec.0.borrow().is_empty());
    f.seat.on_key(2, 28 /* KEY_ENTER */, false);
    f.rec.0.borrow_mut().clear();
    f.until(|| !f.rec.0.borrow().is_empty());
    assert_eq!(
        *f.rec.0.borrow(),
        [
            (ev::KEY_LEFTCTRL, true),
            (ev::KEY_LEFTSHIFT, true),
            (ev::KEY_V, true),
            (ev::KEY_V, false),
            (ev::KEY_LEFTSHIFT, false),
            (ev::KEY_LEFTCTRL, false)
        ]
    );
    f.rec.0.borrow_mut().clear();
    f.h.toggle();
    f.wm.send_paste();
    assert!(f.rec.0.borrow().is_empty());
    f.h.toggle();
    f.d.mutate(|t| f.app.window().unwrap().set_role(t, WindowRole::Desktop))
        .unwrap();
    f.wm.send_paste();
    assert!(f.rec.0.borrow().is_empty());
}

#[test]
fn locked_session_and_expired_paste_do_not_synthesize_keys() {
    use lawn_compositor::{input::session_gate::SessionGate, scene::node::NodeRef};
    struct Locked;
    impl SessionGate for Locked {
        fn restricts_input(&self) -> bool {
            true
        }
        fn input_root(&self) -> Option<NodeRef> {
            None
        }
        fn allows_focus(&self, _: Option<SurfaceId>) -> bool {
            false
        }
        fn allows_activation(&self) -> bool {
            false
        }
    }
    let f = Fixture::new();
    f.wm.set_session_gate(Some(Rc::new(Locked)));
    f.wm.send_paste();
    assert!(f.rec.0.borrow().is_empty());
    f.wm.set_session_gate(None);
    f.seat.on_key(1, 28, true);
    f.rec.0.borrow_mut().clear();
    f.wm.send_paste();
    let until = Instant::now() + Duration::from_millis(2110);
    while Instant::now() < until {
        f.m.event_loop().dispatch().unwrap();
        std::thread::sleep(Duration::from_millis(4));
    }
    assert!(f.rec.0.borrow().is_empty());
    f.seat.on_key(2, 28, false);
    f.rec.0.borrow_mut().clear();
    std::thread::sleep(Duration::from_millis(40));
    f.m.event_loop().dispatch().unwrap();
    assert!(f.rec.0.borrow().is_empty());
}

#[test]
fn preview_and_thumbnail_decode_actual_png_at_native_and_scaled_sizes() {
    use lawn_compositor::shell::clipboard::clipboard_picker_images::{fitted, preview_pane};
    use lawn_toolkit::{base::geometry::Size, ui::geometry::SizeF};
    let f = Fixture::new();
    let pane = preview_pane(720., 440.);
    assert_eq!(
        pane,
        SizeF {
            width: 336.,
            height: 363.
        }
    );
    assert_eq!(
        fitted(
            SizeF {
                width: 400.,
                height: 200.
            },
            pane
        ),
        SizeF {
            width: 336.,
            height: 168.
        }
    );
    let mut image = Bitmap::new(400, 200, Format::Argb32Premultiplied);
    image.fill(0xff2965a8);
    let bytes = image.encode_png().unwrap();
    f.h.store().add(&vec![(b"image/png".to_vec(), bytes)], None);
    f.until(|| f.h.model().count() == 1);
    f.h.toggle();
    let key = f.h.model().key_at(0);
    let pics = &f.p.state.images;
    assert!(pics.thumbnail(&key).is_none());
    assert!(pics.thumbnail(&key).is_none());
    f.until(|| pics.preview().is_some() && pics.thumbnail(&key).is_some());
    let preview = pics.preview().unwrap();
    assert_eq!(preview.size(), Size::new(336, 168));
    assert_eq!(preview.pixel(30, 20), 0xff2965a8);
    assert_eq!(pics.thumbnail(&key).unwrap().size(), Size::new(48, 24));
    assert_eq!(pics.thumbnail(&key).unwrap().pixel(7, 9), 0xff2965a8);
    f.p.state.set_scale(2.);
    assert!(pics.preview().is_none());
    f.until(|| pics.preview().is_some());
    assert_eq!(pics.preview().unwrap().size(), Size::new(400, 200));
    f.p.state.set_scale(1.);
    f.h.clear();
    f.m.event_loop().dispatch().unwrap();
    assert!(pics.preview().is_none());
    assert!(pics.thumbnail(&key).is_none());
}
