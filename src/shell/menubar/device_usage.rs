// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
use crate::shell::common::task_manager::TaskManager;
use lawn_toolkit::base::{
    event_loop::EventLoop,
    signal::{Signal, Subscription},
    timer::Timer,
};
use rustix::{fd::OwnedFd, fs::inotify};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    fs::{self, File},
    io::{BufRead, BufReader},
    mem::MaybeUninit,
    os::unix::ffi::OsStrExt,
    path::PathBuf,
    rc::{Rc, Weak},
    time::Duration,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    #[default]
    Camera,
    Microphone,
    SystemAudio,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct DeviceUse {
    pub kind: Kind,
    pub pid: u32,
    pub app_id: String,
    pub name: String,
}
pub type DeviceUses = Vec<DeviceUse>;
pub type Properties = BTreeMap<String, String>;

fn value_of<'a>(properties: &'a Properties, key: &str) -> &'a str {
    properties.get(key).map_or("", String::as_str)
}
fn to_id(text: &[u8]) -> u32 {
    if text.is_empty() || text.len() > 10 || !text.iter().all(u8::is_ascii_digit) {
        return 0;
    }
    std::str::from_utf8(text)
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0)
}
fn is_watched_class(media_class: &str) -> bool {
    matches!(
        media_class,
        "Audio/Source"
            | "Audio/Source/Virtual"
            | "Audio/Sink"
            | "Video/Source"
            | "Stream/Input/Audio"
            | "Stream/Input/Video"
    )
}
fn is_camera(properties: &Properties) -> bool {
    value_of(properties, "media.role") == "Camera"
        || matches!(value_of(properties, "device.api"), "v4l2" | "libcamera")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GlobalKind {
    Node,
    Client,
    Link,
    Other,
}
struct Proxy {
    client: bool,
    properties: Properties,
    running: bool,
}

/// PipeWireCapture's graph policy. Transport is owned by an injected native
/// PipeWire/framework registry adapter (not a compositor-side unsafe ABI).
/// It must deliver initial properties only for successful node/client binds,
/// replace properties on info change-mask notifications, and deliver removals.
/// On core loss, disconnect the transport then call disconnected(). The
/// separate PipeWireReconnectBackoff implements the original retry schedule.
pub struct PipeWireCapture {
    this: Weak<Self>,
    ev: Rc<EventLoop>,
    proxies: RefCell<BTreeMap<u32, Proxy>>,
    links: RefCell<BTreeMap<u32, (u32, u32)>>,
    uses: RefCell<DeviceUses>,
    update_pending: Cell<bool>,
    pub uses_changed: Signal<()>,
}
impl PipeWireCapture {
    pub fn new(ev: &Rc<EventLoop>) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            ev: ev.clone(),
            proxies: Default::default(),
            links: Default::default(),
            uses: Default::default(),
            update_pending: Cell::new(false),
            uses_changed: Default::default(),
        })
    }
    pub fn uses(&self) -> DeviceUses {
        self.uses.borrow().clone()
    }
    pub fn add_global(&self, id: u32, kind: GlobalKind, properties: Option<Properties>) {
        let Some(properties) = properties else { return };
        match kind {
            GlobalKind::Link => {
                let output = to_id(value_of(&properties, "link.output.node").as_bytes());
                let input = to_id(value_of(&properties, "link.input.node").as_bytes());
                if output != 0 && input != 0 {
                    self.links.borrow_mut().insert(id, (output, input));
                    self.schedule_update();
                }
                return;
            }
            GlobalKind::Node if is_watched_class(value_of(&properties, "media.class")) => (),
            GlobalKind::Client => (),
            _ => return,
        }
        self.proxies.borrow_mut().entry(id).or_insert(Proxy {
            client: kind == GlobalKind::Client,
            properties,
            running: false,
        });
    }
    /// The None fields correspond to absent PipeWire info change-mask bits.
    pub fn node_info(&self, id: u32, properties: Option<Properties>, running: Option<bool>) {
        {
            let mut proxies = self.proxies.borrow_mut();
            let Some(node) = proxies.get_mut(&id).filter(|p| !p.client) else {
                return;
            };
            if let Some(properties) = properties {
                node.properties = properties;
            }
            if let Some(running) = running {
                node.running = running;
            }
        }
        self.schedule_update();
    }
    pub fn client_info(&self, id: u32, properties: Option<Properties>) {
        let Some(properties) = properties else { return };
        {
            let mut proxies = self.proxies.borrow_mut();
            let Some(client) = proxies.get_mut(&id).filter(|p| p.client) else {
                return;
            };
            client.properties = properties;
        }
        self.schedule_update();
    }
    pub fn remove_global(&self, id: u32) {
        let proxy = self.proxies.borrow_mut().remove(&id).is_some();
        let link = self.links.borrow_mut().remove(&id).is_some();
        if proxy || link {
            self.schedule_update();
        }
    }
    pub fn disconnected(&self) {
        self.proxies.borrow_mut().clear();
        self.links.borrow_mut().clear();
        self.update();
    }
    fn schedule_update(&self) {
        if self.update_pending.replace(true) {
            return;
        }
        let weak = self.this.clone();
        self.ev.post(move |_| {
            if let Some(capture) = weak.upgrade() {
                capture.update();
            }
        });
    }
    fn update(&self) {
        self.update_pending.set(false);
        let mut uses = Vec::new();
        {
            let proxies = self.proxies.borrow();
            let links = self.links.borrow();
            for (&id, stream) in proxies.iter() {
                if stream.client
                    || !stream.running
                    || !value_of(&stream.properties, "media.class").starts_with("Stream/Input/")
                    || value_of(&stream.properties, "node.name").starts_with("cutefish.internal.")
                    || value_of(&stream.properties, "stream.monitor") == "true"
                    || stream.properties.contains_key("node.link-group")
                {
                    continue;
                }
                for &(output, input) in links.values() {
                    if input != id {
                        continue;
                    }
                    let Some(source) = proxies.get(&output).filter(|p| !p.client) else {
                        continue;
                    };
                    let kind = match value_of(&source.properties, "media.class") {
                        "Video/Source" if is_camera(&source.properties) => Kind::Camera,
                        c if c.starts_with("Audio/Source") => Kind::Microphone,
                        "Audio/Sink" => Kind::SystemAudio,
                        _ => continue,
                    };
                    let use_ = Self::use_of(&proxies, stream, kind);
                    if !uses.contains(&use_) {
                        uses.push(use_);
                    }
                }
            }
        }
        uses.sort_unstable();
        if *self.uses.borrow() != uses {
            self.uses.replace(uses);
            self.uses_changed.emit(());
        }
    }
    fn use_of(proxies: &BTreeMap<u32, Proxy>, stream: &Proxy, kind: Kind) -> DeviceUse {
        let empty = Properties::new();
        let client = proxies
            .get(&to_id(value_of(&stream.properties, "client.id").as_bytes()))
            .filter(|p| p.client)
            .map_or(&empty, |p| &p.properties);
        // Ignore sandbox-provided process IDs except for the PulseAudio bridge;
        // native clients use the authenticated socket peer's PID.
        let pid_key = if value_of(client, "client.api") == "pipewire-pulse" {
            "application.process.id"
        } else {
            "pipewire.sec.pid"
        };
        let name = value_of(&stream.properties, "application.name");
        DeviceUse {
            kind,
            pid: to_id(value_of(client, pid_key).as_bytes()),
            app_id: value_of(client, "pipewire.access.portal.app_id").into(),
            name: if name.is_empty() {
                value_of(client, "application.name")
            } else {
                name
            }
            .into(),
        }
    }
}

fn is_video_device(name: &[u8]) -> bool {
    name.strip_prefix(b"video")
        .is_some_and(|n| !n.is_empty() && n.iter().all(u8::is_ascii_digit))
}

/// Source watcher uses only the two explicitly supplied roots. It does not
/// open video devices; inotify observes open/close notifications, and process
/// fd symlinks identify holders after the source's one-second settle timer.
pub struct VideoDeviceWatch {
    ev: Rc<EventLoop>,
    device_directory: PathBuf,
    process_directory: PathBuf,
    fd: Option<OwnedFd>,
    directory_watch: Option<i32>,
    watch: Cell<Option<u64>>,
    devices: RefCell<BTreeMap<i32, PathBuf>>,
    settle: Rc<Timer>,
    uses: RefCell<DeviceUses>,
    pub uses_changed: Signal<()>,
}
impl VideoDeviceWatch {
    pub const SETTLE_DELAY: Duration = Duration::from_secs(1);
    pub fn new(
        ev: &Rc<EventLoop>,
        device_directory: PathBuf,
        process_directory: PathBuf,
    ) -> Rc<Self> {
        let device_directory = fs::canonicalize(&device_directory).unwrap_or(device_directory);
        let fd = inotify::init(inotify::CreateFlags::NONBLOCK | inotify::CreateFlags::CLOEXEC).ok();
        let directory_watch = fd.as_ref().and_then(|fd| {
            inotify::add_watch(
                fd,
                &device_directory,
                inotify::WatchFlags::CREATE
                    | inotify::WatchFlags::DELETE
                    | inotify::WatchFlags::MOVED_TO
                    | inotify::WatchFlags::MOVED_FROM,
            )
            .ok()
        });
        let watch = Rc::new(Self {
            ev: ev.clone(),
            device_directory,
            process_directory,
            fd,
            directory_watch,
            watch: Cell::new(None),
            devices: Default::default(),
            settle: Timer::new(ev),
            uses: Default::default(),
            uses_changed: Default::default(),
        });
        watch.settle.set_single_shot(true);
        let weak = Rc::downgrade(&watch);
        watch.settle.on_timeout(move |_| {
            if let Some(watch) = weak.upgrade() {
                watch.scan();
            }
        });
        if let Some(fd) = &watch.fd {
            let weak = Rc::downgrade(&watch);
            watch.watch.set(
                ev.watch(fd, libc::EPOLLIN as u32, move |_, _| {
                    if let Some(watch) = weak.upgrade() {
                        watch.read_events();
                    }
                })
                .ok(),
            );
            watch.watch_devices();
            watch.scan();
        }
        watch
    }
    pub fn uses(&self) -> DeviceUses {
        self.uses.borrow().clone()
    }
    fn read_events(&self) {
        let Some(fd) = &self.fd else { return };
        let mut buffer = [MaybeUninit::<u8>::uninit(); 4096];
        let mut reader = inotify::Reader::new(fd, &mut buffer);
        let mut devices_changed = false;
        let mut accessed = false;
        while let Ok(event) = reader.next() {
            if Some(event.wd()) == self.directory_watch {
                if event
                    .file_name()
                    .is_some_and(|name| is_video_device(name.to_bytes()))
                {
                    devices_changed = true;
                }
            } else if event.events().contains(inotify::ReadFlags::IGNORED) {
                self.devices.borrow_mut().remove(&event.wd());
                devices_changed = true;
            } else {
                accessed = true;
            }
        }
        if devices_changed {
            self.watch_devices();
        }
        if (devices_changed || accessed) && !self.settle.is_active() {
            let _ = self.settle.start_with(Self::SETTLE_DELAY);
        }
    }
    fn watch_devices(&self) {
        let Some(fd) = &self.fd else { return };
        let Ok(directory) = fs::read_dir(&self.device_directory) else {
            return;
        };
        for entry in directory.flatten() {
            if !is_video_device(entry.file_name().as_bytes()) {
                continue;
            }
            let path = entry.path();
            // An existing device gets its existing watch descriptor.
            if let Ok(wd) = inotify::add_watch(
                fd,
                &path,
                inotify::WatchFlags::OPEN
                    | inotify::WatchFlags::CLOSE_WRITE
                    | inotify::WatchFlags::CLOSE_NOWRITE,
            ) {
                self.devices.borrow_mut().insert(wd, path);
            }
        }
    }
    pub fn scan(&self) {
        let mut uses = Vec::new();
        {
            let devices = self.devices.borrow();
            if !devices.is_empty()
                && let Ok(processes) = fs::read_dir(&self.process_directory)
            {
                for process in processes.flatten() {
                    let pid = to_id(process.file_name().as_bytes());
                    if pid == 0 {
                        continue;
                    }
                    let Ok(descriptors) = fs::read_dir(process.path().join("fd")) else {
                        continue;
                    };
                    let holds = descriptors.flatten().any(|entry| {
                        !entry.file_name().as_bytes().starts_with(b".")
                            && fs::read_link(entry.path()).is_ok_and(|target| {
                                devices
                                    .values()
                                    .any(|device| device.as_os_str() == target.as_os_str())
                            })
                    });
                    if !holds {
                        continue;
                    }
                    let mut name = Vec::new();
                    if let Ok(file) = File::open(process.path().join("comm")) {
                        let _ = BufReader::new(file).read_until(b'\n', &mut name);
                        if name.last() == Some(&b'\n') {
                            name.pop();
                        }
                    }
                    let name = String::from_utf8_lossy(&name).into_owned();
                    if matches!(name.as_str(), "pipewire" | "wireplumber") {
                        continue;
                    }
                    uses.push(DeviceUse {
                        kind: Kind::Camera,
                        pid,
                        name,
                        ..Default::default()
                    });
                }
            }
        }
        uses.sort_unstable_by(|a, b| (a.pid, &a.name).cmp(&(b.pid, &b.name)));
        if *self.uses.borrow() != uses {
            self.uses.replace(uses);
            self.uses_changed.emit(());
        }
    }
}
impl Drop for VideoDeviceWatch {
    fn drop(&mut self) {
        if let Some(watch) = self.watch.take() {
            self.ev.unwatch(watch);
        }
        self.settle.stop();
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Application {
    pub name: String,
    pub icon: String,
    pub camera: bool,
    pub microphone: bool,
    pub system_audio: bool,
}
pub struct DeviceUsage {
    capture: Option<Rc<PipeWireCapture>>,
    video_devices: Option<Rc<VideoDeviceWatch>>,
    tasks: Option<Rc<TaskManager>>,
    uses: RefCell<DeviceUses>,
    applications: RefCell<Vec<Application>>,
    subscriptions: RefCell<Vec<Subscription>>,
    pub uses_changed: Signal<()>,
    pub applications_changed: Signal<()>,
}
impl DeviceUsage {
    pub fn new(
        capture: Option<Rc<PipeWireCapture>>,
        video_devices: Option<Rc<VideoDeviceWatch>>,
        tasks: Option<Rc<TaskManager>>,
    ) -> Rc<Self> {
        let usage = Rc::new(Self {
            capture,
            video_devices,
            tasks,
            uses: Default::default(),
            applications: Default::default(),
            subscriptions: Default::default(),
            uses_changed: Default::default(),
            applications_changed: Default::default(),
        });
        for signal in [
            usage.capture.as_ref().map(|c| &c.uses_changed),
            usage.video_devices.as_ref().map(|v| &v.uses_changed),
        ]
        .into_iter()
        .flatten()
        {
            let weak = Rc::downgrade(&usage);
            usage
                .subscriptions
                .borrow_mut()
                .push(signal.connect(move |_| {
                    if let Some(usage) = weak.upgrade() {
                        usage.update();
                    }
                }));
        }
        if let Some(tasks) = &usage.tasks {
            let weak = Rc::downgrade(&usage);
            usage
                .subscriptions
                .borrow_mut()
                .push(tasks.window_entry_changed.connect(move |_| {
                    if let Some(usage) = weak.upgrade() {
                        usage.update_applications();
                    }
                }));
        }
        usage.update();
        usage
    }
    pub fn uses(&self) -> DeviceUses {
        self.uses.borrow().clone()
    }
    pub fn applications(&self) -> Vec<Application> {
        self.applications.borrow().clone()
    }
    pub fn camera(&self) -> bool {
        self.is_used(Kind::Camera)
    }
    pub fn microphone(&self) -> bool {
        self.is_used(Kind::Microphone)
    }
    pub fn system_audio(&self) -> bool {
        self.is_used(Kind::SystemAudio)
    }
    fn is_used(&self, kind: Kind) -> bool {
        self.uses.borrow().iter().any(|u| u.kind == kind)
    }
    fn update(&self) {
        let mut uses = self
            .capture
            .as_ref()
            .map_or_else(Vec::new, |capture| capture.uses());
        if let Some(video_devices) = &self.video_devices {
            for use_ in video_devices.uses() {
                if !uses.contains(&use_) {
                    uses.push(use_);
                }
            }
        }
        self.set_uses(uses);
    }
    pub fn set_uses_for_testing(&self, uses: DeviceUses) {
        self.set_uses(uses);
    }
    fn set_uses(&self, mut uses: DeviceUses) {
        uses.sort_by_key(|u| u.kind); // source stable kind sort
        if *self.uses.borrow() == uses {
            return;
        }
        self.uses.replace(uses);
        self.uses_changed.emit(());
        self.update_applications();
    }
    fn update_applications(&self) {
        let mut applications: Vec<Application> = Vec::new();
        let mut keys: Vec<String> = Vec::new();
        for use_ in self.uses.borrow().iter() {
            let entry = self
                .tasks
                .as_ref()
                .and_then(|tasks| tasks.entry_for_process(i64::from(use_.pid), &use_.app_id));
            let name = entry.as_ref().map_or(&use_.name, |entry| &entry.name);
            let key = entry.as_ref().map_or(name, |entry| &entry.id);
            let index = keys.iter().position(|k| k == key).unwrap_or_else(|| {
                keys.push(key.clone());
                applications.push(Application {
                    name: name.clone(),
                    icon: entry
                        .as_ref()
                        .map_or_else(String::new, |entry| entry.icon.clone()),
                    ..Default::default()
                });
                keys.len() - 1
            });
            match use_.kind {
                Kind::Camera => applications[index].camera = true,
                Kind::Microphone => applications[index].microphone = true,
                Kind::SystemAudio => applications[index].system_audio = true,
            }
        }
        if *self.applications.borrow() != applications {
            self.applications.replace(applications);
            self.applications_changed.emit(());
        }
    }
}
