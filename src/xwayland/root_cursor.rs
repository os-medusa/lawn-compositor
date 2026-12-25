// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Port of src/xwayland/root_cursor.cpp.
use crate::{
    cursor::theme::{self, Frame},
    input::cursor_shape::CursorShape,
};
use lawn_toolkit::base::geometry::round_to_int;
use std::io;
use x11rb::{
    connection::{Connection, RequestConnection},
    protocol::{
        render::{self, CreatePictureAux, PictType, Pictformat},
        xproto::{ChangeWindowAttributesAux, ConnectionExt as _, CreateGCAux, ImageFormat, Window},
    },
    xcb_ffi::XCBConnection,
};

pub(crate) fn find_cursor_format(c: &XCBConnection) -> Pictformat {
    if c.extension_information(render::X11_EXTENSION_NAME)
        .ok()
        .flatten()
        .is_none()
    {
        return 0;
    }
    render::query_pict_formats(c)
        .ok()
        .and_then(|q| q.reply().ok())
        .and_then(|r| {
            r.formats.into_iter().find(|f| {
                let d = f.direct;
                f.type_ == PictType::DIRECT
                    && f.depth == 32
                    && [d.red_shift, d.green_shift, d.blue_shift, d.alpha_shift] == [16, 8, 0, 24]
                    && [d.red_mask, d.green_mask, d.blue_mask, d.alpha_mask] == [255; 4]
            })
        })
        .map_or(0, |f| f.id)
}
pub fn update_root_cursor(
    c: &XCBConnection,
    root: Window,
    format: Pictformat,
    size: i32,
    scale: f64,
    requested: &str,
) -> io::Result<()> {
    if format == 0 {
        return Ok(());
    }
    let loaded = theme::load(
        CursorShape::Default,
        round_to_int(f64::from(size) * scale),
        requested,
    );
    let Some(frame) = loaded.frames.first() else {
        return Ok(());
    };
    upload(c, root, format, frame)
}
fn upload(c: &XCBConnection, root: Window, format: Pictformat, frame: &Frame) -> io::Result<()> {
    let image = &frame.image;
    let w = image.width();
    let h = image.height();
    if image.is_null() || w <= 0 || h <= 0 || w > 256 || h > 256 {
        return Ok(());
    }
    let row = w as usize * 4;
    let limit = usize::from(c.setup().maximum_request_length) * 4;
    const PUT_IMAGE_HEADER: usize = 24;
    if limit < row + PUT_IMAGE_HEADER {
        return Ok(());
    }
    let rows = (limit - PUT_IMAGE_HEADER) / row;
    let mut pixels = Vec::with_capacity(row * h as usize);
    for y in 0..h {
        let line = image
            .scan_line(y)
            .and_then(|v| v.get(..row))
            .ok_or_else(|| io::Error::other("invalid bitmap row"))?;
        pixels.extend_from_slice(line);
    }
    let id = || c.generate_id().map_err(io::Error::other);
    let (pixmap, gc, picture, arrow) = (id()?, id()?, id()?, id()?);
    c.create_pixmap(32, pixmap, root, w as u16, h as u16)
        .map_err(io::Error::other)?;
    c.create_gc(gc, pixmap, &CreateGCAux::default())
        .map_err(io::Error::other)?;
    for y in (0..h as usize).step_by(rows) {
        let n = rows.min(h as usize - y);
        c.put_image(
            ImageFormat::Z_PIXMAP,
            pixmap,
            gc,
            w as u16,
            n as u16,
            0,
            y as i16,
            0,
            32,
            &pixels[y * row..(y + n) * row],
        )
        .map_err(io::Error::other)?;
    }
    render::create_picture(c, picture, pixmap, format, &CreatePictureAux::default())
        .map_err(io::Error::other)?;
    render::create_cursor(
        c,
        arrow,
        picture,
        frame.hotspot.x as u16,
        frame.hotspot.y as u16,
    )
    .map_err(io::Error::other)?;
    c.change_window_attributes(root, &ChangeWindowAttributesAux::new().cursor(arrow))
        .map_err(io::Error::other)?;
    c.free_cursor(arrow).map_err(io::Error::other)?;
    render::free_picture(c, picture).map_err(io::Error::other)?;
    c.free_gc(gc).map_err(io::Error::other)?;
    c.free_pixmap(pixmap).map_err(io::Error::other)?;
    c.flush().map_err(io::Error::other)
}
