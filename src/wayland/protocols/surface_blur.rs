// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::ProtocolState;
use crate::{
    compositor::surface::Surface, render::glass::GlassParams, wayland::server_util::client_rect,
};
use lawn_toolkit::{base::geometry::Rect, ui::path::Path};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, backend::GlobalId,
    protocol::wl_surface::WlSurface,
};

mod path_builder;
pub use path_builder::path_from_array;

pub mod protocol {
    #![allow(
        dead_code,
        non_camel_case_types,
        unused_unsafe,
        unused_variables,
        non_upper_case_globals,
        non_snake_case,
        unused_imports,
        missing_docs,
        clippy::all
    )]
    use wayland_server;
    use wayland_server::protocol::*;
    pub mod __interfaces {
        use wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/cutefish-surface-blur-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_server_code!("protocols/cutefish-surface-blur-v1.xml");
}
use protocol::cutefish_surface_blur_v1 as blur;

fn valid(value: f64, minimum: f64) -> bool {
    value.is_finite() && value >= minimum
}
fn component(value: f64) -> f32 {
    if value.is_finite() {
        value.clamp(0., 1.) as f32
    } else {
        0.
    }
}
fn geometry(x: i32, y: i32, width: i32, height: i32, radius: i32) -> Option<(Rect, i32)> {
    if width <= 0
        || height <= 0
        || radius < 0
        || i64::from(x) + i64::from(width) > i64::from(i32::MAX)
        || i64::from(y) + i64::from(height) > i64::from(i32::MAX)
    {
        return None;
    }
    Some((
        client_rect(x, y, width, height),
        radius.min(width.min(height) / 2),
    ))
}
fn apply(
    state: &mut ProtocolState,
    client: &Client,
    resource: &WlSurface,
    change: impl FnOnce(&mut Surface),
) {
    if let Some(id) = state
        .surface_resources
        .surface_from_resource(resource)
        .filter(|_| resource.client().is_some_and(|c| c.id() == client.id()))
    {
        state.mutate_surfaces(|tree| {
            if let Some(surface) = tree.surface_mut(id) {
                change(surface);
            }
        });
    }
}
fn glass(surface: &mut Surface, edit: impl FnOnce(&mut GlassParams)) {
    let mut glass = *surface.pending_glass();
    edit(&mut glass);
    surface.set_glass(glass);
}

pub fn create_surface_blur_global(display: &DisplayHandle) -> GlobalId {
    display.create_global::<ProtocolState, blur::CutefishSurfaceBlurV1, _>(1, ())
}
impl GlobalDispatch<blur::CutefishSurfaceBlurV1, ()> for ProtocolState {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<blur::CutefishSurfaceBlurV1>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(resource, ());
    }
}
impl Dispatch<blur::CutefishSurfaceBlurV1, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &blur::CutefishSurfaceBlurV1,
        request: blur::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        use blur::Request::*;
        let invalid = |message: &str| resource.post_error(blur::Error::InvalidGeometry, message);
        match request {
            Set {
                surface,
                x,
                y,
                width,
                height,
                radius,
            } => {
                let Some((rect, radius)) = geometry(x, y, width, height, radius) else {
                    invalid("invalid blur rectangle or radius");
                    return;
                };
                apply(state, client, &surface, |actual| {
                    actual.set_background_blur(rect, radius)
                });
            }
            Unset { surface } => apply(state, client, &surface, |actual| {
                actual.set_background_blur(Rect::default(), 0)
            }),
            SetGlass { surface } => apply(state, client, &surface, |actual| {
                glass(actual, |g| g.enabled = true)
            }),
            UnsetGlass { surface } => apply(state, client, &surface, |actual| {
                glass(actual, |g| g.enabled = false)
            }),
            SetGlassMaterial {
                surface,
                blur_sigma,
                bevel,
                depth,
                ior,
                profile,
                displacement,
                chroma,
            } => {
                if ![blur_sigma, bevel, depth, profile, chroma]
                    .into_iter()
                    .all(|v| valid(v, 0.))
                    || !valid(ior, 1.)
                    || !displacement.is_finite()
                {
                    invalid("invalid glass material");
                    return;
                }
                apply(state, client, &surface, |actual| {
                    glass(actual, |g| {
                        g.blur_sigma = blur_sigma as f32;
                        g.bevel = bevel as f32;
                        g.depth = depth as f32;
                        g.ior = ior as f32;
                        g.profile = profile as f32;
                        g.displacement = displacement as f32;
                        g.chroma = chroma as f32;
                    })
                });
            }
            SetGlassLighting {
                surface,
                light_angle,
                specular_intensity,
                shininess,
                sheen,
                ambient_occlusion,
                ambient_occlusion_radius,
            } => {
                if !light_angle.is_finite()
                    || ![
                        specular_intensity,
                        shininess,
                        sheen,
                        ambient_occlusion,
                        ambient_occlusion_radius,
                    ]
                    .into_iter()
                    .all(|v| valid(v, 0.))
                {
                    invalid("invalid glass lighting");
                    return;
                }
                apply(state, client, &surface, |actual| {
                    glass(actual, |g| {
                        g.light_angle = light_angle as f32;
                        g.specular_intensity = specular_intensity as f32;
                        g.shininess = shininess as f32;
                        g.sheen = sheen as f32;
                        g.ambient_occlusion = ambient_occlusion as f32;
                        g.ambient_occlusion_radius = ambient_occlusion_radius as f32;
                    })
                });
            }
            SetGlassTint {
                surface,
                red,
                green,
                blue,
                alpha,
            } => apply(state, client, &surface, |actual| {
                glass(actual, |g| {
                    g.tint_red = component(red);
                    g.tint_green = component(green);
                    g.tint_blue = component(blue);
                    g.tint_alpha = component(alpha);
                })
            }),
            SetShape { surface, path } => {
                let Some(path) = path_from_array(&path) else {
                    invalid("invalid blur shape");
                    return;
                };
                apply(state, client, &surface, |actual| {
                    actual.set_background_blur_shape(path)
                });
            }
            UnsetShape { surface } => apply(state, client, &surface, |actual| {
                actual.set_background_blur_shape(Path::new())
            }),
            SetGlassSaturation {
                surface,
                saturation,
            } => {
                if !valid(saturation, 0.) {
                    invalid("invalid glass saturation");
                    return;
                }
                apply(state, client, &surface, |actual| {
                    glass(actual, |g| g.saturation = saturation as f32)
                });
            }
            SetGlassRim { surface, intensity } => {
                if !valid(intensity, 0.) {
                    invalid("invalid glass rim");
                    return;
                }
                apply(state, client, &surface, |actual| {
                    glass(actual, |g| g.rim = intensity.min(1.) as f32)
                });
            }
            SetOverSubsurfaces {
                surface,
                x,
                y,
                width,
                height,
                radius,
            } => {
                let Some((rect, radius)) = geometry(x, y, width, height, radius) else {
                    invalid("invalid blur rectangle or radius");
                    return;
                };
                apply(state, client, &surface, |actual| {
                    actual.set_subsurface_blur(rect, radius)
                });
            }
            UnsetOverSubsurfaces { surface } => apply(state, client, &surface, |actual| {
                actual.set_subsurface_blur(Rect::default(), 0)
            }),
            SetOverSubsurfacesShape { surface, path } => {
                let Some(path) = path_from_array(&path) else {
                    invalid("invalid blur shape");
                    return;
                };
                apply(state, client, &surface, |actual| {
                    actual.set_subsurface_blur_shape(path)
                });
            }
            UnsetOverSubsurfacesShape { surface } => apply(state, client, &surface, |actual| {
                actual.set_subsurface_blur_shape(Path::new())
            }),
            SetOverSubsurfacesFill {
                surface,
                tint_red,
                tint_green,
                tint_blue,
                tint_alpha,
                mode,
                red,
                green,
                blue,
                alpha,
            } => {
                let mode: u32 = mode.into();
                if mode > blur::BackdropBlend::Luminosity as u32 {
                    invalid("invalid blend mode");
                    return;
                }
                let mut fill = GlassParams {
                    fill_mode: mode as i32,
                    ..GlassParams::default()
                };
                if mode != 0 {
                    let tint = component(tint_alpha);
                    fill.fill_tint = [
                        component(tint_red) * tint,
                        component(tint_green) * tint,
                        component(tint_blue) * tint,
                        tint,
                    ];
                    fill.fill_color = [
                        component(red),
                        component(green),
                        component(blue),
                        component(alpha),
                    ];
                }
                apply(state, client, &surface, |actual| {
                    actual.set_subsurface_blur_fill(fill)
                });
            }
            Destroy => {}
        }
    }
}
