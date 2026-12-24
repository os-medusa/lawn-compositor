// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Original per-object property IDs and raw driver-provided values.
//! Use the Smithay DRM stack's safe low-level API for exact flag/range
//! semantics: drm-rs's typed ValueType conflates some property flags.
use drm_ffi::{DRM_MODE_PROP_ENUM, DRM_MODE_PROP_RANGE, mode};
use std::{
    collections::{BTreeMap, HashMap},
    os::fd::BorrowedFd,
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Property {
    pub id: u32,
    pub value: u64,
    pub flags: u32,
    pub range: Option<(u64, u64)>,
    pub enums: BTreeMap<String, u64>,
}

#[derive(Clone, Debug, Default)]
pub struct DrmPropertyMap {
    properties: HashMap<String, Property>,
}

fn property_name(name: &[std::ffi::c_char]) -> String {
    let bytes: Vec<u8> = name
        .iter()
        .take_while(|&&ch| ch != 0)
        .map(|&ch| ch as u8)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

impl DrmPropertyMap {
    /// Empty on failure; an unreadable single property is skipped as in the
    /// original. drm-ffi owns the ioctl buffers and retains raw UAPI flags.
    pub fn from_object(fd: BorrowedFd<'_>, object_id: u32, object_type: u32) -> Self {
        let mut map = Self::default();
        let mut ids = Vec::new();
        let mut values = Vec::new();
        if mode::get_properties(
            fd,
            object_id,
            object_type,
            Some(&mut ids),
            Some(&mut values),
        )
        .is_err()
        {
            return map;
        }
        for (id, value) in ids.into_iter().zip(values) {
            let mut ranges = Vec::new();
            let mut enums = Vec::new();
            let Ok(info) = mode::get_property(fd, id, Some(&mut ranges), Some(&mut enums)) else {
                continue;
            };
            let details = Property {
                id: info.prop_id,
                value,
                flags: info.flags,
                range: (info.flags & DRM_MODE_PROP_RANGE != 0 && ranges.len() == 2)
                    .then(|| (ranges[0], ranges[1])),
                enums: if info.flags & DRM_MODE_PROP_ENUM != 0 {
                    let mut entries = BTreeMap::new();
                    for entry in enums {
                        entries
                            .entry(property_name(&entry.name))
                            .or_insert(entry.value);
                    }
                    entries
                } else {
                    BTreeMap::new()
                },
            };
            map.insert_property(property_name(&info.name), details);
        }
        map
    }

    pub fn insert(&mut self, name: impl Into<String>, id: u32, value: u64) {
        self.insert_property(
            name,
            Property {
                id,
                value,
                ..Default::default()
            },
        );
    }
    pub fn insert_property(&mut self, name: impl Into<String>, property: Property) {
        self.properties.insert(name.into(), property);
    }
    pub fn contains(&self, name: &str) -> bool {
        self.properties.contains_key(name)
    }
    pub fn find(&self, name: &str) -> Option<&Property> {
        self.properties.get(name)
    }
    pub fn id(&self, name: &str) -> u32 {
        self.find(name).map_or(0, |p| p.id)
    }
    pub fn value(&self, name: &str) -> u64 {
        self.value_or(name, 0)
    }
    pub fn value_or(&self, name: &str, fallback: u64) -> u64 {
        self.find(name).map_or(fallback, |p| p.value)
    }
    pub fn missing<'a>(&self, required: &[&'a str]) -> Vec<&'a str> {
        required
            .iter()
            .copied()
            .filter(|name| !self.contains(name))
            .collect()
    }
    pub fn len(&self) -> usize {
        self.properties.len()
    }
    pub fn is_empty(&self) -> bool {
        self.properties.is_empty()
    }
}
