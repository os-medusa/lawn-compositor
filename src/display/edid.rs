// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_toolkit::base::hash::{Algorithm, CryptographicHash};
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EdidHdrCapabilities {
    pub pq: bool,
    pub hlg: bool,
    pub bt2020_ycc: bool,
    pub static_metadata_type1: bool,
    pub bt2020_rgb: bool,
    pub pq_with_static_metadata_type1: bool,
    pub desired_max_luminance: Option<f64>,
    pub desired_max_frame_average_luminance: Option<f64>,
    pub desired_min_luminance: Option<f64>,
}
impl EdidHdrCapabilities {
    pub fn supports_hdr10(&self) -> bool {
        self.pq_with_static_metadata_type1 && self.bt2020_rgb
    }
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EdidInfo {
    pub key: String,
    pub make: String,
    pub model: String,
    pub hdr: EdidHdrCapabilities,
}
fn ascii_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
}
fn trim(mut bytes: &[u8], space: impl Fn(u8) -> bool) -> &[u8] {
    while bytes.first().is_some_and(|&b| space(b)) {
        bytes = &bytes[1..];
    }
    while bytes.last().is_some_and(|&b| space(b)) {
        bytes = &bytes[..bytes.len() - 1];
    }
    bytes
}
fn valid_checksum(block: &[u8]) -> bool {
    block.iter().copied().fold(0u8, u8::wrapping_add) == 0
}
fn max_luminance(code: u8) -> Option<f64> {
    (code != 0).then(|| 50. * (f64::from(code) / 32.).exp2())
}
fn read_cta(block: &[u8]) -> Option<EdidHdrCapabilities> {
    if block.len() != 128 {
        return None;
    }
    let end = usize::from(block[2]);
    if block[0] != 2 || block[1] < 3 || !(4..=127).contains(&end) || !valid_checksum(block) {
        return None;
    }
    let mut result = EdidHdrCapabilities::default();
    let mut offset = 4;
    while offset < end {
        let header = block[offset];
        offset += 1;
        let length = usize::from(header & 31);
        if length > end - offset {
            return None;
        }
        let payload = &block[offset..offset + length];
        offset += length;
        if header >> 5 != 7 || length < 3 {
            continue;
        }
        if payload[0] == 0x05 {
            result.bt2020_rgb |= payload[1] & 0x80 != 0;
            result.bt2020_ycc |= payload[1] & 0x40 != 0;
        } else if payload[0] == 0x06 {
            let pq = payload[1] & 0x04 != 0;
            let type1 = payload[2] & 1 != 0;
            result.pq |= pq;
            result.hlg |= payload[1] & 8 != 0;
            result.static_metadata_type1 |= type1;
            if pq && type1 && !result.pq_with_static_metadata_type1 {
                result.pq_with_static_metadata_type1 = true;
                result.desired_max_luminance = payload.get(3).copied().and_then(max_luminance);
                result.desired_max_frame_average_luminance =
                    payload.get(4).copied().and_then(max_luminance);
                if let (Some(max), Some(code)) = (
                    result.desired_max_luminance,
                    payload.get(5).copied().filter(|code| *code != 0),
                ) {
                    let relative = f64::from(code) / 255.;
                    result.desired_min_luminance = Some(max * relative * relative / 100.);
                }
            }
        }
    }
    Some(result)
}
fn read_hdr(edid: &[u8]) -> EdidHdrCapabilities {
    let mut result = EdidHdrCapabilities::default();
    let extensions = usize::from(edid[126]).min(edid.len() / 128 - 1);
    for i in 1..=extensions {
        let Some(cta) = read_cta(&edid[i * 128..(i + 1) * 128]) else {
            continue;
        };
        result.bt2020_rgb |= cta.bt2020_rgb;
        result.pq |= cta.pq;
        result.hlg |= cta.hlg;
        result.bt2020_ycc |= cta.bt2020_ycc;
        result.static_metadata_type1 |= cta.static_metadata_type1;
        if cta.pq_with_static_metadata_type1 && !result.pq_with_static_metadata_type1 {
            result.pq_with_static_metadata_type1 = true;
            result.desired_max_luminance = cta.desired_max_luminance;
            result.desired_max_frame_average_luminance = cta.desired_max_frame_average_luminance;
            result.desired_min_luminance = cta.desired_min_luminance;
        }
    }
    result
}
pub fn parse_edid(edid: &[u8]) -> EdidInfo {
    let mut info = EdidInfo::default();
    if edid.len() < 128
        || edid[..8] != [0, 255, 255, 255, 255, 255, 255, 0]
        || !valid_checksum(&edid[..128])
    {
        return info;
    }
    info.hdr = read_hdr(edid);
    let mut identity = edid[8..16].to_vec();
    for offset in (54..=108).step_by(18) {
        if edid[offset..offset + 4] == [0, 0, 0, 0xff] {
            identity.extend_from_slice(trim(&edid[offset + 5..offset + 18], ascii_space));
        }
        if edid[offset..offset + 5] == [0, 0, 0, 0xfc, 0] {
            info.model = trim(&edid[offset + 5..offset + 18], |byte| {
                ascii_space(byte) || byte == 0x85 || byte == 0xa0
            })
            .iter()
            .map(|&b| char::from(b))
            .collect();
        }
    }
    info.key = CryptographicHash::hash_hex(&identity, Algorithm::Sha256);
    let manufacturer = u16::from_be_bytes([edid[8], edid[9]]);
    if manufacturer != 0 {
        for shift in [10, 5, 0] {
            info.make
                .push(char::from(b'A' - 1 + ((manufacturer >> shift) & 31) as u8));
        }
    }
    info
}
