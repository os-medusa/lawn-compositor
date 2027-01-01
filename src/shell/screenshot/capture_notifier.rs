use crate::ipc::local_dispatch::{LocalEndpoint, LocalProxy};
use lawn_toolkit::{
    base::{
        dbus::{Connection, Match, PendingCall, Proxy},
        dbus_types::{Value, Variant, VariantMap, read_arguments},
        event_loop::EventLoop,
        i18n::tr,
        paths,
        process::Process,
        thread_pool::{Job, ThreadPool},
        url,
    },
    ui::bitmap::{Bitmap, Format},
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    path::{Path, PathBuf},
    rc::{Rc, Weak},
};
pub const SERVICE: &str = "org.freedesktop.Notifications";
pub const PATH: &str = "/org/freedesktop/Notifications";
pub const FILE_MANAGER_SERVICE: &str = "org.freedesktop.FileManager1";
pub const FILE_MANAGER_PATH: &str = "/org/freedesktop/FileManager1";
pub const SHOW_IN_FOLDER: &str = "show-in-folder";
pub const THUMBNAIL_SIZE: i32 = 132;
pub type ImageData = (i32, i32, i32, bool, i32, i32, Vec<u8>);
type Launch = Rc<dyn Fn(&str, &[String])>;
type PlaySound = Rc<dyn Fn(&str)>;
type NotifyArgs = (
    String,
    u32,
    String,
    String,
    String,
    Vec<String>,
    VariantMap,
    i32,
);

pub struct CaptureNotifier {
    event_loop: Rc<EventLoop>,
    bus: Option<Connection>,
    notifications: Option<Proxy>,
    file_manager_destination: String,
    matches: RefCell<Vec<Match>>,
    paths: RefCell<BTreeMap<u32, String>>,
    jobs: RefCell<Vec<Job>>,
    pending: RefCell<BTreeMap<u64, PendingCall>>,
    next: Cell<u64>,
    endpoint: RefCell<Option<LocalEndpoint<Self>>>,
    launch: Launch,
    play_sound: RefCell<Option<PlaySound>>,
    this: Weak<Self>,
}
impl CaptureNotifier {
    pub fn new(event_loop: &Rc<EventLoop>, bus: Option<Connection>) -> Rc<Self> {
        Self::with_launcher(
            event_loop,
            bus,
            Rc::new(|program, args| {
                let _ = Process::start_detached(program, args, None, &[]);
            }),
        )
    }
    pub fn with_launcher(
        event_loop: &Rc<EventLoop>,
        bus: Option<Connection>,
        launch: Launch,
    ) -> Rc<Self> {
        Self::with_authorities(event_loop, bus, SERVICE, FILE_MANAGER_SERVICE, launch)
    }
    /// Exact source interface/path; verified unique peer destinations also
    /// work with an otherwise isolated bus (no desktop process needed).
    pub fn with_authorities(
        event_loop: &Rc<EventLoop>,
        bus: Option<Connection>,
        notification_destination: &str,
        file_manager_destination: &str,
        launch: Launch,
    ) -> Rc<Self> {
        let notifications = bus
            .as_ref()
            .map(|bus| bus.proxy(notification_destination, PATH, SERVICE));
        let this = Rc::new_cyclic(|this| Self {
            event_loop: event_loop.clone(),
            bus,
            notifications,
            file_manager_destination: file_manager_destination.into(),
            matches: Default::default(),
            paths: Default::default(),
            jobs: Default::default(),
            pending: Default::default(),
            next: Cell::new(1),
            endpoint: Default::default(),
            launch,
            play_sound: Default::default(),
            this: this.clone(),
        });
        this.endpoint
            .replace(Some(LocalEndpoint::register(&this, event_loop)));
        if let Some(proxy) = &this.notifications {
            let local = this.local();
            if let Ok(slot) = async_io::block_on(proxy.on_signal("ActionInvoked", move |msg| {
                if let Ok(Some((id, action))) = read_arguments::<(u32, String)>(&msg) {
                    local.post(move |this| this.action_invoked(id, &action));
                }
            })) {
                this.matches.borrow_mut().push(slot);
            }
            let local = this.local();
            if let Ok(slot) =
                async_io::block_on(proxy.on_signal("NotificationClosed", move |msg| {
                    if let Ok(Some((id,))) = read_arguments::<(u32,)>(&msg) {
                        local.post(move |this| {
                            this.paths.borrow_mut().remove(&id);
                        });
                    }
                }))
            {
                this.matches.borrow_mut().push(slot);
            }
        }
        this
    }
    fn local(&self) -> LocalProxy<Self> {
        self.endpoint.borrow().as_ref().unwrap().proxy()
    }
    pub fn set_play_sound(&self, play: Option<PlaySound>) {
        self.play_sound.replace(play);
    }
    pub fn sound_file(event: &str) -> PathBuf {
        let mut roots = vec![paths::data_home()];
        roots.extend(paths::data_directories());
        Self::sound_file_in_roots(event, &roots).unwrap_or_default()
    }
    pub fn sound_file_in_roots(event: &str, roots: &[PathBuf]) -> Option<PathBuf> {
        for root in roots {
            for variant in ["stereo", ""] {
                for extension in [".oga", ".ogg", ".wav"] {
                    let path = root
                        .join("sounds/freedesktop")
                        .join(variant)
                        .join(format!("{event}{extension}"));
                    if path.is_file() {
                        return Some(path);
                    }
                }
            }
        }
        None
    }
    pub fn play_shutter(&self) {
        self.play_shutter_file(&Self::sound_file("screen-capture"));
    }
    /// Path is already resolved by source theme search. The default is
    /// delegated to pw-play; test/host injection never starts a real player.
    pub fn play_shutter_file(&self, file: &Path) {
        if file.as_os_str().is_empty() {
            return;
        }
        let file = file.to_string_lossy().into_owned();
        let play = self.play_sound.borrow().clone();
        if let Some(play) = play {
            play(&file);
        } else {
            (self.launch)("pw-play", &[file]);
        }
    }
    pub fn notify_saved(&self, path: &str, video: bool) {
        let file_name = Path::new(path)
            .file_name()
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
        self.notify(
            &tr(if video {
                "Screen Recording"
            } else {
                "Screenshot"
            }),
            &file_name,
            if video { "" } else { path },
            path,
            &Bitmap::default(),
        );
    }
    pub fn thumbnail<'a>(image: &Bitmap<'a>) -> Bitmap<'a> {
        if image.width() <= THUMBNAIL_SIZE || image.height() <= THUMBNAIL_SIZE {
            return image.clone();
        }
        let width = i64::from(image.width());
        let height = i64::from(image.height());
        let size = i64::from(THUMBNAIL_SIZE);
        let scaled_width = size * width / height;
        if scaled_width >= size {
            image.scaled(scaled_width as i32, THUMBNAIL_SIZE, true)
        } else {
            image.scaled(THUMBNAIL_SIZE, (size * height / width) as i32, true)
        }
    }
    pub fn image_data(image: &Bitmap<'_>) -> Option<ImageData> {
        if image.is_null() {
            return None;
        }
        let rgba = image.converted(Format::Rgba8888Premultiplied);
        let mut bytes = rgba.bits().to_vec();
        // D-Bus notification wire pixels are unpremultiplied RGBA.
        for pixel in bytes.chunks_exact_mut(4) {
            let alpha = u32::from(pixel[3]);
            if alpha == 0 || alpha == 255 {
                continue;
            }
            for c in &mut pixel[..3] {
                *c = ((u32::from(*c) * 255 + alpha / 2) / alpha).min(255) as u8;
            }
        }
        Some((
            rgba.width(),
            rgba.height(),
            i32::try_from(rgba.stride()).ok()?,
            true,
            8,
            4,
            bytes,
        ))
    }
    /// The native shell does not assume an arbitrary holder of the public
    /// notification bus name is authorized to receive screenshot pixels.
    /// Keep source user feedback, without a private thumbnail, until a
    /// notification owner with verified capture authority exists.
    pub fn notify_saved_without_preview_or_actions(&self) {
        self.notify(
            &tr("Screenshot"),
            &tr("Screenshot saved"),
            "",
            "",
            &Bitmap::default(),
        );
    }
    pub(super) fn notify_incomplete_without_preview_or_actions(&self) {
        self.notify(
            &tr("Screenshot"),
            &tr("Some screenshots were saved; others could not be saved."),
            "",
            "",
            &Bitmap::default(),
        );
    }
    #[cfg(test)]
    pub(super) fn pending_notices(&self) -> usize {
        self.pending.borrow().len()
    }
    pub fn notify_copied_without_preview(&self) {
        self.notify(
            &tr("Screenshot"),
            &tr("Copied to the clipboard"),
            "",
            "",
            &Bitmap::default(),
        );
    }
    pub fn notify_taken_without_preview(&self) {
        self.notify(
            &tr("Screenshot"),
            &tr("Taken from the command line"),
            "",
            "",
            &Bitmap::default(),
        );
    }
    pub fn notify_copied(&self, image: &Bitmap<'_>) {
        self.notify_picture(tr("Copied to the clipboard"), image);
    }
    pub fn notify_taken(&self, image: &Bitmap<'_>) {
        self.notify_picture(tr("Taken from the command line"), image);
    }
    fn notify_picture(&self, body: String, image: &Bitmap<'_>) {
        if self.bus.is_none() {
            return;
        }
        let image: Bitmap<'static> = Bitmap::copy_of(
            image.bits(),
            image.width(),
            image.height(),
            image.stride(),
            image.format(),
        );
        let weak = self.this.clone();
        self.jobs.borrow_mut().push(ThreadPool::global().run(
            &self.event_loop,
            move || Self::thumbnail(&image),
            move |small| {
                if let Some(this) = weak.upgrade() {
                    this.notify(&tr("Screenshot"), &body, "", "", &small);
                    this.jobs.borrow_mut().retain(Job::is_pending);
                }
            },
        ));
    }
    /// Source direct screenshot announcement for a real ScreenshotShellHost.
    /// No bus means the host cannot claim to have announced a private capture.
    pub fn announce_taken(&self, image: &Bitmap<'_>) -> bool {
        if self.bus.is_none() {
            return false;
        }
        self.play_shutter();
        self.notify_taken(image);
        true
    }
    pub fn notify_failed(&self, summary: &str, reason: &str) {
        self.notify(summary, reason, "", "", &Bitmap::default());
    }
    fn next_call(&self) -> u64 {
        let id = self.next.get();
        self.next.set(id.wrapping_add(1));
        id
    }
    fn track(&self, id: u64, call: PendingCall) {
        if !call.is_null() {
            self.pending.borrow_mut().insert(id, call);
        }
    }
    fn notify(&self, summary: &str, body: &str, image: &str, path: &str, thumbnail: &Bitmap<'_>) {
        let Some(proxy) = &self.notifications else {
            return;
        };
        let mut hints = VariantMap::new();
        hints.insert("urgency".into(), Variant::from(1u8));
        hints.insert(
            "desktop-entry".into(),
            Value::from("cutefish-screenshot").try_to_owned().unwrap(),
        );
        if !image.is_empty() {
            hints.insert(
                "image-path".into(),
                Value::from(image).try_to_owned().unwrap(),
            );
        }
        if let Some(data) = Self::image_data(thumbnail)
            && let Ok(value) = Value::new(data).try_to_owned()
        {
            hints.insert("image-data".into(), value);
        }
        let actions = if path.is_empty() {
            Vec::new()
        } else {
            vec![
                "default".into(),
                String::new(),
                SHOW_IN_FOLDER.into(),
                tr("Show in Folder"),
            ]
        };
        let args: NotifyArgs = (
            String::new(),
            0,
            "accessories-screenshot".into(),
            summary.into(),
            body.into(),
            actions,
            hints,
            -1,
        );
        let id = self.next_call();
        let local = self.local();
        let path = path.to_owned();
        self.track(
            id,
            proxy.call_async("Notify", args, move |reply: Result<u32, _>| {
                local.post(move |this| {
                    if let Ok(notification) = reply
                        && notification != 0
                        && !path.is_empty()
                    {
                        this.paths.borrow_mut().insert(notification, path);
                    }
                    this.pending.borrow_mut().remove(&id);
                });
            }),
        );
    }
    fn action_invoked(&self, id: u32, action: &str) {
        let Some(path) = self.paths.borrow().get(&id).cloned() else {
            return;
        };
        match action {
            "default" => (self.launch)("xdg-open", &[path]),
            SHOW_IN_FOLDER => {
                let Some(bus) = &self.bus else {
                    return;
                };
                let proxy = bus.proxy(
                    &self.file_manager_destination,
                    FILE_MANAGER_PATH,
                    FILE_MANAGER_SERVICE,
                );
                let local = self.local();
                let id = self.next_call();
                let uri = url::from_local_file(&path);
                self.track(
                    id,
                    proxy.call_async(
                        "ShowItems",
                        (vec![uri], String::new()),
                        move |reply: Result<(), _>| {
                            local.post(move |this| {
                                if reply.is_err() {
                                    let folder =
                                        Path::new(&path).parent().map_or_else(String::new, |p| {
                                            p.to_string_lossy().into_owned()
                                        });
                                    (this.launch)("xdg-open", &[folder]);
                                }
                                this.pending.borrow_mut().remove(&id);
                            });
                        },
                    ),
                );
            }
            _ => {}
        }
    }
}
