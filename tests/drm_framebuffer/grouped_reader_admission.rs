// SPDX-License-Identifier: BSD-3-Clause
use super::*;
use lawn_compositor::{
    backend::drm::{
        composited_buffer::CompositedBuffer, scene_output_host::CompositedTarget,
        submitted_frame::CompositedFrameStorage,
    },
    render::egl_renderer::EglRenderer,
};
pub(super) type Log = Rc<RefCell<Vec<&'static str>>>;
pub(super) struct Storage(pub(super) Log, pub(super) &'static str);
impl CompositedFrameStorage for Storage {}
impl Drop for Storage {
    fn drop(&mut self) {
        self.0.borrow_mut().push(self.1);
    }
}
pub(super) struct Target(pub(super) Log, pub(super) &'static str);
impl CompositedTarget for Target {
    fn begin(&mut self, _: &mut EglRenderer) -> bool {
        false
    }
    fn finish(&mut self, _: &mut EglRenderer) -> (bool, Option<CompositedBuffer>) {
        (false, None)
    }
}
impl Drop for Target {
    fn drop(&mut self) {
        self.0.borrow_mut().push(self.1);
    }
}
pub(super) struct Host {
    pub(super) inner: DrawHost,
    pub(super) target: Box<dyn CompositedTarget>,
    pub(super) log: Log,
}
impl OutputDrawHost for Host {
    fn render_attempt(
        &mut self,
        req: DrawRequest,
        prepared: &mut bool,
        controller: &mut ScanoutController,
    ) -> Option<PreparedFrame> {
        let mut result = self.inner.render_attempt(req, prepared, controller)?;
        result.composited = Some(Box::new(Storage(self.log.clone(), "drop old buffer")));
        Some(result)
    }
    fn can_replace_composited_target(&self) -> bool {
        true
    }
    fn replace_composited_target(&mut self, target: Box<dyn CompositedTarget>) {
        self.log.borrow_mut().push("replace target");
        self.target = target;
    }
}

use lawn_compositor::{
    backend::drm::{
        drm_output_configuration::GroupedConfigurationResult,
        drm_output_discovery::NativeOutputConfig,
        scene_output_host::{PreparedCompositedTarget, SceneDrawSettings},
    },
    compositor::{fence_watch::SurfaceDispatcher, output::Output},
    display::{
        display_types::DisplayId,
        native_configuration::{
            NativeConfigurationOptions, NativeModeChange, PreparedNativeMode,
            configure_output_targets,
        },
        native_initial_outputs::{NativeBoundHead, NativeInitialOutputs, NativeOutputDevice},
        native_scene_output::SceneOutputBinding,
        output_frame_binding::{FrameTokens, OutputFrameBinding},
    },
    scene::scene::Scene,
};

struct Pair {
    outputs: NativeInitialOutputs,
    cards: [NativeRuntimeFixture; 2],
    logs: [Log; 2],
    prepared: Cell<usize>,
}
impl Pair {
    fn new() -> Self {
        let logs: [Log; 2] = Default::default();
        let cards = logs.each_ref().map(|log| {
            NativeRuntimeFixture::new(Host {
                inner: DrawHost::default(),
                target: Box::new(Target(log.clone(), "drop old target")),
                log: log.clone(),
            })
        });
        let heads = cards
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let name = format!("head{i}");
                let scene = Scene::default();
                let binding = OutputFrameBinding::new(
                    SurfaceDispatcher::with_surface_container(
                        c.main.event_loop().clone(),
                        scene.root(),
                    ),
                    &c.runtime,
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
                NativeBoundHead {
                    config: RefCell::new(NativeOutputConfig {
                        scanout: commit_config(),
                        primary_plane_id: PRIMARY,
                        mode: native_test_mode(),
                        modes: vec![native_test_mode()],
                        name: name.clone(),
                        edid: vec![],
                        port_path: name.clone(),
                        physical_size_mm: SIZE,
                        subpixel: drm::control::connector::SubPixel::HorizontalRgb,
                        plane_properties: plane_props(true),
                        allow_hdr: false,
                    }),
                    carried_frame: RefCell::default(),
                    device: NativeOutputDevice {
                        key: name.clone(),
                        path: name,
                        driver: "recording".into(),
                        foreign_renderer: false,
                        format: XRGB,
                    },
                    output: SceneOutputBinding {
                        runtime: c.runtime.clone(),
                        binding,
                        settings: Rc::new(SceneDrawSettings::default()),
                        native_hdr: None,
                    },
                    cursor_sink: Rc::new(c.runtime.clone()),
                }
            })
            .collect();
        let pair = Self {
            outputs: NativeInitialOutputs::new(heads),
            cards,
            logs,
            prepared: Cell::new(0),
        };
        for c in &pair.cards {
            assert!(c.runtime.enable().unwrap());
            c.flip(1, 1);
            assert_eq!(
                c.runtime.inspect(|d| d.frames().scanout_frame()).unwrap(),
                Some(1)
            );
        }
        pair
    }
    fn change(&self, i: usize) -> NativeModeChange {
        NativeModeChange {
            display: DisplayId::new(format!("head{i}")),
            mode: native_test_mode(),
            enabled: true,
            blanked: false,
            hdr: false,
            reference_white: 250,
        }
    }
    fn configure(
        &self,
        changes: &[NativeModeChange],
        test_only: bool,
        valid: impl Fn() -> bool,
    ) -> GroupedConfigurationResult {
        configure_output_targets(
            &self.outputs,
            changes,
            NativeConfigurationOptions {
                test_only,
                ..Default::default()
            },
            valid,
            |head, change, _, park, _| {
                self.prepared.set(self.prepared.get() + 1);
                let index = usize::from(head.device.key == "head1");
                let log = &self.logs[index];
                let driver = head
                    .output
                    .runtime
                    .inspect(|d| {
                        let reservation = d
                            .reserve_configuration(
                                change.mode,
                                change.enabled,
                                change.blanked,
                                change.reference_white,
                                None,
                            )
                            .unwrap();
                        d.complete_configuration(
                            reservation,
                            change.enabled.then(|| CompositedBuffer {
                                primary: composed(80 + index as u32),
                                storage: Box::new(Storage(log.clone(), "drop candidate buffer")),
                            }),
                        )
                        .unwrap()
                    })
                    .unwrap();
                Ok(PreparedNativeMode {
                    driver: Some(driver),
                    target: change.enabled.then(|| {
                        PreparedCompositedTarget::egl(Box::new(Target(
                            log.clone(),
                            "drop candidate target",
                        )))
                    }),
                    carried: None,
                    park,
                })
            },
        )
    }
    fn fault(&self, i: usize) -> impl FnOnce() + 'static {
        let c = &self.cards[i];
        let writer = c.writer.try_clone().unwrap();
        let event_loop = c.main.event_loop().clone();
        let source = c._source.clone();
        move || {
            writer.send(&[1, 2, 3]).unwrap();
            event_loop.dispatch().unwrap();
            assert!(source.take_error().is_some());
        }
    }
    fn counts(&self) -> [(usize, usize); 2] {
        self.cards
            .each_ref()
            .map(|c| (tests(&c.device).len(), commits(&c.device).len()))
    }
    fn assert_old(&self, i: usize) {
        assert_eq!(
            self.cards[i]
                .runtime
                .inspect(|d| d.frames().scanout_frame())
                .unwrap(),
            Some(1)
        );
        assert!(!self.logs[i].borrow().contains(&"drop old buffer"));
    }
}

#[test]
fn terminal_reader_refuses_whole_ordinary_group_before_preparation_but_not_healthy_card() {
    let p = Pair::new();
    p.fault(1)();
    let before = p.counts();
    for test_only in [true, false] {
        let result = p.configure(&[p.change(0), p.change(1)], test_only, || true);
        assert_eq!(result.status, DrmCommitStatus::Invalidated);
        assert_eq!(p.prepared.get(), 0);
        assert_eq!(p.counts(), before);
        p.assert_old(0);
        p.assert_old(1);
    }
    assert!(p.configure(&[p.change(0)], false, || true).succeeded());
    assert_eq!(p.counts()[1], before[1]);
    p.assert_old(1);
}

#[test]
fn terminal_reader_in_final_test_rejects_without_issuing_any_real_batch() {
    for test_only in [true, false] {
        let p = Pair::new();
        let before = p.counts();
        *p.cards[1].device.test_hook.borrow_mut() = Some(Box::new(p.fault(0)));
        let result = p.configure(&[p.change(0), p.change(1)], test_only, || true);
        assert_eq!(result.status, DrmCommitStatus::Invalidated);
        assert_eq!(p.counts(), before.map(|(test, commit)| (test + 1, commit)));
        p.assert_old(0);
        p.assert_old(1);
    }
}

#[test]
fn reader_loss_after_first_real_batch_preserves_receipts_and_separate_compensation_authority() {
    for (revoke, rollback_ok) in [(false, true), (false, false), (true, true)] {
        let p = Pair::new();
        let before = p.counts();
        p.cards[0]
            .device
            .real_results
            .borrow_mut()
            .extend([true, rollback_ok]);
        let fault = RefCell::new(Some(p.fault(0)));
        let valid = || {
            if commits(&p.cards[0].device).len() > before[0].1 {
                if let Some(fault) = fault.borrow_mut().take() {
                    fault();
                }
                return !revoke;
            }
            true
        };
        let result = p.configure(&[p.change(0), p.change(1)], false, valid);
        let restored = !revoke && rollback_ok;
        assert_eq!(
            result.status,
            if restored {
                DrmCommitStatus::Invalidated
            } else {
                DrmCommitStatus::RollbackFailed
            }
        );
        assert_eq!(
            (result.batches[0].committed, result.batches[0].restored),
            (true, restored)
        );
        assert!(!result.batches[1].committed);
        assert_eq!(
            p.counts()[0],
            (before[0].0 + 1, before[0].1 + 1 + usize::from(!revoke))
        );
        assert_eq!(p.counts()[1], (before[1].0 + 1, before[1].1));
        p.assert_old(1);
        if restored {
            p.assert_old(0);
        } else {
            assert_eq!(
                p.cards[0]
                    .runtime
                    .inspect(|d| d.frames().retained_planes().unwrap()[0].framebuffer_id)
                    .unwrap(),
                80
            );
            assert!(!p.logs[0].borrow().contains(&"drop candidate buffer"));
        }
    }
}

#[test]
fn terminal_reader_does_not_block_tokenless_disabled_blanked_or_secure_configuration() {
    for (enabled, blanked, secure) in [
        (false, false, false),
        (true, true, false),
        (true, false, true),
    ] {
        let p = Pair::new();
        p.cards[0].runtime.set_secure_scanout(secure);
        p.fault(0)();
        let before = commits(&p.cards[0].device).len();
        let c = NativeModeChange {
            enabled,
            blanked,
            ..p.change(0)
        };
        let result = p.configure(&[c], false, || true);
        assert!(result.succeeded(), "{result:?}");
        assert!(result.batches[0].committed);
        let after = commits(&p.cards[0].device);
        assert!(after.len() > before);
        assert!(
            after[before..]
                .iter()
                .all(|(_, flags, token, _)| flags & FLIP_EVENT == 0 && *token == 0)
        );
    }
}
