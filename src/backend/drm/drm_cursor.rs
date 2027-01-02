// Copyright 2014 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/ozone/platform/drm/gpu/hardware_display_controller.cc
//           (SetCursor, MoveCursor, NextCursorBuffer, DrawCursor)
//           chromium/src/ui/ozone/platform/drm/gpu/drm_dumb_buffer.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a
use super::{drm_device_api::DrmCursorDevice, dumb_buffer::DumbBufferStorage};
use crate::{
    core::logging::{LogLevel, cf_drm},
    render::color_transform::ColorTransform,
};
use lawn_toolkit::base::geometry::{Point, Size};
use std::rc::Rc;

pub struct DrmCursor {
    device: Rc<dyn DrmCursorDevice>,
    crtc_id: u32,
    size: Size,
    buffers: [Box<dyn DumbBufferStorage>; 2],
    front: usize,
    image: Vec<u8>,
    image_size: Size,
    image_stride: usize,
    tint: ColorTransform,
    tint_after_crtc_clear: Option<ColorTransform>,
    hotspot: Point,
    position: Point,
    positioned: bool,
    visible: bool,
    flip_pending: bool,
    upload_deferred: bool,
    move_deferred: bool,
    // The last accepted native plane may still scan its old buffer when a
    // legacy hide ioctl was rejected. Do not replace/move it on guesswork.
    hide_unproved: bool,
    failed: bool,
    fallback_hidden: bool,
    fallback_ready: bool,
}
fn row_bytes(size: Size) -> Option<usize> {
    usize::try_from(size.width).ok()?.checked_mul(4)
}
fn image_bytes(size: Size, stride: usize) -> Option<usize> {
    if size.is_empty() {
        return None;
    }
    let row = row_bytes(size)?;
    if stride < row {
        return None;
    }
    stride
        .checked_mul(usize::try_from(size.height - 1).ok()?)?
        .checked_add(row)
}
fn info(text: &str) {
    cf_drm().log(LogLevel::Info, |log| {
        log.append(text);
    });
}
impl DrmCursor {
    pub fn create(device: Rc<dyn DrmCursorDevice>, crtc_id: u32) -> Option<Self> {
        if crtc_id == 0 {
            return None;
        }
        let size = device.max_cursor_size();
        if size.is_empty() {
            return None;
        }
        let allocate = || -> Option<Box<dyn DumbBufferStorage>> {
            let mut buffer = device.create_cursor_buffer(size)?;
            let info = buffer.info();
            let required = image_bytes(size, info.stride as usize)?;
            let actual = usize::try_from(info.size).ok()?;
            if required > actual || info.handle == 0 {
                return None;
            }
            buffer
                .with_mapping(&mut |mapping| {
                    if mapping.len() != actual {
                        return false;
                    }
                    mapping.fill(0);
                    true
                })
                .then_some(buffer)
        };
        let buffers = (|| Some([allocate()?, allocate()?]))();
        let Some(buffers) = buffers else {
            info("No hardware cursor buffers; the cursor stays composited");
            return None;
        };
        Some(Self {
            device,
            crtc_id,
            size,
            buffers,
            front: 0,
            image: vec![],
            image_size: Size::default(),
            image_stride: 0,
            tint: ColorTransform::default(),
            tint_after_crtc_clear: None,
            hotspot: Point::default(),
            position: Point::default(),
            positioned: false,
            visible: false,
            flip_pending: false,
            upload_deferred: false,
            move_deferred: false,
            hide_unproved: false,
            failed: false,
            fallback_hidden: false,
            fallback_ready: false,
        })
    }
    /// Premultiplied ARGB32 in the original native byte order (BGRA). A
    /// short stride or slice is rejected instead of reading beyond storage.
    pub fn set_image(&mut self, pixels: &[u8], size: Size, stride: i32, hotspot: Point) -> bool {
        if self.failed
            || self.hide_unproved
            || size.is_empty()
            || size.width > self.size.width
            || size.height > self.size.height
        {
            return false;
        }
        let Ok(stride) = usize::try_from(stride) else {
            return false;
        };
        let Some(bytes) = image_bytes(size, stride) else {
            return false;
        };
        let Some(pixels) = pixels.get(..bytes) else {
            return false;
        };
        if self.visible
            && size == self.image_size
            && stride == self.image_stride
            && hotspot == self.hotspot
            && self.image == pixels
        {
            return true;
        }
        self.image.clear();
        self.image.extend_from_slice(pixels);
        self.image_size = size;
        self.image_stride = stride;
        self.hotspot = hotspot;
        if self.visible && self.holds_for_flip() {
            self.upload_deferred = true;
            return true;
        }
        self.upload()
    }
    /// Color changes alone wait for a neutral CRTC. Image and motion keep
    /// their existing ownership and do not depend on device flip quirks.
    pub(super) fn await_neutral_crtc(&mut self) {
        self.tint_after_crtc_clear.get_or_insert(self.tint);
    }
    pub(super) fn observe_neutral_crtc(&mut self, desired: ColorTransform) {
        if let Some(staged) = self.tint_after_crtc_clear.take()
            && staged == desired
        {
            self.set_tint(staged);
        }
    }
    pub fn set_tint(&mut self, tint: ColorTransform) {
        if let Some(staged) = &mut self.tint_after_crtc_clear {
            *staged = tint;
            return;
        }
        if tint == self.tint {
            return;
        }
        self.tint = tint;
        if self.failed || self.hide_unproved || !self.visible || self.image.is_empty() {
            return;
        }
        if self.holds_for_flip() {
            self.upload_deferred = true;
        } else {
            self.upload();
        }
    }
    fn holds_for_flip(&self) -> bool {
        self.flip_pending && self.device.cursor_waits_for_flips()
    }
    fn upload(&mut self) -> bool {
        self.upload_deferred = false;
        let back = if self.visible {
            self.front ^ 1
        } else {
            self.front
        };
        let buffer = &mut self.buffers[back];
        let buffer_info = buffer.info();
        let row = row_bytes(self.image_size).unwrap_or_default();
        let buffer_stride = buffer_info.stride as usize;
        let image = &self.image;
        let image_stride = self.image_stride;
        let tint = self.tint;
        let copied = buffer.with_mapping(&mut |destination| {
            if usize::try_from(buffer_info.size).ok() != Some(destination.len()) {
                return false;
            }
            destination.fill(0);
            for y in 0..self.image_size.height as usize {
                let Some(src) = image.get(y * image_stride..y * image_stride + row) else {
                    return false;
                };
                let Some(dest) = destination.get_mut(y * buffer_stride..y * buffer_stride + row)
                else {
                    return false;
                };
                dest.copy_from_slice(src);
                if tint.is_identity() {
                    continue;
                }
                fn scaled(value: u8, gain: f32) -> u8 {
                    (value as f32 * gain + 0.5).min(255.) as u8
                }
                for pixel in dest.chunks_exact_mut(4) {
                    pixel[0] = scaled(pixel[0], tint.blue);
                    pixel[1] = scaled(pixel[1], tint.green);
                    pixel[2] = scaled(pixel[2], tint.red);
                }
            }
            true
        });
        if !copied {
            return self.reject_upload();
        }
        if !self
            .device
            .set_cursor(self.crtc_id, buffer_info.handle, self.size, self.hotspot)
        {
            info(
                "The driver rejected the hardware cursor; retiring the prior plane before fallback",
            );
            return self.reject_upload();
        }
        self.front = back;
        self.visible = true;
        self.fallback_hidden = false;
        self.fallback_ready = false;
        if self.positioned {
            self.move_deferred = false;
            self.device.move_cursor(self.crtc_id, self.plane_position());
        }
        true
    }
    fn reject_upload(&mut self) -> bool {
        self.failed = true;
        // A rejected replacement need not have removed the last accepted
        // cursor. Use the existing legacy owner to hide it; no new upload
        // or motion occurs on a failed owner. Keep possible display
        // ownership if the hide itself is rejected.
        self.hide();
        false
    }
    fn cleared(&mut self) {
        let was_visible = self.visible;
        let fallback = self.failed || self.hide_unproved;
        self.visible = false;
        self.hide_unproved = false;
        self.upload_deferred = false;
        self.move_deferred = false;
        if was_visible && fallback {
            self.fallback_hidden = true;
            self.fallback_ready = true;
        }
    }
    /// A positively dark or removed display route cannot show the old
    /// cursor. This is not proof from a rejected cursor ioctl. Permanent
    /// upload failure remains latched; ordinary temporary hide failures do
    /// not prohibit a healthy cursor after positive route recovery.
    pub(crate) fn confirm_route_dark(&mut self) {
        self.cleared();
        self.flip_pending = false;
    }
    /// Device disappearance makes the old plane unreachable. Prevent a
    /// late deferred cursor update or destructor from issuing native ioctls.
    pub fn abandon_removed_device(&mut self) {
        self.confirm_route_dark();
    }
    pub fn hide(&mut self) -> bool {
        self.upload_deferred = false;
        self.move_deferred = false;
        if !self.visible {
            return true;
        }
        if !self
            .device
            .set_cursor(self.crtc_id, 0, Size::new(-1, -1), Point::default())
        {
            if !self.hide_unproved {
                info("The driver rejected cursor hide; retaining possible native plane ownership");
            }
            self.hide_unproved = true;
            return false;
        }
        self.cleared();
        true
    }
    /// A healthy route retains the original sink success contract. Only
    /// an exceptional failed/unproved owner supplies an independent state:
    /// true means software must not duplicate a possibly retained plane,
    /// not that a replacement cursor was successfully uploaded.
    pub(crate) fn fallback_active(&self) -> Option<bool> {
        (self.failed || self.hide_unproved || self.fallback_hidden).then_some(self.visible)
    }
    pub(crate) fn fallback_disabled(&self) -> bool {
        (self.failed || self.fallback_hidden) && !self.visible
    }
    pub(crate) fn take_fallback_ready(&mut self) -> bool {
        std::mem::take(&mut self.fallback_ready)
    }
    fn plane_position(&self) -> Point {
        Point::new(
            self.position.x.saturating_sub(self.hotspot.x),
            self.position.y.saturating_sub(self.hotspot.y),
        )
    }
    pub fn move_to(&mut self, position: Point) {
        self.position = position;
        self.positioned = true;
        if self.failed || self.hide_unproved || !self.visible {
            return;
        }
        if self.holds_for_flip() {
            self.move_deferred = true;
            return;
        }
        self.device.move_cursor(self.crtc_id, self.plane_position());
    }
    pub fn set_flip_pending(&mut self, pending: bool) {
        self.flip_pending = pending;
        if pending || self.failed || self.hide_unproved {
            return;
        }
        if self.upload_deferred {
            self.upload();
            return;
        }
        if !self.move_deferred {
            return;
        }
        self.move_deferred = false;
        if self.visible {
            self.device.move_cursor(self.crtc_id, self.plane_position());
        }
    }
    /// True while the last accepted native plane may still be visible.
    pub fn is_visible(&self) -> bool {
        self.visible
    }
}
impl Drop for DrmCursor {
    fn drop(&mut self) {
        self.hide();
    }
}
