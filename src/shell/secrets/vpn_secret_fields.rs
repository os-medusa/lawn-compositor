// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source shell/secrets/vpn_secret_fields.cpp.
use lawn_toolkit::base::i18n::tr;
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VpnSecretField {
    pub key: String,
    pub label: String,
    pub secret: bool,
}
pub type Strings = BTreeMap<String, String>;
pub const NOT_SAVED: u32 = 2;
pub const NOT_REQUIRED: u32 = 4;

pub(crate) fn string_flags(data: &Strings, key: &str) -> u32 {
    // The source uses decimal strtoul. Keep its leading sign, whitespace,
    // stopping at the first non-digit, and truncating to uint32_t.
    let value = data
        .get(&format!("{key}-flags"))
        .map(String::as_str)
        .unwrap_or_default();
    let value = value.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let (neg, rest) = if let Some(s) = value.strip_prefix('-') {
        (true, s)
    } else {
        (false, value.strip_prefix('+').unwrap_or(value))
    };
    let mut n = 0u64;
    for b in rest.bytes().take_while(u8::is_ascii_digit) {
        let Some(next) = n
            .checked_mul(10)
            .and_then(|v| v.checked_add(u64::from(b - b'0')))
        else {
            return u32::MAX;
        };
        n = next;
    }
    if neg {
        n.wrapping_neg() as u32
    } else {
        n as u32
    }
}
pub fn vpn_hint_message(hints: &[String]) -> String {
    hints
        .iter()
        .find_map(|hint| hint.strip_prefix("x-vpn-message:"))
        .map(|s| s.trim_matches([' ', '\t', '\r', '\n']).to_owned())
        .unwrap_or_default()
}
fn field(key: &str, label: String) -> VpnSecretField {
    VpnSecretField {
        key: key.to_owned(),
        label,
        secret: true,
    }
}
pub fn vpn_secret_fields(
    service_type: &str,
    data: &Strings,
    hints: &[String],
) -> Vec<VpnSecretField> {
    let value = |key: &str| data.get(key).map(String::as_str).unwrap_or_default();
    let flags = |key| string_flags(data, key);
    let required = |key| flags(key) & NOT_REQUIRED == 0;
    let password = tr("Password");
    let message = vpn_hint_message(hints);
    let mut fields: Vec<_> = hints
        .iter()
        .filter(|hint| !hint.starts_with("x-vpn-message:"))
        .map(|hint| {
            let mut f = field(
                hint,
                if message.is_empty() {
                    password.clone()
                } else {
                    message.clone()
                },
            );
            if let Some(label) = hint.strip_prefix("x-dynamic-challenge-echo:") {
                f.secret = false;
                f.label = label.into();
            } else if let Some(label) = hint.strip_prefix("x-dynamic-challenge:") {
                f.label = label.into();
            } else if hint == "cert-pass" {
                f.label = tr("Private key password");
            } else if hint == "http-proxy-password" {
                f.label = tr("Proxy password");
            }
            f
        })
        .collect();
    if !fields.is_empty() {
        return fields;
    }

    let kind = service_type
        .strip_prefix("org.freedesktop.NetworkManager.")
        .unwrap_or_else(|| service_type.rsplit('.').next().unwrap_or(service_type));
    match kind {
        "openvpn" => {
            let ty = value("connection-type");
            if matches!(ty, "password" | "password-tls") && required("password") {
                fields.push(field("password", password.clone()));
            }
            if matches!(ty, "tls" | "password-tls")
                && data.contains_key("key")
                && required("cert-pass")
            {
                fields.push(field("cert-pass", tr("Private key password")));
            }
            if data.contains_key("proxy-server") && required("http-proxy-password") {
                fields.push(field("http-proxy-password", tr("Proxy password")));
            }
        }
        "l2tp" => {
            let user = value("user-auth-type");
            let machine = value("machine-auth-type");
            if matches!(user, "" | "password") && required("password") {
                fields.push(field("password", password.clone()));
            } else if user == "tls" && required("user-certpass") {
                fields.push(field("user-certpass", tr("Certificate password")));
            }
            if machine == "psk" && required("ipsec-psk") {
                fields.push(field("ipsec-psk", tr("Pre-shared key")));
            } else if machine == "tls" && required("machine-certpass") {
                fields.push(field(
                    "machine-certpass",
                    tr("Machine certificate password"),
                ));
            }
        }
        "vpnc" => {
            if required("Xauth password") {
                fields.push(field("Xauth password", password.clone()));
            }
            if required("IPSec secret") {
                fields.push(field("IPSec secret", tr("Group password")));
            }
        }
        "strongswan" => {
            let method = value("method");
            if method == "agent" || value("secret_type") == "unused" {
                return fields;
            }
            fields.push(field(
                "password",
                match method {
                    "key" => tr("Private key password"),
                    "smartcard" => tr("PIN"),
                    _ => password,
                },
            ));
        }
        "libreswan" => {
            if value("xauthpasswordinputmodes") != "unused" {
                fields.push(field("xauthpassword", password.clone()));
            }
            if value("pskinputmodes") != "unused" {
                fields.push(field("pskvalue", tr("Group password")));
            }
        }
        "fortisslvpn" => {
            if required("password") {
                fields.push(field("password", password));
            }
            if flags("otp") == NOT_SAVED {
                fields.push(VpnSecretField {
                    key: "otp".into(),
                    label: tr("One-time password"),
                    secret: false,
                });
            }
        }
        "openconnect" => {}
        _ if required("password") => fields.push(field("password", password)),
        _ => {}
    }
    fields
}
