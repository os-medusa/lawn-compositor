// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! Port of shell/common/synced_list.h. Survivors keep row identity; each
//! signal follows the corresponding mutation (no RefCell borrow on emit).
use crate::shell::common::list_model::ListModelSignals;
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
};
pub struct SyncedList<T> {
    rows: RefCell<Vec<T>>,
    pub signals: ListModelSignals,
}
impl<T: Clone> Default for SyncedList<T> {
    fn default() -> Self {
        Self {
            rows: Default::default(),
            signals: Default::default(),
        }
    }
}
impl<T: Clone> SyncedList<T> {
    pub fn rows(&self) -> Vec<T> {
        self.rows.borrow().clone()
    }
    pub fn sync(&self, target: &[T], key: impl Fn(&T) -> &str, content: impl Fn(&T, &T) -> bool) {
        let index: BTreeMap<_, _> = target
            .iter()
            .enumerate()
            .map(|(i, x)| (key(x), i))
            .collect();
        let mut end = self.rows.borrow().len();
        while end > 0 {
            let last = end - 1;
            if index.contains_key(key(&self.rows.borrow()[last])) {
                end = last;
                continue;
            }
            let first = {
                let r = self.rows.borrow();
                let mut first = last;
                while first > 0 && !index.contains_key(key(&r[first - 1])) {
                    first -= 1;
                }
                first
            };
            self.rows.borrow_mut().drain(first..end);
            self.signals
                .rows_removed
                .emit((first as i32, (end - first) as i32));
            end = first;
        }
        let a = self.rows();
        let order: Vec<_> = a.iter().map(|r| index[key(r)]).collect();
        if !order.is_sorted() {
            let mut tails: Vec<usize> = vec![];
            let mut previous = vec![None; order.len()];
            for (i, &v) in order.iter().enumerate() {
                let length = tails.partition_point(|&t| order[t] < v);
                if length > 0 {
                    previous[i] = Some(tails[length - 1]);
                }
                if length == tails.len() {
                    tails.push(i);
                } else {
                    tails[length] = i;
                }
            }
            let mut fixed = BTreeSet::new();
            let mut p = tails.last().copied();
            while let Some(i) = p {
                fixed.insert(key(&a[i]));
                p = previous[i];
            }
            let survivors: BTreeSet<_> = a.iter().map(&key).collect();
            let mut preceding = None;
            for row in target {
                let k = key(row);
                if !survivors.contains(k) {
                    continue;
                }
                if !fixed.contains(k) {
                    let (from, to) = {
                        let r = self.rows.borrow();
                        let from = r.iter().position(|i| key(i) == k).unwrap() as i32;
                        let anchor = preceding
                            .and_then(|p| r.iter().position(|i| key(i) == p))
                            .map(|i| i as i32)
                            .unwrap_or(-1);
                        (from, if from > anchor { anchor + 1 } else { anchor })
                    };
                    if from != to {
                        let mut r = self.rows.borrow_mut();
                        let moved = r.remove(from as usize);
                        r.insert(to as usize, moved);
                        drop(r);
                        self.signals.row_moved.emit((from, to));
                    }
                }
                preceding = Some(k);
            }
        }
        let present = self.rows();
        let present: BTreeSet<_> = present.iter().map(&key).collect();
        let mut first = 0;
        while first < target.len() {
            if present.contains(key(&target[first])) {
                first += 1;
                continue;
            }
            let mut end = first + 1;
            while end < target.len() && !present.contains(key(&target[end])) {
                end += 1;
            }
            self.rows
                .borrow_mut()
                .splice(first..first, target[first..end].iter().cloned());
            self.signals
                .rows_inserted
                .emit((first as i32, (end - first) as i32));
            first = end;
        }
        for (i, t) in target.iter().enumerate() {
            let changed = {
                let rows = self.rows.borrow();
                !content(&rows[i], t)
            };
            if changed {
                self.rows.borrow_mut()[i] = t.clone();
                self.signals.data_changed.emit((i as i32, i as i32));
            }
        }
    }
}
