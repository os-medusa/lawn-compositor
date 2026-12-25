// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
use lawn_compositor::{
    compositor::{
        fence_watch::SurfaceDispatcher, shell_buffer::ShellBitmapBuffer, sub_surface::SurfaceId,
        surface::SurfaceBuffer,
    },
    core::main_loop::MainLoop,
    input::{seat::Seat, types::Timestamp},
    scene::{node::Node, scene::Scene},
    shell::shell_drag::{
        ShellDrag, ShellDragHost, ShellDragSource, ShellDropOffer, ShellDropTarget,
    },
};
use lawn_toolkit::{
    base::geometry::{Point, PointF},
    ui::{
        bitmap::{Bitmap, Format},
        drag::{COPY_ACTION, drop_actions},
    },
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::{Duration, Instant},
};
struct Target {
    id: SurfaceId,
    current: RefCell<Option<Rc<ShellDropOffer>>>,
    bytes: Rc<RefCell<Option<Vec<u8>>>>,
}
impl ShellDropTarget for Target {
    fn surface(&self) -> SurfaceId {
        self.id
    }
    fn drag_enter(&self, _: PointF, offer: Rc<ShellDropOffer>, _: u32) -> u32 {
        self.current.replace(Some(offer));
        drop_actions(COPY_ACTION, COPY_ACTION)
    }
    fn drag_motion(&self, _: PointF, _: u32) -> u32 {
        drop_actions(COPY_ACTION, COPY_ACTION)
    }
    fn drag_leave(&self) {}
    fn dropped(&self) -> u32 {
        let bytes = self.bytes.clone();
        self.current.borrow().as_ref().unwrap().read(
            b"text/plain",
            Box::new(move |data| {
                bytes.replace(Some(data));
            }),
        );
        COPY_ACTION
    }
}
struct Host {
    origin: SurfaceId,
    target: Rc<Target>,
    alive: Cell<bool>,
}
impl ShellDragHost for Host {
    fn window_exists(&self, id: SurfaceId) -> bool {
        self.alive.get() && (id == self.origin || id == self.target.id)
    }
    fn target_for_surface(&self, id: SurfaceId) -> Option<Rc<dyn ShellDropTarget>> {
        (id == self.target.id).then(|| self.target.clone() as Rc<dyn ShellDropTarget>)
    }
    fn modifiers(&self) -> u32 {
        0
    }
}
fn wait(main: &MainLoop, check: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(2);
    while !check() {
        main.event_loop().dispatch().unwrap();
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(1));
    }
}
#[test]
fn source_shell_drag_posts_start_and_native_drop_reads_before_finish() {
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    let dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let seat = Seat::new();
    let icon_layer = scene
        .root()
        .add_child(Node::new("drag-icon-layer"))
        .unwrap();
    seat.set_drag_icon_container(Some(icon_layer.clone()));
    let buffers: [Rc<dyn SurfaceBuffer>; 2] = std::array::from_fn(|_| -> Rc<dyn SurfaceBuffer> {
        ShellBitmapBuffer::new(Bitmap::new(100, 100, Format::Rgba8888Premultiplied))
    });
    let ids = dispatcher
        .mutate(|t| {
            [0, 200].map(|x| {
                let id = t.create_surface();
                t.set_surface_position(id, Point::new(x, 0));
                t.surface_mut(id)
                    .unwrap()
                    .attach(Some(&buffers[usize::from(x != 0)]), Point::default());
                t.commit(id);
                id
            })
        })
        .unwrap();
    let bytes = Rc::new(RefCell::new(None));
    let host = Rc::new(Host {
        origin: ids[0],
        target: Rc::new(Target {
            id: ids[1],
            current: RefCell::default(),
            bytes: bytes.clone(),
        }),
        alive: Cell::new(true),
    });
    let drag = ShellDrag::new(
        main.event_loop(),
        dispatcher.clone(),
        seat.clone(),
        host.clone(),
    );
    let finished = Rc::new(Cell::new(None));
    dispatcher
        .mutate(|t| {
            seat.on_pointer_motion(t, Timestamp::default(), PointF::new(10., 10.), None);
            seat.on_pointer_button(
                t,
                Timestamp::default(),
                PointF::new(10., 10.),
                lawn_compositor::input::evdev_codes::BTN_LEFT,
                true,
            );
            let finished = finished.clone();
            assert!(drag.start(
                t,
                ids[0],
                ShellDragSource {
                    mime_types: vec![b"text/plain".to_vec()],
                    actions: COPY_ACTION,
                    icon: Some(Bitmap::new(4, 4, Format::Rgba8888Premultiplied)),
                    icon_scale: 2.,
                    hot_spot: PointF::new(1., 1.),
                    data: Some(Rc::new(|_| b"native drop".to_vec())),
                    on_finished: Some(Box::new(move |action| finished.set(Some(action))))
                }
            ));
            assert!(!seat.drag().active());
        })
        .unwrap();
    wait(&main, || seat.drag().active());
    assert_eq!(icon_layer.with(|node| node.children().len()), Some(1));
    dispatcher
        .mutate(|t| {
            seat.on_pointer_motion(t, Timestamp::default(), PointF::new(220., 10.), None);
            assert_eq!(drag.target(), Some(ids[1]));
            seat.on_pointer_button(
                t,
                Timestamp::default(),
                PointF::new(220., 10.),
                lawn_compositor::input::evdev_codes::BTN_LEFT,
                false,
            );
            assert!(finished.get().is_none());
        })
        .unwrap();
    wait(&main, || finished.get() == Some(COPY_ACTION));
    wait(&main, || {
        icon_layer
            .with(|node| node.children().is_empty())
            .unwrap_or(false)
    });
    assert_eq!(bytes.borrow().as_deref(), Some(b"native drop".as_slice()));
    host.alive.set(false);
    let rejected = Rc::new(Cell::new(None));
    dispatcher
        .mutate(|t| {
            let rejected = rejected.clone();
            assert!(drag.start(
                t,
                ids[0],
                ShellDragSource {
                    mime_types: vec![],
                    actions: 0,
                    icon: None,
                    icon_scale: 1.,
                    hot_spot: PointF::default(),
                    data: None,
                    on_finished: Some(Box::new(move |action| rejected.set(Some(action))))
                }
            ));
        })
        .unwrap();
    wait(&main, || rejected.get() == Some(0));
}
