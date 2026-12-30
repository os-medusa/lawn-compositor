// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Original DRM event-cookie behavior at the real native epoll boundary.
//! Datagram fixtures stand in for complete kernel event records; no KMS
//! device or hardware timing is claimed.
use lawn_compositor::{
    backend::drm::{
        page_flip_events::{DrmPageFlipSource, PageFlipEvent, parse_page_flips},
        presentation_tracker::{
            PresentationCommitState, PresentationTimestamp, PresentationTracker,
        },
    },
    core::main_loop::MainLoop,
    render::{
        presentation::{
            PresentationContent, PresentationOutput, PresentationResult, PresentationSubmission,
        },
        refresh_mode::RefreshMode,
    },
};
use std::{
    cell::{Cell, RefCell},
    io,
    os::unix::net::{UnixDatagram, UnixStream},
    rc::Rc,
};

fn record(event: PageFlipEvent) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend(drm_ffi::DRM_EVENT_FLIP_COMPLETE.to_ne_bytes());
    bytes.extend(32u32.to_ne_bytes());
    bytes.extend(event.token.to_ne_bytes());
    for value in [
        event.seconds,
        event.microseconds,
        event.sequence,
        event.crtc_id,
    ] {
        bytes.extend(value.to_ne_bytes());
    }
    bytes
}
fn event(token: u64, sequence: u32) -> PageFlipEvent {
    PageFlipEvent {
        token,
        seconds: 123,
        microseconds: 456789,
        sequence,
        crtc_id: 10,
    }
}
fn fixture() -> (MainLoop, Rc<UnixDatagram>, UnixDatagram, DrmPageFlipSource) {
    let main = MainLoop::new().unwrap();
    let (reader, writer) = UnixDatagram::pair().unwrap();
    reader.set_nonblocking(true).unwrap();
    let reader = Rc::new(reader);
    let source = DrmPageFlipSource::new(main.event_loop().clone(), reader.clone()).unwrap();
    (main, reader, writer, source)
}
fn send(main: &MainLoop, writer: &UnixDatagram, events: &[PageFlipEvent]) {
    let payload = events.iter().flat_map(|e| record(*e)).collect::<Vec<_>>();
    assert_eq!(writer.send(&payload).unwrap(), payload.len());
    main.event_loop().dispatch().unwrap();
}
#[test]
fn native_record_preserves_full_64_bit_cookie_and_zero_crtc() {
    let a = PageFlipEvent {
        crtc_id: 0,
        ..event(0xfedc_ba98_7654_3210, 42)
    };
    let b = event(0x1234_5678_9abc_def0, 43);
    let mut payload = record(a);
    payload.extend(0xdead_beefu32.to_ne_bytes());
    payload.extend(12u32.to_ne_bytes());
    payload.extend(0u32.to_ne_bytes());
    payload.extend(record(b));
    assert_eq!(parse_page_flips(&payload).unwrap(), vec![a, b]);
}
#[test]
fn malformed_and_truncated_records_are_rejected_without_out_of_bounds() {
    let r = record(event(88, 2));
    for n in 1..r.len() {
        assert_eq!(
            parse_page_flips(&r[..n]).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
    for length in [0u32, 7, 8, 31, 33, u32::MAX] {
        let mut invalid = r.clone();
        invalid[4..8].copy_from_slice(&length.to_ne_bytes());
        assert!(parse_page_flips(&invalid).is_err());
    }
    assert!(parse_page_flips(&[]).unwrap().is_empty());
}

// Simulate a successful native commit through the same gate as production.
fn accepted(source: &DrmPageFlipSource, callback: impl FnOnce(PageFlipEvent) + 'static) -> u64 {
    source.submit(10, callback, |_| true).unwrap()
}

fn pending(
    source: &DrmPageFlipSource,
    tracker: &Rc<RefCell<PresentationTracker>>,
    output: &Rc<PresentationOutput>,
    result: &Rc<RefCell<Vec<(u64, PresentationResult)>>>,
    label: u64,
) -> u64 {
    let tracker_weak = Rc::downgrade(tracker);
    let token = accepted(source, move |e| {
        if let Some(tracker) = tracker_weak.upgrade() {
            let now = i64::from(e.seconds) * 1_000_000_000 + i64::from(e.microseconds) * 1000;
            let stamp = PresentationTimestamp::from_drm(e.seconds, e.microseconds, now, now, None);
            tracker
                .borrow_mut()
                .complete(e.token, stamp, e.sequence, false);
        }
    });
    let content = Rc::new(PresentationContent::default());
    let result = result.clone();
    content.add(move |r| result.borrow_mut().push((label, r.clone())));
    let mut submission = PresentationSubmission::default();
    submission.add(Some(&content), true);
    tracker.borrow_mut().submitted(
        token,
        submission,
        PresentationCommitState::new(RefreshMode::Fixed, 60., Some(output.clone())),
    );
    token
}

#[test]
fn reverse_completion_after_resume_routes_exact_token_to_actual_presentation_tracker() {
    let (main, _reader, writer, source) = fixture();
    let tracker = Rc::new(RefCell::new(PresentationTracker::default()));
    let output = Rc::new(PresentationOutput::default());
    let results = Rc::new(RefCell::new(Vec::new()));
    let old = pending(&source, &tracker, &output, &results, 1);
    tracker.borrow_mut().discontinuity();
    let resumed = pending(&source, &tracker, &output, &results, 2);
    assert_ne!(old, resumed);
    // Same CRTC, new completion first, irrelevant old/unknown tokens do
    // not finish its predecessor. The actual tracker sees exact timestamps.
    send(&main, &writer, &[event(resumed, 2), event(u64::MAX, 2)]);
    assert_eq!(source.pending(), 1);
    assert_eq!(
        results.borrow().iter().map(|r| r.0).collect::<Vec<_>>(),
        vec![2]
    );
    send(&main, &writer, &[event(old, 500)]);
    let r = results.borrow();
    assert_eq!(r.iter().map(|r| r.0).collect::<Vec<_>>(), vec![2, 1]);
    assert_eq!(r[0].1.nanoseconds, 456789000);
    assert_eq!(r[1].1.seconds, 123);
    assert!(r.iter().all(|(_, v)| v.valid()));
    assert_eq!(source.pending(), 0);
}
#[test]
fn retired_hotplug_token_ignored_after_old_output_destroyed_and_new_output_created() {
    let (main, _reader, writer, source) = fixture();
    let old_tracker = Rc::new(RefCell::new(PresentationTracker::default()));
    let old_output = Rc::new(PresentationOutput::default());
    let results = Rc::new(RefCell::new(Vec::new()));
    let stale = pending(&source, &old_tracker, &old_output, &results, 1);
    assert!(source.retire(stale));
    drop(old_tracker);
    drop(old_output);
    // The original output's undelivered feedback is abandoned once, not
    // reported presented by the late event.
    assert_eq!(results.borrow().len(), 1);
    assert!(!results.borrow()[0].1.valid());
    let tracker = Rc::new(RefCell::new(PresentationTracker::default()));
    let output = Rc::new(PresentationOutput::default());
    let fresh = pending(&source, &tracker, &output, &results, 2);
    assert_ne!(stale, fresh);
    send(&main, &writer, &[event(stale, 10)]);
    assert_eq!(source.pending(), 1);
    assert_eq!(results.borrow().len(), 1);
    send(
        &main,
        &writer,
        &[event(fresh, 11), event(stale, 12), event(fresh, 12)],
    );
    assert_eq!(results.borrow().len(), 2);
    assert!(results.borrow()[1].1.valid());
    assert_eq!(source.pending(), 0);
}
#[test]
fn submit_cancels_failed_native_commit_and_dispatch_is_reentrant() {
    let (main, _reader, writer, source) = fixture();
    let source = Rc::new(source);
    let failed = Cell::new(0);
    assert!(
        source
            .submit(
                10,
                |_| panic!("failed commit must never present"),
                |token| {
                    failed.set(token);
                    false
                }
            )
            .is_none()
    );
    assert_eq!(source.pending(), 0);
    let reserved = accepted(&source, |_| panic!("callback retired before event"));
    let weak = Rc::downgrade(&source);
    let seen = Rc::new(Cell::new(0));
    let nested = Rc::new(Cell::new(0));
    let first = source
        .submit(
            10,
            {
                let seen = seen.clone();
                let nested = nested.clone();
                move |e| {
                    seen.set(e.token);
                    let source = weak.upgrade().unwrap();
                    assert!(source.retire(reserved));
                    nested.set(accepted(&source, |_| {}));
                }
            },
            |_| true,
        )
        .unwrap();
    send(
        &main,
        &writer,
        &[
            event(failed.get(), 1),
            event(first, 2),
            event(reserved, 3),
            event(first, 4),
        ],
    );
    assert_eq!(seen.get(), first);
    assert_eq!(source.pending(), 1);
    send(&main, &writer, &[event(nested.get(), 5)]);
    assert_eq!(source.pending(), 0);
}
#[test]
fn a_foreign_crtc_cannot_consume_the_completion_for_a_matching_cookie() {
    let (main, _reader, writer, source) = fixture();
    let seen = Rc::new(Cell::new(None));
    let token = accepted(&source, {
        let seen = seen.clone();
        move |event| seen.set(Some(event.sequence))
    });
    let correct = event(token, 3);
    let foreign = PageFlipEvent {
        crtc_id: correct.crtc_id + 1,
        sequence: 1,
        ..correct
    };
    let missing = PageFlipEvent {
        crtc_id: 0,
        sequence: 2,
        ..correct
    };
    send(&main, &writer, &[foreign, missing]);
    assert_eq!(seen.get(), None);
    assert_eq!(source.pending(), 1);
    send(&main, &writer, &[correct, correct]);
    assert_eq!(seen.get(), Some(3));
    assert_eq!(source.pending(), 0);
}

#[test]
fn source_rejects_second_reader_on_same_file_and_drop_unwatches() {
    let (main, reader, writer, source) = fixture();
    match DrmPageFlipSource::new(main.event_loop().clone(), reader.clone()) {
        Err(error) => assert_eq!(error.kind(), io::ErrorKind::AlreadyExists),
        Ok(_) => panic!("duplicate reader"),
    }
    let stale = accepted(&source, |_| panic!("destroyed source"));
    drop(source);
    let fresh = DrmPageFlipSource::new(main.event_loop().clone(), reader).unwrap();
    let delivered = Rc::new(Cell::new(0));
    let token = accepted(&fresh, {
        let delivered = delivered.clone();
        move |_| delivered.set(1)
    });
    send(&main, &writer, &[event(stale, 1), event(token, 2)]);
    assert_eq!(delivered.get(), 1);
}
#[test]
fn native_reader_invalid_record_stores_error_and_stops_watch() {
    let (main, _reader, writer, source) = fixture();
    writer.send(&[1, 2, 3]).unwrap();
    main.event_loop().dispatch().unwrap();
    assert_eq!(
        source.take_error().unwrap().kind(),
        io::ErrorKind::InvalidData
    );
}

#[test]
fn eof_refuses_new_native_issue_but_retains_previous_owner_until_confirmed_removal() {
    let main = MainLoop::new().unwrap();
    let (reader, writer) = UnixStream::pair().unwrap();
    reader.set_nonblocking(true).unwrap();
    let source = DrmPageFlipSource::new(main.event_loop().clone(), Rc::new(reader)).unwrap();

    let lease = Rc::new(());
    let retained = Rc::downgrade(&lease);
    let accepted = source.submit(10, move |_| drop(lease), |_| true).unwrap();
    assert_ne!(accepted, 0);
    drop(writer);
    main.event_loop().dispatch().unwrap();
    assert_eq!(
        source.take_error().unwrap().kind(),
        io::ErrorKind::UnexpectedEof
    );
    assert!(!source.is_removed());

    let issued = Cell::new(false);
    let receipt = source.submit(
        10,
        |_| {},
        |_| {
            issued.set(true);
            true
        },
    );
    assert!(
        !issued.get(),
        "issued native commit after losing its event reader"
    );
    assert!(receipt.is_none());
    assert_eq!(source.pending(), 1);
    assert!(retained.upgrade().is_some());
    main.event_loop().dispatch().unwrap();
    assert!(
        source.take_error().is_none(),
        "report reader loss only once"
    );
    let (_other_loop, _reader, _writer, other) = fixture();
    assert!(
        other.submit(10, |_| {}, |_| true).is_some(),
        "another DRM file is unaffected"
    );

    source.stop_removed_device();
    assert!(source.is_removed());
    assert_eq!(source.pending(), 0);
    assert!(retained.upgrade().is_none());
}
