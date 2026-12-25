// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Source DrmOutput constructor, hdrFormats and supportsHdr. Capability
//! probing does not select an HDR target or send signaling to the connector.
use super::{drm_output_discovery::NativeOutputConfig, drm_properties::DrmHdrProperties};
use crate::{display::edid::parse_edid, render::egl_renderer::EglRenderer};
use smithay::backend::allocator::Fourcc;

#[derive(Clone, Debug, PartialEq)]
pub struct NativeHdrCapability {
    /// Source mode-independent preferred native framebuffer formats.
    pub formats: Vec<u32>,
    pub supported: bool,
    pub peak_luminance: f32,
}
impl Default for NativeHdrCapability {
    fn default() -> Self {
        Self {
            formats: Vec::new(),
            supported: false,
            peak_luminance: 1000.,
        }
    }
}
impl NativeHdrCapability {
    pub fn probe(
        config: &NativeOutputConfig,
        foreign_renderer: bool,
        renderer: &mut EglRenderer,
    ) -> Self {
        Self::probe_with(
            config,
            foreign_renderer,
            |format| renderer.supports_ten_bit_target_format(format),
            // The source tests managed working color only after a valid
            // ten-bit configuration has been identified.
        )
        .with_managed_color(|| renderer.supports_managed_color())
    }
    /// Source configuration eligibility, separated from the real EGL query
    /// so the native plane/EDID matrix can be checked without DRM hardware.
    pub fn probe_with(
        config: &NativeOutputConfig,
        foreign_renderer: bool,
        mut ten_bit: impl FnMut(u32) -> bool,
    ) -> Self {
        let mut result = Self::default();
        if !config.allow_hdr {
            return result;
        }
        let sink = parse_edid(&config.edid).hdr;
        result.peak_luminance = sink
            .desired_max_luminance
            .unwrap_or(1000.)
            .round()
            .clamp(80., 10000.) as f32;
        if foreign_renderer
            || !sink.supports_hdr10()
            || DrmHdrProperties::from_connector(&config.scanout.connector_properties).is_none()
        {
            return result;
        }
        let Some(plane) = config
            .scanout
            .planes
            .iter()
            .find(|plane| plane.id == config.primary_plane_id)
        else {
            return result;
        };
        for format in [
            Fourcc::Xrgb2101010,
            Fourcc::Argb2101010,
            Fourcc::Xbgr2101010,
            Fourcc::Abgr2101010,
        ] {
            let format = format as u32;
            if plane.formats.contains_key(&format) && ten_bit(format) {
                result.formats.push(format);
            }
        }
        result
    }
    pub fn with_managed_color(mut self, managed: impl FnOnce() -> bool) -> Self {
        self.supported = !self.formats.is_empty() && managed();
        self
    }
}
