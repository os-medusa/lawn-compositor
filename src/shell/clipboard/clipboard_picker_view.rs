// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source shell/clipboard/clipboard_picker_view.{h,cpp}. Native Toolkit edit
// and label/button/list geometry state, exact source pointer/selection/layout
// behavior. The actual embedded Toolkit content host renders these controls.
use super::{
    clipboard_history::ClipboardHistory,
    clipboard_picker_images::{PickerImages, fitted},
    clipboard_store::Kind,
};
use crate::toolkit::compositor_colors::{CompositorColor, provider};
use lawn_toolkit::{
    base::{
        i18n::tr,
        signal::{Signal, Subscription},
    },
    ui::{
        bitmap::Bitmap,
        button::Button,
        color_id::ColorId,
        event::{KeyEvent, MouseButton, SHIFT_MODIFIER},
        geometry::{Color, PointF, RectF, SizeF},
        icon::theme_icon_path,
        image_view::FillMode,
        keys,
        label::{Elide, Label, TextAlignment},
        list_view::ListGeometry,
        scroll_view::{BarPolicy, position_to_show},
        text_field::TextField,
        theme::Theme,
    },
};
use std::{
    cell::{Cell, Ref, RefCell},
    ops::Range,
    path::PathBuf,
    rc::Rc,
};
pub const WIDTH: i32 = 720;
pub const HEIGHT: i32 = 440;
pub const PADDING: f64 = 12.;
pub const CARD_RADIUS: i32 = 18;
pub const ROW_RADIUS: f64 = CARD_RADIUS as f64 - PADDING;
pub const HEADER_HEIGHT: f64 = 40.;
pub const ROW_HEIGHT: f64 = 36.;
pub const ICON_SIZE: f64 = 24.;
pub const PAGE_ROWS: i32 = 6;
fn rect(x: f64, y: f64, width: f64, height: f64) -> RectF {
    RectF {
        x,
        y,
        width,
        height,
    }
}
fn contains(r: RectF, p: PointF) -> bool {
    p.x >= r.x && p.x < r.x + r.width && p.y >= r.y && p.y < r.y + r.height
}
fn size_of(r: RectF) -> SizeF {
    SizeF {
        width: r.width,
        height: r.height,
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PreviewMeasurements {
    /// Actual Toolkit Label ascent + descent (source positive font height).
    pub font_height: f64,
    /// Actual Toolkit Label sizeHint().height.
    pub line_height: f64,
}
impl Default for PreviewMeasurements {
    fn default() -> Self {
        Self {
            font_height: 0.,
            line_height: 0.,
        }
    }
}
#[derive(Clone, Copy, Debug)]
pub struct PickerLayout {
    pub filter: RectF,
    pub list: RectF,
    pub preview: RectF,
    /// Source coordinates within the preview view, not the window.
    pub preview_text_local: RectF,
    pub preview_image_local: RectF,
    pub empty: RectF,
    pub overlay: RectF,
    pub horizontal_hairline: RectF,
    pub vertical_hairline: RectF,
    pub maximum_lines: usize,
}
impl PickerLayout {
    pub fn arrange(width: f64, height: f64, metrics: PreviewMeasurements, bitmap: SizeF) -> Self {
        let body_x = PADDING;
        let body_y = PADDING + HEADER_HEIGHT + 1. + PADDING;
        let body_width = width - 2. * PADDING;
        let body_height = height - body_y - PADDING;
        let list_width = ((body_width - 1.) / 2.).floor() - PADDING;
        let preview_x = list_width + PADDING + 1. + PADDING;
        let preview_width = body_width - preview_x;
        let top_padding = ((ROW_HEIGHT - metrics.font_height) / 2.).round().max(0.);
        let maximum_lines = if metrics.line_height > 0. {
            ((body_height - top_padding) / metrics.line_height)
                .floor()
                .max(1.) as usize
        } else {
            0
        };
        let fit = fitted(
            bitmap,
            SizeF {
                width: preview_width,
                height: body_height,
            },
        );
        Self {
            filter: rect(PADDING, PADDING, width - 2. * PADDING, HEADER_HEIGHT),
            list: rect(body_x, body_y, list_width, body_height),
            preview: rect(body_x + preview_x, body_y, preview_width, body_height),
            preview_text_local: rect(0., top_padding, preview_width, body_height - top_padding),
            preview_image_local: rect((preview_width - fit.width) / 2., 0., fit.width, fit.height),
            empty: rect(body_x, body_y, body_width, body_height),
            overlay: rect(0., 0., width, height),
            horizontal_hairline: rect(PADDING, PADDING + HEADER_HEIGHT, width - 2. * PADDING, 1.),
            vertical_hairline: rect(PADDING + list_width + PADDING, body_y, 1., body_height),
            maximum_lines,
        }
    }
}
#[derive(Clone, Copy, Debug)]
pub struct OverlayMeasurements {
    pub question: SizeF,
    pub cancel: SizeF,
    pub clear: SizeF,
}
#[derive(Clone, Copy, Debug)]
pub struct OverlayLayout {
    pub question: RectF,
    pub cancel: RectF,
    pub clear: RectF,
}
impl OverlayLayout {
    pub fn arrange(width: f64, height: f64, m: OverlayMeasurements) -> Self {
        let row_width = m.cancel.width + 12. + m.clear.width;
        let row_height = m.cancel.height.max(m.clear.height);
        let column_width = m.question.width.max(row_width);
        let column_height = m.question.height + 16. + row_height;
        let left = (width - column_width) / 2.;
        let top = (height - column_height) / 2.;
        let row_left = left + (column_width - row_width) / 2.;
        let row_top = top + m.question.height + 16.;
        Self {
            question: rect(
                left + (column_width - m.question.width) / 2.,
                top,
                m.question.width,
                m.question.height,
            ),
            cancel: rect(row_left, row_top, m.cancel.width, m.cancel.height),
            clear: rect(
                row_left + m.cancel.width + 12.,
                row_top,
                m.clear.width,
                m.clear.height,
            ),
        }
    }
}
pub struct ClearOverlay {
    pub question: Label,
    pub cancel: Button,
    pub clear: Button,
}
impl ClearOverlay {
    fn new() -> Self {
        Self {
            question: Label::new(tr("Clear the clipboard history?")),
            cancel: Button::new(tr("Cancel")),
            clear: Button::new(tr("Clear")),
        }
    }
    fn retranslate(&mut self) {
        self.question.set_text(tr("Clear the clipboard history?"));
        self.cancel.set_text(tr("Cancel"));
        self.clear.set_text(tr("Clear"));
    }
    fn update_font(&mut self, theme: &Theme) {
        self.question.set_font_size(theme.font_size() * 1.2);
        self.question.set_font_family(theme.font_family.clone());
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusTarget {
    Filter,
    ClearOverlay,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClearAction {
    Cancel,
    Clear,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PickerStyle {
    pub overlay: Color,
    pub hairline: Color,
    pub row_highlight: Color,
    pub card_radius: f64,
    pub row_radius: f64,
    pub continuous_corners: bool,
}
impl PickerStyle {
    pub fn for_theme(theme: &Theme) -> Self {
        let colors = provider(theme);
        Self {
            overlay: colors
                .get(CompositorColor::ClipboardSurface)
                .with_alpha(0.92),
            hairline: colors.get(CompositorColor::ClipboardHairline),
            row_highlight: theme.highlight,
            card_radius: f64::from(CARD_RADIUS),
            row_radius: ROW_RADIUS,
            continuous_corners: theme.continuous_corners,
        }
    }
}
#[derive(Clone, Copy, Debug)]
pub struct RowLayout {
    pub thumbnail: RectF,
    pub file_icon: RectF,
    pub title: RectF,
}
impl RowLayout {
    pub fn arrange(width: f64, height: f64, kind: Kind, thumbnail: SizeF) -> Self {
        let size = ICON_SIZE;
        let left = PADDING;
        let content = width - 2. * left;
        let icon_y = (height - size) / 2.;
        let fit = fitted(
            thumbnail,
            SizeF {
                width: size,
                height: size,
            },
        );
        let text_left = if kind == Kind::Text {
            left
        } else {
            left + size + 8.
        };
        Self {
            thumbnail: rect(
                left + (size - fit.width) / 2.,
                icon_y + (size - fit.height) / 2.,
                fit.width,
                fit.height,
            ),
            file_icon: rect(left, icon_y, size, size),
            title: rect(
                text_left,
                0.,
                (content - (text_left - left)).max(0.),
                height,
            ),
        }
    }
}
/// A real retained row's source binding and input state. The Toolkit host owns
/// its row Entity and native row recycling; rebind updates this same state.
pub struct PickerRow {
    pub title: Label,
    pub kind: Kind,
    pub selected: bool,
    pub thumbnail: Option<Bitmap<'static>>,
    pub file_icon: Option<PathBuf>,
    pub thumbnail_fill: FillMode,
    pub file_icon_fill: FillMode,
    pub file_icon_source_size: SizeF,
    row: i32,
    pressed: bool,
    thumbnail_key: String,
}
impl Default for PickerRow {
    fn default() -> Self {
        let mut title = Label::default();
        title.set_vertically_centered(true);
        title.set_elide(Elide::Right);
        title.set_fades_when_disabled(false);
        Self {
            title,
            kind: Kind::Text,
            selected: false,
            thumbnail: None,
            file_icon: None,
            thumbnail_fill: FillMode::Stretch,
            file_icon_fill: FillMode::PreserveAspectFit,
            file_icon_source_size: SizeF {
                width: ICON_SIZE,
                height: ICON_SIZE,
            },
            row: -1,
            pressed: false,
            thumbnail_key: String::new(),
        }
    }
}
impl PickerRow {
    pub fn row(&self) -> i32 {
        self.row
    }
    pub fn thumbnail_visible(&self) -> bool {
        self.kind == Kind::Image
    }
    pub fn file_icon_visible(&self) -> bool {
        self.kind == Kind::Files
    }
    pub fn bind(
        &mut self,
        view: &ClipboardPickerView,
        row: i32,
        theme: &Theme,
        scale: f64,
    ) -> bool {
        self.bind_with_resolver(view, row, theme, scale, theme_icon_path)
    }
    /// Same row binding with a host-provided icon lookup. Useful for hosts
    /// owning an explicit icon theme catalog; tests use only synthetic paths.
    pub fn bind_with_resolver(
        &mut self,
        view: &ClipboardPickerView,
        row: i32,
        theme: &Theme,
        scale: f64,
        resolve: impl Fn(&str, &str, i32, f64) -> Option<PathBuf>,
    ) -> bool {
        let model = view.history.model();
        let Some(entry) = model.entry(row) else {
            return false;
        };
        self.row = row;
        self.selected = row == view.current_index();
        self.kind = entry.kind;
        self.title.set_text(model.title(row));
        self.title.set_color(Some(
            if self.selected {
                ColorId::HighlightedText
            } else {
                ColorId::Text
            }
            .into(),
        ));
        self.title.set_font_size(theme.font_size());
        self.title.set_font_family(theme.font_family.clone());
        if self.kind == Kind::Image {
            let bitmap = view.images.thumbnail(&entry.key);
            let key = if bitmap.is_some() {
                entry.key
            } else {
                String::new()
            };
            if key != self.thumbnail_key {
                self.thumbnail_key = key;
                self.thumbnail = bitmap;
            }
        }
        if self.kind == Kind::Files {
            // The source resolves the 96-size glyph; actual display is 24.
            self.file_icon = resolve(&theme.icon_theme, &model.icon_name(row), 96, scale)
                .or_else(|| resolve(&theme.icon_theme, "text-x-generic", 96, scale));
        }
        true
    }
    pub fn layout(&self, width: f64, height: f64) -> RowLayout {
        let thumbnail = self
            .thumbnail
            .as_ref()
            .map(|b| SizeF {
                width: f64::from(b.width()),
                height: f64::from(b.height()),
            })
            .unwrap_or_default();
        RowLayout::arrange(width, height, self.kind, thumbnail)
    }
    pub fn hover_move(&self, view: &ClipboardPickerView, window_position: PointF) -> bool {
        view.row_hover(self.row, window_position)
    }
    pub fn pointer_press(&mut self, button: MouseButton) {
        self.pressed = button == MouseButton::Left;
    }
    pub fn pointer_release(
        &mut self,
        view: &ClipboardPickerView,
        local_position: PointF,
        size: SizeF,
    ) -> bool {
        let clicked =
            self.pressed && contains(rect(0., 0., size.width, size.height), local_position);
        self.pressed = false;
        if clicked && !view.is_confirming_clear() {
            view.row_clicked(self.row);
            true
        } else {
            false
        }
    }
}

/// The picker-native key interceptor and source view state. This replaces (not
/// duplicates) the earlier PickerState. Real base TextField edit operations
/// and context menu are supplied by the Toolkit; the custom key handler runs
/// first, just like ClipboardFilterField::keyPress.
pub struct ClipboardPickerView {
    pub images: Rc<PickerImages>,
    scale: Cell<f64>,
    theme: RefCell<Theme>,
    history: Rc<ClipboardHistory>,
    current: Cell<i32>,
    filter: RefCell<TextField>,
    confirming: Cell<bool>,
    pointer: Cell<Option<PointF>>,
    focus: Cell<FocusTarget>,
    list: RefCell<ListGeometry>,
    scroll: Cell<PointF>,
    view_size: Cell<SizeF>,
    preview: RefCell<Label>,
    preview_visible: Cell<bool>,
    empty: RefCell<Label>,
    empty_visible: Cell<bool>,
    overlay: RefCell<ClearOverlay>,
    subscriptions: RefCell<Vec<Subscription>>,
    /// Source m_list->reload(), preview/requestLayout and focus signals for
    /// the real embedded host. No virtualized GPUI renderer is invented here.
    pub list_reloaded: Signal<()>,
    pub layout_changed: Signal<()>,
    pub focus_changed: Signal<FocusTarget>,
    pub filter_changed: Signal<()>,
}
impl ClipboardPickerView {
    pub(super) fn new(history: Rc<ClipboardHistory>) -> Rc<Self> {
        let mut filter = TextField::default();
        filter.frame_visible = false;
        filter.text_margins = Some((PADDING as f32, PADDING as f32));
        filter.placeholder = tr("Search Clipboard");
        let mut preview = Label::default();
        preview.set_wrap(true);
        preview.set_elide(Elide::Right);
        preview.set_fades_when_disabled(false);
        let mut empty = Label::default();
        empty.set_text_alignment(TextAlignment::Center);
        empty.set_vertically_centered(true);
        empty.set_fades_when_disabled(false);
        let view = Rc::new(Self {
            images: PickerImages::new(history.event_loop(), history.store()),
            scale: Cell::new(1.),
            theme: RefCell::default(),
            history: history.clone(),
            current: Cell::new(0),
            filter: RefCell::new(filter),
            confirming: Cell::new(false),
            pointer: Cell::new(None),
            focus: Cell::new(FocusTarget::Filter),
            list: RefCell::new(ListGeometry {
                row_height: ROW_HEIGHT,
                ..Default::default()
            }),
            scroll: Cell::default(),
            view_size: Cell::new(SizeF {
                width: f64::from(WIDTH),
                height: f64::from(HEIGHT),
            }),
            preview: RefCell::new(preview),
            preview_visible: Cell::default(),
            empty: RefCell::new(empty),
            empty_visible: Cell::default(),
            overlay: RefCell::new(ClearOverlay::new()),
            subscriptions: RefCell::default(),
            list_reloaded: Signal::default(),
            layout_changed: Signal::default(),
            focus_changed: Signal::default(),
            filter_changed: Signal::default(),
        });
        let weak = Rc::downgrade(&view);
        view.subscriptions
            .borrow_mut()
            .push(history.model().signals.model_reset.connect(move |()| {
                if let Some(v) = weak.upgrade() {
                    v.model_changed();
                }
            }));
        let weak = Rc::downgrade(&view);
        view.subscriptions
            .borrow_mut()
            .push(history.model().signals.data_changed.connect(move |_| {
                if let Some(v) = weak.upgrade() {
                    v.list_reloaded.emit(());
                }
            }));
        let weak = Rc::downgrade(&view);
        view.subscriptions
            .borrow_mut()
            .push(view.images.thumbnail_ready.connect(move |()| {
                if let Some(v) = weak.upgrade() {
                    v.list_reloaded.emit(());
                }
            }));
        let weak = Rc::downgrade(&view);
        view.subscriptions
            .borrow_mut()
            .push(view.images.preview_changed.connect(move |()| {
                if let Some(v) = weak.upgrade() {
                    v.layout_changed.emit(());
                }
            }));
        view.reset_with_theme(&Theme::default());
        view
    }
    pub(super) fn history(&self) -> &Rc<ClipboardHistory> {
        &self.history
    }
    fn geometry(&self) -> PickerLayout {
        let s = self.view_size.get();
        PickerLayout::arrange(
            s.width,
            s.height,
            PreviewMeasurements::default(),
            SizeF::default(),
        )
    }
    pub fn layout(&self, metrics: PreviewMeasurements) -> PickerLayout {
        let bitmap = self
            .images
            .preview()
            .map(|b| SizeF {
                width: f64::from(b.width()),
                height: f64::from(b.height()),
            })
            .unwrap_or_default();
        let s = self.view_size.get();
        let layout = PickerLayout::arrange(s.width, s.height, metrics, bitmap);
        self.preview
            .borrow_mut()
            .set_maximum_line_count(layout.maximum_lines);
        layout
    }
    pub fn set_view_size(&self, size: SizeF) {
        if self.view_size.replace(size) != size {
            self.set_scroll_position(self.scroll_position());
            // Source updatePreview keys by image+scale; geometry-only change
            // fits the existing decoded picture within the new preview pane.
            self.layout_changed.emit(());
        }
    }
    pub fn list_geometry(&self) -> ListGeometry {
        *self.list.borrow()
    }
    pub fn vertical_bar_policy(&self) -> BarPolicy {
        BarPolicy::AlwaysOff
    }
    pub fn list_elastic(&self) -> bool {
        false
    }
    pub fn list_clips_children(&self) -> bool {
        true
    }
    pub fn preview_clips_children(&self) -> bool {
        true
    }
    pub fn preview_wrap_anywhere(&self) -> bool {
        true
    }
    pub fn preview_fill_mode(&self) -> FillMode {
        FillMode::Stretch
    }
    pub fn scroll_position(&self) -> PointF {
        self.scroll.get()
    }
    pub fn set_scroll_position(&self, position: PointF) {
        let viewport = self.geometry().list;
        let height = self.list.borrow().content_height();
        let next = PointF {
            x: 0.,
            y: position.y.clamp(0., (height - viewport.height).max(0.)),
        };
        if self.scroll.replace(next) != next {
            self.list_reloaded.emit(());
        }
    }
    fn scroll_to_row(&self, index: usize) {
        let list = self.geometry().list;
        let row = self.list.borrow().row_rect(index, list.width);
        self.set_scroll_position(position_to_show(self.scroll_position(), size_of(list), row));
    }
    pub fn visible_rows(&self) -> Range<usize> {
        let list = self.geometry().list;
        self.list
            .borrow()
            .visible_rows(self.scroll_position().y, list.height)
    }
    pub fn row_at(&self, window_position: PointF) -> Option<i32> {
        let list = self.geometry().list;
        if !contains(list, window_position) {
            return None;
        }
        let row =
            ((window_position.y - list.y + self.scroll_position().y) / ROW_HEIGHT).floor() as i32;
        (row >= 0 && (row as usize) < self.list.borrow().row_count).then_some(row)
    }
    fn update_preview(&self) {
        let model = self.history.model();
        let entry = model.entry(self.current.get());
        let visible = entry.as_ref().is_some_and(|e| e.kind != Kind::Image);
        self.preview_visible.set(visible);
        self.preview.borrow_mut().set_text(if visible {
            model.detail(self.current.get())
        } else {
            String::new()
        });
        let pane = size_of(self.geometry().preview);
        self.images.update(entry.as_ref(), self.scale.get(), pane);
        self.layout_changed.emit(());
    }
    fn update_empty(&self) {
        let model = self.history.model();
        self.empty_visible.set(model.count() == 0);
        self.empty.borrow_mut().set_text(if model.history_empty() {
            tr("Clipboard Is Empty")
        } else {
            tr("No Results")
        });
    }
    fn model_changed(&self) {
        self.images.model_changed();
        self.list.borrow_mut().row_count = self.history.model().count();
        self.set_scroll_position(self.scroll_position());
        self.update_preview();
        self.update_empty();
        self.list_reloaded.emit(());
    }
    /// Actual embedded-window scale, never inferred from screen DPI.
    pub fn set_scale(&self, scale: f64) {
        if self.scale.replace(scale) != scale {
            self.update_preview();
            // File row icon lookup also keys by the actual output scale.
            // Rebind the existing recycled rows, not the model/history.
            self.list_reloaded.emit(());
        }
    }
    pub fn current_index(&self) -> i32 {
        self.current.get()
    }
    pub fn filter(&self) -> String {
        self.filter.borrow().text().into()
    }
    pub fn filter_field(&self) -> Ref<'_, TextField> {
        self.filter.borrow()
    }
    /// Run a native base TextField edit, including its existing clipboard
    /// menu actions. Release the borrow before filter/model signals (source
    /// onTextChanged). No ambient clipboard read/write occurs here.
    pub fn edit_filter<R>(&self, edit: impl FnOnce(&mut TextField) -> R) -> R {
        let mut field = self.filter.borrow_mut();
        let before = field.text().to_owned();
        let result = edit(&mut field);
        let after = field.text().to_owned();
        drop(field);
        if before != after {
            self.history.model().set_filter_text(&after);
            self.current.set(0);
            self.set_scroll_position(PointF::default());
            self.model_changed();
            self.filter_changed.emit(());
        }
        result
    }
    pub fn set_filter(&self, text: &str) {
        self.edit_filter(|f| {
            f.set_text(text);
        });
    }
    pub fn reset(&self) {
        let theme = self.theme.borrow().clone();
        self.reset_with_theme(&theme);
    }
    pub fn reset_with_theme(&self, theme: &Theme) {
        self.theme.replace(theme.clone());
        self.filter.borrow_mut().font_size = (theme.font_size() * 1.4) as f32;
        {
            let mut preview = self.preview.borrow_mut();
            preview.set_font_size(theme.font_size());
            preview.set_font_family(theme.font_family.clone());
            preview.set_color(Some(ColorId::Text.into()));
            let mut empty = self.empty.borrow_mut();
            empty.set_font_size(theme.font_size() * 1.2);
            empty.set_font_family(theme.font_family.clone());
            empty.set_color(Some(ColorId::DisabledText.into()));
        }
        self.overlay.borrow_mut().update_font(theme);
        self.set_confirming_clear(false);
        self.set_filter("");
        self.history.model().set_filter_text("");
        self.current.set(0);
        self.pointer.set(None);
        self.images.reset_scale();
        self.set_scroll_position(PointF::default());
        self.model_changed();
        self.focus.set(FocusTarget::Filter);
        self.focus_changed.emit(FocusTarget::Filter);
        self.layout_changed.emit(());
    }
    pub fn select(&self, index: i32) {
        let count = self.history.model().count() as i32;
        if count == 0 {
            return;
        }
        let clamped = index.clamp(0, count - 1);
        if self.current.replace(clamped) != clamped {
            self.update_preview();
            self.list_reloaded.emit(());
        }
        self.scroll_to_row(clamped as usize);
    }
    pub fn is_confirming_clear(&self) -> bool {
        self.confirming.get()
    }
    pub fn focus_target(&self) -> FocusTarget {
        self.focus.get()
    }
    pub fn set_confirming_clear(&self, confirming: bool) {
        if self.confirming.replace(confirming) == confirming {
            return;
        }
        self.filter.borrow_mut().enabled = !confirming;
        let target = if confirming {
            FocusTarget::ClearOverlay
        } else {
            FocusTarget::Filter
        };
        self.focus.set(target);
        self.focus_changed.emit(target);
        self.layout_changed.emit(());
    }
    pub fn overlay(&self) -> Ref<'_, ClearOverlay> {
        self.overlay.borrow()
    }
    pub fn overlay_action(&self, action: ClearAction) -> bool {
        if !self.confirming.get() {
            return false;
        }
        match action {
            ClearAction::Cancel => self.set_confirming_clear(false),
            ClearAction::Clear => self.confirm_clear(),
        }
        true
    }
    pub fn confirm_clear(&self) {
        self.history.clear();
        self.set_confirming_clear(false);
    }
    pub fn pointer_moved(&self, position: PointF) -> bool {
        self.pointer
            .replace(Some(position))
            .is_some_and(|p| p != position)
    }
    pub fn row_hover(&self, row: i32, window_position: PointF) -> bool {
        if !self.confirming.get() && self.pointer_moved(window_position) {
            self.select(row);
            true
        } else {
            false
        }
    }
    pub fn row_clicked(&self, row: i32) {
        if !self.confirming.get() {
            self.history.paste(row);
        }
    }
    pub fn preview_label(&self) -> Ref<'_, Label> {
        self.preview.borrow()
    }
    pub fn preview_text(&self) -> Option<String> {
        self.preview_visible
            .get()
            .then(|| self.preview.borrow().text().into())
    }
    pub fn preview_image_visible(&self) -> bool {
        self.history
            .model()
            .entry(self.current.get())
            .is_some_and(|e| e.kind == Kind::Image)
            && self.images.preview().is_some()
    }
    pub fn empty_text_label(&self) -> Ref<'_, Label> {
        self.empty.borrow()
    }
    pub fn empty_label(&self) -> Option<String> {
        self.empty_visible
            .get()
            .then(|| self.empty.borrow().text().into())
    }
    /// Source retranslate preserves text/cursor, scroll, selection, overlay.
    pub fn retranslate(&self) {
        self.filter.borrow_mut().placeholder = tr("Search Clipboard");
        self.overlay.borrow_mut().retranslate();
        self.list_reloaded.emit(());
        self.update_preview();
        self.update_empty();
    }
    pub fn handle_key(&self, event: &KeyEvent, close: impl FnOnce()) -> bool {
        if self.confirming.get() {
            return match event.key {
                keys::ESCAPE => self.overlay_action(ClearAction::Cancel),
                keys::RETURN | keys::KEYPAD_ENTER => self.overlay_action(ClearAction::Clear),
                _ => false,
            };
        }
        let current = self.current.get();
        let count = self.history.model().count() as i32;
        let shift = event.modifiers & SHIFT_MODIFIER != 0;
        match event.key {
            keys::ESCAPE => {
                if self.filter.borrow().text().is_empty() {
                    close();
                } else {
                    self.set_filter("");
                }
            }
            keys::UP => self.select(current - 1),
            keys::DOWN => self.select(current + 1),
            keys::PAGE_UP => self.select(current - PAGE_ROWS),
            keys::PAGE_DOWN => self.select(current + PAGE_ROWS),
            keys::HOME => self.select(0),
            keys::END => self.select(count - 1),
            keys::RETURN | keys::KEYPAD_ENTER => {
                if count > 0 {
                    if shift {
                        self.history.copy(current);
                    } else {
                        self.history.paste(current);
                    }
                }
            }
            keys::DELETE => {
                if shift {
                    if !self.history.model().history_empty() {
                        self.set_confirming_clear(true);
                    }
                } else if count > 0 {
                    self.history.remove(current);
                    self.select(current.min(self.history.model().count() as i32 - 1));
                }
            }
            _ => return false,
        }
        true
    }
}
