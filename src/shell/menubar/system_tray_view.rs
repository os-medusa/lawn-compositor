// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
// Source SystemTrayView/TrayItemView non-rendering state. The embedded shell
// owns real menus, presentation and native drag; no additional GPUI renderer.
use super::{
    app_menus_view::MenuChoice,
    bar_item::{BarItem, HIGHLIGHT_GAP, ICON_SIZE, PointerAction, PointerEvent},
    dbus_menu::DBusMenu,
    menu_popup::{MenuPopup, PopupMenu, ShortcutText},
    system_tray_model::SystemTrayModel,
};
use crate::{
    compositor::menu_model::MenuModel,
    input::evdev_codes::{BTN_LEFT, BTN_MIDDLE, BTN_RIGHT},
    shell::common::file_thread::run_on_file_thread,
};
use lawn_toolkit::{
    base::{
        event_loop::EventLoop,
        geometry::Size,
        signal::{Signal, Subscription},
        thread_pool::Job,
        timer::Timer,
    },
    ui::{
        animation::{Animation, Easing},
        bitmap::{Bitmap, Scaling},
        drag::MOVE_ACTION,
        geometry::{Color, PointF, RectF, SizeF},
        icon::theme_icon_path,
        image::Image,
    },
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    path::PathBuf,
    rc::{Rc, Weak},
    time::Duration,
};

pub const ITEM_WIDTH: f64 = 40.;
pub const MENU_WAIT: Duration = Duration::from_millis(250);
pub const MENU_GAP: f64 = 6.;
pub const DRAG_THRESHOLD: f64 = 10.;
pub const TRAY_ITEM_MIME: &str = "application/x-cutefish-tray-item";
pub const MOVE_DURATION: Duration = Duration::from_millis(200);

fn unpremultiply(value: u32, alpha: u32) -> u32 {
    if alpha == 0 {
        0
    } else {
        ((value * 255 + alpha / 2) / alpha).min(255)
    }
}
/// Source requires at least one near-opaque pixel, uniform RGB to 8 levels,
/// and saturation <24. Pixels with alpha <250 never influence classification.
pub fn is_monochrome_bitmap(bitmap: &Bitmap<'_>) -> bool {
    if bitmap.is_null() {
        return false;
    }
    let mut first: Option<[u32; 3]> = None;
    for y in 0..bitmap.height() {
        for x in 0..bitmap.width() {
            let pixel = bitmap.pixel(x, y);
            let alpha = pixel >> 24;
            if alpha < 250 {
                continue;
            }
            let opaque = [16, 8, 0].map(|shift| unpremultiply((pixel >> shift) & 255, alpha));
            if let Some(first) = first {
                if opaque
                    .iter()
                    .zip(first)
                    .any(|(value, before)| value.abs_diff(before) > 8)
                {
                    return false;
                }
            } else {
                first = Some(opaque);
            }
        }
    }
    let Some(first) = first else { return false };
    let max = *first.iter().max().unwrap();
    let min = *first.iter().min().unwrap();
    let saturation = if max == 0 {
        0
    } else {
        (255 * (max - min) + max / 2) / max
    };
    saturation < 24
}
/// Prefer the smallest native pixmap large enough; otherwise the largest
/// smaller one; preserve first-on-tie and scale both axes like the source.
pub fn pick_pixmap(pixmaps: &[Rc<Bitmap<'static>>], side: i32) -> Bitmap<'static> {
    let mut best: Option<&Bitmap<'static>> = None;
    for pixmap in pixmaps {
        let pixmap = pixmap.as_ref();
        if pixmap.is_null() {
            continue;
        }
        let extent = pixmap.width().max(pixmap.height());
        if best.is_none_or(|best| {
            let previous = best.width().max(best.height());
            (extent >= side && (previous < side || extent < previous))
                || (previous < side && extent > previous)
        }) {
            best = Some(pixmap);
        }
    }
    best.map_or_else(Bitmap::default, |best| best.scaled(side, side, true))
}
fn decode_icon(path: Option<PathBuf>, side: i32) -> Bitmap<'static> {
    path.map_or_else(Bitmap::default, |p| {
        Bitmap::decode_file(p, Size::new(side, side), Scaling::Fit, false)
    })
}
fn icon_side(scale: f64) -> i32 {
    (ICON_SIZE * scale).round() as i32
}
fn actual_scale(scale: f64) -> f64 {
    if scale.is_finite() && scale > 0. {
        scale
    } else {
        1.
    }
}

/// Native host transports this descriptor via its existing drag path.
pub struct TrayDragSource {
    pub mime_type: &'static str,
    pub data: String,
    pub actions: u32,
    pub icon: Bitmap<'static>,
    pub icon_scale: f64,
    pub hot_spot: PointF,
    pub on_finished: Box<dyn FnOnce(u32)>,
}
pub trait SystemTrayHost {
    fn close_panels(&self) {}
    fn close_app_menus(&self) {}
    fn close_popups(&self) {}
    fn available_geometry(&self) -> Option<RectF> {
        None
    }
    fn origin(&self) -> PointF {
        PointF::default()
    }
    fn has_window(&self) -> bool;
    fn scale(&self) -> f64 {
        1.
    }
    fn text_color(&self) -> Color;
    fn shortcut_text(&self) -> Option<ShortcutText> {
        None
    }
    fn icon_theme(&self) -> String {
        lawn_toolkit::ui::theme::Theme::default().icon_theme
    }
    fn resolve_theme_icon(&self, name: &str, size: i32, scale: f64) -> Option<PathBuf> {
        theme_icon_path(&self.icon_theme(), name, size, scale)
    }
    // Same Toolkit MenuChoice used by the existing AppMenusView. A native
    // dismissal calls choice.closed(); duplicate open/closed are idempotent.
    fn popup_at(&self, menu: &MenuChoice, at: PointF, available: Option<RectF>) -> bool;
    fn close_popup(&self, menu: &MenuChoice);
    fn start_drag(&self, item: &TrayItemView, source: TrayDragSource) -> bool;
}
#[derive(Default)]
struct IconData {
    name: String,
    file: String,
    pixmaps: Vec<Rc<Bitmap<'static>>>,
    monochrome: bool,
    image: Image,
    tinted: Image,
    tinted_color: Color,
    probe: Option<Job>,
    probed: String,
    hidden: bool,
}
pub struct TrayItemView {
    tray: Weak<SystemTrayView>,
    identity: u64,
    id: String,
    geometry: Cell<RectF>,
    visible: Cell<bool>,
    bar: RefCell<BarItem>,
    icon: RefCell<IconData>,
}
impl TrayItemView {
    fn new(tray: &Rc<SystemTrayView>, identity: u64, id: String) -> Rc<Self> {
        let mut bar = BarItem::default();
        bar.set_insets(HIGHLIGHT_GAP / 2., HIGHLIGHT_GAP / 2.);
        bar.set_glyph_width(ICON_SIZE);
        Rc::new(Self {
            tray: Rc::downgrade(tray),
            identity,
            id,
            geometry: Default::default(),
            visible: Cell::new(true),
            bar: RefCell::new(bar),
            icon: Default::default(),
        })
    }
    pub fn item_id(&self) -> &str {
        &self.id
    }
    pub fn name(&self) -> String {
        format!("tray:{}", self.id)
    }
    pub fn geometry(&self) -> RectF {
        self.geometry.get()
    }
    pub fn visible(&self) -> bool {
        self.visible.get()
    }
    pub fn is_plate_shown(&self) -> bool {
        self.bar.borrow().is_plate_shown()
    }
    pub fn plate_rect(&self, scale: f64) -> RectF {
        self.bar.borrow().plate_rect(scale)
    }
    pub fn icon_rect(&self) -> RectF {
        self.bar.borrow().centred(SizeF {
            width: ICON_SIZE,
            height: ICON_SIZE,
        })
    }
    pub fn is_pressed(&self) -> bool {
        self.bar.borrow().is_pressed()
    }
    pub fn icon_hidden(&self) -> bool {
        self.icon.borrow().hidden
    }
    pub fn monochrome(&self) -> bool {
        self.icon.borrow().monochrome
    }
    pub fn icon_name(&self) -> String {
        self.icon.borrow().name.clone()
    }
    pub fn icon_file(&self) -> String {
        self.icon.borrow().file.clone()
    }
    pub fn probed_key(&self) -> String {
        self.icon.borrow().probed.clone()
    }
    /// Theme icon is drawn by the Toolkit host; source shows no duplicate
    /// theme child when using file/pixmap data or while dragging.
    pub fn theme_icon_visible(&self) -> bool {
        let icon = self.icon.borrow();
        !icon.hidden && !icon.name.is_empty()
    }
    pub fn theme_icon_color(&self) -> Option<Color> {
        self.monochrome()
            .then(|| self.tray.upgrade().map(|tray| tray.host.text_color()))
            .flatten()
    }
    pub fn image(&self) -> Image {
        let icon = self.icon.borrow();
        if icon.hidden {
            Image::default()
        } else if icon.monochrome && !icon.tinted.is_null() {
            icon.tinted.clone()
        } else {
            icon.image.clone()
        }
    }
    pub fn set_icon(self: &Rc<Self>, name: &str, pixmaps: &[Rc<Bitmap<'static>>], fallback: &str) {
        let Some(tray) = self.tray.upgrade() else {
            return;
        };
        let (theme_name, file, pictures) = if name.starts_with('/') {
            (String::new(), name.to_string(), vec![])
        } else if !name.is_empty() {
            (name.to_string(), String::new(), vec![])
        } else if !pixmaps.is_empty() {
            (String::new(), String::new(), pixmaps.to_vec())
        } else if fallback.starts_with('/') {
            (String::new(), fallback.to_string(), vec![])
        } else {
            (
                (if fallback.is_empty() {
                    "application-x-desktop"
                } else {
                    fallback
                })
                .to_string(),
                String::new(),
                vec![],
            )
        };
        {
            let mut icon = self.icon.borrow_mut();
            if theme_name == icon.name && file == icon.file && pictures == icon.pixmaps {
                return;
            }
            icon.probe.take(); // suppress stale result from a replaced file/icon
            icon.name = theme_name.clone();
            icon.file = file.clone();
            icon.pixmaps = pictures;
            icon.image = Image::default();
            icon.tinted = Image::default();
            icon.probed.clear();
            if !icon.pixmaps.is_empty() {
                icon.monochrome = is_monochrome_bitmap(&pick_pixmap(&icon.pixmaps, 32));
                drop(icon);
                self.update_pixmap_image();
                return;
            }
        }
        let (key, path) = if !theme_name.is_empty() {
            (
                format!("name:{theme_name}"),
                tray.host.resolve_theme_icon(&theme_name, 32, 1.),
            )
        } else {
            (format!("file:{file}"), Some(PathBuf::from(&file)))
        };
        let file = (!file.is_empty()).then(|| PathBuf::from(file));
        let weak = Rc::downgrade(self);
        self.icon.borrow_mut().probe = Some(run_on_file_thread(
            &tray.ev,
            move || {
                let mono = is_monochrome_bitmap(&decode_icon(path, 32));
                let decoded_file = decode_icon(file, 64);
                (mono, decoded_file)
            },
            move |(mono, bitmap)| {
                let Some(item) = weak.upgrade().filter(|item| item.visible()) else {
                    return;
                };
                {
                    let mut icon = item.icon.borrow_mut();
                    icon.probed = key;
                    if !bitmap.is_null() {
                        icon.pixmaps = vec![Rc::new(bitmap)];
                    }
                    icon.monochrome = mono;
                }
                item.update_pixmap_image();
            },
        ));
        tray.changed.emit(());
    }
    fn update_look(&self) {
        let Some(tray) = self.tray.upgrade() else {
            return;
        };
        let color = tray.host.text_color();
        let mut icon = self.icon.borrow_mut();
        if icon.monochrome && icon.tinted_color != color && !icon.image.is_null() {
            icon.tinted_color = color;
            let mut tinted = Image::new(icon.image.width(), icon.image.height());
            for y in 0..icon.image.height() {
                for x in 0..icon.image.width() {
                    let alpha = icon.image.pixel(x, y).a;
                    tinted.set_pixel(
                        x,
                        y,
                        color.with_alpha(f64::from(alpha) / 255. * f64::from(color.a) / 255.),
                    );
                }
            }
            icon.tinted = tinted;
        }
    }
    fn update_pixmap_image(&self) {
        let Some(tray) = self.tray.upgrade() else {
            return;
        };
        let scale = actual_scale(tray.host.scale());
        {
            let mut icon = self.icon.borrow_mut();
            // Bitmap::to_image already implements source unpremultiplication.
            icon.image = pick_pixmap(&icon.pixmaps, icon_side(scale)).to_image();
            icon.tinted_color = Color::default();
            icon.tinted = Image::default();
        }
        self.update_look();
        tray.changed.emit(());
    }
    fn set_geometry(&self, rect: RectF) {
        self.geometry.set(rect);
        self.bar.borrow_mut().set_size(SizeF {
            width: rect.width,
            height: rect.height,
        });
        if let Some(tray) = self.tray.upgrade() {
            let side = icon_side(actual_scale(tray.host.scale()));
            let needs = {
                let icon = self.icon.borrow();
                !icon.pixmaps.is_empty() && icon.image.width() as i32 != side
            };
            if needs {
                self.update_pixmap_image();
            }
        }
    }
    fn set_icon_hidden(&self, hidden: bool) {
        self.icon.borrow_mut().hidden = hidden;
        if let Some(tray) = self.tray.upgrade() {
            tray.changed.emit(());
        }
    }
    pub fn drag_image(&self, scale: f64) -> Bitmap<'static> {
        let Some(tray) = self.tray.upgrade() else {
            return Bitmap::default();
        };
        let scale = actual_scale(scale);
        let side = icon_side(scale);
        let icon = self.icon.borrow();
        let image = if icon.monochrome && !icon.tinted.is_null() {
            &icon.tinted
        } else {
            &icon.image
        };
        if !image.is_null() {
            return Bitmap::from_image(image).scaled(side, side, true);
        }
        let mut bitmap = decode_icon(
            (!icon.name.is_empty())
                .then(|| tray.host.resolve_theme_icon(&icon.name, 16, scale))
                .flatten(),
            side,
        );
        if !bitmap.is_null() && icon.monochrome {
            let color = tray.host.text_color();
            for y in 0..bitmap.height() {
                for x in 0..bitmap.width() {
                    let alpha = u32::from(bitmap.alpha(x, y));
                    let channel = |value: u8| (u32::from(value) * alpha + 127) / 255;
                    bitmap.set_pixel(
                        x,
                        y,
                        alpha << 24
                            | channel(color.r) << 16
                            | channel(color.g) << 8
                            | channel(color.b),
                    );
                }
            }
        }
        bitmap
    }
    pub fn pointer_press(&self, event: PointerEvent) {
        self.bar.borrow_mut().pointer_press(event, false);
    }
    pub fn pointer_move(self: &Rc<Self>, event: PointerEvent) {
        let should_drag = {
            let bar = self.bar.borrow();
            let from = bar.press_position();
            bar.is_pressed()
                && event.button == BTN_LEFT
                && ((event.position.x - from.x).abs() > DRAG_THRESHOLD
                    || (event.position.y - from.y).abs() > DRAG_THRESHOLD)
        };
        if should_drag && let Some(tray) = self.tray.upgrade() {
            tray.start_item_drag(self);
        }
    }
    pub fn pointer_release(self: &Rc<Self>, event: PointerEvent) {
        let action = self.bar.borrow_mut().pointer_release(event);
        if let Some(PointerAction::Clicked(event)) = action
            && let Some(tray) = self.tray.upgrade()
        {
            tray.item_clicked(self, event);
        }
    }
    /// Native shell host maps Toolkit HoldToDrag to start_item_drag; the
    /// pointer release is cancelled at the source when drag takes ownership.
    pub fn hold_to_drag(self: &Rc<Self>) {
        if let Some(tray) = self.tray.upgrade() {
            tray.start_item_drag(self);
        }
    }
    pub fn can_drop(&self, mime_types: &[&str]) -> bool {
        mime_types.contains(&TRAY_ITEM_MIME)
            && self
                .tray
                .upgrade()
                .is_some_and(|tray| !tray.dragged_item().is_empty())
    }
    pub fn drag_enter(self: &Rc<Self>) {
        if let Some(tray) = self.tray.upgrade() {
            tray.drag_entered(self);
        }
    }
    pub fn drag_update(&self) -> u32 {
        MOVE_ACTION
    }
    pub fn drop_action(&self) -> u32 {
        MOVE_ACTION
    }
}

struct TrayPopup {
    item: Rc<TrayItemView>,
    model: Weak<DBusMenu>,
    popup: Rc<MenuPopup>,
    _closed: Subscription,
}
pub struct SystemTrayView {
    this: Weak<Self>,
    ev: Rc<EventLoop>,
    model: Rc<SystemTrayModel>,
    host: Rc<dyn SystemTrayHost>,
    items: RefCell<Vec<Rc<TrayItemView>>>,
    next_identity: Cell<u64>,
    geometry: Cell<RectF>,
    menu_wait: Rc<Timer>,
    menu_loaded: RefCell<Option<Subscription>>,
    menu_item: RefCell<Option<Rc<TrayItemView>>>,
    popup: RefCell<Option<TrayPopup>>,
    menu_generation: Cell<u64>,
    dragged: RefCell<String>,
    move_animation: RefCell<Animation>,
    moves: RefCell<BTreeMap<u64, (f64, f64)>>,
    move_progress: Cell<f64>,
    animate_moves: Cell<bool>,
    subscriptions: RefCell<Vec<Subscription>>,
    pub count_changed: Signal<()>,
    pub changed: Signal<()>,
}
impl SystemTrayView {
    pub fn new(
        ev: &Rc<EventLoop>,
        model: Rc<SystemTrayModel>,
        host: Rc<dyn SystemTrayHost>,
    ) -> Rc<Self> {
        let mut animation = Animation::new();
        animation.duration = MOVE_DURATION;
        animation.easing = Easing::InOutQuad;
        let tray = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            ev: ev.clone(),
            model,
            host,
            items: Default::default(),
            next_identity: Cell::new(1),
            geometry: Default::default(),
            menu_wait: Timer::new(ev),
            menu_loaded: Default::default(),
            menu_item: Default::default(),
            popup: Default::default(),
            menu_generation: Cell::new(0),
            dragged: Default::default(),
            move_animation: RefCell::new(animation),
            moves: Default::default(),
            move_progress: Cell::new(1.),
            animate_moves: Cell::new(false),
            subscriptions: Default::default(),
            count_changed: Default::default(),
            changed: Default::default(),
        });
        tray.menu_wait.set_single_shot(true);
        for signal in [
            &tray.model.signals.rows_inserted,
            &tray.model.signals.rows_removed,
            &tray.model.signals.data_changed,
        ] {
            let weak = Rc::downgrade(&tray);
            tray.subscriptions
                .borrow_mut()
                .push(signal.connect(move |_| {
                    if let Some(tray) = weak.upgrade() {
                        tray.rebuild();
                    }
                }));
        }
        let weak = Rc::downgrade(&tray);
        tray.subscriptions
            .borrow_mut()
            .push(tray.model.signals.row_moved.connect(move |_| {
                if let Some(tray) = weak.upgrade() {
                    tray.animate_moves.set(true);
                    tray.rebuild();
                }
            }));
        let weak = Rc::downgrade(&tray);
        tray.subscriptions
            .borrow_mut()
            .push(tray.model.signals.model_reset.connect(move |_| {
                if let Some(tray) = weak.upgrade() {
                    tray.rebuild();
                }
            }));
        tray.rebuild();
        tray
    }
    pub fn count(&self) -> usize {
        self.items.borrow().len()
    }
    pub fn item(&self, row: i32) -> Option<Rc<TrayItemView>> {
        self.items.borrow().get(usize::try_from(row).ok()?).cloned()
    }
    pub fn preferred_width(&self) -> f64 {
        ITEM_WIDTH * self.count() as f64
    }
    pub fn geometry(&self) -> RectF {
        self.geometry.get()
    }
    pub fn dragged_item(&self) -> String {
        self.dragged.borrow().clone()
    }
    pub fn clips_children(&self) -> bool {
        true
    }
    fn is_item(&self, item: &Rc<TrayItemView>) -> bool {
        self.items.borrow().iter().any(|i| Rc::ptr_eq(i, item))
    }
    fn rebuild(self: &Rc<Self>) {
        let mut old = self.items.take();
        let mut items = Vec::new();
        let mut sources = Vec::new();
        for row in 0..self.model.count() {
            let Some(source) = self.model.at(row).filter(|source| !source.is_passive()) else {
                continue;
            };
            let item =
                if let Some(index) = old.iter().position(|item| item.item_id() == source.id()) {
                    old.remove(index)
                } else {
                    let identity = self.next_identity.get();
                    self.next_identity.set(
                        identity
                            .checked_add(1)
                            .expect("tray item identity exhaustion"),
                    );
                    TrayItemView::new(self, identity, source.id().into())
                };
            items.push(item);
            sources.push(source);
        }
        self.items.replace(items.clone());
        for gone in old {
            let popup = self
                .popup
                .borrow()
                .as_ref()
                .filter(|p| Rc::ptr_eq(&p.item, &gone))
                .map(|p| p.popup.clone());
            if let Some(popup) = popup {
                popup.detach(); // exporter is already gone, do not send closed
                self.close_menu();
                self.popup.take();
            }
            if self
                .menu_item
                .borrow()
                .as_ref()
                .is_some_and(|item| Rc::ptr_eq(item, &gone))
            {
                self.close_menu();
            }
            gone.visible.set(false);
            self.ev.post(move |_| drop(gone)); // source retires the child next turn
        }
        // An item may replace its exported menu without removing the row.
        // Retain the view identity, but never call the retired exporter.
        let retired_popup = self.popup.borrow().as_ref().and_then(|p| {
            self.model
                .find(p.item.item_id())
                .and_then(|source| source.menu())
                .filter(|current| {
                    p.model
                        .upgrade()
                        .is_some_and(|before| Rc::ptr_eq(&before, current))
                })
                .is_none()
                .then(|| p.popup.clone())
        });
        if let Some(popup) = retired_popup {
            popup.detach();
            self.close_menu();
            self.popup.take();
        }
        for (view, source) in items.iter().zip(sources) {
            view.set_icon(
                &source.icon_name(),
                &source.pixmaps(),
                &source.application_icon(),
            );
            view.update_look();
        }
        self.changed.emit(());
        self.count_changed.emit(()); // source fires after every rebuild
    }
    fn slot_x(&self, row: usize) -> f64 {
        self.geometry.get().width - ITEM_WIDTH * (row + 1) as f64
    }
    /// Host supplies tray geometry in window coordinates; item rects are tray-local.
    pub fn layout(&self, geometry: RectF) {
        self.geometry.set(geometry);
        let items = self.items.borrow().clone();
        if self.animate_moves.get() && self.host.has_window() {
            self.animate_moves.set(false);
            let mut moves = self.moves.borrow_mut();
            moves.clear();
            for (row, item) in items.iter().enumerate() {
                let target = self.slot_x(row);
                let rect = item.geometry();
                let from = if rect.width > 0. { rect.x } else { target };
                if from != target {
                    moves.insert(item.identity, (from, target));
                }
            }
            if !moves.is_empty() {
                self.move_progress.set(0.);
                self.move_animation.borrow_mut().start();
            }
        }
        for (row, item) in items.iter().enumerate() {
            let x = self.moves.borrow().get(&item.identity).map_or_else(
                || self.slot_x(row),
                |(from, to)| from + (to - from) * self.move_progress.get(),
            );
            item.set_geometry(RectF {
                x,
                y: 0.,
                width: ITEM_WIDTH,
                height: geometry.height,
            });
        }
    }
    /// Existing Toolkit animation supplies source easing and end-state. Host
    /// calls this on native frame ticks while animation_running() is true.
    pub fn animation_tick(&self, time_ns: u64) {
        let (progress, running) = {
            let mut animation = self.move_animation.borrow_mut();
            (animation.tick(time_ns), animation.is_running())
        };
        if let Some(progress) = progress {
            self.move_progress.set(progress);
            if !running {
                self.moves.borrow_mut().clear();
            }
            self.layout(self.geometry.get());
            self.changed.emit(());
        }
    }
    pub fn animation_running(&self) -> bool {
        self.move_animation.borrow().is_running()
    }
    pub fn bar_changed(&self) {
        for view in self.items.borrow().iter() {
            view.update_look();
        }
        self.changed.emit(());
    }
    pub fn start_item_drag(&self, item: &Rc<TrayItemView>) {
        if !self.dragged.borrow().is_empty() || !self.is_item(item) {
            return;
        }
        let scale = actual_scale(self.host.scale());
        let id = item.item_id().to_string();
        let weak = self.this.clone();
        let finish_id = id.clone();
        let source = TrayDragSource {
            mime_type: TRAY_ITEM_MIME,
            data: id.clone(),
            actions: MOVE_ACTION,
            icon: item.drag_image(scale),
            icon_scale: scale,
            hot_spot: PointF {
                x: ICON_SIZE / 2.,
                y: ICON_SIZE / 2.,
            },
            on_finished: Box::new(move |_| {
                if let Some(tray) = weak.upgrade() {
                    tray.finish_drag(&finish_id);
                }
            }),
        };
        self.dragged.replace(id.clone());
        item.set_icon_hidden(true);
        item.bar.borrow_mut().cancel_press();
        if !self.host.start_drag(item, source) {
            self.finish_drag(&id);
            item.set_icon_hidden(false);
        }
    }
    fn finish_drag(&self, id: &str) {
        self.dragged.borrow_mut().clear();
        let items = self.items.borrow().clone();
        for item in items {
            if item.item_id() == id {
                item.set_icon_hidden(false);
            }
        }
    }
    pub fn drag_entered(&self, target: &Rc<TrayItemView>) {
        if !self.is_item(target) {
            return;
        }
        let from = self.model.index_of(&self.dragged.borrow());
        let to = self.model.index_of(target.item_id());
        if from >= 0 && to >= 0 && from != to {
            self.model.move_item(from, to);
        }
    }
    fn window_point(&self, item: &TrayItemView, point: PointF) -> PointF {
        let tray = self.geometry.get();
        let rect = item.geometry();
        PointF {
            x: tray.x + rect.x + point.x,
            y: tray.y + rect.y + point.y,
        }
    }
    pub fn item_clicked(&self, item: &Rc<TrayItemView>, event: PointerEvent) {
        if !self.is_item(item) {
            return;
        }
        let p = self.window_point(item, event.position);
        let origin = self.host.origin();
        let x = (p.x + origin.x).round() as i32;
        let y = (p.y + origin.y).round() as i32;
        match event.button {
            BTN_LEFT
                if self
                    .model
                    .find(item.item_id())
                    .is_some_and(|source| source.item_is_menu()) =>
            {
                self.toggle_menu(item, x, y)
            }
            BTN_LEFT => {
                self.host.close_popups();
                self.model.left_button_click(item.item_id(), x, y);
            }
            BTN_MIDDLE => {
                self.host.close_popups();
                self.model.middle_button_click(item.item_id(), x, y);
            }
            BTN_RIGHT => self.toggle_menu(item, x, y),
            _ => (),
        }
    }
    pub fn open_menu(&self) -> Option<Rc<PopupMenu>> {
        self.popup
            .borrow()
            .as_ref()
            .map(|p| p.popup.menu().clone())
            .filter(|p| p.is_open())
    }
    fn clear_menu_item(&self) {
        if let Some(item) = self.menu_item.take() {
            item.bar.borrow_mut().set_context_menu_pressed(false);
        }
        self.changed.emit(());
    }
    pub fn close_menu(&self) {
        self.menu_generation
            .set(self.menu_generation.get().wrapping_add(1));
        self.menu_wait.stop();
        self.menu_loaded.take();
        let popup = self.popup.borrow().as_ref().map(|p| p.popup.clone());
        if let Some(popup) = popup.filter(|p| p.menu().is_open()) {
            let choice = MenuChoice::Imported(popup);
            self.host.close_popup(&choice);
            choice.closed();
        }
        self.clear_menu_item();
    }
    fn toggle_menu(&self, item: &Rc<TrayItemView>, x: i32, y: i32) {
        if self
            .menu_item
            .borrow()
            .as_ref()
            .is_some_and(|i| Rc::ptr_eq(i, item))
            && self.open_menu().is_some()
        {
            self.close_menu();
        } else {
            self.open_context_menu(item, x, y);
        }
    }
    fn current_request(&self, item: &Rc<TrayItemView>, generation: u64) -> bool {
        self.menu_generation.get() == generation
            && self
                .menu_item
                .borrow()
                .as_ref()
                .is_some_and(|i| Rc::ptr_eq(i, item))
            && self.is_item(item)
    }
    fn open_context_menu(&self, item: &Rc<TrayItemView>, x: i32, y: i32) {
        self.host.close_panels();
        self.host.close_app_menus();
        let menu = self.model.context_menu(item.item_id(), x, y);
        self.close_menu();
        let Some(menu) = menu else {
            return;
        };
        let generation = self.menu_generation.get();
        self.menu_item.replace(Some(item.clone()));
        item.bar.borrow_mut().set_context_menu_pressed(true);
        let weak = self.this.clone();
        let item_weak = Rc::downgrade(item);
        let menu_weak = Rc::downgrade(&menu);
        self.menu_loaded
            .replace(Some(menu.signals().menu_updated.connect(move |id| {
                let (Some(tray), Some(item), Some(menu)) =
                    (weak.upgrade(), item_weak.upgrade(), menu_weak.upgrade())
                else {
                    return;
                };
                if id != 0 || !tray.current_request(&item, generation) {
                    return;
                }
                tray.menu_wait.stop();
                let weak = tray.this.clone();
                let item = Rc::downgrade(&item);
                let menu = Rc::downgrade(&menu);
                tray.ev.post(move |_| {
                    if let (Some(tray), Some(item)) = (weak.upgrade(), item.upgrade()) {
                        if let Some(menu) = menu.upgrade() {
                            tray.show_menu(&item, &menu, generation);
                        } else if tray.current_request(&item, generation) {
                            tray.close_menu();
                        }
                    }
                });
            })));
        let weak = self.this.clone();
        let item = Rc::downgrade(item);
        let menu = Rc::downgrade(&menu);
        self.menu_wait.on_timeout(move |_| {
            if let (Some(tray), Some(item)) = (weak.upgrade(), item.upgrade()) {
                if let Some(menu) = menu.upgrade() {
                    tray.show_menu(&item, &menu, generation);
                } else if tray.current_request(&item, generation) {
                    tray.close_menu();
                }
            }
        });
        let _ = self.menu_wait.start_with(MENU_WAIT);
        self.changed.emit(());
    }
    fn show_menu(&self, item: &Rc<TrayItemView>, menu: &Rc<DBusMenu>, generation: u64) {
        if !self.current_request(item, generation) {
            return;
        }
        // The native item may replace its menu while a reply is queued.
        if !self
            .model
            .find(item.item_id())
            .and_then(|s| s.menu())
            .is_some_and(|current| Rc::ptr_eq(&current, menu))
        {
            self.close_menu();
            return;
        }
        self.menu_wait.stop();
        self.menu_loaded.take();
        if self.open_menu().is_some() {
            return;
        }
        let popup = MenuPopup::new(menu.clone(), 0, self.host.shortcut_text());
        popup.set_prepared();
        popup.set_icon_theme(self.host.icon_theme());
        let weak = self.this.clone();
        let popup_weak = Rc::downgrade(&popup);
        let closed = popup.closed().connect(move |_| {
            if let (Some(tray), Some(popup)) = (weak.upgrade(), popup_weak.upgrade()) {
                let current = tray
                    .popup
                    .borrow()
                    .as_ref()
                    .is_some_and(|p| Rc::ptr_eq(&p.popup, &popup));
                if current {
                    tray.clear_menu_item();
                }
            }
        });
        self.popup.replace(Some(TrayPopup {
            item: item.clone(),
            model: Rc::downgrade(menu),
            popup: popup.clone(),
            _closed: closed,
        }));
        item.bar.borrow_mut().set_context_menu_pressed(true);
        let at = self.window_point(
            item,
            PointF {
                x: item.bar.borrow().left_inset(),
                y: item.geometry().height + MENU_GAP,
            },
        );
        let choice = MenuChoice::Imported(popup);
        choice.opened();
        if !self
            .host
            .popup_at(&choice, at, self.host.available_geometry())
        {
            choice.closed();
            self.clear_menu_item();
        }
        self.changed.emit(());
    }
}
impl Drop for SystemTrayView {
    fn drop(&mut self) {
        self.subscriptions.get_mut().clear();
        self.menu_loaded.get_mut().take();
        self.menu_wait.stop();
        if let Some(p) = self.popup.get_mut().take() {
            p.popup.detach();
            if p.popup.menu().is_open() {
                let menu = MenuChoice::Imported(p.popup);
                self.host.close_popup(&menu);
                menu.closed();
            }
        }
    }
}
