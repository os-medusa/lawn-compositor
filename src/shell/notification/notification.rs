// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source: shell/notification/notification.{h,cpp}
use crate::shell::common::text_match::to_lower;
use lawn_toolkit::base::json::Value;
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notification {
    pub id: u32,
    pub service: String,
    pub summary: String,
    pub body: String,
    pub app_name: String,
    pub app_icon: String,
    pub desktop_entry: String,
    pub image: String,
    pub actions: Vec<String>,
    pub timeout: i32,
    pub urgency: i32,
    pub value: i32,
    pub created: Option<i64>,
    pub updated: Option<i64>,
}
impl Default for Notification {
    fn default() -> Self {
        Self {
            id: 0,
            service: String::new(),
            summary: String::new(),
            body: String::new(),
            app_name: String::new(),
            app_icon: String::new(),
            desktop_entry: String::new(),
            image: String::new(),
            actions: vec![],
            timeout: -1,
            urgency: 1,
            value: -1,
            created: None,
            updated: None,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Action {
    pub key: String,
    pub label: String,
}
impl Notification {
    pub fn application_key(&self) -> String {
        if !self.desktop_entry.is_empty() {
            self.desktop_entry.clone()
        } else {
            to_lower(&self.app_name)
        }
    }
    pub fn group_key(&self) -> String {
        let k = self.application_key();
        if k.is_empty() {
            self.app_icon.clone()
        } else {
            k
        }
    }
    pub fn action_list(&self) -> Vec<Action> {
        self.actions
            .chunks_exact(2)
            .filter(|p| p[0] != "default")
            .map(|p| Action {
                key: p[0].clone(),
                label: p[1].clone(),
            })
            .collect()
    }
    pub fn has_action(&self, key: &str) -> bool {
        self.actions.iter().any(|a| a == key)
    }
    pub fn to_json(&self) -> Value {
        let mut v = Value::object(vec![]);
        for (k, s) in [
            ("service", &self.service),
            ("summary", &self.summary),
            ("body", &self.body),
            ("appName", &self.app_name),
            ("appIcon", &self.app_icon),
        ] {
            v.insert(k.into(), Value::String(s.clone()));
        }
        if let Some(ms) = self.created {
            v.insert("created".into(), Value::Number(ms as f64));
        }
        if let Some(ms) = self.updated {
            v.insert("updated".into(), Value::Number(ms as f64));
        }
        v.insert(
            "desktopEntry".into(),
            Value::String(self.desktop_entry.clone()),
        );
        v.insert("image".into(), Value::String(self.image.clone()));
        v
    }
    pub fn from_json(v: &Value) -> Self {
        let s = |k: &str| v[k].as_str("").to_owned();
        let n = |k: &str| matches!(v[k], Value::Number(_)).then(|| v[k].to_int(0));
        Self {
            service: s("service"),
            summary: s("summary"),
            body: s("body"),
            app_name: s("appName"),
            app_icon: s("appIcon"),
            desktop_entry: s("desktopEntry"),
            image: s("image"),
            created: n("created"),
            updated: n("updated"),
            ..Default::default()
        }
    }
}
pub(crate) fn now_ms() -> i64 {
    match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        Ok(t) => t.as_millis() as i64,
        Err(e) => -(e.duration().as_millis() as i64),
    }
}
