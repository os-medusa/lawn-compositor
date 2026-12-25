// SPDX-FileCopyrightText: 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Shared loader for the native ICU C APIs used by the original shell.
//! Linux ICU exports version-suffixed symbols; keep their library alive.
use libloading::Library;
#[allow(unsafe_code)]
pub(crate) fn load<T>(
    component: &str,
    mut symbols: impl FnMut(&Library, &str) -> Option<T>,
) -> Option<(Library, T)> {
    for file in std::iter::once(format!("libicu{component}.so")).chain(
        (50..=100)
            .rev()
            .map(|v| format!("libicu{component}.so.{v}")),
    ) {
        // SAFETY: named standard system ICU component. All function pointers
        // are resolved by the caller and owned together with this handle.
        let Ok(library) = (unsafe { Library::new(&file) }) else {
            continue;
        };
        for suffix in
            std::iter::once(String::new()).chain((50..=100).rev().map(|v| format!("_{v}")))
        {
            if let Some(functions) = symbols(&library, &suffix) {
                return Some((library, functions));
            }
        }
    }
    None
}
