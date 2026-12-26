// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use crate::{
    compositor::sub_surface::SurfaceHierarchy,
    ipc::local_dispatch::{LocalEndpoint, LocalProxy},
    scene::{node::NodeView, surface_node::SurfaceNode, window_animation::WindowAnimation},
    wayland::privileged_client::ShellComponent,
    wm::{types::WindowRole, window::Window, window_manager::WindowManager},
};
use lawn_toolkit::base::{
    dbus::{Connection, Object},
    event_loop::EventLoop,
    geometry::{Insets, Rect},
    json::Value,
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    os::unix::fs::MetadataExt,
    path::Path,
    rc::Rc,
};
use zbus::fdo;

pub const SERVICE: &str = "org.cutefish.WindowDebug1";
pub const PATH: &str = "/org/cutefish/WindowDebug1";
const INPUT_GATE: &str = "/etc/cutefish/window-debug-input";
type Stats = Rc<dyn Fn() -> Vec<String>>;
type SupervisedLayers = Rc<dyn Fn() -> BTreeMap<u64, ShellComponent>>;
/// Optional owner-provided callbacks; neither construction nor registration
/// installs an input source. Real input requires the administrator's switch.
pub trait DebugInput {
    fn pointer_motion(&self, x: f64, y: f64);
    fn pointer_button(&self, button: u32, pressed: bool);
    fn key(&self, code: u32, pressed: bool);
}
fn permitted(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .is_ok_and(|m| m.file_type().is_file() && m.uid() == 0 && m.mode() & 0o022 == 0)
}
fn gone() -> fdo::Error {
    fdo::Error::Failed("Compositor is shutting down".into())
}
fn object<const N: usize>(pairs: [(&str, Value); N]) -> Value {
    Value::Object(pairs.into_iter().map(|(k, v)| (k.into(), v)).collect())
}
fn numeric(values: impl IntoIterator<Item = i32>) -> Value {
    Value::Array(
        values
            .into_iter()
            .map(|v| Value::Number(v as f64))
            .collect(),
    )
}
fn rect(r: Rect) -> Value {
    numeric([r.x(), r.y(), r.width(), r.height()])
}
fn insets(i: Insets) -> Value {
    numeric([i.left, i.top, i.right, i.bottom])
}
fn sorted(v: &mut Value) {
    match v {
        Value::Array(a) => a.iter_mut().for_each(sorted),
        Value::Object(o) => {
            o.sort_by(|a, b| a.0.cmp(&b.0));
            o.iter_mut().for_each(|(_, v)| sorted(v));
        }
        _ => {}
    }
}
fn surfaces(node: &NodeView, out: &mut Vec<Value>) {
    if let Some(s) = node.behavior::<SurfaceNode>() {
        let size = s.texture().map(|t| t.texture().size());
        out.push(object([
            ("bounds", rect(node.absolute_geometry())),
            ("visible", Value::Bool(node.is_effectively_visible())),
            ("opaque", Value::Bool(s.is_opaque())),
            ("alpha", Value::Number(s.alpha() as f64)),
            ("blur", Value::Bool(s.has_background_blur())),
            (
                "bufferSize",
                size.map_or_else(|| Value::Array(vec![]), |s| numeric([s.width, s.height])),
            ),
            ("scanoutBuffer", Value::Bool(s.scanout_buffer().is_some())),
            (
                "identityMapping",
                Value::Bool(s.texture_mapping().is_identity()),
            ),
        ]));
    }
    for child in node.children() {
        child.with(|n| surfaces(n, out));
    }
}
fn describe(w: &Window) -> Value {
    let mut obj = object([
        ("id", Value::String(w.id().to_string())),
        ("appId", Value::String(w.application_id())),
        ("title", Value::String(w.title())),
        ("popup", Value::Bool(w.is_popup())),
        ("role", Value::String(w.role().as_str().into())),
        ("state", Value::String(w.state_type().as_str().into())),
        ("visible", Value::Bool(w.is_visible())),
        ("active", Value::Bool(w.is_active())),
        ("decorated", Value::Bool(w.is_decorated())),
        ("dragPreview", Value::Bool(w.is_drag_preview())),
        ("bounds", rect(w.bounds())),
        ("contentBounds", rect(w.content_bounds())),
        ("minimizedGeometry", rect(w.minimized_geometry())),
        ("clientExteriorInsets", insets(w.client_exterior_insets())),
        ("clientInputInsets", insets(w.client_input_insets())),
    ]);
    if let Some(frame) = w.frame() {
        obj.insert("titleBar".into(), rect(frame.title_bar_bounds()));
        obj.insert(
            "captionButtons".into(),
            Value::Array(
                frame
                    .caption_button_bounds()
                    .into_iter()
                    .map(rect)
                    .collect(),
            ),
        );
    }
    let mut children = vec![];
    if let Some(n) = w.node() {
        n.with(|node| {
            if let Some(animation) = node.behavior::<WindowAnimation>() {
                obj.insert("opacity".into(), Value::Number(animation.opacity() as f64));
                obj.insert(
                    "scale".into(),
                    Value::Number(animation.target_presentation_scale()),
                );
            }
            surfaces(node, &mut children);
        });
    }
    obj.insert("surfaces".into(), Value::Array(children));
    obj
}
pub struct WindowDebugService {
    manager: Rc<WindowManager>,
    bus: Option<Connection>,
    object: RefCell<Option<Object<Wire>>>,
    endpoint: RefCell<Option<LocalEndpoint<Self>>>,
    input: RefCell<Option<Rc<dyn DebugInput>>>,
    read_only: Cell<bool>,
    window_read_admission: RefCell<Option<Rc<dyn Fn() -> bool>>>,
    output_stats: RefCell<Option<Stats>>,
    memory_stats: RefCell<Option<Stats>>,
    supervised_layers: RefCell<Option<SupervisedLayers>>,
}
impl WindowDebugService {
    pub fn new(ev: &EventLoop, manager: Rc<WindowManager>, bus: Option<Connection>) -> Rc<Self> {
        let this = Rc::new(Self {
            manager,
            bus,
            endpoint: RefCell::default(),
            object: RefCell::default(),
            input: RefCell::default(),
            read_only: false.into(),
            window_read_admission: Default::default(),
            output_stats: RefCell::default(),
            memory_stats: RefCell::default(),
            supervised_layers: RefCell::default(),
        });
        this.endpoint
            .replace(Some(LocalEndpoint::register(&this, ev)));
        this
    }
    pub fn register_service(&self) -> bool {
        if self.object.borrow().is_some() {
            return true;
        }
        let Some(bus) = &self.bus else { return false };
        let wire = Wire {
            local: self.endpoint.borrow().as_ref().unwrap().proxy(),
        };
        let Ok(object) = async_io::block_on(Object::publish(bus, PATH, wire)) else {
            return false;
        };
        if !async_io::block_on(bus.request_name(SERVICE)).unwrap_or(false) {
            let _ = async_io::block_on(object.unpublish());
            return false;
        }
        self.object.replace(Some(object));
        true
    }
    /// Production registration exports actual diagnostics but never grants
    /// arbitrary cross-client control. Test/debug hosts explicitly choose
    /// their own policy.
    pub fn set_read_only(&self, read_only: bool) {
        self.read_only.set(read_only);
    }
    pub fn set_window_read_admission(&self, admission: Option<Rc<dyn Fn() -> bool>>) {
        self.window_read_admission.replace(admission);
    }
    fn can_read_windows(&self) -> bool {
        self.window_read_admission
            .borrow()
            .as_ref()
            .is_none_or(|admit| admit())
    }
    pub(crate) fn set_supervised_layers(&self, layers: SupervisedLayers) {
        self.supervised_layers.replace(Some(layers));
    }
    pub fn list_windows(&self) -> String {
        let roles = if self.can_read_windows() {
            self.supervised_layers
                .borrow()
                .clone()
                .map_or_else(BTreeMap::new, |layers| layers())
        } else {
            BTreeMap::new()
        };
        let mut windows = Value::Array(
            self.manager
                .windows()
                .iter()
                .map(|w| {
                    let mut value = describe(w);
                    if w.role() == WindowRole::Layer
                        && let Some(role) = roles.get(&w.id())
                    {
                        let name = match role {
                            ShellComponent::Panel => "Panel",
                            ShellComponent::Dock => "Dock",
                        };
                        value.insert("supervisedShell".into(), Value::String(name.into()));
                    }
                    value
                })
                .collect(),
        );
        sorted(&mut windows);
        windows.serialize(true)
    }
    fn window(&self, id: u64, action: impl FnOnce(&mut SurfaceHierarchy, &Window)) -> bool {
        if self.read_only.get() || !self.can_read_windows() {
            return false;
        }
        let Some(w) = self.manager.window_by_id(id) else {
            return false;
        };
        self.manager
            .surface_dispatcher()
            .mutate(|t| action(t, &w))
            .is_ok()
    }
    pub fn set_guarded_input(&self, input: Option<Rc<dyn DebugInput>>) {
        self.input.replace(input);
    }
    fn input(&self, f: impl FnOnce(&dyn DebugInput)) -> bool {
        if self.read_only.get() || !self.can_read_windows() {
            return false;
        }
        let Some(input) = self.input.borrow().clone() else {
            return false;
        };
        if !permitted(Path::new(INPUT_GATE)) {
            return false;
        }
        f(input.as_ref());
        true
    }
    pub fn set_output_stats(&self, stats: Option<Stats>) {
        self.output_stats.replace(stats);
    }
    pub fn set_memory_stats(&self, stats: Option<Stats>) {
        self.memory_stats.replace(stats);
    }
    fn output_stats(&self) -> Vec<String> {
        self.output_stats
            .borrow()
            .clone()
            .map_or_else(Vec::new, |f| f())
    }
    fn memory_stats(&self) -> Vec<String> {
        self.memory_stats
            .borrow()
            .clone()
            .map_or_else(Vec::new, |f| f())
    }
    /// This work is shared by all render heads and captures. Read the
    /// existing hierarchy directly, not a sum of per-output statistics.
    /// Like window diagnostics, do not reveal live activity during a secure
    /// session. All values stay integer-exact on D-Bus.
    fn texture_upload_stats(&self) -> fdo::Result<BTreeMap<String, u64>> {
        let denied = || {
            fdo::Error::AccessDenied("Window diagnostics unavailable in a secure session".into())
        };
        if !self.can_read_windows() {
            return Err(denied());
        }
        let work = self
            .manager
            .surface_dispatcher()
            .try_read(SurfaceHierarchy::texture_upload_work)
            .map_err(|_| fdo::Error::Failed("Surface diagnostics are busy".into()))?;
        // Reading the dispatcher can drain previously deferred owner work,
        // including a transition into the secure session. Recheck admission.
        if !self.can_read_windows() {
            return Err(denied());
        }
        let pending = u64::try_from(work.pending)
            .map_err(|_| fdo::Error::Failed("Texture upload queue size is out of range".into()))?;
        Ok(BTreeMap::from([
            ("indexed_examined".into(), work.indexed_examined),
            (
                "copied_storage_transactions_accepted".into(),
                work.copied_storage_transactions_accepted,
            ),
            ("deferral_decisions".into(), work.deferral_decisions),
            (
                "coalesced_applied_updates".into(),
                work.coalesced_applied_updates,
            ),
            ("pending".into(), pending),
        ]))
    }
    pub fn move_window(&self, id: u64, x: i32, y: i32) -> bool {
        self.window(id, |t, w| {
            w.request_bounds(t, Rect::new(x, y, w.bounds().width(), w.bounds().height()))
        })
    }
    pub fn set_window_bounds(&self, id: u64, x: i32, y: i32, width: i32, height: i32) -> bool {
        self.window(id, |t, w| {
            w.request_bounds(t, Rect::new(x, y, width, height))
        })
    }
    pub fn activate_window(&self, id: u64) -> bool {
        self.window(id, |t, w| w.activate(t))
    }
    pub fn minimize_window(&self, id: u64) -> bool {
        self.window(id, |t, w| w.minimize(t))
    }
    pub fn snap_window(&self, id: u64, primary: bool) -> bool {
        self.window(id, |t, w| {
            if primary {
                w.snap_primary(t)
            } else {
                w.snap_secondary(t)
            }
        })
    }
    pub fn restore_window(&self, id: u64) -> bool {
        self.window(id, |t, w| w.restore(t))
    }
    pub fn pointer_motion(&self, x: f64, y: f64) -> bool {
        self.input(|i| i.pointer_motion(x, y))
    }
    pub fn pointer_button(&self, button: u32, pressed: bool) -> bool {
        self.input(|i| i.pointer_button(button, pressed))
    }
    pub fn key(&self, code: u32, pressed: bool) -> bool {
        self.input(|i| i.key(code, pressed))
    }
}
impl Drop for WindowDebugService {
    fn drop(&mut self) {
        if let Some(object) = self.object.take()
            && let Some(bus) = &self.bus
        {
            let _ = async_io::block_on(bus.release_name(SERVICE));
            let _ = async_io::block_on(object.unpublish());
        }
    }
}
struct Wire {
    local: LocalProxy<WindowDebugService>,
}
#[zbus::interface(name = "org.cutefish.WindowDebug1")]
impl Wire {
    async fn list_windows(&self) -> fdo::Result<String> {
        self.local
            .call(|s| {
                if s.can_read_windows() {
                    Ok(s.list_windows())
                } else {
                    Err(fdo::Error::AccessDenied(
                        "Window diagnostics unavailable in a secure session".into(),
                    ))
                }
            })
            .await
            .ok_or_else(gone)?
    }
    async fn output_stats(&self) -> fdo::Result<Vec<String>> {
        self.local.call(|s| s.output_stats()).await.ok_or_else(gone)
    }
    async fn memory_stats(&self) -> fdo::Result<Vec<String>> {
        self.local.call(|s| s.memory_stats()).await.ok_or_else(gone)
    }
    async fn texture_upload_stats(&self) -> fdo::Result<BTreeMap<String, u64>> {
        self.local
            .call(|s| s.texture_upload_stats())
            .await
            .ok_or_else(gone)?
    }
    #[zbus(out_args("result"))]
    async fn move_window(&self, id: u64, x: i32, y: i32) -> fdo::Result<bool> {
        self.local
            .call(move |s| s.move_window(id, x, y))
            .await
            .ok_or_else(gone)
    }
    #[zbus(out_args("result"))]
    async fn set_window_bounds(
        &self,
        id: u64,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    ) -> fdo::Result<bool> {
        self.local
            .call(move |s| s.set_window_bounds(id, x, y, width, height))
            .await
            .ok_or_else(gone)
    }
    #[zbus(out_args("result"))]
    async fn activate_window(&self, id: u64) -> fdo::Result<bool> {
        self.local
            .call(move |s| s.activate_window(id))
            .await
            .ok_or_else(gone)
    }
    #[zbus(out_args("result"))]
    async fn minimize_window(&self, id: u64) -> fdo::Result<bool> {
        self.local
            .call(move |s| s.minimize_window(id))
            .await
            .ok_or_else(gone)
    }
    #[zbus(out_args("result"))]
    async fn snap_window(&self, id: u64, primary: bool) -> fdo::Result<bool> {
        self.local
            .call(move |s| s.snap_window(id, primary))
            .await
            .ok_or_else(gone)
    }
    #[zbus(out_args("result"))]
    async fn restore_window(&self, id: u64) -> fdo::Result<bool> {
        self.local
            .call(move |s| s.restore_window(id))
            .await
            .ok_or_else(gone)
    }
    #[zbus(out_args("result"))]
    async fn pointer_motion(&self, x: f64, y: f64) -> fdo::Result<bool> {
        self.local
            .call(move |s| s.pointer_motion(x, y))
            .await
            .ok_or_else(gone)
    }
    #[zbus(out_args("result"))]
    async fn pointer_button(&self, button: u32, pressed: bool) -> fdo::Result<bool> {
        self.local
            .call(move |s| s.pointer_button(button, pressed))
            .await
            .ok_or_else(gone)
    }
    #[zbus(out_args("result"))]
    async fn key(&self, code: u32, pressed: bool) -> fdo::Result<bool> {
        self.local
            .call(move |s| s.key(code, pressed))
            .await
            .ok_or_else(gone)
    }
}
