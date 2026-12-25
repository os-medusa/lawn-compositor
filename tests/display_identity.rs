// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::display::{
    display_identity::DisplayIdentity,
    display_types::{DisplayConnectionType, DisplaySnapshot},
};
#[test]
fn source_display_identity_reorder_port_migration_duplicate_missing_edid_and_virtual() {
    let mut identity = DisplayIdentity::default();
    let a = DisplaySnapshot {
        port_key: "card/DP-1".into(),
        edid_key: "vendor-product-serial".into(),
        connection_type: DisplayConnectionType::External,
        ..Default::default()
    };
    let b = DisplaySnapshot {
        port_key: "card/DP-2".into(),
        ..a.clone()
    };
    let mut pair = vec![a.clone(), b];
    identity.assign(&mut pair);
    let first_id = pair[0].session_id.clone();
    let first_key = pair[0].persistent_key.clone();
    let second_id = pair[1].session_id.clone();
    assert_ne!(first_id, second_id);
    assert_ne!(first_key, pair[1].persistent_key);
    pair.reverse();
    identity.assign(&mut pair);
    assert_eq!(pair[0].session_id, first_id);
    pair.pop();
    identity.assign(&mut pair);
    assert_eq!(pair[0].persistent_key, first_key);
    let mut restarted = DisplayIdentity::default();
    restarted.remember_persistent_keys(&[first_key.clone()]);
    restarted.assign(&mut pair);
    assert_eq!(pair[0].persistent_key, first_key);
    let mut unique = DisplayIdentity::default();
    pair = vec![a];
    unique.assign(&mut pair);
    let portable_id = pair[0].session_id.clone();
    let portable_key = pair[0].persistent_key.clone();
    pair[0].port_key = "card/HDMI-A-1".into();
    unique.assign(&mut pair);
    assert_eq!(pair[0].session_id, portable_id);
    assert_eq!(pair[0].persistent_key, portable_key);
    pair[0].edid_key.clear();
    unique.assign(&mut pair);
    let no_edid = pair[0].session_id.clone();
    assert_ne!(no_edid, portable_id);
    unique.assign(&mut pair);
    assert_eq!(pair[0].session_id, no_edid);
    pair[0].connection_type = DisplayConnectionType::Virtual;
    unique.assign(&mut pair);
    let virtual_id = pair[0].session_id.clone();
    pair[0].edid_key = "changed-mode-dependent-edid".into();
    unique.assign(&mut pair);
    assert_eq!(pair[0].session_id, virtual_id);
}
