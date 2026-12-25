// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source configure, applyGlass, applyModuleGlass, applyKnobGlass against the
// real compositor surface; the retained Toolkit host supplies its frame.
use super::osd::{Osd, RADIUS};
use crate::{
    compositor::{fence_watch::SurfaceDispatcher, sub_surface::SurfaceHierarchy},
    core::look::PanelAppearance,
    render::glass::{BackdropItem, GlassParams},
    shell::{
        glass_presence::{present_backdrop, present_item, present_surface},
        shell_data::popup_glass,
        shell_style::{ShellComponent, component_glass, component_radius, module_glass},
        shell_window_surface::ShellWindowSurface,
    },
    wm::{types::WindowRole, window_manager::WindowManager},
};
use lawn_toolkit::{
    base::geometry::{Rect, RectF},
    ui::path::Path,
};
use std::rc::Rc;
pub fn create_window(
    t: &mut SurfaceHierarchy,
    dispatcher: SurfaceDispatcher,
    manager: Rc<WindowManager>,
    token: u64,
) -> Option<ShellWindowSurface> {
    ShellWindowSurface::new(t, dispatcher, manager, token, WindowRole::Osd)
}
/// The compositor's style and OSD style subscription must refer to the same
/// look; module_rect includes its actual host transform.
pub fn apply_presentation(
    t: &mut SurfaceHierarchy,
    window: &mut ShellWindowSurface,
    osd: &Osd,
    dark: bool,
    module_rect: Option<RectF>,
) {
    window.set_geometry(t, osd.geometry());
    window.set_accepts_input(t, osd.accepts_input());
    t.set_casts_shadow(window.surface(), !osd.hangs_from_bar());
    let style = osd.style();
    let presence = osd.presence();
    let hung = osd.hangs_from_bar();
    let size = osd.size();
    let dark = dark || (hung && style.control_center.appearance == PanelAppearance::Dark);
    let module_radius = style
        .control_center
        .module_radius
        .map(f64::round)
        .unwrap_or_else(|| component_radius(ShellComponent::ControlCenter, 16.));
    let built_in = if hung {
        module_glass(
            if dark {
                popup_glass(0.17, 0.17, 0.19, 0.6)
            } else {
                popup_glass(1., 1., 1., 0.6)
            },
            dark,
        )
    } else if dark {
        popup_glass(0.10, 0.10, 0.11, 0.75)
    } else {
        popup_glass(0.90, 0.90, 0.92, 0.72)
    };
    let material = component_glass(ShellComponent::Osd, built_in, dark);
    let radius = if hung {
        component_radius(ShellComponent::Osd, module_radius).min(f64::from(size.height) / 2.)
    } else {
        component_radius(ShellComponent::Osd, RADIUS)
    };
    t.set_shadow_opacity(window.surface(), presence.shadow_opacity() as f32);
    if osd.separate()
        && let Some(rect) = module_rect
    {
        let actual_radius = if size.height > 0 {
            radius * rect.height() / f64::from(size.height)
        } else {
            radius
        };
        let item = BackdropItem {
            rect,
            radius: actual_radius,
            ..Default::default()
        };
        let mut backdrop = material;
        backdrop.aura_spread = 0.;
        let p = style.osd.presence.unwrap_or_default();
        window.set_background_blur_items(
            t,
            &[present_item(item, material, &p, presence)],
            present_backdrop(backdrop, presence),
            RectF::default(),
        );
    } else {
        let glass = style
            .osd
            .presence
            .as_ref()
            .map_or(material, |p| present_surface(material, radius, p, presence));
        window.set_background_blur(
            t,
            Rect::new(0, 0, size.width, size.height),
            radius.round() as i32,
            glass,
            Path::default(),
        );
    }
    if osd.is_shown() {
        window.show(t);
    } else {
        window.hide(t);
    }
}
pub fn apply_knob_glass(
    t: &mut SurfaceHierarchy,
    window: &ShellWindowSurface,
    items: &[BackdropItem],
    params: GlassParams,
) {
    window.set_content_glass(t, items, params);
}
