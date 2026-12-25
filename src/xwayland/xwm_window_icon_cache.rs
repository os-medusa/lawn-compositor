// Copyright 2017 The ChromiumOS Authors
// Copyright 2021 The ChromiumOS Authors
// Use of this source code is governed by the BSD license in LICENSE.sommelier.
// Upstream: chromiumos/platform2/vm_tools/sommelier/{sommelier,sommelier-window}.cc
// Revision: aa8a57908bdcff297e229679dc3240b1b108f57e
//! Xwm::icon: reproduce the original platform's std::hash<string_view>
//! cache name, use the existing Toolkit decoder/encoder and cancellable Job.
use super::*;
use crate::xwayland::window_icon::net_wm_icon;
use lawn_toolkit::{base::thread_pool::ThreadPool, ui::bitmap::Bitmap};
use libloading::Library;
use std::{
    ffi::{OsStr, c_void},
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU32, Ordering},
};

pub(super) struct IconCache {
    directory: PathBuf,
    hash: unsafe extern "C" fn(*const c_void, usize, usize) -> usize,
    _library: Library,
}
impl IconCache {
    pub fn new(path: &Path) -> io::Result<Self> {
        Self::with_library(path, OsStr::new("libstdc++.so.6"))
    }
    #[allow(unsafe_code)]
    fn with_library(path: &Path, soname: &OsStr) -> io::Result<Self> {
        // A Lawn Window icon path is a Rust String. Reject an unrepresentable
        // path instead of publishing the name of a different file via lossy UTF-8.
        if path.to_str().is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "non-UTF-8 Xwayland icon directory",
            ));
        }
        #[cfg(target_pointer_width = "64")]
        const SYMBOL: &[u8] = b"_ZSt11_Hash_bytesPKvmm\0";
        #[cfg(target_pointer_width = "32")]
        const SYMBOL: &[u8] = b"_ZSt11_Hash_bytesPKvjj\0";
        // SAFETY: installed libstdc++ Linux ABI (bits/hash_bytes.h):
        // size_t std::_Hash_bytes(const void*, size_t, size_t). The Library
        // remains owned by this object longer than the function pointer.
        let lib = unsafe { Library::new(soname) }.map_err(|e| {
            io::Error::other(format!(
                "Xwayland std::hash icon filenames require libstdc++: {e}"
            ))
        })?;
        let hash = unsafe {
            *lib.get(SYMBOL).map_err(|e| {
                io::Error::other(format!(
                    "Xwayland std::hash icon filename ABI unavailable: {e}"
                ))
            })?
        };
        Ok(Self {
            directory: path.to_owned(),
            hash,
            _library: lib,
        })
    }
    #[allow(unsafe_code)]
    pub fn path(&self, bytes: &[u8]) -> PathBuf {
        // GCC libstdc++ functional_hash.h::_Hash_impl uses this exact default
        // seed, and string_view::hash passes data and length without a terminator.
        // SAFETY: bytes remain readable for their entire length during this call,
        // which does not retain the pointer (including for an empty input).
        let n = unsafe { (self.hash)(bytes.as_ptr().cast(), bytes.len(), 0xc70f6907) };
        self.directory.join(format!("icon-{n:016x}.png"))
    }
}
fn store(image: Bitmap<'static>, path: &Path) -> bool {
    if path.exists() {
        return true;
    }
    static SERIAL: AtomicU32 = AtomicU32::new(0);
    let mut name = path.as_os_str().to_owned();
    name.push(format!(
        ".{}",
        SERIAL.fetch_add(1, Ordering::Relaxed).wrapping_add(1)
    ));
    let partial = PathBuf::from(name);
    if image.save_png(&partial) && fs::rename(&partial, path).is_ok() {
        return true;
    }
    let _ = fs::remove_file(partial);
    false
}
impl X11Windows {
    pub(super) fn icon(&self, w: &X11Window) -> Result<(), ConnectionError> {
        let Some(cache) = self.icons.borrow().clone() else {
            return Ok(());
        };
        if w.override_redirect.get() {
            return Ok(());
        }
        let Some((p, c, _, _, _)) = self.protocol() else {
            return Ok(());
        };
        let owner = self.this.clone();
        let (id, generation) = (w.id, w.generation);
        let atom = c.atom("_NET_WM_ICON");
        p.reply(
            move |x| x.get_property(false, id, atom, AtomEnum::CARDINAL, 0, 1 << 19),
            move |r| {
                let (Some(o), Some(r)) = (owner.upgrade(), r) else {
                    return;
                };
                let Some(w) = o.current(id, generation) else {
                    return;
                };
                let words = if r.type_ == u32::from(AtomEnum::CARDINAL) {
                    r.value32().into_iter().flatten().collect::<Vec<_>>()
                } else {
                    vec![]
                };
                let image = net_wm_icon(&words, 128);
                if image.is_null() {
                    w.icon_job.take();
                    w.icon_file.borrow_mut().clear();
                    if let Some(win) = w.window.borrow().clone() {
                        o.tree
                            .mutate_when_idle(move |t| win.set_icon_file(t, String::new()));
                    }
                    return;
                }
                let path = cache.path(&r.value);
                let workpath = path.clone();
                let Some(ev) = o.setup.borrow().upgrade().map(|s| s.event_loop()) else {
                    return;
                };
                let weak = o.this.clone();
                w.icon_job.replace(Some(ThreadPool::global().run(
                    &ev,
                    move || store(image, &workpath),
                    move |written| {
                        if !written {
                            return;
                        }
                        let Some(o) = weak.upgrade() else { return };
                        let Some(w) = o.get(id) else { return };
                        let Some(path) = path.to_str() else { return };
                        w.icon_file.replace(path.to_owned());
                        if let Some(win) = w.window.borrow().clone() {
                            let path = path.to_owned();
                            o.tree.mutate_when_idle(move |t| win.set_icon_file(t, path));
                        }
                    },
                )));
            },
        )
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[cfg(all(target_endian = "little", target_pointer_width = "64"))]
    fn matches_the_independently_compiled_original_string_view_expression() {
        // Generated by tests/fixtures/xwayland_icon_cpp_hash.cpp under Linux
        // GCC/libstdc++, without substituting a Rust hash for std::hash.
        let c = IconCache::new(Path::new("fixture")).unwrap();
        let words = |v: &[u32]| v.iter().flat_map(|a| a.to_ne_bytes()).collect::<Vec<_>>();
        for (bytes, want) in [
            (vec![], "553e93901e462a6e"),
            (b"a\0b".to_vec(), "ad5e8d18a1872c2f"),
            (words(&[1, 1, 0x80ff4000]), "bfff89c2724db41f"),
            (
                words(&[1, 1, 0x80ff4000, 2, 1, 0xff00aa11, 0x00001122]),
                "dc4412b79e7f4522",
            ),
        ] {
            assert_eq!(
                c.path(&bytes),
                Path::new("fixture").join(format!("icon-{want}.png"))
            );
        }
    }
    #[test]
    fn missing_hash_provider_cannot_silently_invent_another_filename() {
        assert!(
            IconCache::with_library(
                Path::new("fixture"),
                OsStr::new("liblawn-no-hash-fixture.so")
            )
            .is_err()
        );
    }
}
