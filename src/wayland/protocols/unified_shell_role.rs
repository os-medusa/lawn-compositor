//! The typed scoped Shell wire schema. There is deliberately no global,
//! resource dispatcher or role-authority implementation in this slice.
//! The completed supervised owner must use the existing layer and service
//! owners before any of these interfaces can be registered.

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
    use crate::wayland::protocols::{
        foreign_toplevel_list::{dock_preview_protocol::*, task_protocol::*},
        global_menu::protocol::*,
        panel_appearance::protocol::*,
        status_host::protocol::*,
    };
    use wayland_protocols::ext::foreign_toplevel_list::v1::server::*;
    use wayland_server;
    use wayland_server::protocol::*;
    pub mod __interfaces {
        use crate::wayland::protocols::{
            foreign_toplevel_list::{
                dock_preview_protocol::__interfaces::*, task_protocol::__interfaces::*,
            },
            global_menu::protocol::__interfaces::*,
            panel_appearance::protocol::__interfaces::*,
            status_host::protocol::__interfaces::*,
        };
        use wayland_protocols::ext::foreign_toplevel_list::v1::server::__interfaces::*;
        use wayland_server::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/lawn-shell-role-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_server_code!("protocols/lawn-shell-role-v1.xml");
}
