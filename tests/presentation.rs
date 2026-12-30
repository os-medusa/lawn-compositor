// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
// Upstream: chromium/src/components/exo/surface.cc (Commit, RequestPresentationCallback)
//           chromium/src/ui/ozone/platform/drm/gpu/page_flip_request.cc (Signal)
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

use lawn_compositor::{
    backend::drm::presentation_tracker::{
        PresentationCommitState, PresentationTimestamp, PresentationTracker,
    },
    compositor::{
        shm_pool::ShmPool,
        surface::{Surface, SurfaceBuffer, TextureUpdate},
    },
    render::{
        presentation::{
            PresentationContent, PresentationOutput, PresentationResult, PresentationSequence,
            PresentationSubmission, refresh_interval,
        },
        refresh_mode::RefreshMode,
        sync_fence::SyncFence,
        texture::PixelFormat,
    },
};
use lawn_toolkit::base::geometry::{Point, Size};
use std::{cell::RefCell, rc::Rc};

type Results = Rc<RefCell<Vec<PresentationResult>>>;

#[allow(unsafe_code)]
fn fixture() -> (Surface, Rc<dyn SurfaceBuffer>, Results) {
    use std::{fs::File, os::fd::FromRawFd};
    let fd = unsafe { libc::memfd_create(c"presentation-test".as_ptr(), libc::MFD_CLOEXEC) };
    assert!(fd >= 0);
    let file = unsafe { File::from_raw_fd(fd) };
    file.set_len(4096).unwrap();
    let pool = ShmPool::create(file.into(), 4096).unwrap();
    let buffer: Rc<dyn SurfaceBuffer> = Rc::new(
        pool.create_buffer(Size::new(16, 16), 0, 64, PixelFormat::Bgra8888)
            .unwrap(),
    );
    let mut surface = Surface::default();
    surface.attach(Some(&buffer), Point::default());
    surface.commit();
    (surface, buffer, Rc::default())
}

fn request(surface: &mut Surface, results: &Results) {
    let results = results.clone();
    surface.request_presentation_callback(move |result| results.borrow_mut().push(result.clone()));
}

fn draw(surface: &Surface) -> PresentationSubmission {
    // Supply only applied content to the submission, as SurfaceNode will in scene.render.
    let mut submission = PresentationSubmission::default();
    submission.add(surface.presentation_content(), false);
    submission
}

fn fixed_presentation(output: &Rc<PresentationOutput>) -> PresentationCommitState {
    PresentationCommitState::new(RefreshMode::Fixed, 75., Some(output.clone()))
}

fn presentation_stamp(seconds: u32, microseconds: u32) -> Option<PresentationTimestamp> {
    let observed = i64::from(seconds) * 1_000_000_000 + i64::from(microseconds) * 1_000;
    PresentationTimestamp::from_drm(seconds, microseconds, observed, observed, None)
}

fn complete(tracker: &mut PresentationTracker, token: u64, seq: u32) {
    assert!(tracker.complete(token, presentation_stamp(123, 456789), seq, false));
}

#[test]
fn refresh_timestamp_and_sequence() {
    assert_eq!(refresh_interval(60.), 16666667);
    assert_eq!(refresh_interval(75.), 13333333);
    assert_eq!(refresh_interval(60000. / 1001.), 16683333);
    for hz in [0., -1., f64::NAN, f64::INFINITY] {
        assert_eq!(refresh_interval(hz), 0);
    }
    let mut r = PresentationResult {
        presented: true,
        seconds: (5_u64 << 32) | 123,
        nanoseconds: 999999999,
        ..PresentationResult::default()
    };
    assert!(r.valid());
    assert_eq!(r.frame_time_ms(), 123999);
    r.nanoseconds = 1000000000;
    assert!(!r.valid());
    let mut sequence = PresentationSequence::default();
    assert_eq!(sequence.extend(0xfffffffe), Some(0xfffffffe));
    assert_eq!(sequence.extend(1), Some(0x100000001));
    assert_eq!(sequence.extend(1), Some(0x100000001));
    assert_eq!(sequence.extend(0), Some(0x100000000));
    sequence.reset();
    assert_eq!(sequence.extend(4), Some(0x100000004));
    let mut sequence = PresentationSequence::default();
    assert_eq!(sequence.extend(500), Some(500));
    sequence.reset();
    assert_eq!(sequence.extend(2), Some(501));
}

#[test]
fn pending_multiple_requests_and_exact_kernel_result() {
    let (mut surface, _buffer, results) = fixture();
    let mut tracker = PresentationTracker::default();
    let output = Rc::new(PresentationOutput::default());
    request(&mut surface, &results);
    request(&mut surface, &results);
    tracker.submitted(1, draw(&surface), fixed_presentation(&output));
    complete(&mut tracker, 1, 42);
    assert!(results.borrow().is_empty());
    surface.commit();
    tracker.submitted(2, draw(&surface), fixed_presentation(&output));
    assert!(results.borrow().is_empty());
    complete(&mut tracker, 2, 42);
    assert_eq!(results.borrow().len(), 2);
    for r in results.borrow().iter() {
        assert!(r.valid());
        assert_eq!(
            (
                r.seconds,
                r.nanoseconds,
                r.sequence,
                r.refresh,
                r.flags,
                r.frame_time_ms()
            ),
            (123, 456789000, 42, 13333333, 7, 123456)
        );
        assert!(Rc::ptr_eq(r.output.as_ref().unwrap(), &output));
    }
    tracker.submitted(3, draw(&surface), fixed_presentation(&output));
    complete(&mut tracker, 3, 43);
    assert_eq!(results.borrow().len(), 2);
}

#[test]
fn submitted_a_survives_b_and_cached_b_is_not_reported_with_c() {
    let (mut surface, _buffer, results) = fixture();
    let mut tracker = PresentationTracker::default();
    let output = Rc::new(PresentationOutput::default());
    request(&mut surface, &results);
    surface.commit();
    tracker.submitted(1, draw(&surface), fixed_presentation(&output));
    request(&mut surface, &results);
    surface.commit();
    request(&mut surface, &results);
    surface.set_viewport(Some(Size::new(8, 8)));
    surface.commit();
    assert_eq!(results.borrow().len(), 1);
    assert!(!results.borrow()[0].presented);
    complete(&mut tracker, 1, 42);
    assert!(results.borrow()[1].presented);
    tracker.submitted(2, draw(&surface), fixed_presentation(&output));
    complete(&mut tracker, 2, 43);
    assert_eq!(results.borrow().len(), 3);
    assert_eq!(results.borrow()[2].sequence, 43);
}

#[test]
fn synchronized_replacement_and_cached_state_application() {
    let (mut surface, _buffer, results) = fixture();
    let mut tracker = PresentationTracker::default();
    let output = Rc::new(PresentationOutput::default());
    request(&mut surface, &results);
    surface.cache_commit();
    tracker.submitted(1, draw(&surface), fixed_presentation(&output));
    complete(&mut tracker, 1, 42);
    assert!(results.borrow().is_empty());
    request(&mut surface, &results);
    surface.cache_commit();
    assert_eq!(results.borrow().len(), 1);
    assert!(!results.borrow()[0].presented);
    surface.apply_cached_state();
    tracker.submitted(2, draw(&surface), fixed_presentation(&output));
    complete(&mut tracker, 2, 43);
    assert!(results.borrow()[1].valid());
}

#[test]
fn hidden_notification_and_null_attach_discard_unsubmitted_content() {
    let (mut surface, _buffer, results) = fixture();
    request(&mut surface, &results);
    surface.commit();
    surface.presentation_visibility_changed(false);
    assert_eq!(results.borrow().len(), 1);
    assert!(!results.borrow()[0].presented);
    request(&mut surface, &results);
    surface.attach(None, Point::default());
    surface.commit();
    assert_eq!(results.borrow().len(), 2);
    assert!(!results.borrow()[1].presented);
}

#[test]
fn failed_attempt_retains_content_for_composition_retry_and_abandonment() {
    let (mut surface, _buffer, results) = fixture();
    let mut tracker = PresentationTracker::default();
    let output = Rc::new(PresentationOutput::default());
    request(&mut surface, &results);
    surface.commit();
    {
        let _rejected = draw(&surface);
        assert!(results.borrow().is_empty());
    }
    assert!(results.borrow().is_empty());
    tracker.submitted(2, draw(&surface), fixed_presentation(&output));
    complete(&mut tracker, 2, 42);
    assert_eq!(results.borrow().len(), 1);
    request(&mut surface, &results);
    surface.commit();
    let empty = PresentationSubmission::default();
    surface.abandon_unsubmitted_presentation(&empty);
    assert_eq!(results.borrow().len(), 2);
    assert!(!results.borrow()[1].valid());
}

#[test]
fn surface_destruction_cancels_late_and_duplicate_completion() {
    let (mut surface, _buffer, results) = fixture();
    let mut tracker = PresentationTracker::default();
    let output = Rc::new(PresentationOutput::default());
    request(&mut surface, &results);
    surface.commit();
    tracker.submitted(1, draw(&surface), fixed_presentation(&output));
    drop(surface);
    assert_eq!(results.borrow().len(), 1);
    assert!(!results.borrow()[0].presented);
    complete(&mut tracker, 1, 42);
    assert!(!tracker.complete(1, presentation_stamp(124, 1), 43, false));
    assert_eq!(results.borrow().len(), 1);
}

#[test]
fn per_content_zero_copy_is_conservative_for_duplicate_participants() {
    let (mut surface, _buffer, results) = fixture();
    let mut tracker = PresentationTracker::default();
    let output = Rc::new(PresentationOutput::default());
    request(&mut surface, &results);
    surface.commit();
    let promoted = Rc::new(PresentationContent::default());
    let f = results.clone();
    promoted.add(move |r| f.borrow_mut().push(r.clone()));
    let mut submission = PresentationSubmission::default();
    submission.add(surface.presentation_content(), true);
    submission.add(surface.presentation_content(), false);
    submission.add(Some(&promoted), true);
    tracker.submitted(1, submission, fixed_presentation(&output));
    complete(&mut tracker, 1, 42);
    assert_eq!(results.borrow().len(), 2);
    assert_eq!(results.borrow()[0].flags, 7);
    assert_eq!(results.borrow()[1].flags, 15);
}

#[test]
fn clock_validity_and_explicit_teardown() {
    let (mut surface, _buffer, results) = fixture();
    let mut tracker = PresentationTracker::default();
    let output = Rc::new(PresentationOutput::default());
    request(&mut surface, &results);
    surface.commit();
    tracker.submitted(1, draw(&surface), fixed_presentation(&output));
    assert!(tracker.complete(1, None, 42, false));
    assert!(!results.borrow()[0].valid());
    request(&mut surface, &results);
    surface.commit();
    tracker.submitted(2, draw(&surface), fixed_presentation(&output));
    tracker.abandon();
    assert_eq!(results.borrow().len(), 2);
    assert!(!results.borrow()[1].valid());
    assert!(!tracker.complete(2, presentation_stamp(123, 1), 43, false));
}

#[test]
fn discontinuity_and_delayed_old_epoch_completion() {
    let (mut surface, _buffer, results) = fixture();
    let mut tracker = PresentationTracker::default();
    let output = Rc::new(PresentationOutput::default());
    request(&mut surface, &results);
    surface.commit();
    tracker.submitted(1, draw(&surface), fixed_presentation(&output));
    complete(&mut tracker, 1, 500);
    request(&mut surface, &results);
    surface.commit();
    tracker.submitted(2, draw(&surface), fixed_presentation(&output));
    tracker.discontinuity();
    request(&mut surface, &results);
    surface.commit();
    tracker.submitted(3, draw(&surface), fixed_presentation(&output));
    complete(&mut tracker, 2, 501);
    complete(&mut tracker, 3, 2);
    assert_eq!(results.borrow()[1].sequence, 501);
    assert_eq!(results.borrow()[2].sequence, 502);
    request(&mut surface, &results);
    surface.commit();
    tracker.submitted(4, draw(&surface), fixed_presentation(&output));
    complete(&mut tracker, 4, 3);
    assert_eq!(results.borrow()[3].sequence, 503);
}

#[test]
fn consecutive_modesets_keep_the_last_observed_msc() {
    let (mut surface, _buffer, results) = fixture();
    let mut tracker = PresentationTracker::default();
    let output = Rc::new(PresentationOutput::default());
    let mut submit = |tracker: &mut PresentationTracker, token| {
        request(&mut surface, &results);
        surface.commit();
        tracker.submitted(token, draw(&surface), fixed_presentation(&output));
    };
    submit(&mut tracker, 1);
    complete(&mut tracker, 1, 500);
    // Two resets with neither an intervening submission nor a completion.
    tracker.discontinuity();
    tracker.discontinuity();
    submit(&mut tracker, 2);
    complete(&mut tracker, 2, 2);
    assert_eq!(results.borrow()[1].sequence, 501);

    // Keep two pending epochs. The intervening epoch has no clock sample
    // when the newest completion arrives. Do not lose the older anchor.
    submit(&mut tracker, 3);
    tracker.discontinuity();
    submit(&mut tracker, 4);
    tracker.discontinuity();
    submit(&mut tracker, 5);
    complete(&mut tracker, 3, 3);
    complete(&mut tracker, 5, 1);
    assert_eq!(results.borrow()[2].sequence, 502);
    assert_eq!(results.borrow()[3].sequence, 503);
    // Abandoning the intermediate request cannot reset the current clock.
    tracker.abandon_token(4);
    submit(&mut tracker, 6);
    complete(&mut tracker, 6, 2);
    assert_eq!(results.borrow().last().unwrap().sequence, 504);
}

#[test]
fn buffer_release_does_not_wait_for_feedback() {
    let (mut surface, buffer, results) = fixture();
    let mut tracker = PresentationTracker::default();
    let output = Rc::new(PresentationOutput::default());
    request(&mut surface, &results);
    surface.commit();
    assert!(!buffer.buffer().is_released());
    let TextureUpdate::Upload(upload) = surface.begin_texture_update() else {
        panic!("upload required")
    };
    assert_eq!(
        upload.buffer().with_pixel_access(&mut |_, _| {}),
        Some(true)
    );
    upload
        .buffer()
        .buffer()
        .on_contents_consumed(SyncFence::default());
    drop(upload);
    tracker.submitted(1, draw(&surface), fixed_presentation(&output));
    assert!(buffer.buffer().is_released());
    assert!(results.borrow().is_empty());
    complete(&mut tracker, 1, 42);
    assert_eq!(results.borrow().len(), 1);
}

#[test]
fn retained_resume_submission_has_its_own_completion() {
    let (mut surface, _buffer, results) = fixture();
    let mut tracker = PresentationTracker::default();
    let output = Rc::new(PresentationOutput::default());
    request(&mut surface, &results);
    surface.commit();
    let retained = draw(&surface);
    tracker.submitted(1, retained.clone(), fixed_presentation(&output));
    tracker.discontinuity();
    tracker.submitted(2, retained, fixed_presentation(&output));
    assert!(results.borrow().is_empty());
    complete(&mut tracker, 2, 43);
    assert!(results.borrow()[0].valid());
    complete(&mut tracker, 1, 42);
    assert_eq!(results.borrow().len(), 1);
}

#[test]
fn last_abandoned_owner_discards_once_and_completion_is_reentrant() {
    let results: Results = Rc::default();
    let content = Rc::new(PresentationContent::default());
    let weak = Rc::downgrade(&content);
    let f = results.clone();
    content.add(move |result| {
        f.borrow_mut().push(result.clone());
        let content = weak.upgrade().expect("completion owner");
        assert!(!content.is_pending());
        let f = f.clone();
        content.add(move |result| f.borrow_mut().push(result.clone()));
    });
    let mut submission = PresentationSubmission::default();
    submission.add(Some(&content), false);
    submission.complete(PresentationResult {
        presented: true,
        ..PresentationResult::default()
    });
    assert_eq!(results.borrow().len(), 1);
    assert!(content.is_pending());
    drop(content);
    assert_eq!(results.borrow().len(), 2);
    assert!(!results.borrow()[1].valid());
}

#[test]
fn source_multi_output_abandon_unsubmitted_feedback_keeps_other_visible_outputs() {
    use lawn_compositor::{
        compositor::{
            fence_watch::SurfaceDispatcher, output::OutputView, output_scale::OutputScale,
            shm_pool::ShmPool, surface::SurfaceBuffer,
        },
        core::main_loop::MainLoop,
        render::texture::PixelFormat,
        scene::scene::Scene,
    };
    use lawn_toolkit::base::geometry::{Point, Rect, Size};
    let main = MainLoop::new().unwrap();
    let scene = Scene::default();
    scene.set_size(Size::new(200, 100));
    let compositor =
        SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
    let fd = rustix::fs::memfd_create("lawn-abandon-presentation", rustix::fs::MemfdFlags::CLOEXEC)
        .unwrap();
    rustix::fs::ftruncate(&fd, 256).unwrap();
    let pool = ShmPool::create(fd, 256).unwrap();
    let buffer: Rc<dyn SurfaceBuffer> = Rc::new(
        pool.create_buffer(Size::new(8, 8), 0, 32, PixelFormat::Bgra8888)
            .unwrap(),
    );
    let done = Rc::new(RefCell::new(Vec::new()));
    let ids = compositor
        .mutate(|tree| {
            tree.set_output_views(vec![
                OutputView {
                    id: "left".into(),
                    wayland_name: "left".into(),
                    scale: OutputScale::default(),
                    bounds: Rect::new(0, 0, 100, 100),
                },
                OutputView {
                    id: "right".into(),
                    wayland_name: "right".into(),
                    scale: OutputScale::default(),
                    bounds: Rect::new(100, 0, 100, 100),
                },
            ]);
            [10, 120, 96, 220].map(|x| {
                let id = tree.create_surface();
                tree.set_surface_position(id, Point::new(x, 5));
                let surface = tree.surface_mut(id).unwrap();
                surface.attach(Some(&buffer), Point::default());
                let done = done.clone();
                surface.request_presentation_callback(move |result| {
                    done.borrow_mut().push((x, result.valid()))
                });
                tree.commit(id);
                id
            })
        })
        .unwrap();
    compositor
        .abandon_unsubmitted_presentation(
            Rect::new(0, 0, 100, 100),
            &PresentationSubmission::default(),
        )
        .unwrap();
    // The visible fully-contained left surface and entirely offscreen one
    // have no other output to wait for. The right and spanning ones survive.
    assert_eq!(*done.borrow(), [(10, false), (220, false)]);
    compositor.read(|tree| {
        assert!(
            tree.surface(ids[0])
                .unwrap()
                .presentation_content()
                .is_none()
        );
        assert!(
            tree.surface(ids[1])
                .unwrap()
                .presentation_content()
                .is_some()
        );
        assert!(
            tree.surface(ids[2])
                .unwrap()
                .presentation_content()
                .is_some()
        );
        assert!(
            tree.surface(ids[3])
                .unwrap()
                .presentation_content()
                .is_none()
        );
    });
    let mut submission = PresentationSubmission::default();
    compositor
        .read(|tree| submission.add(tree.surface(ids[1]).unwrap().presentation_content(), false));
    compositor
        .abandon_unsubmitted_presentation(Rect::new(100, 0, 100, 100), &submission)
        .unwrap();
    assert_eq!(done.borrow().len(), 2);
    // Once the spanning surface is fully offscreen, no other logical
    // viewport can preserve its still-unsubmitted feedback.
    compositor
        .mutate(|tree| tree.set_surface_position(ids[2], Point::new(240, 5)))
        .unwrap();
    compositor
        .abandon_unsubmitted_presentation(
            Rect::new(0, 0, 100, 100),
            &PresentationSubmission::default(),
        )
        .unwrap();
    assert_eq!(*done.borrow(), [(10, false), (220, false), (96, false)]);
}
