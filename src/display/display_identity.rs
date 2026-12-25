// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::display_types::{DisplayConnectionType, DisplayId, DisplaySnapshot};
use lawn_toolkit::base::uuid::Uuid;
use std::collections::{BTreeMap, BTreeSet};
fn base_key(display: &DisplaySnapshot) -> String {
    if display.connection_type == DisplayConnectionType::Virtual {
        format!("virtual:{}", display.port_key)
    } else if display.edid_key.is_empty() {
        format!("port:{}", display.port_key)
    } else {
        format!("edid:{}", display.edid_key)
    }
}
#[derive(Clone, Default)]
pub struct DisplayIdentity {
    known: Vec<DisplaySnapshot>,
    ambiguous: BTreeSet<String>,
}
impl DisplayIdentity {
    pub fn seed(&mut self, displays: &[DisplaySnapshot]) {
        self.known = displays.to_vec();
    }
    pub fn remember_persistent_keys(&mut self, keys: &[String]) {
        for key in keys {
            if key.starts_with("edid:")
                && let Some((base, _)) = key.split_once('@')
            {
                self.ambiguous.insert(base.to_string());
            }
        }
    }
    pub fn assign(&mut self, displays: &mut [DisplaySnapshot]) {
        displays.sort_by(|a, b| a.port_key.cmp(&b.port_key));
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for display in displays.iter() {
            *counts.entry(base_key(display)).or_default() += 1;
        }
        let mut used = BTreeSet::new();
        for display in displays.iter_mut() {
            let base = base_key(display);
            let prefix = format!("{base}@");
            let duplicate = counts[&base] > 1
                || self.ambiguous.contains(&base)
                || self.known.iter().any(|known| {
                    base_key(known) == base && known.persistent_key.starts_with(&prefix)
                });
            if duplicate {
                self.ambiguous.insert(base.clone());
            }
            display.persistent_key = if duplicate {
                format!("{base}@{}", display.port_key)
            } else {
                base.clone()
            };
            let matched = self
                .known
                .iter()
                .find(|known| {
                    base_key(known) == base
                        && known.port_key == display.port_key
                        && !used.contains(&known.session_id)
                })
                .or_else(|| {
                    (!duplicate)
                        .then(|| {
                            self.known.iter().find(|known| {
                                base_key(known) == base && !used.contains(&known.session_id)
                            })
                        })
                        .flatten()
                });
            display.session_id = matched.map_or_else(
                || DisplayId::new(format!("output-{}", Uuid::generate())),
                |known| known.session_id.clone(),
            );
            used.insert(display.session_id.clone());
        }
        for display in displays.iter() {
            if let Some(known) = self
                .known
                .iter_mut()
                .find(|known| known.session_id == display.session_id)
            {
                *known = display.clone();
            } else {
                self.known.push(display.clone());
            }
        }
    }
}
