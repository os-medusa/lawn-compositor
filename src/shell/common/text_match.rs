// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Source shell/common/text_match uses the native ICU Unicode case operations.
use libloading::Library;
use std::sync::OnceLock;

type FoldCase = unsafe extern "C" fn(i32, u32) -> i32;
type StrLower =
    unsafe extern "C" fn(*mut u16, i32, *const u16, i32, *const std::ffi::c_char, *mut i32) -> i32;
struct Icu {
    _library: Library,
    fold_case: FoldCase,
    str_lower: StrLower,
}
impl Icu {
    // ICU exports version-suffixed C symbols on Linux. Match the symbols in the
    // same loaded native library; keep the handle alive for both functions.
    #[allow(unsafe_code)]
    fn load() -> Option<Self> {
        for file in std::iter::once("libicuuc.so".to_owned())
            .chain((50..=100).rev().map(|v| format!("libicuuc.so.{v}")))
        {
            // SAFETY: standard system ICU library. The handle owns the library
            // for the entire lifetime of the copied function pointers.
            let Ok(library) = (unsafe { Library::new(&file) }) else {
                continue;
            };
            for suffix in
                std::iter::once(String::new()).chain((50..=100).rev().map(|v| format!("_{v}")))
            {
                let fold = format!("u_foldCase{suffix}");
                let lower = format!("u_strToLower{suffix}");
                // SAFETY: both exports are ICU's documented public C APIs;
                // their signatures are stable across these ICU versions.
                let funcs = unsafe {
                    match (
                        library.get::<FoldCase>(fold.as_bytes()),
                        library.get::<StrLower>(lower.as_bytes()),
                    ) {
                        (Ok(f), Ok(l)) => Some((*f, *l)),
                        _ => None,
                    }
                };
                if let Some((fold_case, str_lower)) = funcs {
                    return Some(Self {
                        _library: library,
                        fold_case,
                        str_lower,
                    });
                }
            }
        }
        None
    }
    #[allow(unsafe_code)]
    fn fold(&self, c: char) -> char {
        // SAFETY: Unicode scalar fits ICU UChar32, U_FOLD_CASE_DEFAULT=0.
        let value = unsafe { (self.fold_case)(c as i32, 0) };
        char::from_u32(value as u32).unwrap_or(c)
    }
    #[allow(unsafe_code)]
    fn lower(&self, text: &str) -> String {
        let source = text.encode_utf16().collect::<Vec<_>>();
        let Ok(src_len) = i32::try_from(source.len()) else {
            return text.into();
        };
        let Some(initial) = source.len().checked_add(8) else {
            return text.into();
        };
        let mut output = vec![0u16; initial];
        // Source performs one retry for the exact required capacity.
        for _ in 0..2 {
            let Ok(capacity) = i32::try_from(output.len()) else {
                return text.into();
            };
            let mut status = 0i32;
            // SAFETY: source/output are disjoint buffers of the given lengths;
            // c"" requests ICU root's lowercase mapping; status is writable.
            let length = unsafe {
                (self.str_lower)(
                    output.as_mut_ptr(),
                    capacity,
                    source.as_ptr(),
                    src_len,
                    c"".as_ptr(),
                    &mut status,
                )
            };
            let Ok(length) = usize::try_from(length) else {
                return text.into();
            };
            if status == 15 {
                output.resize(length, 0);
                continue;
            } // U_BUFFER_OVERFLOW_ERROR
            if status > 0 || length > output.len() {
                return text.into();
            }
            output.truncate(length);
            return String::from_utf16_lossy(&output);
        }
        text.into()
    }
}
fn icu() -> &'static Icu {
    static ICU: OnceLock<Icu> = OnceLock::new();
    ICU.get_or_init(|| {
        Icu::load().expect("Lawn shell requires the native ICU Unicode library (libicuuc)")
    })
}
pub fn contains_ignoring_case(text: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let needle: String = needle.chars().map(|c| icu().fold(c)).collect();
    let text: String = text.chars().map(|c| icu().fold(c)).collect();
    text.contains(&needle)
}
pub fn to_lower(text: &str) -> String {
    icu().lower(text)
}
