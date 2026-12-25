// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::display::edid::parse_edid;
fn hex(text: &str) -> Vec<u8> {
    text.as_bytes()
        .chunks_exact(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}
fn descriptor(tag: u8, text: &[u8]) -> Vec<u8> {
    let mut result = vec![0, 0, 0, tag, 0];
    let mut padded = text.to_vec();
    padded.push(b'\n');
    padded.resize(13, b' ');
    result.extend(padded);
    result
}
fn checksum(block: &mut [u8]) {
    block[127] = 0u8.wrapping_sub(block[..127].iter().copied().fold(0u8, u8::wrapping_add));
}
fn edid(name: Option<&[u8]>) -> Vec<u8> {
    let mut block = hex("00ffffffffffff00");
    block.extend(hex("10ac7ea04c4d5a30"));
    block.resize(54, 0);
    block.extend(hex("565e00a0a0a029503020350055502100001a"));
    block.extend(descriptor(0xff, b"ABC1234"));
    block.extend(name.map_or_else(|| descriptor(0x10, &[]), |name| descriptor(0xfc, name)));
    block.extend(descriptor(0x10, &[]));
    block.resize(128, 0);
    checksum(&mut block);
    block
}
fn cta(text: &str) -> Vec<u8> {
    let bytes = hex(text);
    let mut result = vec![0; 128];
    result[0] = 2;
    result[1] = 3;
    result[2] = (4 + bytes.len()) as u8;
    result[4..4 + bytes.len()].copy_from_slice(&bytes);
    checksum(&mut result);
    result
}
fn with_cta(extension: Vec<u8>, advertised: u8) -> Vec<u8> {
    let mut base = edid(Some(b"Monitor"));
    base[126] = advertised;
    checksum(&mut base);
    base.extend(extension);
    base
}
const DELL_KEY: &str = "1cef42bf6b30eeafa4758e08eee61214ebde6f51215038162873d639632e2b3c";
#[test]
fn source_reads_manufacturer_and_model() {
    let info = parse_edid(&edid(Some(b"DELL U2720Q")));
    assert_eq!(info.make, "DEL");
    assert_eq!(info.model, "DELL U2720Q");
}
#[test]
fn source_key_covers_vendor_product_serial_only() {
    for name in [b"DELL U2720Q".as_slice(), b"Other name".as_slice()] {
        assert_eq!(parse_edid(&edid(Some(name))).key, DELL_KEY);
    }
}
#[test]
fn source_model_is_latin1_trimmed_as_text() {
    assert_eq!(parse_edid(&edid(Some(b"Caf\xe9\xa0"))).model, "Café");
}
#[test]
fn source_panel_without_name_has_empty_model() {
    let info = parse_edid(&edid(None));
    assert_eq!(info.make, "DEL");
    assert!(info.model.is_empty());
    assert!(!info.key.is_empty());
}
#[test]
fn source_rejects_bad_checksum_short_block_missing_header() {
    let mut block = edid(Some(b"DELL U2720Q"));
    block[127] ^= 1;
    assert!(parse_edid(&block).key.is_empty());
    let mut block = edid(Some(b"DELL U2720Q"));
    assert!(parse_edid(&block[..127]).make.is_empty());
    block[0] = 1;
    assert!(parse_edid(&block).model.is_empty());
}
#[test]
fn source_pq_static_metadata_bt2020_optional_luminances() {
    let hdr = parse_edid(&with_cta(cta("e3058000e6060401a08080"), 1)).hdr;
    assert!(hdr.supports_hdr10());
    assert_eq!(hdr.desired_max_luminance, Some(1600.));
    assert_eq!(hdr.desired_max_frame_average_luminance, Some(800.));
    assert!((hdr.desired_min_luminance.unwrap() - 4.0314).abs() < 0.001);
}
#[test]
fn source_rejects_hlg_ycbcr_only_and_malformed_hdr_data() {
    for blocks in [
        "e3058000e3060801",
        "e3054000e3060401",
        "e3058000e3060400",
        "e3058000e3060401ef",
    ] {
        assert!(!parse_edid(&with_cta(cta(blocks), 1)).hdr.supports_hdr10());
    }
    let mut bad = cta("e3058000e3060401");
    bad[127] ^= 1;
    assert!(!parse_edid(&with_cta(bad, 1)).hdr.supports_hdr10());
    let valid = cta("e3058000e3060401");
    assert!(
        !parse_edid(&with_cta(valid[..127].to_vec(), 1))
            .hdr
            .supports_hdr10()
    );
    assert!(!parse_edid(&with_cta(valid.clone(), 0)).hdr.supports_hdr10());
    let hdr = parse_edid(&with_cta(valid, 1)).hdr;
    assert!(hdr.supports_hdr10() && hdr.desired_max_luminance.is_none());
}
#[test]
fn source_reads_colorimetry_across_valid_cta_extensions_but_requires_paired_metadata() {
    let mut extensions = cta("e3058000");
    extensions.extend(cta("e3060401"));
    assert!(parse_edid(&with_cta(extensions, 2)).hdr.supports_hdr10());
    let mut split = cta("e3058000e3060400");
    split.extend(cta("e3060001"));
    let hdr = parse_edid(&with_cta(split, 2)).hdr;
    assert!(hdr.pq && hdr.static_metadata_type1 && !hdr.supports_hdr10());
}
#[test]
fn source_reports_hlg_ycc_sink_capability_not_rgb_pq() {
    let hdr = parse_edid(&with_cta(cta("e3054000e3060801"), 1)).hdr;
    assert!(hdr.hlg && hdr.bt2020_ycc && !hdr.pq && !hdr.supports_hdr10());
}
