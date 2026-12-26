// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
#![cfg(feature = "gpui-content")]
use gpui::{PlatformInput, TouchEvent, TouchPhase, point, px};
use lawn_compositor::{
    render::output_scheduler::monotonic_now, toolkit::gpui_touch_input::GpuiTouchInput,
};
use lawn_toolkit::base::geometry::PointF;
fn p(x: f64, y: f64) -> PointF {
    PointF::new(x, y)
}
fn event(input: PlatformInput) -> TouchEvent {
    let PlatformInput::Touch(event) = input else {
        panic!("raw GPUI touch, never mouse/synthetic gesture")
    };
    event
}
#[test]
fn raw_gpui_touch_uses_fresh_ids_source_positions_and_monotonic_samples() {
    let mut mapper = GpuiTouchInput::default();
    let now = monotonic_now();
    let a = event(mapper.down(now, 4, p(10.5, 20.25)).unwrap());
    let b = event(mapper.down(now, 7, p(200., -4.)).unwrap());
    assert_ne!(a.id, b.id);
    assert_eq!(a.phase, TouchPhase::Started);
    assert_eq!(a.position, point(px(10.5), px(20.25)));
    assert!(a.force.is_none() && a.predicted_position.is_none());
    assert!(a.timestamp.is_some() && b.timestamp.is_some());
    assert!(mapper.down(now, 4, p(12., 14.)).is_none());
    let moved = event(
        mapper
            .motion(now.saturating_sub(100_000_000), 4, p(30.5, 40.25))
            .unwrap(),
    );
    assert_eq!(moved.id, a.id);
    assert_eq!(moved.phase, TouchPhase::Moved);
    assert_eq!(moved.position, point(px(30.5), px(40.25)));
    assert_eq!(moved.timestamp, a.timestamp); // regressed hardware time clamped
    let ended = event(mapper.up(i64::MAX, 4).unwrap());
    assert_eq!(ended.id, a.id);
    assert_eq!(ended.phase, TouchPhase::Ended);
    assert_eq!(ended.position, moved.position);
    assert!(ended.timestamp.unwrap() >= moved.timestamp.unwrap());
    assert!(ended.timestamp.unwrap() <= gpui::Instant::now());
    assert!(mapper.up(now, 4).is_none() && mapper.motion(now, 4, p(0., 0.)).is_none());
    let c = event(mapper.down(now, 4, p(2., 3.)).unwrap());
    assert_ne!(c.id, a.id);
    assert_ne!(c.id, b.id);
    let cancelled = mapper.cancel().into_iter().map(event).collect::<Vec<_>>();
    assert_eq!(cancelled.len(), 2);
    assert!(
        cancelled
            .iter()
            .all(|touch| touch.phase == TouchPhase::Cancelled)
    );
    let old_b = cancelled.iter().find(|touch| touch.id == b.id).unwrap();
    assert_eq!(old_b.position, b.position);
    assert_eq!(old_b.timestamp, b.timestamp);
    let old_c = cancelled.iter().find(|touch| touch.id == c.id).unwrap();
    assert_eq!(old_c.position, c.position);
    assert_eq!(old_c.timestamp, c.timestamp);
    assert!(mapper.cancel().is_empty());
    assert!(mapper.up(now, 4).is_none());
    let d = event(mapper.down(now, 4, p(0., 0.)).unwrap());
    assert_ne!(d.id, c.id);
}
#[test]
fn raw_gpui_touch_never_mixes_unknown_and_sampled_timestamps() {
    let mut mapper = GpuiTouchInput::default();
    assert!(mapper.down(0, 1, p(f64::NAN, 2.)).is_none());
    let down = event(mapper.down(-1, 1, p(10., 20.)).unwrap());
    assert!(down.timestamp.is_none());
    let moved = event(mapper.motion(monotonic_now(), 1, p(11., 22.)).unwrap());
    assert_eq!(moved.id, down.id);
    assert!(moved.timestamp.is_none());
    let ended = event(mapper.up(monotonic_now(), 1).unwrap());
    assert!(ended.timestamp.is_none());
    let sampled = event(mapper.down(monotonic_now(), 1, p(2., 3.)).unwrap());
    assert!(sampled.timestamp.is_some());
    let moved = event(mapper.motion(-1, 1, p(3., 4.)).unwrap());
    assert_eq!(moved.timestamp, sampled.timestamp);
    let cancel = event(mapper.cancel().pop().unwrap());
    assert_eq!(cancel.timestamp, moved.timestamp);
    assert_eq!(cancel.position, moved.position);
    assert_eq!(cancel.phase, TouchPhase::Cancelled);
}
