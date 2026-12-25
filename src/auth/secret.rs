// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! Move-only, explicitly erased storage (src/auth/secret.h).
#[derive(Default)]
pub struct Secret {
    data: Vec<u8>,
}

#[allow(unsafe_code)]
pub(super) fn wipe(bytes: &mut [u8]) {
    for b in bytes {
        // SAFETY: exclusive borrow of one initialized u8. Volatile writes
        // cannot be removed merely because the allocation is about to be freed.
        unsafe { std::ptr::write_volatile(b, 0) };
    }
}

impl Secret {
    /// Consume the editable string, wiping its initialized bytes after transfer.
    /// Reserve the terminator before the copy, to avoid a reallocation.
    pub fn take(text: String) -> Self {
        let mut source = text.into_bytes();
        let mut data = Vec::with_capacity(source.len() + 1);
        data.extend_from_slice(&source);
        data.push(0);
        wipe(&mut source);
        Self { data }
    }
    /// Copy directly from the compositor's bounded secure editor. The
    /// editor erases its backing allocation immediately after transfer.
    pub(super) fn from_bytes(bytes: &[u8]) -> Self {
        let mut data = Vec::with_capacity(bytes.len() + 1);
        data.extend_from_slice(bytes);
        data.push(0);
        Self { data }
    }
    pub fn is_empty(&self) -> bool {
        self.data.len() <= 1
    }
    pub fn len(&self) -> usize {
        self.data.len().saturating_sub(1)
    }
    pub fn bytes(&self) -> &[u8] {
        &self.data[..self.len()]
    }
    pub fn nul_terminated(&self) -> &[u8] {
        if self.data.is_empty() {
            b"\0"
        } else {
            &self.data
        }
    }
    pub fn clear(&mut self) {
        wipe(&mut self.data);
        self.data.clear();
    }
}
impl Drop for Secret {
    fn drop(&mut self) {
        self.clear();
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn moves_without_copy_clears_and_retains_nul() {
        let a = Secret::take("synthetic\0input".to_string());
        let p = a.bytes().as_ptr();
        let mut b = a;
        assert_eq!(b.nul_terminated(), b"synthetic\0input\0");
        assert_eq!(p, b.bytes().as_ptr());
        b.clear();
        assert!(b.is_empty());
        assert_eq!(b.nul_terminated(), b"\0");
        let mut sample = *b"dummy";
        wipe(&mut sample);
        assert_eq!(sample, [0; 5]);
    }
}
