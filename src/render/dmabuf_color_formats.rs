// SPDX-License-Identifier: BSD-3-Clause

//! The original RGB encoding and direct scanout policy. Use the DRM fourcc
//! enumeration supplied by Smithay; the four newer integer RGBA layouts not
//! present in drm-fourcc 2.2.0 retain their exact Linux DRM UAPI values.
use smithay::backend::allocator::Fourcc;

const XRGB16161616: u32 = u32::from_le_bytes(*b"XR48");
const ARGB16161616: u32 = u32::from_le_bytes(*b"AR48");
const XBGR16161616: u32 = u32::from_le_bytes(*b"XB48");
const ABGR16161616: u32 = u32::from_le_bytes(*b"AB48");

pub fn has_named_rgb_samples(format: u32) -> bool {
    matches!(
        format,
        XRGB16161616 | ARGB16161616 | XBGR16161616 | ABGR16161616
    ) || matches!(
        Fourcc::try_from(format),
        Ok(Fourcc::Rgb565
            | Fourcc::Bgr565
            | Fourcc::Rgb888
            | Fourcc::Bgr888
            | Fourcc::Xrgb8888
            | Fourcc::Argb8888
            | Fourcc::Xbgr8888
            | Fourcc::Abgr8888
            | Fourcc::Rgbx8888
            | Fourcc::Rgba8888
            | Fourcc::Bgrx8888
            | Fourcc::Bgra8888
            | Fourcc::Xrgb2101010
            | Fourcc::Argb2101010
            | Fourcc::Xbgr2101010
            | Fourcc::Abgr2101010
            | Fourcc::Rgbx1010102
            | Fourcc::Rgba1010102
            | Fourcc::Bgrx1010102
            | Fourcc::Bgra1010102
            | Fourcc::Xrgb16161616f
            | Fourcc::Argb16161616f
            | Fourcc::Xbgr16161616f
            | Fourcc::Abgr16161616f)
    )
}

pub fn is_unconverted_sdr_scanout_format(format: u32) -> bool {
    matches!(
        Fourcc::try_from(format),
        Ok(Fourcc::Xrgb8888 | Fourcc::Argb8888 | Fourcc::Xbgr8888 | Fourcc::Abgr8888)
    )
}
