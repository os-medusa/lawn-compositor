// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    compositor::{
        shm_pool::ShmPool,
        sub_surface::{SurfaceHierarchy, SurfaceId},
        surface::SurfaceBuffer,
    },
    input::{
        evdev_codes as ev,
        keyboard::Keyboard,
        keyboard_delegate::{KeyboardDelegate, PressedKeys},
        seat::Seat,
        seat_observer::SeatObserver,
        session_gate::SessionGate,
        types::{KeyRepeatSettings, KeyboardModifiers, ShortcutConvention, Timestamp},
    },
    render::texture::PixelFormat,
    scene::{node::NodeRef, scene::Scene},
};
use lawn_toolkit::base::geometry::{Point, Size};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    time::Duration,
};
use xkbcommon::xkb::{self, keysyms::*};
#[derive(Clone, Debug, PartialEq)]
enum Event {
    Layout(String),
    Repeat(KeyRepeatSettings),
    Enter(SurfaceId, Vec<u32>),
    Leave(SurfaceId),
    Key(Timestamp, u32, bool),
    Modifiers(KeyboardModifiers),
}
type KeyHook = Rc<dyn Fn(u32, bool)>;
#[derive(Default)]
struct Recorder {
    acceptable: RefCell<Option<Vec<SurfaceId>>>,
    events: RefCell<Vec<Event>>,
    hook: RefCell<Option<KeyHook>>,
}
impl KeyboardDelegate for Recorder {
    fn can_accept_keyboard_events_for_surface(&self, surface: SurfaceId) -> bool {
        self.acceptable
            .borrow()
            .as_ref()
            .is_none_or(|ids| ids.contains(&surface))
    }
    fn on_keyboard_enter(&self, surface: SurfaceId, keys: &PressedKeys) {
        self.events
            .borrow_mut()
            .push(Event::Enter(surface, keys.keys().copied().collect()));
    }
    fn on_keyboard_leave(&self, surface: SurfaceId) {
        self.events.borrow_mut().push(Event::Leave(surface));
    }
    fn on_keyboard_key(&self, stamp: Timestamp, code: u32, pressed: bool) -> u32 {
        self.events
            .borrow_mut()
            .push(Event::Key(stamp, code, pressed));
        let hook = self.hook.borrow().clone();
        if let Some(hook) = hook {
            hook(code, pressed);
        }
        123
    }
    fn on_keyboard_modifiers(&self, mods: KeyboardModifiers) {
        self.events.borrow_mut().push(Event::Modifiers(mods));
    }
    fn on_key_repeat_settings_changed(&self, settings: KeyRepeatSettings) {
        self.events.borrow_mut().push(Event::Repeat(settings));
    }
    fn on_keyboard_layout_updated(&self, keymap: &str) {
        self.events.borrow_mut().push(Event::Layout(keymap.into()));
    }
}
impl Recorder {
    fn take(&self) -> Vec<Event> {
        std::mem::take(&mut *self.events.borrow_mut())
    }
    fn only_keys(&self) -> Vec<Event> {
        self.events
            .borrow()
            .iter()
            .filter(|e| matches!(e, Event::Key(..)))
            .cloned()
            .collect()
    }
}
#[allow(unsafe_code)]
fn buffer() -> Rc<dyn SurfaceBuffer> {
    use std::{fs::File, os::fd::FromRawFd};
    let fd = unsafe { libc::memfd_create(c"seat-keyboard-test".as_ptr(), libc::MFD_CLOEXEC) };
    assert!(fd >= 0);
    let file = unsafe { File::from_raw_fd(fd) };
    file.set_len(40000).unwrap();
    let pool = ShmPool::create(file.into(), 40000).unwrap();
    Rc::new(
        pool.create_buffer(Size::new(100, 100), 0, 400, PixelFormat::Bgra8888)
            .unwrap(),
    )
}
struct Fixture {
    _scene: Scene,
    tree: Rc<RefCell<SurfaceHierarchy>>,
    seat: Rc<Seat>,
    buffers: Vec<Rc<dyn SurfaceBuffer>>,
}
impl Fixture {
    fn new() -> Self {
        let scene = Scene::default();
        let tree = Rc::new(RefCell::new(SurfaceHierarchy::with_surface_container(
            scene.root(),
        )));
        Self {
            _scene: scene,
            tree,
            seat: Seat::new(),
            buffers: Vec::new(),
        }
    }
    fn surface(&mut self) -> SurfaceId {
        let b = buffer();
        let mut tree = self.tree.borrow_mut();
        let id = tree.create_surface();
        tree.surface_mut(id)
            .unwrap()
            .attach(Some(&b), Point::default());
        tree.commit(id);
        self.buffers.push(b);
        id
    }
    fn keyboard(&self, accepts: Option<Vec<SurfaceId>>) -> (Rc<Keyboard>, Rc<Recorder>) {
        let r = Rc::new(Recorder::default());
        *r.acceptable.borrow_mut() = accepts;
        let k = Keyboard::new(&mut self.tree.borrow_mut(), &self.seat, r.clone());
        (k, r)
    }
    fn focus(&self, id: Option<SurfaceId>, borrowed: bool) {
        self.seat
            .set_focused_surface(&mut self.tree.borrow_mut(), id, borrowed);
    }
}
fn key(stamp: Timestamp, code: u32, pressed: bool) -> Event {
    Event::Key(stamp, code, pressed)
}
fn ids(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| (*n).into()).collect()
}
#[test]
fn original_keyboard_creation_and_focus_modifiers_before_enter() {
    use Event::*;
    let mut f = Fixture::new();
    let s = f.surface();
    let (k, r) = f.keyboard(None);
    let initial = r.take();
    assert_eq!(initial.len(), 2);
    assert!(matches!(&initial[0],Layout(text) if text.contains("xkb_keymap")));
    assert_eq!(initial[1], Repeat(KeyRepeatSettings::default()));
    f.focus(Some(s), false);
    assert_eq!(
        r.take(),
        [Modifiers(KeyboardModifiers::default()), Enter(s, vec![])]
    );
    assert_eq!(k.focused_surface(), Some(s));
    let (k2, r2) = f.keyboard(None);
    assert_eq!(k2.focused_surface(), Some(s));
    assert!(
        matches!(r2.take().as_slice(),[Layout(_),Repeat(_),Modifiers(_),Enter(id,keys)] if *id==s&&keys.is_empty())
    );
    f.focus(None, false);
    assert_eq!(r.take(), [Leave(s)]);
}
#[test]
fn original_held_keys_enter_release_and_duplicate_suppression() {
    use Event::*;
    let mut f = Fixture::new();
    let s = f.surface();
    let (_k, r) = f.keyboard(None);
    r.take();
    f.seat.on_key(1, ev::KEY_A, true);
    f.seat.on_key(2, ev::KEY_LEFTSHIFT, true);
    assert!(r.take().is_empty());
    f.focus(Some(s), false);
    let events = r.take();
    assert!(
        matches!(events.as_slice(),[Modifiers(m),Enter(id,keys)] if m.depressed!=0&&*id==s&&keys==&vec![ev::KEY_A,ev::KEY_LEFTSHIFT])
    );
    f.seat.on_key(3, ev::KEY_A, false);
    assert_eq!(r.take(), [key(3, ev::KEY_A, false)]);
    f.seat.on_key(4, ev::KEY_A, true);
    f.seat.on_key(5, ev::KEY_A, true);
    assert_eq!(r.take(), [key(4, ev::KEY_A, true)]);
    assert_eq!(f.seat.pressed_keys().len(), 2);
}
#[test]
fn original_keys_precede_modifier_notifications_and_group_switch_replays() {
    use Event::*;
    let mut f = Fixture::new();
    let s = f.surface();
    let (_k, r) = f.keyboard(None);
    f.focus(Some(s), false);
    r.take();
    f.seat.on_key(1, ev::KEY_LEFTSHIFT, true);
    assert!(
        matches!(r.take().as_slice(),[Key(1,ev::KEY_LEFTSHIFT,true),Modifiers(m)] if m.depressed!=0)
    );
    let original = f.seat.client_xkb_tracker().keymap();
    assert!(f.seat.set_keyboard_layout("de"));
    assert!(
        matches!(r.take().as_slice(),[Layout(text),Modifiers(m)] if text!=&original&&m.depressed!=0)
    );
    assert!(f.seat.set_keyboard_layouts(&ids(&["us", "ru"]), "us"));
    r.take();
    let keymap = f.seat.client_xkb_tracker().keymap();
    assert!(f.seat.set_keyboard_layouts(&ids(&["us", "ru"]), "ru"));
    assert!(matches!(r.take().as_slice(),[Modifiers(m)] if m.group==1&&m.depressed!=0));
    assert_eq!(f.seat.client_xkb_tracker().keymap(), keymap);
    assert_eq!(
        f.seat.client_xkb_tracker().keysym(ev::KEY_S),
        KEY_Cyrillic_YERU
    );
    f.seat.on_key(2, ev::KEY_LEFTSHIFT, false);
    assert!(
        matches!(r.take().as_slice(),[Key(2,ev::KEY_LEFTSHIFT,false),Modifiers(m)] if m.depressed==0&&m.group==1)
    );
    assert!(!f.seat.set_keyboard_layouts(&ids(&["us", "ru"]), "fr"));
    assert!(!f.seat.set_keyboard_layout("definitely-not-a-layout"));
    assert!(r.take().is_empty());
}
#[test]
fn original_keyboard_owned_focus_destroy_and_repeat_change() {
    use Event::*;
    let mut f = Fixture::new();
    let a = f.surface();
    let b = f.surface();
    let (k, r) = f.keyboard(Some(vec![a]));
    r.take();
    f.focus(Some(b), false);
    assert!(r.take().is_empty());
    f.focus(Some(a), false);
    assert_eq!(k.focused_surface(), Some(a));
    r.take();
    let repeat = KeyRepeatSettings {
        enabled: false,
        delay: Duration::from_millis(300),
        interval: Duration::from_millis(20),
    };
    f.seat.set_key_repeat_settings(repeat);
    f.seat.set_key_repeat_settings(repeat);
    assert_eq!(r.take(), [Repeat(repeat)]);
    f.tree.borrow_mut().destroy_surface(a);
    assert_eq!(k.focused_surface(), None);
    assert_eq!(f.seat.focused_surface(), None);
    assert_eq!(r.take(), [Leave(a)]);
    f.seat.on_key(1, ev::KEY_A, true);
    assert!(r.take().is_empty());
}
#[test]
fn original_borrowed_focus_preserves_old_keyboard_and_only_releases_sent_keys() {
    use Event::*;
    let mut f = Fixture::new();
    let app = f.surface();
    let capture = f.surface();
    let (app_k, a) = f.keyboard(Some(vec![app]));
    let (_cap, b) = f.keyboard(Some(vec![capture]));
    f.focus(Some(app), false);
    a.take();
    b.take();
    f.seat.on_key(1, ev::KEY_LEFTSHIFT, true);
    a.take();
    f.focus(Some(capture), true);
    assert_eq!(app_k.focused_surface(), Some(app));
    assert!(a.take().is_empty());
    assert!(
        matches!(b.take().as_slice(),[Modifiers(m),Enter(id,keys)] if *id==capture&&m.depressed!=0&&keys==&vec![ev::KEY_LEFTSHIFT])
    );
    f.seat.on_key(2, ev::KEY_ESC, true);
    f.seat.on_key(3, ev::KEY_LEFTSHIFT, false);
    f.seat.on_key(4, ev::KEY_ESC, false);
    assert_eq!(a.only_keys(), [key(3, ev::KEY_LEFTSHIFT, false)]);
    assert_eq!(
        b.only_keys(),
        [
            key(2, ev::KEY_ESC, true),
            key(3, ev::KEY_LEFTSHIFT, false),
            key(4, ev::KEY_ESC, false)
        ]
    );
    a.take();
    b.take();
    f.focus(Some(app), false);
    assert!(a.take().is_empty());
    assert_eq!(b.take(), [Leave(capture)]);
    f.seat.on_key(5, ev::KEY_A, true);
    assert_eq!(a.only_keys(), [key(5, ev::KEY_A, true)]);
}
#[test]
fn original_key_that_ends_borrow_remains_with_borrower_even_with_reentrant_focus() {
    let mut f = Fixture::new();
    let app = f.surface();
    let capture = f.surface();
    // Source registers borrower before the other keyboard.
    let (_cap, b) = f.keyboard(Some(vec![capture]));
    let (_app, a) = f.keyboard(Some(vec![app]));
    f.focus(Some(app), false);
    f.focus(Some(capture), true);
    a.take();
    b.take();
    let seat = Rc::downgrade(&f.seat);
    let tree = f.tree.clone();
    *b.hook.borrow_mut() = Some(Rc::new(move |code, pressed| {
        if code == ev::KEY_ESC && pressed {
            if let Some(seat) = seat.upgrade() {
                seat.set_focused_surface(&mut tree.borrow_mut(), Some(app), false);
            }
        }
    }));
    f.seat.on_key(1, ev::KEY_ESC, true);
    assert_eq!(f.seat.focused_surface(), Some(app));
    assert!(a.only_keys().is_empty());
    f.seat.on_key(2, ev::KEY_ESC, false);
    assert!(a.only_keys().is_empty());
    f.seat.on_key(3, ev::KEY_ESC, true);
    assert_eq!(a.only_keys(), [key(3, ev::KEY_ESC, true)]);
}
#[test]
fn original_shared_physical_and_client_maps_survive_translated_held_keys() {
    let mut f = Fixture::new();
    let s = f.surface();
    let (_k, r) = f.keyboard(None);
    f.focus(Some(s), false);
    r.take();
    f.seat.set_shortcut_convention(ShortcutConvention::Command);
    f.seat.on_key(1, ev::KEY_LEFTMETA, true);
    f.seat.on_key(2, ev::KEY_C, true);
    assert!(f.seat.xkb_tracker().modifier_pressed(xkb::MOD_NAME_LOGO));
    assert!(
        f.seat
            .client_xkb_tracker()
            .modifier_pressed(xkb::MOD_NAME_CTRL)
    );
    assert!(f.seat.set_keyboard_layouts(&ids(&["de", "ru"]), "ru"));
    assert!(Rc::ptr_eq(
        &f.seat.xkb_tracker().shared_keymap().unwrap(),
        &f.seat.client_xkb_tracker().shared_keymap().unwrap()
    ));
    assert!(f.seat.xkb_tracker().modifier_pressed(xkb::MOD_NAME_LOGO));
    assert!(
        f.seat
            .client_xkb_tracker()
            .modifier_pressed(xkb::MOD_NAME_CTRL)
    );
    assert_eq!(f.seat.client_xkb_tracker().modifiers().group, 1);
    f.seat.on_key(3, ev::KEY_C, false);
    f.seat.on_key(4, ev::KEY_LEFTMETA, false);
    assert_eq!(f.seat.xkb_tracker().modifiers().depressed, 0);
    assert_eq!(f.seat.client_xkb_tracker().modifiers().depressed, 0);
}
#[test]
fn source_input_method_consumes_matching_release_and_excludes_enter_pressed_keys() {
    let mut f = Fixture::new();
    let s = f.surface();
    let (_k, r) = f.keyboard(None);
    f.focus(Some(s), false);
    r.take();
    f.seat
        .set_input_method_filter(Some(Rc::new(|_, code, pressed| {
            code == ev::KEY_A && pressed
        })));
    f.seat.on_key(1, ev::KEY_A, true);
    assert!(r.only_keys().is_empty());
    assert!(!f.seat.client_pressed_keys().contains_key(&ev::KEY_A));
    // Even if the filter goes away, the press it consumed must not leak a release.
    f.seat.set_input_method_filter(None);
    f.seat.on_key(2, ev::KEY_A, false);
    assert!(r.only_keys().is_empty());
    f.seat.on_key(3, ev::KEY_A, true);
    f.seat.on_key(4, ev::KEY_A, false);
    assert_eq!(
        r.only_keys(),
        [key(3, ev::KEY_A, true), key(4, ev::KEY_A, false)]
    );
}
#[test]
fn source_suppressed_toggle_syncs_locks_and_shutdown_stops_dispatch() {
    let mut f = Fixture::new();
    let s = f.surface();
    let (k, r) = f.keyboard(None);
    f.focus(Some(s), false);
    r.take();
    assert!(f.seat.update_key_state(ev::KEY_CAPSLOCK, true));
    f.seat.suppress_key(ev::KEY_CAPSLOCK);
    f.seat.sync_keyboard_locks();
    assert!(
        f.seat
            .client_xkb_tracker()
            .modifier_active(xkb::MOD_NAME_CAPS)
    );
    f.seat.on_key(2, ev::KEY_CAPSLOCK, false);
    assert!(!f.seat.key_suppressed(ev::KEY_CAPSLOCK));
    assert!(r.only_keys().is_empty());
    f.seat.shutdown(&mut f.tree.borrow_mut());
    f.seat.on_key(3, ev::KEY_A, true);
    assert!(r.only_keys().is_empty());
    k.shutdown(&mut f.tree.borrow_mut());
}
struct Gate;
impl SessionGate for Gate {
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
#[test]
fn source_secure_gate_rejects_focus_and_grab_serials_are_origin_and_button_scoped() {
    let mut f = Fixture::new();
    let a = f.surface();
    let b = f.surface();
    let (_k, r) = f.keyboard(None);
    f.focus(Some(a), false);
    r.take();
    f.seat.set_session_gate(Some(Rc::new(Gate)));
    f.focus(Some(b), false);
    assert_eq!(f.seat.focused_surface(), None);
    assert_eq!(r.take(), [Event::Leave(a)]);
    f.seat.set_session_gate(None);
    f.seat.update_pointer_button_state(ev::BTN_LEFT, true);
    f.seat
        .set_pointer_grab_surface(&mut f.tree.borrow_mut(), Some(a));
    f.seat.record_drag_serial(10, 1);
    assert_eq!(f.seat.drag_serial(Some(a), 10), 1);
    assert_eq!(f.seat.drag_serial(Some(b), 10), 0);
    f.seat.update_pointer_button_state(ev::BTN_LEFT, false);
    assert_eq!(f.seat.drag_serial(Some(a), 10), 0);
    f.seat
        .end_pointer_grab_if_released(&mut f.tree.borrow_mut());
    assert_eq!(f.seat.pointer_grab_surface(), None);
}
#[test]
fn source_observer_removal_during_focus_skips_later_registration() {
    struct Remove {
        seat: Weak<Seat>,
        later: Cell<Option<lawn_compositor::input::seat_observer::SeatObserverId>>,
    }
    impl SeatObserver for Remove {
        fn on_surface_focused(
            &self,
            _: &Seat,
            _: &mut SurfaceHierarchy,
            _: Option<SurfaceId>,
            _: Option<SurfaceId>,
        ) {
            self.seat
                .upgrade()
                .unwrap()
                .remove_observer(self.later.get().unwrap());
        }
    }
    struct Record(Cell<usize>);
    impl SeatObserver for Record {
        fn on_surface_focused(
            &self,
            _: &Seat,
            _: &mut SurfaceHierarchy,
            _: Option<SurfaceId>,
            _: Option<SurfaceId>,
        ) {
            self.0.set(self.0.get() + 1);
        }
    }
    let mut f = Fixture::new();
    let a = f.surface();
    let first = Rc::new(Remove {
        seat: Rc::downgrade(&f.seat),
        later: Cell::new(None),
    });
    let erased: Rc<dyn SeatObserver> = first.clone();
    f.seat.add_observer(&erased);
    let later = Rc::new(Record(Cell::new(0)));
    let erased: Rc<dyn SeatObserver> = later.clone();
    first.later.set(Some(f.seat.add_observer(&erased)));
    f.focus(Some(a), false);
    assert_eq!(later.0.get(), 0);
}

struct RedirectOnce {
    replacement: SurfaceId,
    armed: Cell<bool>,
    return_to_gained: bool,
}
impl SeatObserver for RedirectOnce {
    fn on_surface_focused(
        &self,
        seat: &Seat,
        tree: &mut SurfaceHierarchy,
        gained: Option<SurfaceId>,
        _: Option<SurfaceId>,
    ) {
        if self.armed.replace(false) {
            seat.set_focused_surface(tree, Some(self.replacement), false);
            if self.return_to_gained {
                seat.set_focused_surface(tree, gained, false);
            }
        }
    }
}
#[test]
fn nested_focus_change_is_final_for_later_keyboards() {
    for destroy_focused_surface in [false, true] {
        let mut f = Fixture::new();
        let former = f.surface();
        let replacement = f.surface();
        if destroy_focused_surface {
            f.focus(Some(former), false);
        }
        let redirect: Rc<dyn SeatObserver> = Rc::new(RedirectOnce {
            armed: Cell::new(true),
            return_to_gained: false,
            replacement,
        });
        f.seat.add_observer(&redirect);
        let (_former_keyboard, old) = f.keyboard(Some(vec![former]));
        let (replacement_keyboard, new) = f.keyboard(Some(vec![replacement]));
        if destroy_focused_surface {
            f.tree.borrow_mut().destroy_surface(former);
        } else {
            f.focus(Some(former), false);
        }
        assert_eq!(f.seat.focused_surface(), Some(replacement));
        assert_eq!(replacement_keyboard.focused_surface(), Some(replacement));
        f.seat.on_key(1, ev::KEY_A, true);
        assert!(old.only_keys().is_empty());
        assert_eq!(new.only_keys(), [key(1, ev::KEY_A, true)]);
    }
}

struct Changes(RefCell<Vec<(Option<SurfaceId>, Option<SurfaceId>)>>);
impl SeatObserver for Changes {
    fn on_surface_focused(
        &self,
        _: &Seat,
        _: &mut SurfaceHierarchy,
        gained: Option<SurfaceId>,
        lost: Option<SurfaceId>,
    ) {
        self.0.borrow_mut().push((gained, lost));
    }
}
#[test]
fn returning_to_the_original_target_does_not_replay_the_old_focus_change() {
    let mut f = Fixture::new();
    let a = f.surface();
    let b = f.surface();
    let redirect: Rc<dyn SeatObserver> = Rc::new(RedirectOnce {
        replacement: b,
        armed: Cell::new(true),
        return_to_gained: true,
    });
    f.seat.add_observer(&redirect);
    let changes = Rc::new(Changes(RefCell::default()));
    let observer: Rc<dyn SeatObserver> = changes.clone();
    f.seat.add_observer(&observer);
    f.focus(Some(a), false);
    assert_eq!(*changes.0.borrow(), [(Some(b), None), (Some(a), Some(b))]);
}

#[test]
fn nested_redirect_uses_each_observers_last_delivered_surface() {
    let mut f = Fixture::new();
    let a = f.surface();
    let b = f.surface();
    let c = f.surface();
    let redirect = Rc::new(RedirectOnce {
        replacement: c,
        armed: Cell::new(false),
        return_to_gained: false,
    });
    let observer: Rc<dyn SeatObserver> = redirect.clone();
    f.seat.add_observer(&observer);
    let changes = Rc::new(Changes(RefCell::default()));
    let observer: Rc<dyn SeatObserver> = changes.clone();
    f.seat.add_observer(&observer);
    f.focus(Some(a), false);
    redirect.armed.set(true);
    f.focus(Some(b), false);
    assert_eq!(*changes.0.borrow(), [(Some(a), None), (Some(c), Some(a))]);

    // Subscription itself is silent. Its baseline is the current seat
    // focus, including for a later change in borrowing of the same surface.
    let late = Rc::new(Changes(RefCell::default()));
    let observer: Rc<dyn SeatObserver> = late.clone();
    f.seat.add_observer(&observer);
    assert!(late.0.borrow().is_empty());
    f.focus(Some(c), true);
    f.focus(None, false);
    assert_eq!(*late.0.borrow(), [(Some(c), Some(c)), (None, Some(c))]);
}

#[test]
fn forwarded_key_does_not_cross_a_reentrant_focus_change() {
    let mut f = Fixture::new();
    let app = f.surface();
    let next = f.surface();
    let (_both, first) = f.keyboard(Some(vec![app, next]));
    let (_next, later) = f.keyboard(Some(vec![next]));
    f.focus(Some(app), false);
    first.take();
    later.take();

    let tree = f.tree.clone();
    let seat = Rc::downgrade(&f.seat);
    *first.hook.borrow_mut() = Some(Rc::new(move |_, pressed| {
        if pressed {
            seat.upgrade()
                .unwrap()
                .set_focused_surface(&mut tree.borrow_mut(), Some(next), false);
        }
    }));
    // IME forwarding does not insert a physical key into the enter snapshot.
    f.seat.dispatch_key_to_clients(1, ev::KEY_A, true);
    f.seat.dispatch_key_to_clients(2, ev::KEY_A, false);
    assert_eq!(f.seat.focused_surface(), Some(next));
    assert_eq!(first.only_keys(), [key(1, ev::KEY_A, true)]);
    assert!(later.only_keys().is_empty());

    first.take();
    f.seat.dispatch_key_to_clients(3, ev::KEY_A, true);
    f.seat.dispatch_key_to_clients(4, ev::KEY_A, false);
    let expected = [key(3, ev::KEY_A, true), key(4, ev::KEY_A, false)];
    assert_eq!(first.only_keys(), expected);
    assert_eq!(later.only_keys(), expected);
}
