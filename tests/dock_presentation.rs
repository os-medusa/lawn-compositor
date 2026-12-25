// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::shell::dock::dock_presentation::*;
use lawn_toolkit::ui::frame_client::FrameClients;
use std::{cell::Cell, rc::Rc};
fn keys(values: &[&str]) -> Vec<String> {
    values.iter().map(|s| (*s).into()).collect()
}
fn entry(p: &DockPresentation, key: &str) -> Entry {
    p.entries()
        .into_iter()
        .find(|e| e.key == key)
        .unwrap_or_default()
}
fn frame(frames: &FrameClients, ms: f64) {
    frames.tick((ms * 1e6) as u64);
}
#[test]
fn source_finished_leaving_icon_announces_the_frame_that_drops_it() {
    let frames = FrameClients::default();
    let p = DockPresentation::new(&frames);
    p.set_keys(&keys(&["files", "terminal"]));
    p.set_animations_enabled(true);
    let changes = Rc::new(Cell::new(0));
    p.set_on_changed({
        let c = changes.clone();
        move || c.set(c.get() + 1)
    });
    p.set_keys(&keys(&["files"]));
    assert_eq!(p.entries().len(), 2);
    let start = 1000. - FRAME_INTERVAL_MS;
    frame(&frames, 1000.);
    frame(&frames, start + DURATION_MS - 0.0001);
    assert_eq!(p.entries().len(), 2);
    let before = changes.get();
    frame(&frames, start + DURATION_MS + 1.);
    assert_eq!(p.entries().len(), 1);
    assert_eq!(changes.get(), before + 1);
    assert!(!p.is_running());
}
#[test]
fn source_leaving_icon_fades_where_it_is() {
    let frames = FrameClients::default();
    let p = DockPresentation::new(&frames);
    p.set_keys(&keys(&["files", "terminal", "editor"]));
    p.set_animations_enabled(true);
    p.set_keys(&keys(&["files", "editor"]));
    let terminal_at = p.position(&entry(&p, "terminal"));
    frame(&frames, 1000.);
    frame(&frames, 1000. + DURATION_MS / 2.);
    assert_eq!(p.position(&entry(&p, "terminal")), terminal_at);
    let opacity = p.appearance(&entry(&p, "terminal"));
    assert!(opacity > 0. && opacity < 1.);
    assert!(p.length() < 3. * 70.);
    assert!(p.position(&entry(&p, "editor")) < 2. * 70.);
    frame(&frames, 1000. + DURATION_MS);
    assert_eq!(p.entries().len(), 2);
}
#[test]
fn source_new_icon_delayed_reveal_and_removal_mid_reveal() {
    let frames = FrameClients::default();
    let p = DockPresentation::new(&frames);
    p.set_keys(&keys(&["files", "editor"]));
    p.set_animations_enabled(true);
    p.set_opens_for_new_icons(true);
    p.set_keys(&keys(&["files", "editor", "terminal"]));
    let start = 1000. - FRAME_INTERVAL_MS;
    let reveal = start + REVEAL_DELAY_MS;
    frame(&frames, 1000.);
    frame(&frames, reveal - 1.);
    assert_eq!(p.appearance(&entry(&p, "terminal")), 0.);
    assert_eq!(p.icon_scale(&entry(&p, "terminal")), 0.);
    assert!(p.length() > 2. * 70.);
    let mut last = 0.;
    let mut ms = FRAME_INTERVAL_MS;
    while ms < REVEAL_DURATION_MS - 10. {
        frame(&frames, reveal + ms);
        let scale = p.icon_scale(&entry(&p, "terminal"));
        assert_eq!(scale, p.appearance(&entry(&p, "terminal")));
        assert!(scale > last && scale < 1.);
        last = scale;
        ms += FRAME_INTERVAL_MS;
    }
    frame(&frames, reveal + REVEAL_DURATION_MS / 2.);
    assert!((p.icon_scale(&entry(&p, "terminal")) - (1. - 0.5f64.powi(5))).abs() < 1e-6);
    frame(&frames, start + OPENING_DURATION_MS + 1.);
    assert_eq!(p.length(), 3. * 70.);
    frame(&frames, reveal + REVEAL_DURATION_MS + 1.);
    assert_eq!(p.icon_scale(&entry(&p, "terminal")), 1.);
    assert!(!p.is_running());
    p.set_keys(&keys(&["files", "editor", "calendar"]));
    frame(&frames, 2000.);
    frame(&frames, 2000. + REVEAL_DELAY_MS + 30.);
    let shown = p.appearance(&entry(&p, "calendar"));
    assert!(shown > 0. && shown < 1.);
    p.set_keys(&keys(&["files", "editor"]));
    assert_eq!(p.appearance(&entry(&p, "calendar")), shown);
    assert_eq!(p.icon_scale(&entry(&p, "calendar")), 1.);
}
#[test]
fn source_drag_slot_section_and_resize_contracts_use_actual_frame_registry() {
    let requests = Rc::new(Cell::new(0));
    let frames = FrameClients::new({
        let c = requests.clone();
        move || c.set(c.get() + 1)
    });
    let p = DockPresentation::new(&frames);
    p.set_keys(&keys(&["launchpad", "files", "terminal"]));
    p.set_section(2, 24., false);
    assert_eq!(p.target_length(), 234.);
    assert_eq!(p.section_position(), 140.);
    assert_eq!(p.position(&entry(&p, "terminal")), 164.);
    p.begin_drag(1, true);
    assert_eq!(p.removed_row(), 1);
    assert_eq!(p.appearance(&entry(&p, "files")), 0.);
    assert_eq!(p.placeholder(), 1);
    assert_eq!(p.source_row_for_slot(1), 2);
    p.set_drop_slot(2, false);
    assert!(!p.placeholder_pinned());
    p.end_drag();
    assert!(!p.is_dragging());
    assert_eq!(p.appearance(&entry(&p, "files")), 1.);
    assert_eq!(p.position(&entry(&p, "files")), 70.);
    p.set_animations_enabled(true);
    p.set_pitch(90., true);
    assert!(p.is_running());
    assert!(requests.get() > 0);
    assert_eq!(p.length(), 234.);
    frame(&frames, 1000.);
    assert!(p.length() > 234. && p.length() < 294.);
    frame(&frames, 1300.);
    assert_eq!(p.length(), 294.);
    assert_eq!(p.resize_progress(), 1.);
    assert!(!p.is_running());
}
