// SPDX-FileCopyrightText: 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause

use lawn_compositor::shell::shell_window_frame::{
    SharedPanelBuffer, ShellWindowFrame, ShellWindowFrameHost,
};
use std::rc::Rc;

type Size = (i32, i32);
type Rect = (i32, i32, i32, i32);
type Frame = ShellWindowFrame<Texture, Size>;
type Buffer = SharedPanelBuffer<Texture, Size>;

#[derive(Debug, PartialEq, Eq)]
struct Texture {
    size: Size,
    color: u32,
}
#[derive(Debug, PartialEq, Eq)]
enum Call {
    Time(u64),
    Start,
    Shared(bool),
    Attach,
    Damage(Rect),
    Viewport(Size),
    Commit,
    Observe,
    Produced,
}
struct Host {
    calls: Vec<Call>,
    surface: Option<Buffer>,
    pixels: Size,
    next: Option<Rc<Texture>>,
    damage: Vec<Rect>,
    has_window: bool,
    has_host: bool,
    resize_during_frame: Option<Size>,
    hide_during_frame: bool,
}
impl Host {
    fn new(size: Size) -> Self {
        Self {
            calls: Vec::new(),
            surface: None,
            pixels: size,
            next: None,
            damage: Vec::new(),
            has_window: true,
            has_host: true,
            resize_during_frame: None,
            hide_during_frame: false,
        }
    }
    fn next(&mut self, size: Size, color: u32) -> Rc<Texture> {
        let texture = Rc::new(Texture { size, color });
        self.next = Some(texture.clone());
        texture
    }
}
impl ShellWindowFrameHost for Host {
    type Texture = Texture;
    type Size = Size;
    type Rect = Rect;
    type Renderer = ();

    fn size_is_empty(size: Size) -> bool {
        size.0 <= 0 || size.1 <= 0
    }
    fn texture_size(texture: &Texture) -> Size {
        texture.size
    }
    fn has_window(&self) -> bool {
        self.has_window
    }
    fn has_shell_host(&self) -> bool {
        self.has_host
    }
    fn pixel_size(&self) -> Size {
        self.pixels
    }
    fn set_frame_time(&mut self, time: u64) {
        self.calls.push(Call::Time(time));
    }
    fn frame_starting(&mut self, frame: &mut Frame) {
        assert!(frame.is_producing());
        self.calls.push(Call::Start);
        if let Some(size) = self.resize_during_frame.take() {
            frame.set_size(size);
            frame.commit(self); // suppressed while producing, as in Cutefish
        }
    }
    fn shared_texture(
        &mut self,
        frame: &mut Frame,
        _: &mut (),
        dirty: bool,
    ) -> Option<Rc<Texture>> {
        assert!(frame.is_producing());
        self.calls.push(Call::Shared(dirty));
        if self.hide_during_frame {
            frame.set_shown(false);
        }
        self.next.take()
    }
    fn last_damage(&self) -> Vec<Rect> {
        self.damage.clone()
    }
    fn surface_has_buffer(&self) -> bool {
        self.surface.is_some()
    }
    fn attach_buffer(&mut self, buffer: Buffer) {
        self.surface = Some(buffer);
        self.calls.push(Call::Attach);
    }
    fn damage_buffer(&mut self, rect: Rect) {
        self.calls.push(Call::Damage(rect));
    }
    fn set_viewport(&mut self, size: Size) {
        self.calls.push(Call::Viewport(size));
    }
    fn commit_surface(&mut self) {
        self.calls.push(Call::Commit);
    }
    fn observe_window(&mut self) {
        self.calls.push(Call::Observe);
    }
    fn frame_produced(&mut self) {
        self.calls.push(Call::Produced);
    }
}

#[test]
fn first_buffer_before_composition_and_same_size_damage() {
    let size = (100, 50);
    let mut frame = Frame::new(size);
    frame.set_shown(true);
    let mut host = Host::new(size);
    frame.commit(&mut host);
    let buffer = frame.buffer().unwrap();
    assert!(buffer.borrow().texture().is_none());
    assert!(Rc::ptr_eq(&buffer, host.surface.as_ref().unwrap()));

    let first = host.next(size, 0xff0000ff);
    host.damage = vec![(0, 0, 100, 50)];
    host.calls.clear();
    frame.produce_frame(&mut host, &mut (), 1_000_000);
    assert!(Rc::ptr_eq(&buffer, &frame.buffer().unwrap()));
    assert!(Rc::ptr_eq(&first, &buffer.borrow().texture().unwrap()));
    assert_eq!(
        host.calls,
        [
            Call::Time(1_000_000),
            Call::Start,
            Call::Shared(true),
            Call::Attach,
            Call::Damage((0, 0, 100, 50)),
            Call::Viewport(size),
            Call::Commit,
            Call::Observe,
            Call::Produced,
        ]
    );

    let second = host.next(size, 0xff00ff00);
    host.damage = vec![(10, 12, 20, 15), (80, 0, 15, 5)];
    host.calls.clear();
    frame.produce_frame(&mut host, &mut (), 2_000_000);
    assert!(Rc::ptr_eq(&buffer, &frame.buffer().unwrap()));
    assert!(Rc::ptr_eq(&second, &buffer.borrow().texture().unwrap()));
    assert_eq!(
        host.calls,
        [
            Call::Time(2_000_000),
            Call::Start,
            Call::Shared(true),
            Call::Attach,
            Call::Damage((10, 12, 20, 15)),
            Call::Damage((80, 0, 15, 5)),
            Call::Viewport(size),
            Call::Commit,
            Call::Observe,
            Call::Produced,
        ]
    );
}

#[test]
fn popup_resizing_during_its_frame_commits_new_size_and_keeps_old_buffer_alive() {
    // Render-side portion of APopupGrowingInItsOwnFrameShowsItsNewSizeInThatFrame.
    let mut frame = Frame::new((100, 40));
    frame.set_shown(true);
    let mut host = Host::new((100, 40));
    host.next((100, 40), 0xff0000ff);
    frame.produce_frame(&mut host, &mut (), 1);
    let old = frame.buffer().unwrap();
    host.calls.clear();
    host.resize_during_frame = Some((100, 80));
    host.pixels = (100, 80);
    host.next((100, 80), 0xff00ff00);
    host.damage = vec![(0, 0, 100, 80)];
    frame.produce_frame(&mut host, &mut (), 2);
    let new = frame.buffer().unwrap();
    assert!(!Rc::ptr_eq(&old, &new));
    assert_eq!(old.borrow().size(), (100, 40));
    assert_eq!(old.borrow().texture().unwrap().color, 0xff0000ff);
    assert_eq!(new.borrow().size(), (100, 80));
    assert_eq!(new.borrow().texture().unwrap().color, 0xff00ff00);
    assert_eq!(
        host.calls,
        [
            Call::Time(2),
            Call::Start,
            Call::Shared(true),
            Call::Attach,
            Call::Viewport((100, 80)),
            Call::Commit,
            Call::Observe,
            Call::Produced,
        ]
    );
}

#[test]
fn hidden_and_empty_frames_do_not_produce_and_hidden_during_draw_does_not_commit() {
    let mut frame = Frame::new((100, 40));
    let mut host = Host::new((100, 40));
    frame.produce_frame(&mut host, &mut (), 1);
    assert!(host.calls.is_empty());
    frame.set_shown(true);
    frame.set_size((0, 40));
    frame.produce_frame(&mut host, &mut (), 2);
    assert!(host.calls.is_empty());
    frame.set_size((100, 40));
    host.next((100, 40), 0xff0000ff);
    host.hide_during_frame = true;
    frame.produce_frame(&mut host, &mut (), 3);
    assert_eq!(host.calls, [Call::Time(3), Call::Start, Call::Shared(true)]);
    assert!(!frame.shown());
    assert!(!frame.is_producing());
    assert!(frame.buffer().is_none());
}

#[test]
fn missing_texture_is_not_committed_and_detached_buffer_is_reattached() {
    let mut frame = Frame::new((100, 40));
    let mut host = Host::new((100, 40));
    frame.set_shown(true);
    frame.produce_frame(&mut host, &mut (), 1);
    assert!(frame.buffer().is_none());
    assert_eq!(host.calls, [Call::Time(1), Call::Start, Call::Shared(true)]);
    frame.commit(&mut host);
    let original = frame.buffer().unwrap();
    host.surface = None;
    host.calls.clear();
    frame.commit(&mut host);
    assert!(Rc::ptr_eq(&original, host.surface.as_ref().unwrap()));
    assert_eq!(
        host.calls,
        [
            Call::Attach,
            Call::Viewport((100, 40)),
            Call::Commit,
            Call::Observe
        ]
    );
}
