// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source Banner::updateGlass and window role in notification_popups.cpp.
// The actual Toolkit card host supplies its measured close rectangle and frame;
// this only configures the existing native shell surface, not a substitute UI.
use super::{
    notification_controls::close_button_glass,
    notification_popups::{Banner, PAD_X, PAD_Y, RADIUS, WIDTH},
};
use crate::{
    compositor::{fence_watch::SurfaceDispatcher, sub_surface::SurfaceHierarchy},
    render::glass::BackdropItem,
    shell::{shell_data::popup_glass, shell_window_surface::ShellWindowSurface},
    wm::{
        types::{FocusPolicy, WindowRole},
        window_manager::WindowManager,
    },
};
use lawn_toolkit::{
    base::{
        geometry::{Rect, RectF},
        region::Region,
    },
    ui::{geometry::RectF as UiRectF, path::Path},
};
use std::rc::Rc;
pub fn create_window(
    t: &mut SurfaceHierarchy,
    dispatcher: SurfaceDispatcher,
    manager: Rc<WindowManager>,
    token: u64,
) -> Option<ShellWindowSurface> {
    let mut window =
        ShellWindowSurface::new(t, dispatcher, manager, token, WindowRole::Notification)?;
    window.set_focus_policy(t, FocusPolicy::NoFocus);
    Some(window)
}
pub fn update_glass(
    t: &mut SurfaceHierarchy,
    window: &ShellWindowSurface,
    height: i32,
    close: Option<UiRectF>,
    dark: bool,
) {
    let card = RectF::new(
        f64::from(PAD_X),
        f64::from(PAD_Y),
        f64::from(WIDTH),
        f64::from(height),
    );
    let mut items = vec![BackdropItem {
        rect: card,
        radius: RADIUS,
        ..Default::default()
    }];
    let mut input = Region::from(Rect::new(PAD_X, PAD_Y, WIDTH, height));
    if let Some(close) = close {
        items.push(BackdropItem {
            rect: RectF::new(close.x, close.y, close.width, close.height),
            radius: close.height / 2.,
            circular: true,
            glass: Some(close_button_glass(dark)),
            ..Default::default()
        });
        input = input.united(&Region::from(Rect::new(
            close.x.floor() as i32,
            close.y.floor() as i32,
            close.width.ceil() as i32,
            close.height.ceil() as i32,
        )));
    }
    window.set_input_region(t, Some(&input));
    let mut body = Path::new();
    body.add_rounded_rect(
        UiRectF {
            x: f64::from(PAD_X),
            y: f64::from(PAD_Y),
            width: f64::from(WIDTH),
            height: f64::from(height),
        },
        RADIUS,
        RADIUS,
    );
    t.set_body_shape(window.surface(), body);
    let glass = if dark {
        popup_glass(0.17, 0.17, 0.19, 0.6)
    } else {
        popup_glass(1., 1., 1., 0.6)
    };
    window.set_background_blur_items(t, &items, glass, RectF::default());
}
pub fn apply_presentation(
    t: &mut SurfaceHierarchy,
    window: &mut ShellWindowSurface,
    banner: &Banner,
    output: &str,
    close: Option<UiRectF>,
    dark: bool,
) {
    // Input/blur shapes are in window coordinates, including the overhang.
    window.set_output(t, output.into());
    window.set_size(t, banner.window_size());
    window.set_position(t, banner.window_position());
    update_glass(t, window, banner.height(), close, dark);
    if banner.is_shown() {
        window.show(t);
    } else {
        window.hide(t);
    }
}
