// SPDX-License-Identifier: BSD-3-Clause

//! Ordinary public correlation only: immutable display-owner labels already
//! provided by DisplayConfig1. No session/access/role or renderer state.
use super::ProtocolState;
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, backend::GlobalId,
};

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
        wayland_scanner::generate_interfaces!("protocols/lawn-display-instance-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_server_code!("protocols/lawn-display-instance-v1.xml");
}

use protocol::lawn_display_instance_v1 as instance;

struct DisplayInstance {
    instance_id: String,
    seat_id: String,
}

/// Only the actual native desktop runtime calls this with its existing
/// display owner's public labels. Invalid labels leave it unavailable.
pub(crate) fn create_display_instance_global(
    display: &DisplayHandle,
    instance_id: &str,
    seat_id: &str,
) -> Option<GlobalId> {
    // Match the existing consumer's bounded correlation label shape.
    let valid = |label: &str| {
        !label.is_empty() && label.len() <= 512 && !label.chars().any(char::is_control)
    };
    if !valid(instance_id) || !valid(seat_id) {
        return None;
    }
    Some(
        display.create_global::<ProtocolState, instance::LawnDisplayInstanceV1, _>(
            1,
            DisplayInstance {
                instance_id: instance_id.into(),
                seat_id: seat_id.into(),
            },
        ),
    )
}

impl GlobalDispatch<instance::LawnDisplayInstanceV1, DisplayInstance> for ProtocolState {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<instance::LawnDisplayInstanceV1>,
        labels: &DisplayInstance,
        init: &mut DataInit<'_, Self>,
    ) {
        let observation = init.init(resource, ());
        observation.identity(labels.instance_id.clone(), labels.seat_id.clone());
    }
}

impl Dispatch<instance::LawnDisplayInstanceV1, ()> for ProtocolState {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &instance::LawnDisplayInstanceV1,
        _: instance::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        // Destroy is the sole request. This object retains no live state.
    }
}
