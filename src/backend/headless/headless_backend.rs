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
    io,
    rc::{Rc, Weak},
    time::Duration,
};
type RenderFrame = Rc<dyn Fn(u64) -> io::Result<()>>;

pub struct HeadlessBackend {
    compositor: SurfaceDispatcher,
    output_count: i32,
    clock: Rc<Timer>,
    event_loop: Weak<EventLoop>,
    render: RefCell<Option<RenderFrame>>,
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
            event_loop: Rc::downgrade(ev),
            render: RefCell::default(),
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
    /// Install an actual offscreen render owner before the virtual output
    /// accepts any client frame. The initial successful GPU render is a
    /// readiness prerequisite, not a presentation or callback credit.
    #[cfg(any(feature = "vulkan", test))]
    pub(crate) fn install_render_hook(&self, render: RenderFrame) -> io::Result<()> {
        if self.generation.get() != 0 || self.render.borrow().is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "headless render owner cannot be replaced after startup",
            ));
        }
        render(0)?;
        self.render.replace(Some(render));
        Ok(())
    }
    pub fn has_render_hook(&self) -> bool {
        self.render.borrow().is_some()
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
        let render = self.render.borrow().clone();
        if let Some(render) = render
            && let Err(error) = render(generation)
        {
            // Never replace a failed selected renderer with synthetic frame
            // callbacks or an incomplete frame. Tear down the virtual test
            // session before it can acknowledge a failed GPU submission.
            crate::core::logging::cf_scene().log(crate::core::logging::LogLevel::Critical, |log| {
                log.append(&format!("Headless renderer failed: {error}"));
            });
            self.stop_clock();
            if let Some(event_loop) = self.event_loop.upgrade() {
                event_loop.quit(1);
            }
            return;
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::main_loop::MainLoop;

    #[test]
    fn actual_render_hook_gates_virtual_frame_credit_and_never_falls_back() {
        let main = MainLoop::new().unwrap();
        let backend = HeadlessBackend::new(
            SurfaceDispatcher::new(main.event_loop().clone()),
            main.event_loop(),
            1,
        );
        let failed = backend
            .install_render_hook(Rc::new(|_| Err(io::Error::other("startup render failed"))));
        assert!(failed.is_err());
        assert!(!backend.has_render_hook());
        let drawn = Rc::new(RefCell::new(Vec::new()));
        let copy = drawn.clone();
        backend
            .install_render_hook(Rc::new(move |generation| {
                copy.borrow_mut().push(generation);
                if generation < 2 {
                    Ok(())
                } else {
                    Err(io::Error::other("draw failed"))
                }
            }))
            .unwrap();
        let presented = Rc::new(Cell::new(0));
        let count = presented.clone();
        let _watch = backend
            .about_to_present
            .connect(move |_| count.set(count.get() + 1));
        assert_eq!(*drawn.borrow(), vec![0]);
        assert_eq!(
            presented.get(),
            0,
            "initial render is not a presentation credit"
        );
        backend.start_clock();
        backend.present();
        assert_eq!(*drawn.borrow(), vec![0, 1]);
        assert_eq!(presented.get(), 1);
        backend.present();
        assert_eq!(*drawn.borrow(), vec![0, 1, 2]);
        assert_eq!(
            presented.get(),
            1,
            "failed actual render cannot acknowledge virtual frames"
        );
        assert!(!backend.running.get());
        assert!(backend.has_render_hook(), "no synthetic fallback");
        backend.request_frame();
        backend.present();
        assert_eq!(*drawn.borrow(), vec![0, 1, 2]);
    }
}
