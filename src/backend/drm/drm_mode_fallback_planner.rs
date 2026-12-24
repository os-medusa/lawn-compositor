// Copyright 2017 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
//
// Upstream: chromium/src/ui/ozone/platform/drm/gpu/drm_gpu_display_manager.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Original bounded resolution/refresh fallback, touching only the affected
//! base connector (MST branch), never the internal panel.
use std::{
    cmp::Reverse,
    collections::{BTreeSet, VecDeque},
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DrmModeCandidate {
    pub key: String,
    pub width: i32,
    pub height: i32,
    pub refresh_millihz: i32,
    pub pixel_clock_khz: i32,
    pub preferred: bool,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DrmFallbackHead {
    pub connector_id: u32,
    pub connector_name: String,
    pub base_connector_key: String,
    pub internal: bool,
    pub modes: Vec<DrmModeCandidate>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DrmFallbackTestResult {
    pub succeeded: bool,
    pub failed_base_connector_keys: Vec<String>,
    pub message: String,
    pub retryable: bool,
}
impl Default for DrmFallbackTestResult {
    fn default() -> Self {
        Self {
            succeeded: false,
            failed_base_connector_keys: Vec::new(),
            message: String::new(),
            retryable: true,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DrmFallbackPlan {
    pub modes: Vec<DrmModeCandidate>,
    pub downgraded_connectors: Vec<String>,
    pub diagnostic: String,
    pub attempts: i32,
}
pub type Tester<'a> = dyn FnMut(&[DrmModeCandidate]) -> DrmFallbackTestResult + 'a;
pub struct DrmModeFallbackPlanner;
impl DrmModeFallbackPlanner {
    pub fn choose(
        heads: &[DrmFallbackHead],
        tester: Option<&mut Tester<'_>>,
        maximum_attempts: i32,
    ) -> Option<DrmFallbackPlan> {
        let tester = tester?;
        if heads.is_empty() || maximum_attempts <= 0 {
            return None;
        }
        let mut modes = Vec::new();
        for head in heads {
            let mut sorted = head.modes.clone();
            if sorted.is_empty() {
                return None;
            }
            sorted.sort_by(|left, right| {
                (
                    Reverse(left.preferred),
                    Reverse(i64::from(left.width) * i64::from(left.height)),
                    Reverse(left.refresh_millihz),
                    &left.key,
                )
                    .cmp(&(
                        Reverse(right.preferred),
                        Reverse(i64::from(right.width) * i64::from(right.height)),
                        Reverse(right.refresh_millihz),
                        &right.key,
                    ))
            });
            modes.push(sorted);
        }
        let mut queue = VecDeque::from([vec![0usize; heads.len()]]);
        let mut visited = BTreeSet::new();
        let mut attempts = 0;
        while attempts < maximum_attempts {
            let indexes = queue.pop_front()?;
            if !visited.insert(indexes.clone()) {
                continue;
            }
            let selected = indexes
                .iter()
                .enumerate()
                .map(|(i, &mode)| modes[i][mode].clone())
                .collect::<Vec<_>>();
            let tested = tester(&selected);
            attempts += 1;
            if tested.succeeded {
                let downgraded_connectors = heads
                    .iter()
                    .zip(&indexes)
                    .filter(|(_, index)| **index > 0)
                    .map(|(head, _)| head.connector_name.clone())
                    .collect();
                return Some(DrmFallbackPlan {
                    modes: selected,
                    downgraded_connectors,
                    diagnostic: tested.message,
                    attempts,
                });
            }
            if !tested.retryable {
                return None;
            }
            for (i, head) in heads.iter().enumerate() {
                let failed = &tested.failed_base_connector_keys;
                let affected = failed.is_empty() || failed.contains(&head.base_connector_key);
                if !head.internal && affected && indexes[i] + 1 < modes[i].len() {
                    let mut next = indexes.clone();
                    next[i] += 1;
                    queue.push_back(next);
                }
            }
        }
        None
    }
}
