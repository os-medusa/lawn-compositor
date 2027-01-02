//! A shared, deterministic FramePlan workload with actual software GPU targets.
//! KMS/flip cookies come from the existing recording DRM fixture, not devices.
use super::{NativeRuntimeFixture, Reason, SIZE, commits, composed, no_color_config};
use glow::HasContext;
use lawn_compositor::{
    backend::drm::{
        composited_buffer::CompositedBuffer,
        scene_output_host::{
            CompositedTarget, NativeFrameRenderer, SceneDrawCallbacks, SceneDrawSettings,
        },
        submitted_frame::CompositedFrameStorage,
    },
    compositor::{
        fence_watch::SurfaceDispatcher,
        output::{Output, OutputTransform, OutputView},
        shm_pool::ShmPool,
        surface::SurfaceBuffer,
    },
    core::main_loop::MainLoop,
    display::{
        display_manager::DisplayManager,
        native_scene_output::{SceneOutputBinding, SceneOutputContext},
        output_frame_binding::FrameTokens,
    },
    render::{
        egl_context::EglContext,
        egl_render_target::EglRenderTarget,
        egl_renderer::EglRenderer,
        output_render_context::OutputRenderContext,
        renderer::{Color, Renderer},
        texture::{PixelFormat, Texture},
    },
    scene::{node_behavior::ColorNode, scene::Scene},
};
use lawn_toolkit::base::geometry::{Point, Rect, Size};
use std::{
    cell::{Cell, RefCell},
    io::Write,
    rc::Rc,
    time::Duration,
};

#[derive(Default)]
struct Observation<const N: usize = 2> {
    begins: Cell<u64>,
    contexts: RefCell<Vec<OutputRenderContext>>,
    final_tokens: RefCell<Vec<u64>>,
    // Exact device-space sample pixels from every completed software frame.
    pixels: RefCell<Vec<[u32; N]>>,
    callbacks: Cell<u64>,
    // Optional test observation tied to a successfully finished real frame.
    after_frame: RefCell<Option<Rc<dyn Fn(usize)>>>,
}

// This storage denotes an accepted *recording* KMS frame. The EGL pbuffer is
// not a scanout BO; no framebuffer, export or physical GPU is asserted.
struct LocalEglStorage;
impl CompositedFrameStorage for LocalEglStorage {}
struct EglTarget<const N: usize = 2> {
    context: Rc<EglContext>,
    target: Rc<RefCell<EglRenderTarget>>,
    observed: Rc<Observation<N>>,
    samples: [(i32, i32); N],
}
impl<const N: usize> CompositedTarget for EglTarget<N> {
    fn capture_transition(
        &mut self,
        renderer: &mut EglRenderer,
        context: OutputRenderContext,
        paint: &mut dyn FnMut(&mut EglRenderer),
    ) -> Option<Box<dyn Texture>> {
        // Same actual native offscreen path as the existing CountingTarget.
        renderer
            .capture_transition_texture(self.target.clone(), context, paint)
            .map(|texture| texture as Box<dyn Texture>)
    }

    fn begin(&mut self, renderer: &mut EglRenderer) -> bool {
        let context = renderer.state().output_context().clone();
        let ok = renderer.begin_frame(self.target.clone());
        if ok {
            self.observed.begins.set(self.observed.begins.get() + 1);
            self.observed.contexts.borrow_mut().push(context);
        }
        ok
    }
    #[allow(unsafe_code)]
    fn finish(&mut self, renderer: &mut EglRenderer) -> (bool, Option<CompositedBuffer>) {
        let gl = self.context.gl().unwrap();
        let mut pixels = [0; N];
        for (index, (x, y)) in self.samples.into_iter().enumerate() {
            let mut rgba = [0; 4];
            // SAFETY: the real EGL target is current and the 1x1 RGBA
            // destination is owned and exactly four bytes.
            unsafe {
                gl.read_pixels(
                    x,
                    SIZE.height - y - 1,
                    1,
                    1,
                    glow::RGBA,
                    glow::UNSIGNED_BYTE,
                    glow::PixelPackData::Slice(Some(&mut rgba)),
                );
                assert_eq!(gl.get_error(), glow::NO_ERROR);
            }
            pixels[index] = u32::from_be_bytes([rgba[3], rgba[0], rgba[1], rgba[2]]);
        }
        let final_token = renderer.state().output_context().frame;
        if !renderer.end_frame(&self.target) {
            return (false, None);
        }
        self.observed.final_tokens.borrow_mut().push(final_token);
        let count = {
            let mut frames = self.observed.pixels.borrow_mut();
            frames.push(pixels);
            frames.len()
        };
        if let Some(observe) = self.observed.after_frame.borrow().as_ref() {
            observe(count - 1);
        }
        (
            true,
            Some(CompositedBuffer {
                primary: composed(55 + count as u32),
                storage: Box::new(LocalEglStorage),
            }),
        )
    }
}

#[cfg(feature = "vulkan")]
mod vk_target {
    use super::*;
    use lawn_compositor::{
        backend::drm::scene_output_host::{DrawCompletion, FrameFinish},
        render::{
            output_scheduler::monotonic_now, vulkan_device::VulkanDevice,
            vulkan_image::VulkanTarget, vulkan_renderer::VulkanRenderer,
        },
    };
    struct LocalVkStorage {
        _target: Rc<VulkanTarget>,
    }
    impl CompositedFrameStorage for LocalVkStorage {}
    pub(super) struct VkTarget {
        pub device: Rc<VulkanDevice>,
        pub recording: Option<Rc<VulkanTarget>>,
        pub observed: Rc<Observation>,
        pub samples: [(i32, i32); 2],
    }
    impl VkTarget {
        fn complete(&mut self, renderer: &mut VulkanRenderer) -> FrameFinish {
            let target = self
                .recording
                .take()
                .expect("actual local recording target");
            let final_token = renderer.state().output_context().frame;
            let bitmap = renderer
                .finish_frame_readback()
                .expect("actual Vulkan fence and readback");
            assert!(!target.busy());
            assert!(!renderer.in_frame());
            assert!(!renderer.frame_failed());
            self.observed.final_tokens.borrow_mut().push(final_token);
            let mut frames = self.observed.pixels.borrow_mut();
            frames.push(self.samples.map(|(x, y)| bitmap.pixel(x, y)));
            FrameFinish {
                swapped: true,
                buffer: Some(CompositedBuffer {
                    primary: composed(55 + frames.len() as u32),
                    storage: Box::new(LocalVkStorage { _target: target }),
                }),
                // Already proved actual local GPU completion, no invented SyncFD.
                completion: DrawCompletion {
                    drawn_at: Some(monotonic_now()),
                    ..Default::default()
                },
            }
        }
    }
    impl CompositedTarget<VulkanRenderer> for VkTarget {
        fn begin(&mut self, renderer: &mut VulkanRenderer) -> bool {
            assert!(Rc::ptr_eq(renderer.device(), &self.device));
            // Never render into the storage retained by the recording KMS
            // ledger. Separate local images, not a claimed native scanout pool.
            let target = VulkanTarget::new(&self.device, SIZE).expect("real local Vk image");
            let context = renderer.state().output_context().clone();
            if !renderer.begin_frame(target.clone()) {
                return false;
            }
            self.recording = Some(target);
            self.observed.begins.set(self.observed.begins.get() + 1);
            self.observed.contexts.borrow_mut().push(context);
            true
        }
        fn finish(&mut self, renderer: &mut VulkanRenderer) -> (bool, Option<CompositedBuffer>) {
            let frame = self.complete(renderer);
            (frame.swapped, frame.buffer)
        }
        fn finish_with_completion(&mut self, renderer: &mut VulkanRenderer) -> FrameFinish {
            self.complete(renderer)
        }
    }
}

fn shm(bgra: [u8; 4]) -> Rc<dyn SurfaceBuffer> {
    let mut file = std::fs::File::from(
        rustix::fs::memfd_create("lawn-stage2-shm", rustix::fs::MemfdFlags::CLOEXEC).unwrap(),
    );
    let pixels = bgra.repeat(8 * 8);
    file.write_all(&pixels).unwrap();
    let pool = ShmPool::create(file.into(), pixels.len() as i32).unwrap();
    Rc::new(
        pool.create_buffer(Size::new(8, 8), 0, 32, PixelFormat::Bgra8888)
            .unwrap(),
    )
}

// Dispatch actual event-loop work, then acknowledge only exact outstanding
// recording KMS cookies. No synthetic animation frames or clock advances.
fn dispatch_recorded_outputs(outputs: &[NativeRuntimeFixture]) {
    for output in outputs {
        output.main.event_loop().dispatch().unwrap();
        if let Some(frame) = output
            .runtime
            .inspect(|driver| driver.frames().pending_frame())
            .unwrap()
        {
            let sequence = output
                .runtime
                .inspect(|driver| driver.statistics().last_kernel_sequence)
                .unwrap()
                + 1;
            output.flip(frame, sequence);
        }
        assert!(output.runtime.take_error().is_none());
    }
}

// Allow warm-up/reentrant source posts to settle; no deadline/watts/physical
// performance conclusion is drawn from this loop.
fn quiesce(outputs: &[NativeRuntimeFixture]) {
    let mut quiet = 0;
    for _ in 0..500 {
        dispatch_recorded_outputs(outputs);
        if outputs.iter().all(|output| {
            output.runtime.wakeup_armed().is_none() && output.runtime.timeout_armed().is_none()
        }) {
            quiet += 1;
            if quiet == 3 {
                return;
            }
        } else {
            quiet = 0;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let pending: Vec<_> = outputs
        .iter()
        .map(|output| {
            let clock = (
                output.runtime.wakeup_armed(),
                output.runtime.timeout_armed(),
            );
            output
                .runtime
                .inspect(|driver| {
                    (
                        clock,
                        driver.enabled(),
                        driver.blanked(),
                        driver.scheduler().state(),
                        driver.scheduler().deadline(),
                        driver.frames().pending_frame(),
                        driver.frames().queued_frame(),
                        driver.statistics(),
                        driver.scheduler().stats().clone(),
                    )
                })
                .unwrap()
        })
        .collect();
    panic!("recording native frame workload did not settle: {pending:?}");
}

#[derive(Clone, Debug)]
struct Counts {
    renders: u64,
    kms: u64,
    normal: u64,
    complete: u64,
    target_begins: u64,
    target_finishes: u64,
    mock_commits: u64,
    callbacks: u64,
    requests: u64,
    skips: u64,
    // Idle, callback-only, present plan counts, not inferred from GPU work.
    plans: [u64; 3],
    probes: u64,
    suppressed: u64,
}
impl Counts {
    fn gpu(&self) -> [u64; 7] {
        [
            self.renders,
            self.kms,
            self.normal,
            self.complete,
            self.target_begins,
            self.target_finishes,
            self.mock_commits,
        ]
    }
}
fn snapshot(
    backend: &str,
    phase: &str,
    outputs: &[NativeRuntimeFixture; 2],
    observations: &[Rc<Observation>; 2],
) -> [Counts; 2] {
    [0, 1].map(|index| {
        let output = &outputs[index];
        let observed = &observations[index];
        let (stats, scheduling, line) = output.runtime.inspect(|driver| (
            driver.statistics(), driver.scheduler().stats().clone(),
            driver.stats_line(if index == 0 { "stage2-left" } else { "stage2-right" }),
        )).unwrap();
        let c = Counts {
            renders: stats.renders,
            kms: stats.kms_commits,
            normal: stats.normal_commits,
            complete: stats.unique_completions,
            target_begins: observed.begins.get(),
            target_finishes: observed.pixels.borrow().len() as u64,
            mock_commits: commits(&output.device).len() as u64,
            callbacks: observed.callbacks.get(),
            requests: scheduling.requests,
            skips: scheduling.skips,
            plans: [stats.frame_plans.idle, stats.frame_plans.callbacks_only, stats.frame_plans.present],
            probes: stats.demand_probes,
            suppressed: stats.demand_suppressed,
        };
        println!("LAWN_STAGE2_STATS {backend} {phase} target-begins {} target-finishes {} frame-callbacks {} mock-commits {} {line}", c.target_begins, c.target_finishes, c.callbacks, c.mock_commits);
        c
    })
}
fn assert_delta(old: &Counts, new: &Counts, gpu: u64, callbacks: u64) {
    for (before, after) in old.gpu().into_iter().zip(new.gpu()) {
        assert_eq!(after, before + gpu, "{old:?} -> {new:?}");
    }
    assert_eq!(new.callbacks, old.callbacks + callbacks);
}

// A suppressed source hint is not an accepted scheduler request or a wake.
// Verify the post-source-turn counters inside libtest as well as offline logs.
fn assert_no_wake(old: &Counts, new: &Counts, source_hint: bool) {
    assert_eq!(
        new.requests, old.requests,
        "unaffected output request: {old:?} -> {new:?}"
    );
    assert_eq!(
        new.skips, old.skips,
        "unaffected output skip: {old:?} -> {new:?}"
    );
    assert_eq!(
        new.plans, old.plans,
        "unaffected output plan: {old:?} -> {new:?}"
    );
    if source_hint {
        assert!(new.probes > old.probes, "unaffected output was not checked");
        assert!(
            new.suppressed > old.suppressed,
            "unaffected demand was not positively suppressed"
        );
    } else {
        assert_eq!(new.probes, old.probes);
        assert_eq!(new.suppressed, old.suppressed);
    }
}

fn workload<R: NativeFrameRenderer, T: CompositedTarget<R> + 'static>(
    backend: &str,
    renderer: Rc<RefCell<R>>,
    target: impl Fn(Rc<Observation>) -> T,
) {
    let main_left = MainLoop::new().unwrap();
    let main_right = MainLoop::new().unwrap();
    let scene = Rc::new(Scene::default());
    scene.set_size(Size::new(SIZE.width * 2, SIZE.height));
    let compositor =
        SurfaceDispatcher::with_surface_container(main_left.event_loop().clone(), scene.root());
    let models = [0, 1].map(|index| Output {
        name: if index == 0 {
            "stage2-left".into()
        } else {
            "stage2-right".into()
        },
        display_id: format!("stage2-{index}"),
        position: Point::new(index as i32 * SIZE.width, 0),
        pixel_size: SIZE,
        ..Default::default()
    });
    let observations = [0, 1].map(|_| Rc::new(Observation::default()));
    let initial = [shm([0, 0, 255, 255]), shm([255, 0, 0, 255])];
    let ids = compositor
        .mutate(|tree| {
            tree.set_output_views(
                models
                    .iter()
                    .map(|model| OutputView {
                        id: model.display_id.clone(),
                        wayland_name: model.name.clone(),
                        bounds: model.logical_bounds(),
                        scale: model.scale,
                    })
                    .collect(),
            );
            [0, 1].map(|index| {
                let id = tree.create_surface();
                tree.set_surface_position(id, Point::new(index as i32 * SIZE.width + 6, 5));
                let surface = tree.surface_mut(id).unwrap();
                surface.attach(Some(&initial[index]), Point::default());
                surface.damage_buffer(Rect::from(Size::new(8, 8)));
                tree.commit(id);
                id
            })
        })
        .unwrap();
    let manager = Rc::new(DisplayManager::default());
    let tokens = Rc::new(FrameTokens::default());
    let bind = |main, index: usize| {
        NativeRuntimeFixture::new_with(main, no_color_config(), |mut driver, event_loop| {
            // Compare composition, not promotion/native scanout support.
            driver = driver.without_plane_promotion();
            let bound = SceneOutputBinding::new(
                driver,
                target(observations[index].clone()),
                &SceneOutputContext {
                    renderer: renderer.clone(),
                    scene: scene.clone(),
                    manager: manager.clone(),
                    compositor: compositor.clone(),
                    tokens: tokens.clone(),
                    event_loop,
                },
                models[index].clone(),
                Rc::new(SceneDrawSettings::default()),
                SceneDrawCallbacks::default(),
                false,
            )
            .unwrap();
            (bound.runtime.clone(), bound)
        })
    };
    let (left, left_binding) = bind(main_left, 0);
    let (right, right_binding) = bind(main_right, 1);
    let outputs = [left, right];
    let _bindings = [left_binding, right_binding];
    for output in &outputs {
        assert!(output.runtime.enable().unwrap());
        output.flip(1, 1);
    }
    // Startup forced repaint is intentionally outside steady-state deltas.
    for output in &outputs {
        output.runtime.schedule_frame(Reason::Scene, false);
    }
    quiesce(&outputs);
    assert!(initial.iter().all(|buffer| buffer.buffer().is_released()));
    assert_eq!(
        *observations[0].pixels.borrow().last().unwrap(),
        [0xffff0000; 2]
    );
    assert_eq!(
        *observations[1].pixels.borrow().last().unwrap(),
        [0xff0000ff; 2]
    );
    for index in 0..2 {
        assert!(observations[index].contexts.borrow().iter().all(|context| {
            context.output_id == models[index].name
                && context.logical_viewport == models[index].logical_bounds()
                && context.native_target_size == models[index].pixel_size
                && context.native_content_rect == models[index].native_content_rect
                && context.scale == models[index].render_scale
                && context.transform == models[index].transform as u32
        }));
    }
    let baseline = snapshot(backend, "settled", &outputs, &observations);
    quiesce(&outputs);
    let idle = snapshot(backend, "idle", &outputs, &observations);
    for index in 0..2 {
        assert_delta(&baseline[index], &idle[index], 0, 0);
        assert_no_wake(&baseline[index], &idle[index], false);
    }

    // An explicit spurious Scene wake exercises the FramePlan Idle branch;
    // it is not the same as a continuously rearming output.
    outputs[0].runtime.schedule_frame(Reason::Scene, false);
    quiesce(&outputs);
    let spurious = snapshot(backend, "explicit-idle", &outputs, &observations);
    for index in 0..2 {
        assert_delta(&idle[index], &spurious[index], 0, 0);
    }
    assert_eq!(spurious[0].requests, idle[0].requests + 1);
    assert_eq!(spurious[0].skips, idle[0].skips + 1);
    assert_eq!(
        spurious[0].plans,
        [idle[0].plans[0] + 1, idle[0].plans[1], idle[0].plans[2]]
    );
    assert_no_wake(&idle[1], &spurious[1], false);

    let callback = observations[0].clone();
    compositor
        .mutate(|tree| {
            tree.surface_mut(ids[0])
                .unwrap()
                .request_frame_callback(move |when| {
                    if when.is_some() {
                        callback.callbacks.set(callback.callbacks.get() + 1);
                    }
                });
            tree.commit(ids[0]);
        })
        .unwrap();
    quiesce(&outputs);
    let callbacks = snapshot(backend, "callback-left", &outputs, &observations);
    assert_delta(&spurious[0], &callbacks[0], 0, 1);
    assert_delta(&spurious[1], &callbacks[1], 0, 0);
    assert!(callbacks[0].requests > spurious[0].requests);
    assert_eq!(callbacks[0].plans[1], spurious[0].plans[1] + 1);
    assert_eq!(callbacks[0].plans[2], spurious[0].plans[2]);
    assert_no_wake(&spurious[1], &callbacks[1], true);

    let presentation = [0, 1].map(|_| Rc::new(RefCell::new(Vec::new())));
    let mut previous = callbacks;
    let changed = [shm([0, 255, 0, 255]), shm([0, 255, 255, 255])];
    for index in 0..2 {
        let callback = observations[index].clone();
        let feedback = presentation[index].clone();
        compositor
            .mutate(|tree| {
                let surface = tree.surface_mut(ids[index]).unwrap();
                surface.attach(Some(&changed[index]), Point::default());
                // All producer bytes changed, but only these four pixels were
                // advertised. The retained texture must preserve outside pixels.
                surface.damage_buffer(Rect::new(1, 1, 2, 2));
                surface.request_frame_callback(move |when| {
                    if when.is_some() {
                        callback.callbacks.set(callback.callbacks.get() + 1);
                    }
                });
                surface.request_presentation_callback(move |result| {
                    feedback.borrow_mut().push(result.valid())
                });
                tree.commit(ids[index]);
            })
            .unwrap();
        quiesce(&outputs);
        assert!(changed[index].buffer().is_released());
        assert_eq!(*presentation[index].borrow(), [true]);
        let actual = *observations[index].pixels.borrow().last().unwrap();
        assert_eq!(
            actual,
            if index == 0 {
                [0xffff0000, 0xff00ff00]
            } else {
                [0xff0000ff, 0xffffff00]
            }
        );
        let current = snapshot(
            backend,
            if index == 0 {
                "damage-left"
            } else {
                "damage-right"
            },
            &outputs,
            &observations,
        );
        assert_delta(&previous[index], &current[index], 1, 1);
        assert_delta(&previous[1 - index], &current[1 - index], 0, 0);
        assert!(current[index].requests > previous[index].requests);
        assert_eq!(current[index].plans[2], previous[index].plans[2] + 1);
        assert_eq!(current[index].plans[1], previous[index].plans[1]);
        assert_no_wake(&previous[1 - index], &current[1 - index], true);
        previous = current;
    }

    // A copied SHM attachment wholly outside both lit viewports still
    // owes its source copy/release. The first existing lit view services
    // that debt once, without acquiring a render target, pretending to
    // present, or waking the independent second head. Repeat alongside
    // a real callback-only commit to verify release-before-callback.
    // Outside the fixed six-phase Stage 2 evidence table.
    let offscreen = compositor
        .mutate(|tree| {
            let id = tree.create_surface();
            tree.set_surface_position(id, Point::new(SIZE.width * 2 + 10, 5));
            id
        })
        .unwrap();
    quiesce(&outputs);
    let copy_observation = || {
        [0, 1].map(|index| {
            let (stats, requests) = outputs[index]
                .runtime
                .inspect(|d| (d.statistics(), d.scheduler().stats().requests))
                .unwrap();
            let display_work = [
                stats.renders,
                stats.kms_commits,
                stats.unique_completions,
                observations[index].begins.get(),
                observations[index].pixels.borrow().len() as u64,
                commits(&outputs[index].device).len() as u64,
            ];
            (
                display_work,
                requests,
                stats.frame_plans.copies_only,
                stats.frame_plans.callbacks_only,
            )
        })
    };
    for with_callback in [false, true] {
        let before = copy_observation();
        let uploads = compositor.read(|tree| tree.texture_upload_work());
        let buffer = shm([0, 32, 128, 255]);
        let release_at_callback = Rc::new(Cell::new(None));
        compositor
            .mutate(|tree| {
                let surface = tree.surface_mut(offscreen).unwrap();
                surface.attach(Some(&buffer), Point::default());
                surface.damage_buffer(Rect::from(Size::new(8, 8)));
                tree.commit(offscreen);
                assert!(tree.effectively_visible(offscreen));
                assert!(!tree.can_defer_texture_upload(offscreen));
                if with_callback {
                    tree.surface_mut(ids[0]).unwrap().request_frame_callback({
                        let released = release_at_callback.clone();
                        let buffer = buffer.clone();
                        move |when| {
                            if when.is_some() {
                                released.set(Some(buffer.buffer().is_released()));
                            }
                        }
                    });
                    tree.commit(ids[0]);
                }
            })
            .unwrap();
        assert!(!buffer.buffer().is_released());
        quiesce(&outputs);
        let after = copy_observation();
        assert!(
            buffer.buffer().is_released(),
            "off-output required copy starved"
        );
        assert_eq!(
            compositor
                .read(|tree| tree.texture_upload_work())
                .copied_storage_transactions_accepted,
            uploads.copied_storage_transactions_accepted + 1
        );
        assert_eq!(release_at_callback.get(), with_callback.then_some(true));
        assert_eq!(
            after[0].0, before[0].0,
            "copy-only work opened a presentation"
        );
        assert!(after[0].1 > before[0].1);
        assert_eq!(after[0].2, before[0].2 + 1);
        assert_eq!(
            after[0].3, before[0].3,
            "copy-only is not a clean callback-only plan"
        );
        assert_eq!(
            after[1], before[1],
            "unrelated head woke for off-output copy"
        );
    }

    // Reassign pending copy work using the published logical lit-state.
    // No view may service it while both are unlit. Once only the right
    // view is lit, the visibility transition alone must re-probe it.
    let waiting = shm([0, 64, 128, 255]);
    let before = copy_observation();
    compositor
        .mutate(|tree| {
            tree.set_unlit_views(
                models
                    .iter()
                    .map(|model| model.display_id.clone())
                    .collect(),
            );
            let surface = tree.surface_mut(offscreen).unwrap();
            surface.attach(Some(&waiting), Point::default());
            surface.damage_buffer(Rect::from(Size::new(8, 8)));
            tree.commit(offscreen);
        })
        .unwrap();
    quiesce(&outputs);
    assert!(!waiting.buffer().is_released());
    assert_eq!(copy_observation(), before);
    compositor
        .mutate(|tree| tree.set_unlit_views(vec![models[0].display_id.clone()]))
        .unwrap();
    quiesce(&outputs);
    assert!(waiting.buffer().is_released());
    let reassigned = copy_observation();
    assert_eq!(reassigned[0], before[0]);
    assert_eq!(reassigned[1].0, before[1].0);
    assert!(reassigned[1].1 > before[1].1);
    assert_eq!(reassigned[1].2, before[1].2 + 1);
    assert_eq!(reassigned[1].3, before[1].3);
    compositor
        .mutate(|tree| tree.set_unlit_views(vec![]))
        .unwrap();

    // Actual source DPMS-disable boundary on the second route. Its logical
    // scene membership deliberately survives, as it does for a powered-off
    // physical destination. The lit output still presents current pixels.
    // These lifecycle checks are outside the fixed Stage 2 count table.
    outputs[1].runtime.disable();
    let (off, off_requests) = outputs[1]
        .runtime
        .inspect(|driver| {
            assert!(!driver.enabled());
            assert!(!driver.blanked());
            (driver.statistics(), driver.scheduler().stats().requests)
        })
        .unwrap();
    let off_commits = commits(&outputs[1].device).len();
    let off_begins = observations[1].begins.get();
    let off_callbacks = observations[1].callbacks.get();
    let left_begins = observations[0].begins.get();
    let resumed_pixels = [shm([255, 255, 0, 255]), shm([255, 0, 255, 255])];
    let resume_callback = observations[1].clone();
    let resume_feedback = Rc::new(RefCell::new(Vec::new()));
    compositor
        .mutate(|tree| {
            for index in 0..2 {
                let surface = tree.surface_mut(ids[index]).unwrap();
                surface.attach(Some(&resumed_pixels[index]), Point::default());
                surface.damage_buffer(Rect::from(Size::new(8, 8)));
                if index == 1 {
                    surface.request_frame_callback({
                        let callback = resume_callback.clone();
                        move |when| {
                            if when.is_some() {
                                callback.callbacks.set(callback.callbacks.get() + 1);
                            }
                        }
                    });
                    surface.request_presentation_callback({
                        let feedback = resume_feedback.clone();
                        move |result| feedback.borrow_mut().push(result.valid())
                    });
                }
                tree.commit(ids[index]);
            }
        })
        .unwrap();
    quiesce(&outputs);
    let (still_off, retained_requests) = outputs[1]
        .runtime
        .inspect(|driver| (driver.statistics(), driver.scheduler().stats().requests))
        .unwrap();
    assert_eq!(still_off.demand_probes, off.demand_probes);
    assert!(
        retained_requests > off_requests,
        "suspended source keeps demand"
    );
    assert_eq!(still_off.frame_plans, off.frame_plans);
    assert_eq!(still_off.renders, off.renders);
    assert_eq!(still_off.kms_commits, off.kms_commits);
    assert_eq!(commits(&outputs[1].device).len(), off_commits);
    assert_eq!(observations[1].begins.get(), off_begins);
    assert_eq!(observations[1].callbacks.get(), off_callbacks);
    assert!(resume_feedback.borrow().is_empty());
    assert_eq!(observations[0].begins.get(), left_begins + 1);
    assert_eq!(
        *observations[0].pixels.borrow().last().unwrap(),
        [0xff00ffff; 2]
    );
    assert!(outputs[1].runtime.wakeup_armed().is_none());
    assert!(outputs[1].runtime.timeout_armed().is_none());

    assert!(outputs[1].runtime.enable().unwrap());
    // Like the initial enable above, the acknowledged blocking modeset
    // installs scanout immediately but still has its real flip cookie.
    // quiesce() only advances nonblocking pending frame slots.
    let (resume_frame, sequence) = outputs[1]
        .runtime
        .inspect(|driver| {
            let frame = driver.frames().scanout_frame().expect("modeset scanout");
            assert!(driver.token_for_frame(frame).is_some());
            assert_eq!(driver.scheduler().pending_frames(), 1);
            (frame, driver.statistics().last_kernel_sequence + 1)
        })
        .unwrap();
    outputs[1].flip(resume_frame, sequence);
    quiesce(&outputs);
    assert!(observations[1].begins.get() > off_begins);
    assert_eq!(observations[1].callbacks.get(), off_callbacks + 1);
    assert_eq!(*resume_feedback.borrow(), [true]);
    assert_eq!(
        *observations[1].pixels.borrow().last().unwrap(),
        [0xffff00ff; 2]
    );
    assert_eq!(observations[0].begins.get(), left_begins + 1);

    // A deferred hint can outlive a connector's accepted retirement. Do
    // not inspect its viewport or ask the scheduler after that boundary,
    // including brand new broadcast hints to a still-held runtime.
    outputs[1]
        .runtime
        .schedule_demand_check(Reason::Scene, true);
    assert!(outputs[1].runtime.retire_for_reprobe(true, false).unwrap());
    let retired = outputs[1]
        .runtime
        .inspect(|driver| (driver.statistics(), driver.scheduler().stats().requests))
        .unwrap();
    outputs[1]
        .runtime
        .schedule_demand_check(Reason::Surface, false);
    quiesce(&outputs);
    let after_retirement = outputs[1]
        .runtime
        .inspect(|driver| (driver.statistics(), driver.scheduler().stats().requests))
        .unwrap();
    assert_eq!(after_retirement.0.demand_probes, retired.0.demand_probes);
    assert_eq!(after_retirement.1, retired.1);
    assert_eq!(after_retirement.0.frame_plans, retired.0.frame_plans);
    assert_eq!(after_retirement.0.renders, retired.0.renders);
    assert_eq!(after_retirement.0.kms_commits, retired.0.kms_commits);
    println!(
        "LAWN_STAGE2_ACTUAL_WORKLOAD_PASS {backend}: actual local GPU pixels, recording KMS only; no physical energy claim"
    );
}

#[test]
fn stage2_frame_plan_efficiency_actual_gles() {
    let context = EglContext::create_surfaceless(8).unwrap();
    let renderer = Rc::new(RefCell::new(EglRenderer::new(context.clone())));
    workload("gles", renderer, |observed| EglTarget {
        context: context.clone(),
        target: Rc::new(RefCell::new(
            EglRenderTarget::create_pbuffer(&context, SIZE).unwrap(),
        )),
        observed,
        samples: [(6, 5), (7, 6)],
    });
}

#[cfg(feature = "vulkan")]
#[test]
#[ignore = "requires actual software Vulkan ICD; KMS is recording only"]
fn stage2_frame_plan_efficiency_actual_vulkan() {
    use lawn_compositor::render::{vulkan_device::VulkanDevice, vulkan_renderer::VulkanRenderer};
    let device = VulkanDevice::open_offscreen().expect("actual software Vk device");
    let renderer = Rc::new(RefCell::new(VulkanRenderer::new(device.clone()).unwrap()));
    workload("vulkan", renderer, |observed| vk_target::VkTarget {
        device: device.clone(),
        recording: None,
        observed,
        samples: [(6, 5), (7, 6)],
    });
}

/// Actual recording target and common SceneOutputHost with a nonzero
/// logical origin, quarter-turn transform and offset native content.
/// Reject one real composition KMS attempt: the source prepared retry must
/// restore exactly the same geometry and actual source token before begin.
fn projection_retry_workload<R: NativeFrameRenderer, T: CompositedTarget<R> + 'static>(
    renderer: Rc<RefCell<R>>,
    target: impl Fn(Rc<Observation>) -> T,
) {
    let main = MainLoop::new().unwrap();
    let mut scene = Scene::default();
    scene.set_size(Size::new(256, 300));
    scene.set_background(Color {
        r: 0.,
        g: 0.,
        b: 0.,
        a: 1.,
    });
    let scene = Rc::new(scene);
    let compositor =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let model = Output {
        name: "rotated-letterbox-retry".into(),
        display_id: "projection-retry".into(),
        position: Point::new(100, 200),
        pixel_size: SIZE,
        transform: OutputTransform::Rotate90,
        logical_extent: Size::new(32, 48),
        native_content_rect: Rect::new(8, 6, 48, 32),
        ..Default::default()
    };
    let node = scene
        .root()
        .add_child(ColorNode::create(
            Color {
                r: 1.,
                g: 0.,
                b: 0.,
                a: 1.,
            },
            "projection test color",
        ))
        .unwrap();
    node.with(|node| node.set_geometry(Rect::new(104, 202, 8, 8)))
        .unwrap();
    let observed = Rc::new(Observation::default());
    let manager = Rc::new(DisplayManager::default());
    let tokens = Rc::new(FrameTokens::default());
    let (fixture, bound) =
        NativeRuntimeFixture::new_with(main, no_color_config(), |driver, event_loop| {
            let bound = SceneOutputBinding::new(
                driver,
                target(observed.clone()),
                &SceneOutputContext {
                    renderer: renderer.clone(),
                    scene: scene.clone(),
                    manager,
                    compositor,
                    tokens,
                    event_loop,
                },
                model.clone(),
                Rc::new(SceneDrawSettings::default()),
                SceneDrawCallbacks::default(),
                false,
            )
            .unwrap();
            (bound.runtime.clone(), bound)
        });
    assert!(fixture.runtime.enable().unwrap());
    fixture.flip(1, 1);
    // Preserve the source initial forced-frame debt, then evaluate the
    // prepare/retry path with an actual visual change and recording KMS.
    fixture.runtime.schedule_frame(Reason::Scene, false);
    fixture.drive_to_commit(2);
    fixture.flip(2, 2);
    let old = observed.begins.get();
    assert_eq!(old, 2);
    // The Rotate90 logical rectangle maps to physical x10..18,y26..34;
    // both samples are inside native content, one is outside the drawn node.
    assert_eq!(
        *observed.pixels.borrow().last().unwrap(),
        [0xffff0000, 0xff000000]
    );
    node.with(|node| {
        assert!(ColorNode::set_color(
            node,
            Color {
                r: 0.,
                g: 1.,
                b: 0.,
                a: 1.,
            }
        ))
    })
    .unwrap();
    fixture
        .device
        .real_results
        .borrow_mut()
        .extend([false, true]);
    fixture.runtime.schedule_frame(Reason::Scene, false);
    fixture.drive_to_commit(3);
    assert_eq!(
        fixture
            .runtime
            .inspect(|driver| driver.frames().pending_frame())
            .unwrap(),
        Some(3)
    );
    assert_eq!(
        fixture
            .runtime
            .inspect(|driver| driver.statistics().kms_commits)
            .unwrap(),
        3
    );
    assert_eq!(
        observed.begins.get(),
        old + 2,
        "rejected KMS composition plus prepared retry"
    );
    let pixels = observed.pixels.borrow();
    assert_eq!(&pixels[old as usize..], &[[0xff00ff00, 0xff000000]; 2]);
    let contexts = observed.contexts.borrow();
    assert!(
        contexts.iter().all(|context| {
            context.output_id == model.name
                && context.logical_viewport == model.logical_bounds()
                && context.native_target_size == model.pixel_size
                && context.native_content_rect == model.native_content_rect
                && context.scale == model.render_scale
                && context.transform == model.transform as u32
        }),
        "target acquisition must observe authoritative geometry on every attempt"
    );
    let final_tokens = observed.final_tokens.borrow();
    assert_eq!(final_tokens[old as usize], final_tokens[old as usize + 1]);
    assert_eq!(
        contexts[old as usize + 1].frame,
        final_tokens[old as usize + 1]
    );
    assert!(
        bound
            .binding
            .owns_frame_token(final_tokens[old as usize + 1])
    );
    fixture.flip(3, 3);
}

#[test]
fn stage2_common_context_rotated_retry_actual_gles() {
    let context = EglContext::create_surfaceless(8).unwrap();
    let renderer = Rc::new(RefCell::new(EglRenderer::new(context.clone())));
    projection_retry_workload(renderer, |observed| EglTarget {
        context: context.clone(),
        target: Rc::new(RefCell::new(
            EglRenderTarget::create_pbuffer(&context, SIZE).unwrap(),
        )),
        observed,
        samples: [(12, 28), (25, 20)],
    });
}

#[cfg(feature = "vulkan")]
#[test]
#[ignore = "requires actual software Vulkan ICD; KMS is recording only"]
fn stage2_common_context_rotated_retry_actual_vulkan() {
    use lawn_compositor::render::{vulkan_device::VulkanDevice, vulkan_renderer::VulkanRenderer};
    let device = VulkanDevice::open_offscreen().expect("actual software Vk device");
    let renderer = Rc::new(RefCell::new(VulkanRenderer::new(device.clone()).unwrap()));
    projection_retry_workload(renderer, |observed| vk_target::VkTarget {
        device: device.clone(),
        recording: None,
        observed,
        samples: [(12, 28), (25, 20)],
    });
}

#[test]
fn native_session_drag_snapshots_follow_the_output_clock() {
    use lawn_compositor::{
        core::{
            compositor_options::CompositorOptions, headless_shell::HeadlessShell,
            session_runtime::RuntimeDependencies,
        },
        input::{
            evdev_codes::BTN_LEFT, input_method_settings::InputMethodSettings,
            types::button_flag_from_evdev,
        },
        scene::{node::NodeView, surface_node::SurfaceNode},
    };
    use lawn_toolkit::base::{geometry::PointF, uuid::Uuid};
    let main = MainLoop::new().unwrap();
    let dir = std::env::temp_dir().join(format!("lawn-drag-clock-{}", Uuid::generate()));
    std::fs::create_dir(&dir).unwrap();
    let options = CompositorOptions::parse(&["lawn", "--no-drm"], false).unwrap();
    // Real common SessionRuntime; no named listeners, external services or
    // virtual frame clock run. Attach the production native output binding
    // to recording KMS and the same scene/Seat as the runtime.
    let shell = HeadlessShell::new(RuntimeDependencies {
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
        instance: "native-drag-clock",
        persistent_keys: &[],
    })
    .unwrap();
    shell.headless.backend.stop_clock();
    shell.headless.scene_sync.stop();
    // Hold the software pointer image to sample the independent drag-icon layer.
    shell.cursor.set_held(true);
    shell.scene.set_size(SIZE);
    let model = Output {
        name: "drag-clock".into(),
        display_id: "drag-clock".into(),
        pixel_size: SIZE,
        ..Default::default()
    };
    let origin_buffer = shm([255, 0, 0, 255]);
    let icon_buffer = shm([0, 0, 255, 255]);
    let home = PointF::new(10., 10.);
    let away = PointF::new(30., 20.);
    let drag = shell.seat.drag().clone();
    let attach = |tree: &mut lawn_compositor::compositor::sub_surface::SurfaceHierarchy,
                  buffer: &Rc<dyn SurfaceBuffer>| {
        let id = tree.create_surface();
        let surface = tree.surface_mut(id).unwrap();
        surface.attach(Some(buffer), Point::default());
        surface.damage_buffer(Rect::from(Size::new(8, 8)));
        tree.commit(id);
        id
    };
    let (origin, icon) = shell
        .compositor
        .mutate(|tree| {
            tree.set_output_views(vec![OutputView {
                id: model.display_id.clone(),
                wayland_name: model.name.clone(),
                bounds: model.logical_bounds(),
                scale: model.scale,
            }]);
            let origin = attach(tree, &origin_buffer);
            let icon = attach(tree, &icon_buffer);
            shell.seat.on_pointer_motion(tree, 1, home, None);
            assert!(drag.start(
                tree,
                origin,
                Some(icon),
                None,
                1,
                button_flag_from_evdev(BTN_LEFT)
            ));
            drag.set_returns_home(true);
            drag.set_icon_opacity(tree, 0.4);
            shell.seat.on_pointer_motion(tree, 2, away, None);
            (origin, icon)
        })
        .unwrap();
    let context = EglContext::create_surfaceless(8).unwrap();
    let observed = Rc::new(Observation::default());
    let (output, binding) =
        NativeRuntimeFixture::new_with(main, no_color_config(), |mut driver, event_loop| {
            driver.set_direct_scanout(false);
            let bound = SceneOutputBinding::new(
                driver,
                EglTarget {
                    context: context.clone(),
                    target: Rc::new(RefCell::new(
                        EglRenderTarget::create_pbuffer(&context, SIZE).unwrap(),
                    )),
                    observed: observed.clone(),
                    samples: [(11, 11), (35, 25)],
                },
                &SceneOutputContext {
                    renderer: Rc::new(RefCell::new(EglRenderer::new(context.clone()))),
                    scene: shell.scene.clone(),
                    manager: shell.display.clone(),
                    compositor: shell.compositor.clone(),
                    tokens: Rc::new(FrameTokens::default()),
                    event_loop,
                },
                model,
                Rc::new(SceneDrawSettings::default()),
                SceneDrawCallbacks::default(),
                false,
            )
            .unwrap();
            (bound.runtime.clone(), bound)
        });
    // Same separate ordinary-demand and explicit-clock routes as native
    // session startup, restricted to our one recording output.
    let weak = output.runtime.downgrade();
    shell
        .scene
        .root()
        .set_change_callback(Some(Rc::new(move || {
            if let Some(output) = weak.upgrade() {
                output.schedule_demand_check(Reason::Scene, true);
            }
        })));
    let requested = Rc::new(Cell::new(0));
    let requests = requested.clone();
    let weak = output.runtime.downgrade();
    shell
        .scene
        .root()
        .set_frame_requested_callback(Some(Rc::new(move || {
            requests.set(requests.get() + 1);
            if let Some(output) = weak.upgrade() {
                output.schedule_scene_change(true);
            }
        })));
    let outputs = [output];
    assert!(outputs[0].runtime.enable().unwrap());
    outputs[0].flip(1, 1);
    quiesce(&outputs);
    assert!(shell.compositor.read(|tree| {
        tree.surface_node(icon)
            .unwrap()
            .with(|node| node.behavior::<SurfaceNode>().unwrap().texture().is_some())
            .unwrap()
    }));
    let returned = Rc::new(Cell::new(0));
    let count = returned.clone();
    let _returned = drag.returned.connect(move |_| count.set(count.get() + 1));
    let icons = || shell.layers.drag_icons.with(NodeView::children).unwrap();
    let before = requested.get();
    shell.compositor.mutate(|tree| drag.cancel(tree)).unwrap();
    assert!(drag.is_returning());
    let snapshot = icons()[0].clone();
    assert_eq!(snapshot.with(NodeView::position), Some(away.to_point()));
    assert!(
        requested.get() > before,
        "detached snapshot requested actual frame clock"
    );
    quiesce(&outputs);
    assert!(!drag.is_returning());
    assert_eq!(returned.get(), 1);
    assert_eq!(snapshot.with(NodeView::position), Some(home.to_point()));
    assert_eq!(
        snapshot.with(|node| node.behavior::<SurfaceNode>().unwrap().alpha()),
        Some(1.)
    );
    assert_eq!(observed.pixels.borrow().last().unwrap()[0], 0xffff0000);
    assert!(
        requested.get() > before + 1,
        "unchanged/rounded animation steps keep clock alive"
    );

    // A new drag retires the retained return snapshot. Its drop animation
    // must also shrink/remove on the real output clock without any input or
    // manual advance_frame calls.
    shell
        .compositor
        .mutate(|tree| {
            let icon = attach(tree, &icon_buffer);
            assert!(drag.start(
                tree,
                origin,
                Some(icon),
                None,
                1,
                button_flag_from_evdev(BTN_LEFT)
            ));
            drag.set_vanishes_on_drop(true);
        })
        .unwrap();
    assert!(!snapshot.is_alive());
    quiesce(&outputs);
    shell
        .compositor
        .mutate(|tree| drag.perform_drop(tree))
        .unwrap();
    assert!(drag.is_vanishing());
    let snapshot = icons()[0].clone();
    quiesce(&outputs);
    assert!(!drag.is_vanishing());
    assert!(!snapshot.is_alive());
    assert!(icons().is_empty());
    let settled = requested.get();
    // A further real native plan is not a new animation clock request once
    // both animations finished.
    binding
        .binding
        .plan_frame(&shell.scene, 10_000_000_000, false, false);
    assert_eq!(requested.get(), settled);
    outputs[0].runtime.disable();
    shell.scene.root().set_frame_requested_callback(None);
    shell.shutdown().unwrap();
    drop(binding);
    drop(shell);
    std::fs::remove_dir_all(dir).unwrap();
}

#[path = "stage2_workspace_reveal.rs"]
mod workspace_reveal;
