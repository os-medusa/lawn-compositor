// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use crate::shell::common::file_thread::{run_on_file_thread, write_settings};
use lawn_toolkit::base::{
    event_loop::EventLoop,
    geometry::Rect,
    paths::{UserDirectory, user_directory},
    settings::Settings,
    signal::Signal,
    thread_pool::Job,
};
use std::{
    cell::{Cell, RefCell},
    path::{Path, PathBuf},
    rc::Rc,
};
pub const DEFAULT: &str = "default";
pub const DESKTOP: &str = "desktop";
pub const DOCUMENTS: &str = "documents";
pub const CLIPBOARD: &str = "clipboard";
pub const CUSTOM: &str = "custom";
fn key(name: &str) -> String {
    format!("Screenshot/{name}")
}
fn valid(value: &str, video: bool) -> String {
    if [DEFAULT, DESKTOP, DOCUMENTS, CLIPBOARD, CUSTOM].contains(&value)
        && !(video && value == CLIPBOARD)
    {
        value.into()
    } else {
        DEFAULT.into()
    }
}
#[derive(Clone, Debug, PartialEq)]
pub struct Values {
    pub image_destination: String,
    pub video_destination: String,
    pub custom_image_folder: String,
    pub custom_video_folder: String,
    pub timer: i32,
    pub microphone: String,
    pub show_pointer: bool,
    pub record_pointer: bool,
    pub remember_selection: bool,
    pub last_selection: Rect,
    pub toolbar_geometry: Rect,
    pub last_type: i32,
    pub last_source: i32,
}
impl Default for Values {
    fn default() -> Self {
        Self {
            image_destination: DEFAULT.into(),
            video_destination: DEFAULT.into(),
            custom_image_folder: String::new(),
            custom_video_folder: String::new(),
            timer: 0,
            microphone: String::new(),
            show_pointer: false,
            record_pointer: true,
            remember_selection: true,
            last_selection: Rect::default(),
            toolbar_geometry: Rect::default(),
            last_type: 0,
            last_source: 2,
        }
    }
}
impl Values {
    pub fn load(path: &Path) -> Self {
        let s = Settings::new(path.to_path_buf());
        let text = |k: &str| s.string_value(&key(k), "");
        Self {
            image_destination: valid(&text("ImageDestination"), false),
            video_destination: valid(&text("VideoDestination"), true),
            custom_image_folder: text("CustomImageFolder"),
            custom_video_folder: text("CustomVideoFolder"),
            timer: (s.int_value(&key("Timer"), 0) as i32).max(0),
            microphone: text("Microphone"),
            show_pointer: s.bool_value(&key("ShowPointer"), false),
            record_pointer: s.bool_value(&key("RecordPointer"), true),
            remember_selection: s.bool_value(&key("RememberSelection"), true),
            last_selection: s
                .rect_value(&key("LastSelection"))
                .map_or_else(Rect::default, |r| Rect::new(r.x, r.y, r.width, r.height)),
            toolbar_geometry: s
                .rect_value(&key("ToolbarGeometry"))
                .map_or_else(Rect::default, |r| Rect::new(r.x, r.y, r.width, r.height)),
            last_type: s.int_value(&key("LastType"), 0) as i32,
            last_source: s.int_value(&key("LastSource"), 2) as i32,
        }
    }
    pub fn folder(&self, video: bool) -> PathBuf {
        let (dest, custom) = if video {
            (&self.video_destination, &self.custom_video_folder)
        } else {
            (&self.image_destination, &self.custom_image_folder)
        };
        match dest.as_str() {
            CLIPBOARD => PathBuf::new(),
            DESKTOP => user_directory(UserDirectory::Desktop),
            DOCUMENTS => user_directory(UserDirectory::Documents),
            CUSTOM if !custom.is_empty() => PathBuf::from(custom),
            _ if video => user_directory(UserDirectory::Videos),
            _ => user_directory(UserDirectory::Pictures).join("Screenshots"),
        }
    }
}
pub struct CaptureSettings {
    path: PathBuf,
    values: RefCell<Values>,
    ready: Cell<bool>,
    load: RefCell<Option<Job>>,
    pub changed: Signal<()>,
}
macro_rules! setter {
    ($fn:ident,$field:ident,$ty:ty,$key:literal,$method:ident,$notify:expr) => {
        pub fn $fn(&self, value: $ty) {
            if self.values.borrow().$field == value {
                return;
            }
            self.values.borrow_mut().$field = value;
            self.write(move |s| s.$method(&key($key), value));
            if $notify {
                self.changed.emit(());
            }
        }
    };
}
impl CaptureSettings {
    pub fn new(event_loop: &Rc<EventLoop>, path: PathBuf) -> Rc<Self> {
        let this = Rc::new(Self {
            path: path.clone(),
            values: Default::default(),
            ready: Cell::new(false),
            load: Default::default(),
            changed: Default::default(),
        });
        let weak = Rc::downgrade(&this);
        this.load.replace(Some(run_on_file_thread(
            event_loop,
            move || Values::load(&path),
            move |values| {
                if let Some(s) = weak.upgrade() {
                    s.values.replace(values);
                    s.ready.set(true);
                    s.changed.emit(());
                }
            },
        )));
        this
    }
    pub fn ready(&self) -> bool {
        self.ready.get()
    }
    pub fn values(&self) -> Values {
        self.values.borrow().clone()
    }
    fn write(&self, f: impl FnOnce(&mut Settings) + Send + 'static) {
        write_settings(self.path.clone(), f);
    }
    pub fn set_destination(&self, video: bool, value: &str) {
        let value = valid(value, video);
        let mut values = self.values.borrow_mut();
        let field = if video {
            &mut values.video_destination
        } else {
            &mut values.image_destination
        };
        if *field == value {
            return;
        }
        *field = value.clone();
        drop(values);
        self.write(move |s| {
            s.set_value(
                &key(if video {
                    "VideoDestination"
                } else {
                    "ImageDestination"
                }),
                &value,
            )
        });
        self.changed.emit(());
    }
    pub fn set_custom_folder(&self, video: bool, folder: &str) {
        if folder.is_empty() {
            return;
        }
        let mut values = self.values.borrow_mut();
        if video {
            values.custom_video_folder = folder.into();
            values.video_destination = CUSTOM.into();
        } else {
            values.custom_image_folder = folder.into();
            values.image_destination = CUSTOM.into();
        }
        drop(values);
        let folder = folder.to_owned();
        self.write(move |s| {
            s.set_value(
                &key(if video {
                    "CustomVideoFolder"
                } else {
                    "CustomImageFolder"
                }),
                &folder,
            );
            s.set_value(
                &key(if video {
                    "VideoDestination"
                } else {
                    "ImageDestination"
                }),
                CUSTOM,
            );
        });
        self.changed.emit(());
    }
    pub fn set_timer(&self, seconds: i32) {
        let seconds = seconds.max(0);
        if self.values.borrow().timer != seconds {
            self.values.borrow_mut().timer = seconds;
            self.write(move |s| s.set_int(&key("Timer"), seconds));
            self.changed.emit(());
        }
    }
    pub fn set_microphone(&self, node: String) {
        if self.values.borrow().microphone != node {
            self.values.borrow_mut().microphone = node.clone();
            self.write(move |s| s.set_value(&key("Microphone"), &node));
            self.changed.emit(());
        }
    }
    setter!(
        set_show_pointer,
        show_pointer,
        bool,
        "ShowPointer",
        set_bool,
        true
    );
    setter!(
        set_record_pointer,
        record_pointer,
        bool,
        "RecordPointer",
        set_bool,
        true
    );
    setter!(
        set_remember_selection,
        remember_selection,
        bool,
        "RememberSelection",
        set_bool,
        true
    );
    fn write_rect(&self, name: &'static str, value: Rect) {
        self.write(move |s| {
            s.set_rect(
                &key(name),
                lawn_toolkit::base::settings::Rect {
                    x: value.x(),
                    y: value.y(),
                    width: value.width(),
                    height: value.height(),
                },
            )
        });
    }
    pub fn set_last_selection(&self, value: Rect) {
        if self.values.borrow().last_selection != value {
            self.values.borrow_mut().last_selection = value;
            self.write_rect("LastSelection", value);
        }
    }
    pub fn set_toolbar_geometry(&self, value: Rect) {
        if self.values.borrow().toolbar_geometry != value {
            self.values.borrow_mut().toolbar_geometry = value;
            self.write_rect("ToolbarGeometry", value);
            self.changed.emit(());
        }
    }
    pub fn set_last_mode(&self, kind: i32, source: i32) {
        let mut v = self.values.borrow_mut();
        if v.last_type == kind && v.last_source == source {
            return;
        }
        v.last_type = kind;
        v.last_source = source;
        drop(v);
        self.write(move |s| {
            s.set_int(&key("LastType"), kind);
            s.set_int(&key("LastSource"), source);
        });
    }
}
