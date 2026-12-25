// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
// Actual cutefish_status_item_v1 integration with the bar host's window-local
// row geometry; retains original newest-leftmost order from WindowManager.
use super::bar_item::{BarItem, HIGHLIGHT_GAP};
use crate::{
    compositor::{fence_watch::SurfaceDispatcher, sub_surface::SurfaceHierarchy},
    wm::status_items::{StatusItem, StatusItems},
};
use lawn_toolkit::{
    base::{
        geometry::Point,
        signal::{Signal, Subscription},
    },
    ui::geometry::{PointF, RectF, SizeF},
};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};
const INSET: f64 = HIGHLIGHT_GAP / 2.;
pub struct StatusItemSlot {
    item: Weak<StatusItem>,
    geometry: Cell<RectF>,
    bar: RefCell<BarItem>,
}
impl StatusItemSlot {
    fn new(item: &Rc<StatusItem>) -> Rc<Self> {
        let mut b = BarItem::default();
        b.set_insets(INSET, INSET);
        Rc::new(Self {
            item: Rc::downgrade(item),
            geometry: Default::default(),
            bar: RefCell::new(b),
        })
    }
    pub fn item(&self) -> Option<Rc<StatusItem>> {
        self.item.upgrade()
    }
    pub fn geometry(&self) -> RectF {
        self.geometry.get()
    }
    pub fn item_rect(&self) -> RectF {
        self.item().map_or_else(RectF::default, |i| RectF {
            x: INSET,
            y: 0.,
            width: i.width() as f64,
            height: self.geometry.get().height,
        })
    }
    pub fn plate_rect(&self, scale: f64) -> RectF {
        self.bar.borrow().plate_rect(scale)
    }
    fn set_geometry(&self, r: RectF) {
        self.geometry.set(r);
        self.bar.borrow_mut().set_size(SizeF {
            width: r.width,
            height: r.height,
        });
    }
}
pub struct StatusItemsView {
    this: Weak<Self>,
    registry: Rc<StatusItems>,
    dispatcher: SurfaceDispatcher,
    slots: RefCell<Vec<Rc<StatusItemSlot>>>,
    sub: RefCell<Option<Subscription>>,
    pub width_changed: Signal<()>,
    pub appearance_changed: Signal<()>,
}
impl StatusItemsView {
    pub fn new(
        t: &mut SurfaceHierarchy,
        registry: Rc<StatusItems>,
        dispatcher: SurfaceDispatcher,
    ) -> Rc<Self> {
        let c = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            registry,
            dispatcher,
            slots: Default::default(),
            sub: Default::default(),
            width_changed: Default::default(),
            appearance_changed: Default::default(),
        });
        let w = c.this.clone();
        c.sub.replace(Some(c.registry.changed.connect(move |_| {
            if let Some(c) = w.upgrade() {
                let w = c.this.clone();
                c.dispatcher.mutate_when_idle(move |t| {
                    if let Some(c) = w.upgrade() {
                        c.rebuild(t);
                    }
                });
            }
        })));
        c.rebuild(t);
        c
    }
    pub fn count(&self) -> usize {
        self.slots.borrow().len()
    }
    pub fn slot(&self, index: usize) -> Option<Rc<StatusItemSlot>> {
        self.slots.borrow().get(index).cloned()
    }
    pub fn preferred_width(&self) -> f64 {
        self.slots
            .borrow()
            .iter()
            .filter_map(|s| s.item())
            .map(|i| i.width() as f64 + 2. * INSET)
            .sum()
    }
    fn rebuild(&self, t: &mut SurfaceHierarchy) {
        let mut old = self.slots.take();
        let mut slots = Vec::new();
        for i in self.registry.items() {
            if !i.is_shown() {
                i.unplace(t);
                continue;
            }
            let s = old
                .iter()
                .position(|s| s.item().is_some_and(|w| Rc::ptr_eq(&i, &w)))
                .map(|ix| old.remove(ix))
                .unwrap_or_else(|| StatusItemSlot::new(&i));
            s.bar.borrow_mut().set_checked(i.is_highlighted());
            slots.push(s);
        }
        self.slots.replace(slots);
        drop(old);
        self.width_changed.emit(());
    }
    pub fn bar_changed(&self) {
        self.appearance_changed.emit(());
    }
    pub fn place_items(&self, t: &mut SurfaceHierarchy, origin: PointF, height: f64) {
        let slots = self.slots.borrow().clone();
        let mut cursor = origin.x;
        for slot in slots {
            let Some(i) = slot.item() else {
                continue;
            };
            let x = (cursor + INSET).round();
            let w = i.width() as f64 + 2. * INSET;
            slot.set_geometry(RectF {
                x: x - INSET - origin.x,
                y: 0.,
                width: w,
                height,
            });
            i.place(t, Point::new(x as i32, origin.y.round() as i32));
            cursor = x - INSET + w;
        }
    }
}
impl Drop for StatusItemsView {
    fn drop(&mut self) {
        self.sub.get_mut().take();
        let registry = self.registry.clone();
        self.dispatcher.mutate_when_idle(move |t| {
            for i in registry.items() {
                i.unplace(t);
            }
        });
    }
}
