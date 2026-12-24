// Copyright 2019 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/components/exo/wayland/wp_presentation.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Actual native v1 presentation feedback on the same Surface presentation
//! participants used by DRM and scene, not another frame clock.
use super::ProtocolState;
use wayland_protocols::wp::presentation_time::server::{wp_presentation, wp_presentation_feedback};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, backend::GlobalId,
};

pub const WP_PRESENTATION_VERSION: u32 = 1;
pub fn create_presentation_global(display: &DisplayHandle) -> GlobalId {
    display.create_global::<ProtocolState, wp_presentation::WpPresentation, _>(
        WP_PRESENTATION_VERSION,
        (),
    )
}
impl GlobalDispatch<wp_presentation::WpPresentation, ()> for ProtocolState {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<wp_presentation::WpPresentation>,
        _: &(),
        init: &mut DataInit<'_, Self>,
    ) {
        let manager = init.init(resource, ());
        manager.clock_id(libc::CLOCK_MONOTONIC as u32);
    }
}
impl Dispatch<wp_presentation::WpPresentation, ()> for ProtocolState {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &wp_presentation::WpPresentation,
        request: wp_presentation::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let wp_presentation::Request::Feedback { surface, callback } = request {
            let feedback = init.init(callback, ());
            let Some(id) = state.surface_resources.surface_from_resource(&surface) else {
                feedback.discarded();
                return;
            };
            let weak = feedback.downgrade();
            let outputs = state.outputs.clone();
            let registered = state
                .mutate_surfaces(|tree| {
                    let Some(surface) = tree.surface_mut(id) else {
                        return false;
                    };
                    surface.request_presentation_callback(move |result| {
                        let Ok(feedback) = weak.upgrade() else {
                            return;
                        };
                        if !result.valid() {
                            feedback.discarded();
                            return;
                        }
                        if let (Some(client), Some(output)) =
                            (feedback.client(), result.output.as_ref())
                        {
                            outputs.for_each_output_binding(&client.id(), output, |resource| {
                                feedback.sync_output(&resource)
                            });
                        }
                        feedback.presented(
                            (result.seconds >> 32) as u32,
                            result.seconds as u32,
                            result.nanoseconds,
                            result.refresh,
                            (result.sequence >> 32) as u32,
                            result.sequence as u32,
                            wp_presentation_feedback::Kind::from_bits_truncate(result.flags & 15),
                        );
                    });
                    true
                })
                .unwrap_or(false);
            if !registered {
                feedback.discarded();
            }
        }
    }
}
impl Dispatch<wp_presentation_feedback::WpPresentationFeedback, ()> for ProtocolState {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &wp_presentation_feedback::WpPresentationFeedback,
        _: wp_presentation_feedback::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
    }
}
