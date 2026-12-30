// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::ProtocolState;
use crate::{
    compositor::{
        capture_source::{CaptureKind, CaptureSource},
        surface::SurfaceBuffer,
    },
    render::{
        capture_renderer::{
            CaptureReadback, CaptureRenderer, CaptureWriteOutcome, CaptureWriteResult,
            PendingCapturePixels, PendingCaptureWrite,
        },
        color_description::OutputColorMode,
        dmabuf::DmaBufFormats,
        egl_renderer::EglRenderer,
        sync_fence::SyncFence,
        texture::PixelFormat,
    },
    scene::{
        damage_tracker::DamageTracker,
        node::{NodeRef, NodeView},
    },
    wayland::server::Server,
};
use lawn_toolkit::{
    base::{
        event_loop::EventLoop,
        geometry::{Rect, RectF, Size},
        region::Region,
        signal::Subscription,
    },
    ui::bitmap::Bitmap,
};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    io,
    rc::{Rc, Weak},
    sync::Arc,
};
use wayland_protocols::ext::{
    foreign_toplevel_list::v1::server::ext_foreign_toplevel_handle_v1 as top,
    image_capture_source::v1::server::{
        ext_foreign_toplevel_image_capture_source_manager_v1 as toplevel_manager,
        ext_image_capture_source_v1 as source,
        ext_output_image_capture_source_manager_v1 as output_manager,
    },
    image_copy_capture::v1::server::{
        ext_image_copy_capture_cursor_session_v1 as cursor,
        ext_image_copy_capture_frame_v1 as frame,
        ext_image_copy_capture_manager_v1 as copy_manager,
        ext_image_copy_capture_session_v1 as session,
    },
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum,
    Weak as WlWeak,
    backend::{ClientId, GlobalId, ObjectId},
    protocol::{wl_output, wl_shm},
};
pub type Authorize = Arc<dyn Fn(&Client) -> bool + Send + Sync>;
pub type CaptureDone = Box<dyn FnOnce(Bitmap<'static>, u32)>;
pub type ToplevelResolver =
    Rc<dyn Fn(&top::ExtForeignToplevelHandleV1) -> Option<Rc<CaptureSource>>>;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Composited {
    Unusable,
    WithoutCursor,
    WithCursor,
}
pub struct Painters<'a, R = EglRenderer> {
    pub scene: &'a mut dyn FnMut(&mut R, bool),
    pub composited: Option<&'a dyn Fn() -> Composited>,
    pub cursors: Option<&'a mut dyn FnMut(&mut R)>,
    pub cursor_bounds: Option<Rect>,
    pub root: Option<NodeRef>,
}
#[derive(Clone)]
pub struct GlobalData {
    manager: u64,
    bindable: Authorize,
}
#[derive(Default)]
pub(crate) struct CaptureRegistry {
    next: u64,
    managers: HashMap<u64, Weak<ImageCaptureManager>>,
    sources: HashMap<ObjectId, Option<Rc<CaptureSource>>>,
    sessions: HashMap<ObjectId, Rc<Session>>,
    frames: HashMap<ObjectId, Rc<Frame>>,
    cursors: HashMap<ObjectId, Cell<bool>>,
}
#[derive(Clone, Debug, PartialEq)]
struct WindowMapping {
    bounds: Rect,
    scale: f64,
    output: String,
}
struct Session {
    manager: Weak<ImageCaptureManager>,
    event_loop: Option<Rc<EventLoop>>,
    source: Option<Rc<CaptureSource>>,
    resource: Option<WlWeak<session::ExtImageCopyCaptureSessionV1>>,
    changed: RefCell<Option<Subscription>>,
    frame: RefCell<Weak<Frame>>,
    cursors: bool,
    stopped: Cell<bool>,
    delivered: Cell<bool>,
    tracker: RefCell<DamageTracker>,
    last_window: RefCell<Option<WindowMapping>>,
    last_cursor: Cell<Rect>,
    last_revision: Cell<u64>,
}
impl Session {
    fn new(
        manager: &Rc<ImageCaptureManager>,
        source: Option<Rc<CaptureSource>>,
        resource: Option<WlWeak<session::ExtImageCopyCaptureSessionV1>>,
        cursors: bool,
    ) -> Rc<Self> {
        let s = Rc::new(Self {
            manager: Rc::downgrade(manager),
            event_loop: Some(manager.event_loop.clone()),
            source,
            resource,
            changed: Default::default(),
            frame: Default::default(),
            cursors,
            stopped: Cell::new(false),
            delivered: Cell::new(false),
            tracker: Default::default(),
            last_window: Default::default(),
            last_cursor: Default::default(),
            last_revision: Cell::new(0),
        });
        if let Some(source) = s.source.as_ref() {
            let weak = Rc::downgrade(&s);
            s.changed.replace(Some(source.changed.connect(move |_| {
                if let Some(s) = weak.upgrade() {
                    s.constraints();
                    if s.source.as_ref().is_some_and(|source| !source.active.get())
                        && let Some(f) = s.frame.borrow().upgrade()
                        && f.captured.get()
                    {
                        f.fail(frame::FailureReason::Stopped);
                    }
                }
            })));
        }
        s.constraints();
        s
    }
    fn detached(resource: &session::ExtImageCopyCaptureSessionV1) -> Rc<Self> {
        let s = Rc::new(Self {
            manager: Weak::new(),
            event_loop: None,
            source: None,
            resource: Some(resource.downgrade()),
            changed: Default::default(),
            frame: Default::default(),
            cursors: false,
            stopped: Cell::new(false),
            delivered: Cell::new(false),
            tracker: Default::default(),
            last_window: Default::default(),
            last_cursor: Default::default(),
            last_revision: Cell::new(0),
        });
        s.constraints();
        s
    }
    fn active(&self) -> bool {
        !self.stopped.get()
            && self.manager.upgrade().is_some_and(|m| m.active.get())
            && self.source.as_ref().is_some_and(|s| s.active.get())
    }
    fn constraints(&self) {
        if self.stopped.get() {
            return;
        }
        let Some(r) = self.resource.as_ref().and_then(|r| r.upgrade().ok()) else {
            return;
        };
        if !self.active() {
            self.stopped.set(true);
            r.stopped();
            return;
        }
        let source = self.source.as_ref().unwrap();
        let size = source.pixel_size();
        r.buffer_size(size.width.max(0) as u32, size.height.max(0) as u32);
        r.shm_format(wl_shm::Format::Argb8888);
        if let Some(m) = self.manager.upgrade() {
            let formats = m.formats.borrow();
            if !formats.0.is_empty() && formats.1 != 0 {
                r.dmabuf_device(formats.1.to_ne_bytes().to_vec());
                for (format, modifiers) in &formats.0 {
                    r.dmabuf_format(
                        *format,
                        modifiers.iter().flat_map(|m| m.to_ne_bytes()).collect(),
                    );
                }
            }
        }
        r.done();
    }
    fn mapping(&self) -> Option<WindowMapping> {
        let s = self.source.as_ref()?;
        Some(WindowMapping {
            bounds: s.bounds.get(),
            scale: s.scale.get(),
            output: s.output_name.borrow().clone(),
        })
    }
    fn paints_cursor_change(&self, bounds: Option<Rect>, revision: u64) -> bool {
        if !self.cursors
            || revision == self.last_revision.get()
                && bounds.is_none_or(|b| b == self.last_cursor.get())
        {
            return false;
        }
        let Some(s) = &self.source else { return false };
        s.kind != CaptureKind::Window
            || bounds.is_none_or(|b| {
                s.bounds.get().intersects(b) || s.bounds.get().intersects(self.last_cursor.get())
            })
    }
    fn window_changed(&self, cursor: Option<Rect>, revision: u64) -> bool {
        if *self.last_window.borrow() != self.mapping()
            || self.paints_cursor_change(cursor, revision)
        {
            return true;
        }
        let Some(s) = &self.source else { return false };
        s.node
            .borrow()
            .as_ref()
            .and_then(|n| {
                n.with(|view| {
                    self.tracker
                        .borrow()
                        .has_damage(view, s.bounds.get(), s.scale.get(), 0)
                })
            })
            .unwrap_or(false)
    }
    fn forget(&self) {
        self.tracker.replace(DamageTracker::default());
        self.last_window.take();
    }
}
#[derive(Default)]
struct DrawnState {
    generation: u64,
    tracked: bool,
    window: Option<WindowMapping>,
    cursor: Rect,
    cursor_revision: u64,
    transform: u32,
    damage: Vec<Rect>,
    pixels: Option<Rc<dyn PendingCapturePixels>>,
    write: Option<(u64, Rc<dyn PendingCaptureWrite>)>,
    image: Bitmap<'static>,
}
struct Frame {
    session: Rc<Session>,
    resource: Option<WlWeak<frame::ExtImageCopyCaptureFrameV1>>,
    buffer: RefCell<Option<Weak<dyn SurfaceBuffer>>>,
    attached: Cell<bool>,
    captured: Cell<bool>,
    finished: Cell<bool>,
    writing: Cell<bool>,
    write_failure: Cell<Option<frame::FailureReason>>,
    drawn: RefCell<DrawnState>,
    internal_handle: Option<Weak<()>>,
    done: RefCell<Option<CaptureDone>>,
}
impl Frame {
    fn new(
        session: Rc<Session>,
        resource: Option<WlWeak<frame::ExtImageCopyCaptureFrameV1>>,
        internal_handle: Option<Weak<()>>,
        done: Option<CaptureDone>,
    ) -> Rc<Self> {
        let internal = internal_handle.is_some();
        Rc::new(Self {
            session,
            resource,
            buffer: Default::default(),
            attached: Cell::new(internal),
            captured: Cell::new(internal),
            finished: Cell::new(false),
            writing: Cell::new(false),
            write_failure: Cell::new(None),
            drawn: Default::default(),
            internal_handle,
            done: RefCell::new(done),
        })
    }
    fn internal(&self) -> bool {
        self.internal_handle.is_some()
    }
    fn resource(&self) -> Option<frame::ExtImageCopyCaptureFrameV1> {
        self.resource.as_ref()?.upgrade().ok()
    }
    fn authorized(&self, m: &ImageCaptureManager) -> bool {
        self.internal()
            || self
                .resource()
                .and_then(|r| r.client())
                .is_some_and(|c| (m.authorize)(&c))
    }
    fn may_publish(&self, m: &ImageCaptureManager, epoch: u64) -> bool {
        if self.finished.get() {
            return false;
        }
        // Policy callbacks can synchronously retire this frame. Check only
        // owner-local state after they return, before publishing any pixels.
        m.allowed()
            && self.authorized(m)
            && self.session.active()
            && !self.finished.get()
            && m.capture_epoch() == epoch
    }
    fn buffer(&self) -> Option<Rc<dyn SurfaceBuffer>> {
        self.buffer.borrow().as_ref()?.upgrade()
    }
    fn can_paint(&self) -> bool {
        if self.finished.get()
            || self.drawn.borrow().generation != 0
            || self
                .internal_handle
                .as_ref()
                .is_some_and(|h| h.strong_count() == 0)
        {
            return false;
        }
        let Some(s) = &self.session.source else {
            return false;
        };
        s.active.get()
            && (s.kind != CaptureKind::Window
                || s.node
                    .borrow()
                    .as_ref()
                    .is_none_or(|n| n.with(|n| n.is_visible()).unwrap_or(false)))
    }
    fn forget(&self) {
        if self.drawn.borrow().tracked {
            self.session.forget()
        }
    }
    fn mutable_request(&self) -> bool {
        if !self.captured.get() {
            true
        } else {
            if let Some(r) = self.resource() {
                r.post_error(frame::Error::AlreadyCaptured, "frame already captured");
            }
            false
        }
    }
    fn remove_pending(&self, manager: &ImageCaptureManager) {
        manager
            .pending
            .borrow_mut()
            .retain(|f| !std::ptr::eq(f.as_ref(), self));
    }
    fn finish_internal(&self, image: Bitmap<'static>, transform: u32) {
        let Some(handle) = self.internal_handle.clone() else {
            return;
        };
        let Some(done) = self.done.take() else { return };
        if handle.strong_count() == 0 {
            return;
        }
        if let Some(ev) = &self.session.event_loop {
            let owner = self.session.manager.clone();
            let epoch = owner.upgrade().map(|m| m.privacy_epoch.get());
            ev.post(move |_| {
                if handle.strong_count() > 0 {
                    if owner
                        .upgrade()
                        .is_some_and(|m| m.allowed() && Some(m.privacy_epoch.get()) == epoch)
                    {
                        done(image, transform);
                    } else {
                        done(Bitmap::default(), transform);
                    }
                }
            });
        }
    }
    fn fail(&self, reason: frame::FailureReason) {
        self.fail_with_repaint(reason, true);
    }
    fn fail_with_repaint(&self, reason: frame::FailureReason, repaint: bool) {
        if self.finished.replace(true) {
            return;
        }
        self.forget();
        let transform = self.drawn.borrow().transform;
        self.drawn.replace(DrawnState::default());
        let manager = self.session.manager.upgrade();
        if let Some(m) = &manager {
            self.remove_pending(m);
        }
        if self.internal() {
            self.finish_internal(Bitmap::default(), transform);
        } else if self.writing.get() {
            self.write_failure.set(Some(reason));
        } else if let Some(r) = self.resource() {
            r.failed(reason);
        }
        if repaint
            && self.captured.get()
            && let Some(m) = manager
        {
            m.request_repaint();
        }
    }
    fn capture_write_completed(&self) {
        self.writing.set(false);
        if let Some(reason) = self.write_failure.take()
            && let Some(r) = self.resource()
        {
            r.failed(reason);
        }
    }
    fn cancel(&self) {
        let was_finished = self.finished.replace(true);
        let pending = self.captured.get() && !was_finished;
        if pending {
            self.forget();
        }
        self.drawn.replace(DrawnState::default());
        self.session.frame.replace(Weak::new());
        if let Some(m) = self.session.manager.upgrade() {
            self.remove_pending(&m);
            if pending {
                m.request_repaint();
            }
        }
    }
    fn deliver(&self, monotonic_ns: u64) {
        let Some(m) = self.session.manager.upgrade() else {
            return;
        };
        if self.finished.get() || self.writing.get() {
            return;
        }
        if !self.may_publish(&m, m.capture_epoch()) {
            self.fail(frame::FailureReason::Stopped);
            return;
        }
        let drawn = self.drawn.take();
        self.finished.set(true);
        self.remove_pending(&m);
        if self.internal() {
            self.finish_internal(drawn.image, drawn.transform);
        } else if let Some(r) = self.resource() {
            let sec = monotonic_ns / 1_000_000_000;
            let transform = wl_output::Transform::try_from(drawn.transform)
                .unwrap_or(wl_output::Transform::Normal);
            r.transform(transform);
            for d in drawn.damage {
                r.damage(d.x(), d.y(), d.width(), d.height());
            }
            r.presentation_time(
                (sec >> 32) as u32,
                sec as u32,
                (monotonic_ns % 1_000_000_000) as u32,
            );
            self.session.delivered.set(true);
            self.session.last_window.replace(drawn.window);
            self.session.last_cursor.set(drawn.cursor);
            self.session.last_revision.set(drawn.cursor_revision);
            r.ready();
        }
        m.request_repaint();
    }
}
pub struct ImageCaptureManager {
    active: Cell<bool>,
    privacy_epoch: Cell<u64>,
    session_gate: RefCell<
        Option<(
            Rc<crate::session::session_controller::SessionController>,
            crate::session::session_controller::SessionObserverId,
        )>,
    >,
    authorize: Authorize,
    event_loop: Rc<EventLoop>,
    capture_allowed: Rc<dyn Fn() -> bool>,
    repaint: RefCell<Option<Rc<dyn Fn()>>>,
    pending: RefCell<Vec<Rc<Frame>>>,
    sessions: RefCell<Vec<Weak<Session>>>,
    formats: RefCell<(DmaBufFormats, libc::dev_t)>,
    cursor_bounds: Cell<Option<Rect>>,
    cursor_revision: Cell<u64>,
    server: Weak<Server<ProtocolState>>,
    globals: RefCell<Vec<GlobalId>>,
    id: u64,
    toplevel_source: RefCell<Option<ToplevelResolver>>,
    self_ref: Weak<Self>,
}
impl ImageCaptureManager {
    /// Explicit owner registration only. No global is installed in default
    /// compositor initialization. The owner must supply the actual session gate.
    pub fn new(
        server: &Rc<Server<ProtocolState>>,
        event_loop: &Rc<EventLoop>,
        authorize: Authorize,
        bindable: Option<Authorize>,
        capture_allowed: Rc<dyn Fn() -> bool>,
        repaint: Rc<dyn Fn()>,
    ) -> io::Result<Rc<Self>> {
        let id = server.with_state_mut(|s| {
            let c = &mut s.capture_registry;
            c.next = c.next.checked_add(1).expect("capture identity exhausted");
            c.next
        })?;
        let this = Rc::new_cyclic(|w| Self {
            active: Cell::new(true),
            privacy_epoch: Cell::new(0),
            session_gate: Default::default(),
            authorize: authorize.clone(),
            event_loop: event_loop.clone(),
            capture_allowed,
            repaint: RefCell::new(Some(repaint)),
            pending: Default::default(),
            sessions: Default::default(),
            formats: Default::default(),
            cursor_bounds: Default::default(),
            cursor_revision: Cell::new(0),
            server: Rc::downgrade(server),
            globals: Default::default(),
            id,
            toplevel_source: Default::default(),
            self_ref: w.clone(),
        });
        server.with_state_mut(|s| {
            s.capture_registry.managers.insert(id, Rc::downgrade(&this));
        })?;
        let toplevel = GlobalData {
            manager: id,
            bindable: authorize.clone(),
        };
        let global = GlobalData {
            manager: id,
            bindable: bindable.unwrap_or(authorize),
        };
        let handle = server.handle();
        this.globals.replace(vec![
 handle.create_global::<ProtocolState,output_manager::ExtOutputImageCaptureSourceManagerV1,_>(1,global.clone()),
 handle.create_global::<ProtocolState,toplevel_manager::ExtForeignToplevelImageCaptureSourceManagerV1,_>(1,toplevel),
 handle.create_global::<ProtocolState,copy_manager::ExtImageCopyCaptureManagerV1,_>(1,global)]);
        Ok(this)
    }
    pub fn set_toplevel_source_resolver(&self, resolver: Option<ToplevelResolver>) {
        self.toplevel_source.replace(resolver);
    }
    pub fn set_renderer(&self, renderer: Option<&EglRenderer>) {
        self.set_renderer_for(renderer);
    }
    pub(crate) fn set_renderer_for<R: CaptureRenderer>(&self, renderer: Option<&R>) {
        self.formats
            .replace(renderer.map_or_else(Default::default, |r| {
                (
                    r.capture_dma_buf_formats().clone(),
                    r.capture_dma_buf_device(),
                )
            }));
    }
    pub fn capture_epoch(&self) -> u64 {
        self.privacy_epoch.get()
    }
    pub fn allowed(&self) -> bool {
        self.active.get()
            && (self.capture_allowed)()
            && self
                .session_gate
                .borrow()
                .as_ref()
                .is_none_or(|(s, _)| s.allows_capture())
    }
    fn request_repaint(&self) {
        if let Some(repaint) = self.repaint.borrow().clone() {
            repaint();
        }
    }
    fn create_session(
        self: &Rc<Self>,
        resource: &session::ExtImageCopyCaptureSessionV1,
        source: Option<Rc<CaptureSource>>,
        cursors: bool,
    ) -> Rc<Session> {
        let s = Session::new(self, source, Some(resource.downgrade()), cursors);
        let mut ss = self.sessions.borrow_mut();
        ss.retain(|s| s.strong_count() > 0);
        ss.push(Rc::downgrade(&s));
        s
    }
    pub fn output_source(output: &str) -> Rc<CaptureSource> {
        let s = Rc::new(CaptureSource::default());
        s.output.borrow_mut().name = output.into();
        s
    }
    pub fn capture(
        &self,
        source: Option<Rc<CaptureSource>>,
        cursors: bool,
        done: CaptureDone,
    ) -> Rc<()> {
        let handle = Rc::new(());
        let Some(this) = self.self_ref.upgrade() else {
            return handle;
        };
        let s = Session::new(&this, source, None, cursors);
        let f = Frame::new(s, None, Some(Rc::downgrade(&handle)), Some(done));
        self.admit(f);
        handle
    }
    /// A request made without current authority must not wait in the queue
    /// for a later activation. This is admission only: the renderers and the
    /// delivery path still recheck authority before their observable effects.
    fn admit(&self, f: Rc<Frame>) {
        let epoch = self.capture_epoch();
        let authorized = f.session.active() && f.authorized(self) && self.allowed();
        // Recheck lifetime after the authorization callbacks. A stopped
        // ext-image-copy-capture session is terminal, unlike rejecting just
        // this request on a live session when access is denied.
        let failure = if !f.session.active() {
            Some(frame::FailureReason::Stopped)
        } else if !authorized || f.finished.get() || self.capture_epoch() != epoch {
            Some(frame::FailureReason::Unknown)
        } else {
            None
        };
        if let Some(reason) = failure {
            f.fail_with_repaint(reason, false);
            return;
        }

        self.pending.borrow_mut().push(f.clone());
        if (!f.session.delivered.get()
            || f.session
                .source
                .as_ref()
                .is_some_and(|s| s.kind == CaptureKind::Window)
                && f.session.last_window.borrow().is_none())
            && f.can_paint()
        {
            self.request_repaint();
        }
    }
    pub fn observe_session(
        &self,
        session: Rc<crate::session::session_controller::SessionController>,
    ) {
        if let Some((old, id)) = self.session_gate.take() {
            old.remove_observer(id);
        }
        if let Some(this) = self.self_ref.upgrade() {
            let observer: Rc<dyn crate::session::session_state::SessionObserver> = this;
            let id = session.add_observer(&observer);
            self.session_gate.replace(Some((session, id)));
        }
    }
    pub fn fail_pending(&self) {
        self.invalidate_pending(true);
    }
    /// Called before native modeset/hotplug or display publication. Retire
    /// the common generation immediately, including already-posted images,
    /// without re-entering an output driver or requesting a repaint while
    /// its route/configuration transaction is active.
    pub fn invalidate_output_generation(&self) {
        self.invalidate_pending(false);
    }
    fn invalidate_pending(&self, repaint: bool) {
        self.privacy_epoch
            .set(self.privacy_epoch.get().wrapping_add(1));
        let pending = self.pending.borrow().clone();
        for f in pending {
            f.fail_with_repaint(frame::FailureReason::Unknown, repaint);
        }
    }
    pub fn shutdown(&self) {
        if !self.active.replace(false) {
            return;
        }
        self.privacy_epoch
            .set(self.privacy_epoch.get().wrapping_add(1));
        if let Some((session, id)) = self.session_gate.take() {
            session.remove_observer(id);
        }
        self.repaint.take();
        self.toplevel_source.take();
        self.formats.take();
        let pending = self.pending.borrow().clone();
        for f in pending {
            f.fail(frame::FailureReason::Stopped);
        }
        let sessions = self.sessions.borrow().clone();
        for s in sessions.into_iter().filter_map(|s| s.upgrade()) {
            s.constraints();
        }
        if let Some(server) = self.server.upgrade() {
            let handle = server.handle();
            for global in self.globals.take() {
                handle.remove_global::<ProtocolState>(global);
            }
            let _ = server.with_state_mut(|s| {
                s.capture_registry.managers.remove(&self.id);
            });
        }
    }
    pub fn has_pending(&self, output: &str) -> bool {
        self.pending.borrow().iter().any(|f| {
            !f.finished.get()
                && f.session
                    .source
                    .as_ref()
                    .is_some_and(|s| s.rendered_on() == output)
        })
    }
    pub fn needs_composition(&self, output: &str) -> bool {
        if !self.allowed() {
            return false;
        }
        self.pending.borrow().iter().any(|f| {
            if !f.can_paint() {
                return false;
            }
            let Some(s) = &f.session.source else {
                return false;
            };
            s.rendered_on() == output
                && (s.kind != CaptureKind::Window
                    || s.node.borrow().is_none()
                    || f.internal()
                    || f.buffer().is_none()
                    || f.session
                        .window_changed(self.cursor_bounds.get(), self.cursor_revision.get()))
        })
    }
    pub fn needs_surface_frames(&self, node: &NodeView) -> bool {
        if !self.allowed() {
            return false;
        }
        self.sessions
            .borrow()
            .iter()
            .filter_map(|s| s.upgrade())
            .any(|s| {
                if !s.active() {
                    return false;
                }
                let Some(source) = &s.source else {
                    return false;
                };
                if source.kind != CaptureKind::Window {
                    return false;
                }
                let Some(root) = source.node.borrow().clone() else {
                    return false;
                };
                if !root.with(|n| n.is_visible()).unwrap_or(false) {
                    return false;
                }
                let matches = node.damage_id() == root.damage_id();
                let mut found = matches;
                let mut parent = node.parent();
                while !found {
                    let Some(ancestor) = parent else { break };
                    found = ancestor == root;
                    parent = ancestor.with(|n| n.parent()).flatten();
                }
                if !found {
                    return false;
                }
                s.resource
                    .as_ref()
                    .and_then(|r| r.upgrade().ok())
                    .and_then(|r| r.client())
                    .or_else(|| {
                        s.frame
                            .borrow()
                            .upgrade()
                            .filter(|f| !f.finished.get())
                            .and_then(|f| f.resource())
                            .and_then(|r| r.client())
                    })
                    .is_some_and(|c| (self.authorize)(&c))
            })
    }
    pub fn cursor_changed(&self, bounds: Option<Rect>) {
        self.cursor_bounds.set(bounds);
        self.cursor_revision
            .set(self.cursor_revision.get().wrapping_add(1));
        if self.allowed()
            && self.pending.borrow().iter().any(|f| {
                f.can_paint()
                    && f.session
                        .paints_cursor_change(bounds, self.cursor_revision.get())
            })
        {
            self.request_repaint();
        }
    }
    pub fn drawn(&self, generation: u64, aimed_ns: u64) {
        let pending = self.pending.borrow().clone();
        for f in pending {
            let ready = {
                let d = f.drawn.borrow();
                generation != 0
                    && aimed_ns != 0
                    && d.generation == generation
                    && d.pixels.is_none()
                    && d.write.is_none()
            };
            if ready {
                f.deliver(aimed_ns);
            }
        }
    }
    pub fn presented(&self, generation: u64, monotonic_ns: u64) {
        let pending = self.pending.borrow().clone();
        for f in pending {
            if generation == 0 || f.drawn.borrow().generation != generation {
                continue;
            }
            if !self.allowed() || !f.authorized(self) || !f.session.active() {
                f.fail(frame::FailureReason::Stopped);
                continue;
            }
            if monotonic_ns == 0 {
                f.fail(frame::FailureReason::Unknown);
                continue;
            }
            // A Vulkan native capture can record only a private source
            // during the output frame. The client destination write starts
            // here, on the matching generation, after actual producer proof.
            let write = f.drawn.borrow_mut().write.take();
            if let Some((epoch, write)) = write {
                if self.capture_epoch() != epoch {
                    f.fail(frame::FailureReason::Stopped);
                    continue;
                }
                let Some(buffer) = f.buffer() else {
                    f.fail(frame::FailureReason::Unknown);
                    continue;
                };
                f.writing.set(true);
                let outcome = write.write(
                    &buffer,
                    &|| f.may_publish(self, epoch) && f.drawn.borrow().generation == generation,
                    Box::new(self.capture_write_retirement(&f)),
                );
                if !self.finish_capture_write(&f, outcome) {
                    continue;
                }
            }
            let pixels = f.drawn.borrow_mut().pixels.take();
            if let Some(pixels) = pixels {
                let epoch = self.capture_epoch();
                let image = pixels.take();
                // The private GPU completion/readback can discover terminal
                // owner loss or a withdrawn capture generation. Never write
                // client SHM or publish an internal bitmap using the earlier
                // authorization; revalidate after the exact proof.
                if !f.may_publish(self, epoch) || f.drawn.borrow().generation != generation {
                    f.fail(frame::FailureReason::Stopped);
                    continue;
                }
                if image.is_null() {
                    f.fail(frame::FailureReason::Unknown);
                    continue;
                }
                if f.internal() {
                    f.drawn.borrow_mut().image = image;
                } else if !f.buffer().is_some_and(|b| write_image(&b, &image)) {
                    f.fail(frame::FailureReason::Unknown);
                    continue;
                }
            }
            f.deliver(monotonic_ns);
        }
    }
    fn capture_write_retirement(&self, f: &Rc<Frame>) -> impl FnOnce() + 'static {
        let deferred = Rc::downgrade(f);
        let ev = self.event_loop.clone();
        move || {
            ev.post(move |_| {
                if let Some(f) = deferred.upgrade() {
                    f.capture_write_completed();
                }
            });
        }
    }
    fn finish_capture_write(&self, f: &Frame, outcome: CaptureWriteOutcome) -> bool {
        match outcome {
            CaptureWriteOutcome::Complete => {
                f.capture_write_completed();
                true
            }
            CaptureWriteOutcome::Rejected => {
                f.capture_write_completed();
                f.fail(frame::FailureReason::Unknown);
                false
            }
            CaptureWriteOutcome::Revoked => {
                f.capture_write_completed();
                f.fail(frame::FailureReason::Stopped);
                false
            }
            CaptureWriteOutcome::Unproven => {
                f.fail(frame::FailureReason::Unknown);
                false
            }
        }
    }
    pub fn discarded(&self, generation: u64) {
        let pending = self.pending.borrow().clone();
        for f in pending {
            if generation != 0 && f.drawn.borrow().generation == generation {
                f.fail(frame::FailureReason::Unknown);
            }
        }
    }
}
impl crate::session::session_state::SessionObserver for ImageCaptureManager {
    fn on_session_state_changed(&self, state: crate::session::session_state::SessionState) {
        if state.is_blocked() {
            self.fail_pending();
        } else if self.allowed() && self.pending.borrow().iter().any(|f| f.can_paint()) {
            self.request_repaint();
        }
    }
    fn on_session_sleeping_changed(&self, _: bool) {
        self.fail_pending();
    }
    fn on_session_seat_active_changed(&self, _: bool) {
        self.fail_pending();
    }
}
impl Drop for ImageCaptureManager {
    fn drop(&mut self) {
        self.shutdown();
    }
}
fn write_image(buffer: &Rc<dyn SurfaceBuffer>, image: &Bitmap<'_>) -> bool {
    let Some(shm) = buffer.capture_shm() else {
        return false;
    };
    let Some(lease) = buffer.buffer().try_lease_capture_write() else {
        return false;
    };
    let written = !image.is_null()
        && image.size() == shm.size()
        && shm.pool().write_rows(
            shm.offset() as usize,
            shm.stride() as usize,
            image.height() as usize,
            image.width() as usize * 4,
            image.bits(),
            image.stride(),
        );
    // SHM storage is synchronously written by the CPU; no GPU dependency
    // survives this call, even when the pool reports a fault.
    lease.complete(SyncFence::default());
    written
}
pub fn buffer_damage(
    logical: &Region,
    viewport: Rect,
    scale: f64,
    transform: u32,
    content: Rect,
    size: Size,
) -> Vec<Rect> {
    let whole = Rect::from(size);
    if transform != 0 || viewport.is_empty() || logical.contains_rect(viewport) {
        return vec![whole];
    }
    let damage = logical.intersected(&Region::from(viewport));
    damage
        .rects()
        .iter()
        .filter_map(|rect| {
            let moved = RectF::new(
                f64::from(rect.x() - viewport.x()) * scale,
                f64::from(rect.y() - viewport.y()) * scale,
                f64::from(rect.width()) * scale,
                f64::from(rect.height()) * scale,
            );
            let pixel = moved
                .to_enclosing_rect()
                .translated(content.x(), content.y())
                .intersected(whole);
            (!pixel.is_empty()).then_some(pixel)
        })
        .collect()
}
fn owner(state: &ProtocolState, id: u64) -> Option<Rc<ImageCaptureManager>> {
    state
        .capture_registry
        .managers
        .get(&id)?
        .upgrade()
        .filter(|m| m.active.get())
}
macro_rules! capture_global {
    ($resource:path) => {
        impl GlobalDispatch<$resource, GlobalData> for ProtocolState {
            fn can_view(client: Client, data: &GlobalData) -> bool {
                (data.bindable)(&client)
            }
            fn bind(
                _: &mut Self,
                _: &DisplayHandle,
                client: &Client,
                id: New<$resource>,
                data: &GlobalData,
                init: &mut DataInit<'_, Self>,
            ) {
                if !(data.bindable)(client) {
                    let resource = init.init(id, data.manager);
                    resource.post_error(0u32, "capture access denied");
                    return;
                }
                init.init(id, data.manager);
            }
        }
    };
}
capture_global!(output_manager::ExtOutputImageCaptureSourceManagerV1);
capture_global!(toplevel_manager::ExtForeignToplevelImageCaptureSourceManagerV1);
capture_global!(copy_manager::ExtImageCopyCaptureManagerV1);
impl Dispatch<output_manager::ExtOutputImageCaptureSourceManagerV1, u64> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        _: &output_manager::ExtOutputImageCaptureSourceManagerV1,
        request: output_manager::Request,
        id: &u64,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let output_manager::Request::CreateSource { source, output } = request {
            let target = owner(state, *id)
                .filter(|m| (m.authorize)(client))
                .and_then(|_| state.outputs.capture_source(&output));
            let resource = init.init(source, ());
            state.capture_registry.sources.insert(resource.id(), target);
        }
    }
}
impl Dispatch<toplevel_manager::ExtForeignToplevelImageCaptureSourceManagerV1, u64>
    for ProtocolState
{
    fn request(
        state: &mut Self,
        client: &Client,
        _: &toplevel_manager::ExtForeignToplevelImageCaptureSourceManagerV1,
        request: toplevel_manager::Request,
        id: &u64,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let toplevel_manager::Request::CreateSource {
            source,
            toplevel_handle,
        } = request
        {
            let target = owner(state, *id)
                .filter(|m| (m.authorize)(client))
                .and_then(|m| {
                    let resolver = m.toplevel_source.borrow().clone();
                    if let Some(resolve) = resolver {
                        resolve(&toplevel_handle)
                    } else {
                        state
                            .foreign_toplevel_lists
                            .values()
                            .filter_map(|l| l.upgrade())
                            .find_map(|l| l.source_for(&toplevel_handle))
                    }
                });
            let resource = init.init(source, ());
            state.capture_registry.sources.insert(resource.id(), target);
        }
    }
}
impl Dispatch<source::ExtImageCaptureSourceV1, ()> for ProtocolState {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &source::ExtImageCaptureSourceV1,
        _: source::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
    fn destroyed(state: &mut Self, _: ClientId, r: &source::ExtImageCaptureSourceV1, _: &()) {
        state.capture_registry.sources.remove(&r.id());
    }
}
impl Dispatch<copy_manager::ExtImageCopyCaptureManagerV1, u64> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        r: &copy_manager::ExtImageCopyCaptureManagerV1,
        request: copy_manager::Request,
        id: &u64,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            copy_manager::Request::CreateSession {
                session,
                source,
                options,
            } => {
                let options = match options {
                    WEnum::Value(v) => v.bits(),
                    WEnum::Unknown(v) => v,
                };
                if options & !copy_manager::Options::PaintCursors.bits() != 0 {
                    init.init(session, ());
                    r.post_error(copy_manager::Error::InvalidOption, "unknown capture option");
                    return;
                }
                let resource = init.init(session, ());
                let Some(m) = owner(state, *id) else {
                    state
                        .capture_registry
                        .sessions
                        .insert(resource.id(), Session::detached(&resource));
                    return;
                };
                let target = if (m.authorize)(client) {
                    state
                        .capture_registry
                        .sources
                        .get(&source.id())
                        .cloned()
                        .flatten()
                } else {
                    None
                };
                let s = m.create_session(&resource, target, options != 0);
                state.capture_registry.sessions.insert(resource.id(), s);
            }
            copy_manager::Request::CreatePointerCursorSession { session, .. } => {
                let resource = init.init(session, *id);
                state
                    .capture_registry
                    .cursors
                    .insert(resource.id(), Cell::new(false));
            }
            _ => {
                let _ = r;
            }
        }
    }
}
impl Dispatch<cursor::ExtImageCopyCaptureCursorSessionV1, u64> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        r: &cursor::ExtImageCopyCaptureCursorSessionV1,
        request: cursor::Request,
        id: &u64,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let cursor::Request::GetCaptureSession { session } = request {
            let Some(requested) = state.capture_registry.cursors.get(&r.id()) else {
                init.init(session, ());
                r.post_error(0u32, "cursor session retired");
                return;
            };
            if requested.replace(true) {
                init.init(session, ());
                r.post_error(
                    cursor::Error::DuplicateSession,
                    "cursor capture session already requested",
                );
                return;
            }
            let resource = init.init(session, ());
            let Some(m) = owner(state, *id) else {
                state
                    .capture_registry
                    .sessions
                    .insert(resource.id(), Session::detached(&resource));
                return;
            };
            let s = m.create_session(&resource, None, false);
            state.capture_registry.sessions.insert(resource.id(), s);
        }
    }
    fn destroyed(
        state: &mut Self,
        _: ClientId,
        r: &cursor::ExtImageCopyCaptureCursorSessionV1,
        _: &u64,
    ) {
        state.capture_registry.cursors.remove(&r.id());
    }
}
impl Dispatch<session::ExtImageCopyCaptureSessionV1, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        r: &session::ExtImageCopyCaptureSessionV1,
        request: session::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let session::Request::CreateFrame { frame } = request {
            let Some(s) = state.capture_registry.sessions.get(&r.id()).cloned() else {
                init.init(frame, ());
                r.post_error(0u32, "capture session retired");
                return;
            };
            if s.frame.borrow().strong_count() > 0 {
                init.init(frame, ());
                r.post_error(
                    session::Error::DuplicateFrame,
                    "destroy the previous frame first",
                );
                return;
            }
            let resource = init.init(frame, ());
            let f = Frame::new(s.clone(), Some(resource.downgrade()), None, None);
            s.frame.replace(Rc::downgrade(&f));
            state.capture_registry.frames.insert(resource.id(), f);
        }
    }
    fn destroyed(state: &mut Self, _: ClientId, r: &session::ExtImageCopyCaptureSessionV1, _: &()) {
        state.capture_registry.sessions.remove(&r.id());
    }
}
impl Dispatch<frame::ExtImageCopyCaptureFrameV1, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        r: &frame::ExtImageCopyCaptureFrameV1,
        request: frame::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let Some(f) = state.capture_registry.frames.get(&r.id()).cloned() else {
            return;
        };
        match request {
            frame::Request::AttachBuffer { buffer } => {
                if f.mutable_request() {
                    f.attached.set(true);
                    f.buffer.replace(
                        state
                            .buffer_from_resource(&buffer)
                            .map(|b| Rc::downgrade(&b)),
                    );
                }
            }
            frame::Request::DamageBuffer {
                x,
                y,
                width,
                height,
            } => {
                if f.mutable_request() && (x < 0 || y < 0 || width <= 0 || height <= 0) {
                    r.post_error(frame::Error::InvalidBufferDamage, "invalid buffer damage");
                }
            }
            frame::Request::Capture => {
                if !f.mutable_request() {
                    return;
                }
                if !f.attached.get() {
                    r.post_error(frame::Error::NoBuffer, "capture needs a buffer");
                    return;
                }
                f.captured.set(true);
                let Some(m) = f.session.manager.upgrade() else {
                    f.fail(frame::FailureReason::Stopped);
                    return;
                };
                m.admit(f);
            }
            _ => {}
        }
    }
    fn destroyed(state: &mut Self, _: ClientId, r: &frame::ExtImageCopyCaptureFrameV1, _: &()) {
        if let Some(f) = state.capture_registry.frames.remove(&r.id()) {
            f.cancel();
        }
    }
}

pub(crate) fn window_capture_excluded(node: &NodeRef) -> bool {
    fn subtree(n: &NodeView) -> bool {
        n.is_excluded_from_capture()
            || n.children()
                .iter()
                .any(|c| c.with(subtree).unwrap_or(false))
    }
    if node.with(subtree).unwrap_or(true) {
        return true;
    }
    let mut parent = node.with(|n| n.parent()).flatten();
    while let Some(n) = parent {
        if n.with(|n| n.is_excluded_from_capture()).unwrap_or(true) {
            return true;
        }
        parent = n.with(|n| n.parent()).flatten();
    }
    false
}
impl ImageCaptureManager {
    /// Draw only into the supplied already-active compositor frame. A caller
    /// must not use this until the true session gate and source owners are
    /// integrated. Tests use an independent EGL pbuffer scene.
    pub fn render_pending(&self, renderer: &mut EglRenderer, painters: &mut Painters<'_>) {
        self.render_pending_for(renderer, painters);
    }
    pub(crate) fn render_pending_for<R: CaptureRenderer>(
        &self,
        renderer: &mut R,
        painters: &mut Painters<'_, R>,
    ) {
        let base = renderer.state().output_context().clone();
        if base.frame == 0 {
            return;
        }
        let mut captures: [CaptureReadback; 2] = Default::default();
        let cursor_bounds = painters.cursor_bounds.or(self.cursor_bounds.get());
        let cursor_revision = self.cursor_revision.get();
        let pending = self.pending.borrow().clone();
        for f in pending {
            if f.finished.get() || f.drawn.borrow().generation != 0 {
                continue;
            }
            if f.internal_handle
                .as_ref()
                .is_some_and(|h| h.strong_count() == 0)
            {
                f.cancel();
                continue;
            }
            let s = &f.session;
            let Some(source) = &s.source else {
                f.fail(frame::FailureReason::Stopped);
                continue;
            };
            if source.rendered_on() != base.output_id {
                continue;
            }
            if !self.allowed() {
                continue;
            }
            if !s.active() || !f.authorized(self) {
                f.fail(frame::FailureReason::Stopped);
                continue;
            }
            let window = source.kind == CaptureKind::Window;
            let node = source.node.borrow().clone();
            let managed = base.color_mode != OutputColorMode::Sdr
                || base.has_hdr_content
                || (window
                    && node
                        .as_ref()
                        .and_then(|n| n.with(|n| n.subtree_has_color_tags()))
                        .unwrap_or(false));
            if managed && !renderer.supports_managed_sdr_capture() {
                f.fail(frame::FailureReason::Stopped);
                continue;
            }
            let size = if window || !f.internal() {
                source.pixel_size()
            } else {
                base.native_target_size
            };
            let buffer = f.buffer();
            let shm = buffer.as_ref().and_then(|b| b.capture_shm());
            let dma = buffer.as_ref().and_then(|b| b.scanout_attributes());
            let size_ok = buffer
                .as_ref()
                .is_some_and(|b| b.size() == size && (window || size == base.native_target_size));
            let format_ok = shm.is_some_and(|s| s.format() == PixelFormat::Bgra8888)
                || dma.is_some_and(|a| {
                    renderer
                        .capture_dma_buf_formats()
                        .get(&a.format())
                        .is_some_and(|modifiers| modifiers.contains(&a.modifier()))
                });
            if !f.internal() && (!size_ok || !format_ok) {
                f.fail(frame::FailureReason::BufferConstraints);
                continue;
            }
            if window && node.as_ref().is_some_and(window_capture_excluded) {
                f.fail(frame::FailureReason::Stopped);
                continue;
            }
            if window && node.as_ref().is_none_or(|n| !n.is_alive()) {
                f.fail(frame::FailureReason::Stopped);
                continue;
            }
            if window
                && !node
                    .as_ref()
                    .and_then(|n| n.with(|n| n.is_visible()))
                    .unwrap_or(false)
            {
                continue;
            }
            let mut context = base.clone();
            if managed {
                context.color_mode = OutputColorMode::Sdr;
                context.has_hdr_content = true;
            }
            let mut viewport = base.logical_viewport;
            let mut content = if base.native_content_rect.is_empty() {
                Rect::from(size)
            } else {
                base.native_content_rect
            };
            if window {
                context.logical_viewport = source.bounds.get();
                context.native_target_size = size;
                context.scale = source.scale.get();
                context.transform = 0;
                context.native_content_rect = Rect::from(size);
                viewport = source.bounds.get();
                content = Rect::from(size);
            }
            if window && !f.internal() && !s.window_changed(cursor_bounds, cursor_revision) {
                continue;
            }
            let root = if window {
                node.clone()
            } else {
                painters.root.clone()
            };
            let mapping_changed = window && *s.last_window.borrow() != s.mapping();
            let mut logical = root
                .as_ref()
                .and_then(|n| {
                    n.with(|n| {
                        s.tracker.borrow_mut().update(
                            n,
                            viewport,
                            context.scale,
                            context.transform,
                            None,
                        )
                    })
                })
                .unwrap_or_else(|| Region::from(viewport));
            if mapping_changed {
                logical = Region::from(viewport);
            }
            if s.paints_cursor_change(cursor_bounds, cursor_revision) {
                logical |= Region::from(cursor_bounds.unwrap_or(viewport));
                logical |= Region::from(s.last_cursor.get());
            }
            {
                let mut d = f.drawn.borrow_mut();
                d.tracked = true;
                if window {
                    d.window = s.mapping();
                }
                d.cursor = cursor_bounds.unwrap_or_default();
                d.cursor_revision = cursor_revision;
            }
            let comp = painters.composited.map_or(Composited::Unusable, |c| c());
            let paint = |r: &mut R| {
                if window {
                    if let Some(n) = &node {
                        n.with(|n| n.render(r));
                    }
                    if s.cursors
                        && let Some(cursors) = painters.cursors.as_mut()
                    {
                        cursors(r);
                    }
                } else {
                    let reusable = !managed
                        && (comp == Composited::WithoutCursor
                            || comp == Composited::WithCursor && s.cursors);
                    if !reusable || !r.copy_output_frame(size) {
                        (painters.scene)(r, s.cursors);
                    } else if s.cursors
                        && comp == Composited::WithoutCursor
                        && let Some(cursors) = painters.cursors.as_mut()
                    {
                        cursors(r);
                    }
                }
            };
            let epoch = self.capture_epoch();
            let copied = if dma.is_some() {
                let destination = buffer.as_ref().expect("validated capture buffer");
                // A context failure may leave hardware still writing. Keep
                // frame.failed/ready deferred until the renderer's proof
                // tracker releases the actual destination. The callback is
                // posted to avoid reentrant protocol work during rendering.
                f.writing.set(true);
                match renderer.capture_to_buffer(
                    &context,
                    size,
                    destination,
                    paint,
                    || f.may_publish(self, epoch),
                    self.capture_write_retirement(&f),
                ) {
                    CaptureWriteResult::Immediate(outcome) => {
                        if !self.finish_capture_write(&f, outcome) {
                            continue;
                        }
                        true
                    }
                    CaptureWriteResult::Deferred(write) => {
                        // No destination command has been issued yet.
                        f.capture_write_completed();
                        if f.finished.get() {
                            continue;
                        }
                        f.drawn.borrow_mut().write = Some((epoch, write));
                        true
                    }
                }
            } else {
                let capture = if window {
                    renderer.capture_pixels(&context, size, true, paint)
                } else {
                    let cached = &mut captures[usize::from(s.cursors)];
                    if cached.later.is_none() && cached.image.is_null() {
                        *cached = renderer.capture_pixels(&context, size, managed, paint);
                    }
                    cached.clone()
                };
                if !f.may_publish(self, epoch) {
                    f.fail(frame::FailureReason::Stopped);
                    continue;
                }
                if let Some(later) = capture.later {
                    f.drawn.borrow_mut().pixels = Some(later);
                    true
                } else if f.internal() {
                    let ok = !capture.image.is_null();
                    f.drawn.borrow_mut().image = capture.image;
                    ok
                } else {
                    buffer
                        .as_ref()
                        .is_some_and(|b| write_image(b, &capture.image))
                }
            };
            if f.finished.get() {
                continue;
            }
            if !copied {
                f.fail(frame::FailureReason::Unknown);
                continue;
            }
            let mut d = f.drawn.borrow_mut();
            d.generation = base.frame;
            d.transform = context.transform;
            d.damage = buffer_damage(
                &logical,
                viewport,
                context.scale,
                context.transform,
                content,
                size,
            );
        }
        self.sessions.borrow_mut().retain(|s| s.strong_count() > 0);
    }
}

#[cfg(test)]
mod private_capture_proof_tests {
    use super::*;
    use crate::{
        compositor::fence_watch::SurfaceDispatcher, core::main_loop::MainLoop, scene::scene::Scene,
    };
    use lawn_toolkit::ui::bitmap::Format;

    // Fault injection for the manager boundary only. Actual Vulkan private
    // readback and source pixels are exercised separately by the backend
    // tests. No Wayland dispatch, host capture or client storage is used here.
    struct Readback {
        owner: Weak<ImageCaptureManager>,
        edge: Edge,
        on_check: Rc<Cell<Option<Weak<ImageCaptureManager>>>>,
    }
    #[derive(Clone, Copy)]
    enum Edge {
        None,
        EpochChanged,
        Retired,
        RetireOnNextCheck,
    }
    impl PendingCapturePixels for Readback {
        fn take(&self) -> Bitmap<'static> {
            let owner = self.owner.upgrade().unwrap();
            match self.edge {
                Edge::None => (),
                Edge::EpochChanged => {
                    // Isolate the epoch check from ordinary pending-frame
                    // retirement so a stale image cannot inherit a new epoch.
                    owner
                        .privacy_epoch
                        .set(owner.capture_epoch().wrapping_add(1));
                }
                Edge::Retired => owner.invalidate_output_generation(),
                Edge::RetireOnNextCheck => self.on_check.set(Some(Rc::downgrade(&owner))),
            }
            Bitmap::new(1, 1, Format::Rgba8888Premultiplied)
        }
    }

    #[test]
    fn deferred_capture_write_never_issues_before_match_or_after_retirement() {
        use crate::compositor::shm_pool::ShmPool;
        struct Witness(Rc<Cell<u32>>);
        impl PendingCaptureWrite for Witness {
            fn write(
                &self,
                _: &Rc<dyn SurfaceBuffer>,
                authorize: &dyn Fn() -> bool,
                _: Box<dyn FnOnce()>,
            ) -> CaptureWriteOutcome {
                assert!(authorize());
                self.0.set(self.0.get() + 1);
                // Manager boundary only: no actual client destination write.
                CaptureWriteOutcome::Rejected
            }
        }
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        let tree =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let server = ProtocolState::create_server(tree, false).unwrap();
        let owner = ImageCaptureManager::new(
            &server,
            main.event_loop(),
            Arc::new(|_| true),
            None,
            Rc::new(|| true),
            Rc::new(|| {}),
        )
        .unwrap();
        let fd = rustix::fs::memfd_create(
            "capture-manager-private-gate",
            rustix::fs::MemfdFlags::CLOEXEC,
        )
        .unwrap();
        rustix::fs::ftruncate(&fd, 4).unwrap();
        let pool = ShmPool::create(fd, 4).unwrap();
        let buffer: Rc<dyn SurfaceBuffer> = Rc::new(
            pool.create_buffer(Size::new(1, 1), 0, 4, PixelFormat::Bgra8888)
                .unwrap(),
        );
        let writes = Rc::new(Cell::new(0));
        for outcome in 0..3 {
            let _handle = owner.capture(
                Some(ImageCaptureManager::output_source("deferred-proof")),
                false,
                Box::new(|_, _| {}),
            );
            let f = owner.pending.borrow().first().cloned().unwrap();
            f.buffer.replace(Some(Rc::downgrade(&buffer)));
            {
                let mut drawn = f.drawn.borrow_mut();
                drawn.generation = 42;
                drawn.write = Some((owner.capture_epoch(), Rc::new(Witness(writes.clone()))));
            }
            owner.drawn(42, 1_000_000_001);
            owner.presented(41, 1_000_000_001);
            assert!(!f.finished.get());
            match outcome {
                0 => owner.presented(42, 1_000_000_001),
                1 => owner.discarded(42),
                _ => {
                    owner
                        .privacy_epoch
                        .set(owner.capture_epoch().wrapping_add(1));
                    owner.presented(42, 1_000_000_001);
                }
            }
            assert!(f.finished.get());
            assert!(owner.pending.borrow().is_empty());
            assert_eq!(writes.get(), 1);
            main.event_loop().dispatch().unwrap();
        }
    }

    #[test]
    fn private_capture_proof_rechecks_generation_and_authority_before_publication() {
        let main = MainLoop::new().unwrap();
        let scene = Scene::default();
        let tree =
            SurfaceDispatcher::with_surface_container(main.event_loop().clone(), scene.root());
        let server = ProtocolState::create_server(tree, false).unwrap();
        let on_check = Rc::new(Cell::new(None::<Weak<ImageCaptureManager>>));
        let hook = on_check.clone();
        let owner = ImageCaptureManager::new(
            &server,
            main.event_loop(),
            Arc::new(|_| true),
            None,
            Rc::new(move || {
                if let Some(owner) = hook.take().and_then(|w| w.upgrade()) {
                    owner.invalidate_output_generation();
                }
                true
            }),
            Rc::new(|| {}),
        )
        .unwrap();
        for (edge, accepted) in [
            (Edge::None, true),
            (Edge::EpochChanged, false),
            (Edge::Retired, false),
            (Edge::RetireOnNextCheck, false),
        ] {
            let delivered = Rc::new(Cell::new(None));
            let _handle = owner.capture(
                Some(ImageCaptureManager::output_source("proof")),
                false,
                Box::new({
                    let delivered = delivered.clone();
                    move |image, _| {
                        assert!(delivered.replace(Some(!image.is_null())).is_none());
                    }
                }),
            );
            let f = owner.pending.borrow().first().cloned().unwrap();
            {
                let mut drawn = f.drawn.borrow_mut();
                drawn.generation = 42;
                drawn.pixels = Some(Rc::new(Readback {
                    owner: Rc::downgrade(&owner),
                    edge,
                    on_check: on_check.clone(),
                }));
            }
            owner.presented(42, 1_000_000_001);
            assert!(f.finished.get());
            assert!(owner.pending.borrow().is_empty());
            if !accepted {
                // Do not retain a stale private bitmap even if revocation
                // already completed the frame during the readback.
                assert!(f.drawn.borrow().image.is_null());
            }
            main.event_loop().dispatch().unwrap();
            assert_eq!(delivered.get(), Some(accepted));
        }
    }
}
