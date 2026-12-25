// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source styledTextSpans in notification_card.cpp, feeding existing Toolkit
// Label spans. This is deliberately the original tag subset, not HTML.
use lawn_toolkit::{
    base::strings::append_utf8,
    ui::{geometry::Color, label::Span},
};
fn attribute(tag: &str, name: &str) -> String {
    let lower = tag.to_ascii_lowercase();
    let mut start = 0;
    while let Some(offset) = lower[start..].find(name) {
        let at = start + offset;
        let mut i = at + name.len();
        let bytes = tag.as_bytes();
        while bytes.get(i) == Some(&b' ') {
            i += 1;
        }
        if bytes.get(i) == Some(&b'=') && (at == 0 || !bytes[at - 1].is_ascii_alphanumeric()) {
            i += 1;
            while bytes.get(i) == Some(&b' ') {
                i += 1;
            }
            if let Some(&q) = bytes.get(i).filter(|b| matches!(**b, b'"' | b'\'')) {
                return tag[i + 1..]
                    .split_once(q as char)
                    .map_or(&tag[i + 1..], |(v, _)| v)
                    .into();
            }
            return tag[i..]
                .split([' ', '\t'])
                .next()
                .unwrap_or_default()
                .into();
        }
        start = at + 1;
    }
    String::new()
}
pub fn styled_text_spans(markup: &str, link_color: Color) -> Vec<Span> {
    let mut spans = Vec::new();
    let (mut bold, mut italic, mut underline) = (0usize, 0usize, 0usize);
    let mut links = Vec::<String>::new();
    let mut text = String::new();
    let flush = |spans: &mut Vec<Span>,
                 text: &mut String,
                 bold: usize,
                 italic: usize,
                 underline: usize,
                 links: &[String]| {
        if !text.is_empty() {
            spans.push(Span {
                text: std::mem::take(text),
                weight: if bold > 0 { 700 } else { 0 },
                italic: italic > 0,
                underline: underline > 0,
                color: links.last().map(|_| link_color.into()),
                link: links.last().cloned().unwrap_or_default(),
            });
        }
    };
    let mut rest = markup;
    while let Some(c) = rest.chars().next() {
        if c == '<' {
            let Some(end) = rest.find('>') else {
                text.push_str(rest);
                break;
            };
            let mut tag = &rest[1..end];
            rest = &rest[end + 1..];
            let closing = tag.starts_with('/');
            if closing {
                tag = &tag[1..];
            }
            let name = tag
                .split([' ', '\t', '\n', '/'])
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase();
            if matches!(name.as_str(), "b" | "strong" | "i" | "em" | "u" | "a") {
                flush(&mut spans, &mut text, bold, italic, underline, &links);
                let toggle = |n: &mut usize| {
                    if closing {
                        *n = n.saturating_sub(1);
                    } else {
                        *n += 1;
                    }
                };
                match name.as_str() {
                    "b" | "strong" => toggle(&mut bold),
                    "i" | "em" => toggle(&mut italic),
                    "u" => toggle(&mut underline),
                    "a" => {
                        if closing {
                            links.pop();
                        } else {
                            links.push(attribute(tag, "href"));
                        }
                    }
                    _ => {}
                }
            } else if name == "br"
                || name == "p" && !closing && !(spans.is_empty() && text.is_empty())
            {
                text.push('\n');
            }
            continue;
        }
        if c == '&'
            && let Some(end) = rest.find(';').filter(|i| *i <= 10)
        {
            let entity = &rest[1..end];
            let code = match entity {
                "lt" => Some('<' as u32),
                "gt" => Some('>' as u32),
                "amp" => Some('&' as u32),
                "quot" => Some('"' as u32),
                "apos" => Some('\'' as u32),
                "nbsp" => Some(0xa0),
                _ => entity
                    .strip_prefix('#')
                    .and_then(|s| {
                        let hex = s.strip_prefix(['x', 'X']);
                        if let Some(v) = hex {
                            u64::from_str_radix(v, 16).ok()
                        } else {
                            s.parse::<u64>().ok()
                        }
                    })
                    .filter(|n| *n > 0)
                    .map(|n| n as u32),
            };
            if let Some(code) = code {
                if code < 0x110000 {
                    append_utf8(&mut text, code);
                }
                rest = &rest[end + 1..];
                continue;
            }
        }
        text.push(c);
        rest = &rest[c.len_utf8()..];
    }
    flush(&mut spans, &mut text, bold, italic, underline, &links);
    spans
}
