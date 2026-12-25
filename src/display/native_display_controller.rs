// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Source DisplayRuntime owner for the existing display delegate, configure
//! controller, native publication, HDR and Night Light/session callbacks.
use super::{
    callback_native_display_delegate::{
        CallbackNativeDisplayDelegate, ConfigureHandler, PowerHandler,
    },
    display_configuration_controller::DisplayConfigurationController,
    display_manager::DisplayManager,
    display_preferences::DisplayPreferences,
    display_topology_coordinator::source_topology_candidate,
    display_types::{ConfigurationResult, DisplayError, DisplayErrorCode},
    native_exact_configuration::NativeColorPowerPolicy,
    native_fallback_configuration::configure_with_fallback,
    native_hdr_runtime::NativeHdrBackendRef,
    native_output_publisher::{NativeOutputPublisher, NativePublisherContext},
    night_light::NightLight,
};
use crate::{
    core::{
        native_session_runtime::NativeBackendSession, native_wayland_globals::NativeWaylandGlobals,
    },
    render::color_transform::ColorTransform,
    session::{
        session_controller::{SessionController, SessionObserverId},
        session_state::{SessionObserver, SessionState},
    },
};
use lawn_toolkit::base::{event_loop::EventLoop, signal::Subscription};
use std::{
    cell::{Cell, RefCell},
    io,
    path::PathBuf,
    rc::{Rc, Weak},
};
fn busy() -> ConfigurationResult {
    ConfigurationResult {
        error: DisplayError {
            code: DisplayErrorCode::Busy,
            message: "Native display policy is busy".into(),
            affected_displays: vec![],
        },
        ..Default::default()
    }
}
pub struct NativeDisplayController {
    pub backend: Rc<NativeBackendSession>,
    pub policy: Rc<RefCell<NativeColorPowerPolicy>>,
    pub publisher: Rc<NativeOutputPublisher>,
    pub controller: Rc<DisplayConfigurationController>,
    pub delegate: Rc<CallbackNativeDisplayDelegate>,
    pub night_light: Rc<NightLight>,
    pub globals: NativeWaylandGlobals,
    manager: Rc<DisplayManager>,
    session: Rc<SessionController>,
    event_loop: Rc<EventLoop>,
    preferences_path: PathBuf,
    observer: RefCell<Option<Rc<dyn SessionObserver>>>,
    observer_id: Cell<Option<SessionObserverId>>,
    _invalidated: Subscription,
}
struct ColorSessionObserver(Weak<NativeDisplayController>);
impl SessionObserver for ColorSessionObserver {
    fn on_session_state_changed(&self, state: SessionState) {
        if let Some(owner) = self.0.upgrade() {
            owner.secure_changed(state.is_blocked());
        }
    }
}
impl NativeDisplayController {
    pub fn new(
        backend: Rc<NativeBackendSession>,
        session: Rc<SessionController>,
        mut publisher_context: NativePublisherContext,
        preferences_path: PathBuf,
        login: bool,
    ) -> io::Result<Rc<Self>> {
        let manager = publisher_context.manager.clone();
        let event_loop = publisher_context.event_loop.clone();
        let snapshot = manager.hardware().ok_or(io::ErrorKind::NotFound)?;
        let globals = NativeWaylandGlobals::from_backend(
            &publisher_context.server,
            &backend,
            &manager,
            &publisher_context.windows,
        )?;
        // Source enables experimental HDR only after color protocol registration.
        // That native protocol is not ported, so this remains false.
        let policy = Rc::new(RefCell::new(NativeColorPowerPolicy {
            secure_scanout: session.is_blocked(),
            experimental_hdr_enabled: false,
            carry_over_while_secure: login,
            ..Default::default()
        }));
        publisher_context.policy = policy.clone();
        let publisher = NativeOutputPublisher::new(publisher_context);
        let configure: ConfigureHandler = Rc::new({
            let backend = Rc::downgrade(&backend);
            let policy = Rc::downgrade(&policy);
            let manager = manager.clone();
            move |request, mode| {
                let (Some(backend), Some(policy)) = (backend.upgrade(), policy.upgrade()) else {
                    return busy();
                };
                let Ok(mut policy) = policy.try_borrow_mut() else {
                    return busy();
                };
                let Some(hardware) = manager.hardware() else {
                    return ConfigurationResult {
                        error: DisplayError {
                            code: DisplayErrorCode::Unavailable,
                            message: "No hardware snapshot".into(),
                            affected_displays: vec![],
                        },
                        ..Default::default()
                    };
                };
                let revision = manager.applied().map_or(0, |a| a.revision);
                let epoch = backend.runtime.topology_epoch();
                configure_with_fallback(
                    &hardware,
                    revision,
                    request,
                    mode,
                    |candidate, phase| policy.configure_exact(&backend, &manager, candidate, phase),
                    || {
                        manager
                            .hardware()
                            .is_some_and(|h| h.topology_generation == hardware.topology_generation)
                            && backend.runtime.topology_epoch() == epoch
                    },
                    // Native route/buffer resource reprobe is not yet available.
                    || false,
                )
            }
        });
        let power: PowerHandler = Rc::new({
            let backend = Rc::downgrade(&backend);
            let policy = Rc::downgrade(&policy);
            let manager = manager.clone();
            let publisher = Rc::downgrade(&publisher);
            move |displays, state| {
                let (Some(backend), Some(policy)) = (backend.upgrade(), policy.upgrade()) else {
                    return busy();
                };
                let Ok(mut policy) = policy.try_borrow_mut() else {
                    return busy();
                };
                let result = policy.set_power(&backend, &manager, displays, state);
                drop(policy);
                if result.succeeded {
                    if let Some(publisher) = publisher.upgrade() {
                        publisher.request_power_color_refresh();
                    }
                }
                result
            }
        });
        let delegate =
            CallbackNativeDisplayDelegate::new(&event_loop, snapshot, Some(configure), Some(power));
        let controller = DisplayConfigurationController::new(
            &event_loop,
            manager.clone(),
            delegate.clone(),
            DisplayPreferences::new(preferences_path.clone()),
        );
        let invalidated = backend.runtime.outputs_invalidated.connect({
            let delegate = Rc::downgrade(&delegate);
            move |_| {
                if let Some(delegate) = delegate.upgrade() {
                    delegate.invalidate_snapshots();
                }
            }
        });
        let this = Rc::new_cyclic(|weak: &Weak<Self>| {
            let weak = weak.clone();
            let night_light = NightLight::new(
                &event_loop,
                Rc::new(move |transform| {
                    if let Some(owner) = weak.upgrade() {
                        owner.set_color_transform(transform);
                    }
                }),
            );
            Self {
                backend,
                policy,
                publisher,
                controller,
                delegate,
                night_light,
                globals,
                manager,
                session,
                event_loop,
                preferences_path,
                observer: RefCell::new(None),
                observer_id: Cell::new(None),
                _invalidated: invalidated,
            }
        });
        let observer: Rc<dyn SessionObserver> = Rc::new(ColorSessionObserver(Rc::downgrade(&this)));
        this.observer_id
            .set(Some(this.session.add_observer(&observer)));
        this.observer.replace(Some(observer));
        Ok(this)
    }
    /// Source initial recovery candidate uses the same preferences and
    /// native topology policy, then the existing display controller runs
    /// TEST_ONLY and commit; publisher is called by applied state only.
    pub fn start_initial(&self) -> Option<String> {
        let hardware = self.manager.hardware()?;
        if hardware.displays.is_empty() {
            return None;
        }
        let revision = self.manager.applied().map_or(0, |a| a.revision);
        let request = source_topology_candidate(
            &hardware,
            revision,
            None,
            &DisplayPreferences::new(self.preferences_path.clone()),
        );
        Some(self.controller.apply(&request, "topology", -1))
    }
    fn refresh_color_later(&self) {
        let publisher = Rc::downgrade(&self.publisher);
        self.event_loop.post(move |_| {
            if let Some(publisher) = publisher.upgrade() {
                publisher.request_power_color_refresh();
            }
        });
    }
    pub fn set_color_transform(&self, transform: ColorTransform) {
        if let Ok(mut policy) = self.policy.try_borrow_mut() {
            let changed = || self.refresh_color_later();
            policy.set_color_transform(
                &NativeHdrBackendRef {
                    backend: &self.backend,
                    manager: &self.manager,
                    color_changed: Some(&changed),
                },
                transform,
            );
        }
    }
    fn secure_changed(self: &Rc<Self>, secure: bool) {
        if let Ok(mut policy) = self.policy.try_borrow_mut() {
            let changed = || self.refresh_color_later();
            policy.set_secure_scanout(
                &NativeHdrBackendRef {
                    backend: &self.backend,
                    manager: &self.manager,
                    color_changed: Some(&changed),
                },
                secure,
            );
        } else {
            // Session policy already applied the secure KMS barrier. Defer
            // its HDR transition until the active transaction releases state.
            let weak = Rc::downgrade(self);
            self.event_loop.post(move |_| {
                if let Some(owner) = weak.upgrade() {
                    owner.secure_changed(secure);
                }
            });
        }
    }
}
impl Drop for NativeDisplayController {
    fn drop(&mut self) {
        if let Some(id) = self.observer_id.take() {
            self.session.remove_observer(id);
        }
    }
}
