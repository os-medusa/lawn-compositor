// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! Source malloc_policy.h, only the GNU/Linux compositor binary entry point.
//! Before starting app threads, prevent glibc from increasing its mmap
//! threshold to the largest freed block and from proliferating arenas.

fn apply_with(mut mallopt: impl FnMut(libc::c_int, libc::c_int) -> libc::c_int) {
    // Source ignores both return values, including failure of the first call.
    let _ = mallopt(libc::M_MMAP_THRESHOLD, 128 * 1024);
    let _ = mallopt(libc::M_ARENA_MAX, 4);
}

#[cfg(not(test))]
#[allow(unsafe_code)]
pub(super) fn apply_malloc_policy() {
    // SAFETY: glibc mallopt takes two scalar C ints and has no pointer or
    // ownership requirements. Only the actual compositor main calls this,
    // before application threads, matching the source startup boundary.
    apply_with(|option, value| unsafe { libc::mallopt(option, value) });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_malloc_policy_order_and_values_even_if_first_fails() {
        let mut seen = Vec::new();
        apply_with(|option, value| {
            seen.push((option, value));
            0 // simulated glibc failure; source still invokes the second call
        });
        assert_eq!(seen, [(-3, 128 * 1024), (-8, 4)]);
        assert_eq!(seen[0].0, libc::M_MMAP_THRESHOLD);
        assert_eq!(seen[1].0, libc::M_ARENA_MAX);
    }
}
