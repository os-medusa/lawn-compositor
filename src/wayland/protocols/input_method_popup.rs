// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use super::{
    input_method::input_popup_position,
    input_method_relay::{
        InputMethodManager, NativeMethod,
        protocol::zwp_input_popup_surface_v2::ZwpInputPopupSurfaceV2,
    },
};
use crate::{
    compositor::{
        sub_surface::{SurfaceHierarchy, SurfaceId},
        surface_observer::{ObserverId, SurfaceObserver},
    },
    scene::node::NodeRef,
};
use lawn_toolkit::base::geometry::Rect;
use std::{
    cell::Cell,
    rc::{Rc, Weak},
};
use wayland_server::{Resource, Weak as WlWeak, backend::ObjectId};
pub(super) struct Popup {
    relay: Weak<InputMethodManager>,
    resource: WlWeak<ZwpInputPopupSurfaceV2>,
    surface: Cell<Option<(SurfaceId, ObserverId)>>,
    method: ObjectId,
    sent_rectangle: Cell<Option<Rect>>,
}
impl Popup {
    pub fn new(
        relay: &Rc<InputMethodManager>,
        resource: &ZwpInputPopupSurfaceV2,
        tree: &mut SurfaceHierarchy,
        surface: SurfaceId,
        method: &NativeMethod,
    ) -> Option<Rc<Self>> {
        if tree.has_role(surface) {
            return None;
        }
        let popup = Rc::new(Self {
            relay: Rc::downgrade(relay),
            resource: resource.downgrade(),
            surface: Cell::new(None),
            method: method.id(),
            sent_rectangle: Cell::new(None),
        });
        let observer: Rc<dyn SurfaceObserver> = popup.clone();
        let id = tree.add_surface_observer(surface, &observer)?;
        tree.set_has_other_role(surface, true);
        popup.surface.set(Some((surface, id)));
        Some(popup)
    }
    pub fn method(&self) -> &ObjectId {
        &self.method
    }
    pub fn id(&self) -> ObjectId {
        self.resource.id()
    }
    pub fn cleanup(&self, tree: &mut SurfaceHierarchy) {
        if let Some((surface, id)) = self.surface.take() {
            tree.remove_surface_observer(surface, id);
            tree.set_hidden(surface, true);
            if tree.surface(surface).is_some() {
                tree.reparent_surface_node(surface, None);
            }
        }
    }
    pub fn update(
        &self,
        tree: &mut SurfaceHierarchy,
        visible: bool,
        popup_layer: Option<&NodeRef>,
        rectangle: Option<Rect>,
        target: Option<SurfaceId>,
        placement_area: impl FnOnce(Rect) -> Rect,
    ) {
        let Some((surface, _)) = self.surface.get() else {
            return;
        };
        let origin = target
            .and_then(|id| tree.surface_node(id))
            .and_then(|node| node.with(|node| node.absolute_position()))
            .unwrap_or_default();
        tree.set_hidden(surface, !visible);
        if self.surface.get().is_none() || tree.surface(surface).is_none() {
            return;
        }
        tree.reparent_surface_node(surface, if visible { popup_layer } else { None });
        if !visible {
            self.sent_rectangle.set(None);
            return;
        }
        let Some(size) = tree.surface(surface).map(|s| s.content_size()) else {
            return;
        };
        let caret = rectangle.unwrap_or_default().translated(origin.x, origin.y);
        let area = if rectangle.is_some() {
            placement_area(caret)
        } else {
            Rect::default()
        };
        let position = input_popup_position(caret, size, area);
        tree.set_surface_position(surface, position);
        let relative = caret.translated(position.x.saturating_neg(), position.y.saturating_neg());
        if rectangle.is_some()
            && self.surface.get().is_some()
            && self.sent_rectangle.get() != Some(relative)
        {
            self.sent_rectangle.set(Some(relative));
            if let Ok(resource) = self.resource.upgrade() {
                resource.text_input_rectangle(
                    relative.x(),
                    relative.y(),
                    relative.width(),
                    relative.height(),
                );
            }
        }
    }
}
impl SurfaceObserver for Popup {
    fn on_surface_destroying(&self, _: &mut SurfaceHierarchy, _: SurfaceId) {
        self.surface.set(None);
    }
    fn on_surface_commit(&self, tree: &mut SurfaceHierarchy, _: SurfaceId) {
        if let Some(relay) = self.relay.upgrade() {
            relay.update_popups(tree);
        }
    }
}
