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
struct Recorder(
    RefCell<Vec<(u32, bool)>>,
    RefCell<Option<Rc<dyn Fn(u32, bool)>>>,
);
impl KeyboardDelegate for Recorder {
    fn can_accept_keyboard_events_for_surface(&self, _: SurfaceId) -> bool {
        true
    }
    fn on_keyboard_enter(&self, _: SurfaceId, _: &PressedKeys) {}
    fn on_keyboard_leave(&self, _: SurfaceId) {}
    fn on_keyboard_key(&self, _: Timestamp, code: u32, pressed: bool) -> u32 {
        self.0.borrow_mut().push((code, pressed));
        let callback = self.1.borrow().clone();
        if let Some(callback) = callback {
            callback(code, pressed);
        }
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
    session: Option<Rc<lawn_compositor::session::session_controller::SessionController>>,
}
impl Fixture {
    fn new() -> Self {
        Self::new_with_session(false)
    }
    fn new_with_session(bound: bool) -> Self {
        use lawn_compositor::session::{
            session_controller::SessionController, session_state::SessionState,
            session_teardown::SessionTeardown,
        };
        let m = MainLoop::new().unwrap();
        let scene = Scene::default();
        scene.set_size(Rect::new(0, 0, 1280, 800).size());
        let d = SurfaceDispatcher::with_surface_container(m.event_loop().clone(), scene.root());
        let seat = Seat::new();
        let wm = WindowManager::new(d.clone(), m.event_loop().clone(), Some(seat.clone()));
        let session = bound.then(|| {
            let teardown = SessionTeardown::new(d.clone(), &seat, &wm, None);
            let session = SessionController::new(None, Some(teardown), SessionState::Active);
            wm.set_session_gate(Some(session.clone()));
            seat.set_session_gate(Some(session.clone()));
            session
        });
        let tmp = TemporaryDirectory::new().unwrap();
        let h = match &session {
            Some(session) => ClipboardHistory::new_for_session(
                m.event_loop(),
                None,
                seat.selection(),
                tmp.path().join("history"),
                DEFAULT_LIMIT,
                session,
            ),
            None => ClipboardHistory::new(
                m.event_loop(),
                None,
                seat.selection(),
                tmp.path().join("history"),
                DEFAULT_LIMIT,
            ),
        };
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
            session,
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

#[test]
fn source_picker_view_exact_layout_native_toolkit_field_and_overlay_controls() {
    use lawn_compositor::shell::clipboard::clipboard_picker_view::{
        ClearAction, FocusTarget, OverlayLayout, OverlayMeasurements, PickerStyle,
        PreviewMeasurements,
    };
    use lawn_toolkit::ui::{
        geometry::{Color, RectF, SizeF},
        scroll_view::BarPolicy,
    };
    let f = Fixture::new();
    let view = &f.p.state;
    assert_eq!(view.empty_label().as_deref(), Some("Clipboard Is Empty"));
    f.entries();
    f.h.toggle();
    let layout = view.layout(PreviewMeasurements {
        font_height: 14.,
        line_height: 17.,
    });
    let r = |x, y, width, height| RectF {
        x,
        y,
        width,
        height,
    };
    assert_eq!(layout.filter, r(12., 12., 696., 40.));
    assert_eq!(layout.list, r(12., 65., 335., 363.));
    assert_eq!(layout.preview, r(372., 65., 336., 363.));
    assert_eq!(layout.preview_text_local, r(0., 11., 336., 352.));
    assert_eq!(layout.maximum_lines, 20);
    assert_eq!(layout.horizontal_hairline, r(12., 52., 696., 1.));
    assert_eq!(layout.vertical_hairline, r(359., 65., 1., 363.));
    assert_eq!(layout.empty, r(12., 65., 696., 363.));
    assert_eq!(layout.overlay, r(0., 0., 720., 440.));
    assert_eq!(view.list_geometry().row_count, 3);
    assert_eq!(view.list_geometry().row_height, 36.);
    assert_eq!(view.vertical_bar_policy(), BarPolicy::AlwaysOff);
    assert!(!view.list_elastic() && view.list_clips_children());
    assert!(view.preview_clips_children() && view.preview_wrap_anywhere());
    assert_eq!(view.focus_target(), FocusTarget::Filter);
    {
        let filter = view.filter_field();
        assert!(!filter.frame_visible);
        assert_eq!(filter.text_margins, Some((12., 12.)));
        assert_eq!(filter.placeholder, "Search Clipboard");
        assert!(filter.context_menu_enabled); // existing Toolkit TextField native menu
        assert!((filter.font_size - 16.8).abs() < 0.001);
    }
    assert_eq!(view.preview_label().text(), "gamma");
    // Source intercepts navigation before the real native Toolkit text edit.
    assert!(f.p.handle_key(&KeyEvent {
        key: keys::DOWN,
        ..Default::default()
    }));
    assert_eq!(view.current_index(), 1);
    for ch in ["b", "e"] {
        let event = KeyEvent {
            key: ch.as_bytes()[0] as u32,
            text: ch.into(),
            ..Default::default()
        };
        assert!(!f.p.handle_key(&event));
        assert!(view.edit_filter(|field| field.insert(&event.text, true)));
    }
    assert_eq!(view.filter(), "be");
    assert_eq!(view.current_index(), 0);
    assert_eq!(view.preview_label().text(), "beta");
    assert_eq!(view.list_geometry().row_count, 1);
    // Ordinary text-edit context menu operations use the pinned Toolkit
    // TextField model and a synthetic payload, never the ambient clipboard.
    assert_eq!(
        view.edit_filter(|field| {
            field.select_all();
            field.copy()
        }),
        Some("be".into())
    );
    assert_eq!(view.edit_filter(|field| field.cut()), Some("be".into()));
    assert_eq!(view.filter(), "");
    assert_eq!(view.list_geometry().row_count, 3);
    assert!(view.edit_filter(|field| field.paste("nomatch")));
    assert_eq!(view.empty_text_label().text(), "No Results");
    assert_eq!(view.empty_label().as_deref(), Some("No Results"));
    assert!(view.edit_filter(|field| field.undo()));
    assert_eq!(view.filter(), "");
    view.set_filter("nomatch");
    f.key(keys::DELETE, true);
    assert!(view.is_confirming_clear()); // actual history nonempty despite zero filtered rows
    assert_eq!(view.focus_target(), FocusTarget::ClearOverlay);
    assert!(!view.filter_field().enabled);
    assert!(!view.edit_filter(|field| field.insert("ignored", true)));
    {
        let overlay = view.overlay();
        assert_eq!(overlay.question.text(), "Clear the clipboard history?");
        assert_eq!(overlay.cancel.text(), "Cancel");
        assert_eq!(overlay.clear.text(), "Clear");
    }
    let overlay = OverlayLayout::arrange(
        720.,
        440.,
        OverlayMeasurements {
            question: SizeF {
                width: 210.,
                height: 20.,
            },
            cancel: SizeF {
                width: 64.,
                height: 32.,
            },
            clear: SizeF {
                width: 70.,
                height: 34.,
            },
        },
    );
    assert_eq!(overlay.question, r(255., 185., 210., 20.));
    assert_eq!(overlay.cancel, r(287., 221., 64., 32.));
    assert_eq!(overlay.clear, r(363., 221., 70., 34.));
    view.retranslate();
    assert_eq!(view.filter(), "nomatch");
    assert!(view.is_confirming_clear());
    assert_eq!(view.focus_target(), FocusTarget::ClearOverlay);
    assert!(view.overlay_action(ClearAction::Cancel));
    assert!(view.filter_field().enabled);
    assert_eq!(view.focus_target(), FocusTarget::Filter);
    f.key(keys::ESCAPE, false);
    assert_eq!(view.list_geometry().row_count, 3);
    assert!(f.p.is_open());
    f.key(keys::DELETE, true);
    assert!(view.overlay_action(ClearAction::Clear));
    assert_eq!(view.empty_label().as_deref(), Some("Clipboard Is Empty"));
    assert!(!view.is_confirming_clear());
    let light = PickerStyle::for_theme(&Theme::light());
    let dark = PickerStyle::for_theme(&Theme::dark());
    assert_eq!(light.overlay, Color::rgb(0xfafafc).with_alpha(0.92));
    assert_eq!(dark.overlay, Color::rgb(0x242529).with_alpha(0.92));
    assert_eq!(light.hairline, Color::rgb(0).with_alpha(0.1));
    assert_eq!(dark.hairline, Color::rgb(0xffffff).with_alpha(0.1));
    assert_eq!(light.row_radius, 6.);
    assert_eq!(light.card_radius, 18.);
}
#[test]
fn source_picker_scroll_to_selection_filter_reset_and_model_async_removal() {
    use lawn_compositor::shell::clipboard::clipboard_picker_view::ROW_HEIGHT;
    let f = Fixture::new();
    for i in 0..20 {
        assert!(f.h.store().add(
            &vec![(
                b"text/plain".to_vec(),
                format!("fixture-{i:02}").into_bytes()
            )],
            None
        ));
        f.until(|| f.h.model().count() == i + 1);
    }
    f.h.toggle();
    let view = &f.p.state;
    assert_eq!(view.visible_rows(), 0..11);
    assert_eq!(view.scroll_position().y, 0.);
    f.key(keys::END, false);
    assert_eq!(view.current_index(), 19);
    assert_eq!(view.scroll_position().y, 20. * ROW_HEIGHT - 363.);
    assert_eq!(view.visible_rows(), 9..20);
    assert_eq!(
        view.row_at(PointF {
            x: 112.,
            y: 65. + 362.
        }),
        Some(19)
    );
    assert_eq!(
        view.row_at(PointF {
            x: 500.,
            y: 65. + 362.
        }),
        None
    );
    view.retranslate();
    assert_eq!(view.current_index(), 19);
    assert_eq!(view.scroll_position().y, 357.);
    f.h.remove(19);
    // Source modelChanged keeps an invalid selection after an asynchronous
    // history change, hides preview, clamps on the next explicit select.
    assert_eq!(view.current_index(), 19);
    assert_eq!(view.list_geometry().row_count, 19);
    assert!(view.preview_text().is_none());
    assert_eq!(view.scroll_position().y, 321.);
    f.key(keys::DOWN, false);
    assert_eq!(view.current_index(), 18);
    f.key(keys::HOME, false);
    assert_eq!(view.current_index(), 0);
    assert_eq!(view.scroll_position().y, 0.);
    f.key(keys::PAGE_DOWN, false);
    assert_eq!(view.current_index(), 6);
    view.set_filter("fixture-1");
    assert_eq!(view.current_index(), 0);
    assert_eq!(view.scroll_position().y, 0.);
    assert_eq!(view.list_geometry().row_count, 10);
}
#[test]
fn source_picker_row_hover_press_release_native_copy_paste_and_outside_press() {
    use lawn_compositor::{
        input::{event_sink::EventSink, input_manager::InputManager},
        shell::clipboard::clipboard_picker_view::{ClearAction, PickerRow},
    };
    use lawn_toolkit::ui::{event::MouseButton, geometry::SizeF};
    let f = Fixture::new();
    f.entries();
    f.h.toggle();
    let view = &f.p.state;
    let mut beta = PickerRow::default();
    assert!(beta.bind(view, 1, &Theme::light(), 1.));
    assert_eq!(beta.title.text(), "beta");
    assert!(!beta.selected);
    let center = PointF {
        x: 112.,
        y: 65. + 36. + 18.,
    };
    assert_eq!(view.row_at(center), Some(1));
    assert!(!beta.hover_move(view, center));
    assert!(!beta.hover_move(view, center));
    assert_eq!(view.current_index(), 0);
    let moved = PointF {
        x: center.x + 1.,
        y: center.y,
    };
    assert!(beta.hover_move(view, moved));
    assert_eq!(view.current_index(), 1);
    assert!(beta.bind(view, 1, &Theme::light(), 1.));
    assert!(beta.selected);
    let sz = SizeF {
        width: 335.,
        height: 36.,
    };
    let local = PointF { x: 100., y: 18. };
    beta.pointer_press(MouseButton::Right);
    assert!(!beta.pointer_release(view, local, sz)); // source has no row context menu
    beta.pointer_press(MouseButton::Left);
    assert!(!beta.pointer_release(view, PointF { x: -1., y: 18. }, sz));
    f.key(keys::DELETE, true);
    beta.pointer_press(MouseButton::Left);
    assert!(!beta.pointer_release(view, local, sz)); // clear overlay captures
    view.overlay_action(ClearAction::Cancel);
    assert!(f.p.is_open());
    assert_eq!(f.h.model().title(0), "gamma");
    beta.pointer_press(MouseButton::Left);
    assert!(beta.pointer_release(view, local, sz));
    f.until(|| !f.p.is_open());
    assert_eq!(f.h.model().title(0), "beta");
    assert_eq!(f.seat.focused_surface(), Some(f.app.surface()));
    assert_eq!(
        *f.rec.0.borrow(),
        [
            (ev::KEY_LEFTCTRL, true),
            (ev::KEY_V, true),
            (ev::KEY_V, false),
            (ev::KEY_LEFTCTRL, false)
        ]
    );
    f.h.toggle();
    let input = InputManager::new(f.seat.clone(), f.d.clone(), f.m.event_loop().clone());
    let sink: Rc<dyn EventSink> = f.wm.clone();
    input.set_event_sink(Some(&sink));
    f.d.mutate(|t| {
        input.set_bounds(t, Rect::new(0, 0, 1280, 800).size());
        // Real native InputManager pointer on synthetic app, outside picker.
        input.on_pointer_motion_logical(
            t,
            1,
            lawn_toolkit::base::geometry::PointF::new(150., 150.),
        );
        input.on_pointer_button(t, 2, ev::BTN_LEFT, true);
        input.on_pointer_button(t, 3, ev::BTN_LEFT, false);
    })
    .unwrap();
    assert!(!f.p.is_open());
    assert_eq!(f.seat.focused_surface(), Some(f.app.surface()));
}
#[test]
fn source_picker_recycled_image_file_and_text_row_binding_exact_icon_geometry() {
    use lawn_compositor::shell::clipboard::{
        clipboard_picker_view::{PickerRow, PreviewMeasurements},
        clipboard_store::Kind,
    };
    use lawn_toolkit::ui::{
        geometry::{RectF, SizeF},
        image_view::FillMode,
    };
    let f = Fixture::new();
    let mut image = Bitmap::new(400, 200, Format::Argb32Premultiplied);
    image.fill(0xff2965a8);
    f.h.store().add(
        &vec![(b"image/png".to_vec(), image.encode_png().unwrap())],
        None,
    );
    f.until(|| f.h.model().count() == 1);
    f.h.toggle();
    let view = &f.p.state;
    let mut row = PickerRow::default();
    let r = |x, y, width, height| RectF {
        x,
        y,
        width,
        height,
    };
    assert!(row.bind(view, 0, &Theme::dark(), 1.25));
    assert_eq!(row.kind, Kind::Image);
    assert!(row.thumbnail_visible() && !row.file_icon_visible());
    assert!(row.thumbnail.is_none());
    let key = f.h.model().key_at(0);
    f.until(|| view.images.thumbnail(&key).is_some() && view.preview_image_visible());
    assert!(row.bind(view, 0, &Theme::dark(), 1.25));
    let thumbnail = row.thumbnail.as_ref().unwrap();
    assert_eq!(
        thumbnail.size(),
        lawn_toolkit::base::geometry::Size::new(48, 24)
    );
    assert_eq!(thumbnail.pixel(10, 10), 0xff2965a8);
    assert_eq!(row.thumbnail_fill, FillMode::Stretch);
    let layout = row.layout(335., 36.);
    assert_eq!(layout.thumbnail, r(12., 12., 24., 12.));
    assert_eq!(layout.title, r(44., 0., 279., 36.));
    assert_eq!(layout.file_icon, r(12., 6., 24., 24.));
    let preview = view.layout(PreviewMeasurements {
        font_height: 14.,
        line_height: 17.,
    });
    assert_eq!(preview.preview_image_local, r(0., 0., 336., 168.));
    assert!(view.preview_text().is_none());
    // Synthetic fixture file only; inject a theme resolver instead of
    // searching actual user's icon directories.
    let file = f._tmp.path().join("fixture.txt");
    std::fs::write(&file, "fixture").unwrap();
    let uri = format!("file://{}\r\n", file.display());
    assert!(
        f.h.store()
            .add(&vec![(b"text/uri-list".to_vec(), uri.into_bytes())], None)
    );
    f.until(|| f.h.model().count() == 2);
    let calls = RefCell::new(vec![]);
    let fallback = f._tmp.path().join("fixture-icon.svg");
    assert!(
        row.bind_with_resolver(view, 0, &Theme::light(), 1.5, |theme, name, size, scale| {
            calls
                .borrow_mut()
                .push((theme.to_owned(), name.to_owned(), size, scale));
            if name == "text-x-generic" {
                Some(fallback.clone())
            } else {
                None
            }
        })
    );
    assert_eq!(row.kind, Kind::Files);
    assert!(row.file_icon_visible() && !row.thumbnail_visible());
    assert_eq!(row.file_icon.as_ref(), Some(&fallback));
    assert_eq!(row.file_icon_fill, FillMode::PreserveAspectFit);
    assert_eq!(
        row.file_icon_source_size,
        SizeF {
            width: 24.,
            height: 24.
        }
    );
    assert_eq!(calls.borrow().last().unwrap().1, "text-x-generic");
    assert!(calls.borrow().iter().all(|c| c.2 == 96 && c.3 == 1.5));
    assert_eq!(row.title.text(), "fixture.txt");
    assert_eq!(row.layout(335., 36.).title, r(44., 0., 279., 36.));
    assert!(f.h.store().add(
        &vec![(b"text/plain".to_vec(), b"hello fixture".to_vec())],
        None
    ));
    f.until(|| f.h.model().count() == 3);
    assert!(
        row.bind_with_resolver(view, 0, &Theme::light(), 1., |_, _, _, _| panic!(
            "text rows don't resolve icons"
        ))
    );
    assert_eq!(row.kind, Kind::Text);
    assert!(!row.file_icon_visible() && !row.thumbnail_visible());
    assert_eq!(row.title.text(), "hello fixture");
    assert_eq!(row.layout(335., 36.).title, r(12., 0., 311., 36.));
}

#[cfg(feature = "gpui-content-test")]
#[test]
fn actual_gpui_picker_edit_navigation_overlay_and_row_click_use_source_owner() {
    use gpui::{Bounds, MouseButton, TestApp, WindowBounds, WindowOptions, point, px, size};
    use lawn_compositor::shell::clipboard::picker_content::ClipboardPickerContent;

    let f = Fixture::new();
    f.entries();
    f.h.toggle();
    assert!(f.p.is_open());
    let source = f.p.surface();
    let mut app = TestApp::new();
    app.update(lawn_toolkit::ui::init);
    let mut native = app.open_window_with_options(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                point(px(0.), px(0.)),
                size(px(720.), px(440.)),
            ))),
            ..Default::default()
        },
        |w, cx| ClipboardPickerContent::new(&f.p, w, cx),
    );
    native.draw();
    native.draw();
    native.simulate_input("be");
    app.run_until_parked();
    native.draw();
    assert_eq!(f.p.state.filter(), "be");
    assert_eq!(f.h.model().count(), 1);
    assert_eq!(f.p.state.preview_text().as_deref(), Some("beta"));

    native.simulate_keystrokes("escape");
    app.run_until_parked();
    native.draw();
    assert_eq!(f.p.state.filter(), "");
    assert_eq!(f.h.model().count(), 3);
    native.simulate_keystrokes("down");
    app.run_until_parked();
    native.draw();
    assert_eq!(f.p.state.preview_text().as_deref(), Some("beta"));

    native.simulate_keystrokes("shift-delete");
    app.run_until_parked();
    native.draw();
    assert!(f.p.state.is_confirming_clear());
    native.simulate_input("x");
    assert_eq!(f.p.state.filter(), "");
    native.simulate_keystrokes("escape");
    app.run_until_parked();
    native.draw();
    assert!(!f.p.state.is_confirming_clear());
    assert_eq!(f.h.model().count(), 3);

    // Same real source picker surface/seat, with pointer events addressed to
    // the actual Toolkit recycled row at (12, 65 + 36).
    let p = point(px(100.), px(65. + 36. + 18.));
    native.simulate_mouse_move(point(px(90.), p.y));
    native.simulate_mouse_move(p);
    app.run_until_parked();
    native.draw();
    native.simulate_click(p, MouseButton::Left);
    f.until(|| !f.p.is_open());
    assert_eq!(f.p.surface(), source);
    assert_eq!(f.h.model().title(0), "beta");
    assert_eq!(f.seat.focused_surface(), Some(f.app.surface()));
    assert!(!f.seat.focus_is_borrowed());
}

#[cfg(feature = "gpui-content-test")]
#[test]
fn actual_gpui_picker_scrolls_rejects_recycled_press_and_copies_without_paste() {
    use gpui::{Bounds, MouseButton, TestApp, WindowBounds, WindowOptions, point, px, size};
    use lawn_compositor::shell::clipboard::picker_content::ClipboardPickerContent;

    let f = Fixture::new();
    for n in 0..20 {
        assert!(f.h.store().add(
            &vec![(b"text/plain".to_vec(), format!("entry {n}").into_bytes())],
            None,
        ));
        f.until(|| f.h.model().count() == n + 1);
    }
    f.h.toggle();
    let mut app = TestApp::new();
    app.update(lawn_toolkit::ui::init);
    let mut native = app.open_window_with_options(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                point(px(0.), px(0.)),
                size(px(720.), px(440.)),
            ))),
            ..Default::default()
        },
        |w, cx| ClipboardPickerContent::new(&f.p, w, cx),
    );
    native.draw();
    native.draw();

    native.simulate_scroll(point(px(100.), px(100.)), point(px(0.), px(-144.)));
    app.run_until_parked();
    native.draw();
    native.draw();
    assert!(f.p.state.scroll_position().y > 0.);
    native.simulate_keystrokes("end");
    app.run_until_parked();
    native.draw();
    assert_eq!(f.p.state.current_index(), 19);
    assert_eq!(f.p.state.scroll_position().y, 20. * 36. - 363.);
    native.simulate_keystrokes("home");
    app.run_until_parked();
    native.draw();
    native.draw();
    assert_eq!(f.p.state.current_index(), 0);
    assert_eq!(f.p.state.scroll_position().y, 0.);

    // An asynchronous history insertion while a visible native row is pressed
    // must not paste whichever entry later occupies that recycled row.
    let row = point(px(100.), px(83.));
    native.simulate_mouse_down(row, MouseButton::Left);
    assert!(
        f.h.store()
            .add(&vec![(b"text/plain".to_vec(), b"new entry".to_vec())], None,)
    );
    f.until(|| f.h.model().count() == 21);
    app.run_until_parked();
    native.draw();
    native.simulate_mouse_up(row, MouseButton::Left);
    f.m.event_loop().dispatch().unwrap();
    assert!(f.p.is_open());
    assert_eq!(f.h.model().title(0), "new entry");

    // Copy, unlike paste, restores borrowed focus without generating a
    // synthetic application keypress sequence.
    let before = f.rec.0.borrow().len();
    native.simulate_keystrokes("down shift-enter");
    f.until(|| !f.p.is_open());
    assert_eq!(f.h.model().title(0), "entry 19");
    assert_eq!(f.seat.focused_surface(), Some(f.app.surface()));
    assert_eq!(f.rec.0.borrow().len(), before);
}

#[cfg(feature = "gpui-content-test")]
#[test]
fn actual_gpui_picker_paint_refreshes_source_glass_and_preview_scale() {
    use gpui::{Bounds, TestApp, WindowBounds, WindowOptions, point, px, size};
    use lawn_compositor::{
        compositor::output_scale::OutputScale,
        shell::clipboard::picker_content::ClipboardPickerContent,
    };
    use lawn_toolkit::base::geometry::Size;

    let f = Fixture::new();
    let mut image = Bitmap::new(400, 200, Format::Argb32Premultiplied);
    image.fill(0xff2965a8);
    assert!(f.h.store().add(
        &vec![(b"image/png".to_vec(), image.encode_png().unwrap())],
        None,
    ));
    f.until(|| f.h.model().count() == 1);
    f.h.toggle();
    let pics = &f.p.state.images;
    f.until(|| pics.preview().is_some());
    assert_eq!(pics.preview().unwrap().size(), Size::new(336, 168));

    let mut app = TestApp::new();
    app.update(lawn_toolkit::ui::init);
    let mut native = app.open_window_with_options(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                point(px(0.), px(0.)),
                size(px(720.), px(440.)),
            ))),
            ..Default::default()
        },
        |w, cx| ClipboardPickerContent::new(&f.p, w, cx),
    );
    native.draw();
    let source = f.p.surface();
    let light = popup_glass(0.90, 0.90, 0.92, 0.72);
    let dark = popup_glass(0.10, 0.10, 0.11, 0.75);
    assert_eq!(
        f.d.read(|t| t.surface(source).unwrap().glass().clone()),
        light
    );

    // Theme changes while the picker remains open. Native content paint is
    // executed with the tree already borrowed, just as in the real panel
    // producer; only the same dispatcher's deferred turn may commit glass.
    f.d.mutate(|t| {
        f.dark.set(true);
        // Theme::set_current itself refreshes native GPUI windows, so keep
        // both its automatic paint and the explicit draw inside this
        // source borrow. An idle paint is allowed to apply glass at once.
        app.update(|cx| Theme::set_current(Theme::dark(), cx));
        native.draw();
        assert_eq!(t.surface(source).unwrap().glass(), &light);
    })
    .unwrap();
    assert_eq!(
        f.d.read(|t| t.surface(source).unwrap().glass().clone()),
        dark
    );
    assert!(f.p.is_open());
    assert_eq!(f.seat.focused_surface(), Some(source));

    // Actual source output scale, not TestApp's monitor scale, controls the
    // preview worker. The source buffer was mapped at 1x; no reopen or
    // manual apply_glass/set_scale call is made.
    f.d.mutate(|t| {
        f.wm.set_output_scale(t, OutputScale::from_numerator(240).unwrap());
    })
    .unwrap();
    assert_eq!(f.p.window().borrow().embedded_window().borrow().scale(), 2.);
    native.update(|_, _, cx| cx.notify());
    f.d.mutate(|_| native.draw()).unwrap();
    f.until(|| {
        pics.preview()
            .as_ref()
            .is_some_and(|b| b.size() == Size::new(400, 200))
    });
    assert_eq!(f.h.model().count(), 1);

    // Closing before a queued paint completes must invalidate its source
    // appearance update. Reopening takes the new source theme normally.
    f.d.mutate(|t| {
        f.dark.set(false);
        app.update(|cx| Theme::set_current(Theme::light(), cx));
        native.draw();
        // Prove the new light appearance was queued, not applied while
        // the source frame/tree was borrowed, before retiring the paint.
        assert_eq!(t.surface(source).unwrap().glass(), &dark);
        f.p.close(t);
        assert_eq!(t.surface(source).unwrap().glass(), &dark);
    })
    .unwrap();
    assert!(!f.p.is_open());
    assert_eq!(
        f.d.read(|t| t.surface(source).unwrap().glass().clone()),
        dark
    );
    f.h.toggle();
    assert!(f.p.is_open());
    assert_eq!(
        f.d.read(|t| t.surface(source).unwrap().glass().clone()),
        light
    );
}

#[test]
fn clipboard_paste_queued_retry_and_reentrant_chord_respect_real_session_epoch() {
    use lawn_compositor::session::session_state::SessionState;
    let f = Fixture::new_with_session(true);
    let session = f.session.as_ref().unwrap();
    f.entries();

    // An actual tree-busy posted WM request must not capture a replacement
    // authority after its original deferred call was queued.
    f.rec.0.borrow_mut().clear();
    f.d.mutate(|_| {
        f.wm.send_paste();
        f.h.toggle(); // same tree-busy source callback must retain epoch too
        session.set_sleeping(true);
        session.set_sleeping(false);
    })
    .unwrap();
    f.m.event_loop().dispatch().unwrap();
    assert!(f.rec.0.borrow().is_empty());
    assert!(!f.p.is_open());

    // Exercise the real source history -> borrowed picker close -> WM
    // waiting for held physical keys on every protected session edge.
    for edge in 0..3 {
        f.h.toggle();
        assert!(f.p.is_open());
        f.seat.on_key(1, 28 /* KEY_ENTER */, true);
        f.h.paste(1);
        f.until(|| !f.p.is_open());
        assert!(f.seat.selection().source().is_some());
        match edge {
            0 => {
                assert!(session.request_lock());
                session.notify_frame_presented();
                assert_eq!(session.state(), SessionState::Locked);
                assert!(session.request_unlock());
                session.notify_frame_presented();
            }
            1 => {
                session.set_sleeping(true);
                session.set_sleeping(false);
            }
            _ => {
                session.set_seat_active(false);
                session.set_seat_active(true);
            }
        }
        f.seat.on_key(2, 28 /* KEY_ENTER */, false);
        f.rec.0.borrow_mut().clear();
        let until = Instant::now() + Duration::from_millis(90);
        while Instant::now() < until {
            f.m.event_loop().dispatch().unwrap();
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(f.rec.0.borrow().is_empty());
    }

    // Reauthorization of the plain WM gate cannot happen midway through a
    // synthetic chord when a key delegate synchronously changes the session.
    let s = session.clone();
    let reentered = Rc::new(Cell::new(false));
    let r = reentered.clone();
    *f.rec.1.borrow_mut() = Some(Rc::new(move |code, pressed| {
        if code == ev::KEY_LEFTCTRL && pressed && !r.replace(true) {
            s.set_sleeping(true);
            s.set_sleeping(false);
        }
    }));
    f.wm.send_paste();
    assert!(reentered.get());
    assert_eq!(
        *f.rec.0.borrow(),
        [(ev::KEY_LEFTCTRL, true), (ev::KEY_LEFTCTRL, false),]
    );
    f.rec.1.take();
    f.rec.0.borrow_mut().clear();

    // A fresh actual picker paste still produces the source chord.
    f.h.toggle();
    f.h.paste(1);
    f.until(|| !f.p.is_open() && !f.rec.0.borrow().is_empty());
    assert_eq!(
        *f.rec.0.borrow(),
        [
            (ev::KEY_LEFTCTRL, true),
            (ev::KEY_V, true),
            (ev::KEY_V, false),
            (ev::KEY_LEFTCTRL, false),
        ]
    );
}

#[test]
fn paste_retries_keep_source_deadline_in_same_epoch_but_fresh_epoch_gets_new_wait() {
    let f = Fixture::new_with_session(true);
    let session = f.session.as_ref().unwrap();
    let pump_until = |deadline: Instant| {
        while Instant::now() < deadline {
            f.m.event_loop().dispatch().unwrap();
            std::thread::sleep(Duration::from_millis(2));
        }
    };

    // Like the source, a new explicit request while the held-key retry
    // timer is active replaces the request but cannot extend that timer's
    // original two-second input wait in the SAME session epoch.
    f.seat.on_key(1, 28 /* KEY_ENTER */, true);
    f.rec.0.borrow_mut().clear();
    let first = Instant::now();
    f.wm.send_paste();
    pump_until(first + Duration::from_millis(1000));
    f.wm.send_paste();
    pump_until(first + Duration::from_millis(2110));
    f.seat.on_key(2, 28 /* KEY_ENTER */, false);
    f.rec.0.borrow_mut().clear();
    pump_until(Instant::now() + Duration::from_millis(90));
    assert!(f.rec.0.borrow().is_empty());

    // A fresh action after a real session edge has its own wait budget.
    // Release after the old request would have expired but well before the
    // newly admitted two-second deadline.
    f.seat.on_key(3, 28 /* KEY_ENTER */, true);
    f.rec.0.borrow_mut().clear();
    let second = Instant::now();
    f.wm.send_paste();
    pump_until(second + Duration::from_millis(1000));
    session.set_sleeping(true);
    session.set_sleeping(false);
    f.wm.send_paste();
    pump_until(second + Duration::from_millis(2110));
    f.seat.on_key(4, 28 /* KEY_ENTER */, false);
    f.rec.0.borrow_mut().clear();
    f.until(|| !f.rec.0.borrow().is_empty());
    assert_eq!(
        *f.rec.0.borrow(),
        [
            (ev::KEY_LEFTCTRL, true),
            (ev::KEY_V, true),
            (ev::KEY_V, false),
            (ev::KEY_LEFTCTRL, false),
        ]
    );
}
