// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Source DrmDevice::exportCrtcFramebuffer. GETFB2 owns its returned GEM
//! handles, including when the device also has a Mesa GBM pool.
use crate::render::dmabuf::{DmaBufAttributes, DmaBufPlane, MAX_DMABUF_PLANES};
use lawn_toolkit::base::geometry::Size;
use smithay::backend::allocator::Modifier;
use std::os::fd::OwnedFd;

/// Export each contiguous source plane, then release every distinct nonzero
/// GETFB2 handle once even if PRIME export failed or there is a plane gap.
pub fn export_framebuffer2(
    framebuffer: drm_ffi::drm_mode_fb_cmd2,
    mut export: impl FnMut(u32) -> Option<OwnedFd>,
    mut close: impl FnMut(u32),
) -> Option<DmaBufAttributes> {
    let mut planes = Vec::new();
    let mut exported = framebuffer.handles[0] != 0;
    let count = MAX_DMABUF_PLANES.min(framebuffer.handles.len());
    for i in 0..count {
        let handle = framebuffer.handles[i];
        if !exported || handle == 0 {
            break;
        }
        if let Some(fd) = export(handle) {
            planes.push(DmaBufPlane {
                fd,
                offset: framebuffer.offsets[i],
                stride: framebuffer.pitches[i],
            });
        } else {
            exported = false;
        }
    }
    for (i, &handle) in framebuffer.handles.iter().take(count).enumerate() {
        if handle != 0 && !framebuffer.handles[..i].contains(&handle) {
            close(handle);
        }
    }
    exported.then(|| {
        DmaBufAttributes::new(
            Size::new(framebuffer.width as i32, framebuffer.height as i32),
            framebuffer.pixel_format,
            if framebuffer.flags & drm_ffi::DRM_MODE_FB_MODIFIERS != 0 {
                framebuffer.modifier[0]
            } else {
                u64::from(Modifier::Invalid)
            },
            false,
            planes,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::backend::allocator::Fourcc;
    use std::{cell::RefCell, os::unix::net::UnixStream};
    fn fd() -> OwnedFd {
        UnixStream::pair().unwrap().0.into()
    }
    #[test]
    fn source_getfb2_export_closes_shared_gem_handles_once_and_preserves_raw_metadata() {
        let framebuffer = drm_ffi::drm_mode_fb_cmd2 {
            width: 40,
            height: 20,
            pixel_format: Fourcc::Nv12 as u32,
            flags: drm_ffi::DRM_MODE_FB_MODIFIERS,
            handles: [7, 7, 0, 0],
            pitches: [64, 64, 0, 0],
            offsets: [0, 1280, 0, 0],
            modifier: [0x100000000000001; 4],
            ..Default::default()
        };
        let exports = RefCell::new(Vec::new());
        let closes = RefCell::new(Vec::new());
        let result = export_framebuffer2(
            framebuffer,
            |handle| {
                exports.borrow_mut().push(handle);
                Some(fd())
            },
            |handle| closes.borrow_mut().push(handle),
        )
        .unwrap();
        assert_eq!(*exports.borrow(), [7, 7]);
        assert_eq!(*closes.borrow(), [7]);
        assert_eq!(result.size(), Size::new(40, 20));
        assert_eq!(result.format(), Fourcc::Nv12 as u32);
        assert_eq!(result.modifier(), framebuffer.modifier[0]);
        assert_eq!(
            result
                .planes()
                .map(|p| (p.offset, p.stride))
                .collect::<Vec<_>>(),
            [(0, 64), (1280, 64)]
        );
        assert!(result.as_smithay().is_some());
    }
    #[test]
    fn source_getfb2_failure_or_gap_closes_all_distinct_handles_and_implicit_modifier() {
        let framebuffer = drm_ffi::drm_mode_fb_cmd2 {
            width: 40,
            height: 20,
            pixel_format: 0x12345678,
            handles: [7, 8, 0, 9],
            pitches: [64; 4],
            ..Default::default()
        };
        let closes = RefCell::new(Vec::new());
        assert!(
            export_framebuffer2(
                framebuffer,
                |handle| (handle == 7).then(fd),
                |handle| closes.borrow_mut().push(handle)
            )
            .is_none()
        );
        assert_eq!(*closes.borrow(), [7, 8, 9]);
        closes.borrow_mut().clear();
        let exports = RefCell::new(Vec::new());
        let result = export_framebuffer2(
            framebuffer,
            |handle| {
                exports.borrow_mut().push(handle);
                Some(fd())
            },
            |handle| closes.borrow_mut().push(handle),
        )
        .unwrap();
        assert_eq!(*exports.borrow(), [7, 8]);
        assert_eq!(*closes.borrow(), [7, 8, 9]);
        assert_eq!(result.format(), 0x12345678);
        assert_eq!(result.modifier(), u64::from(Modifier::Invalid));
        assert!(result.as_smithay().is_none());
    }
}
