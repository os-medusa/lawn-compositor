// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source shell/secrets/bluetooth_pairing_dialog.cpp.
use super::secret_dialog::{Frame, Row, RowId};
use lawn_toolkit::{
    base::{
        i18n::{format, tr, trn},
        signal::Signal,
    },
    ui::{
        color_id::ColorId,
        event::{COMPLETION_HINT, TextPurpose},
        label::{Label, TextAlignment},
        text_field::TextField,
    },
};
#[derive(Clone, Default)]
pub struct PairingState {
    pub kind: String,
    pub device: String,
    pub code: String,
    pub entered: u32,
    pub error: String,
}
pub trait PairingBackend {
    fn pairing(&self) -> PairingState;
    fn respond_pairing(&self, accept: bool, code: &str);
    fn cancel_pairing(&self);
    fn clear_error(&self);
    fn set_agent_enabled(&self, enabled: bool);
    fn pairing_changed(&self) -> &Signal<()>;
    fn error_changed(&self) -> &Signal<()>;
}
pub fn text(kind: &str, device: &str) -> String {
    format(
        &tr(match kind {
            "RequestConfirmation" => "Confirm that “{name}” shows this code.",
            "RequestPinCode" => "Enter the PIN for “{name}”.",
            "RequestPasskey" => "Enter the passkey shown on “{name}”.",
            "DisplayPinCode" | "DisplayPasskey" => {
                "Type this code on “{name}”, then press Enter on it."
            }
            "AuthorizeService" => "Allow “{name}” to use this Bluetooth service?",
            _ => "Allow “{name}” to pair with this computer?",
        }),
        &[("name", device)],
    )
}
pub struct BluetoothPairingDialog {
    pub frame: Frame,
    pub code: Label,
    /// Native Toolkit does not expose letter-spacing/wrap-anywhere for Label
    /// in this pinned revision. Supply the original code style to the host.
    pub code_letter_spacing: f64,
    pub entered: Label,
    pub field: TextField,
    pub error: Label,
    kind: String,
}
impl BluetoothPairingDialog {
    pub fn new(state: &PairingState) -> Self {
        let mut code = Label::default();
        code.set_wrap(true);
        code.set_text_alignment(TextAlignment::Center);
        let mut entered = Label::default();
        entered.set_text_alignment(TextAlignment::Center);
        let mut error = Label::default();
        error.set_wrap(true);
        let mut field = TextField::default();
        field.input_hints = COMPLETION_HINT;
        let mut d = Self {
            frame: Frame::default(),
            code,
            code_letter_spacing: 4.,
            entered,
            field,
            error,
            kind: String::new(),
        };
        d.refresh(state);
        d
    }
    pub fn input_required(&self) -> bool {
        matches!(self.kind.as_str(), "RequestPinCode" | "RequestPasskey")
    }
    pub fn display_only(&self) -> bool {
        matches!(self.kind.as_str(), "DisplayPinCode" | "DisplayPasskey")
    }
    pub fn update(&mut self) {
        self.frame.primary_enabled = !self.input_required() || !self.field.text().is_empty();
    }
    pub fn value(&self) -> Option<String> {
        (!self.input_required() || !self.field.text().is_empty())
            .then(|| self.field.text().to_owned())
    }
    pub fn refresh(&mut self, state: &PairingState) {
        self.kind = state.kind.clone();
        self.frame.title.set_text(tr("Bluetooth Pairing Request"));
        self.frame.body.set_text(text(&state.kind, &state.device));
        let service = state.kind == "AuthorizeService";
        self.code.set_text(&state.code);
        self.code.set_font_size(if service { 14. } else { 28. });
        self.code.set_weight(if service { 400 } else { 600 });
        self.code_letter_spacing = if service { 0. } else { 4. };
        self.entered.set_text(trn(
            "{n} digit entered",
            "{n} digits entered",
            u64::from(state.entered),
        ));
        self.entered.set_color(Some(ColorId::DisabledText.into()));
        let passkey = state.kind == "RequestPasskey";
        self.field.placeholder = tr(if passkey { "Passkey" } else { "PIN" });
        self.field.maximum_length = if passkey { 6 } else { 16 };
        self.field.input_purpose = if passkey {
            TextPurpose::Digits
        } else {
            TextPurpose::Normal
        };
        self.error.set_text(&state.error);
        self.error
            .set_color(Some(ColorId::DestructiveAction.into()));
        let visible = [
            !state.code.is_empty(),
            state.kind == "DisplayPasskey" && state.entered > 0,
            self.input_required(),
            !state.error.is_empty(),
        ];
        self.frame.rows = [
            RowId::PairingCode,
            RowId::PairingEntered,
            RowId::PairingField,
            RowId::PairingError,
        ]
        .into_iter()
        .zip(visible)
        .map(|(id, visible)| Row {
            visible,
            ..Row::fill(id)
        })
        .collect();
        self.frame
            .row_labels
            .insert(RowId::PairingCode, self.code.clone());
        self.frame
            .row_labels
            .insert(RowId::PairingEntered, self.entered.clone());
        self.frame
            .row_labels
            .insert(RowId::PairingError, self.error.clone());
        self.frame.cancel = tr(
            if matches!(
                state.kind.as_str(),
                "RequestConfirmation" | "RequestAuthorization"
            ) || service
            {
                "Decline"
            } else {
                "Cancel"
            },
        );
        self.frame.primary_visible = !self.display_only();
        self.frame.primary = tr(if state.kind == "RequestConfirmation" {
            "Confirm"
        } else if self.input_required() {
            "Pair"
        } else {
            "Allow"
        });
        self.frame.focus = self.input_required().then_some(RowId::PairingField);
        self.update();
    }
}
