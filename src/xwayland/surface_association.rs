// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Port of src/xwayland/surface_association.{h,cpp}.
use crate::compositor::sub_surface::{SurfaceHierarchy, SurfaceId};
use std::collections::BTreeMap;

/// Role limit, not a limit on the number of serials in the lifetime of a generation.
pub const LIMIT: usize = 65_536;

#[derive(Default)]
pub struct SurfaceAssociation {
    surfaces: BTreeMap<u64, SurfaceId>,
    windows: BTreeMap<u64, u32>,
    last_surface_serial: u64,
    last_window_serial: u64,
    pub associated: Option<Box<dyn FnMut(u32, SurfaceId)>>,
    pub(super) associated_in_tree:
        Option<Box<dyn FnMut(Option<&mut SurfaceHierarchy>, u32, SurfaceId)>>,
}

impl SurfaceAssociation {
    pub fn serial(low: u32, high: u32) -> u64 {
        u64::from(low) | (u64::from(high) << 32)
    }
    /// Called in set_serial order, not commit order.
    pub fn claim_surface_serial(&mut self, serial: u64) -> bool {
        if serial <= self.last_surface_serial {
            return false;
        }
        self.last_surface_serial = serial;
        true
    }
    pub fn add_surface(&mut self, serial: u64, surface: SurfaceId) -> bool {
        if serial == 0 {
            return false;
        }
        self.surfaces.insert(serial, surface);
        self.match_serial(serial, None);
        true
    }
    pub(super) fn add_surface_in_tree(
        &mut self,
        tree: &mut SurfaceHierarchy,
        serial: u64,
        surface: SurfaceId,
    ) -> bool {
        if serial == 0 {
            return false;
        }
        self.surfaces.insert(serial, surface);
        self.match_serial(serial, Some(tree));
        true
    }
    pub fn add_window(&mut self, serial: u64, window: u32) -> bool {
        if window == 0 || serial <= self.last_window_serial {
            return false;
        }
        self.last_window_serial = serial;
        self.remove_window(window);
        self.windows.insert(serial, window);
        self.match_serial(serial, None);
        true
    }
    fn match_serial(&mut self, serial: u64, tree: Option<&mut SurfaceHierarchy>) {
        if let (Some(&surface), Some(&window)) =
            (self.surfaces.get(&serial), self.windows.get(&serial))
        {
            self.surfaces.remove(&serial);
            self.windows.remove(&serial);
            if let Some(callback) = self.associated_in_tree.as_mut() {
                callback(tree, window, surface);
            }
            if let Some(callback) = self.associated.as_mut() {
                callback(window, surface);
            }
        }
    }
    pub fn remove_surface(&mut self, surface: SurfaceId) {
        self.surfaces.retain(|serial, s| {
            if *s != surface {
                return true;
            }
            eprintln!("Xwayland abandoned surface serial {serial}");
            false
        });
    }
    pub fn remove_window(&mut self, window: u32) {
        self.windows.retain(|serial, w| {
            if *w != window {
                return true;
            }
            eprintln!("Xwayland abandoned window serial {serial}");
            false
        });
    }
    pub fn pending_count(&self) -> usize {
        self.surfaces.len() + self.windows.len()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::compositor::sub_surface::SurfaceHierarchy;
    use std::{cell::RefCell, rc::Rc};
    #[test]
    fn words_orders_retirement_and_reordered_commits() {
        let mut h = SurfaceHierarchy::default();
        let a = h.create_surface();
        let b = h.create_surface();
        let matches = Rc::new(RefCell::new(Vec::new()));
        let m = matches.clone();
        let mut assoc = SurfaceAssociation {
            associated: Some(Box::new(move |id, s| m.borrow_mut().push((id, s)))),
            ..Default::default()
        };
        let n = SurfaceAssociation::serial(0xfedcba98, 0x12345678);
        assert_eq!(n, 0x12345678fedcba98);
        assert!(assoc.add_window(n, 42));
        assert!(matches.borrow().is_empty());
        assert!(assoc.claim_surface_serial(n));
        assert!(assoc.add_surface(n, a));
        assert!(!assoc.add_window(n, 99));
        assert!(!assoc.claim_surface_serial(n));
        assert!(!assoc.add_window(2, 43));
        assert!(!assoc.claim_surface_serial(2));
        assert!(assoc.claim_surface_serial(n + 1));
        assert!(assoc.claim_surface_serial(n + 2));
        assert!(assoc.add_surface(n + 2, a));
        assert!(assoc.add_surface(n + 1, b));
        assert!(assoc.add_window(n + 1, 43));
        assert!(assoc.add_window(n + 2, 44));
        assert_eq!(*matches.borrow(), vec![(42, a), (43, b), (44, a)]);
        assert_eq!(assoc.pending_count(), 0);
        assert!(!assoc.add_window(0, 44));
        assert!(!assoc.claim_surface_serial(0));
        assert!(!assoc.add_surface(0, a));
    }
    #[test]
    fn destruction_remap_and_new_generation() {
        let mut h = SurfaceHierarchy::default();
        let s = h.create_surface();
        let mut a = SurfaceAssociation::default();
        assert!(a.add_window(10, 42));
        a.remove_window(42);
        assert!(!a.add_window(10, 42));
        assert!(a.claim_surface_serial(10));
        assert!(a.add_surface(10, s));
        assert_eq!(a.pending_count(), 1);
        a.remove_surface(s);
        assert!(!a.claim_surface_serial(10));
        assert_eq!(a.pending_count(), 0);
        assert!(a.add_window(11, 42));
        assert!(a.claim_surface_serial(11));
        assert!(a.add_surface(11, s));
        assert_eq!(a.pending_count(), 0);
        let mut next = SurfaceAssociation::default();
        assert!(next.claim_surface_serial(10));
        assert!(next.add_window(10, 42));
        assert!(next.add_window(11, 42));
        assert_eq!(next.pending_count(), 1);
    }
    #[test]
    fn serials_do_not_run_out_in_long_session() {
        let mut h = SurfaceHierarchy::default();
        let s = h.create_surface();
        let mut a = SurfaceAssociation::default();
        let count = Rc::new(std::cell::Cell::new(0usize));
        let c = count.clone();
        a.associated = Some(Box::new(move |_, _| c.set(c.get() + 1)));
        for n in 1..=(LIMIT + 16) as u64 {
            assert!(a.add_window(n, 42));
            assert!(a.claim_surface_serial(n));
            assert!(a.add_surface(n, s));
        }
        assert_eq!(count.get(), LIMIT + 16);
        assert_eq!(a.pending_count(), 0);
    }
}
