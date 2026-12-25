// Source tools/displayctl_hdr.h, Cutefish BSD-3-Clause.
use crate::ipc::display_dbus_types::HdrState;
use lawn_toolkit::base::{
    dbus::{Proxy, Reply},
    json::Value,
};
use std::io::Write;
fn yes(b: bool) -> &'static str {
    if b { "yes" } else { "no" }
}
fn print_hdr(out: &mut dyn Write, s: &HdrState) {
    let _ = write!(
        out,
        "{}: {} (supported={} requested={} active={})",
        s.0,
        s.4,
        yes(s.1),
        yes(s.2),
        yes(s.3)
    );
    if !s.5.is_empty() {
        let _ = write!(out, " - {}", s.5);
    }
    let _ = writeln!(out);
}
fn invalid_hdr<T>(e: &mut dyn Write, reply: &Reply<T>) -> i32 {
    let _ = writeln!(
        e,
        "{}",
        match reply {
            Err(e) => format!("{}: {}", e.name, e.message),
            Ok(_) => "The display service returned invalid HDR state".into(),
        }
    );
    1
}
pub async fn hdr_command(
    p: &Proxy,
    args: &[String],
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> i32 {
    if args.len() == 1 {
        let r: Reply<Vec<HdrState>> = p.call("GetHdrState", &()).await;
        let Ok(rows) = r else {
            return invalid_hdr(err, &r);
        };
        for s in &rows {
            print_hdr(out, s);
        }
        if rows.is_empty() {
            let _ = writeln!(out, "No physical displays reported");
        }
        return 0;
    }
    if args.len() != 3 || args[1].is_empty() || !matches!(args[2].as_str(), "on" | "off") {
        let _ = writeln!(
            err,
            "Usage: cutefish-displayctl hdr [PHYSICAL_DISPLAY_ID on|off]"
        );
        return 2;
    }
    let result: Reply<(bool, HdrState)> =
        p.call("SetHdrEnabled", &(&args[1], args[2] == "on")).await;
    let Ok((accepted, ref s)) = result else {
        return invalid_hdr(err, &result);
    };
    if s.0 != args[1] {
        return invalid_hdr(err, &result);
    }
    print_hdr(out, s);
    if accepted { 0 } else { 1 }
}
async fn read_color(p: &Proxy, err: &mut dyn Write) -> Option<Value> {
    let reply: Reply<String> = p.call("GetOutputColorState", &()).await;
    let doc = reply.as_ref().ok().and_then(|s| Value::parse(s));
    if let Some(doc) =
        doc.filter(|d| d["version"].to_double(0.) == 1. && matches!(d["outputs"], Value::Array(_)))
    {
        return Some(doc);
    }
    let _ = writeln!(
        err,
        "{}",
        reply
            .err()
            .map(|e| e.message)
            .unwrap_or("Invalid output color state".into())
    );
    None
}
pub async fn color_details(
    p: &Proxy,
    id: &str,
    json: bool,
    o: &mut dyn Write,
    e: &mut dyn Write,
) -> i32 {
    let Some(mut doc) = read_color(p, e).await else {
        return 1;
    };
    let mut rows = vec![];
    for row in doc["outputs"].to_array() {
        if !id.is_empty() && id != row["id"].as_str("") {
            continue;
        }
        rows.push(row.clone());
        if !json {
            let _ = write!(
                o,
                "{}: {} (supported={} requested={} active={}); {}; SDR white {} cd/m²",
                row["id"].as_str(""),
                row["status"].as_str(""),
                yes(row["supported"].to_bool(false)),
                yes(row["requested"].to_bool(false)),
                yes(row["active"].to_bool(false)),
                row["outputEncoding"].as_str(""),
                row["referenceWhite"].to_int(0) as i32
            );
            for (key, label, unit) in [
                ("scanoutBitsPerChannel", "scanout", "bits/channel"),
                ("effectiveReferenceWhite", "effective white", "cd/m²"),
                ("targetPeakLuminance", "HDR target peak", "cd/m²"),
            ] {
                if matches!(row[key], Value::Number(_)) {
                    let _ = write!(o, "; {label} {} {unit}", row[key].to_int(0) as i32);
                }
            }
            let reason = row["reason"].as_str("");
            if !reason.is_empty() {
                let _ = write!(o, " - {reason}");
            }
            let _ = writeln!(o);
        }
    }
    if !id.is_empty() && rows.is_empty() {
        let _ = writeln!(e, "No such physical output");
        return 1;
    }
    if json {
        doc.insert("outputs".into(), Value::Array(rows));
        let _ = writeln!(o, "{}", doc.serialize(true));
    }
    0
}
// C++ std::from_chars integer syntax: no leading plus or whitespace, no tail.
fn color_number<T: std::str::FromStr>(s: &str) -> Option<T> {
    if s.is_empty() || s.starts_with('+') || s.trim() != s {
        return None;
    }
    s.parse().ok()
}
pub async fn preview_color(p: &Proxy, args: &[String], e: &mut dyn Write) -> Option<Reply<String>> {
    if !(4..=5).contains(&args.len())
        || !matches!(args[3].as_str(), "on" | "off" | "keep")
        || args[3] == "keep" && args.len() != 5
    {
        let _ = writeln!(e, "Usage: hdr preview ID on|off|keep [WHITE_NITS]");
        return None;
    }
    let doc = read_color(p, e).await?;
    for row in doc["outputs"].to_array() {
        if row["id"].as_str("") != args[2] {
            continue;
        }
        let hdr = if args[3] == "keep" {
            row["requested"].to_bool(false)
        } else {
            args[3] == "on"
        };
        let white = if args.len() == 5 {
            color_number::<i32>(&args[4])
        } else {
            Some(row["referenceWhite"].to_int(0) as i32)
        };
        let Some(white) = white.filter(|v| (80..=400).contains(v)) else {
            let _ = writeln!(e, "Reference white must be 80–400 cd/m²");
            return None;
        };
        let (generation, revision): (u64, u64) = (
            color_number(doc["generation"].as_str(""))?,
            color_number(doc["revision"].as_str(""))?,
        );
        return Some(
            p.call(
                "PreviewOutputColor",
                &(
                    doc["instance"].as_str(""),
                    generation,
                    revision,
                    &args[2],
                    hdr,
                    white,
                ),
            )
            .await,
        );
    }
    let _ = writeln!(e, "No such physical output");
    None
}
