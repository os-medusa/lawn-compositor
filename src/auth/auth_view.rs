// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! Model for AuthScreen's widget enablement, reader hint, user picker and
//! minute clock. A rendering owner still has to draw and route input.
pub mod grid;
pub mod password_field;
use super::auth_controller::{AuthController, Event};
use grid::{GridAction, UserGrid};
use lawn_toolkit::base::{
    i18n::tr,
    locale::{CalendarDate, ClockTime},
    signal::Subscription,
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};
pub struct AuthScreen {
    controller: Rc<AuthController>,
    grid: RefCell<UserGrid>,
    password_revealed: Cell<bool>,
    blocked: Cell<bool>,
    picker_open: Cell<bool>,
    subscription: RefCell<Option<Subscription>>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthenticationLook {
    pub prompt_text: String,
    pub prompt_visible: bool,
    pub password_enabled: bool,
    pub response_secret: bool,
    pub placeholder: String,
    pub choices_enabled: bool,
    pub message: String,
    pub message_active: bool,
    pub message_error: bool,
    pub reader_hint: String,
    pub password_collapsed: bool,
    pub reader_animated: bool,
}
/// Pattern/value pair for Toolkit's native ICU formatter. The current base
/// build omits Toolkit's native-locale feature; don't approximate localized
/// names with hardcoded English.
pub struct ClockTick {
    pub date: CalendarDate,
    pub date_pattern: &'static str,
    pub time: ClockTime,
    pub time_pattern: &'static str,
    pub next_tick: Option<Duration>,
}
impl AuthScreen {
    pub fn new(controller: Rc<AuthController>) -> Rc<Self> {
        let mut grid = UserGrid::default();
        grid.set_users(controller.user_logins().len());
        grid.set_current_index(controller.user_index());
        let a = Rc::new(Self {
            controller,
            grid: grid.into(),
            password_revealed: Default::default(),
            blocked: Default::default(),
            picker_open: Default::default(),
            subscription: Default::default(),
        });
        let weak = Rc::downgrade(&a);
        a.subscription
            .replace(Some(a.controller.subscribe(move |event| {
                if let Some(a) = weak.upgrade() {
                    match event {
                        Event::PasswordAsked => a.reveal_password(),
                        Event::UsersChanged => {
                            a.grid
                                .borrow_mut()
                                .set_users(a.controller.user_logins().len());
                            if !a.can_switch_user() {
                                a.set_picker_open(false);
                            }
                        }
                        Event::UserChanged => a
                            .grid
                            .borrow_mut()
                            .set_current_index(a.controller.user_index()),
                        Event::StateChanged if !a.can_switch_user() => a.set_picker_open(false),
                        _ => {}
                    }
                }
            })));
        a
    }
    pub fn set_blocked(&self, blocked: bool) {
        self.blocked.set(blocked);
    }
    pub fn reveal_password(&self) {
        self.password_revealed.set(true);
    }
    pub fn can_switch_user(&self) -> bool {
        self.controller.can_pick_user() && !self.controller.busy() && !self.controller.succeeded()
    }
    pub fn set_picker_open(&self, open: bool) {
        if self.picker_open.get() != open && (!open || self.can_switch_user()) {
            self.picker_open.set(open);
            if open {
                self.grid.borrow_mut().reset();
            }
        }
    }
    pub fn grid_size(
        &self,
        width: f64,
        first_label_height: f64,
    ) -> lawn_toolkit::base::geometry::SizeF {
        self.grid.borrow().size_for(width, first_label_height)
    }
    pub fn grid_layout(
        &self,
        width: f64,
        first_label_height: f64,
    ) -> Vec<lawn_toolkit::base::geometry::RectF> {
        self.grid.borrow().layout(width, first_label_height)
    }
    pub fn activate_tile(&self, index: usize) -> bool {
        if !self.picker_open() || index >= self.controller.user_logins().len() {
            return false;
        }
        self.controller.set_user_index(index);
        self.set_picker_open(false);
        true
    }
    pub fn picker_key(&self, keysym: u32, width: f64) -> bool {
        if !self.picker_open() {
            return false;
        }
        let action = self.grid.borrow_mut().key(keysym, width);
        match action {
            GridAction::Ignored => false,
            GridAction::Handled => true,
            GridAction::Cancel => {
                self.set_picker_open(false);
                true
            }
            GridAction::Activate(index) => {
                if let Some(i) = index {
                    self.controller.set_user_index(i);
                }
                self.set_picker_open(false);
                true
            }
        }
    }
    pub fn picker_open(&self) -> bool {
        self.picker_open.get()
    }
    /// Supplies only presentation flags; the editor owns text, not the screen.
    pub fn field_policy(&self) -> password_field::FieldPolicy {
        let prompt = self.controller.prompt();
        let waiting = prompt.is_some();
        password_field::FieldPolicy {
            enabled: (!self.controller.busy() && !self.controller.succeeded()) || waiting,
            interactive: self.controller.interactive(),
            waiting,
            secret: prompt.as_ref().is_none_or(|p| p.secret),
        }
    }
    pub fn appearance(&self) -> AuthenticationLook {
        let c = &self.controller;
        let prompt = c.prompt();
        let prompt_text = prompt.as_ref().map(|p| p.text.clone()).unwrap_or_default();
        let enabled = !c.busy() && !c.succeeded();
        let policy = self.field_policy();
        let present = prompt.is_some();
        let offered = c.fingerprint_offered();
        let locked = c.fingerprint_locked_out();
        let collapsed = offered && !locked && !self.password_revealed.get();
        AuthenticationLook {
            prompt_visible: present && !prompt_text.is_empty(),
            prompt_text,
            password_enabled: policy.enabled,
            response_secret: policy.secret,
            placeholder: tr(if !c.interactive() {
                "Enter Password"
            } else if present {
                "Enter Response"
            } else {
                "Continue"
            }),
            choices_enabled: enabled,
            message: if c.failed() {
                c.error_message()
            } else {
                c.notice_text()
            },
            message_active: c.failed() || c.busy(),
            message_error: c.failed() || c.notice_is_error(),
            reader_hint: if !offered {
                String::new()
            } else {
                tr(if locked {
                    "Password Required"
                } else {
                    "Fingerprint or Password"
                })
            },
            password_collapsed: collapsed,
            reader_animated: self.blocked.get(),
        }
    }
    /// Takes local wall time from the clock owner. Timer runs only when blocked;
    /// sleep/wake never derives displayed wall time from monotonic elapsed time.
    pub fn tick(
        &self,
        date: CalendarDate,
        local: ClockTime,
        format: Option<bool>,
        locale_uses_twenty_four: bool,
    ) -> ClockTick {
        let twenty_four = format.unwrap_or(locale_uses_twenty_four);
        let hour = if twenty_four {
            local.hour
        } else {
            (local.hour + 11) % 12 + 1
        };
        let delay = self.blocked.get().then(|| {
            Duration::from_millis(
                (60000 - local.second * 1000 - local.millisecond + 20).max(0) as u64,
            )
        });
        ClockTick {
            date,
            date_pattern: "ddd MMM d",
            time: ClockTime {
                hour,
                minute: local.minute,
                ..Default::default()
            },
            time_pattern: if twenty_four { "HH:mm" } else { "H:mm" },
            next_tick: delay,
        }
    }
    /// UnlockPrompt::keyPress. No mouse path to acceptance. Does not install
    /// a real lock handler; controller enforces policy and one-shot success.
    pub fn unlock_key(&self, keysym: u32, repeat: bool) -> bool {
        if !self.blocked.get()
            || self.controller.password_required()
            || repeat
            || !matches!(keysym, 0xff0d | 0xff8d)
        {
            return false;
        }
        self.controller.unlock_without_password();
        true
    }
}
