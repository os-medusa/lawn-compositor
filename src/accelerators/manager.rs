// Copyright 2012, 2021 The Chromium Authors
// Use of this source code is governed by a BSD-style license in LICENSE.chromium.
// Cutefish accelerator_map.h and accelerator_manager.{h,cpp}.
// Chromium revision: 8abbac30b9cf2fe976422c58c000c94685648b65
use super::accelerator::{Accelerator, positional_us_keysym};
use std::{
    cell::RefCell,
    collections::{HashMap, hash_map::Entry},
    rc::Rc,
};
#[derive(Clone)]
pub struct AcceleratorMap<V> {
    map: HashMap<Accelerator, V>,
    pub positional: bool,
}
impl<V> Default for AcceleratorMap<V> {
    fn default() -> Self {
        Self {
            map: HashMap::new(),
            positional: false,
        }
    }
}
impl<V> AcceleratorMap<V> {
    pub fn remap(&self, a: Accelerator) -> Accelerator {
        let mut key = a.stripped();
        if self.positional && a.evdev_code != 0 {
            let s = positional_us_keysym(a.evdev_code, a.keysym);
            if s != 0 {
                key.keysym = s
            }
        }
        key
    }
    pub fn find(&self, a: Accelerator) -> Option<&V> {
        self.map.get(&self.remap(a))
    }
    pub fn erase(&mut self, a: Accelerator) -> bool {
        self.map.remove(&self.remap(a)).is_some()
    }
    pub fn insert_new(&mut self, a: Accelerator, v: V) -> bool {
        if let Entry::Vacant(e) = self.map.entry(a.stripped()) {
            e.insert(v);
            true
        } else {
            false
        }
    }
    pub fn clear(&mut self) {
        self.map.clear()
    }
    pub fn iter(&self) -> impl Iterator<Item = (&Accelerator, &V)> {
        self.map.iter()
    }
    pub fn len(&self) -> usize {
        self.map.len()
    }
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}
pub trait AcceleratorTarget {
    fn accelerator_pressed(&self, a: Accelerator) -> bool;
    fn can_handle_accelerators(&self) -> bool;
}
pub type Target = Rc<dyn AcceleratorTarget>;
#[derive(Default)]
struct TargetInfo {
    priority: bool,
    targets: Vec<Target>,
}
#[derive(Default)]
pub struct AcceleratorManager {
    accelerators: RefCell<AcceleratorMap<TargetInfo>>,
}
impl AcceleratorManager {
    pub fn set_positional_lookup(&self, on: bool) {
        self.accelerators.borrow_mut().positional = on
    }
    pub fn register(&self, keys: &[Accelerator], high: bool, target: &Target) {
        let mut m = self.accelerators.borrow_mut();
        for a in keys {
            let i = m.map.entry(a.stripped()).or_default();
            if i.targets.iter().any(|t| Rc::ptr_eq(t, target)) {
                continue;
            }
            if high {
                assert!(!i.priority);
                i.targets.insert(0, target.clone());
                i.priority = true
            } else {
                i.targets.insert(i.priority as usize, target.clone());
            }
        }
    }
    pub fn unregister(&self, a: Accelerator, target: &Target) {
        let mut m = self.accelerators.borrow_mut();
        let k = m.remap(a);
        if let Some(i) = m.map.get_mut(&k) {
            if let Some(p) = i.targets.iter().position(|t| Rc::ptr_eq(t, target)) {
                i.targets.remove(p);
                if p == 0 {
                    i.priority = false
                }
            }
            if i.targets.is_empty() {
                m.map.remove(&k);
            }
        }
    }
    pub fn unregister_all(&self, target: &Target) {
        let keys: Vec<_> = self.accelerators.borrow().map.keys().copied().collect();
        for k in keys {
            self.unregister(k, target)
        }
    }
    pub fn registered(&self, a: Accelerator) -> bool {
        self.accelerators
            .borrow()
            .find(a)
            .is_some_and(|i| !i.targets.is_empty())
    }
    pub fn has_priority_handler(&self, a: Accelerator) -> bool {
        let t = self.accelerators.borrow().find(a).and_then(|i| {
            if i.priority {
                i.targets.first().cloned()
            } else {
                None
            }
        });
        t.is_some_and(|t| t.can_handle_accelerators())
    }
    pub fn process(&self, a: Accelerator) -> bool {
        // TargetInfo::tryProcess resolves the map once. A handler can change the
        // current layout or unregister another target without redirecting this event.
        let (key, original) = {
            let m = self.accelerators.borrow();
            let key = m.remap(a);
            (
                key,
                m.map
                    .get(&key)
                    .map(|i| i.targets.clone())
                    .unwrap_or_default(),
            )
        };
        for t in original {
            let live = self
                .accelerators
                .borrow()
                .map
                .get(&key)
                .is_some_and(|i| i.targets.iter().any(|m| Rc::ptr_eq(m, &t)));
            if live && t.can_handle_accelerators() && t.accelerator_pressed(a) {
                return true;
            }
        }
        false
    }
}
