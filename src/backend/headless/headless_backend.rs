// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
use crate::{
    compositor::{fence_watch::SurfaceDispatcher, output::Output},
    wayland::server_util::now_in_milliseconds,
};
use lawn_toolkit::base::{
    event_loop::EventLoop,
    geometry::Size,
    signal::{Signal, Subscription},
    timer::Timer,
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};
pub struct HeadlessBackend {
    compositor: SurfaceDispatcher,
    output_count: i32,
    clock: Rc<Timer>,
    repaint: RefCell<Option<Subscription>>,
    generation: Cell<u64>,
    running: Cell<bool>,
    pub about_to_present: Signal<()>,
}
impl HeadlessBackend {
    pub const fn output_size() -> Size {
        Size::new(1920, 1080)
    }
    pub fn new(compositor: SurfaceDispatcher, ev: &Rc<EventLoop>, output_count: i32) -> Rc<Self> {
        Rc::new(Self {
            compositor,
            output_count,
            clock: Timer::new(ev),
            repaint: RefCell::default(),
            generation: 0.into(),
            running: Cell::new(false),
            about_to_present: Signal::default(),
        })
    }
    pub fn create_outputs(&self, primary: &mut Output) -> Vec<Output> {
        primary.pixel_size = Self::output_size();
        primary.physical_size_mm = Size::new(509, 286);
        primary.model = "headless".into();
        primary.name = "Cutefish-1".into();
        primary.refresh_milli_hz = 60000;
        primary.preferred = true;
        (1..self.output_count)
            .map(|index| Output {
                pixel_size: primary.pixel_size,
                physical_size_mm: primary.physical_size_mm,
                refresh_milli_hz: primary.refresh_milli_hz,
                preferred: true,
                name: format!("Cutefish-{}", index + 1),
                model: format!("headless-{}", index + 1),
                ..Output::default()
            })
            .collect()
    }
    pub fn start_clock(self: &Rc<Self>) {
        if self.running.replace(true) {
            return;
        }
        self.clock.set_single_shot(true);
        let weak = Rc::downgrade(self);
        let subscription = self.compositor.read(|tree| {
            tree.repaint_needed.connect(move |_| {
                if let Some(backend) = weak.upgrade() {
                    backend.request_frame();
                }
            })
        });
        self.repaint.replace(Some(subscription));
        let weak = Rc::downgrade(self);
        self.clock.on_timeout(move |_| {
            if let Some(backend) = weak.upgrade() {
                backend.present();
            }
        });
        self.request_frame();
    }
    pub fn stop_clock(&self) {
        self.running.set(false);
        self.repaint.take();
        self.clock.stop();
    }
    pub fn request_frame(&self) {
        // Source coalesces requests without moving the already armed due time.
        if self.running.get() && !self.clock.is_active() {
            let _ = self.clock.start_with(Duration::from_millis(16));
        }
    }
    fn present(&self) {
        if !self.running.get() {
            return;
        }
        let generation = self.generation.get().wrapping_add(1);
        self.generation.set(generation);
        self.about_to_present.emit(());
        if !self.running.get() {
            return;
        }
        if self
            .compositor
            .mutate(|tree| tree.frame_submitted_all(generation))
            .is_ok()
        {
            let _ = self
                .compositor
                .frame_drawn_all(now_in_milliseconds(), generation);
        }
    }
}
