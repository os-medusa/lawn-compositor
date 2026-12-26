// SPDX-FileCopyrightText: 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//
// Scheduling assertions from tests/shell_test.cpp. Fixture windows exercise
// the real WindowRenderer port, not a production compositor or GPUI host.

use lawn_compositor::compositor::content_producer::ContentProducer;
use lawn_compositor::shell::window_renderer::{ShellWindowId, WindowRenderer, WindowRendererHost};
use lawn_toolkit::base::geometry::Rect;
use std::collections::BTreeMap;

const PANEL: ShellWindowId = ShellWindowId::new(1);
const OSD: ShellWindowId = ShellWindowId::new(2);
const RED: u32 = 0xffff0000;
const BLUE: u32 = 0xff0000ff;
const CYAN: u32 = 0xff00ffff;
const WHITE: u32 = 0xffffffff;

fn output() -> Rect {
    Rect::new(0, 0, 1000, 800)
}
fn panel_bounds() -> Rect {
    Rect::new(0, 0, 1000, 40)
}
fn osd_bounds() -> Rect {
    Rect::new(400, 600, 200, 100)
}

#[derive(Clone, Copy, Debug)]
struct FixtureWindow {
    bounds: Rect,
    color: u32,
    texture: Option<u32>,
    uploads: usize,
}

#[derive(Clone, Copy)]
enum DuringFrame {
    ChangeOsd,
    CancelOsd,
    ReschedulePanel,
    MoveOsd(Rect),
}

#[derive(Default)]
struct Host {
    windows: BTreeMap<u64, FixtureWindow>,
    repaints: usize,
    batches: usize,
    in_batch: bool,
    frames: Vec<(ShellWindowId, u64)>,
    panel_action: Option<DuringFrame>,
}

struct Renderer {
    frame_time_ms: f64,
}

impl Host {
    fn show(&mut self, queue: &mut WindowRenderer, id: ShellWindowId, bounds: Rect, color: u32) {
        self.windows.insert(
            id.get(),
            FixtureWindow {
                bounds,
                color,
                texture: None,
                uploads: 0,
            },
        );
        queue.schedule_render(self, id);
    }

    fn hide(&mut self, queue: &mut WindowRenderer, id: ShellWindowId) {
        queue.cancel(id);
        self.windows.remove(&id.get());
    }

    fn color(&mut self, queue: &mut WindowRenderer, id: ShellWindowId, color: u32) {
        if let Some(window) = self.windows.get_mut(&id.get()) {
            window.color = color;
            queue.schedule_render(self, id);
        }
    }

    fn window(&self, id: ShellWindowId) -> &FixtureWindow {
        &self.windows[&id.get()]
    }

    fn output_frame(&mut self, queue: &mut WindowRenderer, time: f64, viewport: Rect) {
        queue.produce_content_for_viewport(
            self,
            &mut Renderer {
                frame_time_ms: time,
            },
            viewport,
        );
        assert!(!self.in_batch);
    }
    fn frame(&mut self, queue: &mut WindowRenderer, time: f64) {
        // Mirrors Compositor::updateTextures: content production precedes
        // later scene surface updates/composition.
        ContentProducer::produce_content(
            queue,
            self,
            &mut Renderer {
                frame_time_ms: time,
            },
        );
        assert!(!self.in_batch);
    }
}

impl WindowRendererHost for Host {
    type Renderer = Renderer;

    fn schedule_repaint(&mut self) {
        self.repaints += 1;
    }

    fn drawn_bounds(&self, window: ShellWindowId) -> Rect {
        self.window(window).bounds
    }

    fn frame_time_ms(renderer: &Renderer) -> f64 {
        renderer.frame_time_ms
    }

    fn with_panel_batch<T>(
        &mut self,
        renderer: &mut Renderer,
        produce: impl FnOnce(&mut Self, &mut Renderer) -> T,
    ) -> T {
        assert!(!self.in_batch);
        self.in_batch = true;
        self.batches += 1;
        let result = produce(self, renderer);
        self.in_batch = false;
        result
    }

    fn produce_frame(
        &mut self,
        windows: &mut WindowRenderer,
        _renderer: &mut Renderer,
        id: ShellWindowId,
        time: u64,
    ) {
        assert!(self.in_batch);
        self.frames.push((id, time));
        if id == PANEL {
            match self.panel_action.take() {
                Some(DuringFrame::ChangeOsd) => self.color(windows, OSD, CYAN),
                Some(DuringFrame::CancelOsd) => self.hide(windows, OSD),
                Some(DuringFrame::ReschedulePanel) => windows.schedule_render(self, PANEL),
                Some(DuringFrame::MoveOsd(bounds)) => {
                    self.windows.get_mut(&OSD.get()).unwrap().bounds = bounds
                }
                None => {}
            }
        }
        let window = self.windows.get_mut(&id.get()).unwrap();
        window.texture = Some(window.color);
        window.uploads += 1;
    }
}

#[test]
fn the_first_frame_is_rendered_before_the_window_is_composed() {
    let mut host = Host::default();
    let mut windows = WindowRenderer::new();
    host.show(&mut windows, PANEL, panel_bounds(), RED);
    assert!(host.repaints > 0);
    assert!(windows.is_scheduled(PANEL));
    assert!(windows.has_pending_content(&host, &output()));
    assert!(!windows.has_pending_content(&host, &Rect::new(0, 400, 1000, 400)));
    assert_eq!(host.window(PANEL).texture, None);
    host.frame(&mut windows, 10.0);
    assert_eq!(host.window(PANEL).texture, Some(RED));
    assert!(!windows.is_scheduled(PANEL));
    assert!(!windows.has_pending_content(&host, &output()));
    assert_eq!(host.window(PANEL).bounds, panel_bounds());
}

#[test]
fn dirty_windows_render_together_in_one_pass_per_frame() {
    let mut host = Host::default();
    let mut windows = WindowRenderer::new();
    host.show(&mut windows, PANEL, panel_bounds(), RED);
    host.show(&mut windows, OSD, osd_bounds(), BLUE);
    let passes = windows.pass_count();
    host.frame(&mut windows, 12.5);
    assert_eq!(windows.pass_count(), passes + 1);
    assert_eq!(windows.last_pass(), &[PANEL, OSD]);
    assert_eq!(host.frames, vec![(PANEL, 12_500_000), (OSD, 12_500_000)]);
    assert_eq!(host.batches, 1);
    assert_eq!(host.window(OSD).texture, Some(BLUE));
    host.frame(&mut windows, 13.0);
    assert_eq!(windows.pass_count(), passes + 1);
    assert_eq!(windows.last_pass(), &[PANEL, OSD]);
    host.color(&mut windows, OSD, CYAN);
    assert!(windows.has_pending_content(&host, &osd_bounds()));
    assert!(!windows.has_pending_content(&host, &Rect::new(0, 0, 100, 100)));
    let uploads = host.window(PANEL).uploads;
    host.frame(&mut windows, 14.0);
    assert_eq!(windows.pass_count(), passes + 2);
    assert_eq!(windows.last_pass(), &[OSD]);
    assert_eq!(host.window(OSD).texture, Some(CYAN));
    assert_eq!(host.window(PANEL).uploads, uploads);
    host.hide(&mut windows, OSD);
    host.color(&mut windows, OSD, WHITE);
    assert!(!windows.is_scheduled(OSD));
    host.show(&mut windows, OSD, osd_bounds(), WHITE);
    host.frame(&mut windows, 15.0);
    assert_eq!(host.window(OSD).texture, Some(WHITE));
}

#[test]
fn a_window_changed_by_another_windows_frame_is_drawn_in_the_same_frame() {
    let mut host = Host::default();
    let mut windows = WindowRenderer::new();
    host.show(&mut windows, PANEL, panel_bounds(), RED);
    host.show(&mut windows, OSD, osd_bounds(), BLUE);
    host.frame(&mut windows, 1.0);
    host.panel_action = Some(DuringFrame::ChangeOsd);
    windows.schedule_render(&mut host, PANEL);
    let passes = windows.pass_count();
    host.frame(&mut windows, 2.0);
    assert_eq!(windows.pass_count(), passes + 1);
    assert_eq!(windows.last_pass(), &[PANEL, OSD]);
    assert_eq!(host.window(OSD).texture, Some(CYAN));
    assert!(!windows.is_scheduled(OSD));
    assert_eq!(&host.frames[2..], &[(PANEL, 2_000_000), (OSD, 2_000_000)]);
}

#[test]
fn canceled_window_is_removed_from_current_pass() {
    let mut host = Host::default();
    let mut windows = WindowRenderer::new();
    host.show(&mut windows, PANEL, panel_bounds(), RED);
    host.show(&mut windows, OSD, osd_bounds(), BLUE);
    host.panel_action = Some(DuringFrame::CancelOsd);
    host.frame(&mut windows, -1.0);
    assert_eq!(windows.last_pass(), &[PANEL]);
    assert_eq!(host.frames, vec![(PANEL, 0)]);
    assert!(!windows.is_scheduled(OSD));
}

#[test]
fn already_drawn_window_waits_for_next_frame_and_duplicate_repaint_coalesces() {
    let mut host = Host::default();
    let mut windows = WindowRenderer::new();
    host.show(&mut windows, PANEL, panel_bounds(), RED);
    windows.schedule_render(&mut host, PANEL);
    assert_eq!(host.repaints, 1);
    host.panel_action = Some(DuringFrame::ReschedulePanel);
    host.frame(&mut windows, 1.0);
    assert_eq!(windows.last_pass(), &[PANEL]);
    assert!(windows.is_scheduled(PANEL));
    host.frame(&mut windows, 2.0);
    assert!(!windows.is_scheduled(PANEL));
    assert_eq!(host.frames, vec![(PANEL, 1_000_000), (PANEL, 2_000_000)]);
}

#[test]
fn render_already_queued_window_once_when_invalidated_in_the_pass() {
    let mut host = Host::default();
    let mut windows = WindowRenderer::new();
    host.show(&mut windows, PANEL, panel_bounds(), RED);
    host.show(&mut windows, OSD, osd_bounds(), BLUE);
    host.panel_action = Some(DuringFrame::ChangeOsd);
    host.frame(&mut windows, 1.0);
    assert_eq!(windows.last_pass(), &[PANEL, OSD]);
    assert_eq!(host.window(OSD).texture, Some(CYAN));
    assert_eq!(host.window(OSD).uploads, 1);
    assert!(!windows.is_scheduled(OSD));
}

#[test]
fn disjoint_outputs_produce_only_their_pending_source_windows_and_spanning_once() {
    let left = Rect::new(0, 0, 100, 100);
    let right = Rect::new(100, 0, 100, 100);
    let mut host = Host::default();
    let mut windows = WindowRenderer::new();
    host.show(&mut windows, PANEL, Rect::new(0, 0, 20, 20), RED);
    host.show(&mut windows, OSD, Rect::new(110, 0, 20, 20), BLUE);
    assert!(windows.has_pending_content(&host, &left));
    assert!(windows.has_pending_content(&host, &right));
    host.output_frame(&mut windows, 1.0, left);
    assert_eq!(windows.last_pass(), &[PANEL]);
    assert_eq!(host.window(OSD).texture, None);
    assert!(!windows.has_pending_content(&host, &left));
    assert!(windows.has_pending_content(&host, &right));
    host.output_frame(&mut windows, 2.0, left);
    assert_eq!(host.batches, 1, "unrelated output opens no producer batch");
    host.output_frame(&mut windows, 3.0, right);
    assert_eq!(windows.last_pass(), &[OSD]);
    assert_eq!(host.window(OSD).texture, Some(BLUE));
    assert_eq!(host.batches, 2);

    // A spanning source window has one shared texture/demand, not one copy
    // of the render per interested output.
    host.windows.get_mut(&PANEL.get()).unwrap().bounds = Rect::new(90, 0, 20, 20);
    host.color(&mut windows, PANEL, CYAN);
    assert!(windows.has_pending_content(&host, &left));
    assert!(windows.has_pending_content(&host, &right));
    host.output_frame(&mut windows, 4.0, right);
    assert!(!windows.has_pending_content(&host, &left));
    host.output_frame(&mut windows, 5.0, left);
    assert_eq!(host.window(PANEL).uploads, 2);
    assert_eq!(host.batches, 3);
}

#[test]
fn render_induced_disjoint_work_and_move_are_kept_for_the_other_viewport() {
    let left = Rect::new(0, 0, 100, 100);
    let right = Rect::new(100, 0, 100, 100);
    let right_bounds = Rect::new(110, 0, 20, 20);
    let mut host = Host::default();
    let mut windows = WindowRenderer::new();
    host.show(&mut windows, PANEL, Rect::new(0, 0, 20, 20), RED);
    host.show(&mut windows, OSD, right_bounds, BLUE);
    host.output_frame(&mut windows, 1.0, left);
    host.output_frame(&mut windows, 1.0, right);
    host.panel_action = Some(DuringFrame::ChangeOsd);
    windows.schedule_render(&mut host, PANEL);
    host.output_frame(&mut windows, 2.0, left);
    assert_eq!(windows.last_pass(), &[PANEL]);
    assert_eq!(host.window(OSD).texture, Some(BLUE));
    assert!(windows.has_pending_content(&host, &right));
    host.output_frame(&mut windows, 3.0, right);
    assert_eq!(host.window(OSD).texture, Some(CYAN));

    // Both windows initially belong to this output pass. The first source
    // frame moves the second before its turn. Recheck actual drawn bounds.
    host.windows.get_mut(&OSD.get()).unwrap().bounds = Rect::new(50, 0, 20, 20);
    windows.schedule_render(&mut host, PANEL);
    host.color(&mut windows, OSD, WHITE);
    host.panel_action = Some(DuringFrame::MoveOsd(right_bounds));
    let old = host.window(OSD).uploads;
    host.output_frame(&mut windows, 4.0, left);
    assert_eq!(windows.last_pass(), &[PANEL]);
    assert_eq!(host.window(OSD).uploads, old);
    assert!(!windows.has_pending_content(&host, &left));
    assert!(windows.has_pending_content(&host, &right));
    host.output_frame(&mut windows, 5.0, right);
    assert_eq!(host.window(OSD).texture, Some(WHITE));
    assert_eq!(host.window(OSD).uploads, old + 1);
}
