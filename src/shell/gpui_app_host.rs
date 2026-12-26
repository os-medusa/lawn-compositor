// SPDX-License-Identifier: BSD-3-Clause
//! Nonblocking GPUI application/mount ownership for existing source ShellWindows.
//! An embedding Platform must forward open_window here. It supplies the real
//! PlatformWindow and renderer (never a second native client/window). Toolkit
//! and source Seat/WindowRenderer continue to own input and frame scheduling.
use super::{
    panel_runtime::{PanelRegistration, ShellPanelRuntime},
    shell_keyboard::ShellKeyboard,
    shell_keyboard::ShellKeyboardWindow,
    shell_pointer::{ShellPointer, ShellPointerWindow},
    shell_touch::{ShellTouch, ShellTouchWindow},
    shell_window_surface::ShellWindowSurface,
    window_renderer::ShellWindowId,
};
use crate::{
    compositor::{fence_watch::SurfaceDispatcher, sub_surface::SurfaceId},
    input::seat::Seat,
    render::{egl_context::EglContext, gl_texture::GlTexture},
    toolkit::panel_texture::PanelFrameBackend,
};
use gpui::{
    AnyWindowHandle, App, Application, ApplicationHandle, AsyncApp, Bounds, Entity, Platform,
    PlatformWindow, Render, Window, WindowBackgroundAppearance, WindowBounds, WindowHandle,
    WindowOptions, WindowParams, point, px, size,
};
use lawn_toolkit::{
    base::{
        event_loop::EventLoop,
        geometry::{Rect, Size},
    },
    ui::{embedded_host::run_embedded, embedded_window::Frame},
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    future::Future,
    io,
    rc::{Rc, Weak},
};

type SourceWindow = RefCell<ShellWindowSurface>;
pub type RetireHook = Rc<dyn Fn()>;
/// Open an actual embedded PlatformWindow for this reserved source window.
/// Its Drop/close must invoke RetireHook, even if GPUI destroys it before
/// the asynchronous open task has returned. No native client shall be created.
pub type EmbeddedWindowFactory = Box<
    dyn FnOnce(AnyWindowHandle, WindowParams, RetireHook) -> gpui::Result<Box<dyn PlatformWindow>>,
>;

/// Typed source input owners for the same exact embedded native window.
/// The registry, not the renderer or PlatformWindow destructor, registers
/// and revokes them alongside the source keyboard and frame ownership.
#[derive(Clone, Default)]
pub struct GpuiInputOwners {
    pub pointer: Option<(Rc<ShellPointer>, Rc<dyn ShellPointerWindow>)>,
    pub touch: Option<(Rc<ShellTouch>, Rc<dyn ShellTouchWindow>)>,
}
impl GpuiInputOwners {
    fn matches(&self, source: &Rc<SourceWindow>, native: &ShellWindowSurface) -> bool {
        let identity = native.surface();
        let embedded = native.embedded_window();
        self.pointer.as_ref().is_none_or(|(_, host)| {
            host.surface() == identity
                && Rc::ptr_eq(host.embedded_window(), embedded)
                && host
                    .native_window()
                    .is_some_and(|actual| Rc::ptr_eq(&actual, source))
        }) && self.touch.as_ref().is_none_or(|(_, host)| {
            host.surface() == identity
                && Rc::ptr_eq(host.embedded_window(), embedded)
                && host
                    .native_window()
                    .is_some_and(|actual| Rc::ptr_eq(&actual, source))
        })
    }
}
struct Mount {
    source: Weak<SourceWindow>,
    surface: SurfaceId,
    keyboard: Rc<dyn ShellKeyboardWindow>,
    input_owners: GpuiInputOwners,
    panel_id: ShellWindowId,
    backend: Option<Box<dyn PanelFrameBackend>>,
    factory: Option<EmbeddedWindowFactory>,
    opened: Option<AnyWindowHandle>,
    registered_panel: Option<PanelRegistration>,
    registered_keyboard: bool,
    registered_pointer: bool,
    registered_touch: bool,
    retiring: bool,
}
#[derive(Default)]
struct Mounts {
    entries: BTreeMap<u64, Mount>,
    surfaces: BTreeMap<SurfaceId, u64>,
}

/// All methods belong to the source event-loop thread. A platform callback
/// may be inside GPUI App or Seat; retirement is always deferred.
pub struct GpuiWindowRegistry {
    dispatcher: SurfaceDispatcher,
    event_loop: Rc<EventLoop>,
    panels: Rc<ShellPanelRuntime>,
    keyboard: Rc<ShellKeyboard>,
    app: RefCell<Option<AsyncApp>>,
    mounts: RefCell<Mounts>,
    next: Cell<u64>,
    stopped: Cell<bool>,
}

fn error(kind: io::ErrorKind, message: &'static str) -> io::Error {
    io::Error::new(kind, message)
}
fn token_id(token: u64) -> String {
    format!("lawn-embedded-{token}")
}
fn bounds(rect: Rect) -> WindowBounds {
    WindowBounds::Windowed(Bounds::new(
        point(px(rect.x() as f32), px(rect.y() as f32)),
        size(px(rect.width() as f32), px(rect.height() as f32)),
    ))
}

impl GpuiWindowRegistry {
    fn new(
        dispatcher: SurfaceDispatcher,
        event_loop: Rc<EventLoop>,
        panels: Rc<ShellPanelRuntime>,
        keyboard: Rc<ShellKeyboard>,
    ) -> Rc<Self> {
        Rc::new(Self {
            dispatcher,
            event_loop,
            panels,
            keyboard,
            app: RefCell::default(),
            mounts: RefCell::default(),
            next: Cell::new(1),
            stopped: Cell::new(false),
        })
    }
    fn verify_source(
        &self,
        source: &ShellWindowSurface,
        host: &dyn ShellKeyboardWindow,
    ) -> io::Result<()> {
        if !self.dispatcher.same_instance(source.dispatcher())
            || source.surface() != host.surface()
            || !Rc::ptr_eq(source.embedded_window(), host.embedded_window())
            || !self
                .dispatcher
                .try_read(|tree| tree.surface(source.surface()).is_some())?
        {
            return Err(error(
                io::ErrorKind::InvalidInput,
                "not this source shell window",
            ));
        }
        Ok(())
    }
    fn reserve(
        &self,
        source: &Rc<SourceWindow>,
        keyboard: Rc<dyn ShellKeyboardWindow>,
        input_owners: GpuiInputOwners,
        panel_id: ShellWindowId,
        backend: Box<dyn PanelFrameBackend>,
        factory: EmbeddedWindowFactory,
    ) -> gpui::Result<(u64, WindowOptions)> {
        if self.stopped.get() {
            return Err(error(io::ErrorKind::NotConnected, "embedded app retired").into());
        }
        let native = source
            .try_borrow()
            .map_err(|_| error(io::ErrorKind::WouldBlock, "source shell busy"))?;
        self.verify_source(&native, keyboard.as_ref())?;
        if !input_owners.matches(source, &native) {
            return Err(error(io::ErrorKind::InvalidInput, "foreign native input host").into());
        }
        let surface = native.surface();
        let geometry = native.geometry();
        if geometry.is_empty() {
            return Err(error(io::ErrorKind::InvalidInput, "empty source geometry").into());
        }
        let mut mounts = self.mounts.borrow_mut();
        if mounts.surfaces.contains_key(&surface)
            || mounts
                .entries
                .values()
                .any(|entry| entry.panel_id == panel_id)
        {
            return Err(error(
                io::ErrorKind::AlreadyExists,
                "shell window already reserved",
            )
            .into());
        }
        let token = self.next.get();
        self.next.set(
            token
                .checked_add(1)
                .ok_or_else(|| error(io::ErrorKind::Other, "mount identities exhausted"))?,
        );
        mounts.surfaces.insert(surface, token);
        mounts.entries.insert(
            token,
            Mount {
                source: Rc::downgrade(source),
                surface,
                keyboard,
                input_owners,
                panel_id,
                backend: Some(backend),
                factory: Some(factory),
                opened: None,
                registered_panel: None,
                registered_keyboard: false,
                registered_pointer: false,
                registered_touch: false,
                retiring: false,
            },
        );
        Ok((
            token,
            WindowOptions {
                window_bounds: Some(bounds(geometry)),
                titlebar: None,
                focus: false,
                show: native.shown(),
                is_movable: false,
                is_resizable: false,
                is_minimizable: false,
                window_background: WindowBackgroundAppearance::Transparent,
                app_id: Some(token_id(token)),
                ..Default::default()
            },
        ))
    }

    /// Called only by the real embedding Platform::open_window.
    /// Unreserved, canceled, duplicate, foreign, or stale-geometry requests
    /// fail before invoking a factory. The source geometry/focus are authority.
    pub fn open_window(
        self: &Rc<Self>,
        handle: AnyWindowHandle,
        params: WindowParams,
    ) -> gpui::Result<Box<dyn PlatformWindow>> {
        let token = params
            .app_id
            .as_deref()
            .and_then(|id| id.strip_prefix("lawn-embedded-"))
            .and_then(|id| id.parse::<u64>().ok())
            .filter(|token| params.app_id.as_deref() == Some(token_id(*token).as_str()))
            .ok_or_else(|| error(io::ErrorKind::InvalidInput, "not an embedded mount"))?;
        let (source, host) = {
            let mounts = self.mounts.borrow();
            let entry = mounts
                .entries
                .get(&token)
                .filter(|entry| !entry.retiring && entry.opened.is_none())
                .ok_or_else(|| error(io::ErrorKind::NotFound, "mount no longer pending"))?;
            (
                entry
                    .source
                    .upgrade()
                    .ok_or_else(|| error(io::ErrorKind::NotFound, "source shell retired"))?,
                entry.keyboard.clone(),
            )
        };
        {
            let native = source
                .try_borrow()
                .map_err(|_| error(io::ErrorKind::WouldBlock, "source shell busy"))?;
            self.verify_source(&native, host.as_ref())?;
            if params.window_bounds != bounds(native.geometry())
                || params.focus
                || params.titlebar.is_some()
            {
                return Err(error(
                    io::ErrorKind::InvalidInput,
                    "stale embedded window parameters",
                )
                .into());
            }
        }
        // Tree validation can drain source callbacks: check cancellation again
        // before consuming the one-shot PlatformWindow factory.
        let factory = {
            let mut mounts = self.mounts.borrow_mut();
            let entry = mounts
                .entries
                .get_mut(&token)
                .filter(|entry| !entry.retiring && entry.opened.is_none())
                .ok_or_else(|| error(io::ErrorKind::NotFound, "mount no longer pending"))?;
            entry.opened = Some(handle);
            entry
                .factory
                .take()
                .ok_or_else(|| error(io::ErrorKind::NotFound, "mount factory consumed"))?
        };
        let weak = Rc::downgrade(self);
        let retired: RetireHook = Rc::new(move || {
            if let Some(registry) = weak.upgrade() {
                registry.queue_retire(token);
            }
        });
        factory(handle, params, retired)
    }

    fn finish_mount(self: &Rc<Self>, token: u64, handle: AnyWindowHandle) -> gpui::Result<()> {
        let (source, keyboard, input_owners, panel_id, backend) = {
            let mut mounts = self.mounts.borrow_mut();
            let entry = mounts
                .entries
                .get_mut(&token)
                .filter(|entry| !entry.retiring && entry.opened == Some(handle))
                .ok_or_else(|| error(io::ErrorKind::NotFound, "mount canceled"))?;
            let source = entry
                .source
                .upgrade()
                .ok_or_else(|| error(io::ErrorKind::NotFound, "source shell retired"))?;
            let backend = entry
                .backend
                .take()
                .ok_or_else(|| error(io::ErrorKind::NotFound, "mount backend consumed"))?;
            (
                source,
                entry.keyboard.clone(),
                entry.input_owners.clone(),
                entry.panel_id,
                backend,
            )
        };
        // Taking an already-open backend transfers its release obligation,
        // even if the next source validation fails before frame registration.
        let backend = Box::new(RegisteredBackend {
            inner: backend,
            registry: Rc::downgrade(self),
            token,
            released: false,
        });
        {
            let native = source
                .try_borrow()
                .map_err(|_| error(io::ErrorKind::WouldBlock, "source shell busy"))?;
            self.verify_source(&native, keyboard.as_ref())?;
            if !input_owners.matches(&source, &native) {
                return Err(error(io::ErrorKind::InvalidInput, "native input host changed").into());
            }
        }
        if self
            .mounts
            .borrow()
            .entries
            .get(&token)
            .is_none_or(|entry| entry.retiring)
        {
            return Err(error(io::ErrorKind::NotFound, "mount canceled").into());
        }
        let Some(registration) = self.panels.register_owned(panel_id, &source, backend) else {
            return Err(error(
                io::ErrorKind::AlreadyExists,
                "shell window already has a frame owner",
            )
            .into());
        };
        // Mark only after the actual source registration accepted this owner.
        self.mounts
            .borrow_mut()
            .entries
            .get_mut(&token)
            .unwrap()
            .registered_panel = Some(registration);
        let input_result = self
            .dispatcher
            .mutate(|tree| {
                let native = source.borrow();
                self.keyboard.register(tree, &native, &keyboard)?;
                self.mounts
                    .borrow_mut()
                    .entries
                    .get_mut(&token)
                    .unwrap()
                    .registered_keyboard = true;
                if let Some((owner, host)) = &input_owners.pointer {
                    owner.register(tree, &native, host)?;
                    self.mounts
                        .borrow_mut()
                        .entries
                        .get_mut(&token)
                        .unwrap()
                        .registered_pointer = true;
                }
                if let Some((owner, host)) = &input_owners.touch {
                    owner.register(tree, &native, host)?;
                    self.mounts
                        .borrow_mut()
                        .entries
                        .get_mut(&token)
                        .unwrap()
                        .registered_touch = true;
                }
                Ok::<_, io::Error>(())
            })
            .and_then(|result| result);
        if let Err(error) = input_result {
            // Do not leave a source frame queued by a rejected input owner.
            let registration = self
                .mounts
                .borrow_mut()
                .entries
                .get_mut(&token)
                .and_then(|entry| entry.registered_panel.take());
            if let Some(registration) = registration {
                self.panels.unregister_registered(&registration);
            }
            return Err(error.into());
        }
        // If a source callback retired the owner during late focus
        // reconciliation, never publish a successfully mounted handle.
        drop(source);
        if self
            .mounts
            .borrow()
            .entries
            .get(&token)
            .is_none_or(|entry| entry.retiring)
        {
            return Err(error(io::ErrorKind::NotFound, "mount canceled while registering").into());
        }
        Ok(())
    }

    pub fn window(&self, source: &Rc<SourceWindow>) -> Option<AnyWindowHandle> {
        let source = Rc::downgrade(source);
        // Source Rc identity is enough even while a compositor callback
        // temporarily holds the native RefCell. Never reborrow the source.
        self.mounts
            .borrow()
            .entries
            .values()
            .find(|entry| {
                entry.source.ptr_eq(&source)
                    && entry.registered_panel.is_some()
                    && entry.registered_keyboard
                    && (entry.input_owners.pointer.is_none() || entry.registered_pointer)
                    && (entry.input_owners.touch.is_none() || entry.registered_touch)
                    && !entry.retiring
            })?
            .opened
    }

    /// Actual application active-window lookup for a live source Seat.
    /// It never uses an unrelated client's GPUI window or a numeric
    /// SurfaceId from another hierarchy, and pending mounts remain hidden.
    pub fn focused_window(&self, seat: &Rc<Seat>) -> Option<AnyWindowHandle> {
        let id = seat.focused_surface()?;
        let source = {
            let mounts = self.mounts.borrow();
            let token = *mounts.surfaces.get(&id)?;
            mounts.entries.get(&token)?.source.upgrade()?
        };
        {
            let native = source.try_borrow().ok()?;
            if !native.belongs_to_seat(seat)
                || !native.embedded_window().borrow().has_keyboard_focus()
            {
                return None;
            }
        }
        self.window(&source)
    }

    pub fn unmount(self: &Rc<Self>, source: &Rc<SourceWindow>) {
        let source = Rc::downgrade(source);
        let token = self
            .mounts
            .borrow()
            .entries
            .iter()
            .find_map(|(&token, entry)| entry.source.ptr_eq(&source).then_some(token));
        if let Some(token) = token {
            self.queue_retire(token);
        }
    }

    fn queue_retire(self: &Rc<Self>, token: u64) {
        if let Some(entry) = self.mounts.borrow_mut().entries.get_mut(&token) {
            if entry.retiring {
                return;
            }
            entry.retiring = true;
        } else {
            return;
        }
        self.post_retire(token);
    }
    fn post_retire(self: &Rc<Self>, token: u64) {
        let registry = self.clone();
        self.event_loop.post(move |_| registry.retire(token));
    }
    fn retire(self: &Rc<Self>, token: u64) {
        if !self.dispatcher.can_mutate_now() {
            self.post_retire(token);
            return;
        }
        let source = {
            let mounts = self.mounts.borrow();
            let Some(entry) = mounts.entries.get(&token) else {
                return;
            };
            // A completed owner may have committed pixels. Hide its exact
            // source before releasing producer resources; pending/failed
            // mounts must not change pre-existing source visibility.
            (entry
                .registered_panel
                .as_ref()
                .is_some_and(|registration| self.panels.is_registered(registration))
                && entry.registered_keyboard)
                .then(|| entry.source.upgrade())
                .flatten()
        };
        if source
            .as_ref()
            .is_some_and(|native| native.try_borrow_mut().is_err())
        {
            self.post_retire(token);
            return;
        }
        // Keep a retiring tombstone until the actual GPUI window has closed.
        // Source focus/release callbacks can otherwise remount the same native
        // window while the old PlatformWindow still owns native callbacks.
        let (host, registered, pointer, touch, registration, mut backend, handle) = {
            let mut mounts = self.mounts.borrow_mut();
            let Some(entry) = mounts.entries.get_mut(&token) else {
                return;
            };
            (
                entry.keyboard.clone(),
                std::mem::take(&mut entry.registered_keyboard),
                std::mem::take(&mut entry.registered_pointer)
                    .then(|| entry.input_owners.pointer.clone())
                    .flatten(),
                std::mem::take(&mut entry.registered_touch)
                    .then(|| entry.input_owners.touch.clone())
                    .flatten(),
                entry.registered_panel.take(),
                entry.backend.take(),
                entry.opened,
            )
        };
        let keyboard = self.keyboard.clone();
        self.dispatcher.mutate_when_idle(move |tree| {
            if let Some((owner, window)) = touch {
                owner.unregister(tree, &window);
            }
            if let Some((owner, window)) = pointer {
                owner.unregister(tree, &window);
            }
            if registered {
                keyboard.unregister(tree, &host);
            }
            if let Some(source) = source {
                source.borrow_mut().hide(tree);
            }
        });
        if let Some(registration) = registration {
            self.panels.unregister_registered(&registration);
        }
        if handle.is_some()
            && let Some(backend) = backend.as_mut()
        {
            backend.release_gpu_resources();
        }
        let app = self.app.borrow().clone();
        if let (Some(handle), Some(mut app)) = (handle, app)
            && let Err(error) = handle.update(&mut app, |_, window, _| window.remove_window())
            && error.downcast_ref::<std::cell::BorrowMutError>().is_some()
        {
            // A nested App turn has not ended yet. Source input/producer
            // already retired exactly once; only close remains pending.
            self.post_retire(token);
            return;
        }
        let entry = {
            let mut mounts = self.mounts.borrow_mut();
            let entry = mounts.entries.remove(&token);
            if let Some(entry) = &entry {
                mounts.surfaces.remove(&entry.surface);
            }
            entry
        };
        drop(entry);
    }

    /// Admission has stopped and every exact source mount, including any
    /// retiring PlatformWindow tombstone, has been removed. The owning
    /// GpuiAppHost's shutdown completion also releases the ApplicationHandle.
    pub fn is_drained(&self) -> bool {
        self.stopped.get()
            && self
                .mounts
                .try_borrow()
                .is_ok_and(|mounts| mounts.entries.is_empty() && mounts.surfaces.is_empty())
    }

    // App owns Platform and Platform can own the registry. Do not store a
    // strong App handle inside the registry, even during teardown. The source
    // event-loop continuation instead owns both until all queued retirements
    // end. Keep the registry alive even on platforms that don't retain it.
    fn finish_shutdown(
        self: &Rc<Self>,
        application: ApplicationHandle,
        on_drained: Option<Box<dyn FnOnce()>>,
    ) {
        if self.is_drained() {
            drop(application);
            if let Some(done) = on_drained {
                done();
            }
        } else {
            self.post_finish_shutdown(application, on_drained);
        }
    }

    fn post_finish_shutdown(
        self: &Rc<Self>,
        application: ApplicationHandle,
        on_drained: Option<Box<dyn FnOnce()>>,
    ) {
        let registry = self.clone();
        self.event_loop.post(move |_| {
            registry.finish_shutdown(application, on_drained);
        });
    }

    pub fn shutdown(self: &Rc<Self>) {
        self.stopped.set(true);
        let tokens: Vec<_> = self.mounts.borrow().entries.keys().copied().collect();
        for token in tokens {
            self.queue_retire(token);
        }
    }
}
struct PendingMount {
    registry: Rc<GpuiWindowRegistry>,
    token: u64,
    armed: bool,
}
impl Drop for PendingMount {
    fn drop(&mut self) {
        if self.armed {
            self.registry.queue_retire(self.token);
        }
    }
}

// No extra source frame subscription: the exclusive ShellPanelRuntime
// producer already witnesses source Retire and calls this backend's release.
struct RegisteredBackend {
    inner: Box<dyn PanelFrameBackend>,
    registry: Weak<GpuiWindowRegistry>,
    token: u64,
    released: bool,
}
impl PanelFrameBackend for RegisteredBackend {
    fn gpu_allowed(&self) -> bool {
        self.inner.gpu_allowed()
    }
    fn begin_frame(&mut self, time: u64) {
        self.inner.begin_frame(time);
    }
    fn pixel_size(&self) -> Size {
        self.inner.pixel_size()
    }
    fn render_cpu(&mut self, time: u64) -> Option<(&Frame, f64)> {
        self.inner.render_cpu(time)
    }
    fn current_gpu(&mut self, context: &Rc<EglContext>) -> bool {
        self.inner.current_gpu(context)
    }
    fn open_batch(&mut self) {
        self.inner.open_batch();
    }
    fn close_batch(&mut self) {
        self.inner.close_batch();
    }
    fn render_gpu(
        &mut self,
        texture: &GlTexture,
        keeps_last_frame: bool,
        time: u64,
    ) -> Option<&Frame> {
        self.inner.render_gpu(texture, keeps_last_frame, time)
    }
    fn release_gpu_resources(&mut self) {
        if std::mem::replace(&mut self.released, true) {
            return;
        }
        self.inner.release_gpu_resources();
        if let Some(registry) = self.registry.upgrade() {
            registry.queue_retire(self.token);
        }
    }
}

impl Drop for RegisteredBackend {
    fn drop(&mut self) {
        self.release_gpu_resources();
    }
}

/// Lifetime of the actual GPUI App; registry holds only weak App state.
/// The provided Platform must run launch once, return immediately and
/// route open_window through its registry. Stock Wayland/X11 is not suitable.
pub struct GpuiAppHost {
    application: Option<ApplicationHandle>,
    registry: Rc<GpuiWindowRegistry>,
}
impl GpuiAppHost {
    pub fn new(
        dispatcher: SurfaceDispatcher,
        event_loop: Rc<EventLoop>,
        panels: Rc<ShellPanelRuntime>,
        keyboard: Rc<ShellKeyboard>,
        platform: impl FnOnce(Rc<GpuiWindowRegistry>) -> Rc<dyn Platform>,
        launch: impl FnOnce(&mut App) + 'static,
    ) -> gpui::Result<Self> {
        let registry = GpuiWindowRegistry::new(dispatcher, event_loop, panels, keyboard);
        let launched = Rc::new(Cell::new(false));
        let completed = launched.clone();
        let application = run_embedded(
            Application::with_platform(platform(registry.clone())),
            move |app| {
                launch(app);
                completed.set(true);
            },
        );
        if !launched.get() {
            return Err(error(
                io::ErrorKind::Unsupported,
                "embedding platform did not launch synchronously",
            )
            .into());
        }
        registry.app.replace(Some(application.to_async()));
        Ok(Self {
            application: Some(application),
            registry,
        })
    }
    pub fn registry(&self) -> &Rc<GpuiWindowRegistry> {
        &self.registry
    }
    pub fn application(&self) -> &ApplicationHandle {
        self.application.as_ref().expect("live GPUI app host")
    }

    /// Stop admission immediately and retire every exact source mount. The
    /// completion runs once on a later source event-loop turn, only after
    /// source input/producer retirement, actual GPUI window removal and
    /// release of the owned ApplicationHandle. Even an empty host completes
    /// asynchronously; no nested dispatch occurs inside App/Seat callbacks.
    ///
    /// Keep the source EventLoop running and its renderer, Seat and input
    /// relay alive until completion. The caller must not retain another
    /// strong ApplicationHandle; teardown can then destroy renderer/services
    /// and quit the loop from the completion callback.
    pub fn shutdown_when_drained(mut self, on_drained: impl FnOnce() + 'static) {
        self.registry.shutdown();
        let application = self.application.take().expect("live GPUI app host");
        self.registry
            .post_finish_shutdown(application, Some(Box::new(on_drained)));
    }

    /// Must be called outside GPUI App/Seat callbacks; await on the GPUI
    /// foreground executor. The returned future owns a synchronous RAII
    /// reservation before any polling. Dropping it immediately prevents a
    /// queued Platform::open_window from creating a canceled mount.
    pub fn mount<V: Render + 'static, F: FnOnce(&mut Window, &mut App) -> Entity<V> + 'static>(
        &self,
        source: &Rc<SourceWindow>,
        keyboard: Rc<dyn ShellKeyboardWindow>,
        panel_id: ShellWindowId,
        backend: Box<dyn PanelFrameBackend>,
        factory: EmbeddedWindowFactory,
        build: F,
    ) -> gpui::Result<impl Future<Output = gpui::Result<WindowHandle<V>>> + use<V, F>> {
        self.mount_with_inputs(
            source,
            keyboard,
            GpuiInputOwners::default(),
            panel_id,
            backend,
            factory,
            build,
        )
    }

    /// Register the same actual host's source pointer/touch alongside its
    /// keyboard and producer. No optional owner means no such native input.
    pub fn mount_with_inputs<
        V: Render + 'static,
        F: FnOnce(&mut Window, &mut App) -> Entity<V> + 'static,
    >(
        &self,
        source: &Rc<SourceWindow>,
        keyboard: Rc<dyn ShellKeyboardWindow>,
        inputs: GpuiInputOwners,
        panel_id: ShellWindowId,
        backend: Box<dyn PanelFrameBackend>,
        factory: EmbeddedWindowFactory,
        build: F,
    ) -> gpui::Result<impl Future<Output = gpui::Result<WindowHandle<V>>> + use<V, F>> {
        let (token, options) = self
            .registry
            .reserve(source, keyboard, inputs, panel_id, backend, factory)?;
        let pending = PendingMount {
            registry: self.registry.clone(),
            token,
            armed: true,
        };
        let opened = self
            .application()
            .update(|app| app.open_window(options, build));
        Ok(async move {
            let mut pending = pending;
            let handle = opened.await?;
            pending.registry.finish_mount(token, handle.into())?;
            pending.armed = false;
            Ok(handle)
        })
    }
}
impl Drop for GpuiAppHost {
    fn drop(&mut self) {
        if let Some(application) = self.application.take() {
            self.registry.shutdown();
            self.registry.finish_shutdown(application, None);
        }
    }
}
