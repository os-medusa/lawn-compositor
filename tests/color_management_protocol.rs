// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! Port of tests/color_management_protocol_test.cpp using real native
//! wayland-client/server dispatch over a local socketpair. No physical display.
use lawn_compositor::{
    compositor::{fence_watch::SurfaceDispatcher, output::Output},
    core::main_loop::MainLoop,
    render::color_description::{ColorDescription, ColorPrimaries, ColorTransfer},
    scene::scene::Scene,
    wayland::{
        protocols::{
            ProtocolState,
            color_management::{ColorManagementGlobal, preferred_output_color},
            wl_compositor::create_compositor_global,
            wl_output::{OutputId, OutputRegistry},
            wl_subcompositor::create_subcompositor_global,
        },
        server::Server,
    },
};
use lawn_toolkit::base::geometry::{Point, Rect, Size};
use std::{os::unix::net::UnixStream, rc::Rc, sync::mpsc, thread, time::Duration};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_compositor, wl_output, wl_registry, wl_subcompositor, wl_subsurface, wl_surface,
    },
};
use wayland_protocols::wp::color_management::v1::client::{
    wp_color_management_output_v1 as output, wp_color_management_surface_feedback_v1 as feedback,
    wp_color_management_surface_v1 as surface, wp_color_manager_v1 as manager,
    wp_image_description_creator_icc_v1 as icc, wp_image_description_creator_params_v1 as params,
    wp_image_description_info_v1 as info, wp_image_description_v1 as image,
};
const SDR: ColorDescription = ColorDescription {
    primaries: ColorPrimaries::Srgb,
    transfer: ColorTransfer::Srgb,
    max_cll: 0,
    max_fall: 0,
    mastering_max: 0,
    reference_white: 0,
};
const HDR: ColorDescription = ColorDescription {
    primaries: ColorPrimaries::Bt2020,
    transfer: ColorTransfer::Pq,
    ..SDR
};
struct Host {
    _main: MainLoop,
    _scene: Scene,
    server: Rc<Server<ProtocolState>>,
    dispatcher: SurfaceDispatcher,
    registry: OutputRegistry,
    output: OutputId,
    metrics: Output,
    _global: ColorManagementGlobal,
}
impl Host {
    fn new(accepted: UnixStream, scrgb: Option<bool>) -> Self {
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        let dispatcher =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let server = ProtocolState::create_server(dispatcher.clone(), false).unwrap();
        let mut global = ColorManagementGlobal::default();
        if let Some(scrgb) = scrgb {
            assert!(global.register(&server.handle(), scrgb));
            assert!(global.register(&server.handle(), !scrgb));
        }
        create_compositor_global(&server.handle());
        create_subcompositor_global(&server.handle());
        let registry = server.with_state(|s| s.outputs.clone()).unwrap();
        let metrics = Output {
            pixel_size: Size::new(1920, 1080),
            ..Default::default()
        };
        let output = registry.create(&server.handle(), metrics.clone(), main.event_loop());
        server.insert_client(accepted).unwrap();
        Self {
            _main: main,
            _scene: scene,
            server,
            dispatcher,
            registry,
            output,
            metrics,
            _global: global,
        }
    }
    fn colors(&self) -> Vec<ColorDescription> {
        self.dispatcher.read(|tree| {
            tree.surface_ids()
                .into_iter()
                .map(|id| tree.surface(id).unwrap().color_description())
                .collect()
        })
    }
    fn update(&mut self, color: ColorDescription) {
        self.metrics.color_description = color;
        assert!(
            self.registry
                .update(&self.server, self.output, self.metrics.clone())
        );
    }
    fn create(&self, x: i32, color: ColorDescription) {
        let mut right = self.metrics.clone();
        right.name = "second".into();
        right.position = Point::new(x, 0);
        right.color_description = color;
        self.registry
            .create(&self.server.handle(), right, self._main.event_loop());
    }
    fn move_surface(&self, x: i32, visible: bool) {
        self.dispatcher
            .mutate(|tree| {
                let id = tree.surface_ids()[0];
                let node = tree.surface_node(id).unwrap();
                node.with(|n| {
                    n.set_visible(visible);
                    n.set_geometry(Rect::new(x, 0, 200, 100));
                });
            })
            .unwrap();
        let resources = self
            .server
            .with_state(|s| s.surface_resources.clone())
            .unwrap();
        let ids = resources.surfaces();
        self.registry
            .update_moved_membership(self.output, &self.dispatcher, &resources, &ids);
    }
}
type Edit = Box<dyn FnOnce(&mut Host) + Send>;
struct ServerThread {
    tx: Option<mpsc::Sender<Edit>>,
    thread: Option<thread::JoinHandle<()>>,
}
impl ServerThread {
    fn new(scrgb: Option<bool>) -> (Self, UnixStream) {
        let (accepted, peer) = UnixStream::pair().unwrap();
        let (tx, rx) = mpsc::channel::<Edit>();
        let thread = thread::spawn(move || {
            let mut host = Host::new(accepted, scrgb);
            loop {
                match rx.try_recv() {
                    Ok(edit) => edit(&mut host),
                    Err(mpsc::TryRecvError::Disconnected) => break,
                    Err(mpsc::TryRecvError::Empty) => {}
                }
                host.server.dispatch(Duration::from_millis(1)).unwrap();
                host.server.flush().unwrap();
                host._main.event_loop().dispatch().unwrap();
            }
            host.server.shutdown().unwrap();
        });
        (
            Self {
                tx: Some(tx),
                thread: Some(thread),
            },
            peer,
        )
    }
    fn run<T: Send + 'static>(&self, edit: impl FnOnce(&mut Host) -> T + Send + 'static) -> T {
        let (tx, rx) = mpsc::channel();
        self.tx
            .as_ref()
            .unwrap()
            .send(Box::new(move |host| {
                let result = edit(host);
                let _ = tx.send(result);
            }))
            .unwrap();
        rx.recv_timeout(Duration::from_secs(5)).unwrap()
    }
}
impl Drop for ServerThread {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(thread) = self.thread.take() {
            let result = thread.join();
            if !std::thread::panicking() {
                result.unwrap();
            }
        }
    }
}
#[derive(Default)]
struct Wire {
    intents: Vec<u32>,
    features: Vec<u32>,
    transfers: Vec<u32>,
    primaries: Vec<u32>,
    done: bool,
    output_events: Vec<&'static str>,
    changes: Vec<u32>,
    results: std::collections::HashMap<u32, ResultId>,
    infos: Vec<info::Event>,
}
#[derive(Debug, Clone, Copy, Default)]
struct ResultId {
    id: u32,
    failed: Option<image::Cause>,
}
impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Wire {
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
    ($m:ident,$ty:ident) => {
        impl Dispatch<$m::$ty, ()> for Wire {
            fn event(
                _: &mut Self,
                _: &$m::$ty,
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
no_events!(wl_subcompositor, WlSubcompositor);
no_events!(wl_subsurface, WlSubsurface);
no_events!(params, WpImageDescriptionCreatorParamsV1);
no_events!(icc, WpImageDescriptionCreatorIccV1);
no_events!(surface, WpColorManagementSurfaceV1);
impl Dispatch<manager::WpColorManagerV1, ()> for Wire {
    fn event(
        s: &mut Self,
        _: &manager::WpColorManagerV1,
        event: manager::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            manager::Event::SupportedIntent { render_intent } => {
                s.intents.push(render_intent.into())
            }
            manager::Event::SupportedFeature { feature } => s.features.push(feature.into()),
            manager::Event::SupportedTfNamed { tf } => s.transfers.push(tf.into()),
            manager::Event::SupportedPrimariesNamed { primaries } => {
                s.primaries.push(primaries.into())
            }
            manager::Event::Done => s.done = true,
            _ => {}
        }
    }
}
impl Dispatch<wl_output::WlOutput, ()> for Wire {
    fn event(
        s: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, wl_output::Event::Done) {
            s.output_events.push("done");
        }
    }
}
impl Dispatch<output::WpColorManagementOutputV1, ()> for Wire {
    fn event(
        s: &mut Self,
        _: &output::WpColorManagementOutputV1,
        event: output::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, output::Event::ImageDescriptionChanged) {
            s.output_events.push("color");
        }
    }
}
impl Dispatch<feedback::WpColorManagementSurfaceFeedbackV1, ()> for Wire {
    fn event(
        s: &mut Self,
        _: &feedback::WpColorManagementSurfaceFeedbackV1,
        event: feedback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let feedback::Event::PreferredChanged { identity } = event {
            s.changes.push(identity);
        }
    }
}
impl Dispatch<image::WpImageDescriptionV1, ()> for Wire {
    fn event(
        s: &mut Self,
        r: &image::WpImageDescriptionV1,
        event: image::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            image::Event::Ready { identity } => {
                s.results.insert(
                    r.id().protocol_id(),
                    ResultId {
                        id: identity,
                        failed: None,
                    },
                );
            }
            image::Event::Failed {
                cause: WEnum::Value(cause),
                ..
            } => {
                s.results.insert(
                    r.id().protocol_id(),
                    ResultId {
                        id: 0,
                        failed: Some(cause),
                    },
                );
            }
            _ => {}
        }
    }
}
impl Dispatch<info::WpImageDescriptionInfoV1, ()> for Wire {
    fn event(
        s: &mut Self,
        _: &info::WpImageDescriptionInfoV1,
        event: info::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        s.infos.push(event);
    }
}
struct Fixture {
    manager: manager::WpColorManagerV1,
    comp: wl_compositor::WlCompositor,
    sub: wl_subcompositor::WlSubcompositor,
    output: wl_output::WlOutput,
    surface: wl_surface::WlSurface,
    queue: EventQueue<Wire>,
    wire: Wire,
    _conn: Connection,
    host: ServerThread,
}
impl Fixture {
    fn new(scrgb: bool) -> Self {
        let (host, peer) = ServerThread::new(Some(scrgb));
        let conn = Connection::from_socket(peer).unwrap();
        let (g, mut queue) = registry_queue_init::<Wire>(&conn).unwrap();
        let globals = g.contents().clone_list();
        assert_eq!(
            globals
                .iter()
                .filter(|g| g.interface == "wp_color_manager_v1" && g.version == 1)
                .count(),
            1
        );
        assert!(
            !globals
                .iter()
                .any(|g| g.interface == "wp_color_representation_manager_v1")
        );
        let qh = queue.handle();
        let manager = g.bind(&qh, 1..=1, ()).unwrap();
        let comp: wl_compositor::WlCompositor = g.bind(&qh, 4..=4, ()).unwrap();
        let sub = g.bind(&qh, 1..=1, ()).unwrap();
        let output = g.bind(&qh, 4..=4, ()).unwrap();
        let surface = comp.create_surface(&qh, ());
        let mut wire = Wire::default();
        queue.roundtrip(&mut wire).unwrap();
        assert!(wire.done);
        Self {
            host,
            manager,
            comp,
            sub,
            output,
            surface,
            queue,
            wire,
            _conn: conn,
        }
    }
    fn sync(&mut self) {
        self.queue.roundtrip(&mut self.wire).unwrap();
    }
    fn qh(&self) -> QueueHandle<Wire> {
        self.queue.handle()
    }
    fn colors(&self) -> Vec<ColorDescription> {
        self.host.run(|h| h.colors())
    }
    fn color_surface(&self) -> surface::WpColorManagementSurfaceV1 {
        self.manager.get_surface(&self.surface, &self.qh(), ())
    }
    fn bindings(
        &self,
    ) -> (
        output::WpColorManagementOutputV1,
        feedback::WpColorManagementSurfaceFeedbackV1,
    ) {
        (
            self.manager.get_output(&self.output, &self.qh(), ()),
            self.manager
                .get_surface_feedback(&self.surface, &self.qh(), ()),
        )
    }
    fn description(
        &self,
        primaries: manager::Primaries,
        tf: manager::TransferFunction,
        cll: u32,
        fall: u32,
    ) -> image::WpImageDescriptionV1 {
        let p = self.manager.create_parametric_creator(&self.qh(), ());
        p.set_primaries_named(primaries);
        p.set_tf_named(tf);
        if cll != 0 {
            p.set_max_cll(cll);
        }
        if fall != 0 {
            p.set_max_fall(fall);
        }
        p.create(&self.qh(), ())
    }
    fn pq(&self) -> image::WpImageDescriptionV1 {
        self.description(
            manager::Primaries::Bt2020,
            manager::TransferFunction::St2084Pq,
            0,
            0,
        )
    }
    fn result(&self, r: &image::WpImageDescriptionV1) -> ResultId {
        self.wire.results[&r.id().protocol_id()]
    }
    fn ready(&self, r: &image::WpImageDescriptionV1) -> u32 {
        let result = self.result(r);
        assert_eq!(result.failed, None);
        assert_ne!(result.id, 0);
        result.id
    }
    fn preferred(&mut self, f: &feedback::WpColorManagementSurfaceFeedbackV1) -> u32 {
        let r = f.get_preferred_parametric(&self.qh(), ());
        self.sync();
        let id = self.ready(&r);
        r.destroy();
        id
    }
    fn assert_error(&mut self, code: u32, interface: &str) {
        assert!(self.queue.roundtrip(&mut self.wire).is_err());
        let err = self._conn.protocol_error().expect("native protocol error");
        assert_eq!(err.code, code);
        assert_eq!(err.object_interface, interface);
    }
}
#[test]
fn source_advertises_only_named_encodings_and_explicit_gate() {
    let (_host, peer) = ServerThread::new(None);
    let conn = Connection::from_socket(peer).unwrap();
    let (g, _) = registry_queue_init::<Wire>(&conn).unwrap();
    assert!(
        !g.contents()
            .clone_list()
            .iter()
            .any(|g| g.interface == "wp_color_manager_v1")
    );
    let f = Fixture::new(false);
    assert_eq!(f.wire.intents, [0]);
    assert_eq!(f.wire.features, [1]);
    assert_eq!(f.wire.transfers, [9, 11, 13, 1, 2]);
    assert_eq!(f.wire.primaries, [1, 6, 9, 8]);
    assert_eq!(f.colors(), [SDR]);
}
#[test]
fn source_pq_copied_and_only_applied_on_commit_and_destroy() {
    let mut f = Fixture::new(false);
    let s = f.color_surface();
    let r = f.pq();
    f.sync();
    assert_eq!(f.ready(&r), 34);
    s.set_image_description(&r, manager::RenderIntent::Perceptual);
    r.destroy();
    f.sync();
    assert_eq!(f.colors(), [SDR]);
    f.surface.commit();
    f.sync();
    assert_eq!(f.colors(), [HDR]);
    assert!(f.host.run(|h| h.dispatcher.read(|tree| {
        tree.surface_node(tree.surface_ids()[0])
            .unwrap()
            .with(|n| n.has_non_default_color_description())
            .unwrap()
    })));
    s.destroy();
    f.sync();
    assert_eq!(f.colors(), [HDR]);
    f.surface.commit();
    f.sync();
    assert_eq!(f.colors(), [SDR]);
    assert!(!f.host.run(|h| h.dispatcher.read(|tree| {
        tree.surface_node(tree.surface_ids()[0])
            .unwrap()
            .with(|n| n.has_non_default_color_description())
            .unwrap()
    })));
    let replacement = f.color_surface();
    f.sync();
    replacement.destroy();
}
#[test]
fn source_output_changes_before_done_and_descriptions_are_snapshots() {
    let mut f = Fixture::new(false);
    let (o, fdb) = f.bindings();
    let old = o.get_image_description(&f.qh(), ());
    f.sync();
    let previous = f.ready(&old);
    f.wire.output_events.clear();
    f.host.run(|h| h.update(HDR));
    f.sync();
    assert_eq!(f.wire.output_events, ["color", "done"]);
    assert_eq!(f.wire.changes.len(), 1);
    let current = o.get_image_description(&f.qh(), ());
    f.output.release();
    let pref = fdb.get_preferred(&f.qh(), ());
    f.sync();
    let now = f.ready(&current);
    assert_eq!(now, f.wire.changes[0]);
    assert_eq!(now, f.ready(&pref));
    assert_ne!(previous, now);
    assert_eq!(previous, f.ready(&old));
    let rebound = o.get_image_description(&f.qh(), ());
    f.sync();
    assert_eq!(f.ready(&rebound), now);
}
#[test]
fn source_largest_visible_output_even_unbound_and_equal_seam() {
    let mut f = Fixture::new(false);
    let (_, fdb) = f.bindings();
    f.sync();
    f.host.run(|h| h.create(1920, HDR));
    f.sync();
    f.host.run(|h| h.move_surface(1500, true));
    let sdr = f.preferred(&fdb);
    assert_eq!(sdr, 1);
    f.host.run(|h| h.move_surface(1920, true));
    let hdr = f.preferred(&fdb);
    assert_eq!(hdr, 34);
    assert_eq!(f.wire.changes.last(), Some(&hdr));
    f.host.run(|h| h.move_surface(1840, true));
    assert_eq!(f.preferred(&fdb), hdr);
    let before = f.wire.changes.len();
    f.host.run(|h| h.move_surface(1820, true));
    assert_eq!(f.preferred(&fdb), sdr);
    assert_eq!(f.wire.changes.len(), before + 1);
    f.host.run(|h| h.move_surface(1500, true));
    assert_eq!(f.wire.changes.len(), before + 1);
    assert_eq!(f.preferred(&fdb), sdr);
}
#[test]
fn source_mixed_peak_hdr_mirrors_do_not_suggest_sdr() {
    let mut f = Fixture::new(false);
    f.host.run(|h| {
        h.update(ColorDescription {
            mastering_max: 500,
            ..HDR
        });
        h.create(
            0,
            ColorDescription {
                mastering_max: 1000,
                ..HDR
            },
        );
    });
    let (o, fdb) = f.bindings();
    f.sync();
    f.host.run(|h| h.move_surface(20, true));
    let local = o.get_image_description(&f.qh(), ());
    let pref = fdb.get_preferred_parametric(&f.qh(), ());
    f.sync();
    assert_eq!(f.ready(&local), f.ready(&pref));
    assert!(f.ready(&local) >= 256);
}
#[test]
fn source_light_levels_remain_associated_with_each_image_record() {
    let mut f = Fixture::new(false);
    let s = f.color_surface();
    let make = |fall| {
        f.description(
            manager::Primaries::DisplayP3,
            manager::TransferFunction::Hlg,
            800,
            fall,
        )
    };
    let (a, b, c) = (make(200), make(250), make(200));
    f.sync();
    assert_ne!(f.ready(&a), f.ready(&b));
    assert_eq!(f.ready(&a), f.ready(&c));
    s.set_image_description(&b, manager::RenderIntent::Perceptual);
    a.destroy();
    b.destroy();
    c.destroy();
    f.surface.commit();
    f.sync();
    assert_eq!(
        f.colors(),
        [ColorDescription {
            primaries: ColorPrimaries::DisplayP3,
            transfer: ColorTransfer::Hlg,
            max_cll: 800,
            max_fall: 250,
            ..SDR
        }]
    );
}
#[test]
fn source_synchronized_child_color_waits_for_parent() {
    let mut f = Fixture::new(false);
    let child = f.comp.create_surface(&f.qh(), ());
    let _role = f.sub.get_subsurface(&child, &f.surface, &f.qh(), ());
    let color = f.manager.get_surface(&child, &f.qh(), ());
    let r = f.description(
        manager::Primaries::DciP3,
        manager::TransferFunction::Bt1886,
        0,
        0,
    );
    f.sync();
    color.set_image_description(&r, manager::RenderIntent::Perceptual);
    r.destroy();
    child.commit();
    f.sync();
    assert_eq!(f.colors(), [SDR, SDR]);
    f.surface.commit();
    f.sync();
    assert_eq!(
        f.colors(),
        [
            SDR,
            ColorDescription {
                primaries: ColorPrimaries::DciP3,
                transfer: ColorTransfer::Bt1886,
                ..SDR
            }
        ]
    );
}
fn info_values(f: &mut Fixture, r: &image::WpImageDescriptionV1) -> (u32, u32, u32) {
    f.wire.infos.clear();
    let _info = r.get_information(&f.qh(), ());
    f.sync();
    let mut coding = 0;
    let mut reference = 0;
    let mut target = 0;
    let mut done = false;
    for event in &f.wire.infos {
        match event {
            info::Event::Luminances {
                min_lum,
                max_lum,
                reference_lum,
            } => {
                assert_eq!(*min_lum, 50);
                coding = *max_lum;
                reference = *reference_lum;
            }
            info::Event::TargetLuminance { min_lum, max_lum } => {
                assert_eq!(*min_lum, 50);
                target = *max_lum;
            }
            info::Event::Done => done = true,
            _ => {}
        }
    }
    assert!(done);
    (coding, reference, target)
}
#[test]
fn source_output_info_separates_pq_coding_range_from_target_peak_and_white() {
    let mut f = Fixture::new(false);
    let color = ColorDescription {
        mastering_max: 650,
        ..HDR
    };
    f.host.run(move |h| h.update(color));
    let (o, fdb) = f.bindings();
    let r = o.get_image_description(&f.qh(), ());
    f.sync();
    let original = f.ready(&r);
    assert_eq!(info_values(&mut f, &r), (10000, 203, 650));
    f.wire.output_events.clear();
    f.wire.changes.clear();
    f.host.run(move |h| {
        h.update(ColorDescription {
            reference_white: 300,
            ..color
        })
    });
    f.sync();
    assert_eq!(f.wire.output_events, ["color", "done"]);
    assert_eq!(f.wire.changes.len(), 1);
    let p = fdb.get_preferred(&f.qh(), ());
    f.sync();
    assert_ne!(original, f.ready(&p));
    assert_eq!(f.wire.changes[0], f.ready(&p));
    assert_eq!(info_values(&mut f, &p), (10000, 300, 650));
    assert_eq!(info_values(&mut f, &r), (10000, 203, 650));
    let a = ColorDescription {
        reference_white: 300,
        ..color
    };
    let b = ColorDescription {
        mastering_max: 1000,
        reference_white: 140,
        ..color
    };
    let bounds = Rect::new(0, 0, 100, 100);
    assert_eq!(
        preferred_output_color(&[(bounds, a), (bounds, b)], bounds),
        ColorDescription {
            reference_white: 140,
            ..a
        }
    );
}
#[test]
fn source_unsupported_sdr_hints_fail_without_disconnect() {
    let mut f = Fixture::new(false);
    let r = f.description(
        manager::Primaries::Srgb,
        manager::TransferFunction::Gamma22,
        70,
        20,
    );
    f.sync();
    assert_eq!(f.result(&r).failed, Some(image::Cause::Unsupported));
    assert_eq!(f.result(&r).id, 0);
    r.destroy();
    f.sync();
    let good = f.pq();
    f.sync();
    assert_eq!(f.ready(&good), 34);
}
#[test]
fn source_refuses_impossible_light_levels() {
    let mut f = Fixture::new(false);
    let _r = f.description(
        manager::Primaries::Bt2020,
        manager::TransferFunction::St2084Pq,
        200,
        250,
    );
    f.assert_error(
        params::Error::InvalidLuminance as u32,
        "wp_image_description_creator_params_v1",
    );
}
#[test]
fn source_scrgb_only_with_explicit_float_input_support() {
    let mut f = Fixture::new(true);
    assert_eq!(f.wire.features, [1, 7]);
    let s = f.color_surface();
    let r = f.manager.create_windows_scrgb(&f.qh(), ());
    f.sync();
    assert_eq!(f.ready(&r), 9);
    s.set_image_description(&r, manager::RenderIntent::Perceptual);
    r.destroy();
    f.surface.commit();
    f.sync();
    assert_eq!(
        f.colors(),
        [ColorDescription {
            transfer: ColorTransfer::Scrgb,
            ..SDR
        }]
    );
    let mut f = Fixture::new(false);
    let _r = f.manager.create_windows_scrgb(&f.qh(), ());
    f.assert_error(
        manager::Error::UnsupportedFeature as u32,
        "wp_color_manager_v1",
    );
}
#[test]
fn duplicate_surface_inert_surface_and_unsupported_intent_are_native_errors() {
    let mut f = Fixture::new(false);
    let _ = f.color_surface();
    let _ = f.color_surface();
    f.assert_error(manager::Error::SurfaceExists as u32, "wp_color_manager_v1");
    let mut f = Fixture::new(false);
    let s = f.color_surface();
    f.sync();
    f.surface.destroy();
    s.unset_image_description();
    f.assert_error(
        surface::Error::Inert as u32,
        "wp_color_management_surface_v1",
    );
    let mut f = Fixture::new(false);
    let s = f.color_surface();
    let r = f.pq();
    f.sync();
    s.set_image_description(&r, manager::RenderIntent::Relative);
    f.assert_error(
        surface::Error::RenderIntent as u32,
        "wp_color_management_surface_v1",
    );
}
#[test]
fn removed_output_fails_new_description_but_old_snapshot_survives() {
    let mut f = Fixture::new(false);
    let (o, fdb) = f.bindings();
    f.host.run(|h| h.update(HDR));
    let old = o.get_image_description(&f.qh(), ());
    f.sync();
    assert_eq!(f.ready(&old), 34);
    f.output.release();
    f.sync();
    f.host
        .run(|h| assert!(h.registry.remove(&h.server.handle(), h.output).unwrap()));
    let unavailable = o.get_image_description(&f.qh(), ());
    f.sync();
    assert_eq!(f.result(&unavailable).failed, Some(image::Cause::NoOutput));
    assert_eq!(f.ready(&old), 34);
    assert_eq!(f.preferred(&fdb), 1);
}

#[test]
fn native_terminal_event_survives_same_dispatch_client_error_and_server_reuse() {
    let mut f = Fixture::new(false);
    let (output, _) = f.bindings();
    let good = output.get_image_description(&f.qh(), ());
    let source_only = f.pq();
    f.sync();
    assert_ne!(f.ready(&good), f.ready(&source_only));
    // First request queues the new info resource's destructor event. The
    // second kills this client in the SAME native dispatch. Neither callback
    // may access freed/uninitialized slots or poison another client.
    let _first = good.get_information(&f.qh(), ());
    let _second = source_only.get_information(&f.qh(), ());
    f.assert_error(
        image::Error::NoInformation as u32,
        "wp_image_description_v1",
    );
    let (accepted, peer) = UnixStream::pair().unwrap();
    f.host.run(move |h| {
        h.server.insert_client(accepted).unwrap();
    });
    let conn = Connection::from_socket(peer).unwrap();
    let (g, mut q) = registry_queue_init::<Wire>(&conn).unwrap();
    let _new_manager: manager::WpColorManagerV1 = g.bind(&q.handle(), 1..=1, ()).unwrap();
    let mut wire = Wire::default();
    q.roundtrip(&mut wire).unwrap();
    assert!(wire.done);
    assert_eq!(wire.features, [1]);
}

#[test]
fn source_preferred_feedback_becomes_inert_after_destroy() {
    let mut f = Fixture::new(false);
    let (_, feedback) = f.bindings();
    f.sync();
    f.surface.destroy();
    let _next = feedback.get_preferred_parametric(&f.qh(), ());
    f.assert_error(
        feedback::Error::Inert as u32,
        "wp_color_management_surface_feedback_v1",
    );
}

#[test]
fn source_color_output_survives_actual_removed_global_grace_period() {
    let mut f = Fixture::new(false);
    let (output, _) = f.bindings();
    f.host.run(|h| h.update(HDR));
    let old = output.get_image_description(&f.qh(), ());
    f.sync();
    assert_eq!(f.ready(&old), 34);
    f.output.release();
    f.sync();
    f.host
        .run(|h| assert!(h.registry.remove(&h.server.handle(), h.output).unwrap()));
    let start = std::time::Instant::now();
    while f.host.run(|h| h.registry.contains(h.output)) {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "native output grace timer never fired"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    let unavailable = output.get_image_description(&f.qh(), ());
    f.sync();
    assert_eq!(f.result(&unavailable).failed, Some(image::Cause::NoOutput));
    assert_eq!(info_values(&mut f, &old), (10000, 203, 10000));
}
