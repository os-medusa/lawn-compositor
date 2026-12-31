// Copyright 2018 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
// Upstream: chromium/src/components/exo/wayland/shell_unittest.cc and
// chromium/src/components/exo/xdg_shell_surface_unittest.cc, through a real
// Wayland native socketpair rather than Exo's test client.
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
// Native socketpair regression of Cutefish's xdg_shell_protocol_test.cpp.
use lawn_compositor::{
    compositor::fence_watch::SurfaceDispatcher,
    core::main_loop::MainLoop,
    input::{evdev_codes as ev, seat::Seat, types::Timestamp},
    scene::{scene::Scene, window_animation::WindowAnimation},
    wayland::{
        protocols::{
            ProtocolState,
            status_item::create_status_item_global,
            wl_compositor::create_compositor_global,
            wl_data_device_manager::create_data_device_manager_global,
            wl_seat::create_seat_global,
            wl_shm::create_shm_global,
            wl_subcompositor::create_subcompositor_global,
            xdg_activation::{
                TOKEN_LIFETIME, XdgActivation, create_xdg_activation_global_with_lifetime,
            },
            xdg_decoration::create_xdg_decoration_global,
            xdg_dialog::create_xdg_dialog_global,
            xdg_foreign::create_xdg_foreign_globals,
            xdg_shell::create_xdg_shell_global,
            xdg_toplevel_drag::create_xdg_toplevel_drag_global,
        },
        server::Server,
    },
    wm::{
        types::{Insets, InsetsExt, ResizeEdge, WindowStateType, center_pixel},
        window::Window,
        window_frame::{FrameArea, FrameProvider, WindowFrame},
        window_manager::WindowManager,
        window_modality_controller::modal_transient,
    },
};
use lawn_toolkit::base::geometry::{Point, PointF, Rect, Size};
use std::{
    fs::File,
    os::{fd::AsFd, unix::net::UnixStream},
    rc::Rc,
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle,
    backend::{ObjectId, WaylandError},
    globals::{GlobalList, GlobalListContents, registry_queue_init},
    protocol::{
        wl_buffer, wl_callback, wl_compositor, wl_data_device, wl_data_device_manager,
        wl_data_offer, wl_data_source, wl_output, wl_pointer, wl_registry, wl_seat, wl_shm,
        wl_shm_pool, wl_subcompositor, wl_subsurface, wl_surface, wl_touch,
    },
};
use wayland_protocols::xdg::shell::client::{
    xdg_popup as popup, xdg_positioner as pos, xdg_surface as xs, xdg_toplevel as top,
    xdg_wm_base as base,
};
use wayland_protocols::xdg::{
    activation::v1::client::{xdg_activation_token_v1 as act_token, xdg_activation_v1 as act},
    decoration::zv1::client::{
        zxdg_decoration_manager_v1 as dec_manager, zxdg_toplevel_decoration_v1 as dec,
    },
    dialog::v1::client::{xdg_dialog_v1 as dialog, xdg_wm_dialog_v1 as dialog_manager},
    foreign::zv2::client::{
        zxdg_exported_v2 as foreign_exported, zxdg_exporter_v2 as foreign_exporter,
        zxdg_imported_v2 as foreign_imported, zxdg_importer_v2 as foreign_importer,
    },
    toplevel_drag::v1::client::{
        xdg_toplevel_drag_manager_v1 as td_manager, xdg_toplevel_drag_v1 as td,
    },
};

mod placement_wire {
    #![allow(
        dead_code,
        non_camel_case_types,
        unused_unsafe,
        unused_variables,
        non_upper_case_globals,
        non_snake_case,
        unused_imports,
        missing_docs,
        clippy::all
    )]
    use wayland_client;
    use wayland_client::protocol::*;
    pub mod __interfaces {
        use wayland_client::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/cutefish-window-placement-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("protocols/cutefish-window-placement-v1.xml");
}
impl Dispatch<placement_wire::cutefish_window_placement_v1::CutefishWindowPlacementV1, ()>
    for State
{
    fn event(
        s: &mut Self,
        _: &placement_wire::cutefish_window_placement_v1::CutefishWindowPlacementV1,
        e: placement_wire::cutefish_window_placement_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let placement_wire::cutefish_window_placement_v1::Event::Position { surface, x, y } = e;
        s.events
            .push(Event::Placement(surface.id().protocol_id(), x, y));
    }
}
mod status_wire {
    #![allow(
        dead_code,
        non_camel_case_types,
        unused_unsafe,
        unused_variables,
        non_upper_case_globals,
        non_snake_case,
        unused_imports,
        missing_docs,
        clippy::all
    )]
    use wayland_client;
    use wayland_client::protocol::*;
    use wayland_protocols::xdg::shell::client::*;
    pub mod __interfaces {
        use wayland_client::protocol::__interfaces::*;
        use wayland_protocols::xdg::shell::client::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/cutefish-status-item-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("protocols/cutefish-status-item-v1.xml");
}
use status_wire::{
    cutefish_status_item_manager_v1 as status_manager, cutefish_status_item_v1 as status,
};
impl Dispatch<status::CutefishStatusItemV1, ()> for State {
    fn event(
        s: &mut Self,
        r: &status::CutefishStatusItemV1,
        e: status::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let id = r.id().protocol_id();
        match e {
            status::Event::Configure {
                serial,
                height,
                max_width,
            } => s
                .events
                .push(Event::StatusConfigure(id, serial, height, max_width)),
            status::Event::Appearance {
                appearance,
                foreground,
            } => s
                .events
                .push(Event::StatusAppearance(id, appearance.into(), foreground)),
            status::Event::Highlight { highlighted } => {
                s.events.push(Event::StatusHighlight(id, highlighted))
            }
            status::Event::Placed {
                x,
                y,
                width,
                height,
            } => s.events.push(Event::StatusPlaced(id, x, y, width, height)),
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
enum Event {
    Ping(u32),
    Configure(u32, u32),
    Top(u32, i32, i32, Vec<u32>),
    Bounds(u32, i32, i32),
    Caps(u32, Vec<u32>),
    Close(u32),
    Popup(u32, i32, i32, i32, i32),
    Repositioned(u32, u32),
    Done(u32),
    Enter(u32),
    Press(u32),
    Touch(u32, i32),
    Decoration(u32, u32),
    Token(u32, String),
    ExportHandle(u32, String),
    ImportDestroyed(u32),
    Placement(u32, i32, i32),
    DndEnter(u32, u32),
    DndDrop,
    DndPerformed,
    DndCancelled,
    DndFinished,
    StatusConfigure(u32, u32, i32, i32),
    StatusAppearance(u32, u32, u32),
    StatusHighlight(u32, u32),
    StatusPlaced(u32, i32, i32, i32, i32),
    Idle(u32, bool),
    ForeignListed(u32),
    ForeignIdentifier(u32, String),
    ForeignTitle(u32, String),
    ForeignApp(u32, String),
    ForeignDone(u32),
    ForeignClosed(u32),
    ForeignFinished,
    TaskAvailable(u32),
    TaskLayerConfig(u32, u32, u32),
    TaskState(u32, u32, u32),
    TaskResult(u32, u32),
    TaskClosed(u32),
    PreviewImage(u32),
    PreviewWithdrawn(u32),
    PreviewClosed(u32),
    MenuWillOpen(u32, u32),
    MenuClosed(u32),
    MenuActivated(u32, u32),
}
// Full task wire observations are kept separately from the legacy Event
// projection, so existing v1/v2 event assertions retain their meaning.
#[derive(Debug, Clone, PartialEq, Eq)]
enum TaskObservation {
    State {
        id: u32,
        flags: u32,
        desk: u32,
        output: String,
    },
    Application {
        id: u32,
        owner: u64,
        badge: u32,
        revision: u32,
        has_menu: u32,
        rows: Vec<u8>,
    },
    Done(u32),
    Closed(u32),
}
// Preserve exact client object identities (not reusable numeric wire IDs)
// for one-shot response/extension lineage. Keep these separate from v1/v2's
// existing legacy event projection.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RosterRow {
    cookie: u32,
    toplevel: ObjectId,
    task: ObjectId,
    identifier: String,
    title: String,
    app_id: String,
    flags: u32,
    desk: u32,
    output: String,
    installed_app_id: String,
}
#[derive(Debug, Clone, PartialEq, Eq)]
enum RosterObservation {
    Begin {
        cookie: u32,
        revision: u64,
        count: u32,
    },
    Row(RosterRow),
    Done {
        cookie: u32,
        revision: u64,
        status: task_manager::RosterStatus,
    },
}
#[derive(Default)]
struct State {
    events: Vec<Event>,
    task_observations: Vec<TaskObservation>,
    roster_observations: Vec<RosterObservation>,
    foreign_list_announcements: Vec<(ObjectId, ObjectId)>,
    frames: Vec<u32>,
    output_name: Option<String>,
    output_mode: Option<(i32, i32, i32)>,
    drag_offer: Option<wl_data_offer::WlDataOffer>,
    foreign_handles: Vec<toplevel_handle::ExtForeignToplevelHandleV1>,
}
impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
macro_rules! no_events {
    ($m:ident,$t:ident) => {
        impl Dispatch<$m::$t, ()> for State {
            fn event(
                _: &mut Self,
                _: &$m::$t,
                _: $m::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
    };
}
no_events!(wl_compositor, WlCompositor);
no_events!(wl_surface, WlSurface);
no_events!(wl_shm, WlShm);
no_events!(wl_shm_pool, WlShmPool);
no_events!(wl_buffer, WlBuffer);
no_events!(wl_subcompositor, WlSubcompositor);
no_events!(wl_subsurface, WlSubsurface);
no_events!(pos, XdgPositioner);
no_events!(wl_data_device_manager, WlDataDeviceManager);
no_events!(wl_data_offer, WlDataOffer);
no_events!(td_manager, XdgToplevelDragManagerV1);
no_events!(td, XdgToplevelDragV1);
no_events!(status_manager, CutefishStatusItemManagerV1);
impl Dispatch<wl_data_device::WlDataDevice, ()> for State {
    fn event(
        s: &mut Self,
        _: &wl_data_device::WlDataDevice,
        event: wl_data_device::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_device::Event::Enter {
                serial,
                surface,
                id,
                ..
            } => {
                s.events
                    .push(Event::DndEnter(serial, surface.id().protocol_id()));
                s.drag_offer = id;
            }
            wl_data_device::Event::Drop => s.events.push(Event::DndDrop),
            _ => {}
        }
    }
    wayland_client::event_created_child!(State,wl_data_device::WlDataDevice,[0=>(wl_data_offer::WlDataOffer,())]);
}
impl Dispatch<wl_data_source::WlDataSource, ()> for State {
    fn event(
        s: &mut Self,
        _: &wl_data_source::WlDataSource,
        event: wl_data_source::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_data_source::Event::DndDropPerformed => s.events.push(Event::DndPerformed),
            wl_data_source::Event::DndFinished => s.events.push(Event::DndFinished),
            wl_data_source::Event::Cancelled => s.events.push(Event::DndCancelled),
            _ => {}
        }
    }
}
no_events!(wl_seat, WlSeat);
no_events!(dec_manager, ZxdgDecorationManagerV1);
no_events!(dialog_manager, XdgWmDialogV1);
no_events!(dialog, XdgDialogV1);
no_events!(act, XdgActivationV1);
no_events!(foreign_exporter, ZxdgExporterV2);
no_events!(foreign_importer, ZxdgImporterV2);
impl Dispatch<foreign_exported::ZxdgExportedV2, ()> for State {
    fn event(
        s: &mut Self,
        r: &foreign_exported::ZxdgExportedV2,
        e: foreign_exported::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let foreign_exported::Event::Handle { handle } = e {
            s.events
                .push(Event::ExportHandle(r.id().protocol_id(), handle));
        }
    }
}
impl Dispatch<foreign_imported::ZxdgImportedV2, ()> for State {
    fn event(
        s: &mut Self,
        r: &foreign_imported::ZxdgImportedV2,
        e: foreign_imported::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let foreign_imported::Event::Destroyed = e {
            s.events.push(Event::ImportDestroyed(r.id().protocol_id()));
        }
    }
}
impl Dispatch<act_token::XdgActivationTokenV1, ()> for State {
    fn event(
        s: &mut Self,
        r: &act_token::XdgActivationTokenV1,
        e: act_token::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let act_token::Event::Done { token } = e {
            s.events.push(Event::Token(r.id().protocol_id(), token));
        }
    }
}
impl Dispatch<dec::ZxdgToplevelDecorationV1, ()> for State {
    fn event(
        s: &mut Self,
        r: &dec::ZxdgToplevelDecorationV1,
        e: dec::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let dec::Event::Configure { mode } = e {
            s.events
                .push(Event::Decoration(r.id().protocol_id(), mode.into()));
        }
    }
}
impl Dispatch<wl_pointer::WlPointer, ()> for State {
    fn event(
        s: &mut Self,
        _: &wl_pointer::WlPointer,
        e: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match e {
            wl_pointer::Event::Enter { serial, .. } => s.events.push(Event::Enter(serial)),
            wl_pointer::Event::Button {
                serial,
                state: wayland_client::WEnum::Value(wl_pointer::ButtonState::Pressed),
                ..
            } => s.events.push(Event::Press(serial)),
            _ => {}
        }
    }
}
impl Dispatch<wl_touch::WlTouch, ()> for State {
    fn event(
        s: &mut Self,
        _: &wl_touch::WlTouch,
        e: wl_touch::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_touch::Event::Down { serial, id, .. } = e {
            s.events.push(Event::Touch(serial, id));
        }
    }
}
fn words(v: Vec<u8>) -> Vec<u32> {
    v.chunks_exact(4)
        .map(|x| u32::from_ne_bytes(x.try_into().unwrap()))
        .collect()
}
impl Dispatch<base::XdgWmBase, ()> for State {
    fn event(
        s: &mut Self,
        _: &base::XdgWmBase,
        e: base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let base::Event::Ping { serial } = e {
            s.events.push(Event::Ping(serial));
        }
    }
}
impl Dispatch<xs::XdgSurface, ()> for State {
    fn event(
        s: &mut Self,
        r: &xs::XdgSurface,
        e: xs::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xs::Event::Configure { serial } = e {
            s.events
                .push(Event::Configure(r.id().protocol_id(), serial));
        }
    }
}
impl Dispatch<top::XdgToplevel, ()> for State {
    fn event(
        s: &mut Self,
        r: &top::XdgToplevel,
        e: top::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let id = r.id().protocol_id();
        match e {
            top::Event::Configure {
                width,
                height,
                states,
            } => s.events.push(Event::Top(id, width, height, words(states))),
            top::Event::ConfigureBounds { width, height } => {
                s.events.push(Event::Bounds(id, width, height))
            }
            top::Event::WmCapabilities { capabilities } => {
                s.events.push(Event::Caps(id, words(capabilities)))
            }
            top::Event::Close => s.events.push(Event::Close(id)),
            _ => {}
        }
    }
}
impl Dispatch<popup::XdgPopup, ()> for State {
    fn event(
        s: &mut Self,
        r: &popup::XdgPopup,
        e: popup::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let id = r.id().protocol_id();
        match e {
            popup::Event::Configure {
                x,
                y,
                width,
                height,
            } => s.events.push(Event::Popup(id, x, y, width, height)),
            popup::Event::Repositioned { token } => s.events.push(Event::Repositioned(id, token)),
            popup::Event::PopupDone => s.events.push(Event::Done(id)),
            _ => {}
        }
    }
}
struct Client {
    q: EventQueue<State>,
    state: State,
    co: wl_compositor::WlCompositor,
    shm: wl_shm::WlShm,
    base: base::XdgWmBase,
    sub: wl_subcompositor::WlSubcompositor,
    seat: wl_seat::WlSeat,
    decorations: dec_manager::ZxdgDecorationManagerV1,
    dialogs: dialog_manager::XdgWmDialogV1,
    activation: act::XdgActivationV1,
    globals: GlobalList,
    exporter: foreign_exporter::ZxdgExporterV2,
    importer: foreign_importer::ZxdgImporterV2,
    drag_manager: td_manager::XdgToplevelDragManagerV1,
    data_manager: wl_data_device_manager::WlDataDeviceManager,
    status_manager: status_manager::CutefishStatusItemManagerV1,
}
struct Top {
    surface: wl_surface::WlSurface,
    x: xs::XdgSurface,
    t: top::XdgToplevel,
}
impl Client {
    fn new(peer: UnixStream) -> Self {
        let con = Connection::from_socket(peer).unwrap();
        let (g, q) = registry_queue_init::<State>(&con).unwrap();
        let qh = q.handle();
        Self {
            q,
            state: State::default(),
            co: g.bind(&qh, 4..=4, ()).unwrap(),
            shm: g.bind(&qh, 1..=1, ()).unwrap(),
            base: g.bind(&qh, 6..=6, ()).unwrap(),
            sub: g.bind(&qh, 1..=1, ()).unwrap(),
            seat: g.bind(&qh, 7..=7, ()).unwrap(),
            decorations: g.bind(&qh, 1..=1, ()).unwrap(),
            dialogs: g.bind(&qh, 1..=1, ()).unwrap(),
            activation: g.bind(&qh, 1..=1, ()).unwrap(),
            exporter: g.bind(&qh, 1..=1, ()).unwrap(),
            importer: g.bind(&qh, 1..=1, ()).unwrap(),
            drag_manager: g.bind(&qh, 1..=1, ()).unwrap(),
            data_manager: g.bind(&qh, 3..=3, ()).unwrap(),
            status_manager: g.bind(&qh, 1..=1, ()).unwrap(),
            globals: g,
        }
    }
    fn sync(&mut self) {
        self.q.roundtrip(&mut self.state).unwrap();
    }
    fn error(&mut self) -> u32 {
        match self.q.roundtrip(&mut self.state) {
            Err(wayland_client::DispatchError::Backend(WaylandError::Protocol(e))) => e.code,
            e => panic!("expected protocol error, got {e:?}"),
        }
    }
    fn make_surface(&self) -> (wl_surface::WlSurface, xs::XdgSurface) {
        let s = self.co.create_surface(&self.q.handle(), ());
        let x = self.base.get_xdg_surface(&s, &self.q.handle(), ());
        (s, x)
    }
    fn top(&self) -> Top {
        let (surface, x) = self.make_surface();
        let t = x.get_toplevel(&self.q.handle(), ());
        Top { surface, x, t }
    }
    fn serial(&self, x: &xs::XdgSurface) -> u32 {
        let wanted = x.id().protocol_id();
        self.state
            .events
            .iter()
            .rev()
            .find_map(|e| match e {
                Event::Configure(id, s) if *id == wanted => Some(*s),
                _ => None,
            })
            .unwrap()
    }
    fn top_state(&self, t: &top::XdgToplevel) -> (i32, i32, Vec<u32>) {
        let wanted = t.id().protocol_id();
        self.state
            .events
            .iter()
            .rev()
            .find_map(|e| match e {
                Event::Top(id, w, h, s) if *id == wanted => Some((*w, *h, s.clone())),
                _ => None,
            })
            .unwrap()
    }
    fn buffer(&self, w: i32, h: i32) -> wl_buffer::WlBuffer {
        let len = w * h * 4;
        let fd =
            rustix::fs::memfd_create("xdg-shell-wire", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
        let f = File::from(fd);
        f.set_len(len as u64).unwrap();
        let qh = self.q.handle();
        let p = self.shm.create_pool(f.as_fd(), len, &qh, ());
        let b = p.create_buffer(0, w, h, w * 4, wl_shm::Format::Argb8888, &qh, ());
        p.destroy();
        b
    }
    fn ack_attach(&mut self, s: &wl_surface::WlSurface, x: &xs::XdgSurface, w: i32, h: i32) {
        x.ack_configure(self.serial(x));
        let b = self.buffer(w, h);
        s.attach(Some(&b), 0, 0);
        s.damage(0, 0, w, h);
        s.commit();
        self.sync();
    }
    fn map(&mut self, w: i32, h: i32) -> Top {
        let t = self.top();
        t.surface.commit();
        self.sync();
        self.ack_attach(&t.surface, &t.x, w, h);
        t
    }
    fn activation_token(
        &mut self,
        source: Option<&wl_surface::WlSurface>,
        serial: Option<u32>,
    ) -> String {
        let t = self.activation.get_activation_token(&self.q.handle(), ());
        if let Some(source) = source {
            t.set_surface(source);
        }
        if let Some(serial) = serial {
            t.set_serial(serial, &self.seat);
        }
        t.set_app_id("not.identity.proof".into());
        t.commit();
        self.sync();
        let id = t.id().protocol_id();
        let value = self
            .state
            .events
            .iter()
            .rev()
            .find_map(|e| match e {
                Event::Token(i, s) if *i == id => Some(s.clone()),
                _ => None,
            })
            .unwrap();
        assert!(lawn_toolkit::base::uuid::Uuid::parse(&value).is_some());
        t.destroy();
        value
    }
    fn rebind_activation(&mut self) {
        self.activation.destroy();
        self.activation = self.globals.bind(&self.q.handle(), 1..=1, ()).unwrap();
    }
    fn data_source(&self) -> wl_data_source::WlDataSource {
        let source = self.data_manager.create_data_source(&self.q.handle(), ());
        source.offer("application/x-cutefish-tab".into());
        source.set_actions(wl_data_device_manager::DndAction::Move);
        source
    }
    fn press_serial(&self) -> u32 {
        self.state
            .events
            .iter()
            .rev()
            .find_map(|event| {
                if let Event::Press(serial) = event {
                    Some(*serial)
                } else {
                    None
                }
            })
            .unwrap()
    }
    fn status_serial(&self, item: &status::CutefishStatusItemV1) -> u32 {
        let id = item.id().protocol_id();
        self.state
            .events
            .iter()
            .rev()
            .find_map(|e| match e {
                Event::StatusConfigure(i, s, ..) if *i == id => Some(*s),
                _ => None,
            })
            .unwrap()
    }
    fn checkpoint(&mut self, tx: &Sender<()>, go: &Receiver<()>) {
        self.sync();
        tx.send(()).unwrap();
        go.recv().unwrap();
    }
}
struct Fixture {
    main: MainLoop,
    server: Rc<Server<ProtocolState>>,
    dispatcher: SurfaceDispatcher,
    manager: Rc<WindowManager>,
    seat: Rc<Seat>,
    activation: Rc<XdgActivation>,
    _scene: Option<Scene>,
}
impl Fixture {
    fn new() -> Self {
        Self::with_scene(false)
    }
    fn with_scene(scene: bool) -> Self {
        Self::with_lifetime(scene, TOKEN_LIFETIME)
    }
    fn with_lifetime(scene: bool, lifetime: Duration) -> Self {
        let main = MainLoop::new().unwrap();
        let scene = scene.then(Scene::default);
        let dispatcher = if let Some(scene) = &scene {
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root())
        } else {
            SurfaceDispatcher::new(main.event_loop().clone())
        };
        let seat = Seat::new();
        let manager = WindowManager::new(
            dispatcher.clone(),
            main.event_loop().clone(),
            Some(seat.clone()),
        );
        dispatcher
            .mutate(|t| manager.set_output_bounds(t, Rect::new(0, 0, 1280, 800)))
            .unwrap();
        let server = ProtocolState::create_server(dispatcher.clone(), false).unwrap();
        create_compositor_global(&server.handle());
        create_shm_global(&server.handle());
        create_subcompositor_global(&server.handle());
        create_seat_global(&server, seat.clone()).unwrap();
        create_data_device_manager_global(&server, &seat).unwrap();
        create_xdg_toplevel_drag_global(&server, &manager).unwrap();
        create_status_item_global(&server, manager.status_items()).unwrap();
        create_xdg_shell_global(&server, &manager, Duration::from_millis(30)).unwrap();
        create_xdg_decoration_global(&server.handle());
        create_xdg_dialog_global(&server.handle());
        create_xdg_foreign_globals(&server.handle());
        let (_, activation) =
            create_xdg_activation_global_with_lifetime(&server, &manager, &seat, lifetime).unwrap();
        Self {
            main,
            server,
            dispatcher,
            manager,
            seat,
            activation,
            _scene: scene,
        }
    }
    fn peer(&self) -> UnixStream {
        let (s, c) = UnixStream::pair().unwrap();
        self.server.insert_client(s).unwrap();
        c
    }
    fn tick(&self) {
        self.server.dispatch(Duration::ZERO).unwrap();
        self.server.flush().unwrap();
        self.main.event_loop().dispatch().unwrap();
        thread::yield_now();
    }
    fn recv<T>(&self, rx: &Receiver<T>) -> T {
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            match rx.try_recv() {
                Ok(v) => return v,
                Err(mpsc::TryRecvError::Disconnected) => panic!("wire peer failed"),
                Err(mpsc::TryRecvError::Empty) => {}
            }
            assert!(Instant::now() < until, "wire timeout");
            self.tick();
        }
    }
    fn only(&self) -> Rc<Window> {
        let w = self.manager.windows();
        assert_eq!(w.len(), 1);
        w[0].clone()
    }
    fn drain(&self) {
        let until = Instant::now() + Duration::from_secs(2);
        while self.server.tracked_client_count() != 0 {
            assert!(Instant::now() < until);
            self.tick();
        }
    }
}
#[test]
fn native_initial_configure_capability_order_map_metadata_and_state() {
    let f = Fixture::new();
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let t = c.top();
        let id = t.t.id().protocol_id();
        let xid = t.x.id().protocol_id();
        assert_eq!(c.base.version(), 6);
        t.t.set_title("Document".into());
        t.t.set_app_id("org.medusa.test".into());
        t.surface.commit();
        c.checkpoint(&tx, &permit);
        assert_eq!(
            c.state.events[..3],
            [
                Event::Caps(id, vec![2, 3, 4]),
                Event::Bounds(id, 1280, 800),
                Event::Top(id, 0, 0, vec![])
            ]
        );
        assert!(matches!(c.state.events[3],Event::Configure(i,_) if i==xid));
        c.ack_attach(&t.surface, &t.x, 300, 200);
        c.checkpoint(&tx, &permit);
        assert!(
            c.top_state(&t.t)
                .2
                .contains(&(top::State::Activated as u32))
        );
        t.t.set_min_size(300, 200);
        t.t.set_max_size(300, 200);
        t.surface.commit();
        c.checkpoint(&tx, &permit);
        assert!(c.state.events.contains(&Event::Caps(id, vec![3, 4])));
        t.t.set_max_size(0, 0);
        t.surface.commit();
        c.sync();
        t.t.set_maximized();
        c.checkpoint(&tx, &permit);
        assert_eq!(c.top_state(&t.t).0, 1280);
        assert!(
            c.top_state(&t.t)
                .2
                .contains(&(top::State::Maximized as u32))
        );
        t.t.set_fullscreen(None);
        c.checkpoint(&tx, &permit);
        let s = c.top_state(&t.t).2;
        assert!(
            s.contains(&(top::State::Fullscreen as u32))
                && s.contains(&(top::State::Maximized as u32))
        );
        t.t.unset_fullscreen();
        c.sync();
        assert!(
            c.top_state(&t.t)
                .2
                .contains(&(top::State::Maximized as u32))
        );
        t.t.set_minimized();
        c.checkpoint(&tx, &permit);
        assert!(
            c.top_state(&t.t)
                .2
                .contains(&(top::State::Suspended as u32))
        );
        t.t.destroy();
        t.x.destroy();
        t.surface.destroy();
        c.base.destroy();
        c.sync();
        tx.send(()).unwrap();
    });
    f.recv(&rx);
    assert!(f.manager.windows().is_empty());
    go.send(()).unwrap();
    f.recv(&rx);
    let w = f.only();
    assert_eq!(w.bounds().size(), Size::new(300, 200));
    assert!(w.is_active());
    assert_eq!(w.title(), "Document");
    assert_eq!(w.application_id(), "org.medusa.test");
    go.send(()).unwrap();
    f.recv(&rx);
    assert_eq!(w.minimum_size(), Size::new(300, 200));
    assert_eq!(w.maximum_size(), Size::new(300, 200));
    go.send(()).unwrap();
    f.recv(&rx);
    assert_eq!(w.state_type(), WindowStateType::Maximized);
    go.send(()).unwrap();
    f.recv(&rx);
    assert_eq!(w.state_type(), WindowStateType::Fullscreen);
    go.send(()).unwrap();
    f.recv(&rx);
    assert_eq!(w.state_type(), WindowStateType::Minimized);
    assert!(!w.is_visible());
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(f.manager.windows().is_empty());
    client.join().unwrap();
    f.drain();
}
#[test]
fn native_popup_relative_configure_reposition_ack_and_parent_lifetime() {
    let f = Fixture::new();
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let parent = c.map(400, 300);
        c.checkpoint(&tx, &permit);
        let (s, x) = c.make_surface();
        let p = c.base.create_positioner(&c.q.handle(), ());
        p.set_size(120, 90);
        p.set_anchor_rect(20, 40, 1, 1);
        p.set_anchor(pos::Anchor::BottomLeft);
        p.set_gravity(pos::Gravity::BottomRight);
        let popup = x.get_popup(Some(&parent.x), &p, &c.q.handle(), ());
        let id = popup.id().protocol_id();
        s.commit();
        c.sync();
        assert!(c.state.events.contains(&Event::Popup(id, 20, 41, 120, 90)));
        c.ack_attach(&s, &x, 120, 90);
        c.checkpoint(&tx, &permit);
        p.set_anchor_rect(50, 60, 1, 1);
        popup.reposition(&p, 77);
        p.destroy();
        c.checkpoint(&tx, &permit);
        let events = &c.state.events;
        let index = events
            .iter()
            .position(|e| *e == Event::Repositioned(id, 77))
            .unwrap();
        assert_eq!(events[index + 1], Event::Popup(id, 50, 61, 120, 90));
        x.ack_configure(c.serial(&x));
        s.commit();
        c.checkpoint(&tx, &permit);
        parent.t.destroy();
        parent.x.destroy();
        parent.surface.destroy();
        c.checkpoint(&tx, &permit);
        popup.destroy();
        x.destroy();
        s.destroy();
        c.base.destroy();
        c.sync();
        tx.send(()).unwrap();
    });
    f.recv(&rx);
    let parent = f.only();
    f.dispatcher
        .mutate(|t| parent.set_bounds(t, Rect::new(100, 100, 400, 300)))
        .unwrap();
    go.send(()).unwrap();
    f.recv(&rx);
    let pop = f
        .manager
        .windows()
        .into_iter()
        .find(|w| w.is_popup())
        .unwrap();
    assert_eq!(pop.bounds(), Rect::new(120, 141, 120, 90));
    assert_eq!(pop.transient_parent().unwrap().id(), parent.id());
    go.send(()).unwrap();
    f.recv(&rx);
    assert_eq!(pop.bounds(), Rect::new(120, 141, 120, 90));
    go.send(()).unwrap();
    f.recv(&rx);
    assert_eq!(pop.bounds(), Rect::new(150, 161, 120, 90));
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(f.manager.windows().is_empty());
    go.send(()).unwrap();
    f.recv(&rx);
    client.join().unwrap();
    f.drain();
}
#[test]
fn native_role_validation_serial_errors_and_teardown() {
    for (case, expected) in [
        (0, base::Error::Role as u32),
        (1, xs::Error::AlreadyConstructed as u32),
        (2, xs::Error::DefunctRoleObject as u32),
        (3, xs::Error::InvalidSerial as u32),
        (4, top::Error::InvalidSize as u32),
        (5, base::Error::DefunctSurfaces as u32),
        (6, xs::Error::DefunctRoleObject as u32),
        (7, base::Error::InvalidPositioner as u32),
        (8, xs::Error::InvalidSize as u32),
        (9, top::Error::InvalidResizeEdge as u32),
        (10, xs::Error::InvalidSerial as u32),
        (11, xs::Error::UnconfiguredBuffer as u32),
        (12, xs::Error::UnconfiguredBuffer as u32),
        (13, xs::Error::NotConstructed as u32),
        (
            14,
            wayland_client::protocol::wl_subcompositor::Error::BadSurface as u32,
        ),
    ] {
        let f = Fixture::new();
        let peer = f.peer();
        let (tx, rx) = mpsc::channel();
        let client = thread::spawn(move || {
            let mut c = Client::new(peer);
            match case {
                0 => {
                    let parent = c.co.create_surface(&c.q.handle(), ());
                    let s = c.co.create_surface(&c.q.handle(), ());
                    let _sub = c.sub.get_subsurface(&s, &parent, &c.q.handle(), ());
                    let _x = c.base.get_xdg_surface(&s, &c.q.handle(), ());
                }
                1 => {
                    let t = c.top();
                    let _second = t.x.get_toplevel(&c.q.handle(), ());
                }
                2 => {
                    let t = c.top();
                    t.x.destroy();
                }
                3 => {
                    let t = c.top();
                    t.surface.commit();
                    c.sync();
                    t.x.ack_configure(c.serial(&t.x) + 12345);
                }
                4 => {
                    let t = c.top();
                    t.t.set_min_size(-1, 3);
                }
                5 => {
                    let _t = c.map(100, 100);
                    c.base.destroy();
                }
                6 => {
                    let t = c.map(100, 100);
                    t.surface.destroy();
                }
                7 => {
                    let t = c.map(100, 100);
                    let (_s, x) = c.make_surface();
                    let p = c.base.create_positioner(&c.q.handle(), ());
                    let _p = x.get_popup(Some(&t.x), &p, &c.q.handle(), ());
                }
                8 => {
                    let t = c.top();
                    t.x.set_window_geometry(0, 0, -1, 3);
                }
                9 => {
                    let t = c.top();
                    t.t.resize(&c.seat, 1, top::ResizeEdge::None);
                }
                10 => {
                    let t = c.map(100, 100);
                    let old = c.serial(&t.x);
                    t.t.set_maximized();
                    c.sync();
                    t.x.ack_configure(c.serial(&t.x));
                    t.x.ack_configure(old);
                }
                11 => {
                    let t = c.top();
                    let b = c.buffer(8, 8);
                    t.surface.attach(Some(&b), 0, 0);
                    t.surface.commit();
                }
                12 => {
                    let t = c.top();
                    t.surface.commit();
                    c.sync();
                    let b = c.buffer(8, 8);
                    t.surface.attach(Some(&b), 0, 0);
                    t.surface.commit();
                }
                13 => {
                    let (s, _x) = c.make_surface();
                    s.commit();
                }
                14 => {
                    let t = c.top();
                    t.t.destroy();
                    t.x.destroy();
                    let parent = c.co.create_surface(&c.q.handle(), ());
                    let _sub = c.sub.get_subsurface(&t.surface, &parent, &c.q.handle(), ());
                }
                _ => unreachable!(),
            }
            tx.send(c.error()).unwrap();
        });
        assert_eq!(f.recv(&rx), expected, "case {case}");
        client.join().unwrap();
        f.drain();
        assert!(f.manager.windows().is_empty(), "case {case}");
    }
}
#[test]
fn native_ping_group_timeout_late_pong_and_close_event() {
    let f = Fixture::new();
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let t1 = c.map(300, 200);
        let t2 = c.map(200, 100);
        c.checkpoint(&tx, &permit);
        c.checkpoint(&tx, &permit);
        let pings: Vec<_> = c
            .state
            .events
            .iter()
            .filter_map(|e| {
                if let Event::Ping(s) = e {
                    Some(*s)
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(pings.len(), 1);
        c.base.pong(pings[0].wrapping_add(1));
        c.checkpoint(&tx, &permit);
        c.base.pong(pings[0]);
        c.checkpoint(&tx, &permit);
        c.sync();
        assert!(
            c.state
                .events
                .contains(&Event::Close(t1.t.id().protocol_id()))
                || c.state
                    .events
                    .contains(&Event::Close(t2.t.id().protocol_id()))
        );
        tx.send(()).unwrap();
    });
    f.recv(&rx);
    let wins = f.manager.windows();
    assert_eq!(wins.len(), 2);
    assert!(wins.iter().all(|w| w.is_responsive()));
    wins[0].ping();
    wins[1].ping();
    go.send(()).unwrap();
    f.recv(&rx);
    let until = Instant::now() + Duration::from_secs(2);
    while wins.iter().any(|w| w.is_responsive()) {
        assert!(Instant::now() < until, "ping expiry");
        f.tick();
    }
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(wins.iter().all(|w| !w.is_responsive()));
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(wins.iter().all(|w| w.is_responsive()));
    wins[0].request_close();
    go.send(()).unwrap();
    f.recv(&rx);
    client.join().unwrap();
    f.drain();
    assert!(f.manager.windows().is_empty());
}

#[test]
fn native_null_buffer_unmap_remap_and_role_recreation() {
    let f = Fixture::new();
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let mut t = c.map(300, 200);
        c.checkpoint(&tx, &permit);
        t.surface.attach(None, 0, 0);
        t.surface.commit();
        c.checkpoint(&tx, &permit);
        t.surface.commit();
        c.sync();
        c.ack_attach(&t.surface, &t.x, 200, 150);
        c.checkpoint(&tx, &permit);
        t.t.destroy();
        c.checkpoint(&tx, &permit);
        t.t = t.x.get_toplevel(&c.q.handle(), ());
        t.surface.attach(None, 0, 0);
        t.surface.commit();
        c.sync();
        c.ack_attach(&t.surface, &t.x, 100, 90);
        c.checkpoint(&tx, &permit);
        t.t.destroy();
        t.x.destroy();
        t.surface.destroy();
        c.base.destroy();
        c.sync();
        tx.send(()).unwrap();
    });
    f.recv(&rx);
    assert_eq!(f.only().bounds().size(), Size::new(300, 200));
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(f.manager.windows().is_empty());
    go.send(()).unwrap();
    f.recv(&rx);
    assert_eq!(f.only().bounds().size(), Size::new(200, 150));
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(f.manager.windows().is_empty());
    go.send(()).unwrap();
    f.recv(&rx);
    assert_eq!(f.only().bounds().size(), Size::new(100, 90));
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(f.manager.windows().is_empty());
    client.join().unwrap();
    f.drain();
}
#[test]
fn native_pointer_drag_and_resize_authenticate_live_press_serial() {
    let f = Fixture::with_scene(true);
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let _p = c.seat.get_pointer(&c.q.handle(), ());
        let t = c.map(300, 200);
        c.checkpoint(&tx, &permit);
        c.sync();
        let enter = c
            .state
            .events
            .iter()
            .find_map(|e| {
                if let Event::Enter(s) = e {
                    Some(*s)
                } else {
                    None
                }
            })
            .unwrap();
        let press = c
            .state
            .events
            .iter()
            .find_map(|e| {
                if let Event::Press(s) = e {
                    Some(*s)
                } else {
                    None
                }
            })
            .unwrap();
        t.t._move(&c.seat, enter);
        c.checkpoint(&tx, &permit);
        t.t._move(&c.seat, press);
        c.checkpoint(&tx, &permit);
        t.t.resize(&c.seat, press, top::ResizeEdge::BottomRight);
        c.checkpoint(&tx, &permit); // released serial cannot be reused
        c.sync();
        let press = c
            .state
            .events
            .iter()
            .rev()
            .find_map(|e| {
                if let Event::Press(s) = e {
                    Some(*s)
                } else {
                    None
                }
            })
            .unwrap();
        t.t.resize(&c.seat, press, top::ResizeEdge::BottomRight);
        c.checkpoint(&tx, &permit);
        c.sync();
        assert!(c.top_state(&t.t).2.contains(&(top::State::Resizing as u32)));
        tx.send(()).unwrap();
    });
    f.recv(&rx);
    let w = f.only();
    let handler = f.manager.event_handler();
    f.dispatcher
        .mutate(|t| {
            w.set_bounds(t, Rect::new(100, 100, 300, 200));
            f.seat
                .on_pointer_motion(t, 1_000_000, PointF::new(120., 120.), None);
            f.seat
                .on_pointer_button(t, 2_000_000, PointF::new(120., 120.), ev::BTN_LEFT, true);
        })
        .unwrap();
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(!handler.is_dragging());
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(handler.is_dragging());
    assert_eq!(handler.dragged_edge(), ResizeEdge::None);
    f.dispatcher
        .mutate(|t| {
            handler.on_pointer_motion(t, PointF::new(170., 160.));
            handler.on_pointer_button_released(t);
            f.seat
                .on_pointer_button(t, 3_000_000, PointF::new(170., 160.), ev::BTN_LEFT, false);
        })
        .unwrap();
    assert_eq!(w.bounds(), Rect::new(150, 140, 300, 200));
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(!handler.is_dragging());
    f.dispatcher
        .mutate(|t| {
            f.seat
                .on_pointer_motion(t, 4_000_000, PointF::new(190., 180.), None);
            f.seat
                .on_pointer_button(t, 5_000_000, PointF::new(190., 180.), ev::BTN_LEFT, true);
        })
        .unwrap();
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(handler.is_dragging());
    assert_eq!(handler.dragged_edge(), ResizeEdge::BottomRight);
    go.send(()).unwrap();
    f.recv(&rx);
    client.join().unwrap();
    f.drain();
    assert!(!handler.is_dragging());
}
#[test]
fn native_touch_move_authenticates_contact_and_uses_actual_handler() {
    let f = Fixture::with_scene(true);
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let _t = c.seat.get_touch(&c.q.handle(), ());
        let top = c.map(300, 200);
        c.checkpoint(&tx, &permit);
        c.sync();
        let serial = c
            .state
            .events
            .iter()
            .find_map(|e| {
                if let Event::Touch(s, 9) = e {
                    Some(*s)
                } else {
                    None
                }
            })
            .unwrap();
        top.t._move(&c.seat, serial);
        c.checkpoint(&tx, &permit);
        tx.send(()).unwrap();
    });
    f.seat.set_has_touch(true);
    f.recv(&rx);
    let w = f.only();
    let handler = f.manager.event_handler();
    f.dispatcher
        .mutate(|t| {
            w.set_bounds(t, Rect::new(100, 100, 300, 200));
            f.seat
                .on_touch_down(t, 1_000_000, 9, PointF::new(120., 120.));
            f.seat.on_touch_frame();
        })
        .unwrap();
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(handler.is_touch_drag());
    f.dispatcher
        .mutate(|t| {
            assert!(!handler.on_touch_motion(t, 8, PointF::new(200., 200.)));
            assert!(handler.on_touch_motion(t, 9, PointF::new(180., 160.)));
            handler.on_touch_up(t, 9);
        })
        .unwrap();
    assert_eq!(w.bounds(), Rect::new(160, 140, 300, 200));
    go.send(()).unwrap();
    f.recv(&rx);
    client.join().unwrap();
    f.drain();
}
#[test]
fn native_nested_popup_grab_reuses_only_parent_proven_serial() {
    let f = Fixture::with_scene(true);
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let _pointer = c.seat.get_pointer(&c.q.handle(), ());
        let t = c.map(300, 200);
        c.checkpoint(&tx, &permit);
        c.sync();
        let serial = c
            .state
            .events
            .iter()
            .find_map(|e| {
                if let Event::Press(s) = e {
                    Some(*s)
                } else {
                    None
                }
            })
            .unwrap();
        let (s, x) = c.make_surface();
        let p = c.base.create_positioner(&c.q.handle(), ());
        p.set_size(100, 90);
        p.set_anchor_rect(10, 10, 1, 1);
        p.set_anchor(pos::Anchor::TopLeft);
        p.set_gravity(pos::Gravity::BottomRight);
        let pop = x.get_popup(Some(&t.x), &p, &c.q.handle(), ());
        pop.grab(&c.seat, serial);
        s.commit();
        c.sync();
        c.ack_attach(&s, &x, 100, 90);
        c.checkpoint(&tx, &permit);
        let (s2, x2) = c.make_surface();
        let pop2 = x2.get_popup(Some(&x), &p, &c.q.handle(), ());
        pop2.grab(&c.seat, serial);
        s2.commit();
        c.sync();
        c.ack_attach(&s2, &x2, 100, 90);
        c.checkpoint(&tx, &permit);
        let (s3, x3) = c.make_surface();
        let pop3 = x3.get_popup(Some(&t.x), &p, &c.q.handle(), ());
        pop3.grab(&c.seat, serial);
        c.checkpoint(&tx, &permit);
        assert!(
            c.state
                .events
                .contains(&Event::Done(pop3.id().protocol_id()))
        );
        pop3.destroy();
        x3.destroy();
        s3.destroy();
        pop2.destroy();
        x2.destroy();
        s2.destroy();
        pop.destroy();
        x.destroy();
        s.destroy();
        c.sync();
        tx.send(()).unwrap();
    });
    f.recv(&rx);
    let w = f.only();
    f.dispatcher
        .mutate(|t| {
            w.set_bounds(t, Rect::new(100, 100, 300, 200));
            f.seat
                .on_pointer_motion(t, 1_000_000, PointF::new(120., 120.), None);
            f.seat
                .on_pointer_button(t, 2_000_000, PointF::new(120., 120.), ev::BTN_LEFT, true);
        })
        .unwrap();
    go.send(()).unwrap();
    f.recv(&rx);
    assert_eq!(f.manager.popup_grabs().len(), 1);
    go.send(()).unwrap();
    f.recv(&rx);
    assert_eq!(f.manager.popup_grabs().len(), 2);
    go.send(()).unwrap();
    f.recv(&rx);
    assert_eq!(f.manager.popup_grabs().len(), 2);
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(f.manager.popup_grabs().is_empty());
    client.join().unwrap();
    f.drain();
}

#[test]
fn native_window_geometry_and_transient_parent_follow_source_commit() {
    let f = Fixture::new();
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let parent = c.map(400, 300);
        let child = c.top();
        child.t.set_title("child".into());
        child.t.set_parent(Some(&parent.t));
        child.x.set_window_geometry(10, 15, 250, 180);
        child.surface.commit();
        c.sync();
        c.ack_attach(&child.surface, &child.x, 270, 210);
        c.checkpoint(&tx, &permit);
        child.t.set_parent(None);
        c.checkpoint(&tx, &permit);
        parent.t.destroy();
        parent.x.destroy();
        parent.surface.destroy();
        child.t.destroy();
        child.x.destroy();
        child.surface.destroy();
        c.sync();
        tx.send(()).unwrap();
    });
    f.recv(&rx);
    let ws = f.manager.windows();
    assert_eq!(ws.len(), 2);
    let child = ws.iter().find(|w| w.title() == "child").unwrap();
    let parent = ws.iter().find(|w| w.title() != "child").unwrap();
    assert_eq!(child.bounds().size(), Size::new(250, 180));
    assert_eq!(child.transient_parent().unwrap().id(), parent.id());
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(child.transient_parent().is_none());
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(f.manager.windows().is_empty());
    client.join().unwrap();
    f.drain();
}

#[test]
fn native_parentless_popup_waits_for_real_shell_adoption() {
    use lawn_compositor::wayland::protocols::xdg_shell::ParentlessPopupResult;
    use lawn_toolkit::base::geometry::Point;
    use wayland_server::Resource;
    let f = Fixture::new();
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let t = c.map(300, 200);
        let (s, x) = c.make_surface();
        let p = c.base.create_positioner(&c.q.handle(), ());
        p.set_size(100, 90);
        p.set_anchor_rect(10, 20, 1, 1);
        p.set_anchor(pos::Anchor::TopLeft);
        p.set_gravity(pos::Gravity::BottomRight);
        let popup = x.get_popup(None, &p, &c.q.handle(), ());
        let id = popup.id().protocol_id();
        p.destroy();
        c.sync();
        assert!(!c.state.events.iter().any(|e| matches!(e, Event::Popup(..))));
        tx.send((t.surface.id().protocol_id(), id)).unwrap();
        permit.recv().unwrap();
        c.sync();
        assert!(c.state.events.contains(&Event::Popup(id, 35, 50, 100, 90)));
        c.ack_attach(&s, &x, 100, 90);
        tx.send((0, 0)).unwrap();
        permit.recv().unwrap();
        popup.destroy();
        x.destroy();
        s.destroy();
        c.sync();
        tx.send((0, 0)).unwrap();
    });
    let (parent_id, popup_id) = f.recv(&rx);
    let parent = f.only();
    f.dispatcher
        .mutate(|t| parent.set_bounds(t, Rect::new(100, 100, 300, 200)))
        .unwrap();
    let native_parent = f
        .server
        .with_state(|s| {
            s.surface_resources
                .resource_for_surface(parent.root_surface().unwrap())
                .unwrap()
        })
        .unwrap();
    assert_eq!(native_parent.id().protocol_id(), parent_id);
    let cl = native_parent.client().unwrap();
    let native_popup: wayland_protocols::xdg::shell::server::xdg_popup::XdgPopup = cl
        .object_from_protocol_id(&f.server.handle(), popup_id)
        .unwrap();
    f.server
        .with_state(|s| {
            let p = s
                .toplevel_shell_surface_for_surface(&native_parent)
                .unwrap();
            assert_eq!(
                s.adopt_parentless_popup(
                    &native_popup,
                    Some(&p),
                    Point::new(25, 30),
                    |shell, bounds| s.mutate_surfaces(|t| shell.set_popup(t, &p, bounds))
                        == Some(true)
                ),
                ParentlessPopupResult::Adopted
            );
            assert_eq!(
                s.adopt_parentless_popup(&native_popup, Some(&p), Point::default(), |_, _| panic!(
                    "already adopted"
                )),
                ParentlessPopupResult::HasParent
            );
        })
        .unwrap();
    go.send(()).unwrap();
    f.recv(&rx);
    assert_eq!(
        f.manager
            .windows()
            .into_iter()
            .find(|w| w.is_popup())
            .unwrap()
            .bounds(),
        Rect::new(135, 150, 100, 90)
    );
    go.send(()).unwrap();
    f.recv(&rx);
    client.join().unwrap();
    f.drain();
}

// The original protocol test uses a test frame provider to check negotiated
// server decorations without depending on the desktop's eventual renderer.
struct ProtocolTestFrame(std::rc::Weak<Window>);
impl WindowFrame for ProtocolTestFrame {
    fn extents(&self) -> Insets {
        if self
            .0
            .upgrade()
            .is_some_and(|w| w.state_type() == WindowStateType::Maximized)
        {
            Insets::new(0, 28, 0, 0)
        } else {
            Insets::new(4, 28, 4, 4)
        }
    }
    fn input_bounds(&self) -> Rect {
        Rect::default()
    }
    fn area_at(&self, _: PointF) -> FrameArea {
        FrameArea::None
    }
    fn on_pointer_motion(&self, _: Timestamp, _: PointF) -> bool {
        false
    }
    fn on_pointer_button(&self, _: Timestamp, _: PointF, _: bool) -> bool {
        false
    }
    fn on_pointer_leave(&self) {}
    fn is_tracking_press(&self) -> bool {
        false
    }
}
struct ProtocolTestFrameProvider;
impl FrameProvider for ProtocolTestFrameProvider {
    fn create_frame(&self, window: &Window) -> Option<Rc<dyn WindowFrame>> {
        Some(Rc::new(ProtocolTestFrame(window.reference())))
    }
    fn default_extents(&self) -> Insets {
        Insets::new(4, 28, 4, 4)
    }
}
#[test]
fn native_decoration_negotiation_order_geometry_and_commit_removal() {
    let f = Fixture::new();
    f.manager
        .set_frame_provider(Some(Rc::new(ProtocolTestFrameProvider)));
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let t = c.top();
        let d = c
            .decorations
            .get_toplevel_decoration(&t.t, &c.q.handle(), ());
        let did = d.id().protocol_id();
        c.checkpoint(&tx, &permit);
        assert_eq!(
            c.state.events,
            vec![Event::Decoration(did, dec::Mode::ServerSide as u32)]
        );
        t.surface.commit();
        c.sync();
        c.ack_attach(&t.surface, &t.x, 400, 300);
        c.checkpoint(&tx, &permit);
        let start = c.state.events.len();
        d.set_mode(dec::Mode::ClientSide);
        c.checkpoint(&tx, &permit);
        assert_eq!(
            c.state.events[start],
            Event::Decoration(did, dec::Mode::ClientSide as u32)
        );
        assert!(matches!(c.state.events.last(), Some(Event::Configure(..))));
        assert_eq!(c.top_state(&t.t).0, 400);
        let start = c.state.events.len();
        d.set_mode(dec::Mode::ClientSide);
        c.sync();
        assert_eq!(start, c.state.events.len());
        d.unset_mode();
        c.checkpoint(&tx, &permit);
        assert!(
            c.state
                .events
                .contains(&Event::Decoration(did, dec::Mode::ServerSide as u32))
        );
        t.t.set_maximized();
        c.checkpoint(&tx, &permit);
        assert_eq!(c.top_state(&t.t).1, 800 - 28);
        t.t.set_fullscreen(None);
        c.checkpoint(&tx, &permit);
        assert_eq!(c.top_state(&t.t).1, 800);
        t.t.unset_fullscreen();
        t.t.unset_maximized();
        c.sync();
        d.destroy();
        c.checkpoint(&tx, &permit);
        t.surface.commit();
        c.checkpoint(&tx, &permit);
        t.t.destroy();
        t.x.destroy();
        t.surface.destroy();
        c.sync();
        tx.send(()).unwrap();
    });
    f.recv(&rx);
    assert!(f.manager.windows().is_empty());
    go.send(()).unwrap();
    f.recv(&rx);
    let w = f.only();
    assert!(w.frame().is_some());
    assert_eq!(w.content_bounds().size(), Size::new(400, 300));
    assert_eq!(w.bounds().size(), Size::new(408, 332));
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(w.frame().is_none());
    assert_eq!(w.bounds().size(), Size::new(400, 300));
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(w.frame().is_some());
    go.send(()).unwrap();
    f.recv(&rx);
    assert_eq!(w.state_type(), WindowStateType::Maximized);
    go.send(()).unwrap();
    f.recv(&rx);
    assert_eq!(w.state_type(), WindowStateType::Fullscreen);
    assert!(w.frame_insets().is_null());
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(w.frame().is_some());
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(w.frame().is_none());
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(f.manager.windows().is_empty());
    client.join().unwrap();
    f.drain();
}
#[test]
fn native_decoration_duplicate_late_buffer_orphan_and_disconnect() {
    for (case, expected) in [
        (0, dec::Error::AlreadyConstructed as u32),
        (1, dec::Error::UnconfiguredBuffer as u32),
        (2, dec::Error::Orphaned as u32),
        (3, dec::Error::InvalidMode as u32),
    ] {
        let f = Fixture::new();
        let peer = f.peer();
        let (tx, rx) = mpsc::channel();
        let client = thread::spawn(move || {
            let mut c = Client::new(peer);
            let t = if case == 1 { c.map(200, 100) } else { c.top() };
            let _d = c
                .decorations
                .get_toplevel_decoration(&t.t, &c.q.handle(), ());
            if case == 0 {
                let _second = c
                    .decorations
                    .get_toplevel_decoration(&t.t, &c.q.handle(), ());
            }
            if case == 2 {
                c.sync();
                t.t.destroy();
            }
            if case == 3 {
                c.sync();
                _d.send_request(dec::Request::SetMode {
                    mode: wayland_client::WEnum::Unknown(42),
                })
                .unwrap();
            }
            tx.send(c.error()).unwrap();
        });
        assert_eq!(f.recv(&rx), expected);
        client.join().unwrap();
        f.drain();
        assert!(f.manager.windows().is_empty());
    }
    let f = Fixture::new();
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let t = c.top();
        let _d = c
            .decorations
            .get_toplevel_decoration(&t.t, &c.q.handle(), ());
        c.decorations.destroy();
        t.surface.commit();
        c.sync();
        c.ack_attach(&t.surface, &t.x, 200, 100);
        tx.send(()).unwrap();
    });
    f.recv(&rx);
    client.join().unwrap();
    f.drain();
    assert!(f.manager.windows().is_empty());
}
#[test]
fn native_modal_dialog_center_activation_and_destroy_release() {
    let f = Fixture::new();
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let parent = c.map(400, 300);
        let child = c.top();
        child.t.set_title("dialog".into());
        child.t.set_parent(Some(&parent.t));
        let d = c.dialogs.get_xdg_dialog(&child.t, &c.q.handle(), ());
        d.set_modal();
        child.surface.commit();
        c.sync();
        c.ack_attach(&child.surface, &child.x, 200, 100);
        c.checkpoint(&tx, &permit);
        d.unset_modal();
        c.checkpoint(&tx, &permit);
        d.set_modal();
        c.checkpoint(&tx, &permit);
        c.dialogs.destroy();
        d.destroy();
        c.checkpoint(&tx, &permit);
        child.t.destroy();
        child.x.destroy();
        child.surface.destroy();
        parent.t.destroy();
        parent.x.destroy();
        parent.surface.destroy();
        c.sync();
        tx.send(()).unwrap();
    });
    f.recv(&rx);
    let ws = f.manager.windows();
    assert_eq!(ws.len(), 2);
    let child = ws.iter().find(|w| w.title() == "dialog").unwrap();
    let p = ws.iter().find(|w| w.title() != "dialog").unwrap();
    assert!(child.is_modal());
    assert_eq!(modal_transient(p).unwrap().id(), child.id());
    assert_eq!(center_pixel(p.bounds()), center_pixel(child.bounds()));
    assert!(child.is_active());
    f.dispatcher
        .mutate(|t| f.manager.activation().activate(t, Some(p)))
        .unwrap();
    assert!(child.is_active());
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(!child.is_modal());
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(child.is_modal());
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(!child.is_modal());
    f.dispatcher
        .mutate(|t| f.manager.activation().activate(t, Some(p)))
        .unwrap();
    assert!(p.is_active());
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(f.manager.windows().is_empty());
    client.join().unwrap();
    f.drain();
}
#[test]
fn native_dialog_duplicate_and_inert_after_toplevel_recreated() {
    let f = Fixture::new();
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let t = c.top();
        let _first = c.dialogs.get_xdg_dialog(&t.t, &c.q.handle(), ());
        let _second = c.dialogs.get_xdg_dialog(&t.t, &c.q.handle(), ());
        tx.send(c.error()).unwrap();
    });
    assert_eq!(f.recv(&rx), dialog_manager::Error::AlreadyUsed as u32);
    client.join().unwrap();
    f.drain();
    let f = Fixture::new();
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let mut t = c.map(200, 100);
        let old = c.dialogs.get_xdg_dialog(&t.t, &c.q.handle(), ());
        t.t.destroy();
        old.set_modal();
        c.sync();
        t.t = t.x.get_toplevel(&c.q.handle(), ());
        let new = c.dialogs.get_xdg_dialog(&t.t, &c.q.handle(), ());
        t.surface.attach(None, 0, 0);
        t.surface.commit();
        c.sync();
        c.ack_attach(&t.surface, &t.x, 200, 100);
        new.set_modal();
        old.destroy();
        c.checkpoint(&tx, &permit);
        new.destroy();
        c.checkpoint(&tx, &permit);
        t.t.destroy();
        t.x.destroy();
        t.surface.destroy();
        c.sync();
        tx.send(()).unwrap();
    });
    f.recv(&rx);
    assert!(f.only().is_modal());
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(!f.only().is_modal());
    go.send(()).unwrap();
    f.recv(&rx);
    client.join().unwrap();
    f.drain();
}

#[test]
fn native_activation_token_single_use_real_press_and_manager_rebind() {
    let f = Fixture::with_scene(true);
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let _pointer = c.seat.get_pointer(&c.q.handle(), ());
        let target = c.map(200, 150);
        target.t.set_title("target".into());
        let source = c.map(200, 150);
        source.t.set_title("source".into());
        c.checkpoint(&tx, &permit);
        c.sync();
        let serial = c
            .state
            .events
            .iter()
            .find_map(|e| {
                if let Event::Press(s) = e {
                    Some(*s)
                } else {
                    None
                }
            })
            .unwrap();
        let t = c.activation_token(Some(&source.surface), Some(serial));
        c.rebind_activation();
        c.activation.activate(t.clone(), &target.surface);
        c.checkpoint(&tx, &permit);
        c.activation.activate(t, &target.surface);
        let reused = c.activation_token(Some(&source.surface), Some(serial));
        c.activation.activate(reused, &target.surface);
        c.checkpoint(&tx, &permit);
        let missing = c.activation_token(Some(&source.surface), None);
        c.activation.activate(missing, &target.surface);
        let fake = c.activation_token(Some(&source.surface), Some(0xffffffff));
        c.activation.activate(fake, &target.surface);
        c.activation.activate("unknown".into(), &target.surface);
        c.checkpoint(&tx, &permit);
        tx.send(()).unwrap();
    });
    f.recv(&rx);
    let ws = f.manager.windows();
    let source = ws.iter().find(|w| w.title() == "source").unwrap();
    let target = ws.iter().find(|w| w.title() == "target").unwrap();
    f.dispatcher
        .mutate(|t| {
            source.set_bounds(t, Rect::new(100, 100, 200, 150));
            f.seat
                .on_pointer_motion(t, 1_000_000, PointF::new(150., 150.), None);
            f.seat
                .on_pointer_button(t, 2_000_000, PointF::new(150., 150.), ev::BTN_LEFT, true);
            f.seat
                .on_pointer_button(t, 3_000_000, PointF::new(150., 150.), ev::BTN_LEFT, false);
            target.minimize(t);
        })
        .unwrap();
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(target.is_active());
    assert!(!target.state().is_minimized());
    assert_eq!(f.seat.focused_surface(), target.root_surface());
    f.dispatcher
        .mutate(|t| f.manager.activation().activate(t, Some(source)))
        .unwrap();
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(source.is_active());
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(source.is_active());
    go.send(()).unwrap();
    f.recv(&rx);
    client.join().unwrap();
    f.drain();
}
#[test]
fn native_shell_token_pending_mapping_destroy_and_expiry() {
    let f = Fixture::with_lifetime(false, Duration::from_millis(150));
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel::<String>();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let source = c.map(200, 150);
        source.t.set_title("source".into());
        c.sync();
        tx.send(()).unwrap();
        let token = permit.recv().unwrap();
        let target = c.top();
        target.t.set_title("target".into());
        target.t.set_minimized();
        c.activation.activate(token.clone(), &target.surface);
        target.surface.commit();
        c.sync();
        c.ack_attach(&target.surface, &target.x, 200, 150);
        tx.send(()).unwrap();
        let _ = permit.recv().unwrap();
        c.activation.activate(token, &target.surface);
        c.sync();
        tx.send(()).unwrap();
        let token = permit.recv().unwrap();
        let dead = c.top();
        c.activation.activate(token.clone(), &dead.surface);
        c.sync();
        dead.t.destroy();
        dead.x.destroy();
        dead.surface.destroy();
        c.activation.activate(token, &target.surface);
        c.sync();
        tx.send(()).unwrap();
        let expired = permit.recv().unwrap();
        c.activation.activate(expired, &target.surface);
        c.sync();
        tx.send(()).unwrap();
        permit.recv().unwrap();
    });
    f.recv(&rx);
    let source = f.only();
    let token = f
        .dispatcher
        .mutate(|t| f.activation.create_shell_token(t))
        .unwrap();
    go.send(token).unwrap();
    f.recv(&rx);
    let target = f
        .manager
        .windows()
        .into_iter()
        .find(|w| w.title() == "target")
        .unwrap();
    assert!(target.is_active());
    assert!(!target.state().is_minimized());
    f.dispatcher
        .mutate(|t| f.manager.activation().activate(t, Some(&source)))
        .unwrap();
    go.send(String::new()).unwrap();
    f.recv(&rx);
    assert!(source.is_active());
    let token = f
        .dispatcher
        .mutate(|t| f.activation.create_shell_token(t))
        .unwrap();
    go.send(token).unwrap();
    f.recv(&rx);
    assert_eq!(f.manager.windows().len(), 2);
    assert!(source.is_active());
    let expired = f
        .dispatcher
        .mutate(|t| f.activation.create_shell_token(t))
        .unwrap();
    thread::sleep(Duration::from_millis(180));
    go.send(expired).unwrap();
    f.recv(&rx);
    assert!(source.is_active());
    go.send(String::new()).unwrap();
    client.join().unwrap();
    f.drain();
}
#[test]
fn native_pending_activation_before_role_assignment_applies_on_first_map() {
    let f = Fixture::new();
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel::<String>();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let source = c.map(200, 150);
        source.t.set_title("early-activation-source".into());
        c.sync();
        tx.send(()).unwrap();

        // Install the activation observer before the xdg role exists, so it
        // runs before the role's first-map callback.
        let surface = c.co.create_surface(&c.q.handle(), ());
        c.activation.activate(permit.recv().unwrap(), &surface);
        c.sync();
        let x = c.base.get_xdg_surface(&surface, &c.q.handle(), ());
        let target = x.get_toplevel(&c.q.handle(), ());
        target.set_title("early-activation-target".into());
        target.set_minimized();
        surface.commit();
        c.sync();
        c.ack_attach(&surface, &x, 200, 150);
        tx.send(()).unwrap();
        permit.recv().unwrap();
    });

    f.recv(&rx);
    let source = f.only();
    assert!(source.is_active());
    let token = f
        .dispatcher
        .mutate(|t| f.activation.create_shell_token(t))
        .unwrap();
    go.send(token).unwrap();
    f.recv(&rx);
    let target = f
        .manager
        .windows()
        .into_iter()
        .find(|w| w.title() == "early-activation-target")
        .unwrap();
    // No extra surface commit: restoring the minimized target must already
    // have happened on first map, while the one-use token is still valid.
    assert!(!target.state().is_minimized());
    assert!(target.is_active());
    assert!(!source.is_active());
    go.send(String::new()).unwrap();
    client.join().unwrap();
    f.drain();
}

#[test]
fn native_activation_request_survives_destroyed_manager_parameters_and_committed_errors() {
    for case in 0..5 {
        let f = Fixture::new();
        let peer = f.peer();
        let (tx, rx) = mpsc::channel();
        let client = thread::spawn(move || {
            let mut c = Client::new(peer);
            let t = c.top();
            let token = c.activation.get_activation_token(&c.q.handle(), ());
            token.set_surface(&t.surface);
            token.set_serial(1, &c.seat);
            c.activation.destroy();
            t.t.destroy();
            t.x.destroy();
            t.surface.destroy();
            c.seat.release();
            token.commit();
            c.sync();
            assert!(c.state.events.iter().any(|e| matches!(e, Event::Token(..))));
            let surface = c.co.create_surface(&c.q.handle(), ());
            let seat: wl_seat::WlSeat = c.globals.bind(&c.q.handle(), 7..=7, ()).unwrap();
            match case {
                0 => token.set_serial(2, &seat),
                1 => token.set_surface(&surface),
                2 => token.set_app_id("late".into()),
                3 => token.commit(),
                _ => {
                    token.destroy();
                    c.sync();
                    tx.send(None).unwrap();
                    return;
                }
            }
            tx.send(Some(c.error())).unwrap();
        });
        assert_eq!(
            f.recv(&rx),
            (case < 4).then_some(act_token::Error::AlreadyUsed as u32)
        );
        client.join().unwrap();
        f.drain();
    }
}
#[test]
fn native_activation_token_transfers_to_other_client_but_not_input_serial() {
    let f = Fixture::with_scene(true);
    let peer = f.peer();
    let peer2 = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel::<()>();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let _pointer = c.seat.get_pointer(&c.q.handle(), ());
        let source = c.map(200, 150);
        source.t.set_title("source".into());
        c.sync();
        tx.send(None).unwrap();
        permit.recv().unwrap();
        c.sync();
        let serial = c
            .state
            .events
            .iter()
            .find_map(|e| {
                if let Event::Enter(s) = e {
                    Some(*s)
                } else {
                    None
                }
            })
            .unwrap();
        let token = c.activation_token(Some(&source.surface), Some(serial));
        tx.send(Some(token.clone())).unwrap();
        permit.recv().unwrap();
        let mut other = Client::new(peer2);
        let target = other.map(200, 150);
        target.t.set_title("target".into());
        other.sync();
        tx.send(None).unwrap();
        permit.recv().unwrap();
        other.activation.activate(token, &target.surface);
        other.sync();
        tx.send(None).unwrap();
        permit.recv().unwrap();
        let forged = other.activation_token(Some(&target.surface), Some(serial));
        other.activation.activate(forged, &target.surface);
        other.sync();
        tx.send(None).unwrap();
        permit.recv().unwrap();
    });
    f.recv(&rx);
    let source = f.only();
    f.dispatcher
        .mutate(|t| {
            source.set_bounds(t, Rect::new(100, 100, 200, 150));
            f.seat
                .on_pointer_motion(t, 1_000_000, PointF::new(150., 150.), None);
        })
        .unwrap();
    go.send(()).unwrap();
    assert!(f.recv(&rx).is_some());
    go.send(()).unwrap();
    f.recv(&rx);
    let target = f
        .manager
        .windows()
        .into_iter()
        .find(|w| w.title() == "target")
        .unwrap();
    f.dispatcher
        .mutate(|t| f.manager.activation().activate(t, Some(&source)))
        .unwrap();
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(target.is_active());
    f.dispatcher
        .mutate(|t| f.manager.activation().activate(t, Some(&source)))
        .unwrap();
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(source.is_active());
    go.send(()).unwrap();
    client.join().unwrap();
    f.drain();
}
#[test]
fn native_activation_bounded_store_returns_opaque_but_ineffective_extra_token() {
    use lawn_compositor::wayland::protocols::xdg_activation::MAX_TOKENS;
    let f = Fixture::new();
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel::<String>();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let t = c.map(200, 100);
        t.t.set_title("target".into());
        let s = c.map(200, 100);
        s.t.set_title("source".into());
        c.sync();
        tx.send(()).unwrap();
        for _ in 0..3 {
            let token = permit.recv().unwrap();
            assert!(lawn_toolkit::base::uuid::Uuid::parse(&token).is_some());
            c.activation.activate(token, &t.surface);
            c.sync();
            tx.send(()).unwrap();
        }
        permit.recv().unwrap();
    });
    f.recv(&rx);
    let ws = f.manager.windows();
    let target = ws.iter().find(|w| w.title() == "target").unwrap();
    let source = ws.iter().find(|w| w.title() == "source").unwrap();
    let tokens = f
        .dispatcher
        .mutate(|t| {
            (0..=MAX_TOKENS)
                .map(|_| f.activation.create_shell_token(t))
                .collect::<Vec<_>>()
        })
        .unwrap();
    go.send(tokens.last().unwrap().clone()).unwrap();
    f.recv(&rx);
    assert!(source.is_active());
    go.send(tokens[0].clone()).unwrap();
    f.recv(&rx);
    assert!(target.is_active());
    f.dispatcher
        .mutate(|t| f.manager.activation().activate(t, Some(source)))
        .unwrap();
    let token = f
        .dispatcher
        .mutate(|t| f.activation.create_shell_token(t))
        .unwrap();
    go.send(token).unwrap();
    f.recv(&rx);
    assert!(target.is_active());
    go.send(String::new()).unwrap();
    client.join().unwrap();
    f.drain();
}

#[test]
fn native_foreign_cross_client_parent_handle_lifetime_and_inert_unknown() {
    let f = Fixture::new();
    let peer = f.peer();
    let other = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let parent = c.map(400, 300);
        parent.t.set_title("exporter".into());
        let e = c
            .exporter
            .export_toplevel(&parent.surface, &c.q.handle(), ());
        c.sync();
        let eid = e.id().protocol_id();
        let handle = c
            .state
            .events
            .iter()
            .find_map(|e| match e {
                Event::ExportHandle(id, h) if *id == eid => Some(h.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(handle.len(), 32);
        assert!(handle.bytes().all(|b| b.is_ascii_hexdigit()));
        let mut other = Client::new(other);
        let child = other.map(200, 100);
        child.t.set_title("importer".into());
        let i = other
            .importer
            .import_toplevel(handle, &other.q.handle(), ());
        let iid = i.id().protocol_id();
        c.exporter.destroy();
        other.importer.destroy();
        i.set_parent_of(&child.surface);
        other.checkpoint(&tx, &permit);
        e.destroy();
        c.sync();
        other.checkpoint(&tx, &permit);
        assert!(other.state.events.contains(&Event::ImportDestroyed(iid)));
        i.set_parent_of(&child.surface);
        other.checkpoint(&tx, &permit);
        let importer: foreign_importer::ZxdgImporterV2 =
            other.globals.bind(&other.q.handle(), 1..=1, ()).unwrap();
        let unknown = importer.import_toplevel("unknown".into(), &other.q.handle(), ());
        let uid = unknown.id().protocol_id();
        unknown.set_parent_of(&child.surface);
        other.checkpoint(&tx, &permit);
        assert!(other.state.events.contains(&Event::ImportDestroyed(uid)));
        i.destroy();
        unknown.destroy();
        other.sync();
        tx.send(()).unwrap();
    });
    f.recv(&rx);
    let ws = f.manager.windows();
    let p = ws.iter().find(|w| w.title() == "exporter").unwrap();
    let c = ws.iter().find(|w| w.title() == "importer").unwrap();
    assert_eq!(c.transient_parent().unwrap().id(), p.id());
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(c.transient_parent().is_none());
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(c.transient_parent().is_none());
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(c.transient_parent().is_none());
    go.send(()).unwrap();
    f.recv(&rx);
    client.join().unwrap();
    f.drain();
}
#[test]
fn native_foreign_export_surface_destruction_and_role_recreation_safe() {
    let f = Fixture::new();
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let p = c.map(300, 200);
        let mut child = c.map(100, 80);
        child.t.set_title("child".into());
        let ex = c.exporter.export_toplevel(&p.surface, &c.q.handle(), ());
        c.sync();
        let handle = c
            .state
            .events
            .iter()
            .find_map(|e| {
                if let Event::ExportHandle(_, h) = e {
                    Some(h.clone())
                } else {
                    None
                }
            })
            .unwrap();
        let i = c
            .importer
            .import_toplevel(handle.clone(), &c.q.handle(), ());
        let iid = i.id().protocol_id();
        i.set_parent_of(&child.surface);
        c.checkpoint(&tx, &permit);
        child.t.destroy();
        c.sync();
        child.t = child.x.get_toplevel(&c.q.handle(), ());
        child.surface.attach(None, 0, 0);
        child.surface.commit();
        c.sync();
        c.ack_attach(&child.surface, &child.x, 100, 80);
        i.set_parent_of(&child.surface);
        c.checkpoint(&tx, &permit);
        p.t.destroy();
        p.x.destroy();
        p.surface.destroy();
        c.checkpoint(&tx, &permit);
        assert!(c.state.events.contains(&Event::ImportDestroyed(iid)));
        // The exported object is deliberately still alive. Its old opaque
        // handle is reserved but cannot import the destroyed wl_surface.
        let late = c.importer.import_toplevel(handle, &c.q.handle(), ());
        let late_id = late.id().protocol_id();
        c.sync();
        assert!(c.state.events.contains(&Event::ImportDestroyed(late_id)));
        late.set_parent_of(&child.surface); // inert, like an unknown handle
        ex.destroy();
        c.sync();
        assert_eq!(
            c.state
                .events
                .iter()
                .filter(|event| *event == &Event::ImportDestroyed(late_id))
                .count(),
            1,
            "dead late import is not registered for another revocation"
        );
        late.destroy();
        i.destroy();
        child.t.destroy();
        child.x.destroy();
        child.surface.destroy();
        c.sync();
        tx.send(()).unwrap();
    });
    f.recv(&rx);
    assert!(
        f.manager
            .windows()
            .iter()
            .find(|w| w.title() == "child")
            .unwrap()
            .transient_parent()
            .is_some()
    );
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(
        f.manager
            .windows()
            .iter()
            .find(|w| w.title() == "child")
            .unwrap()
            .transient_parent()
            .is_some()
    );
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(f.only().transient_parent().is_none());
    go.send(()).unwrap();
    f.recv(&rx);
    client.join().unwrap();
    f.drain();
}
#[test]
fn native_foreign_rejects_non_toplevel_export_and_child() {
    for case in 0..2 {
        let f = Fixture::new();
        let peer = f.peer();
        let (tx, rx) = mpsc::channel();
        let client = thread::spawn(move || {
            let mut c = Client::new(peer);
            let plain = c.co.create_surface(&c.q.handle(), ());
            if case == 0 {
                let _e = c.exporter.export_toplevel(&plain, &c.q.handle(), ());
            } else {
                let i = c
                    .importer
                    .import_toplevel("unknown".into(), &c.q.handle(), ());
                i.set_parent_of(&plain);
            }
            tx.send(c.error()).unwrap();
        });
        assert_eq!(
            f.recv(&rx),
            if case == 0 {
                foreign_exporter::Error::InvalidSurface as u32
            } else {
                foreign_imported::Error::InvalidSurface as u32
            }
        );
        client.join().unwrap();
        f.drain();
    }
}

#[test]
fn native_placement_trusted_registry_only_and_actual_window_positions() {
    use lawn_compositor::wayland::{
        privileged_client::PrivilegedClients,
        protocols::window_placement::create_window_placement_global,
    };
    use lawn_compositor::wm::placement::MINIMUM_ON_SCREEN_AREA;
    let f = Fixture::new();
    let privileged = PrivilegedClients::new(&f.server);
    let gate = privileged.gate();
    create_window_placement_global(
        &f.server,
        &f.manager,
        std::sync::Arc::new(move |client| gate.is_trusted(client)),
    )
    .unwrap();
    let ordinary = f.peer();
    let (tx, rx) = mpsc::channel();
    let ordinary_client = thread::spawn(move || {
        let c = Client::new(ordinary);
        let globals = c.globals.contents().clone_list();
        tx.send(
            globals
                .iter()
                .any(|g| g.interface == "cutefish_window_placement_v1"),
        )
        .unwrap();
    });
    assert!(!f.recv(&rx));
    ordinary_client.join().unwrap();
    f.drain();
    let (a, peer) = UnixStream::pair().unwrap();
    privileged.adopt_shell_connection(a).unwrap();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let placement: placement_wire::cutefish_window_placement_v1::CutefishWindowPlacementV1 =
            c.globals.bind(&c.q.handle(), 1..=1, ()).unwrap();
        let t = c.top();
        t.t.set_app_id("org.medusa.test".into());
        placement.set_position(&t.surface, 40, 60);
        t.surface.commit();
        c.sync();
        c.ack_attach(&t.surface, &t.x, 300, 200);
        c.checkpoint(&tx, &permit);
        let id = t.surface.id().protocol_id();
        assert!(c.state.events.contains(&Event::Placement(id, 40, 60)));
        placement.set_position(&t.surface, 200, 100);
        c.checkpoint(&tx, &permit);
        assert!(c.state.events.contains(&Event::Placement(id, 200, 100)));
        c.checkpoint(&tx, &permit);
        assert!(c.state.events.contains(&Event::Placement(id, 120, 80)));
        placement.set_position(&t.surface, 5000, 5000);
        c.checkpoint(&tx, &permit);
        let last = c
            .state
            .events
            .iter()
            .rev()
            .find_map(|e| {
                if let Event::Placement(_, x, y) = e {
                    Some((*x, *y))
                } else {
                    None
                }
            })
            .unwrap();
        assert!(last.0 <= 1280 - MINIMUM_ON_SCREEN_AREA && last.1 <= 800 - MINIMUM_ON_SCREEN_AREA);
        t.t.set_maximized();
        c.checkpoint(&tx, &permit);
        placement.set_position(&t.surface, 100, 100);
        c.checkpoint(&tx, &permit);
        placement.destroy();
        t.t.destroy();
        t.x.destroy();
        t.surface.destroy();
        c.sync();
        tx.send(()).unwrap();
    });
    f.recv(&rx);
    let w = f.only();
    assert_eq!(w.bounds(), Rect::new(40, 60, 300, 200));
    go.send(()).unwrap();
    f.recv(&rx);
    assert_eq!(w.bounds(), Rect::new(200, 100, 300, 200));
    f.dispatcher
        .mutate(|t| w.set_bounds(t, Rect::new(120, 80, 300, 200)))
        .unwrap();
    go.send(()).unwrap();
    f.recv(&rx);
    assert_eq!(w.bounds(), Rect::new(120, 80, 300, 200));
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(
        w.bounds().x() <= 1280 - MINIMUM_ON_SCREEN_AREA
            && w.bounds().y() <= 800 - MINIMUM_ON_SCREEN_AREA
    );
    go.send(()).unwrap();
    f.recv(&rx);
    let max = w.bounds();
    assert_eq!(w.state_type(), WindowStateType::Maximized);
    go.send(()).unwrap();
    f.recv(&rx);
    assert_eq!(w.bounds(), max);
    go.send(()).unwrap();
    f.recv(&rx);
    client.join().unwrap();
    f.drain();
}
#[test]
fn native_placement_initial_offscreen_request_is_clamped() {
    use lawn_compositor::wayland::{
        privileged_client::PrivilegedClients,
        protocols::window_placement::create_window_placement_global,
    };
    use lawn_compositor::wm::placement::MINIMUM_ON_SCREEN_AREA;
    let f = Fixture::new();
    let privileged = PrivilegedClients::new(&f.server);
    let gate = privileged.gate();
    create_window_placement_global(
        &f.server,
        &f.manager,
        std::sync::Arc::new(move |client| gate.is_trusted(client)),
    )
    .unwrap();
    let (a, peer) = UnixStream::pair().unwrap();
    privileged.adopt_shell_connection(a).unwrap();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let p: placement_wire::cutefish_window_placement_v1::CutefishWindowPlacementV1 =
            c.globals.bind(&c.q.handle(), 1..=1, ()).unwrap();
        let t = c.top();
        p.set_position(&t.surface, -5000, -5000);
        t.surface.commit();
        c.sync();
        c.ack_attach(&t.surface, &t.x, 300, 200);
        c.checkpoint(&tx, &permit);
        p.destroy();
        t.t.destroy();
        t.x.destroy();
        t.surface.destroy();
        c.sync();
        tx.send(()).unwrap();
    });
    f.recv(&rx);
    let w = f.only();
    assert!(w.bounds().y() >= 0 && w.bounds().right() >= MINIMUM_ON_SCREEN_AREA);
    go.send(()).unwrap();
    f.recv(&rx);
    client.join().unwrap();
    f.drain();
}

fn preview_presentation_scale(w: &Window) -> f64 {
    w.node()
        .unwrap()
        .with(|n| {
            n.behavior::<WindowAnimation>()
                .unwrap()
                .presentation_scale()
        })
        .unwrap()
}
fn press_drag_origin(f: &Fixture, w: &Window) {
    f.dispatcher
        .mutate(|t| {
            w.set_bounds(t, Rect::new(100, 100, 300, 200));
            f.seat
                .on_pointer_motion(t, 1_000_000, PointF::new(150., 150.), None);
            f.seat
                .on_pointer_button(t, 2_000_000, PointF::new(150., 150.), ev::BTN_LEFT, true);
        })
        .unwrap();
}
#[test]
fn native_toplevel_drag_new_mapped_window_moves_synchronously_and_settles() {
    let f = Fixture::with_scene(true);
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client =
        thread::spawn(move || {
            let mut c = Client::new(peer);
            let _p = c.seat.get_pointer(&c.q.handle(), ());
            let device = c.data_manager.get_data_device(&c.seat, &c.q.handle(), ());
            let origin = c.map(300, 200);
            origin.t.set_title("origin".into());
            c.checkpoint(&tx, &permit);
            c.sync();
            let source = c.data_source();
            let drag = c
                .drag_manager
                .get_xdg_toplevel_drag(&source, &c.q.handle(), ());
            device.start_drag(Some(&source), &origin.surface, None, c.press_serial());
            c.sync();
            let detached = c.top();
            detached.t.set_title("detached".into());
            drag.attach(&detached.t, 20, 10);
            detached.surface.commit();
            c.sync();
            c.ack_attach(&detached.surface, &detached.x, 200, 150);
            c.checkpoint(&tx, &permit);
            assert!(c.state.events.iter().any(
                |e| matches!(e,Event::DndEnter(_,id) if *id==origin.surface.id().protocol_id())
            ));
            c.checkpoint(&tx, &permit);
            assert_eq!(
                c.state
                    .events
                    .iter()
                    .filter(|e| **e == Event::DndPerformed)
                    .count(),
                1
            );
            assert_eq!(
                c.state
                    .events
                    .iter()
                    .filter(|e| **e == Event::DndCancelled)
                    .count(),
                1
            );
            drag.destroy();
            source.destroy();
            c.sync();
            tx.send(()).unwrap();
        });
    f.recv(&rx);
    let origin = f.only();
    press_drag_origin(&f, &origin);
    go.send(()).unwrap();
    f.recv(&rx);
    let detached = f
        .manager
        .windows()
        .into_iter()
        .find(|w| w.title() == "detached")
        .unwrap();
    assert_eq!(detached.bounds(), Rect::new(130, 140, 200, 150));
    assert!(detached.is_drag_preview());
    assert!(!detached.is_active());
    assert!(origin.is_active());
    assert_eq!(detached.opacity(), 1.);
    assert_eq!(preview_presentation_scale(&detached), 0.5);
    assert_eq!(
        f.manager.event_handler().dragged_window().unwrap().id(),
        detached.id()
    );
    assert!(
        detached
            .node()
            .unwrap()
            .with(|n| n.is_event_targeting_blocked())
            .unwrap()
    );
    f.dispatcher
        .mutate(|t| {
            f.seat
                .on_pointer_motion(t, 3_000_000, PointF::new(250., 200.), None);
            assert_eq!(detached.bounds(), Rect::new(230, 190, 200, 150));
            assert_eq!(f.seat.drag().target(), origin.root_surface());
            f.seat
                .on_pointer_button(t, 4_000_000, PointF::new(250., 200.), ev::BTN_LEFT, false);
        })
        .unwrap();
    assert!(!f.seat.drag().active());
    assert!(!f.manager.event_handler().is_dragging());
    assert_eq!(detached.bounds(), Rect::new(230, 190, 200, 150));
    assert!(!detached.is_drag_preview());
    assert!(detached.is_active());
    assert_eq!(detached.opacity(), 1.);
    assert!(
        !detached
            .node()
            .unwrap()
            .with(|n| n.is_event_targeting_blocked())
            .unwrap()
    );
    go.send(()).unwrap();
    f.recv(&rx);
    go.send(()).unwrap();
    f.recv(&rx);
    client.join().unwrap();
    f.drain();
}

#[test]
fn native_toplevel_drag_icon_crossfade_and_preview_resize() {
    let f = Fixture::with_scene(true);
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let _p = c.seat.get_pointer(&c.q.handle(), ());
        let device = c.data_manager.get_data_device(&c.seat, &c.q.handle(), ());
        let origin = c.map(300, 200);
        origin.t.set_title("origin".into());
        c.checkpoint(&tx, &permit);
        c.sync();
        let source = c.data_source();
        let drag = c
            .drag_manager
            .get_xdg_toplevel_drag(&source, &c.q.handle(), ());
        let icon = c.co.create_surface(&c.q.handle(), ());
        device.start_drag(
            Some(&source),
            &origin.surface,
            Some(&icon),
            c.press_serial(),
        );
        c.sync();
        let detached = c.top();
        detached.t.set_title("detached".into());
        drag.attach(&detached.t, 20, 10);
        detached.surface.commit();
        c.sync();
        c.ack_attach(&detached.surface, &detached.x, 1280, 800);
        c.checkpoint(&tx, &permit);
        let b = c.buffer(200, 150);
        detached.surface.attach(Some(&b), 0, 0);
        detached.surface.damage(0, 0, 200, 150);
        detached.surface.commit();
        c.checkpoint(&tx, &permit);
        c.checkpoint(&tx, &permit);
        drag.destroy();
        source.destroy();
        icon.destroy();
        c.sync();
        tx.send(()).unwrap();
    });
    f.recv(&rx);
    let origin = f.only();
    press_drag_origin(&f, &origin);
    go.send(()).unwrap();
    f.recv(&rx);
    let detached = f
        .manager
        .windows()
        .into_iter()
        .find(|w| w.title() == "detached")
        .unwrap();
    assert_eq!(detached.bounds(), Rect::new(130, 140, 1280, 800));
    assert_eq!(preview_presentation_scale(&detached), 320. / 1280.);
    assert_eq!(detached.opacity(), 0.);
    assert_eq!(f.seat.drag().icon_opacity(), 1.);
    go.send(()).unwrap();
    f.recv(&rx);
    assert_eq!(detached.bounds(), Rect::new(130, 140, 200, 150));
    assert_eq!(preview_presentation_scale(&detached), 0.5);
    f.dispatcher
        .mutate(|t| {
            f.seat
                .on_pointer_motion(t, 3_000_000, PointF::new(150., 220.), None);
            assert!((detached.opacity() - 0.5).abs() < 0.001);
            assert!((f.seat.drag().icon_opacity() - 0.5).abs() < 0.001);
            f.seat
                .on_pointer_motion(t, 4_000_000, PointF::new(150., 400.), None);
            assert_eq!(detached.opacity(), 1.);
            assert_eq!(f.seat.drag().icon_opacity(), 0.);
            f.seat
                .on_pointer_button(t, 5_000_000, PointF::new(150., 400.), ev::BTN_LEFT, false);
        })
        .unwrap();
    assert_eq!(detached.opacity(), 1.);
    assert!(!detached.is_drag_preview());
    go.send(()).unwrap();
    f.recv(&rx);
    go.send(()).unwrap();
    f.recv(&rx);
    client.join().unwrap();
    f.drain();
}

#[test]
fn native_toplevel_drag_escape_reverts_existing_window() {
    let f = Fixture::with_scene(true);
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let _p = c.seat.get_pointer(&c.q.handle(), ());
        let dev = c.data_manager.get_data_device(&c.seat, &c.q.handle(), ());
        let t = c.map(300, 200);
        c.checkpoint(&tx, &permit);
        c.sync();
        let source = c.data_source();
        let drag = c
            .drag_manager
            .get_xdg_toplevel_drag(&source, &c.q.handle(), ());
        drag.attach(&t.t, 50, 50);
        dev.start_drag(Some(&source), &t.surface, None, c.press_serial());
        c.checkpoint(&tx, &permit);
        c.checkpoint(&tx, &permit);
        assert!(!c.state.events.contains(&Event::DndPerformed));
        assert!(c.state.events.contains(&Event::DndCancelled));
        drag.destroy();
        source.destroy();
        c.sync();
        tx.send(()).unwrap();
    });
    f.recv(&rx);
    let w = f.only();
    press_drag_origin(&f, &w);
    go.send(()).unwrap();
    f.recv(&rx);
    assert_eq!(
        f.manager.event_handler().dragged_window().unwrap().id(),
        w.id()
    );
    f.dispatcher
        .mutate(|t| {
            f.seat
                .on_pointer_motion(t, 3_000_000, PointF::new(300., 250.), None);
            assert_eq!(w.bounds(), Rect::new(250, 200, 300, 200));
            f.seat.route_key(t, 4_000_000, ev::KEY_ESC, true);
            f.seat.route_key(t, 5_000_000, ev::KEY_ESC, false);
            f.seat
                .on_pointer_button(t, 6_000_000, PointF::new(300., 250.), ev::BTN_LEFT, false);
        })
        .unwrap();
    assert!(!f.seat.drag().active());
    assert!(!f.manager.event_handler().is_dragging());
    assert_eq!(w.bounds(), Rect::new(100, 100, 300, 200));
    go.send(()).unwrap();
    f.recv(&rx);
    go.send(()).unwrap();
    f.recv(&rx);
    client.join().unwrap();
    f.drain();
}

#[test]
fn native_toplevel_drag_duplicate_source_attach_selection_and_ongoing_error() {
    for (case, expected) in [
        (0, td_manager::Error::InvalidSource as u32),
        (1, td::Error::ToplevelAttached as u32),
        (2, wl_data_source::Error::InvalidSource as u32),
        (3, td::Error::OngoingDrag as u32),
    ] {
        let f = Fixture::with_scene(true);
        let peer = f.peer();
        let (tx, rx) = mpsc::channel();
        let (go, permit) = mpsc::channel();
        let client = thread::spawn(move || {
            let mut c = Client::new(peer);
            let _p = c.seat.get_pointer(&c.q.handle(), ());
            let dev = c.data_manager.get_data_device(&c.seat, &c.q.handle(), ());
            let t = c.map(300, 200);
            c.checkpoint(&tx, &permit);
            c.sync();
            let source = if case == 2 {
                let source = c.data_manager.create_data_source(&c.q.handle(), ());
                source.offer("text/plain".into());
                source
            } else {
                c.data_source()
            };
            let drag = c
                .drag_manager
                .get_xdg_toplevel_drag(&source, &c.q.handle(), ());
            match case {
                0 => {
                    let _dup = c
                        .drag_manager
                        .get_xdg_toplevel_drag(&source, &c.q.handle(), ());
                }
                1 => {
                    let other = c.top();
                    drag.attach(&t.t, 0, 0);
                    drag.attach(&other.t, 0, 0);
                }
                2 => dev.set_selection(Some(&source), c.press_serial()),
                3 => {
                    drag.attach(&t.t, 50, 50);
                    dev.start_drag(Some(&source), &t.surface, None, c.press_serial());
                    drag.destroy();
                }
                _ => unreachable!(),
            }
            let code = c.error();
            tx.send(()).unwrap();
            permit.recv().unwrap();
            assert_eq!(code, expected);
        });
        f.recv(&rx);
        press_drag_origin(&f, &f.only());
        go.send(()).unwrap();
        f.recv(&rx);
        go.send(()).unwrap();
        client.join().unwrap();
        f.drain();
        assert!(f.manager.windows().is_empty());
        assert!(!f.manager.event_handler().is_dragging());
    }
}

#[test]
fn native_toplevel_drag_defunct_never_mapped_surface_does_not_attach() {
    let f = Fixture::new();
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let gone = c.top();
        gone.surface.commit();
        c.sync();
        gone.surface.destroy();
        let next = c.top();
        let source = c.data_source();
        let drag = c
            .drag_manager
            .get_xdg_toplevel_drag(&source, &c.q.handle(), ());
        drag.attach(&gone.t, 0, 0);
        drag.attach(&next.t, 0, 0);
        c.sync();
        drag.destroy();
        gone.t.destroy();
        gone.x.destroy();
        next.t.destroy();
        next.x.destroy();
        next.surface.destroy();
        source.destroy();
        c.sync();
        tx.send(()).unwrap();
    });
    f.recv(&rx);
    client.join().unwrap();
    f.drain();
    assert!(f.manager.windows().is_empty());
}

#[test]
fn native_toplevel_drag_docking_waits_for_target_commit_and_cancel_settles() {
    use lawn_compositor::wm::toplevel_drag::SETTLE_DELAY;
    let f = Fixture::with_scene(true);
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let _p = c.seat.get_pointer(&c.q.handle(), ());
        let dev = c.data_manager.get_data_device(&c.seat, &c.q.handle(), ());
        let origin = c.map(300, 200);
        origin.t.set_title("origin".into());
        c.checkpoint(&tx, &permit);
        c.sync();
        let source = c.data_source();
        let drag = c
            .drag_manager
            .get_xdg_toplevel_drag(&source, &c.q.handle(), ());
        dev.start_drag(Some(&source), &origin.surface, None, c.press_serial());
        c.sync();
        let detached = c.top();
        detached.t.set_title("preview".into());
        drag.attach(&detached.t, 20, 10);
        detached.surface.commit();
        c.sync();
        c.ack_attach(&detached.surface, &detached.x, 200, 150);
        // The actual native offer and its enter serial, not a fabricated accept.
        let serial = c
            .state
            .events
            .iter()
            .rev()
            .find_map(|e| match e {
                Event::DndEnter(serial, id) if *id == origin.surface.id().protocol_id() => {
                    Some(*serial)
                }
                _ => None,
            })
            .unwrap();
        let offer = c.state.drag_offer.as_ref().unwrap();
        offer.accept(serial, Some("application/x-cutefish-tab".into()));
        offer.set_actions(
            wl_data_device_manager::DndAction::Move,
            wl_data_device_manager::DndAction::Move,
        );
        c.checkpoint(&tx, &permit);
        origin.surface.damage(0, 0, 10, 10);
        origin.surface.commit();
        c.checkpoint(&tx, &permit);
        c.checkpoint(&tx, &permit);
        drag.destroy();
        source.destroy();
        detached.t.destroy();
        detached.x.destroy();
        detached.surface.destroy();
        c.sync();
        tx.send(()).unwrap();
    });
    f.recv(&rx);
    let origin = f.only();
    press_drag_origin(&f, &origin);
    go.send(()).unwrap();
    f.recv(&rx);
    let preview = f
        .manager
        .windows()
        .into_iter()
        .find(|w| w.title() == "preview")
        .unwrap();
    assert_eq!(preview.opacity(), 1.);
    go.send(()).unwrap();
    f.recv(&rx);
    assert_eq!(preview.opacity(), 0.);
    f.dispatcher
        .mutate(|t| {
            f.seat
                .on_pointer_motion(t, 3_000_000, PointF::new(600., 500.), None);
            assert_eq!(preview.opacity(), 1.);
            f.seat.route_key(t, 4_000_000, ev::KEY_ESC, true);
            f.seat.route_key(t, 5_000_000, ev::KEY_ESC, false);
            assert_eq!(preview.opacity(), 0.);
            f.seat
                .on_pointer_button(t, 6_000_000, PointF::new(600., 500.), ev::BTN_LEFT, false);
        })
        .unwrap();
    assert!(!f.seat.drag().active());
    assert!(!preview.is_active());
    assert!(preview.is_drag_preview());
    let deadline = Instant::now() + SETTLE_DELAY + Duration::from_secs(1);
    while preview.is_drag_preview() {
        assert!(Instant::now() < deadline);
        f.tick();
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(preview.opacity(), 1.);
    go.send(()).unwrap();
    f.recv(&rx);
    go.send(()).unwrap();
    f.recv(&rx);
    client.join().unwrap();
    f.drain();
}

#[test]
fn native_toplevel_drag_unmap_detach_then_reattach_and_drop_target_activation() {
    let f = Fixture::with_scene(true);
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let _p = c.seat.get_pointer(&c.q.handle(), ());
        let dev = c.data_manager.get_data_device(&c.seat, &c.q.handle(), ());
        let target = c.map(300, 200);
        target.t.set_title("target".into());
        let origin = c.map(300, 200);
        origin.t.set_title("origin".into());
        c.checkpoint(&tx, &permit);
        c.sync();
        let source = c.data_source();
        let drag = c
            .drag_manager
            .get_xdg_toplevel_drag(&source, &c.q.handle(), ());
        dev.start_drag(Some(&source), &origin.surface, None, c.press_serial());
        c.sync();
        let detached = c.top();
        detached.t.set_title("preview".into());
        drag.attach(&detached.t, 20, 10);
        detached.surface.commit();
        c.sync();
        c.ack_attach(&detached.surface, &detached.x, 200, 150);
        c.checkpoint(&tx, &permit);
        detached.surface.attach(None, 0, 0);
        detached.surface.commit();
        c.checkpoint(&tx, &permit);
        drag.attach(&detached.t, 20, 10);
        detached.surface.commit();
        c.sync();
        c.ack_attach(&detached.surface, &detached.x, 200, 150);
        c.checkpoint(&tx, &permit);
        detached.surface.attach(None, 0, 0);
        detached.surface.commit();
        c.checkpoint(&tx, &permit);
        drag.destroy();
        source.destroy();
        c.sync();
        tx.send(()).unwrap();
    });
    f.recv(&rx);
    let ws = f.manager.windows();
    let origin = ws.iter().find(|w| w.title() == "origin").unwrap();
    let target = ws.iter().find(|w| w.title() == "target").unwrap();
    f.dispatcher
        .mutate(|t| target.set_bounds(t, Rect::new(500, 100, 300, 200)))
        .unwrap();
    press_drag_origin(&f, origin);
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(f.manager.event_handler().is_dragging());
    go.send(()).unwrap();
    f.recv(&rx);
    assert_eq!(f.manager.windows().len(), 2);
    assert!(f.seat.drag().active());
    assert!(!f.manager.event_handler().is_dragging());
    f.dispatcher
        .mutate(|t| {
            f.seat
                .on_pointer_motion(t, 3_000_000, PointF::new(200., 200.), None)
        })
        .unwrap();
    assert_eq!(origin.bounds(), Rect::new(100, 100, 300, 200));
    go.send(()).unwrap();
    f.recv(&rx);
    let preview = f
        .manager
        .windows()
        .into_iter()
        .find(|w| w.title() == "preview")
        .unwrap();
    assert!(preview.is_drag_preview());
    f.dispatcher
        .mutate(|t| {
            f.seat
                .on_pointer_motion(t, 4_000_000, PointF::new(600., 200.), None);
            f.seat
                .on_pointer_button(t, 5_000_000, PointF::new(600., 200.), ev::BTN_LEFT, false);
        })
        .unwrap();
    assert!(preview.is_active());
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(target.is_active());
    assert_eq!(f.manager.windows().len(), 2);
    go.send(()).unwrap();
    f.recv(&rx);
    client.join().unwrap();
    f.drain();
}

#[test]
fn native_toplevel_drag_unmapped_origin_does_not_cancel_real_offer_drop() {
    let f = Fixture::with_scene(true);
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let _p = c.seat.get_pointer(&c.q.handle(), ());
        let dev = c.data_manager.get_data_device(&c.seat, &c.q.handle(), ());
        let target = c.map(300, 200);
        target.t.set_title("target".into());
        let origin = c.map(300, 200);
        origin.t.set_title("origin".into());
        c.checkpoint(&tx, &permit);
        c.sync();
        let source = c.data_source();
        let drag = c
            .drag_manager
            .get_xdg_toplevel_drag(&source, &c.q.handle(), ());
        dev.start_drag(Some(&source), &origin.surface, None, c.press_serial());
        drag.attach(&origin.t, 50, 50);
        c.checkpoint(&tx, &permit);
        c.sync();
        let serial = c
            .state
            .events
            .iter()
            .rev()
            .find_map(|e| match e {
                Event::DndEnter(serial, id) if *id == target.surface.id().protocol_id() => {
                    Some(*serial)
                }
                _ => None,
            })
            .unwrap();
        let offer = c.state.drag_offer.as_ref().unwrap();
        offer.accept(serial, Some("application/x-cutefish-tab".into()));
        offer.set_actions(
            wl_data_device_manager::DndAction::Move,
            wl_data_device_manager::DndAction::Move,
        );
        c.sync();
        origin.surface.attach(None, 0, 0);
        origin.surface.commit();
        origin.t.destroy();
        origin.x.destroy();
        c.checkpoint(&tx, &permit);
        c.sync();
        assert!(c.state.events.contains(&Event::DndPerformed));
        assert!(c.state.events.contains(&Event::DndDrop));
        assert!(!c.state.events.contains(&Event::DndCancelled));
        let offer = c.state.drag_offer.take().unwrap();
        offer.finish();
        offer.destroy();
        c.sync();
        assert!(c.state.events.contains(&Event::DndFinished));
        drag.destroy();
        source.destroy();
        origin.surface.destroy();
        c.sync();
        tx.send(()).unwrap();
    });
    f.recv(&rx);
    let ws = f.manager.windows();
    let origin = ws.iter().find(|w| w.title() == "origin").unwrap();
    let target = ws.iter().find(|w| w.title() == "target").unwrap();
    f.dispatcher
        .mutate(|t| target.set_bounds(t, Rect::new(500, 100, 300, 200)))
        .unwrap();
    press_drag_origin(&f, origin);
    go.send(()).unwrap();
    f.recv(&rx);
    f.dispatcher
        .mutate(|t| {
            f.seat
                .on_pointer_motion(t, 3_000_000, PointF::new(550., 150.), None)
        })
        .unwrap();
    assert_eq!(f.seat.drag().target(), target.root_surface());
    go.send(()).unwrap();
    f.recv(&rx);
    assert_eq!(f.manager.windows().len(), 1);
    assert!(f.seat.drag().active());
    assert!(!f.manager.event_handler().is_dragging());
    f.dispatcher
        .mutate(|t| {
            f.seat
                .on_pointer_motion(t, 4_000_000, PointF::new(560., 160.), None);
            f.seat
                .on_pointer_button(t, 5_000_000, PointF::new(560., 160.), ev::BTN_LEFT, false);
        })
        .unwrap();
    assert!(!f.seat.drag().active());
    go.send(()).unwrap();
    f.recv(&rx);
    client.join().unwrap();
    f.drain();
}

#[test]
fn native_toplevel_drag_dock_subsurface_then_attach_target_and_destroy_releases_watch() {
    let f = Fixture::with_scene(true);
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let _p = c.seat.get_pointer(&c.q.handle(), ());
        let dev = c.data_manager.get_data_device(&c.seat, &c.q.handle(), ());
        let target = c.map(300, 200);
        target.t.set_title("target".into());
        let child = c.co.create_surface(&c.q.handle(), ());
        let sub = c
            .sub
            .get_subsurface(&child, &target.surface, &c.q.handle(), ());
        let b = c.buffer(100, 100);
        child.attach(Some(&b), 0, 0);
        child.damage(0, 0, 100, 100);
        child.commit();
        target.surface.commit();
        let origin = c.map(300, 200);
        origin.t.set_title("origin".into());
        c.checkpoint(&tx, &permit);
        c.sync();
        let source = c.data_source();
        let drag = c
            .drag_manager
            .get_xdg_toplevel_drag(&source, &c.q.handle(), ());
        dev.start_drag(Some(&source), &origin.surface, None, c.press_serial());
        c.sync();
        let detached = c.top();
        detached.t.set_title("preview".into());
        drag.attach(&detached.t, 20, 10);
        detached.surface.commit();
        c.sync();
        c.ack_attach(&detached.surface, &detached.x, 200, 150);
        c.checkpoint(&tx, &permit);
        c.sync();
        let serial = c
            .state
            .events
            .iter()
            .rev()
            .find_map(|e| match e {
                Event::DndEnter(serial, id) if *id == child.id().protocol_id() => Some(*serial),
                _ => None,
            })
            .unwrap();
        let offer = c.state.drag_offer.as_ref().unwrap();
        offer.accept(serial, Some("application/x-cutefish-tab".into()));
        offer.set_actions(
            wl_data_device_manager::DndAction::Move,
            wl_data_device_manager::DndAction::Move,
        );
        c.sync();
        detached.surface.attach(None, 0, 0);
        detached.surface.commit();
        drag.attach(&target.t, 0, 0);
        c.sync();
        target.surface.attach(None, 0, 0);
        target.surface.commit();
        target.t.destroy();
        target.x.destroy();
        target.surface.destroy();
        c.checkpoint(&tx, &permit);
        sub.destroy();
        child.destroy();
        b.destroy();
        drag.destroy();
        source.destroy();
        c.sync();
        tx.send(()).unwrap();
    });
    f.recv(&rx);
    let ws = f.manager.windows();
    let origin = ws.iter().find(|w| w.title() == "origin").unwrap();
    let target = ws.iter().find(|w| w.title() == "target").unwrap();
    f.dispatcher
        .mutate(|t| target.set_bounds(t, Rect::new(500, 100, 300, 200)))
        .unwrap();
    press_drag_origin(&f, origin);
    go.send(()).unwrap();
    f.recv(&rx);
    f.dispatcher
        .mutate(|t| {
            f.seat
                .on_pointer_motion(t, 3_000_000, PointF::new(550., 150.), None)
        })
        .unwrap();
    assert_ne!(f.seat.drag().target(), target.root_surface());
    assert!(f.seat.drag().target().is_some());
    go.send(()).unwrap();
    f.recv(&rx);
    assert_eq!(f.manager.windows().len(), 1);
    assert!(f.seat.drag().active());
    f.dispatcher
        .mutate(|t| {
            f.seat
                .on_pointer_motion(t, 4_000_000, PointF::new(200., 150.), None);
            f.seat
                .on_pointer_button(t, 5_000_000, PointF::new(200., 150.), ev::BTN_LEFT, false);
        })
        .unwrap();
    assert!(!f.seat.drag().active());
    assert!(!f.manager.event_handler().is_dragging());
    go.send(()).unwrap();
    f.recv(&rx);
    client.join().unwrap();
    f.drain();
}
#[test]
fn native_self_drop_destination_event_precedes_source_completion() {
    let f = Fixture::with_scene(true);
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let _p = c.seat.get_pointer(&c.q.handle(), ());
        let dev = c.data_manager.get_data_device(&c.seat, &c.q.handle(), ());
        let origin = c.map(300, 200);
        c.checkpoint(&tx, &permit);
        c.sync();
        let source = c.data_source();
        dev.start_drag(Some(&source), &origin.surface, None, c.press_serial());
        c.sync();
        let serial = c
            .state
            .events
            .iter()
            .rev()
            .find_map(|e| match e {
                Event::DndEnter(serial, id) if *id == origin.surface.id().protocol_id() => {
                    Some(*serial)
                }
                _ => None,
            })
            .unwrap();
        let offer = c.state.drag_offer.as_ref().unwrap();
        offer.accept(serial, Some("application/x-cutefish-tab".into()));
        offer.set_actions(
            wl_data_device_manager::DndAction::Move,
            wl_data_device_manager::DndAction::Move,
        );
        c.checkpoint(&tx, &permit);
        c.sync();
        let offer = c.state.drag_offer.take().unwrap();
        offer.finish();
        offer.destroy();
        c.sync();
        let events: Vec<_> = c
            .state
            .events
            .iter()
            .filter(|e| {
                matches!(
                    e,
                    Event::DndDrop | Event::DndPerformed | Event::DndFinished | Event::DndCancelled
                )
            })
            .cloned()
            .collect();
        assert_eq!(
            events,
            vec![Event::DndDrop, Event::DndPerformed, Event::DndFinished]
        );
        source.destroy();
        c.sync();
        tx.send(()).unwrap();
    });
    f.recv(&rx);
    let origin = f.only();
    press_drag_origin(&f, &origin);
    go.send(()).unwrap();
    f.recv(&rx);
    f.dispatcher
        .mutate(|t| {
            f.seat
                .on_pointer_button(t, 3_000_000, PointF::new(150., 150.), ev::BTN_LEFT, false)
        })
        .unwrap();
    go.send(()).unwrap();
    f.recv(&rx);
    client.join().unwrap();
    f.drain();
}

struct NativeStatusBar {
    shell: Rc<lawn_compositor::wm::shell_surface::ShellSurface>,
    root: lawn_compositor::compositor::sub_surface::SurfaceId,
    _buffer: Rc<dyn lawn_compositor::compositor::surface::SurfaceBuffer>,
}
fn show_status_bar(f: &Fixture) -> NativeStatusBar {
    use lawn_compositor::{
        compositor::{shm_pool::ShmPool, surface::SurfaceBuffer},
        render::texture::PixelFormat,
        wm::{
            shell_surface::ShellSurface,
            types::{FocusPolicy, WindowRole},
            window_manager::ShellWindowMetadata,
        },
    };
    let fd = rustix::fs::memfd_create("status-bar", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
    let file = File::from(fd);
    let size = Size::new(1280, 32);
    let bytes = size.width * size.height * 4;
    file.set_len(bytes as u64).unwrap();
    let pool = ShmPool::create(file.into(), bytes).unwrap();
    let buffer: Rc<dyn SurfaceBuffer> = Rc::new(
        pool.create_buffer(size, 0, size.width * 4, PixelFormat::Bgra8888)
            .unwrap(),
    );
    let (shell, root) = f
        .dispatcher
        .mutate(|t| {
            let root = t.create_surface();
            let shell = ShellSurface::new(t, f.dispatcher.clone(), &f.manager, root).unwrap();
            f.manager.set_shell_metadata(
                t,
                root,
                ShellWindowMetadata {
                    role: WindowRole::Panel,
                    focus_policy: FocusPolicy::NoFocus,
                    ..Default::default()
                },
            );
            assert!(shell.set_toplevel(t));
            t.surface_mut(root)
                .unwrap()
                .attach(Some(&buffer), Point::default());
            t.commit(root);
            let w = shell.window().unwrap();
            w.set_bounds(t, Rect::new(0, 0, 1280, 32));
            // Native source layout now owns panel entry animation. These
            // protocol fixtures target an already-visible status bar, and
            // must advance the existing owner before hit-testing its children.
            f.manager.dock_layout().advance(t, 1000.);
            f.manager.dock_layout().advance(
                t,
                1000. + f64::from(lawn_compositor::wm::dock_layout_manager::SLIDE_DURATION_MS),
            );
            assert_eq!(w.presentation_offset(), Point::default());
            assert!(!w.is_presentation_hidden());
            let items = f.manager.status_items();
            items.set_bar_origin(Point::default());
            items.set_limits(32, 300);
            items.set_appearance(true, 0xffffffff);
            items.set_bar(t, Some(root), Some(&shell));
            (shell, root)
        })
        .unwrap();
    NativeStatusBar {
        shell,
        root,
        _buffer: buffer,
    }
}
fn layout_status_bar(f: &Fixture, bar: &NativeStatusBar) {
    f.dispatcher
        .mutate(|t| {
            let items = f.manager.status_items();
            let mut x = 700;
            for item in items.items().into_iter().rev() {
                if item.is_shown() {
                    x -= item.width() + 6;
                    item.place(t, Point::new(x + 3, 0));
                } else {
                    item.unplace(t);
                }
            }
            t.commit(bar.root);
        })
        .unwrap();
}
fn hide_status_bar(f: &Fixture, bar: NativeStatusBar) {
    f.dispatcher
        .mutate(|t| {
            f.manager.status_items().set_bar(t, None, None);
            bar.shell.shutdown(t);
            t.destroy_surface(bar.root);
        })
        .unwrap();
}
#[test]
fn native_status_item_configure_place_pointer_sync_and_appearance() {
    let f = Fixture::with_scene(true);
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let _pointer = c.seat.get_pointer(&c.q.handle(), ());
        let s = c.co.create_surface(&c.q.handle(), ());
        let item = c.status_manager.get_status_item(&s, &c.q.handle(), ());
        let id = item.id().protocol_id();
        c.checkpoint(&tx, &permit);
        assert!(
            !c.state
                .events
                .iter()
                .any(|e| matches!(e, Event::StatusConfigure(..)))
        );
        c.checkpoint(&tx, &permit);
        assert!(
            c.state
                .events
                .contains(&Event::StatusAppearance(id, 1, 0xffffffff))
        );
        assert!(c.state.events.contains(&Event::StatusHighlight(id, 0)));
        let serial = c.status_serial(&item);
        item.ack_configure(serial);
        let b = c.buffer(40, 32);
        s.attach(Some(&b), 0, 0);
        s.commit();
        c.checkpoint(&tx, &permit);
        c.checkpoint(&tx, &permit);
        assert!(
            c.state
                .events
                .contains(&Event::StatusPlaced(id, 657, 0, 40, 32))
        );
        assert!(c.state.events.iter().any(|e| matches!(e, Event::Press(_))));
        c.sync();
        let serial = c.status_serial(&item);
        item.ack_configure(serial);
        let b = c.buffer(60, 28);
        s.attach(Some(&b), 0, 0);
        s.commit();
        c.checkpoint(&tx, &permit);
        c.checkpoint(&tx, &permit);
        assert!(
            c.state
                .events
                .contains(&Event::StatusPlaced(id, 637, 0, 60, 28))
        );
        assert!(
            c.state
                .events
                .contains(&Event::StatusAppearance(id, 0, 0xd9000000))
        );
        assert!(
            c.state
                .events
                .iter()
                .any(|e| matches!(e,Event::StatusConfigure(i,_,28,300) if *i==id))
        );
        item.destroy();
        s.destroy();
        c.sync();
        tx.send(()).unwrap();
    });
    f.recv(&rx);
    let items = f.manager.status_items();
    assert_eq!(items.items().len(), 1);
    assert!(!items.items()[0].is_shown());
    let bar = show_status_bar(&f);
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(!items.items()[0].is_shown());
    go.send(()).unwrap();
    f.recv(&rx);
    let item = items.items()[0].clone();
    assert!(item.is_shown());
    assert_eq!(item.width(), 40);
    layout_status_bar(&f, &bar);
    assert_eq!(item.screen_rect(), Rect::new(657, 0, 40, 32));
    assert_eq!(
        f.dispatcher
            .read(|t| t.parent_surface(item.surface().unwrap())),
        Some(bar.root)
    );
    f.dispatcher
        .mutate(|t| {
            f.seat
                .on_pointer_motion(t, 1_000_000, PointF::new(670., 10.), None);
            f.seat
                .on_pointer_button(t, 2_000_000, PointF::new(670., 10.), ev::BTN_LEFT, true);
            f.seat
                .on_pointer_button(t, 3_000_000, PointF::new(670., 10.), ev::BTN_LEFT, false);
        })
        .unwrap();
    assert_eq!(f.seat.pointer_focus(), item.surface());
    go.send(()).unwrap();
    f.recv(&rx);
    items.set_appearance(false, 0xd9000000);
    items.set_limits(28, 300);
    go.send(()).unwrap();
    f.recv(&rx);
    assert_eq!(item.width(), 60);
    let root = item.surface().unwrap();
    assert_eq!(
        f.dispatcher
            .read(|t| t.surface(root).unwrap().content_size()),
        Size::new(40, 32)
    );
    layout_status_bar(&f, &bar);
    assert_eq!(
        f.dispatcher
            .read(|t| t.surface(root).unwrap().content_size()),
        Size::new(60, 28)
    );
    assert_eq!(item.screen_rect(), Rect::new(637, 0, 60, 28));
    go.send(()).unwrap();
    f.recv(&rx);
    go.send(()).unwrap();
    f.recv(&rx);
    client.join().unwrap();
    f.drain();
    assert!(items.items().is_empty());
    hide_status_bar(&f, bar);
}

#[test]
fn native_status_item_popup_uses_anchor_serial_focus_highlight_and_destroy() {
    let f = Fixture::with_scene(true);
    let bar = show_status_bar(&f);
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let _p = c.seat.get_pointer(&c.q.handle(), ());
        let s = c.co.create_surface(&c.q.handle(), ());
        let item = c.status_manager.get_status_item(&s, &c.q.handle(), ());
        let id = item.id().protocol_id();
        c.sync();
        item.ack_configure(c.status_serial(&item));
        let b = c.buffer(40, 32);
        s.attach(Some(&b), 0, 0);
        s.commit();
        c.checkpoint(&tx, &permit);
        c.sync();
        let (ps, px) = c.make_surface();
        let p = c.base.create_positioner(&c.q.handle(), ());
        p.set_size(100, 60);
        p.set_anchor_rect(0, 0, 40, 32);
        p.set_anchor(pos::Anchor::Bottom);
        p.set_gravity(pos::Gravity::Bottom);
        let popup = px.get_popup(None, &p, &c.q.handle(), ());
        let pid = popup.id().protocol_id();
        popup.grab(&c.seat, c.press_serial());
        item.get_popup(&popup);
        p.destroy();
        c.sync();
        assert!(
            c.state
                .events
                .contains(&Event::Popup(pid, 627, 32, 100, 60))
        );
        c.ack_attach(&ps, &px, 100, 60);
        c.checkpoint(&tx, &permit);
        assert!(c.state.events.contains(&Event::StatusHighlight(id, 1)));
        item.destroy();
        c.checkpoint(&tx, &permit);
        assert!(c.state.events.contains(&Event::Done(pid)));
        popup.destroy();
        px.destroy();
        ps.destroy();
        s.destroy();
        c.sync();
        tx.send(()).unwrap();
    });
    f.recv(&rx);
    layout_status_bar(&f, &bar);
    let items = f.manager.status_items();
    let item = items.items()[0].clone();
    f.dispatcher
        .mutate(|t| {
            f.seat
                .on_pointer_motion(t, 1_000_000, PointF::new(670., 10.), None);
            f.seat
                .on_pointer_button(t, 2_000_000, PointF::new(670., 10.), ev::BTN_LEFT, true);
            f.seat
                .on_pointer_button(t, 3_000_000, PointF::new(670., 10.), ev::BTN_LEFT, false);
        })
        .unwrap();
    go.send(()).unwrap();
    f.recv(&rx);
    let grabs = f.manager.popup_grabs();
    assert_eq!(grabs.len(), 1);
    assert!(Rc::ptr_eq(&grabs[0].popup_parent().unwrap(), &bar.shell));
    assert_eq!(
        grabs[0].window().unwrap().bounds(),
        Rect::new(627, 32, 100, 60)
    );
    assert!(item.is_highlighted());
    assert_eq!(f.seat.focused_surface(), item.surface());
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(items.items().is_empty());
    assert!(f.manager.popup_grabs().is_empty());
    go.send(()).unwrap();
    f.recv(&rx);
    client.join().unwrap();
    f.drain();
    assert!(f.manager.popup_grabs().is_empty());
    hide_status_bar(&f, bar);
}

#[test]
fn native_status_item_protocol_errors_and_unplaced_popup() {
    for (case, code) in [
        (0, status::Error::UnconfiguredBuffer as u32),
        (1, status_manager::Error::Role as u32),
        (2, status::Error::InvalidSerial as u32),
        (3, status::Error::InvalidValue as u32),
        (4, status::Error::InvalidPopup as u32),
    ] {
        let f = Fixture::with_scene(true);
        let bar = if case >= 2 {
            Some(show_status_bar(&f))
        } else {
            None
        };
        let peer = f.peer();
        let (tx, rx) = mpsc::channel();
        let client = thread::spawn(move || {
            let mut c = Client::new(peer);
            if case == 1 {
                let t = c.top();
                let _item = c
                    .status_manager
                    .get_status_item(&t.surface, &c.q.handle(), ());
            } else {
                let s = c.co.create_surface(&c.q.handle(), ());
                let item = c.status_manager.get_status_item(&s, &c.q.handle(), ());
                match case {
                    0 => {
                        let b = c.buffer(20, 20);
                        s.attach(Some(&b), 0, 0);
                        s.commit();
                    }
                    2 => {
                        c.sync();
                        item.ack_configure(c.status_serial(&item) + 12345);
                    }
                    3 => item.set_highlight(2),
                    4 => {
                        let t = c.map(300, 200);
                        let (_s, x) = c.make_surface();
                        let p = c.base.create_positioner(&c.q.handle(), ());
                        p.set_size(100, 60);
                        p.set_anchor_rect(0, 0, 10, 10);
                        let popup = x.get_popup(Some(&t.x), &p, &c.q.handle(), ());
                        item.get_popup(&popup);
                    }
                    _ => unreachable!(),
                }
            }
            tx.send(c.error()).unwrap();
        });
        assert_eq!(f.recv(&rx), code);
        client.join().unwrap();
        f.drain();
        assert!(f.manager.status_items().items().is_empty());
        if let Some(bar) = bar {
            hide_status_bar(&f, bar);
        }
    }
    let f = Fixture::new();
    let bar = show_status_bar(&f);
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let s = c.co.create_surface(&c.q.handle(), ());
        let item = c.status_manager.get_status_item(&s, &c.q.handle(), ());
        let (ps, px) = c.make_surface();
        let p = c.base.create_positioner(&c.q.handle(), ());
        p.set_size(100, 60);
        p.set_anchor_rect(0, 0, 40, 32);
        let popup = px.get_popup(None, &p, &c.q.handle(), ());
        let id = popup.id().protocol_id();
        item.get_popup(&popup);
        c.sync();
        assert!(c.state.events.contains(&Event::Done(id)));
        assert!(
            !c.state
                .events
                .iter()
                .any(|e| matches!(e,Event::Popup(i,..) if *i==id))
        );
        popup.destroy();
        px.destroy();
        ps.destroy();
        item.destroy();
        s.destroy();
        c.sync();
        tx.send(()).unwrap();
    });
    f.recv(&rx);
    client.join().unwrap();
    f.drain();
    hide_status_bar(&f, bar);
}

#[test]
fn native_status_item_remembered_identifier_order_and_permanent_role() {
    let f = Fixture::new();
    let bar = show_status_bar(&f);
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let add = |c: &mut Client, name: &str, width: i32| {
            let s = c.co.create_surface(&c.q.handle(), ());
            let item = c.status_manager.get_status_item(&s, &c.q.handle(), ());
            item.set_identifier(name.into());
            c.sync();
            item.ack_configure(c.status_serial(&item));
            let b = c.buffer(width, 32);
            s.attach(Some(&b), 0, 0);
            s.commit();
            c.sync();
            (s, item)
        };
        let (_first, first) = add(&mut c, "first", 10);
        let (middle, second) = add(&mut c, "second", 20);
        let (_third, third) = add(&mut c, "third", 30);
        c.checkpoint(&tx, &permit);
        second.destroy();
        c.checkpoint(&tx, &permit);
        let (_fourth, again) = add(&mut c, "second", 21);
        c.checkpoint(&tx, &permit);
        first.destroy();
        third.destroy();
        again.destroy();
        c.sync();
        let _invalid = c.base.get_xdg_surface(&middle, &c.q.handle(), ());
        assert_eq!(c.error(), base::Error::Role as u32);
        tx.send(()).unwrap();
    });
    let widths = || {
        f.manager
            .status_items()
            .items()
            .iter()
            .map(|i| i.width())
            .collect::<Vec<_>>()
    };
    f.recv(&rx);
    assert_eq!(widths(), vec![30, 20, 10]);
    go.send(()).unwrap();
    f.recv(&rx);
    assert_eq!(widths(), vec![30, 10]);
    go.send(()).unwrap();
    f.recv(&rx);
    assert_eq!(widths(), vec![30, 21, 10]);
    go.send(()).unwrap();
    f.recv(&rx);
    client.join().unwrap();
    f.drain();
    assert!(f.manager.status_items().items().is_empty());
    hide_status_bar(&f, bar);
}
#[test]
fn native_status_item_explicit_highlight_and_bar_lifetime() {
    let f = Fixture::new();
    let bar = show_status_bar(&f);
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let s = c.co.create_surface(&c.q.handle(), ());
        let item = c.status_manager.get_status_item(&s, &c.q.handle(), ());
        let id = item.id().protocol_id();
        c.status_manager.destroy();
        c.sync();
        item.ack_configure(c.status_serial(&item));
        let b = c.buffer(40, 32);
        s.attach(Some(&b), 0, 0);
        s.commit();
        item.set_highlight(1);
        c.checkpoint(&tx, &permit);
        assert!(c.state.events.contains(&Event::StatusHighlight(id, 1)));
        item.set_highlight(0);
        c.checkpoint(&tx, &permit);
        assert_eq!(
            c.state
                .events
                .iter()
                .rev()
                .find(|e| matches!(e, Event::StatusHighlight(..))),
            Some(&Event::StatusHighlight(id, 0))
        );
        c.checkpoint(&tx, &permit);
        assert!(
            c.state
                .events
                .contains(&Event::StatusPlaced(id, 0, 0, 0, 0))
        );
        let configs = c
            .state
            .events
            .iter()
            .filter(|e| matches!(e, Event::StatusConfigure(..)))
            .count();
        c.checkpoint(&tx, &permit);
        assert!(
            c.state
                .events
                .iter()
                .filter(|e| matches!(e, Event::StatusConfigure(..)))
                .count()
                > configs
        );
        item.destroy();
        s.destroy();
        c.sync();
        tx.send(()).unwrap();
    });
    f.recv(&rx);
    let item = f.manager.status_items().items()[0].clone();
    assert!(item.is_highlighted());
    layout_status_bar(&f, &bar);
    assert!(item.is_placed());
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(!item.is_highlighted());
    hide_status_bar(&f, bar);
    assert!(!item.is_placed());
    assert!(f.dispatcher.read(|t| t.has_role(item.surface().unwrap())));
    go.send(()).unwrap();
    f.recv(&rx);
    let bar = show_status_bar(&f);
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(item.is_shown());
    go.send(()).unwrap();
    f.recv(&rx);
    client.join().unwrap();
    f.drain();
    hide_status_bar(&f, bar);
}

#[test]
fn native_wm_popup_outside_press_consumes_paired_release() {
    let f = Fixture::with_scene(true);
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let _p = c.seat.get_pointer(&c.q.handle(), ());
        let t = c.map(300, 200);
        t.t.set_title("root".into());
        c.checkpoint(&tx, &permit);
        c.sync();
        let (s, x) = c.make_surface();
        let p = c.base.create_positioner(&c.q.handle(), ());
        p.set_size(100, 80);
        p.set_anchor_rect(10, 20, 1, 1);
        p.set_anchor(pos::Anchor::TopLeft);
        p.set_gravity(pos::Gravity::BottomRight);
        let pop = x.get_popup(Some(&t.x), &p, &c.q.handle(), ());
        let id = pop.id().protocol_id();
        pop.grab(&c.seat, c.press_serial());
        s.commit();
        c.sync();
        c.ack_attach(&s, &x, 100, 80);
        c.checkpoint(&tx, &permit);
        c.sync();
        assert!(c.state.events.contains(&Event::Done(id)));
        pop.destroy();
        x.destroy();
        s.destroy();
        c.sync();
        tx.send(()).unwrap();
    });
    f.recv(&rx);
    let root = f.only();
    press_drag_origin(&f, &root);
    f.dispatcher
        .mutate(|t| {
            f.seat
                .on_pointer_button(t, 3_000_000, PointF::new(150., 150.), ev::BTN_LEFT, false)
        })
        .unwrap();
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(f.manager.has_popup_grabs());
    f.dispatcher
        .mutate(|t| {
            assert!(f.manager.on_pointer_button(
                t,
                4_000_000,
                PointF::new(700., 300.),
                ev::BTN_RIGHT,
                true
            ));
            assert!(!f.manager.has_popup_grabs());
            assert!(f.manager.on_pointer_button(
                t,
                5_000_000,
                PointF::new(150., 150.),
                ev::BTN_RIGHT,
                false
            ));
            assert!(!f.manager.on_pointer_button(
                t,
                6_000_000,
                PointF::new(150., 150.),
                ev::BTN_RIGHT,
                false
            ));
        })
        .unwrap();
    go.send(()).unwrap();
    f.recv(&rx);
    client.join().unwrap();
    f.drain();
}

#[test]
fn native_wm_modal_consumes_every_blocked_press_and_release_after_unset() {
    let f = Fixture::with_scene(true);
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let parent = c.map(400, 300);
        parent.t.set_title("parent".into());
        let child = c.top();
        child.t.set_title("modal".into());
        child.t.set_parent(Some(&parent.t));
        let dialog = c.dialogs.get_xdg_dialog(&child.t, &c.q.handle(), ());
        dialog.set_modal();
        child.surface.commit();
        c.sync();
        c.ack_attach(&child.surface, &child.x, 200, 100);
        c.checkpoint(&tx, &permit);
        dialog.unset_modal();
        c.checkpoint(&tx, &permit);
        dialog.destroy();
        c.sync();
        tx.send(()).unwrap();
    });
    f.recv(&rx);
    let ws = f.manager.windows();
    let parent = ws.iter().find(|w| w.title() == "parent").unwrap();
    let child = ws.iter().find(|w| w.title() == "modal").unwrap();
    f.dispatcher
        .mutate(|t| {
            parent.set_bounds(t, Rect::new(100, 100, 400, 300));
            child.set_bounds(t, Rect::new(200, 200, 200, 100));
            let at = PointF::new(140., 140.);
            assert!(f.manager.on_pointer_motion(t, 1_000_000, at));
            assert!(
                f.manager
                    .on_pointer_axis(t, 2_000_000, at, PointF::new(0., 1.), false)
            );
            for button in [ev::BTN_LEFT, ev::BTN_RIGHT, ev::BTN_MIDDLE] {
                assert!(f.manager.on_pointer_button(t, 3_000_000, at, button, true));
            }
        })
        .unwrap();
    assert!(child.is_active());
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(!child.is_modal());
    f.dispatcher
        .mutate(|t| {
            for button in [ev::BTN_LEFT, ev::BTN_RIGHT, ev::BTN_MIDDLE] {
                assert!(f.manager.on_pointer_button(
                    t,
                    4_000_000,
                    PointF::new(140., 140.),
                    button,
                    false
                ));
            }
            assert!(!f.manager.on_pointer_button(
                t,
                5_000_000,
                PointF::new(140., 140.),
                ev::BTN_LEFT,
                false
            ));
        })
        .unwrap();
    go.send(()).unwrap();
    f.recv(&rx);
    client.join().unwrap();
    f.drain();
}

#[test]
fn native_wm_server_resize_pointer_and_touch_use_actual_window_shape() {
    use lawn_compositor::input::cursor_shape::CursorShape;
    let f = Fixture::with_scene(true);
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let _t = c.map(300, 200);
        c.checkpoint(&tx, &permit);
        tx.send(()).unwrap();
    });
    f.recv(&rx);
    let w = f.only();
    f.dispatcher
        .mutate(|t| {
            w.set_bounds(t, Rect::new(100, 100, 300, 200));
            t.surface_mut(w.root_surface().unwrap())
                .unwrap()
                .set_server_resize(true);
            let right = PointF::new(402., 200.);
            assert_eq!(
                f.manager.resize_handle_at(t, right, false).unwrap().1,
                ResizeEdge::Right
            );
            assert!(f.manager.on_pointer_motion(t, 1_000_000, right));
            assert!(
                f.manager
                    .on_pointer_button(t, 2_000_000, right, ev::BTN_LEFT, true)
            );
            assert_eq!(f.manager.event_handler().dragged_edge(), ResizeEdge::Right);
            assert_eq!(f.seat.cursor_override(), Some(CursorShape::EwResize));
            assert!(
                f.manager
                    .on_pointer_motion(t, 3_000_000, PointF::new(442., 200.))
            );
            assert!(f.manager.on_pointer_button(
                t,
                4_000_000,
                PointF::new(442., 200.),
                ev::BTN_LEFT,
                false
            ));
            assert_eq!(w.bounds().size(), Size::new(340, 200));
            let left = PointF::new(95., 200.);
            assert_eq!(
                f.manager.resize_handle_at(t, left, true).unwrap().1,
                ResizeEdge::Left
            );
            assert!(f.manager.on_touch_down(t, 5_000_000, 9, left));
            assert!(f.manager.event_handler().is_touch_drag());
            assert!(
                !f.manager
                    .on_touch_motion(t, 6_000_000, 8, PointF::new(120., 200.))
            );
            assert!(
                f.manager
                    .on_touch_motion(t, 7_000_000, 9, PointF::new(115., 200.))
            );
            assert!(f.manager.on_touch_up(t, 8_000_000, 9));
            assert_eq!(w.bounds(), Rect::new(120, 100, 320, 200));
            assert!(!f.manager.event_handler().is_dragging());
        })
        .unwrap();
    go.send(()).unwrap();
    f.recv(&rx);
    client.join().unwrap();
    f.drain();
}

fn physical_input_manager(f: &Fixture) -> Rc<lawn_compositor::input::input_manager::InputManager> {
    let input = lawn_compositor::input::input_manager::InputManager::new(
        f.seat.clone(),
        f.dispatcher.clone(),
        f.main.event_loop().clone(),
    );
    let sink: Rc<dyn lawn_compositor::input::event_sink::EventSink> = f.manager.clone();
    input.set_event_sink(Some(&sink));
    f.dispatcher
        .mutate(|t| input.set_bounds(t, Size::new(1280, 800)))
        .unwrap();
    input
}
#[test]
fn native_input_manager_status_popup_anchor_press_reaches_client_and_outside_pair_is_consumed() {
    let f = Fixture::with_scene(true);
    let bar = show_status_bar(&f);
    let input = physical_input_manager(&f);
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let _p = c.seat.get_pointer(&c.q.handle(), ());
        let s = c.co.create_surface(&c.q.handle(), ());
        let item = c.status_manager.get_status_item(&s, &c.q.handle(), ());
        let id = item.id().protocol_id();
        c.sync();
        item.ack_configure(c.status_serial(&item));
        let b = c.buffer(40, 32);
        s.attach(Some(&b), 0, 0);
        s.commit();
        c.checkpoint(&tx, &permit);
        c.sync();
        let (ps, px) = c.make_surface();
        let p = c.base.create_positioner(&c.q.handle(), ());
        p.set_size(100, 60);
        p.set_anchor_rect(0, 0, 40, 32);
        p.set_anchor(pos::Anchor::Bottom);
        p.set_gravity(pos::Gravity::Bottom);
        let popup = px.get_popup(None, &p, &c.q.handle(), ());
        let pid = popup.id().protocol_id();
        popup.grab(&c.seat, c.press_serial());
        item.get_popup(&popup);
        p.destroy();
        c.sync();
        c.ack_attach(&ps, &px, 100, 60);
        c.checkpoint(&tx, &permit);
        c.checkpoint(&tx, &permit);
        assert_eq!(
            c.state
                .events
                .iter()
                .filter(|e| matches!(e, Event::Press(_)))
                .count(),
            2
        );
        assert!(!c.state.events.contains(&Event::Done(pid)));
        c.checkpoint(&tx, &permit);
        assert_eq!(
            c.state
                .events
                .iter()
                .filter(|e| matches!(e, Event::Press(_)))
                .count(),
            2
        );
        assert!(c.state.events.contains(&Event::Done(pid)));
        assert_eq!(
            c.state
                .events
                .iter()
                .rev()
                .find(|e| matches!(e, Event::StatusHighlight(..))),
            Some(&Event::StatusHighlight(id, 0))
        );
        popup.destroy();
        px.destroy();
        ps.destroy();
        item.destroy();
        s.destroy();
        c.sync();
        tx.send(()).unwrap();
    });
    f.recv(&rx);
    layout_status_bar(&f, &bar);
    f.dispatcher
        .mutate(|t| {
            input.on_pointer_motion_absolute(t, 1_000_000, PointF::new(670., 10.));
            input.on_pointer_button(t, 2_000_000, ev::BTN_LEFT, true);
            input.on_pointer_button(t, 3_000_000, ev::BTN_LEFT, false);
        })
        .unwrap();
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(f.manager.has_popup_grabs());
    f.dispatcher
        .mutate(|t| {
            input.on_pointer_motion_absolute(t, 4_000_000, PointF::new(680., 12.));
            input.on_pointer_button(t, 5_000_000, ev::BTN_LEFT, true);
            input.on_pointer_button(t, 6_000_000, ev::BTN_LEFT, false);
        })
        .unwrap();
    assert!(f.manager.has_popup_grabs());
    go.send(()).unwrap();
    f.recv(&rx);
    f.dispatcher
        .mutate(|t| {
            input.on_pointer_motion_absolute(t, 7_000_000, PointF::new(100., 12.));
            input.on_pointer_button(t, 8_000_000, ev::BTN_LEFT, true);
            input.on_pointer_button(t, 9_000_000, ev::BTN_LEFT, false);
        })
        .unwrap();
    assert!(!f.manager.has_popup_grabs());
    assert_eq!(f.seat.pressed_buttons(), 0);
    assert!(!input.is_pointer_button_held());
    go.send(()).unwrap();
    f.recv(&rx);
    go.send(()).unwrap();
    f.recv(&rx);
    client.join().unwrap();
    f.drain();
    hide_status_bar(&f, bar);
}
#[test]
fn native_input_manager_modal_consumed_press_never_reaches_client_release() {
    let f = Fixture::with_scene(true);
    let input = physical_input_manager(&f);
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let _p = c.seat.get_pointer(&c.q.handle(), ());
        let parent = c.map(400, 300);
        parent.t.set_title("parent".into());
        let child = c.top();
        child.t.set_title("modal".into());
        child.t.set_parent(Some(&parent.t));
        let dialog = c.dialogs.get_xdg_dialog(&child.t, &c.q.handle(), ());
        dialog.set_modal();
        child.surface.commit();
        c.sync();
        c.ack_attach(&child.surface, &child.x, 200, 100);
        c.checkpoint(&tx, &permit);
        dialog.unset_modal();
        c.checkpoint(&tx, &permit);
        c.sync();
        assert!(!c.state.events.iter().any(|e| matches!(e, Event::Press(_))));
        dialog.destroy();
        c.sync();
        tx.send(()).unwrap();
    });
    f.recv(&rx);
    let ws = f.manager.windows();
    let parent = ws.iter().find(|w| w.title() == "parent").unwrap();
    let child = ws.iter().find(|w| w.title() == "modal").unwrap();
    f.dispatcher
        .mutate(|t| {
            parent.set_bounds(t, Rect::new(100, 100, 400, 300));
            child.set_bounds(t, Rect::new(200, 200, 200, 100));
            input.on_pointer_motion_absolute(t, 1_000_000, PointF::new(140., 140.));
            for button in [ev::BTN_LEFT, ev::BTN_RIGHT, ev::BTN_MIDDLE] {
                input.on_pointer_button(t, 2_000_000, button, true);
            }
        })
        .unwrap();
    assert!(input.is_pointer_button_held());
    assert_eq!(f.seat.pressed_buttons(), 0);
    assert!(child.is_active());
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(!child.is_modal());
    f.dispatcher
        .mutate(|t| {
            for button in [ev::BTN_LEFT, ev::BTN_RIGHT, ev::BTN_MIDDLE] {
                input.on_pointer_button(t, 3_000_000, button, false);
            }
        })
        .unwrap();
    assert!(!input.is_pointer_button_held());
    assert_eq!(f.seat.pressed_buttons(), 0);
    go.send(()).unwrap();
    f.recv(&rx);
    client.join().unwrap();
    f.drain();
}

// Idle protocol regressions ported from tests/idle_notify_protocol_test.cpp.
use lawn_compositor::wayland::{
    idle_inhibition::IdleInhibition, protocols::idle_notify::create_idle_globals,
};
use wayland_protocols::{
    ext::idle_notify::v1::client::{
        ext_idle_notification_v1 as idle_notification, ext_idle_notifier_v1 as idle_notifier,
    },
    wp::idle_inhibit::zv1::client::{
        zwp_idle_inhibit_manager_v1 as idle_inhibit, zwp_idle_inhibitor_v1 as idle_inhibitor,
    },
};
no_events!(idle_notifier, ExtIdleNotifierV1);
no_events!(idle_inhibit, ZwpIdleInhibitManagerV1);
no_events!(idle_inhibitor, ZwpIdleInhibitorV1);
impl Dispatch<idle_notification::ExtIdleNotificationV1, ()> for State {
    fn event(
        s: &mut Self,
        r: &idle_notification::ExtIdleNotificationV1,
        e: idle_notification::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match e {
            idle_notification::Event::Idled => {
                s.events.push(Event::Idle(r.id().protocol_id(), true))
            }
            idle_notification::Event::Resumed => {
                s.events.push(Event::Idle(r.id().protocol_id(), false))
            }
            _ => {}
        }
    }
}
fn idle_advance(f: &Fixture, ms: u64) {
    let deadline = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < deadline {
        f.tick();
        thread::sleep(Duration::from_millis(1));
    }
}
fn idle_events(c: &Client, r: &idle_notification::ExtIdleNotificationV1) -> Vec<bool> {
    c.state
        .events
        .iter()
        .filter_map(|e| match e {
            Event::Idle(id, idle) if *id == r.id().protocol_id() => Some(*idle),
            _ => None,
        })
        .collect()
}
#[test]
fn native_idle_notification_restarts_on_consumed_key_and_is_not_repeated() {
    let f = Fixture::with_scene(true);
    let input = physical_input_manager(&f);
    let inhibition = Rc::new(IdleInhibition::default());
    create_idle_globals(&f.server, &f.manager, &input, inhibition).unwrap();
    struct Sink;
    impl lawn_compositor::input::event_sink::EventSink for Sink {
        fn on_key(&self, _: Timestamp, _: u32, _: bool) -> bool {
            true
        }
    }
    let sink: Rc<dyn lawn_compositor::input::event_sink::EventSink> = Rc::new(Sink);
    input.set_event_sink(Some(&sink));
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let peer = f.peer();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let n: idle_notifier::ExtIdleNotifierV1 = c.globals.bind(&c.q.handle(), 1..=1, ()).unwrap();
        assert_eq!(n.version(), 1);
        let short = n.get_idle_notification(30, &c.seat, &c.q.handle(), ());
        let long = n.get_idle_notification(500, &c.seat, &c.q.handle(), ());
        c.checkpoint(&tx, &permit);
        c.checkpoint(&tx, &permit);
        assert_eq!(idle_events(&c, &short), [true]);
        assert!(idle_events(&c, &long).is_empty());
        c.checkpoint(&tx, &permit);
        assert_eq!(idle_events(&c, &short), [true]);
        c.checkpoint(&tx, &permit);
        c.sync();
        assert_eq!(idle_events(&c, &short), [true, false]);
        c.checkpoint(&tx, &permit);
        c.sync();
        assert_eq!(idle_events(&c, &short), [true, false, true]);
        assert!(idle_events(&c, &long).is_empty());
        short.destroy();
        long.destroy();
        n.destroy();
        c.sync();
    });
    f.recv(&rx);
    idle_advance(&f, 65);
    go.send(()).unwrap();
    f.recv(&rx);
    go.send(()).unwrap();
    f.recv(&rx);
    idle_advance(&f, 40);
    go.send(()).unwrap();
    f.recv(&rx);
    f.dispatcher
        .mutate(|t| {
            input.on_key(
                t,
                1,
                30,
                true,
                lawn_compositor::input::types::KeyboardModifierLayout::Pc,
            )
        })
        .unwrap();
    go.send(()).unwrap();
    f.recv(&rx);
    idle_advance(&f, 65);
    go.send(()).unwrap();
    f.drain();
    client.join().unwrap();
}
#[test]
fn native_idle_zero_and_large_timeout_lifetime_and_new_deadline() {
    let f = Fixture::with_scene(true);
    let input = physical_input_manager(&f);
    create_idle_globals(
        &f.server,
        &f.manager,
        &input,
        Rc::new(IdleInhibition::default()),
    )
    .unwrap();
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let n: idle_notifier::ExtIdleNotifierV1 = c.globals.bind(&c.q.handle(), 1..=1, ()).unwrap();
        c.checkpoint(&tx, &permit); // wait before creation
        // Leave scheduling headroom in the native socketpair fixture; the source
        // requirement is a fresh deadline relative to creation, not 100 ms.
        let later = n.get_idle_notification(500, &c.seat, &c.q.handle(), ());
        let zero = n.get_idle_notification(0, &c.seat, &c.q.handle(), ());
        let large = n.get_idle_notification(u32::MAX, &c.seat, &c.q.handle(), ());
        n.destroy();
        c.seat.release();
        c.checkpoint(&tx, &permit);
        c.checkpoint(&tx, &permit);
        assert_eq!(idle_events(&c, &zero), [true]);
        assert!(idle_events(&c, &later).is_empty());
        assert!(idle_events(&c, &large).is_empty());
        c.checkpoint(&tx, &permit);
        c.sync();
        assert_eq!(idle_events(&c, &later), [true]);
        c.checkpoint(&tx, &permit);
        c.sync();
        assert_eq!(idle_events(&c, &zero), [true, false, true]);
        assert_eq!(idle_events(&c, &later), [true, false]);
        assert!(idle_events(&c, &large).is_empty());
        zero.destroy();
        later.destroy();
        large.destroy();
        c.checkpoint(&tx, &permit);
        c.sync();
    });
    f.recv(&rx);
    idle_advance(&f, 510);
    go.send(()).unwrap();
    f.recv(&rx);
    idle_advance(&f, 15);
    go.send(()).unwrap();
    f.recv(&rx);
    go.send(()).unwrap();
    f.recv(&rx);
    idle_advance(&f, 520);
    go.send(()).unwrap();
    f.recv(&rx);
    f.dispatcher
        .mutate(|t| input.on_pointer_motion(t, 1, PointF::new(1., 1.), PointF::new(1., 1.)))
        .unwrap();
    idle_advance(&f, 15);
    go.send(()).unwrap();
    f.recv(&rx);
    f.dispatcher
        .mutate(|t| input.on_pointer_button(t, 2, ev::BTN_LEFT, true))
        .unwrap();
    idle_advance(&f, 15);
    go.send(()).unwrap();
    f.drain();
    client.join().unwrap();
}
#[test]
fn native_idle_shared_count_ignored_and_last_release_reset_deadline() {
    let f = Fixture::with_scene(true);
    let input = physical_input_manager(&f);
    let inhibition = Rc::new(IdleInhibition::default());
    create_idle_globals(&f.server, &f.manager, &input, inhibition.clone()).unwrap();
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let n: idle_notifier::ExtIdleNotifierV1 = c.globals.bind(&c.q.handle(), 1..=1, ()).unwrap();
        let watch = n.get_idle_notification(30, &c.seat, &c.q.handle(), ());
        c.checkpoint(&tx, &permit);
        c.checkpoint(&tx, &permit);
        assert_eq!(idle_events(&c, &watch), [true]);
        let inhibited = n.get_idle_notification(30, &c.seat, &c.q.handle(), ());
        c.checkpoint(&tx, &permit);
        assert_eq!(idle_events(&c, &watch), [true, false]);
        c.checkpoint(&tx, &permit);
        assert!(idle_events(&c, &inhibited).is_empty());
        c.checkpoint(&tx, &permit);
        assert_eq!(idle_events(&c, &watch), [true, false]);
        assert!(idle_events(&c, &inhibited).is_empty());
        c.checkpoint(&tx, &permit);
        assert_eq!(idle_events(&c, &watch), [true, false, true]);
        assert_eq!(idle_events(&c, &inhibited), [true]);
        c.checkpoint(&tx, &permit);
        assert_eq!(idle_events(&c, &watch), [true, false, true, false]);
        assert_eq!(idle_events(&c, &inhibited), [true, false]);
        c.checkpoint(&tx, &permit);
        assert_eq!(idle_events(&c, &watch), [true, false, true, false, true]);
        assert_eq!(idle_events(&c, &inhibited), [true, false, true]);
        watch.destroy();
        inhibited.destroy();
        n.destroy();
        c.sync();
    });
    f.recv(&rx);
    idle_advance(&f, 65);
    go.send(()).unwrap();
    f.recv(&rx);
    inhibition.acquire();
    inhibition.acquire();
    go.send(()).unwrap();
    f.recv(&rx);
    idle_advance(&f, 65);
    go.send(()).unwrap();
    f.recv(&rx);
    inhibition.release();
    idle_advance(&f, 65);
    go.send(()).unwrap();
    f.recv(&rx);
    inhibition.set_ignored(true);
    assert!(!inhibition.inhibited());
    idle_advance(&f, 65);
    go.send(()).unwrap();
    f.recv(&rx);
    inhibition.set_ignored(false);
    assert!(inhibition.inhibited());
    idle_advance(&f, 65);
    go.send(()).unwrap();
    f.recv(&rx);
    inhibition.release();
    idle_advance(&f, 65);
    go.send(()).unwrap();
    f.recv(&rx);
    go.send(()).unwrap();
    f.drain();
    client.join().unwrap();
}
fn idle_test_output() -> lawn_compositor::compositor::output::OutputView {
    lawn_compositor::compositor::output::OutputView {
        id: "idle-output".into(),
        bounds: Rect::new(0, 0, 1280, 800),
        scale: Default::default(),
        wayland_name: "idle-output".into(),
    }
}
#[test]
fn native_idle_inhibitors_track_mapped_hidden_ancestor_and_resource_lifetimes() {
    let f = Fixture::with_scene(true);
    f.dispatcher
        .mutate(|t| t.set_output_views(vec![idle_test_output()]))
        .unwrap();
    let input = physical_input_manager(&f);
    let inhibition = Rc::new(IdleInhibition::default());
    create_idle_globals(&f.server, &f.manager, &input, inhibition.clone()).unwrap();
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let m: idle_inhibit::ZwpIdleInhibitManagerV1 =
            c.globals.bind(&c.q.handle(), 1..=1, ()).unwrap();
        let s = c.co.create_surface(&c.q.handle(), ());
        let a = m.create_inhibitor(&s, &c.q.handle(), ());
        let b = m.create_inhibitor(&s, &c.q.handle(), ());
        c.checkpoint(&tx, &permit);
        let buffer = c.buffer(10, 10);
        s.attach(Some(&buffer), 0, 0);
        s.commit();
        c.checkpoint(&tx, &permit);
        c.checkpoint(&tx, &permit);
        c.checkpoint(&tx, &permit);
        s.attach(None, 0, 0);
        s.commit();
        c.checkpoint(&tx, &permit);
        s.attach(Some(&buffer), 0, 0);
        s.commit();
        c.checkpoint(&tx, &permit);
        m.destroy();
        a.destroy();
        c.checkpoint(&tx, &permit);
        s.destroy();
        c.checkpoint(&tx, &permit);
        b.destroy();
        c.sync();
    });
    f.recv(&rx);
    assert!(!inhibition.inhibited());
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(
        !inhibition.inhibited(),
        "an unparented native surface is not shown"
    );
    let id = f
        .server
        .with_state(|s| s.surface_resources.surfaces()[0])
        .unwrap();
    let parent = f._scene.as_ref().unwrap().root().reference();
    f.dispatcher
        .mutate(|t| t.reparent_surface_node(id, Some(&parent)))
        .unwrap();
    inhibition.scene_changed.emit(());
    assert!(inhibition.inhibited());
    f.dispatcher.mutate(|t| t.set_hidden(id, true)).unwrap();
    inhibition.scene_changed.emit(());
    assert!(!inhibition.inhibited());
    go.send(()).unwrap();
    f.recv(&rx);
    f.dispatcher.mutate(|t| t.set_hidden(id, false)).unwrap();
    inhibition.scene_changed.emit(());
    assert!(inhibition.inhibited());
    parent.with(|p| p.set_visible(false));
    inhibition.scene_changed.emit(());
    assert!(!inhibition.inhibited());
    parent.with(|p| p.set_visible(true));
    inhibition.scene_changed.emit(());
    assert!(inhibition.inhibited());
    go.send(()).unwrap();
    f.recv(&rx);
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(!inhibition.inhibited());
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(inhibition.inhibited());
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(inhibition.inhibited());
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(!inhibition.inhibited());
    go.send(()).unwrap();
    f.drain();
    client.join().unwrap();
}

#[test]
fn native_idle_inhibition_follows_actual_window_visibility_and_disconnect() {
    let f = Fixture::with_scene(true);
    let output = idle_test_output();
    f.dispatcher
        .mutate(|t| t.set_output_views(vec![output.clone()]))
        .unwrap();
    let input = physical_input_manager(&f);
    let inhibition = Rc::new(IdleInhibition::default());
    create_idle_globals(&f.server, &f.manager, &input, inhibition.clone()).unwrap();
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let m: idle_inhibit::ZwpIdleInhibitManagerV1 =
            c.globals.bind(&c.q.handle(), 1..=1, ()).unwrap();
        let w = c.map(160, 120);
        let _inhibitor = m.create_inhibitor(&w.surface, &c.q.handle(), ());
        c.checkpoint(&tx, &permit);
        // Disconnect with both native resources still alive.
    });
    f.recv(&rx);
    assert!(inhibition.inhibited());
    // Lit/unlit and view geometry are real hierarchy state changes; no
    // manual scene_changed is needed, even without a new surface commit.
    f.dispatcher
        .mutate(|t| t.set_unlit_views(vec![output.id.clone()]))
        .unwrap();
    assert!(!inhibition.inhibited());
    f.dispatcher.mutate(|t| t.set_unlit_views(vec![])).unwrap();
    assert!(inhibition.inhibited());
    let mut displaced = output.clone();
    displaced.bounds = Rect::new(4000, 0, 1280, 800);
    f.dispatcher
        .mutate(|t| t.set_output_views(vec![displaced]))
        .unwrap();
    assert!(!inhibition.inhibited());
    f.dispatcher
        .mutate(|t| t.set_output_views(vec![output]))
        .unwrap();
    assert!(inhibition.inhibited());
    let w = f.only();
    f.dispatcher.mutate(|t| w.set_hidden(t, true)).unwrap();
    assert!(!inhibition.inhibited());
    f.dispatcher.mutate(|t| w.set_hidden(t, false)).unwrap();
    assert!(inhibition.inhibited());
    go.send(()).unwrap();
    f.drain();
    client.join().unwrap();
    assert!(!inhibition.inhibited());
}

// Foreign toplevel list regressions from tests/foreign_toplevel_list_test.cpp.
use wayland_protocols::ext::foreign_toplevel_list::v1::client::{
    ext_foreign_toplevel_handle_v1 as toplevel_handle,
    ext_foreign_toplevel_list_v1 as toplevel_list,
};
impl Dispatch<toplevel_list::ExtForeignToplevelListV1, ()> for State {
    fn event(
        s: &mut Self,
        list: &toplevel_list::ExtForeignToplevelListV1,
        e: toplevel_list::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match e {
            toplevel_list::Event::Toplevel { toplevel } => {
                s.events
                    .push(Event::ForeignListed(toplevel.id().protocol_id()));
                s.foreign_list_announcements
                    .push((list.id(), toplevel.id()));
                s.foreign_handles.push(toplevel);
            }
            toplevel_list::Event::Finished => s.events.push(Event::ForeignFinished),
            _ => {}
        }
    }
    wayland_client::event_created_child!(State,toplevel_list::ExtForeignToplevelListV1,[0=>(toplevel_handle::ExtForeignToplevelHandleV1,())]);
}
impl Dispatch<toplevel_handle::ExtForeignToplevelHandleV1, ()> for State {
    fn event(
        s: &mut Self,
        r: &toplevel_handle::ExtForeignToplevelHandleV1,
        e: toplevel_handle::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let id = r.id().protocol_id();
        match e {
            toplevel_handle::Event::Identifier { identifier } => {
                s.events.push(Event::ForeignIdentifier(id, identifier))
            }
            toplevel_handle::Event::Title { title } => {
                s.events.push(Event::ForeignTitle(id, title))
            }
            toplevel_handle::Event::AppId { app_id } => {
                s.events.push(Event::ForeignApp(id, app_id))
            }
            toplevel_handle::Event::Done => s.events.push(Event::ForeignDone(id)),
            toplevel_handle::Event::Closed => s.events.push(Event::ForeignClosed(id)),
            _ => {}
        }
    }
}
#[test]
fn native_foreign_toplevel_list_source_metadata_geometry_and_lifetime() {
    use lawn_compositor::{
        compositor::{output::OutputView, output_scale::OutputScale},
        wayland::protocols::foreign_toplevel_list::create_foreign_toplevel_list_global,
    };
    use std::sync::Arc;
    let f = Fixture::with_scene(true);
    f.dispatcher
        .mutate(|t| {
            t.set_output_views(vec![OutputView {
                id: "output-1".into(),
                bounds: Rect::new(0, 0, 1280, 800),
                scale: OutputScale::from_numerator(240).unwrap(),
                wayland_name: "eDP-1".into(),
            }]);
        })
        .unwrap();
    let (_, registry) =
        create_foreign_toplevel_list_global(&f.server, &f.manager, Arc::new(|_| true)).unwrap();
    let (s, peer) = UnixStream::pair().unwrap();
    let native = f.server.insert_client(s).unwrap();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let (ids, handleids) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let w = c.map(300, 200);
        w.t.set_title("Editor".into());
        w.t.set_app_id("org.example.Editor".into());
        w.surface.commit();
        c.sync();
        let list: toplevel_list::ExtForeignToplevelListV1 =
            c.globals.bind(&c.q.handle(), 1..=1, ()).unwrap();
        c.sync();
        assert_eq!(c.state.foreign_handles.len(), 1);
        let handle = c.state.foreign_handles[0].clone();
        let id = handle.id().protocol_id();
        assert!(
            c.state
                .events
                .contains(&Event::ForeignTitle(id, "Editor".into()))
        );
        assert!(
            c.state
                .events
                .contains(&Event::ForeignApp(id, "org.example.Editor".into()))
        );
        assert!(c.state.events.contains(&Event::ForeignDone(id)));
        let identifier = c
            .state
            .events
            .iter()
            .find_map(|e| {
                if let Event::ForeignIdentifier(i, value) = e {
                    (*i == id).then_some(value.clone())
                } else {
                    None
                }
            })
            .unwrap();
        ids.send((id, identifier)).unwrap();
        c.checkpoint(&tx, &permit);
        c.sync();
        assert!(
            c.state
                .events
                .contains(&Event::ForeignTitle(id, "Editor - file.txt".into()))
        );
        assert!(
            c.state
                .events
                .contains(&Event::ForeignApp(id, "org.example.Editor.New".into()))
        );
        list.stop();
        c.checkpoint(&tx, &permit);
        assert!(c.state.events.contains(&Event::ForeignFinished));
        w.t.destroy();
        w.x.destroy();
        w.surface.destroy();
        c.checkpoint(&tx, &permit);
        assert!(c.state.events.contains(&Event::ForeignClosed(id)));
        handle.destroy();
        list.destroy();
        c.sync();
    });
    f.recv(&rx);
    let (id, identifier) = handleids.recv().unwrap();
    let resource=native.object_from_protocol_id::<wayland_protocols::ext::foreign_toplevel_list::v1::server::ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1>(&f.server.handle(),id).unwrap();
    let source = registry.source_for(&resource).unwrap();
    let w = f.only();
    assert_eq!(identifier, format!("cutefish-{}", w.id()));
    assert_eq!(source.rendered_on(), "eDP-1");
    assert_eq!(
        source.pixel_size(),
        Size::new(w.bounds().width() * 2, w.bounds().height() * 2)
    );
    let shadowed = f.dispatcher.read(|t| {
        let shadow = registry.shadowed_source_for(t, &w).unwrap();
        registry.set_shadow_bounds(t, Some(Rc::new(|w| w.bounds().adjusted(-10, -20, 10, 30))));
        shadow
    });
    assert!(!Rc::ptr_eq(&shadowed, &source));
    assert_eq!(shadowed.bounds.get(), w.bounds().adjusted(-10, -20, 10, 30));
    assert_eq!(shadowed.rendered_on(), "eDP-1");
    let changes = Rc::new(std::cell::Cell::new(0));
    let counter = changes.clone();
    let _scope = source
        .changed
        .connect(move |_| counter.set(counter.get() + 1));
    f.dispatcher
        .mutate(|t| {
            w.set_title(t, "Editor - file.txt");
            w.set_application_id(t, "org.example.Editor.New");
            w.set_bounds(t, Rect::new(100, 50, 400, 200));
        })
        .unwrap();
    assert_eq!(source.pixel_size(), Size::new(800, 400));
    assert_eq!(changes.get(), 1);
    f.dispatcher
        .mutate(|t| w.set_bounds(t, Rect::new(120, 60, 400, 200)))
        .unwrap();
    assert_eq!(changes.get(), 1);
    // Source first-largest-overlap tie, logical ID fallback, then exact
    // outputViewsChanged subscription before native per-surface scale updates.
    let left = OutputView {
        id: "left-id".into(),
        bounds: Rect::new(0, 0, 320, 800),
        scale: OutputScale::from_numerator(180).unwrap(),
        wayland_name: String::new(),
    };
    let right = OutputView {
        id: "right-id".into(),
        bounds: Rect::new(320, 0, 960, 800),
        scale: OutputScale::from_numerator(240).unwrap(),
        wayland_name: "right-wire".into(),
    };
    f.dispatcher
        .mutate(|t| assert!(t.set_output_views(vec![left.clone(), right.clone()])))
        .unwrap();
    assert_eq!(source.rendered_on(), "left-id");
    assert_eq!(source.pixel_size(), Size::new(600, 300));
    assert_eq!(changes.get(), 2);
    f.dispatcher
        .mutate(|t| assert!(t.set_output_views(vec![right.clone(), left.clone()])))
        .unwrap();
    assert_eq!(source.rendered_on(), "right-wire");
    assert_eq!(source.pixel_size(), Size::new(800, 400));
    assert_eq!(changes.get(), 3);
    f.dispatcher
        .mutate(|t| assert!(!t.set_output_views(vec![right, left])))
        .unwrap();
    assert_eq!(changes.get(), 3);
    f.dispatcher
        .mutate(|t| assert!(t.set_output_views(Vec::new())))
        .unwrap();
    assert_eq!(source.rendered_on(), "");
    assert_eq!(source.pixel_size(), Size::new(400, 200));
    assert_eq!(changes.get(), 4);
    go.send(()).unwrap();
    f.recv(&rx);
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(!source.active.get());
    assert!(source.node.borrow().is_none());
    assert!(registry.source_for(&resource).is_none());
    assert_eq!(changes.get(), 5);
    assert!(!shadowed.active.get());
    assert!(shadowed.node.borrow().is_none());
    go.send(()).unwrap();
    f.drain();
    client.join().unwrap();
    assert_eq!(registry.bound_list_count(), 0);
    registry.shutdown();
}

#[test]
fn native_foreign_toplevel_list_registry_authorization_is_rechecked_at_bind() {
    use lawn_compositor::wayland::protocols::foreign_toplevel_list::create_foreign_toplevel_list_global;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    let f = Fixture::with_scene(true);
    let allowed = Arc::new(AtomicBool::new(true));
    let policy = allowed.clone();
    let (_, reg) = create_foreign_toplevel_list_global(
        &f.server,
        &f.manager,
        Arc::new(move |_| policy.load(Ordering::SeqCst)),
    )
    .unwrap();
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        c.checkpoint(&tx, &permit);
        let _list: toplevel_list::ExtForeignToplevelListV1 =
            c.globals.bind(&c.q.handle(), 1..=1, ()).unwrap();
        assert!(c.q.roundtrip(&mut c.state).is_err());
    });
    f.recv(&rx);
    allowed.store(false, Ordering::SeqCst);
    go.send(()).unwrap();
    f.drain();
    client.join().unwrap();
    assert_eq!(reg.bound_list_count(), 0);
    let peer = f.peer();
    let client = thread::spawn(move || {
        let c = Client::new(peer);
        let result = c
            .globals
            .bind::<toplevel_list::ExtForeignToplevelListV1, _, _>(&c.q.handle(), 1..=1, ());
        assert!(result.is_err());
    });
    f.drain();
    client.join().unwrap();
    reg.shutdown();
}

#[test]
fn native_foreign_toplevel_list_filters_popup_skip_taskbar_shell_and_stops_only_list() {
    use lawn_compositor::{
        wayland::protocols::foreign_toplevel_list::create_foreign_toplevel_list_global,
        wm::{
            types::{WindowRole, WindowType},
            window_manager::{ShellWindowMetadata, WindowInit},
        },
    };
    use std::sync::Arc;
    let f = Fixture::with_scene(true);
    let (_, reg) =
        create_foreign_toplevel_list_global(&f.server, &f.manager, Arc::new(|_| true)).unwrap();
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let l: toplevel_list::ExtForeignToplevelListV1 =
            c.globals.bind(&c.q.handle(), 1..=1, ()).unwrap();
        c.checkpoint(&tx, &permit);
        assert!(c.state.foreign_handles.is_empty());
        c.checkpoint(&tx, &permit);
        // The four actual WindowManager windows include one application and three unlisted roles.
        assert_eq!(c.state.foreign_handles.len(), 1);
        let first = c.state.foreign_handles[0].id().protocol_id();
        assert!(
            c.state
                .events
                .contains(&Event::ForeignTitle(first, "Application".into()))
        );
        l.stop();
        let late: toplevel_list::ExtForeignToplevelListV1 =
            c.globals.bind(&c.q.handle(), 1..=1, ()).unwrap();
        c.checkpoint(&tx, &permit);
        assert_eq!(c.state.foreign_handles.len(), 2);
        assert_eq!(
            c.state
                .events
                .iter()
                .filter(|e| **e == Event::ForeignFinished)
                .count(),
            1
        );
        c.checkpoint(&tx, &permit);
        // New window is visible only on the second list, not the stopped list.
        assert_eq!(c.state.foreign_handles.len(), 3);
        c.checkpoint(&tx, &permit);
        for h in &c.state.foreign_handles {
            assert!(
                c.state
                    .events
                    .contains(&Event::ForeignClosed(h.id().protocol_id()))
            );
            h.destroy();
        }
        assert_eq!(
            c.state
                .events
                .iter()
                .filter(|e| **e == Event::ForeignFinished)
                .count(),
            2
        );
        l.destroy();
        late.destroy();
        c.sync();
    });
    f.recv(&rx);
    assert_eq!(reg.bound_list_count(), 1);
    let (app, popup, prompt, panel) = f
        .dispatcher
        .mutate(|t| {
            let surface = t.create_surface();
            let app = f
                .manager
                .create_window(
                    t,
                    Some(surface),
                    WindowInit {
                        title: "Application".into(),
                        requested_size: Size::new(300, 200),
                        ..Default::default()
                    },
                )
                .unwrap();
            let surface = t.create_surface();
            let popup = f
                .manager
                .create_window(
                    t,
                    Some(surface),
                    WindowInit {
                        kind: WindowType::Popup,
                        transient_parent: Some(app.clone()),
                        origin: Point::new(50, 60),
                        requested_size: Size::new(100, 40),
                        ..Default::default()
                    },
                )
                .unwrap();
            let surface = t.create_surface();
            t.set_skip_taskbar(surface, true);
            let prompt = f
                .manager
                .create_window(
                    t,
                    Some(surface),
                    WindowInit {
                        title: "Prompt".into(),
                        transient_parent: Some(app.clone()),
                        requested_size: Size::new(200, 100),
                        ..Default::default()
                    },
                )
                .unwrap();
            let surface = t.create_surface();
            f.manager.set_shell_metadata(
                t,
                surface,
                ShellWindowMetadata {
                    role: WindowRole::Panel,
                    ..Default::default()
                },
            );
            let panel = f
                .manager
                .create_window(
                    t,
                    Some(surface),
                    WindowInit {
                        title: "Panel".into(),
                        requested_size: Size::new(300, 40),
                        ..Default::default()
                    },
                )
                .unwrap();
            (app, popup, prompt, panel)
        })
        .unwrap();
    assert!(f.dispatcher.read(|t| prompt.skip_taskbar(t)));
    let popup_shadow = f.dispatcher.read(|t| {
        reg.set_shadow_bounds(t, Some(Rc::new(|w| w.bounds().adjusted(-8, -8, 8, 8))));
        let a = reg.shadowed_source_for(t, &popup).unwrap();
        assert!(Rc::ptr_eq(&a, &reg.shadowed_source_for(t, &popup).unwrap()));
        assert_eq!(a.bounds.get(), Rect::new(42, 52, 116, 56));
        a
    });
    go.send(()).unwrap();
    f.recv(&rx);
    go.send(()).unwrap();
    f.recv(&rx);
    assert_eq!(reg.bound_list_count(), 2);
    let second = f
        .dispatcher
        .mutate(|t| {
            f.manager.destroy_window(t, &popup);
            let surface = t.create_surface();
            f.manager
                .create_window(
                    t,
                    Some(surface),
                    WindowInit {
                        title: "Second".into(),
                        requested_size: Size::new(200, 100),
                        ..Default::default()
                    },
                )
                .unwrap()
        })
        .unwrap();
    assert!(!popup_shadow.active.get());
    assert!(popup_shadow.node.borrow().is_none());
    go.send(()).unwrap();
    f.recv(&rx);
    reg.shutdown();
    assert_eq!(reg.bound_list_count(), 0);
    assert!(
        f.dispatcher
            .read(|t| reg.shadowed_source_for(t, &app).is_none())
    );
    go.send(()).unwrap();
    f.recv(&rx);
    go.send(()).unwrap();
    f.drain();
    client.join().unwrap();
    f.dispatcher
        .mutate(|t| {
            for w in [&prompt, &panel, &second, &app] {
                f.manager.destroy_window(t, w);
            }
        })
        .unwrap();
}
#[test]
fn native_foreign_toplevel_list_destroyed_bindings_do_not_receive_future_windows() {
    use lawn_compositor::{
        wayland::protocols::foreign_toplevel_list::create_foreign_toplevel_list_global,
        wm::window_manager::WindowInit,
    };
    use std::sync::Arc;
    let f = Fixture::with_scene(true);
    let (_, reg) =
        create_foreign_toplevel_list_global(&f.server, &f.manager, Arc::new(|_| true)).unwrap();
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let l: toplevel_list::ExtForeignToplevelListV1 =
            c.globals.bind(&c.q.handle(), 1..=1, ()).unwrap();
        c.checkpoint(&tx, &permit);
        for _ in 0..3 {
            let extra: toplevel_list::ExtForeignToplevelListV1 =
                c.globals.bind(&c.q.handle(), 1..=1, ()).unwrap();
            c.checkpoint(&tx, &permit);
            extra.destroy();
            c.checkpoint(&tx, &permit);
        }
        l.destroy();
        c.checkpoint(&tx, &permit);
        c.sync();
        assert!(c.state.foreign_handles.is_empty());
    });
    f.recv(&rx);
    assert_eq!(reg.bound_list_count(), 1);
    go.send(()).unwrap();
    for _ in 0..3 {
        f.recv(&rx);
        assert_eq!(reg.bound_list_count(), 2);
        go.send(()).unwrap();
        f.recv(&rx);
        assert_eq!(reg.bound_list_count(), 1);
        go.send(()).unwrap();
    }
    f.recv(&rx);
    assert_eq!(reg.bound_list_count(), 0);
    let w = f
        .dispatcher
        .mutate(|t| {
            let surface = t.create_surface();
            f.manager
                .create_window(
                    t,
                    Some(surface),
                    WindowInit {
                        requested_size: Size::new(200, 100),
                        ..Default::default()
                    },
                )
                .unwrap()
        })
        .unwrap();
    go.send(()).unwrap();
    f.drain();
    client.join().unwrap();
    reg.shutdown();
    f.dispatcher
        .mutate(|t| f.manager.destroy_window(t, &w))
        .unwrap();
}

#[test]
fn native_foreign_toplevel_list_initial_existing_window_and_handles_outlive_list_proxy() {
    use lawn_compositor::{
        wayland::protocols::foreign_toplevel_list::create_foreign_toplevel_list_global,
        wm::window_manager::WindowInit,
    };
    use std::sync::Arc;
    let f = Fixture::with_scene(true);
    let w = f
        .dispatcher
        .mutate(|t| {
            let surface = t.create_surface();
            f.manager
                .create_window(
                    t,
                    Some(surface),
                    WindowInit {
                        title: "Existing".into(),
                        requested_size: Size::new(200, 100),
                        ..Default::default()
                    },
                )
                .unwrap()
        })
        .unwrap();
    let (_, reg) =
        create_foreign_toplevel_list_global(&f.server, &f.manager, Arc::new(|_| true)).unwrap();
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let l: toplevel_list::ExtForeignToplevelListV1 =
            c.globals.bind(&c.q.handle(), 1..=1, ()).unwrap();
        c.sync();
        assert_eq!(c.state.foreign_handles.len(), 1);
        let handle = c.state.foreign_handles[0].clone();
        let id = handle.id().protocol_id();
        assert!(
            c.state
                .events
                .contains(&Event::ForeignTitle(id, "Existing".into()))
        );
        l.destroy();
        c.checkpoint(&tx, &permit);
        c.sync();
        assert!(
            c.state
                .events
                .contains(&Event::ForeignTitle(id, "Renamed".into()))
        );
        assert_eq!(c.state.foreign_handles.len(), 1);
        handle.destroy();
        c.checkpoint(&tx, &permit);
        c.sync();
        assert!(!c.state.events.contains(&Event::ForeignClosed(id)));
    });
    f.recv(&rx);
    assert_eq!(reg.bound_list_count(), 0);
    let other = f
        .dispatcher
        .mutate(|t| {
            w.set_title(t, "Renamed");
            let s = t.create_surface();
            f.manager
                .create_window(
                    t,
                    Some(s),
                    WindowInit {
                        title: "Not announced".into(),
                        requested_size: Size::new(100, 100),
                        ..Default::default()
                    },
                )
                .unwrap()
        })
        .unwrap();
    go.send(()).unwrap();
    f.recv(&rx);
    f.dispatcher
        .mutate(|t| f.manager.destroy_window(t, &w))
        .unwrap();
    go.send(()).unwrap();
    f.drain();
    client.join().unwrap();
    reg.shutdown();
    f.dispatcher
        .mutate(|t| f.manager.destroy_window(t, &other))
        .unwrap();
}

use std::cell::RefCell;
// Source main_menu_protocol_test.cpp, real native Wayland and surface MenuModel.
use lawn_compositor::{
    compositor::menu_model::{MenuModel, MenuRole, MenuToggle},
    wayland::protocols::main_menu::create_main_menu_global,
};
mod main_menu_wire {
    #![allow(
        dead_code,
        non_camel_case_types,
        unused_unsafe,
        unused_variables,
        non_upper_case_globals,
        non_snake_case,
        unused_imports,
        missing_docs,
        clippy::all
    )]
    use wayland_client;
    use wayland_client::protocol::*;
    pub mod __interfaces {
        use wayland_client::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/cutefish-main-menu-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("protocols/cutefish-main-menu-v1.xml");
}
use main_menu_wire::{
    cutefish_main_menu_manager_v1 as menu_manager, cutefish_menu_item_v1 as native_item,
    cutefish_menu_v1 as native_menu,
};
no_events!(menu_manager, CutefishMainMenuManagerV1);
impl Dispatch<native_menu::CutefishMenuV1, ()> for State {
    fn event(
        s: &mut Self,
        r: &native_menu::CutefishMenuV1,
        e: native_menu::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match e {
            native_menu::Event::WillOpen { serial } => s
                .events
                .push(Event::MenuWillOpen(r.id().protocol_id(), serial)),
            native_menu::Event::Closed => s.events.push(Event::MenuClosed(r.id().protocol_id())),
        }
    }
}
impl Dispatch<native_item::CutefishMenuItemV1, ()> for State {
    fn event(
        s: &mut Self,
        r: &native_item::CutefishMenuItemV1,
        e: native_item::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let native_item::Event::Activated { serial } = e;
        s.events
            .push(Event::MenuActivated(r.id().protocol_id(), serial));
    }
}
fn menu_manager(c: &Client) -> menu_manager::CutefishMainMenuManagerV1 {
    c.globals.bind(&c.q.handle(), 1..=1, ()).unwrap()
}
fn menu_append(
    c: &Client,
    m: &menu_manager::CutefishMainMenuManagerV1,
    menu: &native_menu::CutefishMenuV1,
    index: u32,
    title: &str,
) -> native_item::CutefishMenuItemV1 {
    let item = m.create_item(native_item::Kind::Normal, &c.q.handle(), ());
    item.set_title(title.into());
    menu.insert_item(&item, index);
    item
}
fn menu_model(f: &Fixture, w: &Window, dock: bool) -> Option<Rc<dyn MenuModel>> {
    f.dispatcher.read(|t| {
        let s = t.surface(w.root_surface().unwrap()).unwrap();
        if dock {
            s.dock_menu().cloned()
        } else {
            s.main_menu().cloned()
        }
    })
}
fn menu_labels(model: &dyn MenuModel, id: i32) -> Vec<String> {
    model
        .item(id)
        .unwrap()
        .children
        .iter()
        .map(|id| model.item(*id).unwrap().label)
        .collect()
}
#[test]
fn native_main_menu_structure_actions_signals_serial_and_root_detach() {
    let f = Fixture::with_scene(true);
    create_main_menu_global(&f.server, &f.seat).unwrap();
    let (s, peer) = UnixStream::pair().unwrap();
    let native = f.server.insert_client(s).unwrap();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let (serial_tx, serial_rx) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let w = c.map(300, 200);
        let m = menu_manager(&c);
        let main = m.create_menu(&c.q.handle(), ());
        let application = menu_append(&c, &m, &main, 0, "Archiver");
        let file = menu_append(&c, &m, &main, 1, "File_Edit");
        let application_menu = m.create_menu(&c.q.handle(), ());
        application_menu.set_role(native_menu::Role::Application);
        let _about = menu_append(&c, &m, &application_menu, 0, "About");
        let quit = menu_append(&c, &m, &application_menu, 1, "Quit");
        quit.set_key_equivalent(
            "q".into(),
            native_item::Modifier::Control | native_item::Modifier::Shift,
        );
        application.set_submenu(Some(&application_menu));
        let file_menu = m.create_menu(&c.q.handle(), ());
        let open = menu_append(&c, &m, &file_menu, 0, "Open");
        open.set_enabled(0);
        open.set_state(native_item::State::On);
        file.set_submenu(Some(&file_menu));
        m.set_main_menu(&w.surface, Some(&main));
        c.checkpoint(&tx, &permit);
        c.sync();
        let opened = c
            .state
            .events
            .iter()
            .filter_map(|e| {
                if let Event::MenuWillOpen(id, serial) = e {
                    (*id == application_menu.id().protocol_id()).then_some(*serial)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>();
        assert_eq!(opened.len(), 1);
        let activation = c
            .state
            .events
            .iter()
            .find_map(|e| {
                if let Event::MenuActivated(id, serial) = e {
                    (*id == quit.id().protocol_id()).then_some(*serial)
                } else {
                    None
                }
            })
            .unwrap();
        assert_ne!(activation, 0);
        assert!(
            c.state
                .events
                .contains(&Event::MenuClosed(application_menu.id().protocol_id()))
        );
        serial_tx.send(activation).unwrap();
        quit.set_title("Quit Archiver".into());
        let _hide = menu_append(&c, &m, &application_menu, 2, "Hide");
        application_menu.ready(opened[0]);
        c.checkpoint(&tx, &permit);
        main.destroy();
        c.checkpoint(&tx, &permit);
        c.sync();
    });
    f.recv(&rx);
    let w = f.only();
    let model = menu_model(&f, &w, false).unwrap();
    assert_eq!(menu_labels(model.as_ref(), 0), ["Archiver", "File__Edit"]);
    let app = model.root().children[0];
    let file = model.root().children[1];
    let app_item = model.item(app).unwrap();
    assert!(app_item.has_submenu && app_item.children_loaded);
    assert_eq!(app_item.role, MenuRole::Application);
    assert_eq!(menu_labels(model.as_ref(), app), ["About", "Quit"]);
    let quit = app_item.children[1];
    let q = model.item(quit).unwrap();
    assert_eq!(q.parent, app);
    assert_eq!(
        q.shortcut,
        vec![vec![
            "Control".to_owned(),
            "Shift".to_owned(),
            "q".to_owned()
        ]]
    );
    let open = model.item(model.item(file).unwrap().children[0]).unwrap();
    assert!(!open.enabled);
    assert_eq!(open.toggle, MenuToggle::Checkmark);
    assert_eq!(open.toggle_state, 1);
    let updated = Rc::new(RefCell::new(vec![]));
    let changed = Rc::new(RefCell::new(vec![]));
    let a = updated.clone();
    let b = changed.clone();
    let _u = model
        .signals()
        .menu_updated
        .connect(move |id| a.borrow_mut().push(id));
    let _c = model
        .signals()
        .item_changed
        .connect(move |id| b.borrow_mut().push(id));
    model.prepare(app);
    model.activate(quit);
    model.closed(app);
    go.send(()).unwrap();
    f.recv(&rx);
    let serial = serial_rx.recv().unwrap();
    let recipient = f.server.recipient(&native.id()).unwrap();
    assert!(f.seat.selection().authorize(recipient, serial));
    assert!(f.seat.primary_selection().authorize(recipient, serial));
    assert_eq!(*changed.borrow(), [quit]);
    assert_eq!(*updated.borrow(), [app, app]);
    assert_eq!(
        menu_labels(model.as_ref(), app),
        ["About", "Quit Archiver", "Hide"]
    );
    updated.borrow_mut().clear();
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(menu_model(&f, &w, false).is_none());
    assert!(model.root().children.is_empty());
    assert!(updated.borrow().contains(&0));
    go.send(()).unwrap();
    f.drain();
    client.join().unwrap();
}
#[test]
fn native_dock_menu_distinct_model_and_shared_root_surface_cleanup() {
    let f = Fixture::with_scene(true);
    create_main_menu_global(&f.server, &f.seat).unwrap();
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let w = c.map(300, 200);
        let m = menu_manager(&c);
        let dock = m.create_menu(&c.q.handle(), ());
        let action = menu_append(&c, &m, &dock, 0, "New Window");
        let _ = menu_append(&c, &m, &dock, 1, "New Private Window");
        m.set_dock_menu(&w.surface, Some(&dock));
        c.checkpoint(&tx, &permit);
        c.sync();
        let serial = c
            .state
            .events
            .iter()
            .find_map(|e| {
                if let Event::MenuWillOpen(id, serial) = e {
                    (*id == dock.id().protocol_id()).then_some(*serial)
                } else {
                    None
                }
            })
            .unwrap();
        assert!(c.state.events.iter().any(|e|matches!(e,Event::MenuActivated(id,serial) if *id==action.id().protocol_id()&&*serial!=0)));
        dock.ready(serial);
        m.set_main_menu(&w.surface, Some(&dock));
        c.checkpoint(&tx, &permit);
        // Removing only the dock keeps the main root alive.
        m.set_dock_menu(&w.surface, None);
        c.checkpoint(&tx, &permit);
        dock.destroy();
        c.checkpoint(&tx, &permit);
    });
    f.recv(&rx);
    let w = f.only();
    let dock = menu_model(&f, &w, true).unwrap();
    assert!(menu_model(&f, &w, false).is_none());
    assert_eq!(
        menu_labels(dock.as_ref(), 0),
        ["New Window", "New Private Window"]
    );
    dock.prepare(0);
    dock.activate(dock.root().children[0]);
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(Rc::ptr_eq(&dock, &menu_model(&f, &w, false).unwrap()));
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(menu_model(&f, &w, true).is_none());
    assert!(menu_model(&f, &w, false).is_some());
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(menu_model(&f, &w, false).is_none());
    assert!(dock.root().children.is_empty());
    go.send(()).unwrap();
    f.drain();
    client.join().unwrap();
}
#[test]
fn native_menu_protocol_source_errors_are_distinct() {
    for case in 0..9 {
        let f = Fixture::with_scene(true);
        create_main_menu_global(&f.server, &f.seat).unwrap();
        let peer = f.peer();
        let (tx, rx) = mpsc::channel();
        let client = thread::spawn(move || {
            let mut c = Client::new(peer);
            let m = menu_manager(&c);
            let a = m.create_menu(&c.q.handle(), ());
            let b = m.create_menu(&c.q.handle(), ());
            let expected = match case {
                0 => {
                    let i = menu_append(&c, &m, &a, 0, "Item");
                    b.insert_item(&i, 0);
                    0
                }
                1 => {
                    let i = menu_append(&c, &m, &a, 0, "Item");
                    i.set_submenu(Some(&a));
                    0
                }
                2 => {
                    let plain = c.co.create_surface(&c.q.handle(), ());
                    m.set_main_menu(&plain, Some(&a));
                    0
                }
                3 => {
                    a.ready(42);
                    3
                }
                4 => {
                    let i = m.create_item(native_item::Kind::Normal, &c.q.handle(), ());
                    a.insert_item(&i, 1);
                    1
                }
                5 => {
                    let i = menu_append(&c, &m, &a, 0, "Item");
                    b.remove_item(&i);
                    2
                }
                6 => {
                    let i = m.create_item(native_item::Kind::Normal, &c.q.handle(), ());
                    i.set_enabled(2);
                    1
                }
                7 => {
                    let i = m.create_item(native_item::Kind::Normal, &c.q.handle(), ());
                    i.set_hidden(2);
                    1
                }
                _ => {
                    let parent = menu_append(&c, &m, &a, 0, "Parent");
                    parent.set_submenu(Some(&b));
                    a.remove_item(&parent);
                    b.insert_item(&parent, 0);
                    0
                }
            };
            assert_eq!(c.error(), expected);
            tx.send(()).unwrap();
        });
        f.recv(&rx);
        client.join().unwrap();
        f.drain();
    }
}

#[test]
fn native_main_menu_item_limits_submenu_transfer_and_shared_root_replacement() {
    let f = Fixture::with_scene(true);
    create_main_menu_global(&f.server, &f.seat).unwrap();
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let a = c.map(300, 200);
        let b = c.map(300, 200);
        a.t.set_title("First".into());
        b.t.set_title("Second".into());
        c.sync();
        let m = menu_manager(&c);
        let root = m.create_menu(&c.q.handle(), ());
        let first = menu_append(&c, &m, &root, 0, "First item");
        let second = menu_append(&c, &m, &root, 1, "Second item");
        let sep = m.create_item(native_item::Kind::Separator, &c.q.handle(), ());
        root.insert_item(&sep, 2);
        let sub = m.create_menu(&c.q.handle(), ());
        sub.set_role(native_menu::Role::Help);
        let child = menu_append(&c, &m, &sub, 0, "Menu_é");
        child.set_enabled(0);
        child.set_hidden(1);
        child.set_state(native_item::State::Mixed);
        child.set_icon_name("first-icon".into());
        child.set_key_equivalent(
            "x".into(),
            native_item::Modifier::Super
                | native_item::Modifier::Alt
                | native_item::Modifier::Shift
                | native_item::Modifier::Control,
        );
        first.set_submenu(Some(&sub));
        first.set_submenu(None);
        second.set_submenu(Some(&sub));
        sub.set_role(native_menu::Role::Services);
        m.set_main_menu(&a.surface, Some(&root));
        m.set_main_menu(&b.surface, Some(&root));
        c.checkpoint(&tx, &permit);
        child.set_key_equivalent(String::new(), native_item::Modifier::Control);
        child.set_icon_name("icon".into());
        child.set_hidden(0);
        child.set_enabled(1);
        child.set_state(native_item::State::Off);
        let replacement = m.create_menu(&c.q.handle(), ());
        let _new = menu_append(&c, &m, &replacement, 0, "Replacement");
        m.set_main_menu(&a.surface, Some(&replacement));
        c.checkpoint(&tx, &permit);
        root.destroy();
        c.checkpoint(&tx, &permit);
        child.destroy();
        sub.destroy();
        replacement.destroy();
        m.destroy();
        c.sync();
    });
    f.recv(&rx);
    let windows = f.manager.windows();
    let a = windows.iter().find(|w| w.title() == "First").unwrap();
    let b = windows.iter().find(|w| w.title() == "Second").unwrap();
    let shared = menu_model(&f, a, false).unwrap();
    assert!(Rc::ptr_eq(&shared, &menu_model(&f, b, false).unwrap()));
    let root = shared.root();
    let first = shared.item(root.children[0]).unwrap();
    let second = shared.item(root.children[1]).unwrap();
    assert!(!first.has_submenu);
    assert!(second.has_submenu);
    assert_eq!(second.role, MenuRole::Services);
    assert!(shared.item(root.children[2]).unwrap().separator);
    let child = second.children[0];
    let props = shared.item(child).unwrap();
    assert_eq!(props.parent, second.id);
    assert_eq!(props.label, "Menu__é");
    assert!(!props.enabled && !props.visible);
    assert_eq!(props.toggle, MenuToggle::Checkmark);
    assert_eq!(props.toggle_state, -1);
    assert_eq!(props.icon_name, "first-icon");
    assert_eq!(
        props.shortcut,
        vec![vec!["Control", "Alt", "Shift", "Super", "x"]]
    );
    go.send(()).unwrap();
    f.recv(&rx);
    let replacement = menu_model(&f, a, false).unwrap();
    assert!(!Rc::ptr_eq(&shared, &replacement));
    assert_eq!(menu_labels(replacement.as_ref(), 0), ["Replacement"]);
    let props = shared.item(child).unwrap();
    assert!(props.shortcut.is_empty());
    assert_eq!(props.icon_name, "icon");
    assert!(props.enabled && props.visible);
    assert_eq!(props.toggle, MenuToggle::None);
    assert_eq!(props.toggle_state, 0);
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(menu_model(&f, b, false).is_none());
    assert!(Rc::ptr_eq(&replacement, &menu_model(&f, a, false).unwrap()));
    assert!(shared.root().children.is_empty());
    go.send(()).unwrap();
    f.drain();
    client.join().unwrap();
}

impl Dispatch<wl_callback::WlCallback, ()> for State {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { callback_data } = event {
            state.frames.push(callback_data);
        }
    }
}
impl Dispatch<wl_output::WlOutput, ()> for State {
    fn event(
        state: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_output::Event::Name { name } => state.output_name = Some(name),
            wl_output::Event::Mode {
                width,
                height,
                refresh,
                ..
            } => {
                state.output_mode = Some((width, height, refresh));
            }
            _ => {}
        }
    }
}
#[test]
fn headless_backend_native_client_frame_only_commit_restarts_idle_clock() {
    use lawn_compositor::{
        core::compositor_shell::{HeadlessDependencies, init_headless},
        cursor::cursor::Cursor,
        display::display_manager::DisplayManager,
        input::input_manager::InputManager,
        session::{session_controller::SessionController, session_state::SessionState},
        wayland::protocol_globals::register_core_globals,
    };
    use std::cell::Cell;
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    let dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let seat = Seat::new();
    let manager = WindowManager::new(
        dispatcher.clone(),
        main.event_loop().clone(),
        Some(seat.clone()),
    );
    let input = InputManager::new(seat.clone(), dispatcher.clone(), main.event_loop().clone());
    let server = ProtocolState::create_server(dispatcher.clone(), false).unwrap();
    let core = register_core_globals(&server, &seat, &input, &manager).unwrap();
    assert_eq!(core.globals.len(), 32); // includes native layer-shell and layer-overview
    let f = Fixture {
        main,
        server,
        dispatcher,
        manager,
        seat,
        activation: core.xdg_activation,
        _scene: Some(scene),
    };
    let scene = f._scene.as_ref().unwrap();
    let display = Rc::new(DisplayManager::default());
    let cursor = Cursor::new(&f.seat, scene.root(), f.main.event_loop(), 24);
    let session = SessionController::new(None, None, SessionState::Active);
    let headless = init_headless(
        HeadlessDependencies {
            event_loop: f.main.event_loop(),
            scene,
            compositor: &f.dispatcher,
            window_manager: &f.manager,
            input_manager: &input,
            cursor: &cursor,
            session: &session,
            server: &f.server,
            display_manager: &display,
            input_method: None,
        },
        1,
        "native-headless-wire",
        &[],
    )
    .unwrap();
    let backend = &headless.backend;
    assert_eq!(scene.size(), Size::new(1920, 1080));
    assert_eq!(display.applied().unwrap().logical_displays.len(), 1);
    // The toolkit event loop handles native Wayland socket readiness,
    // outbound flush, and the backend's one-shot frame timer.
    f.server.start_on(f.main.event_loop()).unwrap();
    let frames = Rc::new(Cell::new(0));
    let copy = frames.clone();
    let _subscription = backend
        .about_to_present
        .connect(move |_| copy.set(copy.get() + 1));
    let pump = || {
        f.main.event_loop().dispatch().unwrap();
        assert!(f.server.last_error().is_none());
        thread::sleep(Duration::from_millis(1));
    };
    let until = |condition: &dyn Fn() -> bool| {
        let deadline = Instant::now() + Duration::from_secs(3);
        while !condition() {
            assert!(
                Instant::now() < deadline,
                "native headless event loop deadline"
            );
            pump();
        }
    };
    let idle = || {
        let deadline = Instant::now() + Duration::from_millis(60);
        while Instant::now() < deadline {
            pump();
        }
    };
    until(&|| frames.get() == 1);
    idle();
    assert_eq!(frames.get(), 1);
    let peer = f.peer();
    let (stage, reports) = mpsc::channel();
    let (permit, next) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let mut globals = c.globals.contents().clone_list();
        globals.sort_by_key(|g| g.name);
        let advertised: Vec<_> = globals
            .iter()
            .map(|g| (g.interface.as_str(), g.version))
            .collect();
        // Original ProtocolGlobals::registerCoreGlobals, followed by
        // CompositorShell::initHeadless's wl_output. Graphics-only and
        // authorization-restricted globals are not part of this slice.
        assert_eq!(
            advertised,
            [
                ("wl_compositor", 4),
                ("wl_subcompositor", 1),
                ("wl_shm", 1),
                ("ext_idle_notifier_v1", 1),
                ("zwp_idle_inhibit_manager_v1", 1),
                ("wl_seat", 8),
                ("wp_cursor_shape_manager_v1", 1),
                ("zwp_pointer_constraints_v1", 1),
                ("zwp_relative_pointer_manager_v1", 1),
                ("zwp_pointer_gestures_v1", 3),
                ("zwp_keyboard_shortcuts_inhibit_manager_v1", 1),
                ("zwp_primary_selection_device_manager_v1", 1),
                ("wl_data_device_manager", 3),
                ("xdg_activation_v1", 1),
                ("xdg_wm_base", 6),
                ("zwlr_layer_shell_v1", 1),
                ("lawn_layer_overview_manager_v1", 1),
                ("zxdg_decoration_manager_v1", 1),
                ("xdg_wm_dialog_v1", 1),
                ("zxdg_exporter_v2", 1),
                ("xdg_toplevel_drag_manager_v1", 1),
                ("zxdg_importer_v2", 1),
                ("cutefish_surface_blur_v1", 1),
                ("ext_background_effect_manager_v1", 1),
                ("cutefish_window_hints_v1", 1),
                ("org_kde_kwin_appmenu_manager", 2),
                ("gtk_shell1", 1),
                ("cutefish_main_menu_manager_v1", 2),
                ("wp_fractional_scale_manager_v1", 1),
                ("zxdg_output_manager_v1", 3),
                ("wp_viewporter", 1),
                ("cutefish_status_item_manager_v1", 1),
                ("wl_output", 4),
            ]
        );
        let _output: wl_output::WlOutput = c.globals.bind(&c.q.handle(), 4..=4, ()).unwrap();
        c.sync();
        assert_eq!(c.state.output_name.as_deref(), Some("Cutefish-1"));
        assert_eq!(c.state.output_mode, Some((1920, 1080, 60000)));
        let t = c.map(128, 64);
        stage.send(Vec::new()).unwrap();
        next.recv().unwrap();

        // The mapped XDG surface is attached to the actual window scene.
        // Each frame-only commit wakes the idle headless backend without
        // new buffer damage or manually injected frame completion.
        for expected in 1..=2 {
            let _callback = t.surface.frame(&c.q.handle(), ());
            t.surface.commit();
            c.sync();
            while c.state.frames.len() < expected {
                c.q.blocking_dispatch(&mut c.state).unwrap();
            }
            stage.send(c.state.frames.clone()).unwrap();
            next.recv().unwrap();
        }
        t.t.destroy();
        t.x.destroy();
        t.surface.destroy();
        c.sync();
    });
    let recv = || {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            match reports.try_recv() {
                Ok(report) => return report,
                Err(mpsc::TryRecvError::Disconnected) => panic!("headless wire client failed"),
                Err(mpsc::TryRecvError::Empty) => {}
            }
            assert!(Instant::now() < deadline, "headless callback deadline");
            pump();
        }
    };
    assert!(recv().is_empty());
    idle();
    let mapped_frames = frames.get();
    assert!(mapped_frames >= 2);
    let window = f.only();
    assert!(
        f.dispatcher
            .read(|tree| tree.is_shown_on_any_output(window.root_surface().unwrap()))
    );
    permit.send(()).unwrap();
    let first = recv();
    assert_eq!(first.len(), 1);
    idle();
    assert_eq!(frames.get(), mapped_frames + 1);
    permit.send(()).unwrap();
    let second = recv();
    assert_eq!(second.len(), 2);
    assert_eq!(second[0], first[0]);
    assert!(second[1].wrapping_sub(second[0]) >= 16);
    idle();
    assert_eq!(frames.get(), mapped_frames + 2);
    permit.send(()).unwrap();
    until(&|| client.is_finished());
    client.join().unwrap();
}

#[test]
fn source_xdg_fullscreen_target_tracks_native_output_identity() {
    use lawn_compositor::{
        core::compositor_shell::{HeadlessDependencies, init_headless},
        cursor::cursor::Cursor,
        display::display_manager::DisplayManager,
        input::input_manager::InputManager,
        session::{session_controller::SessionController, session_state::SessionState},
    };
    let f = Fixture::with_scene(true);
    let scene = f._scene.as_ref().unwrap();
    let display = Rc::new(DisplayManager::default());
    let input = InputManager::new(
        f.seat.clone(),
        f.dispatcher.clone(),
        f.main.event_loop().clone(),
    );
    let cursor = Cursor::new(&f.seat, scene.root(), f.main.event_loop(), 24);
    let session = SessionController::new(None, None, SessionState::Active);
    let _headless = init_headless(
        HeadlessDependencies {
            event_loop: f.main.event_loop(),
            scene,
            compositor: &f.dispatcher,
            window_manager: &f.manager,
            input_manager: &input,
            cursor: &cursor,
            session: &session,
            server: &f.server,
            display_manager: &display,
            input_method: None,
        },
        2,
        "fullscreen-output-wire",
        &[],
    )
    .unwrap();
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let mut globals: Vec<_> = c
            .globals
            .contents()
            .clone_list()
            .into_iter()
            .filter(|g| g.interface == "wl_output")
            .collect();
        globals.sort_by_key(|g| g.name);
        assert_eq!(globals.len(), 2);
        let first: wl_output::WlOutput =
            c.globals
                .registry()
                .bind(globals[0].name, 4, &c.q.handle(), ());
        let second: wl_output::WlOutput =
            c.globals
                .registry()
                .bind(globals[1].name, 4, &c.q.handle(), ());
        let t = c.top();
        t.t.set_fullscreen(Some(&second));
        t.surface.commit();
        c.sync();
        let state = c.top_state(&t.t);
        assert_eq!((state.0, state.1), (1920, 1080));
        c.ack_attach(&t.surface, &t.x, 1920, 1080);
        c.checkpoint(&tx, &permit);
        // Source updates the requested output and a fullscreen state's work
        // area immediately when the next native wl_output is requested.
        t.t.set_fullscreen(Some(&first));
        c.checkpoint(&tx, &permit);
        t.t.destroy();
        t.x.destroy();
        t.surface.destroy();
        c.sync();
    });
    f.recv(&rx);
    let w = f.only();
    assert!(w.state().is_fullscreen());
    assert_eq!(w.bounds(), Rect::new(1920, 0, 1920, 1080));
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(w.state().is_fullscreen());
    assert_eq!(w.bounds(), Rect::new(0, 0, 1920, 1080));
    go.send(()).unwrap();
    f.drain();
    client.join().unwrap();
}

#[test]
fn source_headless_shell_owner_configures_shm_and_delivers_frame_callback() {
    use lawn_compositor::{
        core::{
            compositor_options::CompositorOptions,
            headless_shell::{HeadlessShell, HeadlessShellDependencies},
        },
        input::input_method_settings::InputMethodSettings,
    };
    let main = MainLoop::new().unwrap();
    let dir = std::env::temp_dir().join(format!(
        "lawn-headless-wire-{}",
        lawn_toolkit::base::uuid::Uuid::generate()
    ));
    std::fs::create_dir(&dir).unwrap();
    let options = CompositorOptions::parse(
        &["cutefish-compositor", "--no-drm", "--headless-outputs", "2"],
        false,
    )
    .unwrap();
    let shell = HeadlessShell::new(HeadlessShellDependencies {
        options: &options,
        event_loop: main.event_loop(),
        input_method_settings: Rc::new(InputMethodSettings::new(
            Some(dir.join("compositor.conf")),
            vec![dir.clone()],
        )),
        secure_settings: &dir.join("services.conf"),
        compositor_settings: &dir.join("compositor.conf"),
        keyboard_settings: &dir.join("compositor.conf"),
        shell_settings: &dir.join("shell.conf"),
        appearance_bus: None,
        dependency_bindir: &dir,
        portal_backend: &dir.join("portal"),
        instance: "headless-shell-shm-frame",
        persistent_keys: &[],
    })
    .unwrap();
    assert_eq!(shell.headless.output_globals.len(), 2);
    assert_eq!(shell.scene.size(), Size::new(3840, 1080));
    let root_children = shell.scene.root().children();
    assert_eq!(
        root_children,
        [
            shell.layers.surfaces.clone(),
            shell.layers.input_method.clone(),
            shell.layers.switcher.clone(),
            shell.layers.screen_transition.clone(),
            shell.layers.secure.clone(),
            shell.layers.startup_cover.clone(),
            shell.layers.cursor.clone()
        ]
    );
    let secure = shell.session.secure_container().unwrap();
    assert_eq!(secure.outputs().len(), 2);
    assert_eq!(
        shell.layers.secure.with(|node| node.is_visible()),
        Some(false)
    );
    let filter: Rc<dyn lawn_compositor::input::event_sink::EventSink> =
        shell.interaction.shortcuts.filter.clone();
    assert!(
        shell
            .input
            .event_sink()
            .is_some_and(|sink| Rc::ptr_eq(&sink, &filter))
    );
    assert!(shell.interaction.services_registered.is_none());
    assert_eq!(
        shell.windows.overview().node(),
        Some(shell.desk_overlays.overview.clone())
    );
    assert_eq!(
        shell.windows.overview().desk_bar(),
        Some(shell.desk_overlays.bar.clone())
    );
    use lawn_compositor::wm::window::WindowHost;
    assert!(shell.windows.frame_provider().is_some());
    assert_eq!(
        shell.windows.visual_style(),
        shell.decoration.theme.visual_style()
    );
    let server = &shell.wayland.server;
    server.start_on(main.event_loop()).unwrap();
    let (accepted, peer) = UnixStream::pair().unwrap();
    server.insert_client(accepted).unwrap();
    let (tx, rx) = mpsc::channel();
    let (permit, next) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let t = c.top();
        t.surface.commit();
        c.sync();
        t.x.ack_configure(c.serial(&t.x));
        let b = c.buffer(128, 64);
        let frame = t.surface.frame(&c.q.handle(), ());
        t.surface.attach(Some(&b), 0, 0);
        t.surface.damage(0, 0, 128, 64);
        t.surface.commit();
        c.sync();
        while c.state.frames.is_empty() {
            c.q.blocking_dispatch(&mut c.state).unwrap();
        }
        tx.send(c.state.frames[0]).unwrap();
        next.recv().unwrap();
        drop(frame);
        t.t.destroy();
        t.x.destroy();
        t.surface.destroy();
        b.destroy();
        c.sync();
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    let pump = || {
        main.event_loop().dispatch().unwrap();
        assert!(server.last_error().is_none());
        thread::sleep(Duration::from_millis(1));
    };
    loop {
        match rx.try_recv() {
            Ok(_) => break,
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => panic!("headless XDG/SHM client failed"),
        }
        assert!(
            Instant::now() < deadline,
            "headless integrated frame timeout"
        );
        pump();
    }
    let windows = shell.windows.windows();
    assert_eq!(windows.len(), 1);
    assert!(
        shell
            .compositor
            .read(|tree| tree.is_shown_on_any_output(windows[0].root_surface().unwrap()))
    );
    // The real runtime has no trusted auth UI yet: a user request must fail
    // closed. Enable only this fixture's synthetic transition to test selection
    // isolation independent of the unported host.
    assert!(
        !shell
            .compositor
            .mutate(|tree| shell.session.request_lock_in_tree(tree))
            .unwrap()
    );
    assert!(!shell.session.is_blocked());
    shell.session.set_lock_available(true);
    assert!(
        shell
            .compositor
            .mutate(|tree| shell.session.request_lock_in_tree(tree))
            .unwrap()
    );
    assert!(shell.seat.selection().is_isolated());
    assert!(shell.seat.primary_selection().is_isolated());
    assert_eq!(
        shell.layers.secure.with(|node| node.is_visible()),
        Some(true)
    );
    permit.send(()).unwrap();
    while !client.is_finished() {
        assert!(Instant::now() < deadline);
        pump();
    }
    client.join().unwrap();
    shell.shutdown().unwrap();
    assert!(shell.seat.was_shutdown());
    assert_eq!(server.tracked_client_count(), 0);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn native_foreign_toplevel_revoked_or_blocked_binding_discloses_no_new_metadata() {
    use lawn_compositor::{
        session::{session_controller::SessionController, session_state::SessionState},
        wayland::protocols::foreign_toplevel_list::create_foreign_toplevel_list_global,
    };
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    for block in [false, true] {
        let f = Fixture::with_scene(true);
        let allowed = Arc::new(AtomicBool::new(true));
        let policy = allowed.clone();
        let (_, reg) = create_foreign_toplevel_list_global(
            &f.server,
            &f.manager,
            Arc::new(move |_| policy.load(Ordering::SeqCst)),
        )
        .unwrap();
        let session = SessionController::new(None, None, SessionState::Active);
        reg.observe_session(session.clone());
        let peer = f.peer();
        let (tx, rx) = mpsc::channel();
        let (go, permit) = mpsc::channel();
        let client = thread::spawn(move || {
            let mut c = Client::new(peer);
            let w = c.map(300, 200);
            w.t.set_title("Initial".into());
            w.surface.commit();
            c.sync();
            let list: toplevel_list::ExtForeignToplevelListV1 =
                c.globals.bind(&c.q.handle(), 1..=1, ()).unwrap();
            c.sync();
            let handle = c.state.foreign_handles[0].clone();
            let id = handle.id().protocol_id();
            assert!(
                c.state
                    .events
                    .contains(&Event::ForeignTitle(id, "Initial".into()))
            );
            c.checkpoint(&tx, &permit);
            w.t.set_title("Private".into());
            w.t.set_app_id("private.example".into());
            w.surface.commit();
            c.sync();
            assert!(c.state.events.contains(&Event::ForeignClosed(id)));
            assert!(c.state.events.contains(&Event::ForeignFinished));
            assert!(
                !c.state
                    .events
                    .contains(&Event::ForeignTitle(id, "Private".into()))
            );
            assert!(
                !c.state
                    .events
                    .contains(&Event::ForeignApp(id, "private.example".into()))
            );
            handle.destroy();
            list.destroy();
            c.sync();
        });
        f.recv(&rx);
        if block {
            assert!(session.request_lock());
        } else {
            allowed.store(false, Ordering::SeqCst);
        }
        go.send(()).unwrap();
        f.drain();
        client.join().unwrap();
        reg.shutdown();
    }
}

#[test]
fn native_activation_revokes_pending_and_unspent_shell_tokens_across_session_sleep() {
    activation_revocation_across(|s| {
        s.set_sleeping(true);
        s.set_sleeping(false);
    });
}

#[test]
fn native_activation_revokes_pending_and_unspent_shell_tokens_across_seat_return() {
    activation_revocation_across(|s| {
        s.set_seat_active(false);
        s.set_seat_active(true);
    });
}

fn activation_revocation_across(
    edge: impl FnOnce(&lawn_compositor::session::session_controller::SessionController),
) {
    use lawn_compositor::session::{
        session_controller::SessionController, session_state::SessionState,
    };
    let f = Fixture::new();
    let session = SessionController::new(None, None, SessionState::Active);
    f.activation.observe_session(&session);
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (tokens, next) = mpsc::channel::<String>();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let source = c.map(200, 150);
        source.t.set_title("activation-source".into());
        c.sync();
        tx.send(0).unwrap();
        let target = c.top();
        target.t.set_title("activation-target".into());
        target.t.set_minimized();
        // Two valid activations of the same unmapped target use one pending
        // registration, which must be invalidated before the eventual map.
        c.activation.activate(next.recv().unwrap(), &target.surface);
        c.activation.activate(next.recv().unwrap(), &target.surface);
        c.sync();
        tx.send(1).unwrap();
        let unused = next.recv().unwrap();
        target.surface.commit();
        c.sync();
        c.ack_attach(&target.surface, &target.x, 200, 150);
        c.activation.activate(unused, &target.surface);
        c.sync();
        tx.send(2).unwrap();
        c.activation.activate(next.recv().unwrap(), &target.surface);
        c.sync();
        tx.send(3).unwrap();
        next.recv().unwrap();
    });
    assert_eq!(f.recv(&rx), 0);
    let mint = || {
        f.dispatcher
            .mutate(|t| f.activation.create_shell_token(t))
            .unwrap()
    };
    tokens.send(mint()).unwrap();
    tokens.send(mint()).unwrap();
    assert_eq!(f.recv(&rx), 1);
    let unused = mint();
    edge(&session);
    tokens.send(unused).unwrap();
    assert_eq!(f.recv(&rx), 2);
    let target = f
        .manager
        .windows()
        .into_iter()
        .find(|w| w.title() == "activation-target")
        .unwrap();
    assert!(target.state().is_minimized());
    assert!(!target.is_active());
    tokens.send(mint()).unwrap();
    assert_eq!(f.recv(&rx), 3);
    assert!(!target.state().is_minimized());
    assert!(target.is_active());
    tokens.send(String::new()).unwrap();
    client.join().unwrap();
    f.drain();
}

#[test]
fn native_activation_seat_return_requires_fresh_authority_before_revealing_a_window() {
    use lawn_compositor::compositor::sub_surface::SurfaceHierarchy;
    use lawn_compositor::session::{
        session_controller::SessionController, session_state::SessionState,
    };
    use lawn_compositor::wm::window_observer::WindowObserver;
    let f = Fixture::with_scene(true);
    let session = SessionController::new(None, None, SessionState::Active);
    f.seat.set_session_gate(Some(session.clone()));
    f.manager.set_session_gate(Some(session.clone()));
    f.activation.observe_session(&session);
    let peer = f.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel::<Option<String>>();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let _pointer = c.seat.get_pointer(&c.q.handle(), ());
        let target = c.map(200, 150);
        target.t.set_title("target".into());
        let source = c.map(200, 150);
        source.t.set_title("source".into());
        c.sync();
        tx.send(()).unwrap();
        while let Some(token) = permit.recv().unwrap() {
            c.sync();
            let token = if token.is_empty() {
                let serial = c
                    .state
                    .events
                    .iter()
                    .find_map(|event| match event {
                        Event::Press(s) => Some(*s),
                        _ => None,
                    })
                    .unwrap();
                c.activation_token(Some(&source.surface), Some(serial))
            } else {
                token
            };
            c.activation.activate(token, &target.surface);
            c.sync();
            tx.send(()).unwrap();
        }
    });
    f.recv(&rx);
    let ws = f.manager.windows();
    let source = ws.iter().find(|w| w.title() == "source").unwrap();
    let target = ws.iter().find(|w| w.title() == "target").unwrap();
    f.dispatcher
        .mutate(|t| {
            source.set_bounds(t, Rect::new(100, 100, 200, 150));
            let point = PointF::new(150., 150.);
            f.seat.on_pointer_motion(t, 1_000_000, point, None);
            f.seat
                .on_pointer_button(t, 2_000_000, point, ev::BTN_LEFT, true);
            f.seat
                .on_pointer_button(t, 3_000_000, point, ev::BTN_LEFT, false);
            target.minimize(t);
            target.set_hidden(t, true);
        })
        .unwrap();
    let mint = || {
        f.dispatcher
            .mutate(|t| f.activation.create_shell_token(t))
            .unwrap()
    };
    let use_token = |token| {
        go.send(Some(token)).unwrap();
        f.recv(&rx);
    };
    let unchanged = || {
        assert!(target.is_hidden() && target.state().is_minimized());
        assert!(source.is_active() && !target.is_active());
        assert_eq!(f.seat.focused_surface(), source.root_surface());
    };
    unchanged();
    let outstanding = mint();
    session.set_seat_active(false);
    let minted_while_off = mint();
    use_token(outstanding);
    unchanged();
    session.set_seat_active(true);
    use_token(minted_while_off);
    unchanged();
    use_token(String::new()); // Unspent pre-revoke pointer serial cannot mint a fresh grant.
    unchanged();

    // Window observers are synchronous. A seat handoff during the first lawful
    // unhide must not let later restore/focus effects cross into the new seat.
    struct SwitchSeat(Rc<SessionController>);
    impl WindowObserver for SwitchSeat {
        fn on_window_hidden_changed(&self, _: &mut SurfaceHierarchy, _: &Window) {
            self.0.set_seat_active(false);
            self.0.set_seat_active(true);
        }
    }
    let observer: Rc<dyn WindowObserver> = Rc::new(SwitchSeat(session.clone()));
    let id = target.add_observer(&observer);
    use_token(mint());
    assert!(!target.is_hidden());
    assert!(target.state().is_minimized() && source.is_active());
    assert_eq!(f.seat.focused_surface(), source.root_surface());
    target.remove_observer(id);
    use_token(mint());
    assert!(target.is_active() && !target.state().is_minimized());
    assert_eq!(f.seat.focused_surface(), target.root_surface());
    // The WM also emits a pre-change signal before committing its active
    // target. This callback must not transfer a launch grant to a new seat.
    f.dispatcher
        .mutate(|t| f.manager.activation().activate(t, Some(source)))
        .unwrap();
    impl lawn_compositor::wm::activation::ActivationObserver for SwitchSeat {
        fn on_window_activating(
            &self,
            _: &mut SurfaceHierarchy,
            _: Option<&Window>,
            _: Option<&Window>,
        ) {
            self.0.set_seat_active(false);
            self.0.set_seat_active(true);
        }
        fn on_window_activated(
            &self,
            _: &mut SurfaceHierarchy,
            _: Option<&Window>,
            _: Option<&Window>,
        ) {
        }
    }
    let switching: Rc<dyn lawn_compositor::wm::activation::ActivationObserver> =
        Rc::new(SwitchSeat(session.clone()));
    let handle = f.manager.activation().add_observer(&switching);
    use_token(mint());
    assert!(
        source.is_active() && !target.is_active(),
        "pre-change handoff must preserve active window"
    );
    assert_eq!(f.seat.focused_surface(), source.root_surface());
    f.manager.activation().remove_observer(handle);

    // A live epoch is insufficient if the selected window itself changed.
    struct HideBeforeGain;
    impl lawn_compositor::wm::activation::ActivationObserver for HideBeforeGain {
        fn on_window_activating(
            &self,
            tree: &mut SurfaceHierarchy,
            gaining: Option<&Window>,
            _: Option<&Window>,
        ) {
            if let Some(window) = gaining {
                window.set_hidden(tree, true);
            }
        }
        fn on_window_activated(
            &self,
            _: &mut SurfaceHierarchy,
            _: Option<&Window>,
            _: Option<&Window>,
        ) {
        }
    }
    let invalidator: Rc<dyn lawn_compositor::wm::activation::ActivationObserver> =
        Rc::new(HideBeforeGain);
    let handle = f.manager.activation().add_observer(&invalidator);
    use_token(mint());
    assert!(target.is_hidden() && !target.is_active() && source.is_active());
    assert_eq!(f.seat.focused_surface(), source.root_surface());
    f.manager.activation().remove_observer(handle);

    // If loss of the old window has already committed, a handoff in
    // its observer may clear selection but must not send a new focus.
    struct SwitchOnLoss(Rc<SessionController>);
    impl WindowObserver for SwitchOnLoss {
        fn on_window_activation_changed(&self, _: &mut SurfaceHierarchy, _: &Window, active: bool) {
            if !active {
                self.0.set_seat_active(false);
                self.0.set_seat_active(true);
            }
        }
    }
    let on_loss: Rc<dyn WindowObserver> = Rc::new(SwitchOnLoss(session.clone()));
    let on_loss_id = source.add_observer(&on_loss);
    use_token(mint());
    assert!(f.manager.activation().active_window().is_none());
    assert!(!target.is_active() && f.seat.focused_surface().is_none());
    source.remove_observer(on_loss_id);
    use_token(mint());
    assert!(target.is_active());
    go.send(None).unwrap();
    client.join().unwrap();
    f.drain();
}

mod task_wire {
    #![allow(
        dead_code,
        non_camel_case_types,
        unused_unsafe,
        unused_variables,
        non_upper_case_globals,
        non_snake_case,
        unused_imports,
        missing_docs,
        clippy::all
    )]
    use wayland_client;
    use wayland_client::protocol::*;
    use wayland_protocols::ext::foreign_toplevel_list::v1::client::*;
    pub mod __interfaces {
        use wayland_client::protocol::__interfaces::*;
        use wayland_protocols::ext::foreign_toplevel_list::v1::client::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/lawn-toplevel-task-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("protocols/lawn-toplevel-task-v1.xml");
}
mod task_layer_wire {
    #![allow(
        dead_code,
        non_camel_case_types,
        unused_unsafe,
        unused_variables,
        non_upper_case_globals,
        non_snake_case,
        unused_imports,
        missing_docs,
        clippy::all
    )]
    use wayland_client;
    use wayland_client::protocol::*;
    use wayland_protocols::xdg::shell::client::*;
    pub mod __interfaces {
        use wayland_client::protocol::__interfaces::*;
        use wayland_protocols::xdg::shell::client::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/wlr-layer-shell-unstable-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("protocols/wlr-layer-shell-unstable-v1.xml");
}
use task_layer_wire::{
    zwlr_layer_shell_v1 as task_layer_shell, zwlr_layer_surface_v1 as task_layer,
};
use task_wire::{lawn_toplevel_task_manager_v1 as task_manager, lawn_toplevel_task_v1 as task};
no_events!(task_layer_shell, ZwlrLayerShellV1);
impl Dispatch<task_layer::ZwlrLayerSurfaceV1, ()> for State {
    fn event(
        s: &mut Self,
        _: &task_layer::ZwlrLayerSurfaceV1,
        e: task_layer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let task_layer::Event::Configure {
            serial,
            width,
            height,
        } = e
        {
            s.events.push(Event::TaskLayerConfig(serial, width, height));
        }
    }
}
impl Dispatch<task_manager::LawnToplevelTaskManagerV1, ()> for State {
    fn event(
        s: &mut Self,
        _: &task_manager::LawnToplevelTaskManagerV1,
        e: task_manager::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match e {
            task_manager::Event::Available { available } => {
                s.events.push(Event::TaskAvailable(available))
            }
            task_manager::Event::RosterBegin {
                cookie,
                revision_hi,
                revision_lo,
                count,
            } => s.roster_observations.push(RosterObservation::Begin {
                cookie,
                revision: (u64::from(revision_hi) << 32) | u64::from(revision_lo),
                count,
            }),
            task_manager::Event::RosterRow {
                cookie,
                toplevel,
                task,
                identifier,
                title,
                app_id,
                flags: wayland_client::WEnum::Value(flags),
                desk,
                output,
                installed_app_id,
            } => s
                .roster_observations
                .push(RosterObservation::Row(RosterRow {
                    cookie,
                    toplevel: toplevel.id(),
                    task: task.id(),
                    identifier,
                    title,
                    app_id,
                    flags: flags.bits(),
                    desk,
                    output,
                    installed_app_id,
                })),
            task_manager::Event::RosterDone {
                cookie,
                revision_hi,
                revision_lo,
                status: wayland_client::WEnum::Value(status),
            } => s.roster_observations.push(RosterObservation::Done {
                cookie,
                revision: (u64::from(revision_hi) << 32) | u64::from(revision_lo),
                status,
            }),
            _ => panic!("unrecognized roster wire event: {e:?}"),
        }
    }
}
impl Dispatch<task::LawnToplevelTaskV1, ()> for State {
    fn event(
        s: &mut Self,
        r: &task::LawnToplevelTaskV1,
        e: task::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let id = r.id().protocol_id();
        match e {
            task::Event::State {
                flags: wayland_client::WEnum::Value(flags),
                desk,
                output,
            } => {
                s.events.push(Event::TaskState(id, flags.bits(), desk));
                s.task_observations.push(TaskObservation::State {
                    id,
                    flags: flags.bits(),
                    desk,
                    output,
                });
            }
            task::Event::Application {
                owner_hi,
                owner_lo,
                badge,
                revision,
                has_menu,
                rows,
            } => s.task_observations.push(TaskObservation::Application {
                id,
                owner: (u64::from(owner_hi) << 32) | u64::from(owner_lo),
                badge,
                revision,
                has_menu,
                rows,
            }),
            task::Event::Done => s.task_observations.push(TaskObservation::Done(id)),
            task::Event::Result {
                cookie,
                result: wayland_client::WEnum::Value(result),
            } => s.events.push(Event::TaskResult(cookie, result as u32)),
            task::Event::Closed => {
                s.events.push(Event::TaskClosed(id));
                s.task_observations.push(TaskObservation::Closed(id));
            }
            _ => {}
        }
    }
}

mod dock_preview_wire {
    #![allow(
        dead_code,
        non_camel_case_types,
        unused_unsafe,
        unused_variables,
        non_upper_case_globals,
        non_snake_case,
        unused_imports,
        missing_docs,
        clippy::all
    )]
    use wayland_client;
    use wayland_client::protocol::*;
    use wayland_protocols::ext::foreign_toplevel_list::v1::client::*;
    pub mod __interfaces {
        use wayland_client::protocol::__interfaces::*;
        use wayland_protocols::ext::foreign_toplevel_list::v1::client::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/lawn-dock-preview-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("protocols/lawn-dock-preview-v1.xml");
}
use dock_preview_wire::{
    lawn_dock_preview_manager_v1 as preview_manager, lawn_dock_preview_v1 as preview,
};
no_events!(preview_manager, LawnDockPreviewManagerV1);
impl Dispatch<preview::LawnDockPreviewV1, ()> for State {
    fn event(
        s: &mut Self,
        r: &preview::LawnDockPreviewV1,
        e: preview::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let id = r.id().protocol_id();
        match e {
            preview::Event::Image { .. } => s.events.push(Event::PreviewImage(id)),
            preview::Event::Withdrawn => s.events.push(Event::PreviewWithdrawn(id)),
            preview::Event::Closed => s.events.push(Event::PreviewClosed(id)),
            _ => {}
        }
    }
}

#[test]
fn native_dock_preview_retires_when_its_assigned_logical_output_goes_dark() {
    use lawn_compositor::{
        compositor::output::{Output, OutputView},
        session::{session_controller::SessionController, session_state::SessionState},
        wayland::protocols::{
            foreign_toplevel_list::create_foreign_toplevel_list_with_tasks,
            layer_shell::create_layer_shell_global,
        },
    };
    use std::sync::{Arc, Mutex};
    let f = Fixture::with_scene(true);
    let output = Output {
        pixel_size: Size::new(1280, 800),
        logical_extent: Size::new(1280, 800),
        refresh_milli_hz: 60000,
        ..Default::default()
    };
    let left = OutputView {
        id: "logical-preview-left".into(),
        wayland_name: output.name.clone(),
        scale: output.scale,
        bounds: Rect::new(0, 0, 1280, 800),
    };
    let right = OutputView {
        id: "logical-preview-right".into(),
        wayland_name: "preview-right".into(),
        scale: output.scale,
        bounds: Rect::new(1280, 0, 1280, 800),
    };
    f.dispatcher
        .mutate(|t| t.set_output_views(vec![left.clone(), right.clone()]))
        .unwrap();
    create_layer_shell_global(&f.server, &f.manager).unwrap();
    let outputs = f.server.with_state(|s| s.outputs.clone()).unwrap();
    outputs.create(&f.server.handle(), output, f.main.event_loop());
    let granted = Arc::new(Mutex::new(None));
    let authority = granted.clone();
    let (_, reg) = create_foreign_toplevel_list_with_tasks(
        &f.server,
        &f.manager,
        Arc::new(|_| false),
        Some(Arc::new(move |c| {
            authority.lock().unwrap().as_ref() == Some(&c.id())
        })),
    )
    .unwrap();
    let session = SessionController::new(None, None, SessionState::Active);
    session.set_seat_active(true);
    reg.observe_session(session.clone());

    let (app_tx, app_rx) = mpsc::channel();
    let (app_go, app_wait) = mpsc::channel();
    let app_peer = f.peer();
    let app = thread::spawn(move || {
        let mut c = Client::new(app_peer);
        assert!(
            c.globals
                .bind::<preview_manager::LawnDockPreviewManagerV1, _, _>(&c.q.handle(), 1..=1, ())
                .is_err()
        );
        let _app = c.map(300, 200);
        c.checkpoint(&app_tx, &app_wait);
    });
    f.recv(&app_rx);
    let target = f.only();
    f.dispatcher.mutate(|t| target.minimize(t)).unwrap();
    assert_eq!(target.state_type(), WindowStateType::Minimized);
    assert!(left.bounds.intersects(target.bounds()));

    let (s, peer) = UnixStream::pair().unwrap();
    let native = f.server.insert_client(s).unwrap();
    *granted.lock().unwrap() = Some(native.id());
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let layers: task_layer_shell::ZwlrLayerShellV1 =
            c.globals.bind(&c.q.handle(), 1..=1, ()).unwrap();
        let output: wl_output::WlOutput = c.globals.bind(&c.q.handle(), 4..=4, ()).unwrap();
        let surface = c.co.create_surface(&c.q.handle(), ());
        let layer = layers.get_layer_surface(
            &surface,
            Some(&output),
            task_layer_shell::Layer::Top,
            "preview-test-dock".into(),
            &c.q.handle(),
            (),
        );
        layer.set_size(0, 32);
        layer.set_anchor(
            task_layer::Anchor::Top | task_layer::Anchor::Left | task_layer::Anchor::Right,
        );
        surface.commit();
        c.sync();
        let (serial, width, height) = c
            .state
            .events
            .iter()
            .rev()
            .find_map(|e| match e {
                Event::TaskLayerConfig(serial, width, height) => Some((*serial, *width, *height)),
                _ => None,
            })
            .unwrap();
        layer.ack_configure(serial);
        let pixels = c.buffer(width as i32, height as i32);
        surface.attach(Some(&pixels), 0, 0);
        surface.commit();
        let manager: task_manager::LawnToplevelTaskManagerV1 =
            c.globals.bind(&c.q.handle(), 1..=1, ()).unwrap();
        let previews: preview_manager::LawnDockPreviewManagerV1 =
            c.globals.bind(&c.q.handle(), 1..=1, ()).unwrap();
        let list: toplevel_list::ExtForeignToplevelListV1 =
            c.globals.bind(&c.q.handle(), 1..=1, ()).unwrap();
        c.sync();
        assert_eq!(c.state.foreign_handles.len(), 1);
        let handle = c.state.foreign_handles[0].clone();
        let task = manager.get_task(&handle, &c.q.handle(), ());
        c.sync();
        assert!(c.state.events.iter().any(|e| matches!(e, Event::TaskState(id, flags, _) if *id == task.id().protocol_id() && flags & 2 != 0)));

        let first = previews.show(&handle, &surface, &c.q.handle(), ());
        let first_id = first.id().protocol_id();
        c.sync(); // initial lit slot installed without fake bitmap
        assert!(!c.state.events.contains(&Event::PreviewClosed(first_id)));
        tx.send(()).unwrap();
        permit.recv().unwrap();
        c.sync(); // unrelated head went dark
        assert!(!c.state.events.contains(&Event::PreviewClosed(first_id)));
        tx.send(()).unwrap();
        permit.recv().unwrap();
        c.sync(); // assigned head now dark, other head lit
        assert_eq!(
            c.state
                .events
                .iter()
                .filter(|e| **e == Event::PreviewClosed(first_id))
                .count(),
            1
        );
        let dark = previews.show(&handle, &surface, &c.q.handle(), ());
        c.sync();
        assert!(
            c.state
                .events
                .contains(&Event::PreviewClosed(dark.id().protocol_id())),
            "new request for an unlit assigned output must be closed"
        );
        tx.send(()).unwrap();
        permit.recv().unwrap(); // assigned head relit
        let fresh = previews.show(&handle, &surface, &c.q.handle(), ());
        let fresh_id = fresh.id().protocol_id();
        c.sync();
        assert!(!c.state.events.contains(&Event::PreviewClosed(fresh_id)));
        assert_eq!(
            c.state
                .events
                .iter()
                .filter(|e| **e == Event::PreviewClosed(first_id))
                .count(),
            1
        );
        tx.send(()).unwrap();
        permit.recv().unwrap();
        c.sync(); // actual secure session sleep closes fresh slot too
        assert!(c.state.events.contains(&Event::PreviewClosed(fresh_id)));
        // No renderer/snapshot is fabricated in this wire-lifetime test.
        assert!(
            !c.state
                .events
                .iter()
                .any(|e| matches!(e, Event::PreviewImage(_)))
        );
        first.destroy();
        dark.destroy();
        fresh.destroy();
        task.destroy();
        handle.destroy();
        list.destroy();
        manager.destroy();
        previews.destroy();
        c.sync();
        tx.send(()).unwrap();
    });
    f.recv(&rx);
    // Only the exact logical id, distinct from its Wayland name, controls
    // the slot; toggling power changes neither topology nor window bounds.
    f.dispatcher
        .mutate(|t| t.set_unlit_views(vec![right.id.clone()]))
        .unwrap();
    go.send(()).unwrap();
    f.recv(&rx);
    f.dispatcher
        .mutate(|t| t.set_unlit_views(vec![left.id.clone()]))
        .unwrap();
    go.send(()).unwrap();
    f.recv(&rx);
    f.dispatcher
        .mutate(|t| t.set_unlit_views(vec![right.id]))
        .unwrap();
    go.send(()).unwrap();
    f.recv(&rx);
    session.set_sleeping(true);
    go.send(()).unwrap();
    f.recv(&rx);
    app_go.send(()).unwrap();
    f.drain();
    app.join().unwrap();
    client.join().unwrap();
    reg.shutdown();
}

#[test]
fn native_dock_roster_v2_has_per_handle_batches_not_a_roster_revision() {
    use lawn_compositor::{
        compositor::{output::OutputView, output_scale::OutputScale},
        session::{session_controller::SessionController, session_state::SessionState},
        wayland::protocols::foreign_toplevel_list::create_foreign_toplevel_list_with_tasks,
    };
    use std::sync::{Arc, Mutex};
    const APP: &str = "org.example.Roster";
    const APP_RENAMED: &str = "org.example.Roster.Renamed";
    const A: &str = "Roster A";
    const B: &str = "Roster B";
    const A_RENAMED: &str = "Roster A renamed";
    const OUTPUT: &str = "roster-wire-output";

    let f = Fixture::with_scene(true);
    f.dispatcher
        .mutate(|t| {
            t.set_output_views(vec![OutputView {
                id: "roster-logical-id".into(),
                wayland_name: OUTPUT.into(),
                bounds: Rect::new(0, 0, 1280, 800),
                scale: OutputScale::from_numerator(120).unwrap(),
            }]);
        })
        .unwrap();
    // Two ordinary Wayland windows on one actual application connection.
    // Their declared app IDs coincide, but their foreign handles do not.
    let (app_tx, app_rx) = mpsc::channel();
    let (app_go, app_wait) = mpsc::channel();
    let app_peer = f.peer();
    let app = thread::spawn(move || {
        let mut c = Client::new(app_peer);
        let b = c.map(200, 150);
        b.t.set_title(B.into());
        b.t.set_app_id(APP.into());
        let a = c.map(300, 200);
        a.t.set_title(A.into());
        a.t.set_app_id(APP.into());
        c.checkpoint(&app_tx, &app_wait);
        // Metadata change through the actual protocol, not a task action.
        a.t.set_title(A_RENAMED.into());
        a.t.set_app_id(APP_RENAMED.into());
        c.checkpoint(&app_tx, &app_wait);
        b.t.destroy();
        b.x.destroy();
        b.surface.destroy();
        c.checkpoint(&app_tx, &app_wait);
        a.t.destroy();
        a.x.destroy();
        a.surface.destroy();
        c.checkpoint(&app_tx, &app_wait);
    });
    f.recv(&app_rx);
    let windows = f.manager.windows();
    assert_eq!(windows.len(), 2);
    let a = windows.iter().find(|w| w.title() == A).unwrap().clone();
    let b = windows.iter().find(|w| w.title() == B).unwrap().clone();
    assert_eq!(a.application_id(), APP);
    assert_eq!(b.application_id(), APP);
    assert_ne!(a.id(), b.id());
    assert!(
        !b.is_active(),
        "choose the inactive window for the state control"
    );
    let desk_a = f.manager.desks().desk_of(&a).map_or(0, |d| d.id());
    let desk_b = f.manager.desks().desk_of(&b).map_or(0, |d| d.id());

    // Existing authorized observer fixture; no mapped Dock layer, input,
    // task actions, or changes to authorization are involved.
    let (s, peer) = UnixStream::pair().unwrap();
    let native = f.server.insert_client(s).unwrap();
    let granted = Arc::new(Mutex::new(native.id()));
    let (_, reg) = create_foreign_toplevel_list_with_tasks(
        &f.server,
        &f.manager,
        Arc::new(|_| false),
        Some(Arc::new(move |c| *granted.lock().unwrap() == c.id())),
    )
    .unwrap();
    let session = SessionController::new(None, None, SessionState::Active);
    session.set_seat_active(true);
    reg.observe_session(session.clone());

    fn foreign_events(events: &[Event]) -> Vec<Event> {
        events
            .iter()
            .filter(|e| {
                matches!(
                    e,
                    Event::ForeignListed(_)
                        | Event::ForeignIdentifier(_, _)
                        | Event::ForeignTitle(_, _)
                        | Event::ForeignApp(_, _)
                        | Event::ForeignDone(_)
                        | Event::ForeignClosed(_)
                        | Event::ForeignFinished
                )
            })
            .cloned()
            .collect()
    }
    fn initial_foreign(
        c: &Client,
        title: &str,
    ) -> (toplevel_handle::ExtForeignToplevelHandleV1, String) {
        let id = c
            .state
            .events
            .iter()
            .find_map(|e| match e {
                Event::ForeignTitle(id, name) if name == title => Some(*id),
                _ => None,
            })
            .unwrap();
        let handle = c
            .state
            .foreign_handles
            .iter()
            .find(|h| h.id().protocol_id() == id)
            .unwrap()
            .clone();
        let events: Vec<_> = foreign_events(&c.state.events)
            .into_iter()
            .filter(|e| match e {
                Event::ForeignListed(i)
                | Event::ForeignIdentifier(i, _)
                | Event::ForeignTitle(i, _)
                | Event::ForeignApp(i, _)
                | Event::ForeignDone(i)
                | Event::ForeignClosed(i) => *i == id,
                Event::ForeignFinished => false,
                _ => unreachable!(),
            })
            .collect();
        let [
            Event::ForeignListed(_),
            Event::ForeignIdentifier(_, identifier),
            Event::ForeignTitle(_, seen_title),
            Event::ForeignApp(_, app),
            Event::ForeignDone(_),
        ] = events.as_slice()
        else {
            panic!("initial per-handle batch: {events:?}");
        };
        assert!(!identifier.is_empty());
        assert_eq!(seen_title, title);
        assert_eq!(app, APP);
        (handle, identifier.clone())
    }
    fn initial_task(events: &[TaskObservation], id: u32, desk: u32) -> (u64, u32) {
        let [
            TaskObservation::Application {
                id: app_id,
                owner,
                badge,
                revision,
                has_menu,
                rows,
            },
            TaskObservation::State {
                id: state_id,
                flags,
                desk: seen_desk,
                output,
            },
            TaskObservation::Done(done_id),
        ] = events
        else {
            panic!("initial per-task events: {events:?}");
        };
        assert_eq!((*app_id, *state_id, *done_id), (id, id, id));
        assert_ne!(*owner, 0);
        assert_eq!((*badge, *revision, *has_menu), (0, 1, 0));
        assert!(rows.is_empty());
        assert_eq!(*seen_desk, desk);
        assert_eq!(output, OUTPUT);
        assert_eq!(*flags & 2, 0);
        (*owner, *flags)
    }
    fn closures(events: &[Event]) -> Vec<Event> {
        events
            .iter()
            .filter(|e| {
                matches!(
                    e,
                    Event::TaskClosed(_) | Event::ForeignClosed(_) | Event::ForeignFinished
                )
            })
            .cloned()
            .collect()
    }
    fn retired_task(events: &[TaskObservation], id: u32) {
        let (last, preceding) = events.split_last().expect("task closure");
        // WM teardown may change the retiring window's active/desk state
        // before it closes. Those are still per-task State/Done pairs;
        // no observation of that task is valid after Closed.
        assert_eq!(last, &TaskObservation::Closed(id));
        assert_eq!(preceding.len() % 2, 0);
        for pair in preceding.chunks_exact(2) {
            assert!(
                matches!(pair,
                    [TaskObservation::State { id: state_id, .. }, TaskObservation::Done(done_id)]
                    if *state_id == id && *done_id == id
                ),
                "pre-close state pair: {pair:?}"
            );
        }
    }
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let observer = thread::spawn(move || {
        let mut c = Client::new(peer);
        let manager: task_manager::LawnToplevelTaskManagerV1 =
            c.globals.bind(&c.q.handle(), 2..=2, ()).unwrap();
        let list: toplevel_list::ExtForeignToplevelListV1 =
            c.globals.bind(&c.q.handle(), 1..=1, ()).unwrap();
        c.sync();
        assert!(c.state.events.contains(&Event::TaskAvailable(1)));
        assert_eq!(c.state.foreign_handles.len(), 2);
        assert!(c.state.task_observations.is_empty());
        assert!(closures(&c.state.events).is_empty());
        let (a, identifier_a) = initial_foreign(&c, A);
        let (b, identifier_b) = initial_foreign(&c, B);
        let (aid, bid) = (a.id().protocol_id(), b.id().protocol_id());
        assert_ne!(aid, bid);
        assert_ne!(identifier_a, identifier_b);

        // A wl_display roundtrip is a delivery barrier. It does not turn
        // two foreign Done events into a complete, atomic task roster.
        let ta = manager.get_task(&a, &c.q.handle(), ());
        assert_eq!(manager.version(), 2);
        assert_eq!(ta.version(), 2);
        let taid = ta.id().protocol_id();
        c.sync();
        let (owner_a, _) = initial_task(&c.state.task_observations, taid, desk_a);
        assert_eq!(
            c.state.foreign_handles.len(),
            2,
            "B is listed but still unextended"
        );
        assert!(closures(&c.state.events).is_empty());
        let before_b = c.state.task_observations.len();
        let tb = manager.get_task(&b, &c.q.handle(), ());
        let tbid = tb.id().protocol_id();
        assert_ne!(taid, tbid);
        c.sync();
        let (owner_b, b_flags) = initial_task(&c.state.task_observations[before_b..], tbid, desk_b);
        assert_eq!(
            owner_a, owner_b,
            "same recipient, not a unique window or installed-app identity"
        );
        assert_eq!(b_flags & 1, 0);
        assert!(closures(&c.state.events).is_empty());

        let mut foreign = c.state.events.len();
        let mut tasks = c.state.task_observations.len();
        c.checkpoint(&tx, &permit); // app peer renames A
        c.sync();
        assert_eq!(
            foreign_events(&c.state.events[foreign..]),
            [
                Event::ForeignTitle(aid, A_RENAMED.into()),
                Event::ForeignDone(aid),
                Event::ForeignApp(aid, APP_RENAMED.into()),
                Event::ForeignDone(aid),
            ]
        );
        assert_eq!(
            c.state.task_observations.len(),
            tasks,
            "metadata rename did not emit a task-wide state/revision batch"
        );
        assert_eq!(c.state.foreign_handles.len(), 2);

        foreign = c.state.events.len();
        tasks = c.state.task_observations.len();
        c.checkpoint(&tx, &permit); // actual WM minimizes inactive B
        c.sync();
        assert!(foreign_events(&c.state.events[foreign..]).is_empty());
        let changed = &c.state.task_observations[tasks..];
        assert!(!changed.is_empty());
        assert_eq!(changed.len() % 2, 0);
        let mut last_flags = b_flags;
        for pair in changed.chunks_exact(2) {
            let [
                TaskObservation::State {
                    id,
                    flags,
                    desk,
                    output,
                },
                TaskObservation::Done(done),
            ] = pair
            else {
                panic!("per-task state/done pair: {pair:?}");
            };
            assert_eq!((*id, *done, *desk), (tbid, tbid, desk_b));
            assert_eq!(output, OUTPUT);
            last_flags = *flags;
        }
        assert_ne!(last_flags & 2, 0, "B's minimized state must be visible");

        foreign = c.state.events.len();
        tasks = c.state.task_observations.len();
        c.checkpoint(&tx, &permit); // app peer destroys B
        c.sync();
        assert_eq!(
            closures(&c.state.events[foreign..]),
            [Event::TaskClosed(tbid), Event::ForeignClosed(bid)]
        );
        assert_eq!(
            foreign_events(&c.state.events[foreign..]),
            [Event::ForeignClosed(bid)]
        );
        retired_task(&c.state.task_observations[tasks..], tbid);

        foreign = c.state.events.len();
        tasks = c.state.task_observations.len();
        c.checkpoint(&tx, &permit); // app peer destroys A
        c.sync();
        assert_eq!(
            closures(&c.state.events[foreign..]),
            [Event::TaskClosed(taid), Event::ForeignClosed(aid)]
        );
        assert_eq!(
            foreign_events(&c.state.events[foreign..]),
            [Event::ForeignClosed(aid)]
        );
        retired_task(&c.state.task_observations[tasks..], taid);
        assert!(
            !c.state.events.contains(&Event::ForeignFinished),
            "empty roster is not list termination"
        );
        assert_eq!(
            c.state.foreign_handles.len(),
            2,
            "closed handles remain client objects until destroyed"
        );
        c.checkpoint(&tx, &permit);

        // Positive control: Finished denotes stopping the list, not a
        // revision/event announcing that every existing task was extended.
        foreign = c.state.events.len();
        tasks = c.state.task_observations.len();
        list.stop();
        c.sync();
        assert_eq!(
            foreign_events(&c.state.events[foreign..]),
            [Event::ForeignFinished]
        );
        assert_eq!(c.state.task_observations.len(), tasks);
        ta.destroy();
        tb.destroy();
        a.destroy();
        b.destroy();
        list.destroy();
        manager.destroy();
        c.sync();
        assert!(c.state.roster_observations.is_empty());
        tx.send(()).unwrap();
    });
    f.recv(&rx);
    app_go.send(()).unwrap();
    f.recv(&app_rx);
    assert_eq!(a.title(), A_RENAMED);
    assert_eq!(a.application_id(), APP_RENAMED);
    assert_eq!(b.application_id(), APP);
    go.send(()).unwrap();
    f.recv(&rx);
    f.dispatcher.mutate(|t| b.minimize(t)).unwrap();
    assert_eq!(b.state_type(), WindowStateType::Minimized);
    go.send(()).unwrap();
    f.recv(&rx);
    app_go.send(()).unwrap();
    f.recv(&app_rx);
    assert_eq!(f.manager.windows().len(), 1);
    assert_eq!(f.only().id(), a.id());
    go.send(()).unwrap();
    f.recv(&rx);
    app_go.send(()).unwrap();
    f.recv(&app_rx);
    assert!(f.manager.windows().is_empty());
    go.send(()).unwrap();
    f.recv(&rx);
    go.send(()).unwrap();
    f.recv(&rx);
    app_go.send(()).unwrap();
    f.drain();
    app.join().unwrap();
    observer.join().unwrap();
    reg.shutdown();
}

#[path = "fixtures/xdg_roster_v3.rs"]
mod roster_v3;

#[test]
fn native_dock_v2_transient_reparent_between_inactive_desks_reports_new_desk() {
    use lawn_compositor::{
        session::{session_controller::SessionController, session_state::SessionState},
        wayland::protocols::foreign_toplevel_list::create_foreign_toplevel_list_with_tasks,
        wm::desks::DesksCreationRemovalSource,
    };
    use std::sync::{Arc, Mutex};
    const P1: &str = "inactive parent one";
    const P2: &str = "inactive parent two";
    const P3: &str = "inactive same-desk parent";
    const C: &str = "inactive transient child";
    const G: &str = "inactive transient descendant";
    let f = Fixture::with_scene(true);
    let (app_tx, app_rx) = mpsc::channel();
    let (app_go, app_wait) = mpsc::channel();
    let app_peer = f.peer();
    let app = thread::spawn(move || {
        let mut c = Client::new(app_peer);
        let p1 = c.map(300, 200);
        p1.t.set_title(P1.into());
        let p2 = c.map(300, 200);
        p2.t.set_title(P2.into());
        let p3 = c.map(300, 200);
        p3.t.set_title(P3.into());
        let child = c.top();
        child.t.set_title(C.into());
        child.t.set_parent(Some(&p1.t));
        child.surface.commit();
        c.sync();
        c.ack_attach(&child.surface, &child.x, 150, 100);
        let grandchild = c.top();
        grandchild.t.set_title(G.into());
        grandchild.t.set_parent(Some(&child.t));
        grandchild.surface.commit();
        c.sync();
        c.ack_attach(&grandchild.surface, &grandchild.x, 100, 80);
        c.checkpoint(&app_tx, &app_wait);
        // XDG parent change is the only mutation in the measured interval.
        // Both parents and their ordinary child remain mapped and hidden.
        child.t.set_parent(Some(&p2.t));
        c.checkpoint(&app_tx, &app_wait);
        // A second real reparent within the same desk must not publish
        // redundant task state for either descendant.
        child.t.set_parent(Some(&p3.t));
        c.checkpoint(&app_tx, &app_wait);
    });
    f.recv(&app_rx);
    let windows = f.manager.windows();
    assert_eq!(windows.len(), 5);
    let window = |title| windows.iter().find(|w| w.title() == title).unwrap().clone();
    let (p1, p2, p3, child, grandchild) =
        (window(P1), window(P2), window(P3), window(C), window(G));
    assert_eq!(grandchild.transient_parent().unwrap().id(), child.id());
    assert_eq!(child.transient_parent().unwrap().id(), p1.id());
    let desks = f.manager.desks();
    let d1 = desks
        .new_desk(DesksCreationRemovalSource::Api, "inactive one")
        .unwrap();
    let d2 = desks
        .new_desk(DesksCreationRemovalSource::Api, "inactive two")
        .unwrap();
    let d3 = desks
        .new_desk(DesksCreationRemovalSource::Api, "inactive control")
        .unwrap();
    f.dispatcher
        .mutate(|t| {
            assert!(desks.move_window_from_active_desk_to(t, &p1, &d1));
            assert!(desks.move_window_from_active_desk_to(t, &p2, &d2));
            assert!(desks.move_window_from_active_desk_to(t, &p3, &d2));
            assert!(!grandchild.skip_taskbar(t));
            assert!(!child.skip_taskbar(t));
        })
        .unwrap();
    assert!(p1.is_desk_hidden() && p2.is_desk_hidden() && p3.is_desk_hidden());
    let assert_subtree_desk = |desk| {
        assert_eq!(grandchild.transient_parent().unwrap().id(), child.id());
        for w in [&child, &grandchild] {
            assert!(w.is_desk_hidden() && !w.is_active());
            assert_eq!(desks.desk_of(w).unwrap().id(), desk);
        }
    };
    assert_subtree_desk(d1.id());
    let (first_desk, second_desk, control_desk) = (d1.id(), d2.id(), d3.id());
    assert_ne!(first_desk, second_desk);

    // Existing fixture grants the observer the same v2 read access as the
    // ordinary Dock tests. No input, task action or grant changes.
    let (s, peer) = UnixStream::pair().unwrap();
    let native = f.server.insert_client(s).unwrap();
    let granted = Arc::new(Mutex::new(native.id()));
    let (_, reg) = create_foreign_toplevel_list_with_tasks(
        &f.server,
        &f.manager,
        Arc::new(|_| false),
        Some(Arc::new(move |c| *granted.lock().unwrap() == c.id())),
    )
    .unwrap();
    let session = SessionController::new(None, None, SessionState::Active);
    session.set_seat_active(true);
    reg.observe_session(session.clone());
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let (outcome, results) = mpsc::channel();
    let observer = thread::spawn(move || {
        let mut c = Client::new(peer);
        let manager: task_manager::LawnToplevelTaskManagerV1 =
            c.globals.bind(&c.q.handle(), 2..=2, ()).unwrap();
        let list: toplevel_list::ExtForeignToplevelListV1 =
            c.globals.bind(&c.q.handle(), 1..=1, ()).unwrap();
        c.sync();
        assert!(c.state.events.contains(&Event::TaskAvailable(1)));
        assert_eq!(c.state.foreign_handles.len(), 5);
        let handle_by_title = |title| {
            c.state
                .events
                .iter()
                .find_map(|event| match event {
                    Event::ForeignTitle(id, seen_title) if seen_title == title => Some(*id),
                    _ => None,
                })
                .unwrap()
        };
        let subtree_handles = [handle_by_title(C), handle_by_title(G)];
        assert_ne!(subtree_handles[0], subtree_handles[1]);
        let handles = c.state.foreign_handles.clone();
        let mut subtree_tasks = Vec::new();
        let tasks: Vec<_> = handles
            .iter()
            .map(|handle| {
                let task = manager.get_task(handle, &c.q.handle(), ());
                if subtree_handles.contains(&handle.id().protocol_id()) {
                    subtree_tasks.push(task.id().protocol_id());
                }
                task
            })
            .collect();
        assert_eq!(subtree_tasks.len(), 2);
        c.sync();
        let initial_states: Vec<_> = subtree_tasks
            .iter()
            .map(|task_id| {
                let (flags, output) = c
                    .state
                    .task_observations
                    .iter()
                    .find_map(|event| match event {
                        TaskObservation::State {
                            id,
                            flags,
                            desk,
                            output,
                        } if id == task_id => {
                            assert_eq!(*desk, first_desk);
                            Some((*flags, output.clone()))
                        }
                        _ => None,
                    })
                    .expect("initial transient task state");
                assert_eq!(flags & 1, 0);
                assert_ne!(flags & 8, 0);
                (*task_id, flags, output)
            })
            .collect();
        let state_pairs = |events: &[TaskObservation], desk: u32| {
            initial_states.iter().all(|(task_id, flags, output)| {
                events.windows(2).any(|pair| matches!(pair,
                    [TaskObservation::State { id, flags: seen_flags, desk: seen_desk, output: seen_output }, TaskObservation::Done(done)]
                    if id == task_id && done == task_id && *seen_desk == desk && seen_flags == flags && seen_output == output
                ))
            })
        };
        let mut start = c.state.task_observations.len();
        c.checkpoint(&tx, &permit);
        c.sync();
        let reparent = c.state.task_observations[start..].to_vec();
        start = c.state.task_observations.len();
        c.checkpoint(&tx, &permit);
        c.sync();
        let same_desk = c.state.task_observations[start..].to_vec();
        start = c.state.task_observations.len();
        c.checkpoint(&tx, &permit);
        // Positive control: moving the current parent root to a third
        // inactive desk already refreshes the transient family's task state.
        c.sync();
        assert!(
            state_pairs(&c.state.task_observations[start..], control_desk),
            "ordinary desk relocation must publish the transient subtree's new desk: {:?}",
            &c.state.task_observations[start..]
        );
        assert_eq!(c.state.foreign_handles.len(), 5);
        assert!(!c.state.events.iter().any(|e| matches!(
            e,
            Event::TaskClosed(_) | Event::ForeignClosed(_) | Event::ForeignFinished
        )));
        let notified = state_pairs(&reparent, second_desk);
        let redundant = same_desk.iter().any(|event| match event {
            TaskObservation::State { id, .. } | TaskObservation::Done(id) => {
                subtree_tasks.contains(id)
            }
            _ => false,
        });
        for task in tasks {
            task.destroy();
        }
        for handle in handles {
            handle.destroy();
        }
        list.destroy();
        manager.destroy();
        c.sync();
        outcome
            .send((notified, reparent, redundant, same_desk))
            .unwrap();
    });
    f.recv(&rx);
    app_go.send(()).unwrap();
    f.recv(&app_rx);
    assert_eq!(child.transient_parent().unwrap().id(), p2.id());
    assert_subtree_desk(second_desk);
    go.send(()).unwrap();
    f.recv(&rx);
    app_go.send(()).unwrap();
    f.recv(&app_rx);
    assert_eq!(child.transient_parent().unwrap().id(), p3.id());
    assert_subtree_desk(second_desk);
    go.send(()).unwrap();
    f.recv(&rx);
    f.dispatcher
        .mutate(|t| desks.send_to_desk_at_index(t, &p3, desks.desk_index(&d3)))
        .unwrap();
    assert_subtree_desk(control_desk);
    go.send(()).unwrap();
    let (notified, observed, redundant, same_desk) = f.recv(&results);
    app_go.send(()).unwrap();
    f.drain();
    app.join().unwrap();
    observer.join().unwrap();
    reg.shutdown();
    assert!(
        notified,
        "wire observer missed a current desk change for the live hidden transient subtree: {first_desk} -> {second_desk}, events={observed:?}"
    );
    assert!(
        !redundant,
        "same-desk reparent must not repeat task state: {same_desk:?}"
    );
}

#[test]
fn native_dock_tasks_use_existing_handles_and_retire_on_sleep_or_protection() {
    use lawn_compositor::{
        compositor::output::Output,
        session::{session_controller::SessionController, session_state::SessionState},
        wayland::protocols::{
            foreign_toplevel_list::create_foreign_toplevel_list_with_tasks,
            layer_shell::create_layer_shell_global,
        },
        wm::types::WindowRole,
    };
    use std::sync::{Arc, Mutex};
    let f = Fixture::with_scene(true);
    create_layer_shell_global(&f.server, &f.manager).unwrap();
    let outputs = f.server.with_state(|s| s.outputs.clone()).unwrap();
    let _output = outputs.create(
        &f.server.handle(),
        Output {
            pixel_size: Size::new(1280, 800),
            logical_extent: Size::new(1280, 800),
            refresh_milli_hz: 60000,
            ..Default::default()
        },
        f.main.event_loop(),
    );
    let granted = Arc::new(Mutex::new(None));
    let authority = granted.clone();
    let (_, reg) = create_foreign_toplevel_list_with_tasks(
        &f.server,
        &f.manager,
        Arc::new(|_| false),
        Some(Arc::new(move |c| {
            authority.lock().unwrap().as_ref() == Some(&c.id())
        })),
    )
    .unwrap();
    let session = SessionController::new(None, None, SessionState::Active);
    session.set_seat_active(true);
    reg.observe_session(session.clone());

    // Same process, same UID, ordinary freshly inserted connection: no task
    // authority and no foreign inventory merely because a Dock exists.
    let (app_tx, app_rx) = mpsc::channel();
    let (app_go, app_wait) = mpsc::channel();
    let app_peer = f.peer();
    let app = thread::spawn(move || {
        let mut c = Client::new(app_peer);
        assert!(
            c.globals
                .bind::<task_manager::LawnToplevelTaskManagerV1, _, _>(&c.q.handle(), 1..=1, ())
                .is_err()
        );
        assert!(
            c.globals
                .bind::<toplevel_list::ExtForeignToplevelListV1, _, _>(&c.q.handle(), 1..=1, ())
                .is_err()
        );
        let _a = c.map(300, 200);
        let _b = c.map(200, 150);
        c.checkpoint(&app_tx, &app_wait);
    });
    f.recv(&app_rx);
    let initial = f.manager.windows();
    let target = initial[0].clone();
    f.dispatcher
        .mutate(|t| initial[1].set_protected_from_control_in_tree(t, true))
        .unwrap();

    let (s, peer) = UnixStream::pair().unwrap();
    let native = f.server.insert_client(s).unwrap();
    *granted.lock().unwrap() = Some(native.id());
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let _pointer = c.seat.get_pointer(&c.q.handle(), ());
        let layer_shell: task_layer_shell::ZwlrLayerShellV1 =
            c.globals.bind(&c.q.handle(), 1..=1, ()).unwrap();
        let output: wl_output::WlOutput = c.globals.bind(&c.q.handle(), 4..=4, ()).unwrap();
        let surface = c.co.create_surface(&c.q.handle(), ());
        let layer = layer_shell.get_layer_surface(
            &surface,
            Some(&output),
            task_layer_shell::Layer::Top,
            "arbitrary-test-namespace".into(),
            &c.q.handle(),
            (),
        );
        layer.set_size(0, 32);
        layer.set_anchor(
            task_layer::Anchor::Top | task_layer::Anchor::Left | task_layer::Anchor::Right,
        );
        surface.commit();
        c.sync();
        let (serial, width, height) = c
            .state
            .events
            .iter()
            .rev()
            .find_map(|e| match e {
                Event::TaskLayerConfig(serial, width, height) => Some((*serial, *width, *height)),
                _ => None,
            })
            .unwrap();
        assert_eq!((width, height), (1280, 32));
        layer.ack_configure(serial);
        let pixels = c.buffer(width as i32, height as i32);
        surface.attach(Some(&pixels), 0, 0);
        surface.commit();
        let manager: task_manager::LawnToplevelTaskManagerV1 =
            c.globals.bind(&c.q.handle(), 1..=1, ()).unwrap();
        let list: toplevel_list::ExtForeignToplevelListV1 =
            c.globals.bind(&c.q.handle(), 1..=1, ()).unwrap();
        c.sync();
        assert!(c.state.events.contains(&Event::TaskAvailable(1)));
        assert_eq!(c.state.foreign_handles.len(), 1);
        let handle = c.state.foreign_handles[0].clone();
        let task = manager.get_task(&handle, &c.q.handle(), ());
        assert_eq!(manager.version(), 1);
        assert_eq!(task.version(), 1);
        let tid = task.id().protocol_id();
        task.close(123456, 1);
        c.sync();
        assert!(
            c.state
                .events
                .iter()
                .any(|e| matches!(e,Event::TaskState(id,_,_) if *id==tid))
        );
        assert!(c.state.events.contains(&Event::TaskResult(1, 1)));
        tx.send(handle.id().protocol_id()).unwrap();
        permit.recv().unwrap();
        c.sync();
        let serial = c.press_serial();
        task.minimize(serial, 2);
        task.restore(serial, 3); // serial is one-use
        c.sync();
        assert!(c.state.events.contains(&Event::TaskResult(2, 0)));
        assert!(c.state.events.contains(&Event::TaskResult(3, 1)));
        tx.send(0).unwrap();
        permit.recv().unwrap();
        c.sync();
        let next = c.press_serial();
        assert_ne!(serial, next);
        task.activate(next, 4); // restores a minimized target before activating
        c.sync();
        assert!(c.state.events.contains(&Event::TaskResult(4, 0)));
        tx.send(0).unwrap();
        permit.recv().unwrap();
        c.sync();
        assert!(c.state.events.contains(&Event::TaskAvailable(0)));
        assert!(c.state.events.contains(&Event::TaskClosed(tid)));
        assert!(c.state.events.contains(&Event::ForeignFinished));
        assert!(
            c.state
                .events
                .contains(&Event::ForeignClosed(handle.id().protocol_id()))
        );
        tx.send(0).unwrap();
        permit.recv().unwrap();
        c.sync();
        let fresh_list: toplevel_list::ExtForeignToplevelListV1 =
            c.globals.bind(&c.q.handle(), 1..=1, ()).unwrap();
        c.sync();
        assert_eq!(c.state.foreign_handles.len(), 2);
        let fresh = c.state.foreign_handles[1].clone();
        let fresh_task = manager.get_task(&fresh, &c.q.handle(), ());
        fresh_task.minimize(next, 5); // previous secure epoch invalid
        c.sync();
        assert!(c.state.events.contains(&Event::TaskResult(5, 1)));
        tx.send(0).unwrap();
        permit.recv().unwrap();
        c.sync();
        assert!(
            c.state
                .events
                .contains(&Event::TaskClosed(fresh_task.id().protocol_id()))
        );
        assert!(
            c.state
                .events
                .contains(&Event::ForeignClosed(fresh.id().protocol_id()))
        );
        assert_eq!(
            c.state.foreign_handles.len(),
            2,
            "neither a new protected child nor its already-listed parent is eligible"
        );
        tx.send(0).unwrap();
        permit.recv().unwrap();
        c.sync();
        assert_eq!(c.state.foreign_handles.len(), 3);
        let recovered = c.state.foreign_handles[2].clone();
        assert_ne!(recovered.id(), fresh.id());
        let recovered_task = manager.get_task(&recovered, &c.q.handle(), ());
        let recovered_id = recovered_task.id().protocol_id();
        c.sync();
        assert!(
            c.state
                .events
                .iter()
                .any(|e| { matches!(e, Event::TaskState(id, _, _) if *id == recovered_id) })
        );
        // The new task cannot revive its retired predecessor.
        fresh_task.minimize(next, 6);
        c.sync();
        assert!(
            !c.state
                .events
                .iter()
                .any(|e| matches!(e, Event::TaskResult(6, _)))
        );
        tx.send(0).unwrap();
        permit.recv().unwrap();
        c.sync();
        assert!(c.state.events.contains(&Event::TaskClosed(recovered_id)));
        assert!(
            c.state
                .events
                .contains(&Event::ForeignClosed(recovered.id().protocol_id()))
        );
        recovered_task.destroy();
        recovered.destroy();
        fresh_task.destroy();
        fresh.destroy();
        fresh_list.destroy();
        task.destroy();
        handle.destroy();
        list.destroy();
        manager.destroy();
        c.sync();
        assert!(c.state.roster_observations.is_empty());
        tx.send(0).unwrap();
    });
    let handle_id = f.recv(&rx);
    let resource=native.object_from_protocol_id::<wayland_protocols::ext::foreign_toplevel_list::v1::server::ext_foreign_toplevel_handle_v1::ExtForeignToplevelHandleV1>(&f.server.handle(),handle_id).unwrap();
    assert!(
        reg.source_for(&resource).is_none(),
        "task-only handle must never authorize capture"
    );
    assert!(
        f.manager
            .windows()
            .iter()
            .any(|w| w.role() == WindowRole::Layer)
    );
    let click = |time| {
        f.dispatcher
            .mutate(|t| {
                f.seat
                    .on_pointer_motion(t, time, PointF::new(20., 10.), None);
                f.seat
                    .on_pointer_button(t, time + 1000, PointF::new(20., 10.), ev::BTN_LEFT, true);
                f.seat.on_pointer_button(
                    t,
                    time + 2000,
                    PointF::new(20., 10.),
                    ev::BTN_LEFT,
                    false,
                );
            })
            .unwrap()
    };
    click(100000);
    go.send(()).unwrap();
    f.recv(&rx);
    assert_eq!(target.state_type(), WindowStateType::Minimized);
    click(200000);
    go.send(()).unwrap();
    f.recv(&rx);
    assert_ne!(target.state_type(), WindowStateType::Minimized);
    session.set_sleeping(true);
    go.send(()).unwrap();
    f.recv(&rx);
    session.set_sleeping(false);
    go.send(()).unwrap();
    f.recv(&rx);
    // Creation applies initial transient/protection metadata before the
    // foreign-list observer can observe the new child. Existing handles for
    // the parent's now-protected family must nevertheless be retired.
    let protected_child = f
        .dispatcher
        .mutate(|t| {
            use lawn_compositor::wm::window_manager::{ShellWindowMetadata, WindowInit};
            let child = t.create_surface();
            f.manager.set_shell_metadata(
                t,
                child,
                ShellWindowMetadata {
                    role: WindowRole::Normal,
                    protected_from_control: true,
                    ..Default::default()
                },
            );
            let window = f
                .manager
                .create_window(
                    t,
                    Some(child),
                    WindowInit {
                        requested_size: Size::new(100, 80),
                        transient_parent: Some(target.clone()),
                        ..Default::default()
                    },
                )
                .unwrap();
            assert!(window.is_protected_from_control());
            window
        })
        .unwrap();
    go.send(()).unwrap();
    f.recv(&rx);
    // Removal detaches the protected transient and makes the ordinary
    // parent eligible again through a fresh wire handle.
    f.dispatcher
        .mutate(|t| {
            f.manager.destroy_window(t, &protected_child);
        })
        .unwrap();
    go.send(()).unwrap();
    f.recv(&rx);
    // Also retain the existing independent direct-protection regression.
    f.dispatcher
        .mutate(|t| target.set_protected_from_control_in_tree(t, true))
        .unwrap();
    go.send(()).unwrap();
    f.recv(&rx);
    app_go.send(()).unwrap();
    f.drain();
    app.join().unwrap();
    client.join().unwrap();
    reg.shutdown();
}

#[test]
fn native_dock_edge_authority_ends_with_host_or_committed_edge() {
    use lawn_compositor::{
        compositor::output::Output,
        session::{session_controller::SessionController, session_state::SessionState},
        wayland::protocols::{
            foreign_toplevel_list::create_foreign_toplevel_list_with_tasks,
            layer_shell::create_layer_shell_global,
        },
    };
    use std::sync::{Arc, Mutex};
    let f = Fixture::with_scene(true);
    create_layer_shell_global(&f.server, &f.manager).unwrap();
    let outputs = f.server.with_state(|s| s.outputs.clone()).unwrap();
    let mut metrics = Output {
        pixel_size: Size::new(1280, 800),
        logical_extent: Size::new(1280, 800),
        refresh_milli_hz: 60000,
        ..Default::default()
    };
    let output = outputs.create(&f.server.handle(), metrics.clone(), f.main.event_loop());
    let (s, peer) = UnixStream::pair().unwrap();
    let native = f.server.insert_client(s).unwrap();
    let granted = Arc::new(Mutex::new(native.id()));
    let (_, reg) = create_foreign_toplevel_list_with_tasks(
        &f.server,
        &f.manager,
        Arc::new(|_| false),
        Some(Arc::new(move |c| *granted.lock().unwrap() == c.id())),
    )
    .unwrap();
    let session = SessionController::new(None, None, SessionState::Active);
    session.set_seat_active(true);
    reg.observe_session(session.clone());
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let mut c = Client::new(peer);
        let layer_shell: task_layer_shell::ZwlrLayerShellV1 =
            c.globals.bind(&c.q.handle(), 1..=1, ()).unwrap();
        let output: wl_output::WlOutput = c.globals.bind(&c.q.handle(), 4..=4, ()).unwrap();
        let manager: task_manager::LawnToplevelTaskManagerV1 =
            c.globals.bind(&c.q.handle(), 2..=2, ()).unwrap();
        let surface = c.co.create_surface(&c.q.handle(), ());
        let layer = layer_shell.get_layer_surface(
            &surface,
            Some(&output),
            task_layer_shell::Layer::Top,
            "dock-edge-lifetime".into(),
            &c.q.handle(),
            (),
        );
        let bottom =
            task_layer::Anchor::Bottom | task_layer::Anchor::Left | task_layer::Anchor::Right;
        // Deliberately leave a regular strut in this Wayland generation. Once
        // delegated, revocation must never restore it implicitly.
        layer.set_size(0, 80);
        layer.set_anchor(bottom);
        layer.set_exclusive_zone(12);
        surface.commit();
        fn attach_configured(
            c: &mut Client,
            layer: &task_layer::ZwlrLayerSurfaceV1,
            surface: &wayland_client::protocol::wl_surface::WlSurface,
            expected_width: u32,
        ) -> wayland_client::protocol::wl_buffer::WlBuffer {
            c.sync();
            let (serial, width, height) = c
                .state
                .events
                .iter()
                .rev()
                .find_map(|event| match event {
                    Event::TaskLayerConfig(serial, w, h) => Some((*serial, *w, *h)),
                    _ => None,
                })
                .unwrap();
            assert_eq!((width, height), (expected_width, 80));
            layer.ack_configure(serial);
            let buffer = c.buffer(width as i32, height as i32);
            surface.attach(Some(&buffer), 0, 0);
            surface.commit();
            c.sync();
            buffer
        }
        let _original = attach_configured(&mut c, &layer, &surface, 1280);
        c.checkpoint(&tx, &permit);
        manager.set_edge_policy(&surface, 0, 48, 80, 1);
        c.checkpoint(&tx, &permit);
        let _resized = attach_configured(&mut c, &layer, &surface, 500);
        c.checkpoint(&tx, &permit);
        // The new actual host needs a fresh admission, not the old grant.
        manager.set_edge_policy(&surface, 0, 48, 80, 1);
        c.checkpoint(&tx, &permit);
        layer.set_anchor(
            task_layer::Anchor::Top | task_layer::Anchor::Left | task_layer::Anchor::Right,
        );
        surface.commit();
        c.checkpoint(&tx, &permit);
        layer.set_anchor(bottom);
        surface.commit();
        c.checkpoint(&tx, &permit);
        manager.set_edge_policy(&surface, 0, 48, 80, 1);
        c.checkpoint(&tx, &permit);
        assert!(
            c.state.events.contains(&Event::TaskAvailable(0)) || {
                c.sync();
                c.state.events.contains(&Event::TaskAvailable(0))
            }
        );
        manager.set_edge_policy(&surface, 0, 36, 80, 1);
        c.checkpoint(&tx, &permit);
        // Returning to active also doesn't revive either prior request.
        c.checkpoint(&tx, &permit);
        manager.set_edge_policy(&surface, 0, 48, 80, 1);
        c.checkpoint(&tx, &permit);
        // Explicit null-buffer reset really does begin a new Wayland mapping,
        // unlike a compositor-side host withdrawal for an oversized buffer.
        surface.attach(None, 0, 0);
        surface.commit();
        c.checkpoint(&tx, &permit);
        layer.set_size(0, 80);
        layer.set_anchor(bottom);
        layer.set_exclusive_zone(12);
        surface.commit();
        let _new = attach_configured(&mut c, &layer, &surface, 500);
        c.checkpoint(&tx, &permit);
        manager.set_edge_policy(&surface, 0, 48, 80, 1);
        c.checkpoint(&tx, &permit);
        // Removed output's old surface cannot regain an edge, even on the
        // still-authorized supervised connection.
        manager.set_edge_policy(&surface, 0, 48, 80, 1);
        c.checkpoint(&tx, &permit);
        manager.destroy();
        layer.destroy();
        surface.destroy();
        c.sync();
        tx.send(()).unwrap();
    });
    let work = |width, height| assert_eq!(f.manager.work_area(), Rect::new(0, 0, width, height));
    f.recv(&rx);
    let original = f.only();
    work(1280, 788);
    go.send(()).unwrap();
    f.recv(&rx);
    work(1280, 752);
    metrics.pixel_size = Size::new(500, 800);
    metrics.logical_extent = Size::new(500, 800);
    assert!(outputs.update(&f.server, output, metrics));
    f.dispatcher
        .mutate(|t| f.manager.set_output_bounds(t, Rect::new(0, 0, 500, 800)))
        .unwrap();
    assert!(f.manager.windows().is_empty());
    assert!(original.is_retired());
    work(500, 800);
    go.send(()).unwrap();
    f.recv(&rx);
    let remapped = f.only();
    assert_ne!(remapped.id(), original.id());
    work(500, 800);
    go.send(()).unwrap();
    f.recv(&rx);
    work(500, 752);
    for _ in 0..2 {
        go.send(()).unwrap();
        f.recv(&rx);
        assert_eq!(f.only().id(), remapped.id());
        work(500, 800);
    }
    go.send(()).unwrap();
    f.recv(&rx);
    work(500, 752);
    session.set_sleeping(true);
    go.send(()).unwrap();
    f.recv(&rx);
    work(500, 800);
    session.set_sleeping(false);
    go.send(()).unwrap();
    f.recv(&rx);
    work(500, 800);
    go.send(()).unwrap();
    f.recv(&rx);
    work(500, 752);
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(f.manager.windows().is_empty());
    work(500, 800);
    go.send(()).unwrap();
    f.recv(&rx);
    work(500, 788);
    go.send(()).unwrap();
    f.recv(&rx);
    work(500, 752);
    assert!(outputs.remove(&f.server.handle(), output).unwrap());
    go.send(()).unwrap();
    f.recv(&rx);
    assert!(f.manager.windows().is_empty());
    work(500, 800);
    go.send(()).unwrap();
    f.recv(&rx);
    client.join().unwrap();
    f.drain();
    reg.shutdown();
}
