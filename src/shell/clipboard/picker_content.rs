// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! Opt-in native GPUI content for the existing compositor-owned picker.
//! The source ClipboardPicker owns visibility, seat, history, and paste;
//! this retained view only binds real Toolkit controls to that state.
use super::{
    clipboard_picker::ClipboardPicker,
    clipboard_picker_view::{
        ClearAction, FocusTarget, OverlayLayout, OverlayMeasurements, PickerLayout, PickerRow,
        PickerStyle, PreviewMeasurements, ROW_HEIGHT,
    },
};
use gpui::{prelude::*, *};
use lawn_toolkit::{
    base::signal::Subscription as SourceSubscription,
    ui::{
        bitmap::Bitmap,
        button::{Button, ButtonClicked},
        event::{
            ALT_MODIFIER, CONTROL_MODIFIER, KeyEvent, MouseButton as SourceMouseButton,
            SHIFT_MODIFIER, SUPER_MODIFIER,
        },
        geometry::{PointF, RectF, SizeF},
        image_view::{FillMode, ImageView},
        keys,
        list_view::ListView,
        text_field::TextField,
        text_field_view::{TextFieldEvent, TextFieldView},
        theme::Theme,
    },
};
use std::{
    cell::Cell,
    path::PathBuf,
    rc::{Rc, Weak},
};

fn placed(r: RectF) -> Div {
    div()
        .absolute()
        .left(px(r.x as f32))
        .top(px(r.y as f32))
        .w(px(r.width as f32))
        .h(px(r.height as f32))
}

fn at(origin: RectF, local: RectF) -> RectF {
    RectF {
        x: origin.x + local.x,
        y: origin.y + local.y,
        ..local
    }
}

fn point_f(p: Point<Pixels>) -> PointF {
    PointF {
        x: p.x.into(),
        y: p.y.into(),
    }
}

fn put_bitmap(image: &ImageView, bitmap: Option<&Bitmap<'_>>) {
    let Some(b) = bitmap else {
        image.set_pixels(0, 0, &[], 0, true, 1.);
        return;
    };
    // The source PickerImages cache holds already fitted/decoded images.
    // Toolkit accepts premultiplied ARGB words, regardless of Bitmap format.
    let words: Vec<_> = (0..b.height())
        .flat_map(|y| (0..b.width()).map(move |x| b.pixel(x, y)))
        .collect();
    image.set_pixels(
        b.width() as u32,
        b.height() as u32,
        &words,
        b.width() as usize * 4,
        true,
        1.,
    );
}

/// Only the visual label is shortened for a malformed or extremely multiline
/// persisted index. Never alter the source clipboard body or paste payload.
fn preview_text_budget(text: &str) -> Option<String> {
    const MAX_BYTES: usize = 32_768; // normal index is 8192 UTF-16 units
    const MAX_BREAKS: usize = 128; // visible pane fits far fewer lines
    let mut breaks = 0;
    for (i, c) in text.char_indices() {
        if i + c.len_utf8() > MAX_BYTES
            || (matches!(c, '\n' | '\r') && {
                breaks += 1;
                breaks > MAX_BREAKS
            })
        {
            return Some(format!("{}…", &text[..i]));
        }
    }
    None
}

struct NativePickerRow {
    picker: Weak<ClipboardPicker>,
    source: PickerRow,
    key: String,
    pressed_key: Option<String>,
    thumbnail: ImageView,
    last_thumbnail: Option<Bitmap<'static>>,
    icon: ImageView,
    last_icon: Option<PathBuf>,
    bounds: Rc<Cell<Bounds<Pixels>>>,
}
impl NativePickerRow {
    fn new(picker: Weak<ClipboardPicker>) -> Self {
        let thumbnail = ImageView::new("");
        thumbnail.set_fill_mode(FillMode::Stretch);
        let icon = ImageView::new("");
        icon.set_fill_mode(FillMode::PreserveAspectFit);
        icon.set_source_size(SizeF {
            width: 24.,
            height: 24.,
        });
        Self {
            picker,
            source: PickerRow::default(),
            key: String::new(),
            pressed_key: None,
            thumbnail,
            last_thumbnail: None,
            icon,
            last_icon: None,
            bounds: Rc::default(),
        }
    }
    fn bind(&mut self, row: usize, w: &Window, cx: &App) {
        let Some(picker) = self.picker.upgrade().filter(|p| p.is_open()) else {
            self.key.clear();
            return;
        };
        let key = picker.state.history().model().key_at(row as i32);
        if self.key != key {
            self.pressed_key = None;
        }
        if !self.source.bind(
            &picker.state,
            row as i32,
            Theme::current(cx),
            f64::from(w.scale_factor()),
        ) {
            self.key.clear();
            return;
        }
        self.key = key;
        let bitmap = self
            .source
            .thumbnail
            .as_ref()
            .filter(|_| self.source.thumbnail_visible());
        if bitmap != self.last_thumbnail.as_ref() {
            put_bitmap(&self.thumbnail, bitmap);
            self.last_thumbnail = bitmap.cloned();
        }
        let icon = self
            .source
            .file_icon
            .as_ref()
            .filter(|_| self.source.file_icon_visible());
        if icon != self.last_icon.as_ref() {
            self.icon.set_source(
                icon.map(PathBuf::as_path)
                    .unwrap_or_else(|| std::path::Path::new("")),
            );
            self.last_icon = icon.cloned();
        }
    }
    fn current_picker(&self) -> Option<Rc<ClipboardPicker>> {
        let picker = self.picker.upgrade()?;
        (!self.key.is_empty()
            && picker.is_open()
            && picker.state.history().model().key_at(self.source.row()) == self.key)
            .then_some(picker)
    }
}
impl Render for NativePickerRow {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(_picker) = self.current_picker() else {
            return div().size_full();
        };
        // Exact source list geometry, not a second selection/scroll model.
        let size = w.viewport_size();
        let pane = PickerLayout::arrange(
            size.width.into(),
            size.height.into(),
            PreviewMeasurements::default(),
            SizeF::default(),
        )
        .list;
        let layout = self.source.layout(pane.width, ROW_HEIGHT);
        let style = PickerStyle::for_theme(Theme::current(cx));
        let bounds = self.bounds.clone();
        let mut row = div()
            .id("clipboard-picker-row")
            .relative()
            .size_full()
            .overflow_hidden()
            .rounded(px(style.row_radius as f32))
            .when(self.source.selected, |d| {
                d.bg(Rgba::from(style.row_highlight))
            })
            .child(
                canvas(move |b, _, _| bounds.set(b), |_, _, _, _| {})
                    .absolute()
                    .size_full(),
            )
            .child(
                placed(layout.title)
                    .overflow_hidden()
                    .child(self.source.title.element(w, cx).size_full()),
            )
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, _| {
                if let Some(p) = this
                    .current_picker()
                    .filter(|p| !p.state.is_confirming_clear())
                {
                    this.source.hover_move(&p.state, point_f(e.position));
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    if this
                        .current_picker()
                        .is_some_and(|p| !p.state.is_confirming_clear())
                    {
                        this.source.pointer_press(SourceMouseButton::Left);
                        this.pressed_key = Some(this.key.clone());
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, e: &MouseUpEvent, _, cx| {
                    let pressed = this.pressed_key.take();
                    if pressed.as_ref() == Some(&this.key) {
                        if let Some(p) = this
                            .current_picker()
                            .filter(|p| !p.state.is_confirming_clear())
                        {
                            let b = this.bounds.get();
                            this.source.pointer_release(
                                &p.state,
                                point_f(e.position - b.origin),
                                SizeF {
                                    width: b.size.width.into(),
                                    height: b.size.height.into(),
                                },
                            );
                            cx.stop_propagation();
                        }
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    this.pressed_key = None;
                }),
            );
        if self.source.thumbnail_visible() {
            row = row
                .child(placed(layout.thumbnail).child(self.thumbnail.element("clipboard-thumb")));
        } else if self.source.file_icon_visible() {
            row =
                row.child(placed(layout.file_icon).child(self.icon.element("clipboard-file-icon")));
        }
        // Return a stable Div type irrespective of row visibility.
        div().size_full().child(row)
    }
}

/// Mount this root view into the picker's existing embedded native window.
/// No compositor/window creation, clipboard service, or D-Bus ownership.
pub struct ClipboardPickerContent {
    picker: Weak<ClipboardPicker>,
    field: Entity<TextFieldView>,
    list: Entity<ListView<NativePickerRow>>,
    cancel: Entity<Button>,
    clear: Entity<Button>,
    overlay_focus: FocusHandle,
    preview_image: ImageView,
    last_preview: Option<Bitmap<'static>>,
    dirty: Rc<Cell<bool>>,
    focus_dirty: Rc<Cell<bool>>,
    last_source_scroll: PointF,
    _subscriptions: Vec<Subscription>,
    _source_subscriptions: Vec<SourceSubscription>,
    _refresh: Task<()>,
}

impl ClipboardPickerContent {
    pub fn new(picker: &Rc<ClipboardPicker>, w: &mut Window, cx: &mut Context<Self>) -> Self {
        let weak_picker = Rc::downgrade(picker);
        let source = picker.state.filter_field();
        let mut field = TextField::new(source.text());
        field.frame_visible = source.frame_visible;
        field.text_margins = source.text_margins;
        field.font_size = source.font_size;
        field.placeholder = source.placeholder.clone();
        field.enabled = source.enabled;
        drop(source);
        let field = cx.new(|cx| TextFieldView::new(field, w, cx));
        let create = weak_picker.clone();
        let list = cx.new(|_| {
            let mut list = ListView::new(
                move |_, cx| cx.new(|_| NativePickerRow::new(create.clone())),
                |row, index, w, cx| {
                    row.update(cx, |r, cx| {
                        r.bind(index, w, cx);
                        cx.notify();
                    })
                },
            );
            list.set_row_height(ROW_HEIGHT);
            list.scroll_view.set_elastic(false);
            list.scroll_view.set_scroll_directions(false, true);
            list.scroll_view
                .set_vertical_bar_policy(picker.state.vertical_bar_policy());
            list
        });
        let overlay = picker.state.overlay();
        let cancel = cx.new(|_| Button::new(overlay.cancel.text()));
        let clear = cx.new(|_| Button::new(overlay.clear.text()));
        drop(overlay);
        let overlay_focus = cx.focus_handle();
        let field_sub = cx.subscribe_in(&field, w, |this, field, event: &TextFieldEvent, _, cx| {
            if *event == TextFieldEvent::Changed {
                if let Some(p) = this
                    .picker
                    .upgrade()
                    .filter(|p| p.is_open() && !p.state.is_confirming_clear())
                {
                    let text = field.read(cx).field.text();
                    if p.state.filter() != text {
                        p.state.set_filter(text);
                    }
                }
            }
        });
        let cancel_sub = cx.subscribe_in(&cancel, w, |this, _, _: &ButtonClicked, _, _| {
            if let Some(p) = this.picker.upgrade().filter(|p| p.is_open()) {
                p.state.overlay_action(ClearAction::Cancel);
            }
        });
        let clear_sub = cx.subscribe_in(&clear, w, |this, _, _: &ButtonClicked, _, _| {
            if let Some(p) = this.picker.upgrade().filter(|p| p.is_open()) {
                p.state.overlay_action(ClearAction::Clear);
            }
        });
        // Source worker/model notifications contain no clipboard data. They
        // coalesce on the GPUI foreground dispatcher without borrowing App
        // inside compositor/tree callbacks.
        let (send, recv) = async_channel::bounded(1);
        let dirty = Rc::new(Cell::new(true));
        let focus_dirty = Rc::new(Cell::new(true));
        let list_sub = {
            let send = send.clone();
            let dirty = dirty.clone();
            picker.state.list_reloaded.connect(move |()| {
                dirty.set(true);
                let _ = send.try_send(());
            })
        };
        let layout_sub = {
            let send = send.clone();
            picker.state.layout_changed.connect(move |()| {
                let _ = send.try_send(());
            })
        };
        let filter_sub = {
            let send = send.clone();
            picker.state.filter_changed.connect(move |()| {
                let _ = send.try_send(());
            })
        };
        let focus_sub = {
            let focus_dirty = focus_dirty.clone();
            picker.state.focus_changed.connect(move |_| {
                focus_dirty.set(true);
                let _ = send.try_send(());
            })
        };
        let refresh = cx.spawn(async move |weak, cx| {
            while recv.recv().await.is_ok() {
                if weak.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        let preview_image = ImageView::new("");
        preview_image.set_fill_mode(FillMode::Stretch);
        Self {
            picker: weak_picker,
            field,
            list,
            cancel,
            clear,
            overlay_focus,
            preview_image,
            last_preview: None,
            dirty,
            focus_dirty,
            last_source_scroll: PointF::default(),
            _subscriptions: vec![field_sub, cancel_sub, clear_sub],
            _source_subscriptions: vec![list_sub, layout_sub, filter_sub, focus_sub],
            _refresh: refresh,
        }
    }
    fn key(&mut self, e: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(p) = self.picker.upgrade().filter(|p| p.is_open()) else {
            return;
        };
        let m = e.keystroke.modifiers;
        let modifiers = (if m.shift { SHIFT_MODIFIER } else { 0 })
            | (if m.control { CONTROL_MODIFIER } else { 0 })
            | (if m.alt { ALT_MODIFIER } else { 0 })
            | (if m.platform { SUPER_MODIFIER } else { 0 });
        if p.handle_key(&KeyEvent {
            key: keys::from_name(&e.keystroke.key),
            modifiers,
            repeat: e.is_held,
            ..Default::default()
        }) {
            cx.stop_propagation();
        }
    }
}
impl Render for ClipboardPickerContent {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(p) = self.picker.upgrade().filter(|p| p.is_open()) else {
            if self.last_preview.take().is_some() {
                put_bitmap(&self.preview_image, None);
            }
            self.focus_dirty.set(true);
            return div().size_full();
        };
        let state = &p.state;
        let viewport = w.viewport_size();
        let size = SizeF {
            width: viewport.width.into(),
            height: viewport.height.into(),
        };
        state.set_view_size(size);
        let source = state.filter_field();
        self.field.update(cx, |field, cx| {
            // Keep the actual editor's cursor, undo and IME state when
            // feedback contains the same committed text.
            if field.field.text() != source.text() {
                field.set_text(source.text(), w, cx);
            }
            let f = &mut field.field;
            if f.enabled != source.enabled
                || f.font_size != source.font_size
                || f.placeholder != source.placeholder
            {
                f.enabled = source.enabled;
                f.font_size = source.font_size;
                f.placeholder = source.placeholder.clone();
                cx.notify();
            }
        });
        drop(source);
        if self.focus_dirty.replace(false) {
            let focus = match state.focus_target() {
                FocusTarget::Filter => self.field.read(cx).focus_handle(cx),
                FocusTarget::ClearOverlay => self.overlay_focus.clone(),
            };
            focus.focus(w, cx);
        }
        let source_scroll = state.scroll_position();
        let dirty = self.dirty.replace(false);
        self.list.update(cx, |list, cx| {
            if dirty {
                list.set_row_count(state.history().model().count());
                cx.notify();
            }
            // Native ScrollView remains the actual scroll engine. Source
            // selection/filter reset requests take precedence; otherwise
            // mirror the native position back into the controller.
            if source_scroll != self.last_source_scroll {
                list.scroll_view.set_scroll_position(source_scroll);
                cx.notify();
            } else if !state.is_confirming_clear() {
                state.set_scroll_position(list.scroll_view.scroll_position());
            }
        });
        self.last_source_scroll = state.scroll_position();

        let theme = Theme::current(cx);
        let style = PickerStyle::for_theme(theme);
        let mut preview_label = state.preview_label().clone();
        if let Some(text) = preview_text_budget(preview_label.text()) {
            preview_label.set_text(text);
        }
        let metrics = PreviewMeasurements {
            font_height: preview_label.ascent(w, cx) + preview_label.descent(w, cx),
            line_height: preview_label.size_hint(w, cx).height,
        };
        let layout: PickerLayout = state.layout(metrics);
        let bitmap = state
            .images
            .preview()
            .filter(|_| state.preview_image_visible());
        if self.last_preview != bitmap {
            put_bitmap(&self.preview_image, bitmap.as_ref());
            self.last_preview = bitmap;
        }
        let mut root = div()
            .relative()
            .size_full()
            .overflow_hidden()
            .capture_key_down(cx.listener(Self::key))
            // Source ClipboardPickerView::paint invokes onPainted before
            // its hairlines. This is a real native paint callback, not a
            // second render producer or a guessed frame clock.
            .child(
                canvas(|_, _, _| (), {
                    let picker = self.picker.clone();
                    let dark = theme.dark_mode;
                    move |_, _, _, _| {
                        if let Some(picker) = picker.upgrade() {
                            picker.content_painted(dark);
                        }
                    }
                })
                .absolute()
                .size_full(),
            )
            .child(
                placed(layout.filter)
                    .flex()
                    .items_stretch()
                    .child(self.field.clone()),
            )
            .child(placed(layout.horizontal_hairline).bg(Rgba::from(style.hairline)))
            .child(placed(layout.vertical_hairline).bg(Rgba::from(style.hairline)))
            .child(
                placed(layout.list)
                    .overflow_hidden()
                    .child(self.list.clone()),
            );
        if state.empty_label().is_some() {
            root = root.child(
                placed(layout.empty).child(state.empty_text_label().element(w, cx).size_full()),
            );
        } else {
            if state.preview_text().is_some() {
                preview_label.set_maximum_line_count(layout.maximum_lines);
                root = root.child(
                    placed(at(layout.preview, layout.preview_text_local))
                        .overflow_hidden()
                        .child(preview_label.element(w, cx).size_full()),
                );
            } else if self.last_preview.is_some() {
                root = root.child(
                    placed(at(layout.preview, layout.preview_image_local))
                        .overflow_hidden()
                        .child(self.preview_image.element("clipboard-preview")),
                );
            }
        }
        if state.is_confirming_clear() {
            let overlay = state.overlay();
            for (button, source) in [
                (&self.cancel, &overlay.cancel),
                (&self.clear, &overlay.clear),
            ] {
                button.update(cx, |b, cx| {
                    if b.text() != source.text() {
                        b.set_text(source.text());
                        cx.notify();
                    }
                });
            }
            let g = OverlayLayout::arrange(
                size.width,
                size.height,
                OverlayMeasurements {
                    question: overlay.question.size_hint(w, cx),
                    cancel: self.cancel.read(cx).size_hint(w, cx),
                    clear: self.clear.read(cx).size_hint(w, cx),
                },
            );
            root = root.child(
                placed(layout.overlay)
                    .id("clipboard-clear-overlay")
                    .rounded(px(style.card_radius as f32))
                    .bg(Rgba::from(style.overlay))
                    .occlude()
                    .track_focus(&self.overlay_focus)
                    .child(placed(g.question).child(overlay.question.element(w, cx)))
                    .child(placed(g.cancel).child(self.cancel.clone()))
                    .child(placed(g.clear).child(self.clear.clone())),
            );
        }
        root
    }
}
