// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! Source: src/shell/clipboard/clipboard_store.{h,cpp}.
use crate::shell::common::file_thread::{file_thread, run_on_file_thread, wait_for_file_thread};
use lawn_toolkit::base::{
    event_loop::EventLoop,
    file,
    hash::{Algorithm, CryptographicHash},
    json::Value,
    paths,
    signal::Signal,
    strings,
    thread_pool::Job,
    url,
};
use std::{
    cell::{Cell, Ref, RefCell},
    collections::BTreeSet,
    fs,
    os::unix::{ffi::OsStrExt, fs::PermissionsExt},
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    time::{SystemTime, UNIX_EPOCH},
};

pub type ClipboardPayload = Vec<(Vec<u8>, Vec<u8>)>;
pub const MAX_PAYLOAD_SIZE: usize = 16 * 1024 * 1024;
pub const INDEXED_TEXT_LENGTH: usize = 8192;
pub const DEFAULT_LIMIT: usize = 200;
const INDEX_NAME: &str = "index.json";
const URI_LIST: &[u8] = b"text/uri-list";
const PASSWORD_HINT: &[u8] = b"x-kde-passwordManagerHint";
const TEXT_TYPES: [&[u8]; 4] = [
    b"text/plain;charset=utf-8",
    b"text/plain",
    b"UTF8_STRING",
    b"STRING",
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    #[default]
    Text = 0,
    Image = 1,
    Files = 2,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClipboardEntry {
    pub key: String,
    pub kind: Kind,
    pub copied: Option<i64>,
    pub text: String,
    pub files: Vec<String>,
    pub image_type: String,
}

pub fn formats_to_keep(offered: &[Vec<u8>]) -> Vec<Vec<u8>> {
    let has = |s: &[u8]| offered.iter().any(|x| x == s);
    let mut formats = Vec::new();
    if has(PASSWORD_HINT) {
        return formats;
    }
    if has(URI_LIST) {
        formats.push(URI_LIST.to_vec());
    }
    if let Some(t) = TEXT_TYPES.iter().find(|t| has(t)) {
        formats.push(t.to_vec());
    }
    if formats.is_empty() {
        if has(b"image/png") {
            formats.push(b"image/png".to_vec());
        } else if let Some(t) = offered.iter().find(|t| t.starts_with(b"image/")) {
            formats.push(t.clone());
        }
    }
    formats
}
pub fn key_for(payload: &ClipboardPayload) -> String {
    let mut hash = CryptographicHash::new(Algorithm::Sha256);
    for (t, bytes) in payload {
        hash.add_data(t);
        hash.add_data([0]);
        hash.add_data((bytes.len() as u64).to_ne_bytes());
        hash.add_data(bytes);
    }
    strings::to_hex(&hash.result())
}
fn left_utf16(s: &str, max: usize) -> &str {
    let mut n = 0;
    for (i, c) in s.char_indices() {
        n += c.len_utf16();
        if n > max {
            return &s[..i];
        }
    }
    s
}
pub fn describe(payload: &ClipboardPayload) -> Option<ClipboardEntry> {
    let mut entry = ClipboardEntry::default();
    let mut text = String::new();
    let mut files = Vec::new();
    let mut image_type = None;
    for (t, data) in payload {
        if t == URI_LIST {
            for line in strings::sanitized_utf8(data)
                .split('\n')
                .map(strings::trimmed)
            {
                if !line.is_empty()
                    && !line.starts_with('#')
                    && let Some(path) = url::to_local_file(line)
                {
                    files.push(path.to_string_lossy().into_owned());
                }
            }
        } else if TEXT_TYPES.contains(&t.as_slice()) {
            if text.is_empty() {
                text = if t == b"STRING" {
                    strings::latin1_to_utf8(data)
                } else {
                    strings::sanitized_utf8(data).into_owned()
                };
            }
        } else if t.starts_with(b"image/") && !data.is_empty() {
            image_type = Some(t);
        }
    }
    if !files.is_empty() {
        entry.kind = Kind::Files;
        entry.text = left_utf16(&files.join("\n"), INDEXED_TEXT_LENGTH).into();
        entry.files = files;
    } else if !strings::trimmed(&text).is_empty() {
        entry.text = left_utf16(&text, INDEXED_TEXT_LENGTH).into();
    } else if let Some(t) = image_type {
        entry.kind = Kind::Image;
        entry.image_type = strings::sanitized_utf8(t).into_owned();
    } else {
        return None;
    }
    entry.key = key_for(payload);
    Some(entry)
}
fn is_body_name(bytes: &[u8]) -> bool {
    bytes.len() == 64 && bytes.iter().all(|b| matches!(b, b'0'..=b'9'|b'a'..=b'f'))
}
// Old indexes may contain short keys; restrict them to a single file in the history.
fn valid_key(s: &str) -> bool {
    !s.is_empty() && !s.contains('/') && s != "." && s != ".."
}
fn ensure_directory(dir: &Path) -> bool {
    let _ = fs::create_dir_all(dir);
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).is_ok()
}
fn write_private(dir: &Path, path: &Path, bytes: &[u8]) -> bool {
    ensure_directory(dir)
        && file::write_atomically(path, bytes).is_ok()
        && fs::set_permissions(path, fs::Permissions::from_mode(0o600)).is_ok()
}
fn entry_to_json(entry: ClipboardEntry) -> Value {
    let mut v = Value::object(vec![
        ("key".into(), Value::String(entry.key)),
        ("kind".into(), Value::Number(entry.kind as u8 as f64)),
    ]);
    if let Some(ms) = entry.copied {
        v.insert("copied".into(), Value::Number(ms as f64));
    }
    v.insert("text".into(), Value::String(entry.text));
    v.insert(
        "files".into(),
        Value::Array(entry.files.into_iter().map(Value::String).collect()),
    );
    v.insert("imageType".into(), Value::String(entry.image_type));
    v
}
fn entry_from_json(v: &Value) -> Option<ClipboardEntry> {
    Some(ClipboardEntry {
        key: v["key"].as_str("").into(),
        kind: match v["kind"].to_int(-1) {
            0 => Kind::Text,
            1 => Kind::Image,
            2 => Kind::Files,
            _ => return None,
        },
        copied: matches!(v["copied"], Value::Number(_)).then(|| v["copied"].to_int(0)),
        text: v["text"].as_str("").into(),
        files: v["files"]
            .to_array()
            .iter()
            .map(|x| x.as_str("").into())
            .collect(),
        image_type: v["imageType"].as_str("").into(),
    })
}
fn sweep(dir: &Path, keep: &BTreeSet<&[u8]>) {
    if let Ok(items) = fs::read_dir(dir) {
        for item in items.flatten() {
            let name = item.file_name();
            let bytes = name.as_bytes();
            if !keep.contains(bytes) && is_body_name(bytes) && item.path().is_file() {
                let _ = fs::remove_file(item.path());
            }
        }
    }
}
fn load_index(dir: &Path, limit: usize) -> Vec<ClipboardEntry> {
    let entries: Vec<_> = fs::read_to_string(dir.join(INDEX_NAME))
        .ok()
        .and_then(|s| Value::parse(&s))
        .map(|v| {
            v.to_array()
                .iter()
                .filter_map(entry_from_json)
                .filter(|e| valid_key(&e.key) && dir.join(&e.key).exists())
                .take(limit)
                .collect()
        })
        .unwrap_or_default();
    sweep(dir, &entries.iter().map(|e| e.key.as_bytes()).collect());
    entries
}
pub fn read_body(path: &Path) -> ClipboardPayload {
    fn decode(mut src: &[u8]) -> Option<ClipboardPayload> {
        let mut out = Vec::new();
        while !src.is_empty() {
            let split = src.iter().position(|b| *b == b'\n')?;
            let mime = &src[..split];
            src = &src[split + 1..];
            let split = src.iter().position(|b| *b == b'\n')?;
            let size = &src[..split];
            if size.is_empty() || !size.iter().all(u8::is_ascii_digit) {
                return None;
            }
            let n = std::str::from_utf8(size).ok()?.parse::<usize>().ok()?;
            src = &src[split + 1..];
            out.push((mime.to_vec(), src.get(..n)?.to_vec()));
            src = &src[n..];
        }
        Some(out)
    }
    file::read(path)
        .and_then(|bytes| decode(&bytes))
        .unwrap_or_default()
}

pub struct ClipboardStore {
    this: Weak<Self>,
    ev: Rc<EventLoop>,
    dir: PathBuf,
    limit: usize,
    loaded: Cell<bool>,
    generation: Cell<u64>,
    entries: RefCell<Vec<ClipboardEntry>>,
    writing: RefCell<BTreeSet<String>>,
    load: RefCell<Job>,
    jobs: RefCell<Vec<Job>>,
    pub changed: Signal<()>,
}
impl ClipboardStore {
    pub fn default_directory() -> PathBuf {
        paths::data_home().join("cutefish/clipboard-history")
    }
    pub fn new(ev: &Rc<EventLoop>, directory: PathBuf, limit: usize) -> Rc<Self> {
        let store = Rc::new_cyclic(|weak| Self {
            this: weak.clone(),
            ev: ev.clone(),
            dir: directory.clone(),
            limit,
            loaded: Cell::default(),
            generation: Cell::default(),
            entries: RefCell::default(),
            writing: RefCell::default(),
            load: RefCell::default(),
            jobs: RefCell::default(),
            changed: Signal::default(),
        });
        let weak = store.this.clone();
        let generation = store.generation.get();
        *store.load.borrow_mut() = run_on_file_thread(
            ev,
            move || load_index(&directory, limit),
            move |older| {
                let Some(this) = weak.upgrade() else { return };
                let mut entries = this.entries.borrow_mut();
                let copied_meanwhile = !entries.is_empty();
                if generation == this.generation.get() {
                    for entry in older {
                        if !entries.iter().any(|e| e.key == entry.key) {
                            entries.push(entry);
                        }
                    }
                    entries.truncate(limit);
                }
                drop(entries);
                this.loaded.set(true);
                if copied_meanwhile {
                    this.save();
                }
                this.changed.emit(());
            },
        );
        store
    }
    pub fn is_loaded(&self) -> bool {
        self.loaded.get()
    }
    pub fn entries(&self) -> Ref<'_, [ClipboardEntry]> {
        Ref::map(self.entries.borrow(), |v| v.as_slice())
    }
    pub fn index_of(&self, key: &str) -> Option<usize> {
        self.entries.borrow().iter().position(|e| e.key == key)
    }
    pub fn body_path(&self, key: &str) -> PathBuf {
        self.dir.join(key)
    }
    fn remember(&self, job: Job) {
        let mut jobs = self.jobs.borrow_mut();
        jobs.retain(Job::is_pending);
        jobs.push(job);
    }
    pub fn add(&self, payload: &ClipboardPayload, copied: Option<i64>) -> bool {
        if payload
            .iter()
            .try_fold(0usize, |a, (_, d)| a.checked_add(d.len()))
            .is_none_or(|n| n > MAX_PAYLOAD_SIZE)
        {
            return false;
        }
        let Some(mut entry) = describe(payload) else {
            return false;
        };
        entry.copied = copied.or_else(|| {
            Some(match SystemTime::now().duration_since(UNIX_EPOCH) {
                Ok(x) => x.as_millis() as i64,
                Err(e) => -(e.duration().as_millis() as i64),
            })
        });
        if self.index_of(&entry.key).is_some() {
            self.move_to_top(&entry.key);
            return true;
        }
        if !self.writing.borrow_mut().insert(entry.key.clone()) {
            return true;
        }
        let mut body = Vec::new();
        for (t, d) in payload {
            body.extend(t);
            body.push(b'\n');
            body.extend(d.len().to_string().bytes());
            body.push(b'\n');
            body.extend(d);
        }
        let dir = self.dir.clone();
        let path = self.body_path(&entry.key);
        let gen_at_submit = self.generation.get();
        let weak = self.this.clone();
        self.remember(run_on_file_thread(
            &self.ev,
            move || write_private(&dir, &path, &body),
            move |written| {
                let Some(this) = weak.upgrade() else { return };
                if gen_at_submit != this.generation.get() {
                    return;
                }
                this.writing.borrow_mut().remove(&entry.key);
                if !written || this.index_of(&entry.key).is_some() {
                    return;
                }
                let mut entries = this.entries.borrow_mut();
                entries.insert(0, entry);
                while entries.len() > this.limit {
                    let path = this.body_path(&entries.pop().unwrap().key);
                    file_thread().post(move || {
                        let _ = fs::remove_file(path);
                    });
                }
                drop(entries);
                this.save();
                this.changed.emit(());
            },
        ));
        true
    }
    pub fn move_to_top(&self, key: &str) {
        let Some(index) = self.index_of(key) else {
            return;
        };
        if index == 0 {
            return;
        }
        let mut entries = self.entries.borrow_mut();
        let entry = entries.remove(index);
        entries.insert(0, entry);
        drop(entries);
        self.save();
        self.changed.emit(());
    }
    pub fn remove(&self, key: &str) {
        let Some(index) = self.index_of(key) else {
            return;
        };
        self.entries.borrow_mut().remove(index);
        let path = self.body_path(key);
        file_thread().post(move || {
            let _ = fs::remove_file(path);
        });
        self.save();
        self.changed.emit(());
    }
    pub fn clear(&self) {
        self.generation.set(self.generation.get().wrapping_add(1));
        self.writing.borrow_mut().clear();
        let paths: Vec<_> = self
            .entries
            .borrow_mut()
            .drain(..)
            .map(|e| self.body_path(&e.key))
            .collect();
        let dir = self.dir.clone();
        file_thread().post(move || {
            let _ = fs::remove_file(dir.join(INDEX_NAME));
            for p in paths {
                let _ = fs::remove_file(p);
            }
            sweep(&dir, &BTreeSet::new());
        });
        self.changed.emit(());
    }
    fn save(&self) {
        if !self.loaded.get() {
            return;
        }
        // Only snapshot metadata here. JSON construction and escaping can
        // take time for a full history; keep both serialization and the
        // atomic write on the same ordered file worker as body mutations.
        let entries = self.entries.borrow().clone();
        let dir = self.dir.clone();
        file_thread().post(move || {
            let index =
                Value::Array(entries.into_iter().map(entry_to_json).collect()).serialize(true);
            write_private(&dir, &dir.join(INDEX_NAME), index.as_bytes());
        });
    }
    pub fn payload(&self, key: &str, done: impl FnOnce(ClipboardPayload) + 'static) {
        let path = valid_key(key).then(|| self.body_path(key));
        let weak = self.this.clone();
        let gen_at_submit = self.generation.get();
        self.remember(run_on_file_thread(
            &self.ev,
            move || path.as_deref().map(read_body).unwrap_or_default(),
            move |body| {
                if let Some(this) = weak.upgrade() {
                    done(if gen_at_submit == this.generation.get() {
                        body
                    } else {
                        Vec::new()
                    });
                }
            },
        ));
    }
}
impl Drop for ClipboardStore {
    fn drop(&mut self) {
        wait_for_file_thread();
    }
}
