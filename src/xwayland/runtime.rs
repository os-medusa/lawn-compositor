// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Source CompositorShell::initXwayland. One optional X11 frontend, sharing
//! the session's Wayland server, WindowManager, Seat and SurfaceDispatcher.
use super::{
    server_session::{Callbacks, ServerSession},
    xwayland_server::Options,
};
use crate::{
    compositor::fence_watch::SurfaceDispatcher,
    core::{
        compositor_options::CompositorOptions,
        logging::{LogLevel, cf_wayland},
    },
    cursor::cursor::Cursor,
    display::display_manager::DisplayManager,
    wayland::{input_method_globals::InputMethodGlobals, protocols::ProtocolState, server::Server},
    wm::window_manager::WindowManager,
};
use lawn_toolkit::base::{event_loop::EventLoop, signal::Subscription};
use std::{
    cell::{Cell, RefCell},
    ffi::OsStr,
    path::PathBuf,
    rc::{Rc, Weak},
};

fn warn(message: &str) {
    cf_wayland().log(LogLevel::Warning, |log| {
        log.append(message);
    });
}

fn scale(display: &DisplayManager, fallback: f64) -> f64 {
    display
        .applied()
        .into_iter()
        .flat_map(|configuration| configuration.logical_displays)
        .map(|logical| logical.scale.value())
        .filter(|value| value.is_finite() && *value > 0.)
        .reduce(f64::max)
        .unwrap_or(fallback)
}

/// Attach only after the session's named Wayland listener has been started.
/// Failure of this optional backend does not abort the native Wayland session.
#[derive(Default)]
pub struct XWaylandRuntime {
    session: Option<Rc<ServerSession>>,
    cursor_changed: Option<Subscription>,
    displays_changed: Option<Subscription>,
}
impl XWaylandRuntime {
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        options: &CompositorOptions,
        server: Rc<Server<ProtocolState>>,
        manager: Rc<WindowManager>,
        tree: SurfaceDispatcher,
        ev: Rc<EventLoop>,
        cursor: &Rc<Cursor>,
        display: &Rc<DisplayManager>,
        input_method: &Rc<InputMethodGlobals>,
    ) -> Self {
        if !options.xwayland {
            input_method.start_input_method();
            return Self::default();
        }
        let opts = Options {
            software: options.xwayland_software,
            readiness_file: options.xwayland_ready_file.clone().into(),
            lazy: true,
            idle_exit_ms: 60_000,
            ..Options::default()
        };
        if !opts.executable.is_file() {
            warn("Xwayland unavailable: executable not found");
            input_method.start_input_method();
            return Self::default();
        }
        // Callbacks must not retain their own ServerSession. Use the private,
        // session-scoped display pair instead of setting process-global env.
        let owner = Rc::new(RefCell::new(Weak::<ServerSession>::new()));
        let ready = Rc::downgrade(input_method);
        let started = Rc::downgrade(input_method);
        let stopping = Rc::downgrade(input_method);
        let failed = Rc::downgrade(input_method);
        let background = Rc::downgrade(input_method);
        let session_link = owner.clone();
        let x11_attached = Rc::new(Cell::new(false));
        let attached = x11_attached.clone();
        let stopping_attached = x11_attached.clone();
        let failed_attached = x11_attached;
        let session = ServerSession::with_x11_windows(
            server,
            manager,
            tree,
            ev,
            None,
            Callbacks {
                ready: Box::new(move || {
                    if let Some(input_method) = ready.upgrade() {
                        input_method.start_input_method();
                    }
                }),
                started: Box::new(move || {
                    if let Some(session) = session_link.borrow().upgrade()
                        && let Some(input_method) = started.upgrade()
                        && let Some(authority) = session.authority()
                    {
                        let display = session.display();
                        attached.set(true);
                        input_method.set_input_method_x11_display(
                            OsStr::new(&display),
                            authority.as_os_str(),
                        );
                    }
                }),
                stopping: Box::new(move || {
                    if stopping_attached.replace(false)
                        && let Some(input_method) = stopping.upgrade()
                    {
                        input_method.set_input_method_x11_display(OsStr::new(""), OsStr::new(""));
                    }
                }),
                failure: Box::new(move |error| {
                    warn(&format!("Xwayland unavailable: {error}"));
                    if let Some(input_method) = failed.upgrade() {
                        if failed_attached.replace(false) {
                            input_method
                                .set_input_method_x11_display(OsStr::new(""), OsStr::new(""));
                        }
                        input_method.start_input_method();
                    }
                }),
                background_client: Some(Rc::new(move |pid| {
                    background.upgrade().is_some_and(|input_method| {
                        pid > 0 && input_method.launcher().process_id() == pid as u32
                    })
                })),
            },
        );
        owner.replace(Rc::downgrade(&session));
        let fallback = options.scale.value();
        if let Err(error) = session.set_scale(scale(display, fallback)) {
            warn(&format!("Cannot set Xwayland scale: {error}"));
        }
        if let Err(error) = session.set_cursor_theme(&cursor.theme(), cursor.size()) {
            warn(&format!("Cannot set Xwayland cursor: {error}"));
        }
        if !session.start(opts) {
            input_method.start_input_method();
            return Self::default();
        }

        let weak = Rc::downgrade(&session);
        let weak_cursor = Rc::downgrade(cursor);
        let cursor_changed = cursor.theme_changed.connect(move |_| {
            if let (Some(session), Some(cursor)) = (weak.upgrade(), weak_cursor.upgrade())
                && let Err(error) = session.set_cursor_theme(&cursor.theme(), cursor.size())
            {
                warn(&format!("Cannot set Xwayland cursor: {error}"));
            }
        });
        let weak = Rc::downgrade(&session);
        let weak_display = Rc::downgrade(display);
        let displays_changed = display.displays_changed.connect(move |_| {
            if let (Some(session), Some(display)) = (weak.upgrade(), weak_display.upgrade())
                && let Err(error) = session.set_scale(scale(&display, fallback))
            {
                warn(&format!("Cannot set Xwayland scale: {error}"));
            }
        });
        Self {
            session: Some(session),
            cursor_changed: Some(cursor_changed),
            displays_changed: Some(displays_changed),
        }
    }

    /// The published lazy endpoint may exist before the child is running.
    pub fn display(&self) -> Option<(String, PathBuf)> {
        let session = self.session.as_ref().filter(|s| s.is_published())?;
        Some((session.display(), session.authority()?))
    }

    /// Stop before destroying the common Wayland server or WindowManager.
    pub fn stop(&self) {
        if let Some(session) = &self.session {
            session.stop();
        }
    }
}
impl Drop for XWaylandRuntime {
    fn drop(&mut self) {
        self.cursor_changed.take();
        self.displays_changed.take();
        self.stop();
    }
}
