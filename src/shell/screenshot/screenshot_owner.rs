// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// ScreenCapture::captureOutput uses the actual compositor grabber, notices
// the captured image, then encodes the result on the pinned Toolkit worker.
use super::{
    screen_capture::{Output, output_name},
    screen_grabber::ScreenGrabber,
    screenshot_service::{ScreenshotAction, ScreenshotBackend, ScreenshotService},
};
use crate::{core::capture_runtime::CaptureRuntime, display::display_manager::DisplayManager};
use lawn_toolkit::{
    base::{
        dbus::Connection,
        event_loop::EventLoop,
        thread_pool::{Job, ThreadPool},
    },
    ui::bitmap::Bitmap,
};
use std::{
    cell::RefCell,
    rc::{Rc, Weak},
    sync::OnceLock,
};
pub trait ScreenshotShellHost {
    fn supports_action(&self, _action: ScreenshotAction) -> bool {
        true
    }
    fn recording(&self) -> bool;
    fn take_screenshot(&self, to_clipboard: bool);
    fn take_partial_screenshot(&self, to_clipboard: bool);
    fn start_capture_mode(&self);
    fn stop_recording(&self);
    /// Mandatory source shutter/notification owner. Return false while the
    /// shell cannot report the capture; never hand out an invisible image.
    fn announce_taken(&self, image: &Bitmap<'_>) -> bool;
    fn release_freed_memory_soon(&self);
}
pub fn display_outputs(manager: &DisplayManager) -> Vec<Output> {
    manager.applied().map_or_else(Vec::new, |applied| {
        applied
            .logical_displays
            .iter()
            .map(|output| Output {
                name: output.wayland_name.clone(),
                bounds: output.bounds,
            })
            .collect()
    })
}
type Done = Box<dyn FnOnce(std::result::Result<Vec<u8>, String>)>;
pub struct ScreenshotOwner {
    capture: Rc<CaptureRuntime>,
    grabber: Rc<ScreenGrabber>,
    event_loop: Rc<EventLoop>,
    outputs: Rc<dyn Fn() -> Vec<Output>>,
    host: Rc<dyn ScreenshotShellHost>,
    jobs: RefCell<Vec<Job>>,
    this: Weak<Self>,
}
impl ScreenshotOwner {
    pub fn new(
        capture: Rc<CaptureRuntime>,
        event_loop: &Rc<EventLoop>,
        outputs: Rc<dyn Fn() -> Vec<Output>>,
        host: Rc<dyn ScreenshotShellHost>,
    ) -> Rc<Self> {
        let grabber = ScreenGrabber::new(event_loop, &capture.manager);
        Rc::new_cyclic(|weak| Self {
            capture,
            grabber,
            event_loop: event_loop.clone(),
            outputs,
            host,
            jobs: Default::default(),
            this: weak.clone(),
        })
    }
    pub fn from_display(
        capture: Rc<CaptureRuntime>,
        event_loop: &Rc<EventLoop>,
        display: &Rc<DisplayManager>,
        host: Rc<dyn ScreenshotShellHost>,
    ) -> Rc<Self> {
        let weak = Rc::downgrade(display);
        Self::new(
            capture,
            event_loop,
            Rc::new(move || {
                weak.upgrade()
                    .map_or_else(Vec::new, |d| display_outputs(&d))
            }),
            host,
        )
    }
    /// Caller supplies the actual session bus and trusted caller permission
    /// policy. No default startup exports an incomplete screenshot owner.
    pub fn service(
        self: &Rc<Self>,
        bus: Connection,
        authorize: Rc<dyn Fn(&str) -> bool>,
    ) -> Rc<ScreenshotService> {
        let capture = Rc::downgrade(&self.capture);
        let epoch = capture.clone();
        ScreenshotService::new(
            &self.event_loop,
            self.clone(),
            bus,
            authorize,
            Rc::new(move || capture.upgrade().is_some_and(|capture| capture.allowed())),
            Rc::new(move || {
                epoch
                    .upgrade()
                    .map_or(u64::MAX, |capture| capture.manager.capture_epoch())
            }),
        )
    }
    /// A compositor-owned capture action snapshots topology and privacy epoch
    /// before deferring input work. Do not substitute a different output if
    /// one disappeared while the real frame tokens were in flight.
    pub(crate) fn grab_full_outputs(
        &self,
        expected: Vec<Output>,
        cursor: bool,
        epoch: u64,
        done: impl FnOnce(Option<Vec<Bitmap<'static>>>) + 'static,
    ) {
        if !self.still_allowed(epoch)
            || expected.is_empty()
            || expected
                .iter()
                .any(|output| output.name.is_empty() || output.bounds.is_empty())
            || (self.outputs)() != expected
        {
            done(None);
            return;
        }
        let names = expected
            .iter()
            .map(|output| output.name.clone())
            .collect::<Vec<_>>();
        let weak = self.this.clone();
        self.grabber.grab_outputs(
            &names,
            cursor,
            Box::new(move |images| {
                let valid = weak.upgrade().is_some_and(|this| {
                    this.still_allowed(epoch)
                        && (this.outputs)() == expected
                        && images.len() == expected.len()
                        && images.iter().all(|image| !image.is_null())
                });
                done(valid.then_some(images));
            }),
        );
    }
    fn still_allowed(&self, epoch: u64) -> bool {
        self.capture.allowed() && self.capture.manager.capture_epoch() == epoch
    }
}
impl ScreenshotBackend for ScreenshotOwner {
    fn supports_action(&self, action: ScreenshotAction) -> bool {
        self.host.supports_action(action)
    }
    fn recording(&self) -> bool {
        self.host.recording()
    }
    fn take_screenshot(&self, to_clipboard: bool) {
        if self.capture.allowed() {
            self.host.take_screenshot(to_clipboard);
        }
    }
    fn take_partial_screenshot(&self, to_clipboard: bool) {
        if self.capture.allowed() {
            self.host.take_partial_screenshot(to_clipboard);
        }
    }
    fn start_capture_mode(&self) {
        if self.capture.allowed() {
            self.host.start_capture_mode();
        }
    }
    fn stop_recording(&self) {
        self.host.stop_recording();
    }
    fn capture_output(&self, output: String, cursor: bool, done: Done) {
        if !self.capture.allowed() {
            done(Err("The screen could not be captured.".into()));
            return;
        }
        let expected = (self.outputs)();
        let Some(name) = output_name(&expected, &output) else {
            done(Err(
                "Select an output with --output NAME; use --list to see names".into(),
            ));
            return;
        };
        let epoch = self.capture.manager.capture_epoch();
        let weak = self.this.clone();
        self.grabber.grab_outputs(
            &[name],
            cursor,
            Box::new(move |mut images| {
                let Some(this) = weak.upgrade() else { return };
                if !this.still_allowed(epoch)
                    || (this.outputs)() != expected
                    || images.len() != 1
                    || images[0].is_null()
                {
                    done(Err("The screen could not be captured.".into()));
                    return;
                }
                let image = images.remove(0);
                if !this.host.announce_taken(&image) || !this.still_allowed(epoch) {
                    done(Err("The screen could not be captured.".into()));
                    return;
                }
                static WORKERS: OnceLock<ThreadPool> = OnceLock::new();
                let weak = Rc::downgrade(&this);
                this.jobs
                    .borrow_mut()
                    .push(WORKERS.get_or_init(|| ThreadPool::new(1)).run(
                        &this.event_loop,
                        move || image.encode_png(),
                        move |png| {
                            let Some(this) = weak.upgrade() else { return };
                            this.jobs.borrow_mut().retain(|job| job.is_pending());
                            this.host.release_freed_memory_soon();
                            if !this.still_allowed(epoch) || (this.outputs)() != expected {
                                done(Err("The screen could not be captured.".into()));
                                return;
                            }
                            match png {
                                Some(png) => done(Ok(png)),
                                None => done(Err("The screenshot could not be encoded.".into())),
                            }
                        },
                    ));
            }),
        );
    }
}
