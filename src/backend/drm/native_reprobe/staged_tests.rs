// SPDX-License-Identifier: BSD-3-Clause
//! Real output runtime and synthetic DRM-file events, with recorded atomic
//! requests. The only substituted boundary is native allocation/commit.
use super::*;
use crate::{
    backend::drm::{
        drm_device_api::{
            AtomicCommitReceipt, AtomicCommitRequest, AtomicTestRequest, DrmFramebufferDevice,
            FramebufferParams,
        },
        drm_framebuffer::DrmFramebufferImporter,
        drm_output_discovery::NativeOutputConfig,
        drm_output_frames::{
            ConfigurationReservation, DrawRequest, DrmOutputFrames, OutputDrawHost, PreparedFrame,
        },
        drm_output_runtime::DrmOutputRuntime,
        drm_plane::DrmPlane,
        drm_properties::DrmPropertyMap,
        page_flip_events::DrmPageFlipSource,
        scanout_controller::{PlaneContent, ScanoutConfig, ScanoutController},
        scene_output_host::SceneDrawSettings,
        submitted_frame::CompositedFrameStorage,
    },
    compositor::{fence_watch::SurfaceDispatcher, output::Output},
    core::main_loop::MainLoop,
    display::{
        display_types::{DisplayErrorCode, DisplayId},
        native_display_delegate::ConfigureMode,
        native_exact_configuration::initial_native_output_states,
        native_initial_outputs::NativeOutputDevice,
        native_scene_output::SceneOutputBinding,
        output_frame_binding::{FrameTokens, OutputFrameBinding},
    },
    render::{
        dmabuf::{DmaBufAttributes, DmaBufPlane},
        output_scheduler::{Reason, monotonic_now},
    },
    scene::scene::Scene,
};
use lawn_toolkit::base::geometry::{Rect, Size};
use std::{
    cell::{Cell, RefCell},
    os::{fd::BorrowedFd, unix::net::UnixDatagram},
    time::{Duration, Instant},
};

const SIZE: Size = Size::new(64, 48);
const FORMAT: u32 = Fourcc::Xrgb8888 as u32;
const CRTC: u32 = 5;
const CONNECTOR: u32 = 6;
const PLANE: u32 = 10;
type Log = Rc<RefCell<Vec<(usize, u64, bool)>>>;
#[derive(Debug, PartialEq, Eq)]
enum FileOp {
    CreateBlob(Option<u32>),
    DestroyBlob(u32),
    AddFb,
    RemoveFb(u32),
    Test,
    Disable,
}

struct Device {
    index: usize,
    log: Log,
    reject: Cell<bool>,
    next_blob: Cell<Option<u32>>,
    ops: RefCell<Vec<FileOp>>,
    after_disable: Cell<Option<Box<dyn FnOnce()>>>,
    after_commit: Cell<Option<Box<dyn FnOnce()>>>,
}
impl DrmFramebufferDevice for Device {
    fn prime_fd_to_handle(&self, _: BorrowedFd<'_>) -> Option<u32> {
        Some(9)
    }
    fn close_handle(&self, _: u32) -> bool {
        true
    }
    fn create_property_blob(&self, _: &mut [u8]) -> Option<u32> {
        let id = self.next_blob.get();
        self.ops.borrow_mut().push(FileOp::CreateBlob(id));
        self.next_blob.set(id.map(|id| id + 1));
        id
    }
    fn destroy_property_blob(&self, id: u32) {
        self.ops.borrow_mut().push(FileOp::DestroyBlob(id));
    }
    fn add_framebuffer(&self, _: &FramebufferParams) -> Option<u32> {
        self.ops.borrow_mut().push(FileOp::AddFb);
        Some(11)
    }
    fn remove_framebuffer(&self, id: u32) -> bool {
        self.ops.borrow_mut().push(FileOp::RemoveFb(id));
        true
    }
    fn test_atomic(&self, _: AtomicTestRequest<'_>) -> bool {
        self.ops.borrow_mut().push(FileOp::Test);
        true
    }
    fn commit_atomic(&self, request: AtomicCommitRequest<'_>) -> Option<AtomicCommitReceipt> {
        let token = request.event_token();
        let zero = |object, property| {
            request
                .properties()
                .iter()
                .any(|p| p.object_id == object && p.property_id == property && p.value == 0)
        };
        let is_disable = request.flags() & drm_ffi::DRM_MODE_ATOMIC_TEST_ONLY == 0
            && zero(CRTC, 21)
            && zero(CONNECTOR, 22);
        if is_disable {
            self.ops.borrow_mut().push(FileOp::Disable);
        }
        let receipt = request
            .issue(|| (!self.reject.get()).then_some(()).ok_or(()))
            .ok();
        self.log
            .borrow_mut()
            .push((self.index, token, receipt.is_some()));
        if receipt.is_some()
            && is_disable
            && let Some(after) = self.after_disable.take()
        {
            after();
        }
        if receipt.is_some()
            && let Some(after) = self.after_commit.take()
        {
            after();
        }
        receipt
    }
}
struct Storage(Rc<Cell<usize>>);
impl CompositedFrameStorage for Storage {}
impl Drop for Storage {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}
type CaptureHook = Rc<Cell<Option<Box<dyn FnOnce()>>>>;
struct Host(Rc<Cell<usize>>, CaptureHook);
impl OutputDrawHost for Host {
    fn can_replace_composited_target(&self) -> bool {
        true
    }
    // The fixture renderer always supplies its own recorded frame; this
    // substitutes allocation/target only, not native reservation or KMS.
    fn replace_composited_target(
        &mut self,
        _: Box<dyn crate::backend::drm::scene_output_host::CompositedTarget>,
    ) {
    }
    fn capture_transition(
        &mut self,
        _: bool,
        _: &mut dyn FnMut(&mut dyn crate::backend::drm::scene_output_host::NativeFrameRenderer),
    ) -> Option<Box<dyn crate::render::texture::Texture>> {
        if let Some(callback) = self.1.take() {
            callback();
        }
        None
    }
    fn render_attempt(
        &mut self,
        request: DrawRequest,
        prepared: &mut bool,
        _: &mut ScanoutController,
    ) -> Option<PreparedFrame> {
        *prepared = true;
        Some(PreparedFrame {
            planes: vec![PlaneContent {
                plane_id: PLANE,
                framebuffer_id: 50 + request.frame as u32,
                format: FORMAT,
                source_rect: Rect::from(SIZE),
                display_rect: Rect::from(SIZE),
                ..Default::default()
            }],
            presentation: Default::default(),
            composited: Some(Box::new(Storage(self.0.clone()))),
            drawn_at: None,
            drawn_mark: Default::default(),
            drawn_fence: Default::default(),
            secure_content: false,
        })
    }
}
fn config() -> ScanoutConfig {
    let mut props = DrmPropertyMap::default();
    for (i, name) in [
        "FB_ID", "CRTC_ID", "SRC_X", "SRC_Y", "SRC_W", "SRC_H", "CRTC_X", "CRTC_Y", "CRTC_W",
        "CRTC_H",
    ]
    .into_iter()
    .enumerate()
    {
        props.insert(name, i as u32 + 1, 0);
    }
    let mut crtc = DrmPropertyMap::default();
    crtc.insert("MODE_ID", 20, 0);
    crtc.insert("ACTIVE", 21, 0);
    let mut connector = DrmPropertyMap::default();
    connector.insert("CRTC_ID", 22, 0);
    ScanoutConfig {
        crtc_id: CRTC,
        connector_id: CONNECTOR,
        mode_size: SIZE,
        crtc_properties: crtc,
        connector_properties: connector,
        planes: vec![DrmPlane {
            id: PLANE,
            possible_crtcs: 1,
            plane_type: drm_ffi::DRM_PLANE_TYPE_PRIMARY,
            properties: props,
            formats: BTreeMap::from([(FORMAT, vec![0])]),
        }],
        ..Default::default()
    }
}
struct Card {
    main: MainLoop,
    writer: UnixDatagram,
    device: Rc<Device>,
    source: Rc<DrmPageFlipSource>,
}
impl Card {
    fn new(index: usize, log: Log) -> Self {
        let main = MainLoop::new().unwrap();
        let (reader, writer) = UnixDatagram::pair().unwrap();
        reader.set_nonblocking(true).unwrap();
        let source =
            Rc::new(DrmPageFlipSource::new(main.event_loop().clone(), Rc::new(reader)).unwrap());
        Self {
            main,
            writer,
            device: Rc::new(Device {
                index,
                log,
                reject: Cell::new(false),
                next_blob: Cell::new(Some(101)),
                ops: RefCell::default(),
                after_disable: Cell::default(),
                after_commit: Cell::default(),
            }),
            source,
        }
    }
    fn head(&self, dropped: Rc<Cell<usize>>) -> NativeBoundHead {
        self.head_with_capture_hook(dropped, Default::default())
    }
    fn head_with_capture_hook(
        &self,
        dropped: Rc<Cell<usize>>,
        capture: CaptureHook,
    ) -> NativeBoundHead {
        let name = format!("head{}", self.device.index);
        let scanout = config();
        let driver = DrmOutputFrames::new(
            ScanoutController::new(
                DrmFramebufferImporter::new(self.device.clone()),
                scanout.clone(),
            ),
            self.source.clone(),
            77,
            100.,
            monotonic_now,
            true,
            true,
            || true,
        );
        let runtime = DrmOutputRuntime::new(
            driver,
            Host(dropped, capture),
            self.main.event_loop().clone(),
        );
        let scene = Scene::default();
        let binding = OutputFrameBinding::new(
            SurfaceDispatcher::with_surface_container(self.main.event_loop().clone(), scene.root()),
            &runtime,
            Output {
                name: name.clone(),
                display_id: name.clone(),
                pixel_size: SIZE,
                ..Default::default()
            },
            Rc::new(FrameTokens::default()),
            false,
        )
        .unwrap();
        let mode = drm_ffi::drm_mode_modeinfo {
            hdisplay: SIZE.width as u16,
            vdisplay: SIZE.height as u16,
            ..Default::default()
        }
        .into();
        NativeBoundHead {
            config: RefCell::new(NativeOutputConfig {
                scanout,
                primary_plane_id: PLANE,
                mode,
                modes: vec![mode],
                name: name.clone(),
                edid: vec![],
                port_path: name.clone(),
                physical_size_mm: SIZE,
                subpixel: smithay::reexports::drm::control::connector::SubPixel::HorizontalRgb,
                plane_properties: Default::default(),
                allow_hdr: false,
            }),
            carried_frame: RefCell::default(),
            device: NativeOutputDevice {
                key: name.clone(),
                path: name,
                driver: "recording".into(),
                foreign_renderer: false,
                format: FORMAT,
            },
            output: SceneOutputBinding {
                runtime: runtime.clone(),
                binding,
                settings: Rc::new(SceneDrawSettings::default()),
                native_hdr: None,
            },
            cursor_sink: Rc::new(runtime),
        }
    }
    fn flip(&self, head: &NativeBoundHead, frame: u64) {
        let token = head
            .output
            .runtime
            .inspect(|d| d.token_for_frame(frame).unwrap())
            .unwrap();
        let now = monotonic_now();
        let mut bytes = Vec::new();
        bytes.extend(drm_ffi::DRM_EVENT_FLIP_COMPLETE.to_ne_bytes());
        bytes.extend(32u32.to_ne_bytes());
        bytes.extend(token.to_ne_bytes());
        for word in [
            (now / 1_000_000_000) as u32,
            ((now % 1_000_000_000) / 1000) as u32,
            frame as u32,
            CRTC,
        ] {
            bytes.extend(word.to_ne_bytes());
        }
        self.writer.send(&bytes).unwrap();
        self.main.event_loop().dispatch().unwrap();
        assert_eq!(
            head.output
                .runtime
                .inspect(|d| d.frames().scanout_frame())
                .unwrap(),
            Some(frame)
        );
    }
}
struct Pair {
    cards: [Card; 2],
    old: NativeInitialOutputs,
    replacement: Vec<Rc<NativeBoundHead>>,
    drop_counts: [Rc<Cell<usize>>; 2],
    log: Log,
}
impl Pair {
    fn new() -> Self {
        let log: Log = Default::default();
        let cards = [0, 1].map(|i| Card::new(i, log.clone()));
        let drop_counts: [Rc<Cell<usize>>; 2] = Default::default();
        let old = NativeInitialOutputs::new(
            cards
                .iter()
                .zip(&drop_counts)
                .map(|(card, dropped)| card.head(dropped.clone()))
                .collect(),
        );
        for (head, card) in old.heads().iter().zip(&cards) {
            assert!(head.output.runtime.enable().unwrap());
            card.flip(head, 1);
        }
        let replacement = cards
            .iter()
            .map(|card| Rc::new(card.head(Default::default())))
            .collect();
        Self {
            cards,
            old,
            replacement,
            drop_counts,
            log,
        }
    }
    fn prepared(&self) -> NativePreparedReprobe {
        NativePreparedReprobe {
            epoch: 42,
            heads: vec![], // The bound-head factory substitutes only native allocation.
            connector_ids: self
                .replacement
                .iter()
                .map(|h| (h.device.path.clone(), BTreeSet::from([CONNECTOR])))
                .collect(),
            routes: self
                .replacement
                .iter()
                .map(|h| ReprobeRoute::from_config(&h.device.path, &h.config.borrow()))
                .collect(),
            device_formats: BTreeMap::new(),
            secondary_devices: vec![],
        }
    }
    fn stage(&self, removed: impl Fn(&NativeBoundHead) -> bool) -> io::Result<StagedNativeReprobe> {
        self.prepared().stage(
            &self.old.heads(),
            removed,
            DisplayIdentity::default(),
            |heads, _| {
                assert!(heads.is_empty());
                Ok((
                    self.replacement.clone(),
                    HardwareSnapshot {
                        topology_generation: 43,
                        ..Default::default()
                    },
                ))
            },
        )
    }
    fn assert_retained(&self, which: usize, head: &NativeBoundHead) {
        assert_eq!(self.drop_counts[which].get(), 0);
        head.output
            .runtime
            .inspect(|d| {
                assert!(d.enabled());
                assert_eq!(d.frames().scanout_frame(), Some(1));
                assert!(d.frames().retained_planes().is_some());
                assert!(!d.configuration_route().retiring);
            })
            .unwrap();
    }
    fn assert_retired(&self, which: usize, head: &NativeBoundHead) {
        assert_eq!(self.drop_counts[which].get(), 1);
        head.output
            .runtime
            .inspect(|d| {
                assert!(!d.enabled());
                assert!(d.frames().retained_planes().is_none());
                assert!(d.configuration_route().retiring);
            })
            .unwrap();
    }
}

#[test]
fn abandoned_stale_and_reincarnated_stage_never_retire_old_scanout() {
    let p = Pair::new();
    let old = p.old.heads();
    let before = p.log.borrow().clone();
    // Drop a staged candidate whose fresh targets have no other owners.
    let weak = RefCell::new(Vec::new());
    let abandoned = p
        .prepared()
        .stage(
            &old,
            |_| false,
            DisplayIdentity::default(),
            |_, _| {
                let replacement = p
                    .cards
                    .iter()
                    .map(|card| Rc::new(card.head(Default::default())))
                    .collect::<Vec<_>>();
                weak.replace(replacement.iter().map(Rc::downgrade).collect());
                Ok((replacement, HardwareSnapshot::default()))
            },
        )
        .unwrap();
    drop(abandoned);
    assert!(weak.borrow().iter().all(|head| head.upgrade().is_none()));
    // Binding failure and a genuinely borrowed old route are preparation
    // failures; neither can reach the real retire call.
    assert!(
        p.prepared()
            .stage(
                &old,
                |_| false,
                DisplayIdentity::default(),
                |_, _| Err(io::ErrorKind::WouldBlock.into())
            )
            .is_err()
    );
    {
        let _borrowed = old[1].config.borrow_mut();
        assert!(p.stage(|_| false).is_err());
    }
    assert!(matches!(
        p.stage(|_| false)
            .unwrap()
            .retire(&p.old, |epoch| epoch == 43),
        Err(ReprobeRetirementFailure::BeforeRetirement)
    ));
    let stage = p.stage(|_| false).unwrap();
    // Same connector names and routes, different actual owner references.
    p.old.replace_heads(p.replacement.clone());
    assert!(matches!(
        stage.retire(&p.old, |epoch| epoch == 42),
        Err(ReprobeRetirementFailure::BeforeRetirement)
    ));
    p.old.replace_heads(old.clone());
    assert_eq!(*p.log.borrow(), before);
    for (i, head) in old.iter().enumerate() {
        p.assert_retained(i, head);
    }
    // A real subsequent scheduler frame/flip still uses the original owner.
    let head = &old[0];
    head.output.runtime.schedule_frame(Reason::Scene, true);
    let until = Instant::now() + Duration::from_secs(2);
    while p.log.borrow().len() == before.len() {
        assert!(Instant::now() < until, "healthy route did not commit");
        std::thread::sleep(Duration::from_millis(1));
        p.cards[0].main.event_loop().dispatch().unwrap();
    }
    p.cards[0].flip(head, 2);
}

#[test]
fn stage_is_one_shot_and_returns_exact_bound_heads_only_after_ordered_retirement() {
    let p = Pair::new();
    let old = p.old.heads();
    let before = p.log.borrow().len();
    let stage = p.stage(|_| false).unwrap();
    assert_eq!(p.log.borrow().len(), before);
    let retired = stage.retire(&p.old, |epoch| epoch == 42).unwrap();
    assert_eq!(&p.log.borrow()[before..], &[(0, 0, true), (1, 0, true)]);
    for (i, head) in old.iter().enumerate() {
        p.assert_retired(i, head);
    }
    assert_eq!(retired.epoch, 42);
    assert_eq!(retired.hardware.topology_generation, 43);
    for (actual, expected) in retired.replacement.iter().zip(&p.replacement) {
        assert!(Rc::ptr_eq(actual, expected));
    }
    // No publication yet: the original heads remain in the output list.
    for (actual, expected) in p.old.heads().iter().zip(&old) {
        assert!(Rc::ptr_eq(actual, expected));
    }
    for head in &retired.replacement {
        assert!(!head.output.runtime.inspect(|d| d.enabled()).unwrap());
    }
}

#[test]
fn failure_or_revocation_after_first_retirement_never_returns_ready_replacement() {
    for revoke in [false, true] {
        let p = Pair::new();
        let old = p.old.heads();
        let before = p.log.borrow().len();
        p.cards[1].device.reject.set(!revoke);
        let result = p.stage(|_| false).unwrap().retire(&p.old, |epoch| {
            epoch == 42 && (!revoke || p.log.borrow().len() == before)
        });
        assert!(matches!(
            result,
            Err(ReprobeRetirementFailure::RetirementStarted)
        ));
        p.assert_retired(0, &old[0]);
        assert_eq!(p.drop_counts[1].get(), 0);
        old[1]
            .output
            .runtime
            .inspect(|d| assert_eq!(d.frames().scanout_frame(), Some(1)))
            .unwrap();
        if revoke {
            assert_eq!(&p.log.borrow()[before..], &[(0, 0, true)]);
        } else {
            assert_eq!(&p.log.borrow()[before..], &[(0, 0, true), (1, 0, false)]);
        }
        for (actual, expected) in p.old.heads().iter().zip(&old) {
            assert!(Rc::ptr_eq(actual, expected));
        }
        p.cards[1].device.reject.set(false);
    }
}

#[test]
fn already_removed_device_is_not_issued_again_by_surviving_stage() {
    let p = Pair::new();
    let old = p.old.heads();
    let before = p.log.borrow().len();
    p.cards[1].source.stop_removed_device();
    old[1].output.runtime.retire_removed_device().unwrap();
    p.assert_retired(1, &old[1]);
    let mut prepared = p.prepared();
    prepared
        .routes
        .retain(|route| route.device_path != old[1].device.path);
    prepared.connector_ids.remove(&old[1].device.path);
    let stage = prepared
        .stage(
            &old,
            |head| std::ptr::eq(head, old[1].as_ref()),
            DisplayIdentity::default(),
            |_, _| Ok((vec![p.replacement[0].clone()], HardwareSnapshot::default())),
        )
        .unwrap();
    assert_eq!(p.log.borrow().len(), before);
    let retired = stage.retire(&p.old, |epoch| epoch == 42).unwrap();
    assert_eq!(retired.replacement.len(), 1);
    assert!(Rc::ptr_eq(&retired.replacement[0], &p.replacement[0]));
    assert_eq!(&p.log.borrow()[before..], &[(0, 0, true)]);
}

fn reserve(
    head: &NativeBoundHead,
    enabled: bool,
    blanked: bool,
) -> Option<ConfigurationReservation> {
    let mode = head.config.borrow().mode;
    head.output
        .runtime
        .inspect(|d| d.reserve_configuration(mode, enabled, blanked, 100, None))
        .unwrap()
}

#[test]
fn configuration_framebuffer_belongs_to_reserved_file_not_installed_namesake() {
    use FileOp::*;
    let mut p = Pair::new();
    let new = Card::new(0, Default::default());
    p.replacement[0] = Rc::new(new.head(Default::default()));
    let staged = p.stage(|_| false).unwrap();
    let old = &staged.old[0];
    let candidate = &staged.replacement[0];
    let old_device = &p.cards[0].device;
    assert!(!Rc::ptr_eq(old_device, &new.device));
    assert!(!Rc::ptr_eq(&p.cards[0].source, &new.source));
    assert_eq!(old.config.borrow().name, candidate.config.borrow().name);
    assert_eq!(
        ReprobeRoute::from_config(&old.device.path, &old.config.borrow()),
        ReprobeRoute::from_config(&candidate.device.path, &candidate.config.borrow())
    );
    let old_commits = p.log.borrow().clone();
    old_device.ops.borrow_mut().clear(); // Bootstrap has already confirmed frame 1.
    let old_guard = old.output.runtime.configuration_guard().unwrap();
    let new_guard = candidate.output.runtime.configuration_guard().unwrap();
    let original = reserve(old, true, false).unwrap();
    let replacement = reserve(candidate, true, false).unwrap();
    let importer = replacement.framebuffer_importer().unwrap();
    assert_ne!(
        importer.device_id(),
        original.framebuffer_importer().unwrap().device_id()
    );
    // Synthetic PRIME imports at the DRM boundary, not real GBM allocation.
    let fb = importer
        .from_dma_buf(&DmaBufAttributes::new(
            SIZE,
            FORMAT,
            0,
            false,
            vec![DmaBufPlane {
                fd: new.writer.try_clone().unwrap().into(),
                offset: 0,
                stride: 4 * SIZE.width as u32,
            }],
        ))
        .unwrap();
    assert_eq!(fb.info().id, 11);
    drop(fb);
    drop(replacement);
    drop(new_guard);
    assert_eq!(
        *new.device.ops.borrow(),
        [CreateBlob(Some(101)), AddFb, RemoveFb(11), DestroyBlob(101)]
    );
    assert_eq!(*old_device.ops.borrow(), [CreateBlob(Some(101))]);
    p.assert_retained(0, old);
    drop(original);
    drop(old_guard);
    drop(staged);
    assert_eq!(
        *old_device.ops.borrow(),
        [CreateBlob(Some(101)), DestroyBlob(101)]
    );
    assert_eq!(*p.log.borrow(), old_commits);
    assert!(new.device.log.borrow().is_empty());
    p.assert_retained(0, &p.old.heads()[0]);
}

#[test]
fn configuration_framebuffer_only_for_successfully_reserved_enabled_modes() {
    use FileOp::*;
    let card = Card::new(0, Default::default());
    let head = card.head(Default::default());
    let guard = head.output.runtime.configuration_guard().unwrap();
    let disabled = reserve(&head, false, false).unwrap();
    assert!(disabled.framebuffer_importer().is_none());
    drop(disabled);
    assert!(card.device.ops.borrow().is_empty());
    let blanked = reserve(&head, true, true).unwrap();
    assert!(blanked.framebuffer_importer().is_some());
    drop(blanked);
    card.device.next_blob.set(None);
    assert!(reserve(&head, true, false).is_none());
    drop(guard);
    assert_eq!(
        *card.device.ops.borrow(),
        [CreateBlob(Some(101)), DestroyBlob(101), CreateBlob(None)]
    );
    assert!(card.device.log.borrow().is_empty());
}

/// Initial planning must not become the executor of an independently posted
/// disable, even if a later head cannot supply its facts.
fn initial_plan_with_pending_disable(mode: ConfigureMode, config_busy: bool) {
    let log = Log::default();
    let first = Card::new(0, log.clone());
    let second = Card::new(1, log);
    let hook = CaptureHook::default();
    let heads = [
        Rc::new(first.head_with_capture_hook(Default::default(), hook.clone())),
        Rc::new(second.head(Default::default())),
    ];
    let runtime = &heads[0].output.runtime;
    assert!(runtime.enable().unwrap());
    first.flip(&heads[0], 1);
    let disable = runtime.clone();
    hook.set(Some(Box::new(move || disable.disable())));
    // The host declined the texture AFTER requesting disable with a live
    // driver borrow. capture_transition posts the real service wake at return.
    assert_eq!(
        runtime
            .capture_transition(&mut |_| {})
            .err()
            .unwrap()
            .kind(),
        io::ErrorKind::Other
    );
    assert!(hook.take().is_none());
    let disables = || {
        first
            .device
            .ops
            .borrow()
            .iter()
            .filter(|op| **op == FileOp::Disable)
            .count()
    };
    assert_eq!(disables(), 0);
    let plan = || {
        let err = initial_native_output_states(&heads, mode)
            .err()
            .expect("busy second head");
        assert_eq!(err.code, DisplayErrorCode::Busy);
        assert_eq!(err.affected_displays, [DisplayId::new("head1")]);
    };
    if config_busy {
        let _busy = heads[1].config.borrow_mut();
        plan();
    } else {
        heads[1].output.runtime.update(|_| plan()).unwrap();
    }
    assert_eq!(
        disables(),
        usize::from(mode == ConfigureMode::Commit),
        "disable before event dispatch"
    );
    first.main.event_loop().dispatch().unwrap();
    assert_eq!(disables(), 1, "disable has an independent wake");
    first.main.event_loop().dispatch().unwrap();
    assert_eq!(disables(), 1, "must not execute a second disable");
}

#[test]
fn initial_test_only_driver_busy_does_not_service_an_earlier_head() {
    initial_plan_with_pending_disable(ConfigureMode::TestOnly, false);
}

#[test]
fn initial_test_only_config_busy_does_not_panic_or_service_an_earlier_head() {
    initial_plan_with_pending_disable(ConfigureMode::TestOnly, true);
}

#[test]
fn initial_commit_driver_busy_preserves_earlier_live_service() {
    initial_plan_with_pending_disable(ConfigureMode::Commit, false);
}

fn exact_request_for(
    head: &NativeBoundHead,
) -> (
    HardwareSnapshot,
    crate::display::display_types::DisplayConfiguration,
    smithay::reexports::drm::control::Mode,
) {
    use crate::display::display_types::{
        DisplayConfiguration, DisplayConfigurationBase, DisplayMode, DisplayRequest,
        DisplaySnapshot,
    };
    let id = DisplayId::new(head.output.binding.model().display_id);
    // Real head starts disabled. Request a valid, advertised timing so the
    // successful plan is nonempty and the driver/color facts affect its contents.
    let raw = drm_ffi::drm_mode_modeinfo {
        hdisplay: 64,
        vdisplay: 48,
        htotal: 100,
        vtotal: 50,
        clock: 300,
        ..Default::default()
    };
    let native = raw.into();
    head.config.borrow_mut().modes.push(native);
    let mode = DisplayMode {
        pixel_size: SIZE,
        refresh_millihz: 60_000,
        pixel_clock_khz: raw.clock as i32,
        horizontal_total: raw.htotal.into(),
        vertical_total: raw.vtotal.into(),
        ..Default::default()
    };
    let hardware = HardwareSnapshot {
        compositor_instance_id: "fixture".into(),
        seat_id: "seat0".into(),
        topology_generation: 1,
        displays: vec![DisplaySnapshot {
            session_id: id.clone(),
            persistent_key: "fixture".into(),
            port_key: "DP-1".into(),
            connector_name: "DP-1".into(),
            device_path: head.device.path.clone(),
            physical_size_mm: SIZE,
            modes: vec![mode.clone()],
            ..Default::default()
        }],
    };
    let request = DisplayConfiguration {
        base: DisplayConfigurationBase {
            compositor_instance_id: hardware.compositor_instance_id.clone(),
            topology_generation: 1,
            applied_revision: 0,
        },
        primary: id.clone(),
        displays: vec![DisplayRequest {
            display: id.clone(),
            mode,
            ..Default::default()
        }],
        ..Default::default()
    };
    (hardware, request, native)
}

#[test]
fn initial_idle_test_and_commit_plan_the_same_native_modeset() {
    use crate::display::native_exact_configuration::plan_exact_native_configuration;
    let card = Card::new(0, Default::default());
    let head = Rc::new(card.head(Default::default()));
    let (hardware, request, native) = exact_request_for(&head);
    let id = request.primary.clone();
    for mode in [ConfigureMode::TestOnly, ConfigureMode::Commit] {
        let states = initial_native_output_states(std::slice::from_ref(&head), mode).unwrap();
        let plan = plan_exact_native_configuration(
            &hardware,
            None,
            &request,
            &states,
            &Default::default(),
        )
        .unwrap();
        assert!(plan.layout_changed && plan.deferred_hdr.is_empty());
        let [change] = &plan.changes[..] else {
            panic!("expected one native modeset");
        };
        assert_eq!(change.display, id);
        assert_eq!(change.mode, native);
        assert!(change.enabled && !change.blanked && !change.hdr);
        assert_eq!(change.reference_white, 203);
    }
    assert!(card.device.log.borrow().is_empty());
}

#[test]
fn lifecycle_change_in_live_facts_rejects_modeset_and_logical_noop_but_preserves_prior_disable() {
    use crate::{
        display::{
            native_display_delegate::{ConfigureOperation, PowerState},
            native_exact_configuration::NativeColorPowerPolicy,
        },
        session::{session_controller::SessionController, session_state::SessionState},
    };
    for noop in [false, true] {
        let card = Card::new(0, Default::default());
        let hook = CaptureHook::default();
        let head = Rc::new(card.head_with_capture_hook(Default::default(), hook.clone()));
        let heads = std::slice::from_ref(&head);
        let (hardware, request, native) = exact_request_for(&head);
        head.config.borrow_mut().mode = native;
        let runtime = &head.output.runtime;
        assert!(runtime.enable().unwrap());
        card.flip(&head, 1);
        let mut policy = NativeColorPowerPolicy::default();
        if !noop {
            policy
                .power_states
                .insert(request.primary.clone(), PowerState::Off);
        }
        let session = SessionController::new(None, None, SessionState::Active);
        let origin = || ConfigureOperation::capture(Some(&Rc::downgrade(&session)));
        let operation = origin();
        let plan = |mode, origin: &ConfigureOperation| {
            policy.prepare_exact_plan(&hardware, None, &request, heads, mode, origin)
        };
        let disable = runtime.clone();
        hook.set(Some(Box::new(move || disable.disable())));
        assert!(runtime.capture_transition(&mut |_| {}).is_err());
        let s = session.clone();
        card.device.after_disable.set(Some(Box::new(move || {
            s.set_sleeping(true);
            s.set_sleeping(false);
        })));
        let (_, tested) = plan(ConfigureMode::TestOnly, &operation).unwrap();
        assert_eq!(tested.changes.is_empty(), noop);
        let before = card.device.log.borrow().len();
        let err = plan(ConfigureMode::Commit, &operation)
            .err()
            .expect("stale live facts");
        assert_eq!(err.code, DisplayErrorCode::StaleConfiguration);
        assert_eq!(card.device.log.borrow().len(), before + 1);
        assert_eq!(card.device.log.borrow().last(), Some(&(0, 0, true)));
        assert!(plan(ConfigureMode::Commit, &origin()).is_ok());
        card.main.event_loop().dispatch().unwrap();
        assert_eq!(card.device.log.borrow().len(), before + 1);
        assert_eq!(
            card.device
                .ops
                .borrow()
                .iter()
                .filter(|op| **op == FileOp::Disable)
                .count(),
            1
        );
    }
}

mod terminal_reprobe_rescue {
    use super::*;
    use crate::{
        backend::{
            drm::{
                composited_buffer::CompositedBuffer,
                drm_commit_coordinator::DrmCommitStatus,
                scene_output_host::{CompositedTarget, PreparedCompositedTarget},
            },
            session::session::{DeviceId, OpenedDevice, Session},
        },
        core::native_session_runtime::{NativeSessionContext, NativeSessionRuntime},
        display::{
            callback_native_display_delegate::CallbackNativeDisplayDelegate,
            display_configurator::DisplayConfigurator,
            display_manager::DisplayManager,
            display_types::*,
            native_configuration::{PreparedNativeMode, configure_output_targets_with_forward},
            native_exact_configuration::NativeColorPowerPolicy,
            native_fallback_configuration::configure_with_fallback,
            native_reprobe_rescue::{ReprobeReceipt, configure_reprobe_rescue},
        },
        input::{input_manager::InputManager, seat::Seat},
        render::egl_renderer::EglRenderer,
        session::{session_controller::SessionController, session_state::SessionState},
        wm::window_manager::WindowManager,
    };
    use lawn_toolkit::base::signal::Signal;
    use std::{os::fd::OwnedFd, path::Path};

    #[derive(Default)]
    struct RecordingSeat(Signal<bool>);
    impl Session for RecordingSeat {
        fn seat_name(&self) -> String {
            "seat0".into()
        }
        fn is_active(&self) -> bool {
            true
        }
        fn open_device(&self, _: &Path) -> Option<OpenedDevice> {
            None
        }
        fn close_device(&self, _: DeviceId) {}
        fn open_device_owned(&self, _: &Path) -> Result<(DeviceId, OwnedFd), i32> {
            Err(libc::ENODEV)
        }
        fn close_device_owned(&self, _: DeviceId, _: OwnedFd) {}
        fn with_device_fd(&self, _: DeviceId, _: &mut dyn FnMut(BorrowedFd<'_>)) -> bool {
            false
        }
        fn switch_session(&self, _: i32) {}
        fn active_changed(&self) -> &Signal<bool> {
            &self.0
        }
    }
    struct Target;
    impl CompositedTarget for Target {
        fn begin(&mut self, _: &mut EglRenderer) -> bool {
            false
        }
        fn finish(&mut self, _: &mut EglRenderer) -> (bool, Option<CompositedBuffer>) {
            (false, None)
        }
    }

    struct Fixture {
        cards: [Card; 2],
        log: Log,
        session: Rc<SessionController>,
        runtime: Rc<NativeSessionRuntime>,
        policy: Rc<RefCell<NativeColorPowerPolicy>>,
        hardware: HardwareSnapshot,
        request: DisplayConfiguration,
        after_test: CaptureHook,
        _delegate: Rc<CallbackNativeDisplayDelegate>,
        configurator: Rc<DisplayConfigurator>,
    }
    impl Fixture {
        fn new() -> Self {
            let log = Log::default();
            let cards = [Card::new(0, log.clone()), Card::new(1, log.clone())];
            // Empty real native driver owners: no lit frame, no old BO.
            let heads = cards.each_ref().map(|c| c.head(Default::default()));
            let mut parts = heads.iter().map(exact_request_for);
            let (mut hardware, mut request, _) = parts.next().unwrap();
            let (mut other, other_request, _) = parts.next().unwrap();
            other.displays[0].persistent_key = "second".into();
            other.displays[0].port_key = "DP-2".into();
            other.displays[0].connector_name = "DP-2".into();
            hardware.displays.extend(other.displays);
            request.displays.extend(other_request.displays);
            request.placements.push(DisplayPlacement {
                display: DisplayId::new("head1"),
                parent: DisplayId::new("head0"),
                edge: LayoutEdge::Right,
                offset: 0,
            });
            request.allow_mode_fallback = true;
            let outputs = Rc::new(NativeInitialOutputs::new(heads.into_iter().collect()));
            let manager = Rc::new(DisplayManager::default());
            assert!(manager.install_hardware(hardware.clone(), None));
            let revision = 1;
            request.base.applied_revision = revision;
            assert!(manager.install_applied(
                AppliedConfiguration {
                    compositor_instance_id: hardware.compositor_instance_id.clone(),
                    topology_generation: hardware.topology_generation,
                    revision,
                    physical_displays: hardware.displays.clone(),
                    ..Default::default()
                },
                None
            ));
            let scene = Rc::new(Scene::default());
            let ev = cards[0].main.event_loop();
            let compositor = SurfaceDispatcher::with_surface_container(ev.clone(), scene.root());
            let seat = Seat::new();
            let session = SessionController::new(None, None, SessionState::Active);
            let runtime = NativeSessionRuntime::attach(
                outputs,
                NativeSessionContext {
                    seat: Rc::new(RecordingSeat::default()),
                    session: session.clone(),
                    manager: manager.clone(),
                    compositor: compositor.clone(),
                    scene,
                    window_manager: WindowManager::new(
                        compositor.clone(),
                        ev.clone(),
                        Some(seat.clone()),
                    ),
                    input: InputManager::new(seat, compositor, ev.clone()),
                    input_backend: None,
                    scene_sync: None,
                },
                None,
            );
            // Use the real binding/authority boundary of the native owner.
            runtime.rebind_head_subscriptions();
            assert!(runtime.configuration_authority()());
            let policy = Rc::new(RefCell::new(NativeColorPowerPolicy::default()));
            let after_test = CaptureHook::default();
            let native = CallbackNativeDisplayDelegate::new(
                ev,
                hardware.clone(),
                Some(&session),
                Some(Rc::new({
                    let runtime = runtime.clone();
                    let manager = manager.clone();
                    let policy = policy.clone();
                    let after_test = after_test.clone();
                    let ev = ev.clone();
                    move |request, mode, operation| {
                        let mut policy = policy.borrow_mut();
                        let execute=|changes:&[crate::display::native_configuration::NativeModeChange],options,admit:&dyn Fn()->bool| {
                        configure_output_targets_with_forward(&runtime.outputs,changes,options,runtime.configuration_authority(),admit,
                            |head,change,_,park,_| {
                                let prepare=head.output.runtime.inspect(|driver|{
                                    let reservation=driver.reserve_configuration(change.mode,change.enabled,change.blanked,change.reference_white,None)?;
                                    driver.complete_configuration(reservation,change.enabled.then(||CompositedBuffer{primary:PlaneContent{plane_id:PLANE,framebuffer_id:81,format:FORMAT,source_rect:Rect::from(SIZE),display_rect:Rect::from(SIZE),..Default::default()},storage:Box::new(Storage(Default::default()))}))
                                }).ok().flatten().ok_or(DrmCommitStatus::PreparationFailed)?;
                                Ok(PreparedNativeMode{driver:Some(prepare),target:change.enabled.then(||PreparedCompositedTarget::egl(Box::new(Target))),carried:None,park})
                            })
                    };
                        let result = configure_reprobe_rescue(
                            &runtime.outputs,
                            || runtime.topology_epoch(),
                            &manager,
                            &mut policy,
                            operation,
                            request,
                            mode,
                            |policy, request, mode, proof| {
                                policy.configure_exact_with(
                                    &runtime.outputs,
                                    || runtime.topology_epoch(),
                                    &manager,
                                    request,
                                    mode,
                                    operation,
                                    Some(proof),
                                    execute,
                                )
                            },
                        )
                        .unwrap_or_else(|| {
                            let hardware = manager.hardware().unwrap();
                            configure_with_fallback(
                                &hardware,
                                manager.applied().unwrap().revision,
                                request,
                                mode,
                                |request, phase| {
                                    policy.configure_exact_with(
                                        &runtime.outputs,
                                        || runtime.topology_epoch(),
                                        &manager,
                                        request,
                                        phase,
                                        operation,
                                        None,
                                        execute,
                                    )
                                },
                                || operation.is_current(),
                                || false,
                            )
                        });
                        if mode == ConfigureMode::TestOnly
                            && result.succeeded
                            && let Some(hook) = after_test.take()
                        {
                            ev.post(move |_| hook());
                        }
                        result
                    }
                })),
                None,
            );
            let configurator = DisplayConfigurator::new(native.clone());
            Self {
                cards,
                log,
                session,
                runtime,
                policy,
                hardware,
                request,
                after_test,
                _delegate: native,
                configurator,
            }
        }
        fn lose(&self, i: usize) {
            self.cards[i].writer.send(&[1, 2, 3]).unwrap();
            self.cards[i].main.event_loop().dispatch().unwrap();
            assert!(self.cards[i].source.take_error().is_some());
        }
        fn apply(&self, probe: bool) -> ConfigurationResult {
            let out = Rc::new(RefCell::new(None));
            let done = out.clone();
            let callback = Box::new(move |r| {
                done.replace(Some(r));
            });
            if probe {
                let proof = ReprobeReceipt::bound(
                    &self.hardware,
                    &self.runtime.outputs,
                    self.runtime.topology_epoch(),
                );
                self.configurator.apply_reprobe(
                    &self.hardware,
                    1,
                    &self.request,
                    Some(proof),
                    callback,
                );
            } else {
                self.configurator
                    .apply(&self.hardware, 1, &self.request, callback);
            }
            let deadline = Instant::now() + Duration::from_secs(2);
            while out.borrow().is_none() {
                self.cards[0].main.event_loop().dispatch().unwrap();
                assert!(Instant::now() < deadline);
            }
            out.take().unwrap()
        }
        fn enabled(&self, i: usize) -> bool {
            self.runtime.outputs.heads()[i]
                .output
                .runtime
                .inspect(|d| d.enabled())
                .unwrap()
        }
        fn disables(&self, i: usize) -> usize {
            self.cards[i]
                .device
                .ops
                .borrow()
                .iter()
                .filter(|op| **op == FileOp::Disable)
                .count()
        }
    }

    #[test]
    fn terminal_reprobe_rescue_real_posted_test_commit_and_eventful_healthy_frame() {
        for terminal in [0, 1] {
            let f = Fixture::new();
            f.lose(terminal);
            let result = f.apply(true);
            assert!(result.succeeded && result.degraded, "{:?}", result.error);
            let healthy = 1 - terminal;
            let selected = result.selected.unwrap();
            assert_eq!(selected.primary, DisplayId::new(format!("head{healthy}")));
            assert!(selected.displays[healthy].enabled && !selected.displays[terminal].enabled);
            assert!(selected.placements.is_empty() && selected.mirror_groups.is_empty());
            assert!(f.enabled(healthy) && !f.enabled(terminal));
            assert_eq!(f.disables(terminal), 1, "real acknowledged B disable");
            assert!(f.log.borrow().contains(&(terminal, 0, true)));
            let heads = f.runtime.outputs.heads();
            heads[healthy]
                .output
                .runtime
                .schedule_frame(Reason::Scene, true);
            let deadline = Instant::now() + Duration::from_secs(2);
            while !f
                .log
                .borrow()
                .iter()
                .any(|(i, t, ok)| *i == healthy && *t != 0 && *ok)
            {
                f.cards[healthy].main.event_loop().dispatch().unwrap();
                assert!(Instant::now() < deadline, "healthy next page flip");
                std::thread::sleep(Duration::from_millis(1));
            }
            let frame = heads[healthy]
                .output
                .runtime
                .inspect(|driver| driver.frames().pending_frame())
                .unwrap()
                .expect("actual pending healthy frame");
            f.cards[healthy].flip(&heads[healthy], frame);
            assert!(
                heads[healthy]
                    .output
                    .runtime
                    .inspect(|driver| driver.frames().pending_frame() != Some(frame)
                        && driver.token_for_frame(frame).is_none()
                        && driver.frames().scanout_frame() == Some(frame))
                    .unwrap(),
                "matching page-flip receipt retires the token"
            );
            assert!(
                !f.log
                    .borrow()
                    .iter()
                    .any(|(i, t, _)| *i == terminal && *t != 0)
            );
        }
    }

    #[test]
    fn terminal_reprobe_rescue_does_not_apply_to_startup_user_or_removed_peer() {
        let f = Fixture::new();
        f.lose(1);
        let baseline = f.cards.each_ref().map(|c| c.device.ops.borrow().len());
        let result = f.apply(false);
        assert!(!result.succeeded && !result.degraded);
        assert_eq!(result.error.code, DisplayErrorCode::StaleConfiguration);
        assert!(
            result
                .error
                .message
                .contains("ordinary configuration has no page-flip reader"),
            "{:?}",
            result.error
        );
        assert_eq!(
            f.cards.each_ref().map(|c| c.device.ops.borrow().len()),
            baseline
        );
        assert!(f.log.borrow().is_empty());
        let f = Fixture::new();
        f.lose(1);
        f.cards[1].source.stop_removed_device();
        let result = f.apply(true);
        assert!(!result.succeeded && !result.degraded);
        assert!(f.log.borrow().is_empty());
        let f = Fixture::new();
        f.lose(1);
        f.policy.borrow_mut().startup_cover_showing = true;
        let result = f.apply(true);
        assert!(!result.succeeded && !result.degraded);
        assert!(f.log.borrow().is_empty());
    }

    #[test]
    fn terminal_reprobe_rescue_requires_exactly_one_terminal_reader() {
        let f = Fixture::new();
        f.lose(0);
        f.lose(1);
        let result = f.apply(true);
        assert!(!result.succeeded && !result.degraded);
        assert!(f.log.borrow().is_empty());
        let f = Fixture::new();
        let result = f.apply(true);
        assert!(
            result.succeeded && !result.degraded,
            "ordinary two-live-head restoration: {:?}",
            result.error
        );
        assert!(f.enabled(0) && f.enabled(1));
        assert_eq!(f.disables(0) + f.disables(1), 0);
    }

    #[test]
    fn terminal_reprobe_rescue_commit_revalidates_lifecycle_reader_bound_head_and_power() {
        for invalidation in 0..5 {
            let f = Fixture::new();
            f.lose(1);
            let s = f.session.clone();
            let runtime = f.runtime.clone();
            let reader = f.cards[1].source.clone();
            let a_reader = f.cards[0].source.clone();
            let a_writer = f.cards[0].writer.try_clone().unwrap();
            let a_loop = f.cards[0].main.event_loop().clone();
            let policy = f.policy.clone();
            f.after_test.set(Some(Box::new(move || match invalidation {
                0 => {
                    s.set_sleeping(true);
                    s.set_sleeping(false);
                }
                1 => reader.stop_removed_device(),
                2 => {
                    let mut heads = runtime.outputs.heads();
                    heads.reverse();
                    runtime.outputs.replace_heads(heads);
                    runtime.rebind_head_subscriptions();
                }
                3 => {
                    policy.borrow_mut().power_states.insert(
                        DisplayId::new("head0"),
                        crate::display::native_display_delegate::PowerState::Off,
                    );
                }
                4 => {
                    a_writer.send(&[1, 2, 3]).unwrap();
                    a_loop.dispatch().unwrap();
                    assert!(a_reader.take_error().is_some());
                }
                _ => unreachable!(),
            })));
            let result = f.apply(true);
            assert!(
                !result.succeeded && result.error.code == DisplayErrorCode::StaleConfiguration,
                "{invalidation}: {:?}",
                result.error
            );
            assert!(
                f.log.borrow().is_empty(),
                "no COMMIT after proof revocation"
            );
        }
    }

    #[test]
    fn terminal_reprobe_rescue_rejected_peer_disable_compensates_accepted_healthy_modeset() {
        let f = Fixture::new();
        f.lose(1);
        let peer = f.cards[1].device.clone();
        f.after_test
            .set(Some(Box::new(move || peer.reject.set(true))));
        let result = f.apply(true);
        assert!(!result.succeeded);
        assert!(!f.enabled(0) && !f.enabled(1));
        assert_eq!(*f.log.borrow(), [(0, 0, true), (1, 0, false), (0, 0, true)]);
        assert_eq!(f.disables(0), 1, "actual rollback A disable");
    }

    #[test]
    fn terminal_reprobe_rescue_forward_loss_does_not_revoke_existing_rollback() {
        let f = Fixture::new();
        f.lose(1);
        let peer = f.cards[1].source.clone();
        f.cards[0]
            .device
            .after_commit
            .set(Some(Box::new(move || peer.stop_removed_device())));
        let result = f.apply(true);
        assert!(!result.succeeded);
        assert_eq!(*f.log.borrow(), [(0, 0, true), (0, 0, true)]);
        assert_eq!(
            f.disables(0),
            1,
            "actual rollback despite lost forward proof"
        );
        assert!(!f.enabled(0) && !f.enabled(1));
    }

    #[test]
    fn terminal_reprobe_rescue_does_not_erase_accepted_disable_on_later_reader_state() {
        let f = Fixture::new();
        f.lose(1);
        let peer = f.cards[1].source.clone();
        f.cards[1]
            .device
            .after_commit
            .set(Some(Box::new(move || peer.stop_removed_device())));
        let result = f.apply(true);
        assert!(result.succeeded && result.degraded, "{:?}", result.error);
        assert!(f.enabled(0) && !f.enabled(1));
        assert_eq!(f.disables(1), 1);
        assert!(f.log.borrow().contains(&(1, 0, true)));
    }
}
