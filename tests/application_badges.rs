// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::shell::common::{
    application_badges::{ApplicationBadges, BadgeInteger},
    count_badge::*,
};
use lawn_toolkit::base::geometry::{RectF, SizeF};
use std::{cell::Cell, rc::Rc};
#[test]
fn source_badge_ids_counts_visibility_and_disappearing_sender() {
    assert_eq!(
        ApplicationBadges::desktop_id("application://org.telegram.desktop.desktop"),
        "org.telegram.desktop"
    );
    assert_eq!(ApplicationBadges::desktop_id("application://code"), "code");
    assert_eq!(
        ApplicationBadges::desktop_id("file:///usr/share/applications/code.desktop"),
        ""
    );
    let badges = ApplicationBadges::default();
    let changes = Rc::new(Cell::new(0));
    let _c = badges.changed.connect({
        let c = changes.clone();
        move |_| c.set(c.get() + 1)
    });
    let uri = "application://org.example.Chat.desktop";
    badges.update(":1.2", uri, Some(BadgeInteger::I64(7)), Some(true));
    assert_eq!(badges.count("org.example.chat"), 7);
    assert_eq!(changes.get(), 1);
    badges.update(":1.2", uri, Some(BadgeInteger::U32(120)), None);
    assert_eq!(badges.count("org.example.Chat"), 120);
    badges.update(":1.2", uri, None, Some(false));
    assert_eq!(badges.count("org.example.Chat"), 0);
    badges.update(":1.2", uri, None, Some(true));
    assert_eq!(badges.count("org.example.Chat"), 120);
    badges.update(":1.2", uri, Some(BadgeInteger::I32(0)), None);
    assert_eq!(badges.count("org.example.Chat"), 0);
    badges.update(":1.2", uri, Some(BadgeInteger::U64(u64::MAX)), None);
    assert_eq!(badges.count("org.example.Chat"), i64::MAX);
    badges.update(":1.3", uri, Some(BadgeInteger::I64(3)), None);
    assert_eq!(badges.count("org.example.Chat"), 3);
    let before = changes.get();
    badges.sender_vanished(":1.2");
    assert_eq!(badges.count("org.example.Chat"), 3);
    assert_eq!(changes.get(), before);
    badges.sender_vanished(":1.3");
    assert_eq!(badges.count("org.example.Chat"), 0);
    assert_eq!(changes.get(), before + 1);
}
#[test]
fn source_badge_text_and_measured_ink_geometry() {
    for (count, text) in [
        (0, ""),
        (1, "1"),
        (99, "99"),
        (100, "99+"),
        (9999, "99+"),
        (-1, ""),
    ] {
        assert_eq!(text_for(count), text);
    }
    assert_eq!(height_for(54., DOCK_RATIO), 18.);
    assert_eq!(height_for(54., LAUNCHPAD_RATIO), 14.);
    assert_eq!(font_size_for(54., DOCK_RATIO), 11.);
    let icon = RectF::new(10., 20., 54., 54.);
    let ink = RectF::new(1., -8., 22., 8.);
    let badge = place(100, icon, DOCK_RATIO, ink, 1.5).unwrap();
    assert_eq!(badge, RectF::new(36., 16., 32., 18.));
    assert_eq!(
        label_layout(SizeF::new(32., 18.), SizeF::new(24., 12.), ink, 10.),
        RectF::new(4., 3., 24., 12.)
    );
    assert!(place(0, icon, DOCK_RATIO, ink, 1.).is_none());
}
