// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! Source color_management.cpp: v1 only, with the renderer's actual metadata.
//! This global is opt-in after the host's managed-color probe, never part of
//! unconditional core registration. No ICC, relative-linear or YUV features.
use super::ProtocolState;
use crate::{
    compositor::{
        fence_watch::SurfaceDispatcher,
        sub_surface::{SurfaceHierarchy, SurfaceId},
    },
    render::color_description::{
        ColorDescription, ColorPrimaries, ColorTransfer, common_output_encoding,
    },
};
use lawn_toolkit::base::{
    geometry::Rect,
    signal::{Signal, Subscription},
};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    rc::{Rc, Weak},
};
use wayland_protocols::wp::color_management::v1::server::{
    wp_color_management_output_v1 as output, wp_color_management_surface_feedback_v1 as feedback,
    wp_color_management_surface_v1 as surface, wp_color_manager_v1 as manager,
    wp_image_description_creator_icc_v1 as icc, wp_image_description_creator_params_v1 as params,
    wp_image_description_info_v1 as info, wp_image_description_v1 as image,
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum,
    Weak as WlWeak,
    backend::{ClientId, GlobalId, WeakHandle},
    protocol::wl_surface::WlSurface,
};

pub const COLOR_MANAGER_VERSION: u32 = 1;
#[derive(Clone, Copy)]
struct Primaries {
    wire: manager::Primaries,
    value: ColorPrimaries,
    xy: [i32; 8],
}
const PRIMARIES: [Primaries; 4] = [
    Primaries {
        wire: manager::Primaries::Srgb,
        value: ColorPrimaries::Srgb,
        xy: [
            640000, 330000, 300000, 600000, 150000, 60000, 312700, 329000,
        ],
    },
    Primaries {
        wire: manager::Primaries::Bt2020,
        value: ColorPrimaries::Bt2020,
        xy: [
            708000, 292000, 170000, 797000, 131000, 46000, 312700, 329000,
        ],
    },
    Primaries {
        wire: manager::Primaries::DisplayP3,
        value: ColorPrimaries::DisplayP3,
        xy: [
            680000, 320000, 265000, 690000, 150000, 60000, 312700, 329000,
        ],
    },
    Primaries {
        wire: manager::Primaries::DciP3,
        value: ColorPrimaries::DciP3,
        xy: [
            680000, 320000, 265000, 690000, 150000, 60000, 314000, 351000,
        ],
    },
];
#[derive(Clone, Copy)]
struct Transfer {
    wire: manager::TransferFunction,
    value: ColorTransfer,
    minimum: u32,
    maximum: u32,
    reference: u32,
}
const TRANSFERS: [Transfer; 5] = [
    Transfer {
        wire: manager::TransferFunction::Srgb,
        value: ColorTransfer::Srgb,
        minimum: 2000,
        maximum: 80,
        reference: 80,
    },
    Transfer {
        wire: manager::TransferFunction::St2084Pq,
        value: ColorTransfer::Pq,
        minimum: 50,
        maximum: 10000,
        reference: 203,
    },
    Transfer {
        wire: manager::TransferFunction::Hlg,
        value: ColorTransfer::Hlg,
        minimum: 50,
        maximum: 1000,
        reference: 203,
    },
    Transfer {
        wire: manager::TransferFunction::Bt1886,
        value: ColorTransfer::Bt1886,
        minimum: 100,
        maximum: 100,
        reference: 100,
    },
    Transfer {
        wire: manager::TransferFunction::Gamma22,
        value: ColorTransfer::Gamma22,
        minimum: 2000,
        maximum: 80,
        reference: 80,
    },
];

// Plain encodings have permanent small IDs; metadata-bearing records occupy
// storage only while referenced (including a live feedback recommendation).
#[derive(Default)]
struct Records {
    entries: BTreeMap<[u32; 6], Weak<Record>>,
    ids: BTreeSet<u32>,
    serial: u32,
}
thread_local! { static RECORDS: RefCell<Records> = RefCell::default(); }
struct Record {
    key: [u32; 6],
    id: u32,
}
impl Drop for Record {
    fn drop(&mut self) {
        let _ = RECORDS.try_with(|records| {
            let mut records = records.borrow_mut();
            records.entries.remove(&self.key);
            records.ids.remove(&self.id);
        });
    }
}
fn record_for(c: ColorDescription) -> Rc<Record> {
    let key = [
        c.primaries as u32,
        c.transfer as u32,
        c.max_cll,
        c.max_fall,
        c.mastering_max,
        c.reference_white,
    ];
    RECORDS.with(|records| {
        let mut records = records.borrow_mut();
        if let Some(record) = records.entries.get(&key).and_then(Weak::upgrade) {
            return record;
        }
        let id = if key[2..].iter().any(|n| *n != 0) {
            loop {
                records.serial = records.serial.max(256);
                let id = records.serial;
                records.serial = records.serial.wrapping_add(1);
                if !records.ids.contains(&id) {
                    break id;
                }
            }
        } else {
            1 + 32 * key[0] + key[1]
        };
        let record = Rc::new(Record { key, id });
        records.entries.insert(key, Rc::downgrade(&record));
        records.ids.insert(id);
        record
    })
}

pub(super) struct Description {
    color: ColorDescription,
    record: Option<Rc<Record>>,
    information: bool,
}
fn send_description(
    state: &mut ProtocolState,
    init: &mut DataInit<'_, ProtocolState>,
    id: New<image::WpImageDescriptionV1>,
    color: Option<ColorDescription>,
    information: bool,
    cause: image::Cause,
) {
    let r = init.init(id, ());
    let record = color.map(record_for);
    if let Some(record) = &record {
        r.ready(record.id);
    } else {
        r.failed(
            cause,
            if cause == image::Cause::NoOutput {
                "output is no longer available"
            } else {
                "image description is not supported"
            }
            .into(),
        );
    }
    state.color_descriptions.insert(
        r.id(),
        Description {
            color: color.unwrap_or_default(),
            record,
            information,
        },
    );
}
fn implementation_error(client: &Client, display: &DisplayHandle, message: &str) {
    client.kill(
        display,
        wayland_backend::protocol::ProtocolError {
            code: 3,
            object_id: 1,
            object_interface: "wl_display".into(),
            message: message.into(),
        },
    );
}

/// Independent of a wl_output binding and of the delayed global removal.
#[derive(Default)]
pub(super) struct ColorOutputState {
    pub description: Cell<ColorDescription>,
    pub active: Cell<bool>,
    pub changed: Signal<()>,
}
pub(super) struct ColorOutput {
    output: Option<Rc<ColorOutputState>>,
    _changed: Subscription,
}

fn visible_surface_bounds(tree: &SurfaceHierarchy, id: SurfaceId) -> Option<Rect> {
    tree.surface(id)?;
    Some(
        tree.surface_node(id)
            .and_then(|node| {
                node.with(|n| {
                    if n.is_effectively_visible() {
                        n.absolute_geometry()
                    } else {
                        Rect::default()
                    }
                })
            })
            .unwrap_or_default(),
    )
}
/// Actual logical scene bounds, not client-scaled wl_output coordinates.
/// If unmapped (or offscreen), use the common color of all active outputs.
pub fn preferred_output_color(
    outputs: &[(Rect, ColorDescription)],
    bounds: Rect,
) -> ColorDescription {
    let mut common = None;
    let mut best = ColorDescription::default();
    let mut best_area = 0_i64;
    for &(output, color) in outputs {
        common = Some(common.map_or(color, |c| common_output_encoding(c, color)));
        let overlap = bounds.intersected(output);
        if overlap.is_empty() {
            continue;
        }
        let area = i64::from(overlap.width()) * i64::from(overlap.height());
        if area > best_area {
            best = color;
            best_area = area;
        } else if area == best_area {
            best = common_output_encoding(best, color);
        }
    }
    if best_area > 0 {
        best
    } else {
        common.unwrap_or_default()
    }
}

pub(super) struct Feedback {
    surface: SurfaceId,
    dispatcher: SurfaceDispatcher,
    resource: WlWeak<feedback::WpColorManagementSurfaceFeedbackV1>,
    bounds: Cell<Rect>,
    preferred: Cell<ColorDescription>,
    record: RefCell<Rc<Record>>,
}
impl Feedback {
    fn new(
        surface: SurfaceId,
        dispatcher: SurfaceDispatcher,
        resource: &feedback::WpColorManagementSurfaceFeedbackV1,
        outputs: &[(Rect, ColorDescription)],
    ) -> Option<Rc<Self>> {
        let bounds = dispatcher.read(|tree| visible_surface_bounds(tree, surface))?;
        let preferred = preferred_output_color(outputs, bounds);
        Some(Rc::new(Self {
            surface,
            dispatcher,
            resource: resource.downgrade(),
            bounds: bounds.into(),
            preferred: preferred.into(),
            record: RefCell::new(record_for(preferred)),
        }))
    }
    pub(super) fn notify(
        self: &Rc<Self>,
        outputs: &[(Rect, ColorDescription)],
        geometry_only: bool,
    ) {
        match self
            .dispatcher
            .try_read(|tree| visible_surface_bounds(tree, self.surface))
        {
            Ok(Some(bounds)) => self.update(outputs, bounds, geometry_only),
            Ok(None) => {}
            Err(_) => {
                let weak = Rc::downgrade(self);
                let outputs = outputs.to_vec();
                self.dispatcher.mutate_when_idle(move |tree| {
                    if let Some(this) = weak.upgrade() {
                        if let Some(bounds) = visible_surface_bounds(tree, this.surface) {
                            this.update(&outputs, bounds, geometry_only);
                        }
                    }
                });
            }
        }
    }
    fn update(&self, outputs: &[(Rect, ColorDescription)], bounds: Rect, geometry_only: bool) {
        if geometry_only && self.bounds.get() == bounds {
            return;
        }
        self.bounds.set(bounds);
        let preferred = preferred_output_color(outputs, bounds);
        if self.preferred.replace(preferred) != preferred {
            let record = record_for(preferred);
            if let Ok(resource) = self.resource.upgrade() {
                resource.preferred_changed(record.id);
            }
            self.record.replace(record);
        }
    }
}

#[derive(Default)]
pub(super) struct Params {
    primaries: Option<ColorPrimaries>,
    transfer: Option<ColorTransfer>,
    max_cll: Option<u32>,
    max_fall: Option<u32>,
}

pub fn color_management_protocol_available() -> bool {
    true
} // pinned 1.41+ v1 XML
pub fn create_color_manager_global(display: &DisplayHandle, windows_scrgb: bool) -> GlobalId {
    display.create_global::<ProtocolState, manager::WpColorManagerV1, _>(
        COLOR_MANAGER_VERSION,
        windows_scrgb,
    )
}
/// Source ProtocolGlobals::registerColorManagement: once-only explicit
/// registration. Host must first verify experimental HDR + renderer support.
/// Existing clients retain bound protocol objects on withdrawal, as in C++.
#[derive(Default)]
pub struct ColorManagementGlobal {
    global: Option<(WeakHandle, GlobalId)>,
}
impl ColorManagementGlobal {
    pub fn register(&mut self, display: &DisplayHandle, windows_scrgb: bool) -> bool {
        if self.global.is_none() {
            self.global = Some((
                display.backend_handle().downgrade(),
                create_color_manager_global(display, windows_scrgb),
            ));
        }
        self.global.is_some()
    }
    pub fn shutdown(&mut self) {
        if let Some((handle, global)) = self.global.take() {
            if let Some(handle) = handle.upgrade() {
                DisplayHandle::from(handle).remove_global::<ProtocolState>(global);
            }
        }
    }
}
impl Drop for ColorManagementGlobal {
    fn drop(&mut self) {
        self.shutdown();
    }
}
impl GlobalDispatch<manager::WpColorManagerV1, bool> for ProtocolState {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        new: New<manager::WpColorManagerV1>,
        windows_scrgb: &bool,
        init: &mut DataInit<'_, Self>,
    ) {
        let r = init.init(new, *windows_scrgb);
        r.supported_intent(manager::RenderIntent::Perceptual);
        r.supported_feature(manager::Feature::Parametric);
        if *windows_scrgb {
            r.supported_feature(manager::Feature::WindowsScrgb);
        }
        for t in TRANSFERS {
            r.supported_tf_named(t.wire);
        }
        for p in PRIMARIES {
            r.supported_primaries_named(p.wire);
        }
        r.done();
    }
}
fn live_surface(state: &ProtocolState, client: &Client, wire: &WlSurface) -> Option<SurfaceId> {
    state
        .surface_resources
        .surface_from_resource(wire)
        .filter(|id| {
            wire.client().is_some_and(|c| c.id() == client.id())
                && state.surfaces.read(|tree| tree.surface(*id).is_some())
        })
}
impl Dispatch<manager::WpColorManagerV1, bool> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        r: &manager::WpColorManagerV1,
        request: manager::Request,
        windows_scrgb: &bool,
        display: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            manager::Request::Destroy => {}
            manager::Request::GetOutput { id, output } => {
                let native = init.init(id, ());
                let output = state.outputs.color_output_from_resource(&output);
                let changed = output
                    .as_ref()
                    .filter(|o| o.active.get())
                    .map(|o| {
                        let weak = native.downgrade();
                        o.changed.connect(move |_| {
                            if let Ok(r) = weak.upgrade() {
                                r.image_description_changed();
                            }
                        })
                    })
                    .unwrap_or_default();
                state.color_outputs.insert(
                    native.id(),
                    ColorOutput {
                        output,
                        _changed: changed,
                    },
                );
            }
            manager::Request::GetSurface { id, surface } => {
                let native = init.init(id, ());
                let Some(id) = live_surface(state, client, &surface) else {
                    implementation_error(client, display, "no live wl_surface");
                    return;
                };
                if state.mutate_surfaces(|tree| {
                    let Some(surface) = tree.surface_mut(id) else {
                        return false;
                    };
                    if surface.has_color_management() {
                        return false;
                    }
                    surface.set_has_color_management(true);
                    true
                }) != Some(true)
                {
                    r.post_error(
                        manager::Error::SurfaceExists,
                        "surface already has a color management object",
                    );
                    return;
                }
                state.color_surfaces.insert(native.id(), id);
            }
            manager::Request::GetSurfaceFeedback { id, surface } => {
                let native = init.init(id, ());
                let Some(id) = live_surface(state, client, &surface) else {
                    implementation_error(client, display, "no live wl_surface");
                    return;
                };
                if let Some(binding) = Feedback::new(
                    id,
                    state.surfaces.clone(),
                    &native,
                    &state.outputs.active_color_outputs(),
                ) {
                    state.outputs.add_color_feedback(native.id(), &binding);
                    state.color_feedback.insert(native.id(), binding);
                }
            }
            manager::Request::CreateIccCreator { obj } => {
                let _ = init.init(obj, ());
                r.post_error(
                    manager::Error::UnsupportedFeature,
                    "only parametric color descriptions are supported",
                );
            }
            manager::Request::CreateParametricCreator { obj } => {
                let native = init.init(obj, ());
                state.color_params.insert(native.id(), Params::default());
            }
            manager::Request::CreateWindowsScrgb { image_description } => {
                if !*windows_scrgb {
                    let _ = init.init(image_description, ());
                    r.post_error(
                        manager::Error::UnsupportedFeature,
                        "only parametric color descriptions are supported",
                    );
                    return;
                }
                send_description(
                    state,
                    init,
                    image_description,
                    Some(ColorDescription {
                        transfer: ColorTransfer::Scrgb,
                        ..Default::default()
                    }),
                    false,
                    image::Cause::Unsupported,
                );
            }
            _ => {}
        }
    }
}
impl Dispatch<output::WpColorManagementOutputV1, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        r: &output::WpColorManagementOutputV1,
        request: output::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let output::Request::GetImageDescription { image_description } = request {
            let color = state
                .color_outputs
                .get(&r.id())
                .and_then(|o| o.output.as_ref())
                .filter(|o| o.active.get())
                .map(|o| o.description.get());
            send_description(
                state,
                init,
                image_description,
                color,
                color.is_some(),
                image::Cause::NoOutput,
            );
        }
    }
    fn destroyed(state: &mut Self, _: ClientId, r: &output::WpColorManagementOutputV1, _: &()) {
        state.color_outputs.remove(&r.id());
    }
}
impl Dispatch<surface::WpColorManagementSurfaceV1, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        r: &surface::WpColorManagementSurfaceV1,
        request: surface::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if matches!(request, surface::Request::Destroy) {
            return;
        }
        let Some(id) = state
            .color_surfaces
            .get(&r.id())
            .copied()
            .filter(|id| state.surfaces.read(|tree| tree.surface(*id).is_some()))
        else {
            r.post_error(
                surface::Error::Inert,
                "associated wl_surface has been destroyed",
            );
            return;
        };
        let color = match request {
            surface::Request::SetImageDescription {
                image_description,
                render_intent,
            } => {
                if render_intent != WEnum::Value(manager::RenderIntent::Perceptual) {
                    r.post_error(
                        surface::Error::RenderIntent,
                        "rendering intent is not supported",
                    );
                    return;
                }
                let Some(description) = state
                    .color_descriptions
                    .get(&image_description.id())
                    .filter(|d| d.record.is_some())
                else {
                    r.post_error(
                        surface::Error::ImageDescription,
                        "image description is not ready",
                    );
                    return;
                };
                description.color
            }
            surface::Request::UnsetImageDescription => ColorDescription::default(),
            _ => return,
        };
        state.mutate_surfaces(|tree| {
            if let Some(surface) = tree.surface_mut(id) {
                surface.set_color_description(color);
            }
        });
    }
    fn destroyed(state: &mut Self, _: ClientId, r: &surface::WpColorManagementSurfaceV1, _: &()) {
        if let Some(id) = state.color_surfaces.remove(&r.id()) {
            state.surfaces.mutate_when_idle(move |tree| {
                if let Some(surface) = tree.surface_mut(id) {
                    surface.set_color_description(ColorDescription::default());
                    surface.set_has_color_management(false);
                }
            });
        }
    }
}
impl Dispatch<feedback::WpColorManagementSurfaceFeedbackV1, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        r: &feedback::WpColorManagementSurfaceFeedbackV1,
        request: feedback::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let id = match request {
            feedback::Request::GetPreferred { image_description }
            | feedback::Request::GetPreferredParametric { image_description } => image_description,
            _ => return,
        };
        let Some(binding) = state.color_feedback.get(&r.id()).filter(|b| {
            state
                .surfaces
                .read(|tree| tree.surface(b.surface).is_some())
        }) else {
            let _ = init.init(id, ());
            r.post_error(
                feedback::Error::Inert,
                "associated wl_surface has been destroyed",
            );
            return;
        };
        send_description(
            state,
            init,
            id,
            Some(binding.preferred.get()),
            true,
            image::Cause::Unsupported,
        );
    }
    fn destroyed(
        state: &mut Self,
        _: ClientId,
        r: &feedback::WpColorManagementSurfaceFeedbackV1,
        _: &(),
    ) {
        state.outputs.remove_color_feedback(&r.id());
        state.color_feedback.remove(&r.id());
    }
}
fn already_set(r: &params::WpImageDescriptionCreatorParamsV1) {
    r.post_error(params::Error::AlreadySet, "property was already set");
}
impl Dispatch<params::WpImageDescriptionCreatorParamsV1, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        r: &params::WpImageDescriptionCreatorParamsV1,
        request: params::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let Some(params) = state.color_params.get_mut(&r.id()) else {
            return;
        };
        match request {
            params::Request::SetTfNamed { tf } => {
                if params.transfer.is_some() {
                    already_set(r);
                } else if let Some(t) = TRANSFERS.iter().find(|t| WEnum::Value(t.wire) == tf) {
                    params.transfer = Some(t.value);
                } else {
                    r.post_error(
                        params::Error::InvalidTf,
                        "transfer function is not supported",
                    );
                }
            }
            params::Request::SetPrimariesNamed { primaries } => {
                if params.primaries.is_some() {
                    already_set(r);
                } else if let Some(p) = PRIMARIES.iter().find(|p| WEnum::Value(p.wire) == primaries)
                {
                    params.primaries = Some(p.value);
                } else {
                    r.post_error(
                        params::Error::InvalidPrimariesNamed,
                        "named primaries are not supported",
                    );
                }
            }
            params::Request::SetMaxCll { max_cll } => {
                if params.max_cll.is_some() {
                    already_set(r);
                } else {
                    params.max_cll = Some(max_cll);
                }
            }
            params::Request::SetMaxFall { max_fall } => {
                if params.max_fall.is_some() {
                    already_set(r);
                } else {
                    params.max_fall = Some(max_fall);
                }
            }
            params::Request::Create { image_description } => {
                let (Some(primaries), Some(transfer)) = (params.primaries, params.transfer) else {
                    let _ = init.init(image_description, ());
                    r.post_error(
                        params::Error::IncompleteSet,
                        "named primaries and transfer function are both required",
                    );
                    return;
                };
                let maximum = TRANSFERS
                    .iter()
                    .find(|t| t.value == transfer)
                    .unwrap()
                    .maximum;
                let valid = |n: Option<u32>| n.is_none_or(|n| n > 0 && n <= maximum);
                if !valid(params.max_cll)
                    || !valid(params.max_fall)
                    || params
                        .max_cll
                        .zip(params.max_fall)
                        .is_some_and(|(cll, fall)| fall > cll)
                {
                    let _ = init.init(image_description, ());
                    r.post_error(
                        params::Error::InvalidLuminance,
                        "invalid content light levels for the coding range",
                    );
                    return;
                }
                let color = if (params.max_cll.is_some() || params.max_fall.is_some())
                    && !matches!(transfer, ColorTransfer::Pq | ColorTransfer::Hlg)
                {
                    None
                } else {
                    Some(ColorDescription {
                        primaries,
                        transfer,
                        max_cll: params.max_cll.unwrap_or(0),
                        max_fall: params.max_fall.unwrap_or(0),
                        ..Default::default()
                    })
                };
                send_description(
                    state,
                    init,
                    image_description,
                    color,
                    false,
                    image::Cause::Unsupported,
                );
            }
            _ => r.post_error(
                params::Error::UnsupportedFeature,
                "only named primaries and transfer functions are supported",
            ),
        }
    }
    fn destroyed(
        state: &mut Self,
        _: ClientId,
        r: &params::WpImageDescriptionCreatorParamsV1,
        _: &(),
    ) {
        state.color_params.remove(&r.id());
    }
}
impl Dispatch<image::WpImageDescriptionV1, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        client: &Client,
        r: &image::WpImageDescriptionV1,
        request: image::Request,
        _: &(),
        display: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let image::Request::GetInformation { information } = request {
            let info = init.init(information, ());
            let Some(d) = state
                .color_descriptions
                .get(&r.id())
                .filter(|d| d.record.is_some())
            else {
                r.post_error(image::Error::NotReady, "image description was not created");
                return;
            };
            if !d.information {
                r.post_error(
                    image::Error::NoInformation,
                    "client-created image descriptions do not support get_information",
                );
                return;
            }
            let (Some(p), Some(t)) = (
                PRIMARIES.iter().find(|p| p.value == d.color.primaries),
                TRANSFERS.iter().find(|t| t.value == d.color.transfer),
            ) else {
                implementation_error(client, display, "unrepresentable output color description");
                return;
            };
            let [rx, ry, gx, gy, bx, by, wx, wy] = p.xy;
            info.primaries(rx, ry, gx, gy, bx, by, wx, wy);
            info.primaries_named(p.wire);
            info.tf_named(t.wire);
            info.luminances(
                t.minimum,
                t.maximum,
                if d.color.reference_white != 0 {
                    d.color.reference_white
                } else {
                    t.reference
                },
            );
            info.target_primaries(rx, ry, gx, gy, bx, by, wx, wy);
            info.target_luminance(
                t.minimum,
                if d.color.mastering_max != 0 {
                    d.color.mastering_max
                } else {
                    t.maximum
                },
            );
            if d.color.max_cll != 0 {
                info.target_max_cll(d.color.max_cll);
            }
            if d.color.max_fall != 0 {
                info.target_max_fall(d.color.max_fall);
            }
            // A destructor event on the freshly initialized object cannot
            // run inside its creation callback on the pinned Rust backend:
            // wayland-backend installs the new child's data on return. Send
            // all fields now; emit done before the next transport flush.
            let weak = info.downgrade();
            if let Some(server) = state.server() {
                server.after_dispatch(move || {
                    if let Ok(info) = weak.upgrade() {
                        info.done();
                    }
                });
            } else {
                implementation_error(client, display, "color information requires a live server");
            }
        }
    }
    fn destroyed(state: &mut Self, _: ClientId, r: &image::WpImageDescriptionV1, _: &()) {
        state.color_descriptions.remove(&r.id());
    }
}
impl Dispatch<info::WpImageDescriptionInfoV1, ()> for ProtocolState {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &info::WpImageDescriptionInfoV1,
        _: info::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
}
impl Dispatch<icc::WpImageDescriptionCreatorIccV1, ()> for ProtocolState {
    fn request(
        _: &mut Self,
        _: &Client,
        r: &icc::WpImageDescriptionCreatorIccV1,
        request: icc::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let icc::Request::Create { image_description } = request {
            let _ = init.init(image_description, ());
        }
        r.post_error(
            icc::Error::IncompleteSet,
            "ICC color descriptions are not supported",
        );
    }
}
