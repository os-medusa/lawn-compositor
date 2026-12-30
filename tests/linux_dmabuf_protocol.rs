// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    compositor::{fence_watch::SurfaceDispatcher, sub_surface::SurfaceId},
    core::main_loop::MainLoop,
    render::{
        dmabuf::{DmaBufAttributes, DmaBufDevice, DmaBufFormats},
        texture::{Texture, TextureMetadata},
    },
    wayland::{
        protocols::{
            ProtocolState,
            dmabuf_feedback_manager::IMPLICIT_MODIFIER,
            linux_dmabuf::{LinuxDmabufGlobal, create_linux_dmabuf_global},
            wl_compositor::create_compositor_global,
        },
        server::Server,
    },
};
use lawn_toolkit::base::geometry::Size;
use std::{
    cell::RefCell,
    fs::File,
    io::Read,
    os::{
        fd::AsFd,
        unix::{fs::FileExt, net::UnixStream},
    },
    rc::Rc,
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};
use wayland_client::{
    Connection, Proxy, QueueHandle,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_buffer, wl_compositor, wl_registry, wl_surface},
};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1 as params, zwp_linux_dmabuf_feedback_v1 as feedback,
    zwp_linux_dmabuf_v1 as dmabuf,
};
const RGB: u32 = u32::from_le_bytes(*b"XR24");
const YUV: u32 = u32::from_le_bytes(*b"YV12");
const A: u64 = 0x0000_0000_0000_0100;
const B: u64 = 0x0200_0000_0000_1234;
const CCS: u64 = 0x0100_0000_0000_0004;
const QCOM: u64 = 0x0500_0000_0000_0001;
struct TestTexture(Size, TextureMetadata);
impl Texture for TestTexture {
    fn metadata(&self) -> &TextureMetadata {
        &self.1
    }
    fn size(&self) -> Size {
        self.0
    }
}
#[derive(Debug, PartialEq)]
struct Imported {
    size: Size,
    format: u32,
    modifier: u64,
    invert: bool,
    planes: Vec<(u32, u32)>,
}
struct Device {
    formats: DmaBufFormats,
    implicit: bool,
    main: libc::dev_t,
    scanout: libc::dev_t,
    fail: bool,
    imports: Vec<Imported>,
}
impl DmaBufDevice for Device {
    fn dma_buf_formats(&self) -> &DmaBufFormats {
        &self.formats
    }
    fn supports_implicit_modifier(&self) -> bool {
        self.implicit
    }
    fn dma_buf_main_device(&self) -> libc::dev_t {
        self.main
    }
    fn dma_buf_scanout_device(&self) -> libc::dev_t {
        self.scanout
    }
    fn import_dma_buf(&mut self, attrs: &DmaBufAttributes) -> Option<Box<dyn Texture>> {
        self.imports.push(Imported {
            size: attrs.size(),
            format: attrs.format(),
            modifier: attrs.modifier(),
            invert: attrs.y_inverted(),
            planes: attrs.planes().map(|p| (p.offset, p.stride)).collect(),
        });
        (!self.fail).then(|| {
            Box::new(TestTexture(attrs.size(), TextureMetadata::default())) as Box<dyn Texture>
        })
    }
}
fn device(main: libc::dev_t, formats: DmaBufFormats, fail: bool) -> Rc<RefCell<Device>> {
    Rc::new(RefCell::new(Device {
        formats,
        implicit: true,
        main,
        scanout: 42,
        fail,
        imports: vec![],
    }))
}
fn explicit_device(main: libc::dev_t, formats: DmaBufFormats) -> Rc<RefCell<Device>> {
    let device = device(main, formats, false);
    device.borrow_mut().implicit = false;
    device
}
fn fixture_formats() -> DmaBufFormats {
    DmaBufFormats::from([
        (RGB, vec![A, IMPLICIT_MODIFIER, CCS, B]),
        (YUV, vec![QCOM, A]),
    ])
}
struct Fixture {
    _main: MainLoop,
    server: Rc<Server<ProtocolState>>,
    dispatcher: SurfaceDispatcher,
    global: Option<LinuxDmabufGlobal>,
}
impl Fixture {
    fn new(dev: Rc<RefCell<Device>>) -> Self {
        let main = MainLoop::new().unwrap();
        let dispatcher = SurfaceDispatcher::new(main.event_loop().clone());
        let server = ProtocolState::create_server(dispatcher.clone(), false).unwrap();
        create_compositor_global(&server.handle());
        let global = create_linux_dmabuf_global(&server, dev).unwrap();
        Self {
            _main: main,
            server,
            dispatcher,
            global,
        }
    }
    fn peer(&self) -> UnixStream {
        let (s, c) = UnixStream::pair().unwrap();
        self.server.insert_client(s).unwrap();
        c
    }
    fn recv<T>(&self, rx: &Receiver<T>) -> T {
        let end = Instant::now() + Duration::from_secs(4);
        loop {
            match rx.try_recv() {
                Ok(v) => return v,
                Err(mpsc::TryRecvError::Disconnected) => panic!("wire peer failed"),
                Err(mpsc::TryRecvError::Empty) => {}
            }
            assert!(Instant::now() < end, "DMA-BUF wire deadline");
            self.server.dispatch(Duration::ZERO).unwrap();
            self.server.flush().unwrap();
            thread::yield_now();
        }
    }
    fn id(&self) -> SurfaceId {
        self.server
            .with_state(|s| s.surface_resources.surfaces()[0])
            .unwrap()
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
enum Event {
    Format(u32),
    Modifier(u32, u64),
    Created,
    Failed,
    Release,
    Main(libc::dev_t),
    Table(Vec<(u32, u32, u64)>),
    Target(libc::dev_t),
    Flags(u32),
    Indices(Vec<u16>),
    TrancheDone,
    Done,
}
#[derive(Default)]
struct State {
    events: Vec<Event>,
    feedback: Vec<(u32, Event)>,
    created: Option<wl_buffer::WlBuffer>,
}
impl wayland_client::Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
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
    ($mod:ident,$ty:ident) => {
        impl wayland_client::Dispatch<$mod::$ty, ()> for State {
            fn event(
                _: &mut Self,
                _: &$mod::$ty,
                _: $mod::Event,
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
impl wayland_client::Dispatch<dmabuf::ZwpLinuxDmabufV1, ()> for State {
    fn event(
        s: &mut Self,
        _: &dmabuf::ZwpLinuxDmabufV1,
        e: dmabuf::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match e {
            dmabuf::Event::Format { format } => s.events.push(Event::Format(format)),
            dmabuf::Event::Modifier {
                format,
                modifier_hi,
                modifier_lo,
            } => s.events.push(Event::Modifier(
                format,
                (u64::from(modifier_hi) << 32) | u64::from(modifier_lo),
            )),
            _ => {}
        }
    }
}
impl wayland_client::Dispatch<params::ZwpLinuxBufferParamsV1, ()> for State {
    fn event(
        s: &mut Self,
        _: &params::ZwpLinuxBufferParamsV1,
        e: params::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match e {
            params::Event::Created { buffer } => {
                s.created = Some(buffer);
                s.events.push(Event::Created);
            }
            params::Event::Failed => s.events.push(Event::Failed),
            _ => {}
        }
    }
    wayland_client::event_created_child!(State,params::ZwpLinuxBufferParamsV1,[0=>(wl_buffer::WlBuffer,())]);
}
impl wayland_client::Dispatch<wl_buffer::WlBuffer, ()> for State {
    fn event(
        s: &mut Self,
        _: &wl_buffer::WlBuffer,
        e: wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(e, wl_buffer::Event::Release) {
            s.events.push(Event::Release);
        }
    }
}
impl wayland_client::Dispatch<feedback::ZwpLinuxDmabufFeedbackV1, u32> for State {
    fn event(
        s: &mut Self,
        _: &feedback::ZwpLinuxDmabufFeedbackV1,
        e: feedback::Event,
        id: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let event = match e {
            feedback::Event::MainDevice { device } => {
                Event::Main(libc::dev_t::from_ne_bytes(device.try_into().unwrap()))
            }
            feedback::Event::FormatTable { fd, size } => {
                let f = File::from(fd);
                assert!(rustix::fs::fcntl_get_seals(f.as_fd()).unwrap().contains(
                    rustix::fs::SealFlags::SEAL
                        | rustix::fs::SealFlags::GROW
                        | rustix::fs::SealFlags::SHRINK
                        | rustix::fs::SealFlags::WRITE
                ));
                assert_eq!(f.metadata().unwrap().len(), u64::from(size));
                assert_eq!(size % 16, 0);
                let mut bytes = vec![0; size as usize];
                f.read_exact_at(&mut bytes, 0).unwrap();
                Event::Table(
                    bytes
                        .chunks_exact(16)
                        .map(|e| {
                            (
                                u32::from_ne_bytes(e[..4].try_into().unwrap()),
                                u32::from_ne_bytes(e[4..8].try_into().unwrap()),
                                u64::from_ne_bytes(e[8..16].try_into().unwrap()),
                            )
                        })
                        .collect(),
                )
            }
            feedback::Event::TrancheTargetDevice { device } => {
                Event::Target(libc::dev_t::from_ne_bytes(device.try_into().unwrap()))
            }
            feedback::Event::TrancheFlags { flags } => Event::Flags(flags.into()),
            feedback::Event::TrancheFormats { indices } => Event::Indices(
                indices
                    .chunks_exact(2)
                    .map(|v| u16::from_ne_bytes(v.try_into().unwrap()))
                    .collect(),
            ),
            feedback::Event::TrancheDone => Event::TrancheDone,
            feedback::Event::Done => Event::Done,
            _ => return,
        };
        s.feedback.push((*id, event));
    }
}
fn file(size: u64) -> File {
    let f = File::from(
        rustix::fs::memfd_create("lawn-dmabuf-wire", rustix::fs::MemfdFlags::CLOEXEC).unwrap(),
    );
    f.set_len(size).unwrap();
    f
}
fn add(
    p: &params::ZwpLinuxBufferParamsV1,
    f: &impl AsFd,
    index: u32,
    offset: u32,
    stride: u32,
    modifier: u64,
) {
    p.add(
        f.as_fd(),
        index,
        offset,
        stride,
        (modifier >> 32) as u32,
        modifier as u32,
    );
}
fn table() -> Vec<(u32, u32, u64)> {
    // The source orders FourCC numerically, inserts implicit first, removes the block list.
    let mut result = vec![];
    for (format, mods) in BTreeFormats::from([
        (RGB, vec![IMPLICIT_MODIFIER, A, B]),
        (YUV, vec![IMPLICIT_MODIFIER, A]),
    ]) {
        result.extend(mods.into_iter().map(|m| (format, 0, m)));
    }
    result
}
type BTreeFormats = std::collections::BTreeMap<u32, Vec<u64>>;
fn all_indices() -> Vec<u16> {
    (0..table().len() as u16).collect()
}
fn rgb_indices() -> Vec<u16> {
    table()
        .iter()
        .enumerate()
        .filter_map(|(i, (f, _, _))| (*f == RGB).then_some(i as u16))
        .collect()
}
fn scan_index(modifier: u64) -> u16 {
    table()
        .iter()
        .position(|e| *e == (RGB, 0, modifier))
        .unwrap() as u16
}

#[test]
fn native_dmabuf_platform_versions_and_legacy_format_order() {
    let empty = Fixture::new(device(0, DmaBufFormats::new(), false));
    assert!(empty.global.is_none());
    let fixture = Fixture::new(device(0, fixture_formats(), false));
    assert_eq!(
        fixture
            .global
            .as_ref()
            .unwrap()
            .manager()
            .version_supported_by_platform(),
        3
    );
    for version in 1..=3 {
        let peer = fixture.peer();
        let (tx, rx) = mpsc::channel();
        let task = thread::spawn(move || {
            let conn = Connection::from_socket(peer).unwrap();
            let (globals, mut q) = registry_queue_init::<State>(&conn).unwrap();
            let global: dmabuf::ZwpLinuxDmabufV1 =
                globals.bind(&q.handle(), version..=version, ()).unwrap();
            let mut state = State::default();
            q.roundtrip(&mut state).unwrap();
            tx.send((global.version(), state.events)).unwrap();
        });
        let (v, events) = fixture.recv(&rx);
        assert_eq!(v, version);
        let mut expected = vec![];
        for (fmt, _, modifier) in table() {
            if modifier == IMPLICIT_MODIFIER {
                expected.push(Event::Format(fmt));
            }
            if version >= 3 {
                expected.push(Event::Modifier(fmt, modifier));
            }
        }
        assert_eq!(events, expected);
        task.join().unwrap();
    }
}
#[test]
fn explicit_only_dmabuf_wire_advertises_exact_modifiers_for_all_supported_versions() {
    // The native Vulkan importer has no implicit image layout. Include a
    // stray INVALID, duplication and blocked modifier to prove the factory
    // never creates an implicit or empty advertised format from them.
    let fixture = Fixture::new(explicit_device(
        7,
        DmaBufFormats::from([
            (RGB, vec![A, A, IMPLICIT_MODIFIER, CCS, B]),
            (YUV, vec![QCOM]),
        ]),
    ));
    assert_eq!(
        fixture
            .global
            .as_ref()
            .unwrap()
            .manager()
            .version_supported_by_platform(),
        4
    );
    let unsupported = Fixture::new(explicit_device(
        7,
        DmaBufFormats::from([(RGB, vec![IMPLICIT_MODIFIER, CCS])]),
    ));
    assert!(unsupported.global.is_none());

    for version in 1..=4 {
        let peer = fixture.peer();
        let (tx, rx) = mpsc::channel();
        let task = thread::spawn(move || {
            let conn = Connection::from_socket(peer).unwrap();
            let (globals, mut q) = registry_queue_init::<State>(&conn).unwrap();
            let global: dmabuf::ZwpLinuxDmabufV1 =
                globals.bind(&q.handle(), version..=version, ()).unwrap();
            let mut state = State::default();
            if version == 4 {
                let compositor: wl_compositor::WlCompositor =
                    globals.bind(&q.handle(), 4..=4, ()).unwrap();
                let surface = compositor.create_surface(&q.handle(), ());
                let default = global.get_default_feedback(&q.handle(), 0);
                let surface_fb = global.get_surface_feedback(&surface, &q.handle(), 1);
                q.roundtrip(&mut state).unwrap();
                default.destroy();
                surface_fb.destroy();
                surface.destroy();
            } else {
                q.roundtrip(&mut state).unwrap();
            }
            tx.send((global.version(), state.events, state.feedback))
                .unwrap();
        });
        let (v, events, feedback) = fixture.recv(&rx);
        assert_eq!(v, version);
        assert_eq!(
            events,
            if version == 3 {
                vec![Event::Modifier(RGB, A), Event::Modifier(RGB, B)]
            } else {
                vec![]
            }
        );
        let expected = |id| {
            vec![
                Event::Main(7),
                Event::Table(vec![(RGB, 0, A), (RGB, 0, B)]),
                Event::Target(7),
                Event::Flags(0),
                Event::Indices(vec![0, 1]),
                Event::TrancheDone,
                Event::Done,
            ]
            .into_iter()
            .map(|event| (id, event))
            .collect::<Vec<_>>()
        };
        assert_eq!(
            feedback,
            if version == 4 {
                [expected(0), expected(1)].concat()
            } else {
                vec![]
            }
        );
        task.join().unwrap();
    }
}

#[test]
fn explicit_only_dmabuf_wire_rejects_unadvertised_layout_before_import() {
    // The old wire may request a layout after no legacy-format event. Its
    // async import fails without a fabricated buffer. v4 has the stricter
    // invalid_format pair contract, even with a compatible FourCC.
    for (version, modifier, accepted) in [
        (3, IMPLICIT_MODIFIER, false),
        (3, B, false),
        (4, IMPLICIT_MODIFIER, false),
        (4, B, false),
        (4, CCS, false),
        (3, A, true),
        (4, A, true),
    ] {
        let dev = explicit_device(7, DmaBufFormats::from([(RGB, vec![A, CCS])]));
        let fixture = Fixture::new(dev.clone());
        let peer = fixture.peer();
        let (tx, rx) = mpsc::channel();
        let task = thread::spawn(move || {
            let conn = Connection::from_socket(peer).unwrap();
            let (globals, mut q) = registry_queue_init::<State>(&conn).unwrap();
            let global: dmabuf::ZwpLinuxDmabufV1 =
                globals.bind(&q.handle(), version..=version, ()).unwrap();
            let params = global.create_params(&q.handle(), ());
            let f = file(128);
            add(&params, &f, 0, 0, 16, modifier);
            params.create(4, 3, RGB, params::Flags::empty());
            let mut state = State::default();
            if version == 4 && !accepted {
                q.roundtrip(&mut state).unwrap_err();
                let error = conn.protocol_error().unwrap();
                assert_eq!(error.code, params::Error::InvalidFormat as u32);
                assert_eq!(error.object_id, params.id().protocol_id());
                assert_eq!(error.object_interface, "zwp_linux_buffer_params_v1");
                tx.send(()).unwrap();
                return;
            }
            q.roundtrip(&mut state).unwrap();
            assert_eq!(state.events.contains(&Event::Created), accepted);
            assert_eq!(state.events.contains(&Event::Failed), !accepted);
            if let Some(buffer) = state.created.take() {
                buffer.destroy();
            }
            params.destroy();
            global.destroy();
            q.roundtrip(&mut state).unwrap(); // old rejection preserves connection
            tx.send(()).unwrap();
        });
        fixture.recv(&rx);
        task.join().unwrap();
        assert_eq!(dev.borrow().imports.len(), usize::from(accepted));
        if accepted {
            assert_eq!(dev.borrow().imports[0].modifier, A);
        }
    }
}

#[test]
fn native_dmabuf_feedback_table_tranches_managed_and_surface_lifecycle() {
    use lawn_compositor::render::color_description::{ColorDescription, ColorPrimaries};
    let fixture = Fixture::new(device(7, fixture_formats(), false));
    let manager = fixture.global.as_ref().unwrap().manager().clone();
    assert_eq!(manager.version_supported_by_platform(), 4);
    let peer = fixture.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let task = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<State>(&conn).unwrap();
        let dmabuf: dmabuf::ZwpLinuxDmabufV1 = globals.bind(&q.handle(), 4..=4, ()).unwrap();
        let compositor: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
        let surface = compositor.create_surface(&q.handle(), ());
        let default = dmabuf.get_default_feedback(&q.handle(), 0);
        let first = dmabuf.get_surface_feedback(&surface, &q.handle(), 1);
        let second = dmabuf.get_surface_feedback(&surface, &q.handle(), 2);
        dmabuf.destroy();
        let mut state = State::default();
        let sync = |q: &mut wayland_client::EventQueue<State>, s: &mut State| {
            q.roundtrip(s).unwrap();
            assert!(s.events.is_empty());
            tx.send(std::mem::take(&mut s.feedback)).unwrap();
            permit.recv().unwrap();
        };
        sync(&mut q, &mut state); // initial 3
        sync(&mut q, &mut state); // scanout
        surface.commit();
        sync(&mut q, &mut state); // managed
        sync(&mut q, &mut state); // managed suppresses scanout refresh
        surface.commit();
        sync(&mut q, &mut state); // unmanaged again
        first.destroy();
        sync(&mut q, &mut state); // first removed
        sync(&mut q, &mut state); // legacy plane implicit scanout
        sync(&mut q, &mut state); // identical provider is quiet
        sync(&mut q, &mut state); // scanout removed
        surface.destroy();
        sync(&mut q, &mut state); // no events
        default.destroy();
        second.destroy();
        q.roundtrip(&mut state).unwrap();
        tx.send(vec![]).unwrap();
    });
    let expected = |id, managed: bool, scanout: Option<u64>| {
        let mut events = vec![Event::Main(7), Event::Table(table())];
        if let Some(modifier) = scanout {
            events.extend([
                Event::Target(42),
                Event::Flags(1),
                Event::Indices(vec![scan_index(modifier)]),
                Event::TrancheDone,
            ]);
        }
        events.extend([
            Event::Target(7),
            Event::Flags(0),
            Event::Indices(if managed {
                rgb_indices()
            } else {
                all_indices()
            }),
            Event::TrancheDone,
            Event::Done,
        ]);
        events.into_iter().map(|e| (id, e)).collect::<Vec<_>>()
    };
    let mut initial = vec![];
    for id in [0, 1, 2] {
        initial.extend(expected(id, false, None));
    }
    assert_eq!(fixture.recv(&rx), initial);
    assert_eq!(manager.surface_feedback_count(), 1);
    let id = fixture.id();
    manager.set_scanout_formats(Some(Rc::new(|| {
        DmaBufFormats::from([(RGB, vec![B]), (YUV, vec![A])])
    })));
    fixture
        .dispatcher
        .mutate(|tree| manager.set_scanout_candidate(tree, id, true))
        .unwrap();
    go.send(()).unwrap();
    let result = fixture.recv(&rx);
    assert_eq!(
        result,
        [expected(1, false, Some(B)), expected(2, false, Some(B))].concat()
    );
    fixture
        .dispatcher
        .mutate(|tree| {
            tree.surface_mut(id)
                .unwrap()
                .set_color_description(ColorDescription {
                    primaries: ColorPrimaries::DisplayP3,
                    ..Default::default()
                })
        })
        .unwrap();
    go.send(()).unwrap();
    assert_eq!(
        fixture.recv(&rx),
        [expected(1, true, None), expected(2, true, None)].concat()
    );
    manager.set_scanout_formats(Some(Rc::new(|| DmaBufFormats::from([(RGB, vec![A])]))));
    go.send(()).unwrap();
    assert!(fixture.recv(&rx).is_empty());
    fixture
        .dispatcher
        .mutate(|tree| {
            tree.surface_mut(id)
                .unwrap()
                .set_color_description(ColorDescription::default())
        })
        .unwrap();
    go.send(()).unwrap();
    assert_eq!(
        fixture.recv(&rx),
        [expected(1, false, Some(A)), expected(2, false, Some(A))].concat()
    );
    go.send(()).unwrap();
    assert!(fixture.recv(&rx).is_empty());
    assert_eq!(manager.surface_feedback_count(), 1);
    manager.set_scanout_formats(Some(Rc::new(|| DmaBufFormats::from([(RGB, vec![])]))));
    go.send(()).unwrap();
    assert_eq!(
        fixture.recv(&rx),
        expected(2, false, Some(IMPLICIT_MODIFIER))
    );
    manager.set_scanout_formats(Some(Rc::new(|| DmaBufFormats::from([(RGB, vec![])]))));
    go.send(()).unwrap();
    assert!(fixture.recv(&rx).is_empty());
    fixture
        .dispatcher
        .mutate(|tree| manager.set_scanout_candidate(tree, id, false))
        .unwrap();
    go.send(()).unwrap();
    assert_eq!(fixture.recv(&rx), expected(2, false, None));
    go.send(()).unwrap();
    assert!(fixture.recv(&rx).is_empty());
    assert_eq!(manager.surface_feedback_count(), 0);
    assert!(!manager.is_scanout_candidate(id));
    go.send(()).unwrap();
    fixture.recv(&rx);
    task.join().unwrap();
}

#[test]
fn native_dmabuf_create_immed_async_import_and_retained_buffer_fd() {
    use lawn_compositor::render::sync_fence::SyncFence;
    let dev = device(0, fixture_formats(), false);
    let fixture = Fixture::new(dev.clone());
    let peer = fixture.peer();
    let (owned, mut observe) = UnixStream::pair().unwrap();
    observe.set_nonblocking(true).unwrap();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let task = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<State>(&conn).unwrap();
        let dmabuf: dmabuf::ZwpLinuxDmabufV1 = globals.bind(&q.handle(), 3..=3, ()).unwrap();
        let comp: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
        let surface = comp.create_surface(&q.handle(), ());
        let immediate = dmabuf.create_params(&q.handle(), ());
        add(&immediate, &owned, 0, 0, 16, B);
        drop(owned);
        let buffer = immediate.create_immed(4, 3, RGB, params::Flags::YInvert, &q.handle(), ());
        immediate.destroy();
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        let mut state = State::default();
        q.roundtrip(&mut state).unwrap();
        state.events.clear();
        tx.send(vec![]).unwrap();
        permit.recv().unwrap();
        q.roundtrip(&mut state).unwrap();
        tx.send(std::mem::take(&mut state.events)).unwrap();
        permit.recv().unwrap();
        surface.attach(None, 0, 0);
        surface.commit();
        q.roundtrip(&mut state).unwrap();
        tx.send(std::mem::take(&mut state.events)).unwrap();
        permit.recv().unwrap();
        buffer.destroy();
        q.roundtrip(&mut state).unwrap();
        tx.send(vec![]).unwrap();
        permit.recv().unwrap();
        let asynchronous = dmabuf.create_params(&q.handle(), ());
        let luma = file(256);
        let chroma = file(256);
        add(&asynchronous, &chroma, 1, 8, 8, A);
        add(&asynchronous, &luma, 0, 0, 16, A);
        drop(luma);
        drop(chroma);
        asynchronous.create(4, 3, YUV, params::Flags::empty());
        q.roundtrip(&mut state).unwrap();
        assert!(state.created.is_some());
        tx.send(std::mem::take(&mut state.events)).unwrap();
        permit.recv().unwrap();
        state.created.take().unwrap().destroy();
        asynchronous.destroy();
        dmabuf.destroy();
        surface.destroy();
        q.roundtrip(&mut state).unwrap();
        tx.send(vec![]).unwrap();
    });
    fixture.recv(&rx);
    assert_eq!(
        dev.borrow().imports,
        [Imported {
            size: Size::new(4, 3),
            format: RGB,
            modifier: B,
            invert: true,
            planes: vec![(0, 16)]
        }]
    );
    let buffer = fixture
        .server
        .with_state(|s| s.buffers()[0].1.clone())
        .unwrap();
    assert!(buffer.imported_texture().is_some());
    assert!(buffer.supports_explicit_sync());
    assert_eq!(
        observe.read(&mut [0]).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    buffer.buffer().on_contents_consumed(SyncFence::default());
    go.send(()).unwrap();
    assert!(fixture.recv(&rx).is_empty()); // retained sampled GPU storage
    go.send(()).unwrap();
    assert_eq!(fixture.recv(&rx), [Event::Release]);
    go.send(()).unwrap();
    fixture.recv(&rx);
    assert!(
        fixture
            .server
            .with_state(|s| s.buffers().is_empty())
            .unwrap()
    );
    assert_eq!(
        observe.read(&mut [0]).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    drop(buffer);
    assert_eq!(observe.read(&mut [0]).unwrap(), 0); // native resource + model both released
    go.send(()).unwrap();
    assert_eq!(fixture.recv(&rx), [Event::Created]);
    assert_eq!(
        dev.borrow().imports[1],
        Imported {
            size: Size::new(4, 3),
            format: YUV,
            modifier: A,
            invert: false,
            planes: vec![(0, 16), (8, 8)]
        }
    );
    assert_eq!(fixture.server.with_state(|s| s.buffers().len()).unwrap(), 1);
    go.send(()).unwrap();
    fixture.recv(&rx);
    task.join().unwrap();
    assert!(
        fixture
            .server
            .with_state(|s| s.buffers().is_empty())
            .unwrap()
    );
}
#[test]
fn native_dmabuf_parameters_reject_exact_errors_and_failed_async_stays_live() {
    for case in 0..16 {
        let dev = device(0, fixture_formats(), case == 13 || case == 14 || case == 15);
        let fixture = Fixture::new(dev.clone());
        let peer = fixture.peer();
        let (tx, rx) = mpsc::channel();
        let task = thread::spawn(move || {
            let conn = Connection::from_socket(peer).unwrap();
            let (globals, mut q) = registry_queue_init::<State>(&conn).unwrap();
            let dmabuf: dmabuf::ZwpLinuxDmabufV1 = globals.bind(&q.handle(), 3..=3, ()).unwrap();
            let p = dmabuf.create_params(&q.handle(), ());
            let f = file(128);
            let mut state = State::default();
            let make = |p: &params::ZwpLinuxBufferParamsV1, width, height, fmt, flags| {
                p.create(width, height, fmt, flags)
            };
            let normal = params::Flags::empty();
            match case {
                0 => add(&p, &f, 4, 0, 16, A),
                1 => {
                    add(&p, &f, 0, 0, 16, A);
                    add(&p, &f, 0, 0, 16, A);
                }
                2 => {
                    add(&p, &f, 0, 0, 16, A);
                    make(&p, 4, 3, 0xfedcba98, normal);
                }
                3 => {
                    add(&p, &f, 0, 0, 16, A);
                    p.create_immed(0, 3, RGB, normal, &q.handle(), ());
                }
                4 => {
                    add(&p, &f, 0, 0, 16, A);
                    make(&p, 4, 3, RGB, params::Flags::Interlaced);
                }
                5 => make(&p, 4, 3, RGB, normal),
                6 => {
                    add(&p, &f, 1, 0, 16, A);
                    make(&p, 4, 3, RGB, normal);
                }
                7 => {
                    add(&p, &f, 0, 0, 16, A);
                    add(&p, &f, 1, 0, 16, B);
                    make(&p, 4, 3, RGB, normal);
                }
                8 => {
                    add(&p, &f, 0, 0, 0, A);
                    make(&p, 4, 3, RGB, normal);
                }
                9 => {
                    add(&p, &f, 0, 128, 16, A);
                    make(&p, 4, 3, RGB, normal);
                }
                10 => {
                    add(&p, &f, 0, 0, 48, A);
                    make(&p, 4, 3, RGB, normal);
                }
                11 => {
                    add(&p, &f, 0, 0, 16, A);
                    make(&p, 4, 3, RGB, normal);
                    q.roundtrip(&mut state).unwrap();
                    assert!(state.events.contains(&Event::Created));
                    add(&p, &f, 1, 0, 16, A);
                }
                12 => {
                    add(&p, &f, 0, 0, 16, A);
                    make(&p, 4, 3, RGB, normal);
                    q.roundtrip(&mut state).unwrap();
                    assert!(state.events.contains(&Event::Created));
                    make(&p, 4, 3, RGB, normal);
                }
                13 => {
                    add(&p, &f, 0, 0, 16, A);
                    p.create_immed(4, 3, RGB, normal, &q.handle(), ());
                }
                14 => {
                    add(&p, &f, 0, 0, 16, A);
                    make(&p, 4, 3, RGB, normal);
                    q.roundtrip(&mut state).unwrap();
                    assert!(state.events.contains(&Event::Failed));
                    add(&p, &f, 1, 0, 16, A);
                }
                _ => {
                    add(&p, &f, 0, 0, 16, A);
                    make(&p, 4, 3, RGB, normal);
                    q.roundtrip(&mut state).unwrap();
                    assert!(state.events.contains(&Event::Failed));
                    p.destroy();
                    dmabuf.destroy();
                    q.roundtrip(&mut state).unwrap();
                    tx.send(None).unwrap();
                    return;
                }
            }
            let _ = q.roundtrip(&mut state).unwrap_err();
            let error = conn.protocol_error().unwrap();
            tx.send(Some((
                error.code,
                error.object_interface,
                error.object_id,
                p.id().protocol_id(),
            )))
            .unwrap();
        });
        let result = fixture.recv(&rx);
        let expected = match case {
            0 => params::Error::PlaneIdx,
            1 => params::Error::PlaneSet,
            2 | 7 => params::Error::InvalidFormat,
            3 => params::Error::InvalidDimensions,
            4 | 5 | 6 => params::Error::Incomplete,
            8 | 9 | 10 => params::Error::OutOfBounds,
            11 | 12 | 14 => params::Error::AlreadyUsed,
            13 => params::Error::InvalidWlBuffer,
            _ => {
                assert!(result.is_none());
                task.join().unwrap();
                assert_eq!(dev.borrow().imports.len(), 1);
                continue;
            }
        };
        let (code, interface, id, expected_id) = result.unwrap();
        assert_eq!(
            (code, interface.as_str(), id),
            (expected as u32, "zwp_linux_buffer_params_v1", expected_id),
            "case {case}"
        );
        task.join().unwrap();
        if case >= 11 {
            assert_eq!(dev.borrow().imports.len(), 1)
        } else {
            assert!(dev.borrow().imports.is_empty());
        }
    }
}

#[test]
fn native_dmabuf_yuv_only_managed_tranche_is_empty_and_feedback_can_recreate() {
    use lawn_compositor::render::color_description::{ColorDescription, ColorPrimaries};
    let fixture = Fixture::new(device(7, DmaBufFormats::from([(YUV, vec![A])]), false));
    let manager = fixture.global.as_ref().unwrap().manager().clone();
    let peer = fixture.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let task = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<State>(&conn).unwrap();
        let dmabuf: dmabuf::ZwpLinuxDmabufV1 = globals.bind(&q.handle(), 4..=4, ()).unwrap();
        let comp: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
        let surface = comp.create_surface(&q.handle(), ());
        let first = dmabuf.get_surface_feedback(&surface, &q.handle(), 1);
        let mut state = State::default();
        let sync = |q: &mut wayland_client::EventQueue<State>, s: &mut State| {
            q.roundtrip(s).unwrap();
            tx.send(std::mem::take(&mut s.feedback)).unwrap();
            permit.recv().unwrap();
        };
        sync(&mut q, &mut state);
        surface.commit();
        sync(&mut q, &mut state);
        first.destroy();
        sync(&mut q, &mut state);
        let second = dmabuf.get_surface_feedback(&surface, &q.handle(), 2);
        sync(&mut q, &mut state);
        surface.commit();
        sync(&mut q, &mut state);
        second.destroy();
        surface.destroy();
        dmabuf.destroy();
        q.roundtrip(&mut state).unwrap();
        tx.send(vec![]).unwrap();
    });
    let expected = |id, managed| {
        vec![
            Event::Main(7),
            Event::Table(vec![(YUV, 0, IMPLICIT_MODIFIER), (YUV, 0, A)]),
            Event::Target(7),
            Event::Flags(0),
            Event::Indices(if managed { vec![] } else { vec![0, 1] }),
            Event::TrancheDone,
            Event::Done,
        ]
        .into_iter()
        .map(|e| (id, e))
        .collect::<Vec<_>>()
    };
    assert_eq!(fixture.recv(&rx), expected(1, false));
    let id = fixture.id();
    fixture
        .dispatcher
        .mutate(|tree| {
            tree.surface_mut(id)
                .unwrap()
                .set_color_description(ColorDescription {
                    primaries: ColorPrimaries::Bt2020,
                    ..Default::default()
                })
        })
        .unwrap();
    go.send(()).unwrap();
    assert_eq!(fixture.recv(&rx), expected(1, true));
    go.send(()).unwrap();
    assert!(fixture.recv(&rx).is_empty());
    assert_eq!(manager.surface_feedback_count(), 0);
    go.send(()).unwrap();
    assert_eq!(fixture.recv(&rx), expected(2, true));
    assert_eq!(manager.surface_feedback_count(), 1);
    fixture
        .dispatcher
        .mutate(|tree| {
            tree.surface_mut(id)
                .unwrap()
                .set_color_description(ColorDescription::default())
        })
        .unwrap();
    go.send(()).unwrap();
    assert_eq!(fixture.recv(&rx), expected(2, false));
    go.send(()).unwrap();
    fixture.recv(&rx);
    task.join().unwrap();
    assert_eq!(manager.surface_feedback_count(), 0);
}

#[test]
fn native_dmabuf_withdrawn_global_keeps_existing_binding_until_release() {
    let dev = device(0, fixture_formats(), false);
    let mut fixture = Fixture::new(dev.clone());
    let peer = fixture.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let task = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<State>(&conn).unwrap();
        let dmabuf: dmabuf::ZwpLinuxDmabufV1 = globals.bind(&q.handle(), 3..=3, ()).unwrap();
        let mut state = State::default();
        q.roundtrip(&mut state).unwrap();
        tx.send(()).unwrap();
        permit.recv().unwrap();
        q.roundtrip(&mut state).unwrap();
        assert!(
            !globals
                .contents()
                .clone_list()
                .iter()
                .any(|g| g.interface == "zwp_linux_dmabuf_v1")
        );
        let p = dmabuf.create_params(&q.handle(), ());
        let f = file(128);
        add(&p, &f, 0, 0, 16, A);
        dmabuf.destroy();
        p.create(4, 3, RGB, params::Flags::empty());
        q.roundtrip(&mut state).unwrap();
        assert!(state.events.contains(&Event::Created));
        tx.send(()).unwrap();
        permit.recv().unwrap();
        p.destroy();
        state.created.take().unwrap().destroy();
        q.roundtrip(&mut state).unwrap();
        tx.send(()).unwrap();
    });
    fixture.recv(&rx);
    assert_eq!(Rc::strong_count(&dev), 2);
    drop(fixture.global.take());
    assert_eq!(Rc::strong_count(&dev), 2); // bound native resource owns manager
    go.send(()).unwrap();
    fixture.recv(&rx);
    assert_eq!(dev.borrow().imports.len(), 1);
    assert_eq!(Rc::strong_count(&dev), 2); // params own manager
    go.send(()).unwrap();
    fixture.recv(&rx);
    task.join().unwrap();
    assert_eq!(Rc::strong_count(&dev), 1);
}

#[test]
fn native_dmabuf_global_destruction_inerts_live_feedback_and_candidate() {
    use lawn_compositor::render::color_description::{ColorDescription, ColorPrimaries};
    let dev = device(7, fixture_formats(), false);
    let mut fixture = Fixture::new(dev.clone());
    let peer = fixture.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let task = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<State>(&conn).unwrap();
        let dmabuf: dmabuf::ZwpLinuxDmabufV1 = globals.bind(&q.handle(), 4..=4, ()).unwrap();
        let comp: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
        let surface = comp.create_surface(&q.handle(), ());
        let feedback = dmabuf.get_surface_feedback(&surface, &q.handle(), 1);
        dmabuf.destroy();
        let mut state = State::default();
        q.roundtrip(&mut state).unwrap();
        tx.send(std::mem::take(&mut state.feedback)).unwrap();
        permit.recv().unwrap();
        q.roundtrip(&mut state).unwrap();
        tx.send(std::mem::take(&mut state.feedback)).unwrap();
        permit.recv().unwrap();
        surface.commit();
        q.roundtrip(&mut state).unwrap();
        tx.send(std::mem::take(&mut state.feedback)).unwrap();
        permit.recv().unwrap();
        feedback.destroy();
        surface.destroy();
        q.roundtrip(&mut state).unwrap();
        tx.send(vec![]).unwrap();
    });
    assert!(!fixture.recv(&rx).is_empty());
    let id = fixture.id();
    let manager = fixture.global.as_ref().unwrap().manager();
    manager.set_scanout_formats(Some(Rc::new(|| DmaBufFormats::from([(RGB, vec![A])]))));
    fixture
        .dispatcher
        .mutate(|tree| manager.set_scanout_candidate(tree, id, true))
        .unwrap();
    go.send(()).unwrap();
    assert!(fixture.recv(&rx).iter().any(|(_, e)| *e == Event::Flags(1)));
    drop(fixture.global.take());
    assert_eq!(Rc::strong_count(&dev), 1);
    fixture
        .dispatcher
        .mutate(|tree| {
            tree.surface_mut(id)
                .unwrap()
                .set_color_description(ColorDescription {
                    primaries: ColorPrimaries::DisplayP3,
                    ..Default::default()
                })
        })
        .unwrap();
    go.send(()).unwrap();
    assert!(fixture.recv(&rx).is_empty());
    go.send(()).unwrap();
    fixture.recv(&rx);
    task.join().unwrap();
}

use lawn_compositor::{
    compositor::buffer::TimelineId,
    render::{
        drm_syncobj::{
            DrmSyncobjDevice, ReleaseFailure, SyncobjDevice, SyncobjTimeline, new_timeline_id,
        },
        sync_fence::SyncFence,
    },
    wayland::protocols::linux_drm_syncobj::{
        SyncobjCommit, TimelineRelease, create_linux_drm_syncobj_global, syncobj_commit_error,
    },
};
use std::{cell::Cell, os::fd::OwnedFd};
use wayland_client::protocol::{wl_shm, wl_shm_pool};
use wayland_protocols::wp::linux_drm_syncobj::v1::client::{
    wp_linux_drm_syncobj_manager_v1 as sync_manager,
    wp_linux_drm_syncobj_surface_v1 as sync_surface,
    wp_linux_drm_syncobj_timeline_v1 as sync_timeline,
};
no_events!(sync_manager, WpLinuxDrmSyncobjManagerV1);
no_events!(sync_surface, WpLinuxDrmSyncobjSurfaceV1);
no_events!(sync_timeline, WpLinuxDrmSyncobjTimelineV1);
no_events!(wl_shm, WlShm);
no_events!(wl_shm_pool, WlShmPool);
struct MockTimeline {
    id: TimelineId,
    signaled: Cell<Option<u64>>,
    eventfd_available: bool,
    export_available: bool,
    waits: RefCell<Vec<u64>>,
    exports: RefCell<Vec<u64>>,
    events: RefCell<std::collections::BTreeMap<u64, OwnedFd>>,
    signals: RefCell<Vec<(u64, bool)>>,
    fault: Cell<Option<ReleaseFailure>>,
    queries: Cell<usize>,
}
impl MockTimeline {
    fn new(eventfd_available: bool, export_available: bool) -> Self {
        Self {
            id: new_timeline_id(),
            signaled: Cell::new(None),
            eventfd_available,
            export_available,
            waits: RefCell::default(),
            exports: RefCell::default(),
            events: RefCell::default(),
            signals: RefCell::default(),
            fault: Cell::default(),
            queries: Cell::default(),
        }
    }
    fn wait_fd(&self, point: u64) -> OwnedFd {
        let mut events = self.events.borrow_mut();
        events
            .entry(point)
            .or_insert_with(|| {
                rustix::event::eventfd(
                    u32::from(self.signaled.get().is_some_and(|p| p >= point)),
                    rustix::event::EventfdFlags::CLOEXEC | rustix::event::EventfdFlags::NONBLOCK,
                )
                .unwrap()
            })
            .try_clone()
            .unwrap()
    }
    fn mark(&self, point: u64) {
        let old = self.signaled.get();
        if old.is_some_and(|p| p >= point) {
            return;
        }
        self.signaled.set(Some(point));
        for (p, fd) in self.events.borrow().range(..=point) {
            if old.is_none_or(|old| old < *p) {
                rustix::io::write(fd, &1u64.to_ne_bytes()).unwrap();
            }
        }
    }
}
impl SyncobjTimeline for MockTimeline {
    fn id(&self) -> TimelineId {
        self.id
    }
    fn signal_event_fd(&self, point: u64) -> Option<OwnedFd> {
        self.waits.borrow_mut().push(point);
        self.eventfd_available.then(|| self.wait_fd(point))
    }
    fn export_fence(&self, point: u64) -> SyncFence {
        self.exports.borrow_mut().push(point);
        if self.export_available {
            SyncFence::new(self.wait_fd(point))
        } else {
            SyncFence::default()
        }
    }
    fn signal(&self, point: u64, fence: &SyncFence) -> Result<(), ReleaseFailure> {
        self.signals.borrow_mut().push((point, fence.is_valid()));
        if !fence.is_valid() && !fence.is_signaled() {
            return Err(ReleaseFailure::NotIssued);
        }
        if let Some(failure) = self.fault.get() {
            return Err(failure);
        }
        self.mark(point);
        Ok(())
    }
    fn is_signaled(&self, point: u64) -> bool {
        self.queries.set(self.queries.get() + 1);
        self.signaled.get().is_some_and(|p| p >= point)
    }
}
struct MockSyncDevice {
    supported: bool,
    fail: bool,
    eventfd: bool,
    export: bool,
    timelines: RefCell<Vec<Rc<MockTimeline>>>,
}
impl MockSyncDevice {
    fn new(supported: bool, fail: bool, eventfd: bool, export: bool) -> Rc<Self> {
        Rc::new(Self {
            supported,
            fail,
            eventfd,
            export,
            timelines: RefCell::default(),
        })
    }
}
impl SyncobjDevice for MockSyncDevice {
    fn supports_timeline_wait_signal(&self) -> bool {
        self.supported
    }
    fn import_timeline(&self, _: OwnedFd) -> Option<Rc<dyn SyncobjTimeline>> {
        if self.fail {
            return None;
        }
        let timeline = Rc::new(MockTimeline::new(self.eventfd, self.export));
        self.timelines.borrow_mut().push(timeline.clone());
        Some(timeline)
    }
}
#[test]
fn native_syncobj_probe_and_original_validation_order() {
    use lawn_compositor::compositor::buffer::{BufferRelease, ReleaseDelivery};
    let fixture = Fixture::new(device(0, fixture_formats(), false));
    assert!(
        create_linux_drm_syncobj_global(
            &fixture.server,
            MockSyncDevice::new(false, false, true, true)
        )
        .unwrap()
        .is_none()
    );
    let drm = Rc::new(DrmSyncobjDevice::new(file(64).into()));
    assert!(
        create_linux_drm_syncobj_global(&fixture.server, drm)
            .unwrap()
            .is_none()
    );
    for bits in 0..32 {
        let c = SyncobjCommit {
            buffer: bits & 1 != 0,
            explicit_sync_buffer: bits & 2 != 0,
            acquire: bits & 4 != 0,
            release: bits & 8 != 0,
            conflicting: bits & 16 != 0,
        };
        let expected = if !c.buffer {
            if c.acquire || c.release {
                Some(sync_surface::Error::NoBuffer as u32)
            } else {
                None
            }
        } else if !c.explicit_sync_buffer {
            Some(sync_surface::Error::UnsupportedBuffer as u32)
        } else if !c.acquire {
            Some(sync_surface::Error::NoAcquirePoint as u32)
        } else if !c.release {
            Some(sync_surface::Error::NoReleasePoint as u32)
        } else if c.conflicting {
            Some(sync_surface::Error::ConflictingPoints as u32)
        } else {
            None
        };
        assert_eq!(syncobj_commit_error(c).map(|e| e as u32), expected);
    }
    let timeline = Rc::new(MockTimeline::new(true, true));
    let release = TimelineRelease::new(
        timeline.clone(),
        123,
        Rc::new(|_| panic!("unexpected delivery fault")),
    );
    assert_eq!(
        release.signal(SyncFence::new(file(0).into())),
        ReleaseDelivery::Accepted
    );
    assert_eq!(
        release.signal(SyncFence::default()),
        ReleaseDelivery::Accepted
    );
    drop(release);
    drop(TimelineRelease::new(
        timeline.clone(),
        456,
        Rc::new(|_| panic!("unexpected delivery fault")),
    ));
    assert_eq!(*timeline.signals.borrow(), [(123, true), (456, false)]);
}
#[test]
fn native_syncobj_points_wait_eventfd_fallback_and_release_after_detach() {
    for (eventfd, export) in [(true, true), (false, true), (false, false)] {
        let fixture = Fixture::new(device(0, fixture_formats(), false));
        let mock = MockSyncDevice::new(true, false, eventfd, export);
        create_linux_drm_syncobj_global(&fixture.server, mock.clone())
            .unwrap()
            .unwrap();
        let peer = fixture.peer();
        let (tx, rx) = mpsc::channel();
        let (go, permit) = mpsc::channel();
        let task = thread::spawn(move || {
            let conn = Connection::from_socket(peer).unwrap();
            let (globals, mut q) = registry_queue_init::<State>(&conn).unwrap();
            let sync: sync_manager::WpLinuxDrmSyncobjManagerV1 =
                globals.bind(&q.handle(), 1..=1, ()).unwrap();
            let dmabuf: dmabuf::ZwpLinuxDmabufV1 = globals.bind(&q.handle(), 3..=3, ()).unwrap();
            let comp: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
            let surface = comp.create_surface(&q.handle(), ());
            let extension = sync.get_surface(&surface, &q.handle(), ());
            let f = file(8);
            let timeline = sync.import_timeline(f.as_fd(), &q.handle(), ());
            let replaced = sync.import_timeline(f.as_fd(), &q.handle(), ());
            let p = dmabuf.create_params(&q.handle(), ());
            let plane = file(128);
            add(&p, &plane, 0, 0, 16, A);
            let buffer = p.create_immed(4, 3, RGB, params::Flags::empty(), &q.handle(), ());
            extension.set_acquire_point(&timeline, 1, 5);
            extension.set_acquire_point(&timeline, 1, 2);
            extension.set_release_point(&replaced, 1, 8);
            extension.set_release_point(&timeline, 1, 9);
            extension.set_release_point(&timeline, 1, 9);
            timeline.destroy();
            sync.destroy();
            surface.attach(Some(&buffer), 0, 0);
            surface.commit();
            let mut state = State::default();
            q.roundtrip(&mut state).unwrap();
            tx.send(()).unwrap();
            permit.recv().unwrap();
            // Destroying this extension discards new pending metadata, not
            // the release obligation owned by the previous committed buffer.
            extension.set_release_point(&replaced, 1, 33);
            extension.destroy();
            replaced.destroy();
            q.roundtrip(&mut state).unwrap();
            tx.send(()).unwrap();
            permit.recv().unwrap();
            surface.attach(None, 0, 0);
            surface.commit();
            q.roundtrip(&mut state).unwrap();
            tx.send(()).unwrap();
            permit.recv().unwrap();
            p.destroy();
            buffer.destroy();
            surface.destroy();
            dmabuf.destroy();
            q.roundtrip(&mut state).unwrap();
            tx.send(()).unwrap();
        });
        fixture.recv(&rx);
        let id = fixture.id();
        let timeline = mock.timelines.borrow()[0].clone();
        let hi = 1u64 << 32;
        // Replacing a pending point is not a signal, even on a different timeline.
        assert!(mock.timelines.borrow()[1].signals.borrow().is_empty());
        if eventfd || export {
            assert!(timeline.signals.borrow().is_empty());
        } else {
            assert_eq!(*timeline.signals.borrow(), [(hi + 9, false)]);
            assert!(
                fixture
                    .dispatcher
                    .read(|tree| !tree.surface(id).unwrap().has_contents()
                        && tree.held_commit_count(id) == 0)
            );
        }
        assert_eq!(*timeline.waits.borrow(), [hi + 2]);
        assert_eq!(
            *timeline.exports.borrow(),
            if eventfd { vec![] } else { vec![hi + 2] }
        );
        if eventfd || export {
            assert_eq!(fixture.dispatcher.watch_count(), 1);
            assert!(
                !fixture
                    .dispatcher
                    .read(|tree| tree.surface(id).unwrap().has_contents())
            );
            timeline.mark(hi + 2);
            fixture._main.event_loop().dispatch().unwrap();
            assert!(
                fixture
                    .dispatcher
                    .read(|tree| tree.surface(id).unwrap().has_contents())
            );
            assert_eq!(fixture.dispatcher.watch_count(), 0);
            let buffer = fixture
                .dispatcher
                .read(|tree| tree.surface(id).unwrap().buffer().unwrap());
            buffer.buffer().on_contents_consumed(SyncFence::default());
            assert!(timeline.signals.borrow().is_empty());
        } else {
            assert_eq!(fixture.dispatcher.watch_count(), 0);
        }
        go.send(()).unwrap();
        fixture.recv(&rx);
        assert!(mock.timelines.borrow()[1].signals.borrow().is_empty());
        if eventfd || export {
            assert!(timeline.signals.borrow().is_empty());
        }
        go.send(()).unwrap();
        fixture.recv(&rx);
        assert_eq!(*timeline.signals.borrow(), [(hi + 9, false)]);
        go.send(()).unwrap();
        fixture.recv(&rx);
        task.join().unwrap();
    }
}
#[test]
fn ambiguous_delivery_reconciles_completion_but_never_upgrades_a_pending_dependency() {
    use lawn_compositor::compositor::buffer::{BufferRelease, ReleaseDelivery};
    let timeline = Rc::new(MockTimeline::new(true, true));
    timeline.fault.set(Some(ReleaseFailure::Unconfirmed));
    timeline.mark(9); // observed target state, not proof of which fence is installed
    let faults = Rc::new(Cell::new(0));
    let route: Rc<dyn Fn(ReleaseFailure)> = {
        let faults = faults.clone();
        Rc::new(move |failure| {
            assert_eq!(failure, ReleaseFailure::Unconfirmed);
            faults.set(faults.get() + 1);
        })
    };
    drop(TimelineRelease::new(timeline.clone(), 8, route.clone()));
    assert_eq!(faults.get(), 0);
    assert_eq!(timeline.queries.get(), 1);

    let pending = MockTimeline::new(true, true).wait_fd(1);
    let release = TimelineRelease::new(timeline.clone(), 9, route);
    assert_eq!(
        release.signal(SyncFence::new(pending)),
        ReleaseDelivery::NotConfirmed
    );
    assert_eq!(
        release.signal(SyncFence::default()),
        ReleaseDelivery::NotConfirmed
    );
    drop(release);
    assert_eq!(faults.get(), 1);
    assert_eq!(timeline.queries.get(), 1);
    assert_eq!(*timeline.signals.borrow(), [(8, false), (9, true)]);
}

#[test]
fn buffer_release_waits_for_the_explicit_delivery_outcome() {
    use lawn_compositor::compositor::buffer::Buffer;

    for (fault, target_complete, accepted) in [
        (None, false, true),
        (Some(ReleaseFailure::NotIssued), false, false),
        (Some(ReleaseFailure::Unconfirmed), false, false),
        (Some(ReleaseFailure::Unconfirmed), true, true),
    ] {
        let buffer = Buffer::new(true);
        let timeline = Rc::new(MockTimeline::new(true, true));
        timeline.fault.set(fault);
        if target_complete {
            timeline.mark(7);
        }
        let faults = Rc::new(Cell::new(0));
        buffer.add_release(Rc::new(TimelineRelease::new(timeline.clone(), 7, {
            let faults = faults.clone();
            let buffer = buffer.clone();
            Rc::new(move |error| {
                assert_eq!(Some(error), fault);
                faults.set(faults.get() + 1);
                buffer.poll_completion();
                assert!(!buffer.is_released(), "released inside failed delivery");
            })
        })));
        let legacy = Rc::new(Cell::new(0));
        buffer.set_release_callback({
            let legacy = legacy.clone();
            move || legacy.set(legacy.get() + 1)
        });

        buffer.on_attach(false);
        buffer.on_detach(false);
        buffer.poll_completion();
        assert_eq!(buffer.is_released(), accepted);
        assert_eq!(legacy.get(), usize::from(accepted));
        assert_eq!(faults.get(), usize::from(!accepted));
        assert_eq!(*timeline.signals.borrow(), [(7, false)]);
        if !accepted {
            buffer.on_attach(false);
            buffer.on_detach(false);
            assert_eq!(legacy.get(), 0, "reattach bypassed the terminal failure");
        }
    }
}

#[test]
fn failed_fence_install_is_not_retried_as_a_signal_after_gpu_completion() {
    use lawn_compositor::compositor::buffer::Buffer;

    let buffer = Buffer::new(true);
    let destination = Rc::new(MockTimeline::new(true, true));
    destination.fault.set(Some(ReleaseFailure::Unconfirmed));
    let other = Rc::new(MockTimeline::new(true, true));
    let faults = Rc::new(Cell::new(0));
    buffer.add_release(Rc::new(TimelineRelease::new(destination.clone(), 11, {
        let faults = faults.clone();
        Rc::new(move |_| faults.set(faults.get() + 1))
    })));
    buffer.add_release(Rc::new(TimelineRelease::new(
        other.clone(),
        1,
        Rc::new(|_| panic!("unrelated point failed")),
    )));
    let reader = MockTimeline::new(true, true);
    buffer.set_release_callback(|| panic!("legacy release after failed fence installation"));
    buffer.on_attach(false);
    buffer.on_scanout_acquired();
    buffer.on_detach(false);
    buffer.on_scanout_released(SyncFence::new(reader.wait_fd(2)));
    reader.mark(2);
    buffer.poll_completion();
    assert!(!buffer.is_released());
    drop(buffer);
    assert_eq!(faults.get(), 1);
    assert_eq!(destination.queries.get(), 0);
    assert_eq!(*destination.signals.borrow(), [(11, true)]);
    assert_eq!(
        *other.signals.borrow(),
        [(1, true)],
        "keep the covering fence for other obligations"
    );
}

#[test]
fn committed_release_failure_reaches_only_its_client_after_sync_resources_are_gone() {
    // With no injected ioctl error, losing a reader must still fault the
    // original client while it owns the wl_buffer, not only at destruction.
    for fault in [
        Some(ReleaseFailure::NotIssued),
        Some(ReleaseFailure::Unconfirmed),
        None,
    ] {
        let fixture = Fixture::new(device(0, fixture_formats(), false));
        let mock = MockSyncDevice::new(true, false, true, true);
        create_linux_drm_syncobj_global(&fixture.server, mock.clone())
            .unwrap()
            .unwrap();
        let origin = fixture.peer();
        let neighbor = fixture.peer();
        let (stage, rx) = mpsc::channel();
        let (go, permit) = mpsc::channel();
        let task = thread::spawn(move || {
            let conn = Connection::from_socket(origin).unwrap();
            let (globals, mut q) = registry_queue_init::<State>(&conn).unwrap();
            let other = Connection::from_socket(neighbor).unwrap();
            let (_, mut other_q) = registry_queue_init::<State>(&other).unwrap();
            let mut state = State::default();
            let sync: sync_manager::WpLinuxDrmSyncobjManagerV1 =
                globals.bind(&q.handle(), 1..=1, ()).unwrap();
            let dmabuf: dmabuf::ZwpLinuxDmabufV1 = globals.bind(&q.handle(), 3..=3, ()).unwrap();
            let comp: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
            let surface = comp.create_surface(&q.handle(), ());
            let extension = sync.get_surface(&surface, &q.handle(), ());
            let f = file(128);
            let timeline = sync.import_timeline(f.as_fd(), &q.handle(), ());
            let params = dmabuf.create_params(&q.handle(), ());
            add(&params, &f, 0, 0, 16, A);
            let buf = params.create_immed(4, 3, RGB, params::Flags::empty(), &q.handle(), ());
            extension.set_acquire_point(&timeline, 0, 1);
            extension.set_release_point(&timeline, 0, 2);
            surface.attach(Some(&buf), 0, 0);
            surface.commit();
            extension.destroy();
            timeline.destroy();
            sync.destroy();
            q.roundtrip(&mut state).unwrap();
            stage.send(()).unwrap();
            permit.recv().unwrap();
            surface.attach(None, 0, 0);
            surface.commit();
            let _ = q.roundtrip(&mut state);
            stage.send(()).unwrap();
            permit.recv().unwrap();
            // Read the terminal event without issuing another sync request:
            // flushing a new request on an already closed socket may report
            // EPIPE before the client reads the queued wl_display.error.
            if let Some(read) = conn.prepare_read() {
                let _ = read.read();
            }
            let error = conn
                .protocol_error()
                .map(|e| (e.object_interface, e.object_id, e.code));
            other_q.roundtrip(&mut state).unwrap();
            stage.send(()).unwrap();
            error
        });
        fixture.recv(&rx);
        let timeline = mock.timelines.borrow()[0].clone();
        timeline.mark(1);
        fixture._main.event_loop().dispatch().unwrap();
        let storage = fixture
            .dispatcher
            .read(|tree| tree.surface(fixture.id()).unwrap().buffer().unwrap());
        storage.buffer().on_contents_consumed(SyncFence::default());
        assert!(timeline.signals.borrow().is_empty());
        if fault.is_none() {
            drop(storage.buffer().lease_sampled());
        }
        timeline.fault.set(fault);
        go.send(()).unwrap();
        fixture.recv(&rx);
        // The transport must run outside the original tree mutation/retirement.
        fixture._main.event_loop().post(|_| {});
        fixture._main.event_loop().dispatch().unwrap();
        go.send(()).unwrap();
        fixture.recv(&rx);
        let error = task.join().unwrap();
        assert!(!storage.buffer().is_released());
        assert_eq!(error, Some(("wl_display".into(), 1, 3)));
        assert_eq!(*timeline.signals.borrow(), [(2, false)]);
        assert_eq!(timeline.signaled.get(), Some(1));
        assert_eq!(
            timeline.queries.get(),
            usize::from(fault == Some(ReleaseFailure::Unconfirmed))
        );
    }
}
#[test]
fn native_syncobj_exact_errors_on_manager_and_surface() {
    for case in 0..8 {
        let fixture = Fixture::new(device(0, fixture_formats(), false));
        lawn_compositor::wayland::protocols::wl_shm::create_shm_global(&fixture.server.handle());
        let mock = MockSyncDevice::new(true, case == 1, true, true);
        create_linux_drm_syncobj_global(&fixture.server, mock)
            .unwrap()
            .unwrap();
        let peer = fixture.peer();
        let (tx, rx) = mpsc::channel();
        let task = thread::spawn(move || {
            let conn = Connection::from_socket(peer).unwrap();
            let (globals, mut q) = registry_queue_init::<State>(&conn).unwrap();
            let sync: sync_manager::WpLinuxDrmSyncobjManagerV1 =
                globals.bind(&q.handle(), 1..=1, ()).unwrap();
            let dmabuf: dmabuf::ZwpLinuxDmabufV1 = globals.bind(&q.handle(), 3..=3, ()).unwrap();
            let comp: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
            let surface = comp.create_surface(&q.handle(), ());
            let extension = sync.get_surface(&surface, &q.handle(), ());
            let f = file(128);
            let mut state = State::default();
            let expected;
            if case == 0 {
                sync.get_surface(&surface, &q.handle(), ());
                expected = sync.id().protocol_id();
            } else if case == 1 {
                sync.import_timeline(f.as_fd(), &q.handle(), ());
                expected = sync.id().protocol_id();
            } else {
                let timeline = sync.import_timeline(f.as_fd(), &q.handle(), ());
                expected = extension.id().protocol_id();
                match case {
                    2 => {
                        surface.destroy();
                        q.roundtrip(&mut state).unwrap();
                        extension.set_acquire_point(&timeline, 0, 1);
                    }
                    3 => {
                        extension.set_release_point(&timeline, 0, 1);
                        surface.commit();
                    }
                    4 => {
                        let shm: wl_shm::WlShm = globals.bind(&q.handle(), 1..=1, ()).unwrap();
                        let pool = shm.create_pool(f.as_fd(), 128, &q.handle(), ());
                        let b = pool.create_buffer(
                            0,
                            4,
                            3,
                            16,
                            wl_shm::Format::Argb8888,
                            &q.handle(),
                            (),
                        );
                        surface.attach(Some(&b), 0, 0);
                        surface.commit();
                    }
                    _ => {
                        let p = dmabuf.create_params(&q.handle(), ());
                        add(&p, &f, 0, 0, 16, A);
                        let b = p.create_immed(4, 3, RGB, params::Flags::empty(), &q.handle(), ());
                        if case != 5 {
                            extension.set_acquire_point(&timeline, 0, 3);
                        }
                        if case != 6 {
                            extension.set_release_point(&timeline, 0, 3);
                        }
                        surface.attach(Some(&b), 0, 0);
                        surface.commit();
                    }
                }
            }
            let _ = q.roundtrip(&mut state).unwrap_err();
            let error = conn.protocol_error().unwrap();
            tx.send((
                error.code,
                error.object_interface,
                error.object_id,
                expected,
            ))
            .unwrap();
        });
        let (code, interface, id, expected_id) = fixture.recv(&rx);
        let expected = match case {
            0 => sync_manager::Error::SurfaceExists as u32,
            1 => sync_manager::Error::InvalidTimeline as u32,
            2 => sync_surface::Error::NoSurface as u32,
            3 => sync_surface::Error::NoBuffer as u32,
            4 => sync_surface::Error::UnsupportedBuffer as u32,
            5 => sync_surface::Error::NoAcquirePoint as u32,
            6 => sync_surface::Error::NoReleasePoint as u32,
            _ => sync_surface::Error::ConflictingPoints as u32,
        };
        assert_eq!(
            (code, interface.as_str(), id),
            (
                expected,
                if case < 2 {
                    "wp_linux_drm_syncobj_manager_v1"
                } else {
                    "wp_linux_drm_syncobj_surface_v1"
                },
                expected_id
            )
        );
        task.join().unwrap();
    }
}

#[test]
fn native_syncobj_point_ordering_on_same_and_independent_mock_timelines() {
    // Each mock import creates an independent timeline; this is a wire
    // ordering test, not evidence about distinct kernel syncobj exports.
    // For any two truly independent timelines the points are incomparable.
    for (same_import, acquire, release, conflict) in [
        (true, 2, 3, false),
        (true, 3, 3, true),
        (true, 4, 3, true),
        (false, 2, 3, false),
        (false, 3, 3, false),
        (false, 4, 3, false),
    ] {
        let fixture = Fixture::new(device(0, fixture_formats(), false));
        let mock = MockSyncDevice::new(true, false, true, true);
        create_linux_drm_syncobj_global(&fixture.server, mock.clone())
            .unwrap()
            .unwrap();
        let peer = fixture.peer();
        let (tx, rx) = mpsc::channel();
        let (go, permit) = mpsc::channel();
        let task = thread::spawn(move || {
            let conn = Connection::from_socket(peer).unwrap();
            let (globals, mut q) = registry_queue_init::<State>(&conn).unwrap();
            let mut state = State::default();
            let sync: sync_manager::WpLinuxDrmSyncobjManagerV1 =
                globals.bind(&q.handle(), 1..=1, ()).unwrap();
            let dmabuf: dmabuf::ZwpLinuxDmabufV1 = globals.bind(&q.handle(), 3..=3, ()).unwrap();
            let comp: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
            let surface = comp.create_surface(&q.handle(), ());
            let extension = sync.get_surface(&surface, &q.handle(), ());
            let acquire_fd = file(8);
            let acquire_timeline = sync.import_timeline(acquire_fd.as_fd(), &q.handle(), ());
            let release_timeline = if same_import {
                acquire_timeline.clone()
            } else {
                let release_fd = file(8);
                sync.import_timeline(release_fd.as_fd(), &q.handle(), ())
            };
            let params = dmabuf.create_params(&q.handle(), ());
            let plane = file(128);
            add(&params, &plane, 0, 0, 16, A);
            let buffer = params.create_immed(4, 3, RGB, params::Flags::empty(), &q.handle(), ());
            extension.set_acquire_point(&acquire_timeline, 0, acquire);
            extension.set_release_point(&release_timeline, 0, release);
            surface.attach(Some(&buffer), 0, 0);
            surface.commit();

            if conflict {
                q.roundtrip(&mut state).unwrap_err();
                let error = conn.protocol_error().unwrap();
                assert_eq!(
                    (error.code, error.object_interface.as_str(), error.object_id),
                    (
                        sync_surface::Error::ConflictingPoints as u32,
                        "wp_linux_drm_syncobj_surface_v1",
                        extension.id().protocol_id(),
                    )
                );
                tx.send(()).unwrap();
                return;
            }

            q.roundtrip(&mut state).unwrap();
            tx.send(()).unwrap();
            permit.recv().unwrap();
            surface.attach(None, 0, 0);
            surface.commit();
            q.roundtrip(&mut state).unwrap();
            tx.send(()).unwrap();
        });
        fixture.recv(&rx);
        let timelines = mock.timelines.borrow().clone();
        assert_eq!(timelines.len(), if same_import { 1 } else { 2 });
        for timeline in &timelines {
            assert!(timeline.signals.borrow().is_empty());
        }
        if conflict {
            assert_eq!(fixture.dispatcher.watch_count(), 0);
            for timeline in &timelines {
                assert!(timeline.waits.borrow().is_empty());
                assert!(timeline.exports.borrow().is_empty());
            }
        } else {
            let id = fixture.id();
            let acquire_timeline = &timelines[0];
            let release_timeline = timelines.last().unwrap();
            assert_eq!(*acquire_timeline.waits.borrow(), [u64::from(acquire)]);
            assert_eq!(fixture.dispatcher.watch_count(), 1);
            assert!(
                !fixture
                    .dispatcher
                    .read(|tree| tree.surface(id).unwrap().has_contents())
            );
            acquire_timeline.mark(u64::from(acquire));
            fixture._main.event_loop().dispatch().unwrap();
            assert_eq!(fixture.dispatcher.watch_count(), 0);
            let storage = fixture
                .dispatcher
                .read(|tree| tree.surface(id).unwrap().buffer().unwrap());
            storage.buffer().on_contents_consumed(SyncFence::default());
            assert!(release_timeline.signals.borrow().is_empty());
            go.send(()).unwrap();
            fixture.recv(&rx);
            assert_eq!(
                *release_timeline.signals.borrow(),
                [(u64::from(release), false)]
            );
            if !same_import {
                assert!(acquire_timeline.signals.borrow().is_empty());
            }
        }
        task.join().unwrap();
    }
}

// Actual native feedback driven by the source WindowManager scanout policy.
#[test]
fn native_dmabuf_fullscreen_window_policy_updates_feedback_and_removal() {
    use lawn_compositor::{
        input::seat::Seat,
        scene::scene::Scene,
        wayland::protocols::dmabuf_scanout_policy::DmaBufScanoutPolicy,
        wm::{
            types::WindowStateType,
            window_manager::{WindowInit, WindowManager},
        },
    };
    use lawn_toolkit::base::geometry::Rect;
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    let dispatcher =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let wm = WindowManager::new(
        dispatcher.clone(),
        main.event_loop().clone(),
        Some(Seat::new()),
    );
    dispatcher
        .mutate(|t| wm.set_output_bounds(t, Rect::new(0, 0, 1280, 800)))
        .unwrap();
    let server = ProtocolState::create_server(dispatcher.clone(), false).unwrap();
    create_compositor_global(&server.handle());
    let global = create_linux_dmabuf_global(&server, device(7, fixture_formats(), false)).unwrap();
    let fixture = Fixture {
        _main: main,
        server,
        dispatcher,
        global,
    };
    let feedback = fixture.global.as_ref().unwrap().manager().clone();
    feedback.set_scanout_formats(Some(Rc::new(|| {
        DmaBufFormats::from([(RGB, vec![B]), (YUV, vec![A])])
    })));
    let peer = fixture.peer();
    let (tx, rx) = mpsc::channel();
    let (go, permit) = mpsc::channel();
    let client = thread::spawn(move || {
        let conn = Connection::from_socket(peer).unwrap();
        let (globals, mut q) = registry_queue_init::<State>(&conn).unwrap();
        let dmabuf: dmabuf::ZwpLinuxDmabufV1 = globals.bind(&q.handle(), 4..=4, ()).unwrap();
        let comp: wl_compositor::WlCompositor = globals.bind(&q.handle(), 4..=4, ()).unwrap();
        let surface = comp.create_surface(&q.handle(), ());
        let native_feedback = dmabuf.get_surface_feedback(&surface, &q.handle(), 1);
        let mut state = State::default();
        for _ in 0..6 {
            q.roundtrip(&mut state).unwrap();
            tx.send(std::mem::take(&mut state.feedback)).unwrap();
            permit.recv().unwrap();
        }
        native_feedback.destroy();
        surface.destroy();
        dmabuf.destroy();
        q.roundtrip(&mut state).unwrap();
        tx.send(vec![]).unwrap();
    });
    let scanout = |events: &Vec<(u32, Event)>| {
        events
            .iter()
            .any(|(id, e)| *id == 1 && *e == Event::Flags(1))
    };
    assert!(!scanout(&fixture.recv(&rx)));
    let id = fixture.id();
    let existing = fixture
        .dispatcher
        .mutate(|t| {
            let w = wm
                .create_window(
                    t,
                    Some(id),
                    WindowInit {
                        requested_size: Size::new(300, 200),
                        ..Default::default()
                    },
                )
                .unwrap();
            w.set_fullscreen(t, true);
            assert_eq!(w.state_type(), WindowStateType::Fullscreen);
            w
        })
        .unwrap();
    // The original policy picks up already-existing fullscreen windows.
    let policy = DmaBufScanoutPolicy::new(&feedback, &wm).unwrap();
    assert!(feedback.is_scanout_candidate(id));
    go.send(()).unwrap();
    assert!(scanout(&fixture.recv(&rx)));
    fixture
        .dispatcher
        .mutate(|t| existing.set_fullscreen(t, false))
        .unwrap();
    assert!(!feedback.is_scanout_candidate(id));
    go.send(()).unwrap();
    let normal = fixture.recv(&rx);
    assert!(!normal.is_empty());
    assert!(!scanout(&normal));
    fixture
        .dispatcher
        .mutate(|t| existing.set_fullscreen(t, true))
        .unwrap();
    assert!(feedback.is_scanout_candidate(id));
    go.send(()).unwrap();
    assert!(scanout(&fixture.recv(&rx)));
    // Identical state does not re-emit feedback.
    fixture
        .dispatcher
        .mutate(|t| existing.set_fullscreen(t, true))
        .unwrap();
    go.send(()).unwrap();
    assert!(fixture.recv(&rx).is_empty());
    fixture
        .dispatcher
        .mutate(|t| wm.destroy_window(t, &existing))
        .unwrap();
    assert!(!feedback.is_scanout_candidate(id));
    go.send(()).unwrap();
    let normal = fixture.recv(&rx);
    assert!(!normal.is_empty());
    assert!(!scanout(&normal));
    go.send(()).unwrap();
    fixture.recv(&rx);
    client.join().unwrap();
    // Newly created windows are observed independently and removal clears them.
    fixture
        .dispatcher
        .mutate(|t| {
            let root = t.create_surface();
            let w = wm
                .create_window(
                    t,
                    Some(root),
                    WindowInit {
                        requested_size: Size::new(200, 100),
                        ..Default::default()
                    },
                )
                .unwrap();
            assert!(!feedback.is_scanout_candidate(root));
            w.set_fullscreen(t, true);
            assert!(feedback.is_scanout_candidate(root));
            wm.destroy_window(t, &w);
            assert!(!feedback.is_scanout_candidate(root));
        })
        .unwrap();
    drop(policy);
    // Source destruction of the observer does not attach to future windows.
    fixture
        .dispatcher
        .mutate(|t| {
            let root = t.create_surface();
            let w = wm
                .create_window(
                    t,
                    Some(root),
                    WindowInit {
                        requested_size: Size::new(100, 100),
                        ..Default::default()
                    },
                )
                .unwrap();
            w.set_fullscreen(t, true);
            assert!(!feedback.is_scanout_candidate(root));
            wm.destroy_window(t, &w);
        })
        .unwrap();
}

#[test]
fn source_native_backend_registers_only_actual_capability_globals() {
    use lawn_compositor::{
        core::native_wayland_globals::NativeWaylandGlobals,
        display::{display_manager::DisplayManager, native_initial_outputs::NativeInitialOutputs},
        wm::window_manager::WindowManager,
    };
    for (supported, monotonic) in [(false, true), (true, false)] {
        let main = MainLoop::new().unwrap();
        let dispatcher = SurfaceDispatcher::new(main.event_loop().clone());
        let server = ProtocolState::create_server(dispatcher.clone(), true).unwrap();
        let windows = WindowManager::new(dispatcher.clone(), main.event_loop().clone(), None);
        let outputs = Rc::new(NativeInitialOutputs::new(vec![]));
        let manager = Rc::new(DisplayManager::default());
        let sync: Rc<dyn SyncobjDevice> = if supported {
            MockSyncDevice::new(true, false, true, true)
        } else {
            // Actual native ioctl capability error on an ordinary file.
            Rc::new(DrmSyncobjDevice::from_shared_fd(Rc::new(file(64))))
        };
        let globals = NativeWaylandGlobals::register(
            &server,
            device(42, fixture_formats(), false),
            sync,
            monotonic,
            &outputs,
            &manager,
            &windows,
        )
        .unwrap();
        assert!(globals.dmabuf.is_some());
        assert_eq!(globals.syncobj.is_some(), supported);
        assert_eq!(globals.presentation.is_some(), monotonic);
        assert!(!server.with_state(|s| s.packed_rgb10_shm_enabled()).unwrap());
        let fixture = Fixture {
            _main: main,
            server,
            dispatcher,
            global: None,
        };
        let peer = fixture.peer();
        let (tx, rx) = mpsc::channel();
        let task = thread::spawn(move || {
            let conn = Connection::from_socket(peer).unwrap();
            let (globals, _) = registry_queue_init::<State>(&conn).unwrap();
            let names = globals
                .contents()
                .clone_list()
                .into_iter()
                .map(|g| g.interface)
                .collect::<Vec<_>>();
            tx.send(names).unwrap();
        });
        let names = fixture.recv(&rx);
        assert!(names.iter().any(|name| name == "zwp_linux_dmabuf_v1"));
        assert_eq!(
            names
                .iter()
                .any(|name| name == "wp_linux_drm_syncobj_manager_v1"),
            supported
        );
        assert_eq!(
            names.iter().any(|name| name == "wp_presentation"),
            monotonic
        );
        assert!(!names.iter().any(|name| name == "wp_color_manager_v1"));
        task.join().unwrap();
        drop(globals);
    }
}

#[test]
fn source_native_color_global_gates_packed_shm_on_actual_renderer_probe() {
    use lawn_compositor::{
        core::native_wayland_globals::NativeWaylandGlobals,
        display::{display_manager::DisplayManager, native_initial_outputs::NativeInitialOutputs},
        render::{egl_context::EglContext, egl_renderer::EglRenderer},
        wm::window_manager::WindowManager,
    };
    let main = MainLoop::new().unwrap();
    let dispatcher = SurfaceDispatcher::new(main.event_loop().clone());
    let server = ProtocolState::create_server(dispatcher.clone(), true).unwrap();
    let windows = WindowManager::new(dispatcher.clone(), main.event_loop().clone(), None);
    let outputs = Rc::new(NativeInitialOutputs::new(vec![]));
    let manager = Rc::new(DisplayManager::default());
    let sync: Rc<dyn SyncobjDevice> = MockSyncDevice::new(true, false, true, true);
    let mut globals = NativeWaylandGlobals::register(
        &server,
        device(42, fixture_formats(), false),
        sync,
        false,
        &outputs,
        &manager,
        &windows,
    )
    .unwrap();
    let context = EglContext::create_surfaceless(8).unwrap();
    let mut renderer = EglRenderer::new(context);
    assert!(
        !globals
            .enable_color_management(&mut renderer, false)
            .unwrap()
    );
    assert!(!server.with_state(|s| s.packed_rgb10_shm_enabled()).unwrap());
    let supported = renderer.supports_managed_color();
    assert_eq!(
        globals
            .enable_color_management(&mut renderer, true)
            .unwrap(),
        supported
    );
    assert_eq!(globals.color_management_enabled(), supported);
    assert_eq!(
        server.with_state(|s| s.packed_rgb10_shm_enabled()).unwrap(),
        supported
    );
    let fixture = Fixture {
        _main: main,
        server,
        dispatcher,
        global: None,
    };
    let peer = fixture.peer();
    let (tx, rx) = mpsc::channel();
    let client = thread::spawn(move || {
        let connection = Connection::from_socket(peer).unwrap();
        let (globals, _) = registry_queue_init::<State>(&connection).unwrap();
        let present = globals
            .contents()
            .clone_list()
            .iter()
            .any(|g| g.interface == "wp_color_manager_v1");
        tx.send(present).unwrap();
    });
    assert_eq!(fixture.recv(&rx), supported);
    client.join().unwrap();
    drop(globals);
    assert!(
        !fixture
            .server
            .with_state(|s| s.packed_rgb10_shm_enabled())
            .unwrap()
    );
}
