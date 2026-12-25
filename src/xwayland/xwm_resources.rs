// Copyright 2017 The ChromiumOS Authors
// Copyright 2021 The ChromiumOS Authors
// Use of this source code is governed by the BSD license in LICENSE.sommelier.
// Upstream: chromiumos/platform2/vm_tools/sommelier/{sommelier,sommelier-window}.cc
// Revision: aa8a57908bdcff297e229679dc3240b1b108f57e
//! Xwm::publishResources and x11CursorSize. Preserve other clients' raw Xrm bytes.
use super::{root_cursor::update_root_cursor, xwm_replies::ReplyPump};
use crate::{cursor::theme, input::cursor_shape::CursorShape};
use lawn_toolkit::base::geometry::round_to_int;
use std::{cell::Cell, io, rc::Rc};
use x11rb::{
    connection::Connection,
    protocol::xproto::{Atom, AtomEnum, ConnectionExt as _, PropMode, Window},
    wrapper::ConnectionExt as _,
};
#[derive(Clone)]
struct Values {
    dpi: i32,
    window_scale: i32,
    theme: String,
    size: i32,
}
pub fn x11_cursor_size(size: i32, scale: f64, requested: &str) -> (i32, String) {
    let pixels = round_to_int(f64::from(size) * scale);
    let cursor = theme::load(CursorShape::Default, pixels, requested);
    (
        cursor.nominal.unwrap_or(pixels),
        cursor.provider.unwrap_or_else(|| requested.to_owned()),
    )
}
impl Values {
    fn new(size: i32, scale: f64, requested: &str) -> Self {
        let (size, theme) = x11_cursor_size(size, scale, requested);
        Self {
            dpi: round_to_int(96. * scale),
            window_scale: (scale.floor() as i32).max(1),
            theme,
            size,
        }
    }
    fn xrm(&self, prior: &[u8]) -> Vec<u8> {
        let mut out = vec![];
        for line in prior.split(|&b| b == b'\n') {
            if line.is_empty()
                || [b"Xft.dpi:".as_slice(), b"Xcursor.theme:", b"Xcursor.size:"]
                    .iter()
                    .any(|p| line.starts_with(p))
            {
                continue;
            }
            out.extend_from_slice(line);
            out.push(b'\n');
        }
        out.extend_from_slice(
            format!(
                "Xft.dpi:\t{}\nXcursor.theme:\t{}\nXcursor.size:\t{}\n",
                self.dpi, self.theme, self.size
            )
            .as_bytes(),
        );
        out
    }
    fn xsettings(&self, serial: u32) -> Vec<u8> {
        fn padded(out: &mut Vec<u8>, s: &[u8]) {
            out.extend_from_slice(s);
            out.resize(out.len() + (4 - s.len() % 4) % 4, 0);
        }
        let mut out = vec![u8::from(cfg!(target_endian = "big")), 0, 0, 0];
        out.extend(serial.to_ne_bytes());
        out.extend(5u32.to_ne_bytes());
        for (name, value) in [
            ("Gdk/UnscaledDPI", Some(self.dpi * 1024 / self.window_scale)),
            ("Gdk/WindowScalingFactor", Some(self.window_scale)),
            ("Gtk/CursorThemeName", None),
            ("Gtk/CursorThemeSize", Some(self.size)),
            ("Xft/DPI", Some(self.dpi * 1024)),
        ] {
            out.extend([u8::from(value.is_none()), 0]);
            out.extend((name.len() as u16).to_ne_bytes());
            padded(&mut out, name.as_bytes());
            out.extend(serial.to_ne_bytes());
            if let Some(v) = value {
                out.extend(v.to_ne_bytes());
            } else {
                out.extend((self.theme.len() as u32).to_ne_bytes());
                padded(&mut out, self.theme.as_bytes());
            }
        }
        out
    }
}
pub struct Resources {
    pub scale: f64,
    pub cursor_size: i32,
    pub cursor_theme: String,
    serial: Cell<u32>,
}
impl Default for Resources {
    fn default() -> Self {
        Self {
            scale: 1.,
            cursor_size: 24,
            cursor_theme: "default".into(),
            serial: Cell::new(0),
        }
    }
}
impl Resources {
    pub fn publish(
        &self,
        pump: &Rc<ReplyPump>,
        root: Window,
        support: Window,
        xsettings: Option<Atom>,
        cursor_format: u32,
        ready: bool,
    ) -> io::Result<()> {
        let values = Values::new(self.cursor_size, self.scale, &self.cursor_theme);
        let c = pump.connection();
        let replace =
            move |c: &x11rb::xcb_ffi::XCBConnection, v: &Values, data: &[u8]| -> io::Result<()> {
                c.change_property8(
                    PropMode::REPLACE,
                    root,
                    AtomEnum::RESOURCE_MANAGER,
                    AtomEnum::STRING,
                    &v.xrm(data),
                )
                .map_err(io::Error::other)?;
                c.flush().map_err(io::Error::other)
            };
        if ready {
            update_root_cursor(
                c,
                root,
                cursor_format,
                self.cursor_size,
                self.scale,
                &self.cursor_theme,
            )?;
            let weak = Rc::downgrade(pump);
            let v = values.clone();
            pump.reply(
                move |c| {
                    c.get_property(
                        false,
                        root,
                        AtomEnum::RESOURCE_MANAGER,
                        AtomEnum::STRING,
                        0,
                        65536,
                    )
                },
                move |r| {
                    if let Some(p) = weak.upgrade() {
                        let data = r
                            .as_ref()
                            .filter(|r| r.type_ == u32::from(AtomEnum::STRING) && r.format == 8)
                            .map_or(&[][..], |r| r.value.as_slice());
                        let _ = replace(p.connection(), &v, data);
                    }
                },
            )
            .map_err(io::Error::other)?;
        } else {
            replace(c, &values, &[])?;
        }
        if let Some(atom) = xsettings {
            let serial = self.serial.get().wrapping_add(1);
            self.serial.set(serial);
            c.change_property8(
                PropMode::REPLACE,
                support,
                atom,
                atom,
                &values.xsettings(serial),
            )
            .map_err(io::Error::other)?;
            c.flush().map_err(io::Error::other)?;
        }
        Ok(())
    }
}
