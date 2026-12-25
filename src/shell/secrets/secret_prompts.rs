// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source shell/secrets/secret_prompts.cpp. This component is explicitly
// started by the session host, not a development instance.
use super::{
    bluetooth_pairing_dialog::{BluetoothPairingDialog, PairingBackend},
    network_dialogs::{VpnPasswordDialog, WirelessPasswordDialog},
    network_secret_agent::{Kind, NetworkSecretAgent},
    secret_dialog::{Measure, SecretDialog, Zone},
};
use crate::{
    compositor::{fence_watch::SurfaceDispatcher, sub_surface::SurfaceHierarchy},
    wm::window_manager::WindowManager,
};
use lawn_toolkit::{
    base::{event_loop::EventLoop, signal::Subscription},
    ui::keys,
};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DialogKind {
    Wireless,
    Vpn,
    Pairing,
}
struct Slot<T> {
    native: SecretDialog,
    view: Option<T>,
}
impl<T> Slot<T> {
    fn close(&mut self, t: &mut SurfaceHierarchy) {
        self.native.close(t);
        self.view = None;
    }
}
pub struct SecretPrompts {
    this: Weak<Self>,
    dispatcher: SurfaceDispatcher,
    agent: Rc<NetworkSecretAgent>,
    bluetooth: Option<Rc<dyn PairingBackend>>,
    wireless: RefCell<Slot<WirelessPasswordDialog>>,
    vpn: RefCell<Slot<VpnPasswordDialog>>,
    pairing: RefCell<Slot<BluetoothPairingDialog>>,
    started: Cell<bool>,
    pairing_lifetime: Cell<u64>,
    subscriptions: RefCell<Vec<Subscription>>,
}
impl SecretPrompts {
    pub fn new(
        dispatcher: SurfaceDispatcher,
        manager: Rc<WindowManager>,
        ev: Rc<EventLoop>,
        zone: Zone,
        measure: Measure,
        agent: Rc<NetworkSecretAgent>,
        bluetooth: Option<Rc<dyn PairingBackend>>,
    ) -> Rc<Self> {
        let make = || {
            SecretDialog::new(
                dispatcher.clone(),
                manager.clone(),
                ev.clone(),
                zone.clone(),
                measure.clone(),
            )
        };
        let wireless = RefCell::new(Slot {
            native: make(),
            view: None,
        });
        let vpn = RefCell::new(Slot {
            native: make(),
            view: None,
        });
        let pairing = RefCell::new(Slot {
            native: make(),
            view: None,
        });
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            dispatcher,
            agent,
            bluetooth,
            wireless,
            vpn,
            pairing,
            started: Cell::new(false),
            pairing_lifetime: Cell::new(0),
            subscriptions: Default::default(),
        })
    }
    pub fn start(&self) {
        if self.started.replace(true) {
            return;
        }
        self.agent.register_service();
        let weak = self.this.clone();
        self.subscriptions
            .borrow_mut()
            .push(self.agent.request_changed.connect(move |_| {
                if let Some(s) = weak.upgrade() {
                    let weak = s.this.clone();
                    s.dispatcher.mutate_when_idle(move |t| {
                        if let Some(s) = weak.upgrade() {
                            s.network_request_changed(t);
                        }
                    });
                }
            }));
        if let Some(bluetooth) = &self.bluetooth {
            let weak = self.this.clone();
            self.subscriptions
                .borrow_mut()
                .push(bluetooth.pairing_changed().connect(move |_| {
                    if let Some(s) = weak.upgrade() {
                        let weak = s.this.clone();
                        s.dispatcher.mutate_when_idle(move |t| {
                            if let Some(s) = weak.upgrade() {
                                s.pairing_changed(t);
                            }
                        });
                    }
                }));
            let weak = self.this.clone();
            self.subscriptions
                .borrow_mut()
                .push(bluetooth.error_changed().connect(move |_| {
                    if let Some(s) = weak.upgrade() {
                        let weak = s.this.clone();
                        s.dispatcher.mutate_when_idle(move |t| {
                            if let Some(s) = weak.upgrade() {
                                s.refresh_pairing(t);
                            }
                        });
                    }
                }));
            bluetooth.set_agent_enabled(true);
        }
        let weak = self.this.clone();
        self.dispatcher.mutate_when_idle(move |t| {
            if let Some(s) = weak.upgrade() {
                s.network_request_changed(t);
                s.pairing_changed(t);
            }
        });
    }
    fn dismiss_callback(&self, kind: DialogKind, id: u64) -> Rc<dyn Fn()> {
        let weak = self.this.clone();
        Rc::new(move || {
            if let Some(s) = weak.upgrade() {
                let weak = s.this.clone();
                s.dispatcher.mutate_when_idle(move |t| {
                    if let Some(s) = weak.upgrade().filter(|s| s.dialog_id(kind) == Some(id)) {
                        s.dismiss(t, kind);
                    }
                });
            }
        })
    }
    fn dialog_id(&self, kind: DialogKind) -> Option<u64> {
        match kind {
            DialogKind::Wireless => self.wireless.borrow().view.as_ref().map(|v| v.id()),
            DialogKind::Vpn => self.vpn.borrow().view.as_ref().map(|v| v.id()),
            DialogKind::Pairing => self
                .pairing
                .borrow()
                .view
                .as_ref()
                .map(|_| self.pairing_lifetime.get()),
        }
    }
    fn network_request_changed(&self, t: &mut SurfaceHierarchy) {
        let Some(prompt) = self.agent.prompt() else {
            self.wireless.borrow_mut().close(t);
            self.vpn.borrow_mut().close(t);
            return;
        };
        if prompt.kind == Kind::VpnSecrets {
            self.wireless.borrow_mut().close(t);
            let mut slot = self.vpn.borrow_mut();
            let Slot { native, view } = &mut *slot;
            let view = view.get_or_insert_with(|| VpnPasswordDialog::new(&prompt));
            if view.id() != prompt.id {
                view.request_changed(&prompt);
            }
            native.open(
                t,
                &view.frame,
                self.dismiss_callback(DialogKind::Vpn, prompt.id),
            );
            if let Some(w) = native.window() {
                w.set_close_callback(Some(self.dismiss_callback(DialogKind::Vpn, prompt.id)));
            }
        } else {
            self.vpn.borrow_mut().close(t);
            let mut slot = self.wireless.borrow_mut();
            let Slot { native, view } = &mut *slot;
            let view = view.get_or_insert_with(|| WirelessPasswordDialog::new(&prompt));
            if view.id() != prompt.id {
                view.request_changed(&prompt);
            }
            native.open(
                t,
                &view.frame,
                self.dismiss_callback(DialogKind::Wireless, prompt.id),
            );
            if let Some(w) = native.window() {
                w.set_close_callback(Some(self.dismiss_callback(DialogKind::Wireless, prompt.id)));
            }
        }
    }
    fn pairing_changed(&self, t: &mut SurfaceHierarchy) {
        let Some(b) = &self.bluetooth else {
            return;
        };
        let state = b.pairing();
        if state.kind.is_empty() {
            self.pairing.borrow_mut().close(t);
            return;
        }
        if self.pairing.borrow().native.is_open() {
            self.refresh_pairing(t);
            return;
        }
        b.clear_error();
        let state = b.pairing();
        self.pairing_lifetime
            .set(self.pairing_lifetime.get().wrapping_add(1));
        let mut slot = self.pairing.borrow_mut();
        let Slot { native, view } = &mut *slot;
        let v = BluetoothPairingDialog::new(&state);
        native.open(
            t,
            &v.frame,
            self.dismiss_callback(DialogKind::Pairing, self.pairing_lifetime.get()),
        );
        *view = Some(v);
    }
    fn refresh_pairing(&self, t: &mut SurfaceHierarchy) {
        let Some(b) = &self.bluetooth else {
            return;
        };
        let mut slot = self.pairing.borrow_mut();
        let Slot { native, view } = &mut *slot;
        if let Some(v) = view {
            v.refresh(&b.pairing());
            native.refresh(t, &v.frame);
        }
    }
    pub fn retranslate(&self, t: &mut SurfaceHierarchy) {
        self.agent.retranslate();
        if let Some(prompt) = self.agent.prompt() {
            let mut slot = self.wireless.borrow_mut();
            let Slot { native, view } = &mut *slot;
            if let Some(v) = view {
                v.retranslate(&prompt);
                native.refresh(t, &v.frame);
            }
            drop(slot);
            let mut slot = self.vpn.borrow_mut();
            let Slot { native, view } = &mut *slot;
            if let Some(v) = view {
                v.retranslate(&prompt);
                native.refresh(t, &v.frame);
            }
        }
        self.refresh_pairing(t);
    }
    pub fn with_wireless<R>(
        &self,
        f: impl FnOnce(&SecretDialog, &WirelessPasswordDialog) -> R,
    ) -> Option<R> {
        let slot = self.wireless.borrow();
        Some(f(&slot.native, slot.view.as_ref()?))
    }
    pub fn with_vpn<R>(&self, f: impl FnOnce(&SecretDialog, &VpnPasswordDialog) -> R) -> Option<R> {
        let slot = self.vpn.borrow();
        Some(f(&slot.native, slot.view.as_ref()?))
    }
    pub fn with_pairing<R>(
        &self,
        f: impl FnOnce(&SecretDialog, &BluetoothPairingDialog) -> R,
    ) -> Option<R> {
        let slot = self.pairing.borrow();
        Some(f(&slot.native, slot.view.as_ref()?))
    }
    pub fn edit_wireless(&self, f: impl FnOnce(&mut WirelessPasswordDialog)) -> bool {
        let mut slot = self.wireless.borrow_mut();
        if let Some(v) = &mut slot.view {
            f(v);
            v.update();
            true
        } else {
            false
        }
    }
    pub fn edit_vpn(&self, f: impl FnOnce(&mut VpnPasswordDialog)) -> bool {
        let mut slot = self.vpn.borrow_mut();
        if let Some(v) = &mut slot.view {
            f(v);
            v.update();
            true
        } else {
            false
        }
    }
    pub fn edit_pairing(&self, f: impl FnOnce(&mut BluetoothPairingDialog)) -> bool {
        let mut slot = self.pairing.borrow_mut();
        if let Some(v) = &mut slot.view {
            f(v);
            v.update();
            true
        } else {
            false
        }
    }
    pub fn accept(&self, kind: DialogKind) -> bool {
        // Release field/model borrows before responding: requestChanged may
        // synchronously switch to another view or close the current one.
        match kind {
            DialogKind::Wireless => {
                let value = self.wireless.borrow().view.as_ref().and_then(|v| v.value());
                if let Some(value) = value {
                    self.agent.respond(value);
                    return true;
                }
            }
            DialogKind::Vpn => {
                let values = self.vpn.borrow().view.as_ref().and_then(|v| v.values());
                if let Some(values) = values {
                    self.agent.respond_fields(values);
                    return true;
                }
            }
            DialogKind::Pairing => {
                let value = self
                    .pairing
                    .borrow()
                    .view
                    .as_ref()
                    .filter(|v| v.frame.primary_visible)
                    .and_then(|v| v.value());
                if let Some(value) = value
                    && let Some(b) = &self.bluetooth
                {
                    b.respond_pairing(true, &value);
                    return true;
                }
            }
        }
        false
    }
    pub fn dismiss(&self, t: &mut SurfaceHierarchy, kind: DialogKind) {
        match kind {
            DialogKind::Wireless => {
                if self.wireless.borrow().native.is_open() {
                    self.wireless.borrow_mut().close(t);
                    if self.agent.pending() {
                        self.agent.cancel();
                    }
                }
            }
            DialogKind::Vpn => {
                if self.vpn.borrow().native.is_open() {
                    self.vpn.borrow_mut().close(t);
                    if self.agent.pending() {
                        self.agent.cancel();
                    }
                }
            }
            DialogKind::Pairing => {
                if self.pairing.borrow().native.is_open() {
                    self.pairing.borrow_mut().close(t);
                    if let Some(b) = &self.bluetooth
                        && !b.pairing().kind.is_empty()
                    {
                        b.cancel_pairing();
                    }
                }
            }
        }
    }
    pub fn shortcut(
        &self,
        t: &mut SurfaceHierarchy,
        kind: DialogKind,
        key: u32,
        modifiers: u32,
    ) -> bool {
        if key == keys::ESCAPE && modifiers == 0 && self.dialog_id(kind).is_some() {
            self.dismiss(t, kind);
            true
        } else {
            false
        }
    }
}
impl Drop for SecretPrompts {
    fn drop(&mut self) {
        self.subscriptions.get_mut().clear();
        if self.started.get() {
            self.agent.shutdown();
        }
        // Native windows are dropped when the slots are dropped. The
        // agent itself settles unanswered network calls on its owner drop.
        if self.started.get()
            && let Some(b) = &self.bluetooth
        {
            b.set_agent_enabled(false);
        }
    }
}
