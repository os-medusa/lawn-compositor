// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
use super::theme::{self, Frame};
use crate::{
    compositor::sub_surface::{SurfaceHierarchy, SurfaceId},
    input::{
        cursor_shape::CursorShape,
        seat::Seat,
        seat_observer::{SeatObserver, SeatObserverId},
        types::fuzzy_equal,
    },
    render::{
        cursor_sink::{CursorImage, CursorSink},
        renderer::{Renderer, cached_texture_set},
        texture::{PixelFormat, labelled},
    },
    scene::{
        node::{Content, Node, NodeRef, NodeView},
        node_behavior::NodeBehavior,
    },
};
use lawn_toolkit::{
    base::{
        event_loop::EventLoop,
        geometry::{Point, PointF, Rect, RectF, Size, SizeF},
        signal::Signal,
        timer::Timer,
    },
    ui::bitmap::{Bitmap, Format},
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::{Rc, Weak},
    time::Duration,
};

struct ImageState {
    size: i32,
    theme: String,
    density: i32,
    shape: CursorShape,
    loaded: BTreeMap<(u32, i32), Vec<Frame>>,
    frames: Vec<Frame>,
    frame: usize,
    fractional_offset: PointF,
    wants_display: bool,
}
struct ImageNode {
    state: RefCell<ImageState>,
    timer: Rc<Timer>,
}
impl ImageNode {
    fn new(ev: &Rc<EventLoop>, size: i32) -> Rc<Self> {
        let timer = Timer::new(ev);
        timer.set_single_shot(true);
        Rc::new(Self {
            state: RefCell::new(ImageState {
                size,
                theme: "default".into(),
                density: 1,
                shape: CursorShape::Hidden,
                loaded: BTreeMap::new(),
                frames: vec![],
                frame: 0,
                fractional_offset: PointF::default(),
                wants_display: false,
            }),
            timer,
        })
    }
    fn set_density(&self, density: i32) {
        let mut state = self.state.borrow_mut();
        if state.density == density {
            return;
        }
        state.density = density;
        self.timer.stop();
        state.frames.clear();
    }
    fn set_theme(&self, theme: &str, size: i32) -> bool {
        let mut state = self.state.borrow_mut();
        if state.theme == theme && state.size == size {
            return false;
        }
        state.theme = theme.into();
        state.size = size;
        self.timer.stop();
        state.frames.clear();
        state.loaded.clear();
        true
    }
    fn set_shape(&self, node: &NodeView, shape: CursorShape, visible: bool) {
        let (changed, geometry, visible, animated) = {
            let mut state = self.state.borrow_mut();
            let changed = shape != state.shape || state.frames.is_empty();
            if changed {
                self.timer.stop();
                state.shape = shape;
                let pixels = state.size.saturating_mul(state.density);
                let name = state.theme.clone();
                let frames = state.loaded.entry((shape as u32, pixels)).or_default();
                if frames.is_empty() {
                    *frames = theme::load(shape, pixels, &name).frames;
                }
                state.frames = frames.clone();
                state.frame = 0;
            }
            state.wants_display = visible;
            let geometry = if changed {
                state.frames.first().map(|frame| {
                    Rect::from_origin_size(
                        node.position(),
                        (SizeF::from(frame.image.size()) / f64::from(state.density)).to_size(),
                    )
                })
            } else {
                None
            };
            (
                changed,
                geometry,
                visible && !state.frames.is_empty(),
                state.frames.len() > 1,
            )
        };
        if let Some(geometry) = geometry {
            node.set_geometry(geometry);
        }
        if changed {
            node.notify_changed();
        }
        node.set_visible(visible);
        if !visible {
            self.timer.stop();
        } else if animated && !self.timer.is_active() {
            self.start_timer();
        }
    }
    fn start_timer(&self) {
        let state = self.state.borrow();
        if let Some(frame) = state.frames.get(state.frame) {
            let _ = self
                .timer
                .start_with(Duration::from_millis(frame.delay_ms.max(0) as u64));
        }
    }
    fn next_frame(&self) -> bool {
        let mut state = self.state.borrow_mut();
        if state.frames.is_empty() {
            return false;
        }
        state.frame = (state.frame + 1) % state.frames.len();
        true
    }
    fn set_pointer_position(&self, node: &NodeView, position: PointF) {
        let integral = position.to_point();
        let remainder = position - PointF::from(integral);
        let (changed, hotspot) = {
            let mut state = self.state.borrow_mut();
            let changed = !fuzzy_equal(remainder, state.fractional_offset);
            if changed {
                state.fractional_offset = remainder;
            }
            let hotspot = state
                .frames
                .get(state.frame)
                .map_or(Point::default(), |frame| {
                    (PointF::from(frame.hotspot) / f64::from(state.density)).to_point()
                });
            (changed, hotspot)
        };
        if changed {
            node.notify_changed();
        }
        node.set_position(integral - hotspot);
    }
    fn current_frame(&self) -> Option<Frame> {
        let state = self.state.borrow();
        state.frames.get(state.frame).cloned()
    }
    fn density(&self) -> i32 {
        self.state.borrow().density
    }
    fn nominal_size(&self) -> i32 {
        self.state.borrow().size
    }
    fn wants_display(&self) -> bool {
        let state = self.state.borrow();
        state.wants_display && !state.frames.is_empty()
    }
}
impl NodeBehavior for ImageNode {
    fn sparse_repaint_safe(&self) -> bool {
        true
    }
    fn content(&self) -> Content {
        if self.state.borrow().frames.is_empty() {
            Content::None
        } else {
            Content::Translucent
        }
    }
    fn paint(&self, _: &NodeView, renderer: &mut dyn Renderer, geometry: Rect) {
        let state = self.state.borrow();
        if state.frames.is_empty() {
            return;
        }
        let key = format!(
            "cursor:{}:{}:{}",
            state.theme,
            theme::resource_name(state.shape),
            state.size.saturating_mul(state.density)
        );
        let textures = cached_texture_set(renderer, key, |renderer| {
            state
                .frames
                .iter()
                .map(|frame| {
                    let image = frame.image.converted(Format::Rgba8888Premultiplied);
                    labelled(
                        renderer.create_owned_texture(
                            image.size(),
                            image.bits(),
                            image.stride() as i32,
                            PixelFormat::Rgba8888,
                        ),
                        "cursor",
                    )
                })
                .collect()
        });
        if let Some(Some(texture)) = textures.get(state.frame) {
            renderer.draw_texture_f(
                texture.as_ref(),
                RectF::from(geometry)
                    .translated(state.fractional_offset.x, state.fractional_offset.y),
                1.,
            );
        }
    }
}
pub struct Cursor {
    sink: RefCell<Option<Weak<dyn CursorSink>>>,
    hardware: Cell<bool>,
    held: Cell<bool>,
    scale: Cell<f64>,
    theme: RefCell<String>,
    size: Cell<i32>,
    seat: Rc<Seat>,
    observer: Cell<Option<SeatObserverId>>,
    container: NodeRef,
    node: NodeRef,
    image: Rc<ImageNode>,
    pub theme_changed: Signal<()>,
    pub capture_frame_changed: Signal<()>,
}
impl Cursor {
    pub fn new(seat: &Rc<Seat>, container: &NodeView, ev: &Rc<EventLoop>, size: i32) -> Rc<Self> {
        let image = ImageNode::new(ev, size);
        let node = container
            .add_child(Node::with_behavior("system-cursor", image.clone()))
            .ok()
            .expect("detached cursor node");
        let cursor = Rc::new(Self {
            sink: RefCell::default(),
            hardware: false.into(),
            held: false.into(),
            scale: 1.0.into(),
            theme: RefCell::new("default".into()),
            size: theme::default_size().into(),
            seat: seat.clone(),
            observer: None.into(),
            container: container.reference(),
            node,
            image,
            theme_changed: Signal::default(),
            capture_frame_changed: Signal::default(),
        });
        let weak = Rc::downgrade(&cursor);
        cursor.image.timer.on_timeout(move |_| {
            if let Some(cursor) = weak.upgrade() {
                cursor.on_frame_changed();
            }
        });
        let observer: Rc<dyn SeatObserver> = cursor.clone();
        cursor.observer.set(Some(seat.add_observer(&observer)));
        cursor.cursor_changed();
        cursor
    }
    pub fn node(&self) -> NodeRef {
        self.node.clone()
    }
    fn sink(&self) -> Option<Rc<dyn CursorSink>> {
        self.sink.borrow().as_ref()?.upgrade()
    }
    pub fn theme(&self) -> String {
        self.theme.borrow().clone()
    }
    pub fn size(&self) -> i32 {
        self.size.get()
    }
    pub fn is_hardware(&self) -> bool {
        self.hardware.get()
    }
    pub fn set_sink(&self, sink: Option<&Rc<dyn CursorSink>>) {
        let new = sink.map(Rc::downgrade);
        let same = match (&*self.sink.borrow(), &new) {
            (None, None) => true,
            (Some(a), Some(b)) => a.ptr_eq(b),
            _ => false,
        };
        if same {
            return;
        }
        if !self.held.get() {
            if let Some(old) = self.sink() {
                old.hide_cursor();
            }
        }
        self.sink.replace(new);
        self.hardware.set(false);
        if !self.held.get() {
            if let Some(sink) = self.sink() {
                sink.move_cursor(self.seat.cursor_position());
            }
        }
        self.update_presentation();
        self.cursor_position_changed();
    }
    pub fn set_scale(&self, scale: f64) {
        if !scale.is_finite() || scale <= 0. || self.scale.get() == scale {
            return;
        }
        self.scale.set(scale);
        self.image.set_density(scale.ceil() as i32);
        self.cursor_changed();
    }
    pub fn set_theme(&self, name: &str, size: i32) {
        let name = if theme::valid_theme_name(name) {
            name
        } else {
            "default"
        };
        let size = size.clamp(16, 64);
        self.theme.replace(name.into());
        self.size.set(size);
        if !self.image.set_theme(name, size) {
            return;
        }
        self.cursor_changed();
        self.theme_changed.emit(());
    }
    pub fn set_held(&self, held: bool) {
        if self.held.replace(held) == held {
            return;
        }
        // Exactly the source hold contract: do not touch the sink until
        // release; the caller owns plane suspension while held.
        if !held {
            if let Some(sink) = self.sink() {
                sink.move_cursor(self.seat.cursor_position());
            }
        }
        self.update_presentation();
        self.cursor_position_changed();
    }
    pub fn refresh(&self) {
        if !self.held.get() {
            if let Some(sink) = self.sink() {
                sink.hide_cursor();
            }
        }
        self.hardware.set(false);
        self.cursor_changed();
    }
    pub fn device_hotspot(&self) -> Point {
        let Some(frame) = self.image.current_frame() else {
            return Point::default();
        };
        if let Some((_, hotspot)) =
            frame.exact_vector(f64::from(self.image.nominal_size()) * self.scale.get())
        {
            return hotspot;
        }
        // A legacy hotspot lookup must not allocate or resample a bitmap.
        let ratio = self.scale.get() / f64::from(self.image.density());
        Point::new(
            (f64::from(frame.hotspot.x) * ratio).floor() as i32,
            (f64::from(frame.hotspot.y) * ratio).floor() as i32,
        )
    }
    fn hardware_frame(&self) -> Option<(Bitmap<'static>, Point)> {
        let frame = self.image.current_frame()?;
        // SVG is rendered directly at the real device scale, not resampled
        // from the software cursor's integer-density image.
        if let Some(exact) =
            frame.exact_vector(f64::from(self.image.nominal_size()) * self.scale.get())
        {
            return Some(exact);
        }
        let mut image = frame.image.converted(Format::Argb32Premultiplied);
        let ratio = self.scale.get() / f64::from(self.image.density());
        let size = Size::new(
            (f64::from(image.width()) * ratio).floor() as i32,
            (f64::from(image.height()) * ratio).floor() as i32,
        );
        if size.is_empty() {
            return None;
        }
        if size != image.size() {
            image = image.scaled(size.width, size.height, true);
        }
        let hotspot = Point::new(
            (f64::from(frame.hotspot.x) * ratio).floor() as i32,
            (f64::from(frame.hotspot.y) * ratio).floor() as i32,
        );
        (!image.is_null()).then_some((image, hotspot))
    }
    fn push_to_sink(&self, sink: &dyn CursorSink) -> bool {
        let Some((image, hotspot)) = self.hardware_frame() else {
            return false;
        };
        sink.set_cursor_image(CursorImage {
            pixels: image.bits(),
            size: image.size(),
            stride: image.stride() as i32,
            hotspot,
        })
    }
    fn update_presentation(&self) {
        if self.held.get() {
            self.hardware.set(false);
            self.node.with(|node| node.set_visible(false));
            return;
        }
        let sink = self.sink();
        let wants = self.image.wants_display();
        let wants_hardware = sink.is_some() && wants;
        self.hardware.set(
            wants_hardware
                && sink.as_ref().is_some_and(|sink| {
                    self.push_to_sink(sink.as_ref()) || sink.hardware_cursor_active() == Some(true)
                }),
        );
        if let Some(sink) = sink {
            if !wants_hardware || (!self.hardware.get() && sink.hardware_cursor_active().is_none())
            {
                sink.hide_cursor();
            }
        }
        self.node
            .with(|node| node.set_visible(wants && !self.hardware.get()));
    }
    fn cursor_changed(&self) {
        let o = self.seat.cursor_override();
        let client = self.seat.client_cursor_shape();
        let touched = self.seat.cursor_hidden_by_touch();
        let visible =
            !touched && (o.is_some() || client.is_some() || !self.seat.has_client_cursor_request());
        if let Some(container) = self.seat.cursor_container() {
            container.with(|node| node.set_visible(o.is_none() && !touched));
        }
        let shape = o.or(client).unwrap_or(self.seat.compositor_cursor_shape());
        self.node
            .with(|node| self.image.set_shape(node, shape, visible));
        self.update_presentation();
        self.cursor_position_changed();
    }
    pub(crate) fn refresh_position(&self) {
        self.cursor_position_changed();
    }
    fn cursor_position_changed(&self) {
        let position = self.seat.cursor_position();
        let mut routed = None;
        if !self.held.get() && self.image.wants_display() {
            if let Some(sink) = self.sink() {
                if self.hardware.get() || sink.hardware_cursor_active().is_some() {
                    sink.move_cursor(position);
                    routed = sink.hardware_cursor_active();
                    if let Some(active) = routed {
                        self.hardware.set(active);
                    }
                }
            }
        }
        if !self.hardware.get() {
            self.node
                .with(|node| self.image.set_pointer_position(node, position));
        }
        if routed.is_some() {
            self.node
                .with(|node| node.set_visible(!self.hardware.get()));
        }
    }
    fn on_frame_changed(&self) {
        if !self.image.next_frame() {
            return;
        }
        self.update_presentation();
        self.node.with(|node| {
            if let Some(frame) = self.image.current_frame() {
                let size =
                    (SizeF::from(frame.image.size()) / f64::from(self.image.density())).to_size();
                node.set_geometry(Rect::from_origin_size(node.position(), size));
            }
            if node.is_visible() {
                self.image
                    .set_pointer_position(node, self.seat.cursor_position());
                node.notify_changed();
            }
        });
        self.capture_frame_changed.emit(());
        self.image.start_timer();
    }
    pub fn capture_bounds(&self) -> RectF {
        if !self.image.wants_display() {
            return RectF::default();
        }
        let Some(frame) = self.image.current_frame() else {
            return RectF::default();
        };
        let density = f64::from(self.image.density());
        RectF::from_origin_size(
            self.seat.cursor_position() - PointF::from(frame.hotspot) / density,
            SizeF::from(frame.image.size()) / density,
        )
    }
    pub fn paint_for_capture(&self, renderer: &mut dyn Renderer) {
        if !self.image.wants_display() {
            return;
        }
        let Some(frame) = self.image.current_frame() else {
            return;
        };
        let image = frame.image.converted(Format::Rgba8888Premultiplied);
        if let Some(texture) = renderer.create_owned_texture(
            image.size(),
            image.bits(),
            image.stride() as i32,
            PixelFormat::Rgba8888,
        ) {
            renderer.draw_texture_f(texture.as_ref(), self.capture_bounds(), 1.);
        }
    }
}
impl SeatObserver for Cursor {
    fn on_surface_focused(
        &self,
        _: &Seat,
        _: &mut SurfaceHierarchy,
        _: Option<SurfaceId>,
        _: Option<SurfaceId>,
    ) {
    }
    fn on_cursor_changed(&self, _: &Seat) {
        self.cursor_changed();
    }
    fn on_cursor_position_changed(&self, _: &Seat) {
        self.cursor_position_changed();
    }
}
impl Drop for Cursor {
    fn drop(&mut self) {
        self.image.timer.stop();
        if let Some(observer) = self.observer.get() {
            self.seat.remove_observer(observer);
        }
        self.container
            .with(|container| container.remove_child(&self.node));
    }
}
