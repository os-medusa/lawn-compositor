// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
// Original displayctl.cpp command, wire tuple and operation/preview semantics.
use super::displayctl_hdr::{color_details, hdr_command, preview_color};
use crate::ipc::display_dbus_types as wire;
use futures_lite::{StreamExt, future::race};
use lawn_toolkit::base::{
    dbus::{Connection, MatchRule, MessageStream, Reply},
    json::Value,
};
use std::{
    io::Write,
    os::fd::AsFd,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
const PATH: &str = "/org/cutefish/DisplayConfig1";
const IFACE: &str = "org.cutefish.DisplayConfig1";
fn obj<const N: usize>(m: [(&str, Value); N]) -> Value {
    Value::object(m.into_iter().map(|(k, v)| (k.into(), v)).collect())
}
fn s(v: &str) -> Value {
    Value::String(v.into())
}
fn n(v: i32) -> Value {
    Value::Number(v as f64)
}
fn b(v: bool) -> Value {
    Value::Bool(v)
}
pub fn state_json(state: &wire::State) -> Value {
    let physical = state
        .4
        .iter()
        .map(|d| {
            obj([
                ("connector", s(&d.4)),
                ("id", s(&d.0)),
                ("make", s(&d.8)),
                ("model", s(&d.9)),
                (
                    "modes",
                    Value::Array(
                        d.15.iter()
                            .map(|m| {
                                obj([
                                    ("current", b(m.8)),
                                    ("height", n(m.1)),
                                    ("name", s(&m.9)),
                                    ("preferred", b(m.7)),
                                    ("refreshMilliHz", n(m.2)),
                                    ("width", n(m.0)),
                                ])
                            })
                            .collect(),
                    ),
                ),
                ("persistentKey", s(&d.1)),
            ])
        })
        .collect();
    let logical = state
        .5
        .iter()
        .map(|d| {
            obj([
                ("height", n(d.6)),
                ("id", s(&d.0)),
                ("name", s(&d.1)),
                ("primary", b(d.13)),
                ("rotation", n(d.12 as i32)),
                ("scale120", n(d.11 as i32)),
                ("width", n(d.5)),
                ("x", n(d.3)),
                ("y", n(d.4)),
            ])
        })
        .collect();
    obj([
        ("appliedRevision", s(&state.3.to_string())),
        ("instanceId", s(&state.0)),
        ("logicalDisplays", Value::Array(logical)),
        ("physicalDisplays", Value::Array(physical)),
        ("previewDeadlineMs", s(&state.8.to_string())),
        ("previewToken", s(&state.7)),
        ("seatId", s(&state.1)),
        ("topologyGeneration", s(&state.2.to_string())),
    ])
}
fn int(value: &Value, default: i32) -> i32 {
    let v = value.to_double(f64::NAN);
    if v.is_finite() && v == v.trunc() && v >= i32::MIN as f64 && v <= i32::MAX as f64 {
        v as i32
    } else {
        default
    }
}
fn unsigned(v: &Value) -> u64 {
    if let Value::String(s) = v {
        return lawn_toolkit::base::strings::to_number(s, 10).unwrap_or(0);
    }
    let n = v.to_double(-1.);
    if n >= 0. && n < 18446744073709551616. && n == n.trunc() {
        n as u64
    } else {
        0
    }
}
pub fn parse_configuration(text: &str) -> Option<wire::Configuration> {
    let root = Value::parse(text)?;
    let displays = root["displays"]
        .to_array()
        .iter()
        .map(|item| {
            let m = &item["mode"];
            (
                item["id"].as_str("").into(),
                item["enabled"].to_bool(true),
                (
                    int(&m["width"], 0),
                    int(&m["height"], 0),
                    int(&m["refreshMilliHz"], 0),
                    int(&m["pixelClockKHz"], 0),
                    int(&m["horizontalTotal"], 0),
                    int(&m["verticalTotal"], 0),
                    int(&m["flags"], 0) as u32,
                    m["preferred"].to_bool(false),
                    m["name"].as_str("").into(),
                ),
                int(&item["scale120"], 120) as u32,
                int(&item["rotation"], 0) as u32,
            )
        })
        .collect();
    let placements = root["placements"]
        .to_array()
        .iter()
        .map(|p| {
            (
                p["display"].as_str("").into(),
                p["parent"].as_str("").into(),
                int(&p["edge"], 0) as u32,
                int(&p["offset"], 0),
            )
        })
        .collect();
    let mirror = root["mirrorGroups"]
        .to_array()
        .iter()
        .map(|g| g.to_array().iter().map(|s| s.as_str("").into()).collect())
        .collect();
    Some((
        root["instanceId"].as_str("").into(),
        unsigned(&root["topologyGeneration"]),
        unsigned(&root["appliedRevision"]),
        displays,
        root["primary"].as_str("").into(),
        placements,
        mirror,
    ))
}
pub struct Monitor {
    stream: MessageStream,
    timeout: Duration,
}
impl Monitor {
    async fn new(bus: &Connection, service: &str, timeout: Duration) -> Option<Self> {
        let stream = bus
            .subscribe(&MatchRule {
                sender: service.into(),
                path: PATH.into(),
                interface: IFACE.into(),
                member: "OperationFinished".into(),
                ..Default::default()
            })
            .await
            .ok()?;
        Some(Self { stream, timeout })
    }
    async fn wait(&mut self, reply: Reply<String>, err: &mut dyn Write) -> Option<String> {
        let token = match reply {
            Err(e) => {
                let _ = writeln!(err, "{} {}", e.name, e.message);
                return None;
            }
            Ok(t) if t.is_empty() => {
                let _ = writeln!(
                    err,
                    "Display configuration service did not return an operation token"
                );
                return None;
            }
            Ok(t) => t,
        };
        let result = race(
            async {
                while let Some(Ok(msg)) = self.stream.next().await {
                    if let Ok(r) = msg.body().deserialize::<wire::OperationFinished>() {
                        if r.0 == token {
                            return Some(r);
                        }
                    }
                }
                None
            },
            async {
                async_io::Timer::after(self.timeout).await;
                None
            },
        )
        .await;
        let Some(r) = result else {
            let _ = writeln!(err, "Timed out waiting for display operation");
            return None;
        };
        if !r.1 {
            let _ = writeln!(
                err,
                "{}",
                if r.4.is_empty() {
                    "Display operation failed"
                } else {
                    &r.4
                }
            );
            return None;
        }
        if r.2 {
            let _ = writeln!(
                err,
                "{}",
                if r.4.is_empty() {
                    "Display operation completed with reduced functionality"
                } else {
                    &r.4
                }
            );
        }
        Some(token)
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PreviewDecision {
    Confirm,
    Revert,
    Expired,
}
pub fn decision(input: &[u8]) -> PreviewDecision {
    if matches!(input, b"y\n" | b"yes\n" | b"Y\n") {
        PreviewDecision::Confirm
    } else {
        PreviewDecision::Revert
    }
}
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}
/// Source epoll stdin prompt, one read (64 bytes). Wall clock jumps cannot
/// increase wait beyond 15 seconds; EOF/HUP is a declined preview.
pub fn ask_to_keep<F: AsFd>(input: &F, deadline: u64, err: &mut dyn Write) -> PreviewDecision {
    let now = now_ms();
    if deadline == 0 || deadline <= now {
        return PreviewDecision::Expired;
    }
    let _ = write!(err, "Keep this display configuration? [y/N] ");
    let _ = err.flush();
    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    let timeout = Duration::from_millis((deadline - now).min(15000));
    let end = std::time::Instant::now() + timeout;
    let mut fds = [PollFd::new(input, PollFlags::IN | PollFlags::HUP)];
    loop {
        let remaining = end.saturating_duration_since(std::time::Instant::now());
        let ts = Timespec {
            tv_sec: remaining.as_secs() as i64,
            tv_nsec: i64::from(remaining.subsec_nanos()),
        };
        match poll(&mut fds, Some(&ts)) {
            Ok(0) => return PreviewDecision::Expired,
            Ok(_) => {
                if !fds[0].revents().contains(PollFlags::IN) {
                    return PreviewDecision::Revert;
                }
                let mut buf = [0; 64];
                let n = rustix::io::read(input, &mut buf).unwrap_or(0);
                return decision(&buf[..n]);
            }
            Err(rustix::io::Errno::INTR) => {
                if remaining.is_zero() {
                    return PreviewDecision::Expired;
                }
            }
            Err(_) => return PreviewDecision::Revert,
        }
    }
}
pub fn needs_terminal(args: &[String]) -> bool {
    args.first()
        .is_some_and(|a| a == "apply" || a == "hdr" && args.get(1).is_some_and(|b| b == "preview"))
}
pub async fn run(
    bus: &Connection,
    service: &str,
    args: &[String],
    json: bool,
    out: &mut dyn Write,
    err: &mut dyn Write,
    mut ask: impl FnMut(u64, &mut dyn Write) -> PreviewDecision,
    timeout: Duration,
) -> i32 {
    let Some(command) = args.first().map(String::as_str) else {
        return 2;
    };
    let color_preview = command == "hdr" && args.get(1).is_some_and(|a| a == "preview");
    if json && (command != "hdr" || args.len() > 2 || color_preview) {
        let _ = writeln!(err, "--json is for hdr [ID]");
        return 2;
    }
    let proxy = bus.proxy(service, PATH, IFACE);
    if command == "hdr" && !color_preview {
        if json || args.len() == 2 {
            return color_details(
                &proxy,
                args.get(1).map(String::as_str).unwrap_or(""),
                json,
                out,
                err,
            )
            .await;
        }
        return hdr_command(&proxy, args, out, err).await;
    }
    if command == "list" && args.len() == 1 {
        let result: Reply<wire::State> = proxy.call("GetState", &()).await;
        match result {
            Ok(state) => {
                let _ = write!(out, "{}", state_json(&state).serialize(false));
                return 0;
            }
            Err(e) => {
                let _ = writeln!(
                    err,
                    "{}",
                    if e.name == "org.freedesktop.DBus.Error.InvalidArgs" {
                        "Could not read display configuration state"
                    } else {
                        &e.message
                    }
                );
                return 1;
            }
        }
    }
    let Some(mut monitor) = Monitor::new(bus, service, timeout).await else {
        let _ = writeln!(err, "Could not watch display operation results");
        return 1;
    };
    let reply = if color_preview {
        let Some(r) = preview_color(&proxy, args, err).await else {
            return 2;
        };
        r
    } else if matches!(command, "test" | "apply" | "set") && args.len() == 2 {
        let Some(config) = std::fs::read_to_string(Path::new(&args[1]))
            .ok()
            .and_then(|t| parse_configuration(&t))
        else {
            let _ = writeln!(err, "Could not read the configuration JSON");
            return 2;
        };
        proxy
            .call(
                match command {
                    "test" => "TestConfiguration",
                    "apply" => "ApplyConfiguration",
                    _ => "SetConfiguration",
                },
                &config,
            )
            .await
    } else if command == "power" && args.len() >= 2 {
        let state = match args[1].as_str() {
            "on" => 0u32,
            "off" => 1,
            "suspend" => 2,
            _ => {
                let _ = writeln!(err, "Power state must be on, off, or suspend");
                return 2;
            }
        };
        proxy.call("SetDisplayPower", &(&args[2..], state)).await
    } else {
        let _ = writeln!(err, "Invalid command or arguments");
        return 2;
    };
    let Some(operation) = monitor.wait(reply, err).await else {
        return 1;
    };
    if command == "apply" || color_preview {
        let state: Reply<wire::State> = proxy.call("GetState", &()).await;
        let Ok(state) = state else {
            let _ = writeln!(err, "The display preview is no longer available");
            return 1;
        };
        if state.7.is_empty() {
            let _ = writeln!(err, "The display preview is no longer available");
            return 1;
        }
        let keep = match ask(state.8, err) {
            PreviewDecision::Confirm => true,
            PreviewDecision::Revert => false,
            PreviewDecision::Expired => {
                let _ = writeln!(
                    err,
                    "Display preview expired; the compositor restores the previous configuration"
                );
                return 1;
            }
        };
        if monitor
            .wait(
                proxy
                    .call(
                        if keep {
                            "ConfirmConfigurationWithResult"
                        } else {
                            "RevertConfigurationWithResult"
                        },
                        &(&state.7,),
                    )
                    .await,
                err,
            )
            .await
            .is_none()
        {
            return 1;
        }
        if !keep {
            let _ = writeln!(err, "Display configuration was not saved");
            return 1;
        }
    }
    let _ = writeln!(out, "{operation}");
    0
}
