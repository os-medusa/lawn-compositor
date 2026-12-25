// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Original menubar clock pattern uses ICU's native skeleton generator, not
// the locale's ordinary long/short date pattern.
use crate::shell::common::native_icu;
use libloading::Library;
use std::{
    ffi::{CString, c_char, c_void},
    ptr::NonNull,
    sync::OnceLock,
};

type Open = unsafe extern "C" fn(*const c_char, *mut i32) -> *mut c_void;
type Best = unsafe extern "C" fn(*mut c_void, *const u16, i32, *mut u16, i32, *mut i32) -> i32;
type Close = unsafe extern "C" fn(*mut c_void);
struct Icu {
    _library: Library,
    open: Open,
    best: Best,
    close: Close,
}
impl Icu {
    #[allow(unsafe_code)]
    fn load() -> Option<Self> {
        let (library, (open, best, close)) = native_icu::load("i18n", |library, suffix| {
            // SAFETY: these are ICU4C's documented public C APIs. The library
            // remains owned for the lifetime of the matching function pointers.
            unsafe {
                Some((
                    *library
                        .get::<Open>(format!("udatpg_open{suffix}").as_bytes())
                        .ok()?,
                    *library
                        .get::<Best>(format!("udatpg_getBestPattern{suffix}").as_bytes())
                        .ok()?,
                    *library
                        .get::<Close>(format!("udatpg_close{suffix}").as_bytes())
                        .ok()?,
                ))
            }
        })?;
        Some(Self {
            _library: library,
            open,
            best,
            close,
        })
    }
}
struct Generator<'a> {
    icu: &'a Icu,
    handle: NonNull<c_void>,
}
impl<'a> Generator<'a> {
    #[allow(unsafe_code)]
    fn open(icu: &'a Icu, locale: &str) -> Option<Self> {
        let locale = CString::new(locale).ok()?;
        let mut status = 0;
        // SAFETY: valid null-terminated locale name and writable status.
        let handle = NonNull::new(unsafe { (icu.open)(locale.as_ptr(), &mut status) })?;
        let owned = Self { icu, handle };
        (status <= 0).then_some(owned)
    }
    #[allow(unsafe_code)]
    fn best_pattern(&self, skeleton: &str) -> Option<String> {
        let skeleton = skeleton.encode_utf16().collect::<Vec<_>>();
        let len = i32::try_from(skeleton.len()).ok()?;
        let mut output = vec![0u16; 256];
        for _ in 0..2 {
            let capacity = i32::try_from(output.len()).ok()?;
            let mut status = 0;
            // SAFETY: live generator and disjoint input/output arrays of the
            // given lengths; ICU only returns the count and writes status.
            let size = unsafe {
                (self.icu.best)(
                    self.handle.as_ptr(),
                    skeleton.as_ptr(),
                    len,
                    output.as_mut_ptr(),
                    capacity,
                    &mut status,
                )
            };
            let size = usize::try_from(size).ok()?;
            if status == 15 && size > output.len() && size < 1_000_000 {
                output.resize(size + 1, 0);
                continue;
            }
            if status > 0 || size > output.len() {
                return None;
            }
            return String::from_utf16(&output[..size]).ok();
        }
        None
    }
}
impl Drop for Generator<'_> {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        // SAFETY: generator owned once here, matching ICU handle is still live.
        unsafe { (self.icu.close)(self.handle.as_ptr()) }
    }
}

fn locale_format_field(letter: char, count: usize) -> Option<String> {
    Some(match letter {
        'E' | 'c' => if count <= 3 { "ddd" } else { "dddd" }.into(),
        'M' | 'L' => "M".repeat(count.min(4)),
        'd' => "d".repeat(count.min(2)),
        'h' | 'K' => "h".repeat(count.min(2)),
        'H' | 'k' => "H".repeat(count.min(2)),
        'm' => "m".repeat(count.min(2)),
        's' => "s".repeat(count.min(2)),
        'a' | 'b' | 'B' => "Ap".into(),
        _ => return None,
    })
}
fn flush_literal(result: &mut String, literal: &mut String) {
    literal.retain(|c| c != ',');
    if !literal.is_empty() {
        result.push('\'');
        result.push_str(&literal.replace('\'', "''"));
        result.push('\'');
    }
    literal.clear();
}
pub fn to_locale_format(icu_pattern: &str) -> String {
    let pattern: Vec<_> = icu_pattern.chars().collect();
    let mut result = String::new();
    let mut literal = String::new();
    let mut quoted = false;
    let mut i = 0;
    while i < pattern.len() {
        let c = pattern[i];
        if c == '\'' {
            if pattern.get(i + 1) == Some(&'\'') {
                literal.push(c);
                i += 2;
            } else {
                quoted = !quoted;
                i += 1;
            }
            continue;
        }
        if quoted || !c.is_ascii_alphabetic() {
            literal.push(c);
            i += 1;
            continue;
        }
        let mut count = 1;
        while pattern.get(i + count) == Some(&c) {
            count += 1;
        }
        let Some(converted) = locale_format_field(c, count) else {
            return String::new();
        };
        flush_literal(&mut result, &mut literal);
        result.push_str(&converted);
        i += count;
    }
    flush_literal(&mut result, &mut literal);
    result
}
pub fn shows_seconds(format: &str) -> bool {
    let mut quoted = false;
    for c in format.chars() {
        if c == '\'' {
            quoted = !quoted;
        } else if !quoted && c == 's' {
            return true;
        }
    }
    false
}
static ICU: OnceLock<Option<Icu>> = OnceLock::new();
/// ICU's locale-preferred hour skeleton; the Toolkit has no equivalent public
/// method at the pinned revision. Explicit regional hours preference is in formats_id.
pub fn uses_twenty_four_hour_time(locale_name: &str) -> bool {
    ICU.get_or_init(Icu::load)
        .as_ref()
        .and_then(|icu| Generator::open(icu, locale_name))
        .and_then(|g| g.best_pattern("jm"))
        .is_some_and(|p| p.contains('H') || p.contains('k'))
}
pub fn pattern(locale_name: &str, twenty_four_hour: bool) -> String {
    pattern_with_options(locale_name, twenty_four_hour, true, false)
}
/// Source e6f5c43 supports optional date and seconds independently.
pub fn pattern_with_options(
    locale_name: &str,
    twenty_four_hour: bool,
    show_date: bool,
    show_seconds: bool,
) -> String {
    if let Some(generator) = ICU
        .get_or_init(Icu::load)
        .as_ref()
        .and_then(|icu| Generator::open(icu, locale_name))
    {
        let skeleton = match (twenty_four_hour, show_seconds) {
            (true, true) => "Hmmss",
            (true, false) => "Hmm",
            (false, true) => "hmmss",
            (false, false) => "hmm",
        };
        if let Some(time) = generator
            .best_pattern(skeleton)
            .map(|time| to_locale_format(&time))
            .filter(|time| !time.is_empty())
        {
            if !show_date {
                return time;
            }
            if let Some(date) = generator
                .best_pattern("EEEMMMd")
                .map(|date| to_locale_format(&date))
                .filter(|date| !date.is_empty())
            {
                return format!("{date}  {time}");
            }
        }
    }
    let mut fallback = if show_date {
        "ddd MMM d  ".to_owned()
    } else {
        String::new()
    };
    fallback.push_str(if twenty_four_hour { "HH:mm" } else { "h:mm" });
    if show_seconds {
        fallback.push_str(":ss");
    }
    if !twenty_four_hour {
        fallback.push_str(" AP");
    }
    fallback
}
