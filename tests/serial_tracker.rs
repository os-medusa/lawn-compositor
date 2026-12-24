// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//
// Derived from chromium/src/components/exo/wayland/serial_tracker_unittest.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use lawn_compositor::wayland::{
    serial_tracker::EventType::*,
    server::Server,
    server_util::{
        client_point_to_logical, client_rect, client_rect_to_logical, logical_to_client,
        now_in_milliseconds,
    },
};
use lawn_toolkit::base::geometry::{Point, PointF, Rect};

#[test]
fn original_serials_sequential_and_buttons_tracked_separately() {
    let server = Server::new(()).unwrap();
    let t = server.serial_tracker();
    assert_eq!(t.event_type(0), None);
    assert_eq!(t.event_type(1), None);
    let expected = [
        PointerLeftButtonDown,
        PointerLeftButtonUp,
        TouchDown,
        PointerMiddleButtonDown,
        PointerRightButtonDown,
        PointerForwardButtonDown,
        PointerBackButtonDown,
        PointerMiddleButtonUp,
        PointerRightButtonUp,
        PointerForwardButtonUp,
        PointerBackButtonUp,
        PointerEnter,
        PointerLeave,
        TouchUp,
        OtherEvent,
    ];
    for (n, event) in expected.into_iter().enumerate() {
        assert_eq!(t.next_serial(event), n as u32 + 1);
        assert_eq!(t.event_type(n as u32 + 1), Some(event));
        assert_eq!(t.event_type(n as u32 + 2), None);
    }
    for (n, event) in expected.into_iter().enumerate() {
        assert_eq!(t.event_type(n as u32 + 1), Some(event));
    }
}
#[test]
fn original_serials_age_key_reuse_and_shutdown() {
    let server = Server::new(()).unwrap();
    let tracker = server.serial_tracker();
    let first = tracker.next_serial(TouchDown);
    for _ in 0..1024 {
        tracker.next_serial(OtherEvent);
    }
    assert_eq!(tracker.event_type(first), None);
    let last = tracker.next_serial(TouchUp);
    assert_eq!(tracker.event_type(last), Some(TouchUp));
    assert_eq!(tracker.event_type(last - 1), Some(OtherEvent));
    let key = tracker.maybe_next_key_serial();
    assert_eq!(tracker.maybe_next_key_serial(), key);
    tracker.reset_key_serial();
    let second = tracker.maybe_next_key_serial();
    assert_ne!(second, key);
    assert_eq!(tracker.event_type(second), Some(OtherEvent));
    server.shutdown().unwrap();
    assert_eq!(tracker.next_serial(OtherEvent), 0);
}
#[test]
fn original_serial_type_names_and_range_string() {
    assert_eq!(PointerEnter.as_str(), "pointer_enter");
    assert_eq!(PointerLeftButtonDown.as_str(), "left_button_down");
    assert_eq!(TouchUp.as_str(), "touch_up");
    assert_eq!(OtherEvent.as_str(), "other event");
    let server = Server::new(()).unwrap();
    assert_eq!(server.serial_tracker().next_serial(OtherEvent), 1);
    assert_eq!(server.serial_tracker().to_string(), "min=1, max=2");
}
#[test]
fn original_client_rect_edges_clamped_and_negative_sizes_empty() {
    let limit = 1 << 24;
    assert_eq!(client_rect(10, 20, 30, 40), Rect::new(10, 20, 30, 40));
    assert_eq!(client_rect(-5, -6, 10, 12), Rect::new(-5, -6, 10, 12));
    assert!(client_rect(10, 20, -30, 40).is_empty());
    assert!(client_rect(10, 20, 30, 0).is_empty());
    assert_eq!(
        client_rect(1828966744, 0, 1353190006, 1),
        Rect::new(limit, 0, 0, 1)
    );
    assert_eq!(
        client_rect(0, 0, i32::MAX, i32::MAX),
        Rect::new(0, 0, limit, limit)
    );
    assert_eq!(
        client_rect(i32::MIN, i32::MIN, i32::MAX, 5),
        Rect::new(-limit, -limit, limit - 1, 0)
    );
    assert_eq!(
        client_rect(-limit - 10, 0, 20, 1),
        Rect::new(-limit, 0, 10, 1)
    );
}
#[test]
fn source_client_scale_outward_edges_points_and_native_monotonic_time() {
    assert_eq!(
        client_rect_to_logical(Rect::new(-1, -1, 2, 2), 1.5),
        Rect::new(-1, -1, 2, 2)
    );
    assert_eq!(
        client_rect_to_logical(Rect::new(1, 2, 3, 4), 2.),
        Rect::new(0, 1, 2, 2)
    );
    assert_eq!(
        client_rect_to_logical(Rect::new(5, 5, 0, 0), 2.),
        Rect::new(5, 5, 0, 0)
    );
    assert_eq!(
        client_point_to_logical(Point::new(-3, 3), 2.),
        Point::new(-2, 2)
    );
    assert_eq!(
        logical_to_client(PointF::new(1.25, -2.), 2.),
        PointF::new(2.5, -4.)
    );
    let t = now_in_milliseconds();
    std::thread::sleep(std::time::Duration::from_millis(2));
    let elapsed = now_in_milliseconds().wrapping_sub(t);
    assert!(elapsed >= 1 && elapsed < 1000);
}
