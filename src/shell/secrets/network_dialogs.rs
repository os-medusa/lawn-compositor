// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source shell/secrets/network_dialogs.cpp; reuse pinned Toolkit TextField.
use super::{
    network_secret_agent::{Field, Kind, Prompt},
    secret_dialog::{Frame, Row, RowId, SPACING},
    secret_store::Secrets,
};
use lawn_toolkit::{
    base::i18n::{format, tr},
    ui::{
        event::SENSITIVE_DATA_HINT,
        label::Label,
        text_field::{EchoMode, TextField},
    },
};
use std::rc::Rc;
fn printable(s: &str) -> bool {
    s.bytes().all(|c| (0x20..=0x7e).contains(&c))
}
fn hexadecimal(s: &str) -> bool {
    s.bytes().all(|c| c.is_ascii_hexdigit())
}
pub fn acceptable(kind: Kind, text: &str) -> bool {
    let length = text.len();
    match kind {
        Kind::WepKey => {
            (printable(text) && matches!(length, 5 | 13))
                || (hexadecimal(text) && matches!(length, 10 | 26))
        }
        Kind::WpaPassword => {
            (printable(text) && (8..=63).contains(&length)) || (hexadecimal(text) && length == 64)
        }
        _ => !text.is_empty() && !text.contains('\n'),
    }
}
pub fn intermediate(kind: Kind, text: &str) -> bool {
    let length = text.len();
    match kind {
        Kind::WepKey => printable(text) && (length <= 13 || (hexadecimal(text) && length <= 26)),
        Kind::WpaPassword => {
            printable(text) && (length <= 63 || (hexadecimal(text) && length == 64))
        }
        _ => !text.contains('\n'),
    }
}
pub fn wireless_title(kind: Kind) -> String {
    tr(match kind {
        Kind::PrivateKeyPassword => "Private Key Password Required",
        Kind::WepKey | Kind::WpaPassword => "Wi-Fi Password Required",
        _ => "Network Authentication Required",
    })
}
pub fn wireless_text(prompt: &Prompt) -> String {
    let name = &prompt.connection_name;
    if prompt.retry {
        format(
            &tr("The password for “{name}” was not accepted. Try again."),
            &[("name", name)],
        )
    } else if prompt.kind == Kind::WepKey {
        format(&tr("Enter the WEP key for “{name}”."), &[("name", name)])
    } else if !prompt.identity.is_empty() {
        format(
            &tr("Enter the password of {identity} for “{name}”."),
            &[("identity", &prompt.identity), ("name", name)],
        )
    } else {
        format(&tr("Enter the password for “{name}”."), &[("name", name)])
    }
}
fn secret_field(value: &str) -> TextField {
    let mut field = TextField::new(value);
    field.set_echo_mode(EchoMode::Password);
    field.set_password_character("●");
    field.input_hints = SENSITIVE_DATA_HINT;
    field.select_by_mouse = true;
    field
}
fn show_row() -> Row {
    Row {
        id: RowId::ShowPassword,
        spacing: SPACING - 8.,
        fill_width: false,
        visible: true,
    }
}
pub struct WirelessPasswordDialog {
    pub field: TextField,
    pub frame: Frame,
    pub show_password: bool,
    pub show_text: String,
    kind: Kind,
    id: u64,
}
impl WirelessPasswordDialog {
    pub fn new(prompt: &Prompt) -> Self {
        let mut d = Self {
            field: secret_field(""),
            frame: Frame::default(),
            show_password: false,
            show_text: tr("Show password"),
            kind: prompt.kind,
            id: prompt.id,
        };
        d.frame.rows = vec![Row::fill(RowId::Wireless), show_row()];
        d.frame.focus = Some(RowId::Wireless);
        d.request_changed(prompt);
        d
    }
    pub fn id(&self) -> u64 {
        self.id
    }
    pub fn request_changed(&mut self, prompt: &Prompt) {
        self.id = prompt.id;
        self.kind = prompt.kind;
        // The source clears the same field and resets echo on every new request.
        self.field.set_text("");
        self.set_show_password(false);
        let kind = self.kind;
        self.field
            .set_validator(Some(Rc::new(move |s| intermediate(kind, s))));
        self.retranslate(prompt);
    }
    pub fn set_show_password(&mut self, show: bool) {
        self.show_password = show;
        self.field.set_echo_mode(if show {
            EchoMode::Normal
        } else {
            EchoMode::Password
        });
    }
    pub fn update(&mut self) {
        self.frame.primary_enabled = acceptable(self.kind, self.field.text());
    }
    pub fn value(&self) -> Option<String> {
        acceptable(self.kind, self.field.text()).then(|| self.field.text().to_owned())
    }
    pub fn retranslate(&mut self, prompt: &Prompt) {
        self.frame.title.set_text(wireless_title(prompt.kind));
        self.frame.body.set_text(wireless_text(prompt));
        self.frame.cancel = tr("Cancel");
        self.frame.primary = tr("Connect");
        self.show_text = tr("Show password");
        self.frame
            .row_labels
            .insert(RowId::ShowPassword, Label::new(self.show_text.clone()));
        self.field.placeholder = tr(if prompt.kind == Kind::WepKey {
            "WEP key"
        } else {
            "Password"
        });
        self.update();
    }
}
pub fn vpn_text(prompt: &Prompt) -> String {
    if !prompt.message.is_empty() {
        prompt.message.clone()
    } else if prompt.retry {
        format(
            &tr("Signing in to “{name}” failed. Try again."),
            &[("name", &prompt.connection_name)],
        )
    } else {
        format(
            &tr("Enter the password for “{name}”."),
            &[("name", &prompt.connection_name)],
        )
    }
}
pub struct VpnPasswordDialog {
    pub fields: Vec<TextField>,
    info: Vec<Field>,
    pub frame: Frame,
    pub show_password: bool,
    pub show_text: String,
    id: u64,
}
impl VpnPasswordDialog {
    pub fn new(prompt: &Prompt) -> Self {
        let mut d = Self {
            fields: vec![],
            info: vec![],
            frame: Frame::default(),
            show_password: false,
            show_text: tr("Show password"),
            id: prompt.id,
        };
        d.request_changed(prompt);
        d
    }
    pub fn id(&self) -> u64 {
        self.id
    }
    pub fn request_changed(&mut self, prompt: &Prompt) {
        self.id = prompt.id;
        self.show_password = false;
        self.info = prompt.fields.clone();
        self.fields = self
            .info
            .iter()
            .map(|info| {
                let mut field = secret_field(&info.value);
                field.placeholder = info.label.clone();
                field
            })
            .collect();
        self.frame.rows = self
            .fields
            .iter()
            .enumerate()
            .map(|(i, _)| Row {
                id: RowId::VpnField(i),
                spacing: if i == 0 { SPACING } else { 8. },
                fill_width: true,
                visible: true,
            })
            .collect();
        self.frame.rows.push(show_row());
        self.frame.focus = self
            .fields
            .iter()
            .position(|f| f.text().is_empty())
            .or_else(|| (!self.fields.is_empty()).then_some(0))
            .map(RowId::VpnField);
        self.set_show_password(false);
        self.retranslate(prompt);
    }
    pub fn set_show_password(&mut self, show: bool) {
        self.show_password = show;
        for (f, info) in self.fields.iter_mut().zip(&self.info) {
            f.set_echo_mode(if info.secret && !show {
                EchoMode::Password
            } else {
                EchoMode::Normal
            });
        }
    }
    fn complete(&self) -> bool {
        !self.fields.is_empty() && self.fields.iter().all(|f| !f.text().is_empty())
    }
    pub fn update(&mut self) {
        self.frame.primary_enabled = self.complete();
    }
    pub fn values(&self) -> Option<Secrets> {
        self.complete().then(|| {
            self.fields
                .iter()
                .zip(&self.info)
                .map(|(f, i)| (i.key.clone(), f.text().to_owned()))
                .collect()
        })
    }
    pub fn retranslate(&mut self, prompt: &Prompt) {
        self.frame.title.set_text(tr("VPN Password Required"));
        self.frame.body.set_text(vpn_text(prompt));
        self.frame.primary = tr("Connect");
        self.frame.cancel = tr("Cancel");
        self.show_text = tr("Show password");
        self.frame
            .row_labels
            .insert(RowId::ShowPassword, Label::new(self.show_text.clone()));
        if prompt.fields.len() == self.info.len() {
            for (field, (info, new)) in self
                .fields
                .iter_mut()
                .zip(self.info.iter_mut().zip(&prompt.fields))
            {
                info.label = new.label.clone();
                field.placeholder = new.label.clone();
            }
        }
        self.update();
    }
}
