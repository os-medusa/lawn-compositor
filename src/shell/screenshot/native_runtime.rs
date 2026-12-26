// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Native owner for the source full-screen screenshot action. No device or
//! renderer is opened here; ScreenGrabber uses the current CaptureRuntime.
//! Region/toolbar/recording require their own real presenter and are unavailable.
use super::{
    capture_clipboard::CaptureClipboard,
    capture_notifier::CaptureNotifier,
    capture_settings::{CLIPBOARD, CaptureSettings},
    recording_owner::{current_timestamp, timestamp},
    screen_capture::{Intent, Output, ScreenCapture, combine},
    screenshot_owner::{ScreenshotOwner, ScreenshotShellHost, display_outputs},
    screenshot_service::{ScreenshotAction, ScreenshotService},
};
use crate::{
    accelerators::actions::Action,
    clipboard::selection::SelectionController,
    core::{
        capture_runtime::CaptureRuntime,
        logging::{LogLevel, cf_session},
    },
    display::display_manager::DisplayManager,
};
use lawn_toolkit::{
    base::{
        dbus::Connection,
        event_loop::EventLoop,
        file,
        i18n::tr,
        thread_pool::{Job, ThreadPool},
    },
    ui::bitmap::Bitmap,
};
use rustix::fs::{self, AtFlags, Mode, OFlags};
use std::{
    cell::{Cell, RefCell},
    fs::File,
    io::{self, Write},
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    rc::{Rc, Weak},
    sync::OnceLock,
};

/// Both the native owner and the synthetic native-renderer fixture supply
/// the same actual capture runtime and real SelectionController.
pub struct NativeScreenshotDependencies {
    pub capture: Rc<CaptureRuntime>,
    pub event_loop: Rc<EventLoop>,
    pub outputs: Rc<dyn Fn() -> Vec<Output>>,
    pub selection: Rc<SelectionController>,
    pub settings_path: PathBuf,
    pub notifier: Rc<CaptureNotifier>,
}
pub struct NativeScreenshotRuntime {
    capture: Rc<CaptureRuntime>,
    event_loop: Rc<EventLoop>,
    outputs: Rc<dyn Fn() -> Vec<Output>>,
    settings: Rc<CaptureSettings>,
    model: ScreenCapture,
    clipboard: CaptureClipboard,
    notifier: Rc<CaptureNotifier>,
    screenshot: Rc<ScreenshotOwner>,
    service: RefCell<Option<Rc<ScreenshotService>>>,
    job: RefCell<Option<Job>>,
    active: Rc<Cell<bool>>,
    stopped: Cell<bool>,
    busy: Cell<bool>,
    this: Weak<Self>,
}
struct Host(Weak<NativeScreenshotRuntime>);
impl ScreenshotShellHost for Host {
    fn supports_action(&self, action: ScreenshotAction) -> bool {
        action == ScreenshotAction::FullScreen
    }
    fn recording(&self) -> bool {
        false
    }
    fn take_screenshot(&self, to_clipboard: bool) {
        if let Some(owner) = self.0.upgrade() {
            owner.full_screen(to_clipboard);
        }
    }
    fn take_partial_screenshot(&self, _: bool) {}
    fn start_capture_mode(&self) {}
    fn stop_recording(&self) {}
    fn announce_taken(&self, image: &Bitmap<'_>) -> bool {
        let Some(owner) = self
            .0
            .upgrade()
            .filter(|owner| owner.allowed() && !image.is_null())
        else {
            return false;
        };
        owner.notifier.play_shutter();
        owner.notifier.notify_taken_without_preview();
        true
    }
    fn release_freed_memory_soon(&self) {
        // Worker-owned Bitmaps and encoded bytes drop at the delivery boundary.
        // No additional allocator-specific shell release hook exists in Lawn.
    }
}
impl NativeScreenshotRuntime {
    pub fn new(d: NativeScreenshotDependencies) -> Rc<Self> {
        let active = Rc::new(Cell::new(false));
        let allowed: Rc<dyn Fn() -> bool> = Rc::new({
            let active = active.clone();
            let capture = Rc::downgrade(&d.capture);
            move || active.get() && capture.upgrade().is_some_and(|c| c.allowed())
        });
        let epoch: Rc<dyn Fn() -> u64> = Rc::new({
            let capture = Rc::downgrade(&d.capture);
            move || {
                capture
                    .upgrade()
                    .map_or(u64::MAX, |c| c.manager.capture_epoch())
            }
        });
        let settings = CaptureSettings::new(&d.event_loop, d.settings_path);
        let model = ScreenCapture::new(settings.clone(), allowed.clone(), epoch.clone());
        let clipboard = CaptureClipboard::new(&d.event_loop, &d.selection, allowed, epoch);
        Rc::new_cyclic(|weak| {
            let screenshot = ScreenshotOwner::new(
                d.capture.clone(),
                &d.event_loop,
                d.outputs.clone(),
                Rc::new(Host(weak.clone())),
            );
            Self {
                capture: d.capture,
                event_loop: d.event_loop,
                outputs: d.outputs,
                settings,
                model,
                clipboard,
                notifier: d.notifier,
                screenshot,
                service: Default::default(),
                job: Default::default(),
                active,
                stopped: Cell::new(false),
                busy: Cell::new(false),
                this: weak.clone(),
            }
        })
    }
    pub fn from_display(
        capture: Rc<CaptureRuntime>,
        event_loop: &Rc<EventLoop>,
        display: &Rc<DisplayManager>,
        selection: &Rc<SelectionController>,
        settings_path: PathBuf,
        bus: Option<Connection>,
    ) -> Rc<Self> {
        let display = Rc::downgrade(display);
        Self::new(NativeScreenshotDependencies {
            capture,
            event_loop: event_loop.clone(),
            outputs: Rc::new(move || {
                display
                    .upgrade()
                    .map_or_else(Vec::new, |d| display_outputs(&d))
            }),
            selection: selection.clone(),
            settings_path,
            notifier: CaptureNotifier::new(event_loop, bus),
        })
    }
    /// Call after the native output configuration and listener are established.
    /// Only our own exact unique bus identity has authority. A well-known name,
    /// same UID, CLI executable path or a Notifier identity is not user consent.
    /// An ordinary captureOutput request is denied until a real native visible
    /// one-shot consent presenter is integrated.
    pub fn start(&self, bus: Option<Connection>) -> bool {
        if self.stopped.get() {
            return false;
        }
        self.active.set(true);
        if self.service.borrow().is_some() {
            return true;
        }
        let Some(bus) = bus else {
            return true;
        };
        let own = bus.unique_name().to_owned();
        if !own.starts_with(':') {
            return false;
        }
        let active = self.active.clone();
        let service = self
            .screenshot
            .service(bus, Rc::new(move |sender| active.get() && sender == own));
        if !service.register() {
            return false;
        }
        self.service.replace(Some(service));
        true
    }
    pub fn settings_ready(&self) -> bool {
        self.settings.ready()
    }
    pub fn busy(&self) -> bool {
        self.busy.get()
    }
    fn allowed(&self) -> bool {
        self.active.get() && self.capture.allowed()
    }
    pub fn shortcut(&self, action: Action) {
        if !self.allowed() {
            return;
        }
        match action {
            Action::TakeScreenshot => self.full_screen(false),
            Action::TakeScreenshotToClipboard => self.full_screen(true),
            Action::StartCaptureMode => {
                self.failed("Interactive capture toolbar is unavailable.");
            }
            Action::TakePartialScreenshot | Action::TakePartialScreenshotToClipboard => {
                self.failed("Interactive region selection is unavailable.");
            }
            Action::StopScreenRecording => {}
            _ => {}
        }
    }
    fn matches(&self, intent: &Intent, outputs: &[Output]) -> bool {
        self.model.allows_intent(intent) && (self.outputs)() == outputs
    }
    fn full_screen(&self, to_clipboard: bool) {
        if !self.allowed() || self.busy.get() {
            return;
        }
        if !self.settings.ready() {
            self.failed("Screenshot settings are not ready.");
            return;
        }
        let outputs = (self.outputs)();
        if outputs.is_empty() {
            self.failed("The screen could not be captured.");
            return;
        }
        // Snapshot the exact user action and epoch before posting a local turn.
        // The accelerator may still own the mutable surface hierarchy.
        let Some(intent) = self.model.take_screenshot(&outputs, to_clipboard) else {
            return;
        };
        let values = self.settings.values();
        let copy = intent.to_clipboard || values.image_destination == CLIPBOARD;
        let folder = values.folder(false);
        self.busy.set(true);
        let weak = self.this.clone();
        self.event_loop.post(move |_| {
            let Some(this) = weak.upgrade() else { return };
            if !this.matches(&intent, &outputs) {
                this.busy.set(false);
                return;
            }
            let weak = this.this.clone();
            this.screenshot.grab_full_outputs(
                outputs.clone(),
                intent.cursor,
                intent.capture_epoch,
                move |images| {
                    let Some(this) = weak.upgrade() else { return };
                    if !this.matches(&intent, &outputs) {
                        this.busy.set(false);
                        return;
                    }
                    let Some(images) = images else {
                        this.busy.set(false);
                        this.failed("The screen could not be captured.");
                        return;
                    };
                    this.prepare_delivery(intent, outputs, images, copy, folder);
                },
            );
        });
    }
    fn prepare_delivery(
        &self,
        intent: Intent,
        outputs: Vec<Output>,
        images: Vec<Bitmap<'static>>,
        copy: bool,
        folder: PathBuf,
    ) {
        let geometries = outputs
            .iter()
            .map(|output| output.bounds)
            .collect::<Vec<_>>();
        let weak = self.this.clone();
        let stem = format!("Screenshot {}", timestamp(&current_timestamp()));
        static WORKERS: OnceLock<ThreadPool> = OnceLock::new();
        self.job
            .replace(Some(WORKERS.get_or_init(|| ThreadPool::new(1)).run(
                &self.event_loop,
                move || {
                    if copy {
                        Delivery::Clipboard(if images.len() == 1 {
                            images.into_iter().next().unwrap_or_default()
                        } else {
                            combine(&images, &geometries)
                        })
                    } else {
                        Delivery::Files(PreparedFiles::prepare(folder, stem, images))
                    }
                },
                move |delivery| {
                    let Some(this) = weak.upgrade() else { return };
                    this.job.take();
                    this.busy.set(false);
                    // This is the single user-visible publication boundary. Pixel
                    // work ran on a worker; a revoked intent cannot save or offer
                    // anything, even after the session unlocks again.
                    if !this.matches(&intent, &outputs) {
                        return;
                    }
                    match delivery {
                        Delivery::Clipboard(image) => {
                            if this.clipboard.set_image(image) && this.matches(&intent, &outputs) {
                                this.notifier.play_shutter();
                                this.notifier.notify_copied_without_preview();
                            } else if this.allowed() {
                                this.failed("The screenshot could not be copied.");
                            }
                        }
                        Delivery::Files(prepared) => {
                            if let Ok(prepared) = prepared {
                                let published = prepared.publish();
                                if !published.saved.is_empty() {
                                    this.notifier.play_shutter();
                                    // The public notification service has
                                    // no screenshot authority, even to a
                                    // saved file locator or launch action.
                                    this.notifier.notify_saved_without_preview_or_actions();
                                }
                                if !published.complete {
                                    this.failed("The screenshot could not be saved.");
                                }
                            } else {
                                this.failed("The screenshot could not be saved.");
                            }
                        }
                    }
                },
            )));
    }
    fn failed(&self, reason: &str) {
        if self.allowed() {
            cf_session().log(LogLevel::Warning, |log| {
                log.append(reason);
            });
            self.notifier
                .notify_failed(&tr("Screenshot Failed"), &tr(reason));
        }
    }
    pub fn shutdown(&self) {
        self.stopped.set(true);
        self.active.set(false);
        self.busy.set(false);
        self.job.take();
        self.service.take();
        self.model.cancel();
    }
}
impl Drop for NativeScreenshotRuntime {
    fn drop(&mut self) {
        self.shutdown();
    }
}
enum Delivery {
    Clipboard(Bitmap<'static>),
    Files(io::Result<PreparedFiles>),
}

/// Stage actual encoded PNGs in anonymous inodes on a worker. Nothing is
/// named or readable by an ordinary directory observer before the owner loop
/// re-checks its intent. On filesystems without O_TMPFILE retain PNG bytes in
/// memory and publish a private temporary file, without overwriting any path.
enum StagedPng {
    Anonymous(File),
    Memory(Vec<u8>),
}
struct Published {
    saved: Vec<PathBuf>,
    complete: bool,
}
struct PreparedFiles {
    folder: PathBuf,
    directory: File,
    stem: String,
    images: Vec<StagedPng>,
}
impl PreparedFiles {
    fn prepare(folder: PathBuf, stem: String, images: Vec<Bitmap<'static>>) -> io::Result<Self> {
        if folder.as_os_str().is_empty() || images.is_empty() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        std::fs::create_dir_all(&folder)?;
        let directory = File::from(fs::open(
            &folder,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )?);
        let mut staged = Vec::with_capacity(images.len());
        for image in images {
            let png = image
                .encode_png()
                .filter(|png| !png.is_empty())
                .ok_or(io::ErrorKind::InvalidData)?;
            let inode = fs::openat(
                &directory,
                ".",
                OFlags::TMPFILE | OFlags::RDWR | OFlags::CLOEXEC,
                Mode::RUSR | Mode::WUSR,
            );
            if let Ok(inode) = inode {
                let mut inode = File::from(inode);
                inode.write_all(&png)?;
                inode.sync_data()?;
                staged.push(StagedPng::Anonymous(inode));
            } else {
                staged.push(StagedPng::Memory(png));
            }
        }
        Ok(Self {
            folder,
            directory,
            stem,
            images: staged,
        })
    }
    fn publish(self) -> Published {
        let mut saved = Vec::with_capacity(self.images.len());
        let mut index = 1u64;
        for png in self.images {
            // A source timestamp collision or a planted symlink must never
            // overwrite another file. linkat and persist_noclobber enforce it.
            match publish_png(&self.directory, &self.folder, &self.stem, &mut index, png) {
                Ok(path) => saved.push(path),
                Err(_) => {
                    return Published {
                        saved,
                        complete: false,
                    };
                }
            }
        }
        Published {
            saved,
            complete: true,
        }
    }
}
fn publish_png(
    directory: &File,
    folder: &Path,
    stem: &str,
    index: &mut u64,
    png: StagedPng,
) -> io::Result<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let original = directory.metadata()?;
    let now = std::fs::metadata(folder)?;
    if original.ino() != now.ino() || original.dev() != now.dev() {
        return Err(io::ErrorKind::NotFound.into());
    }
    // Memory fallback is only written on the authorized owner-loop turn.
    // NamedTempFile's no-replace operation also avoids following destination
    // symlinks. Keep it private (0600) rather than inheriting the global umask.
    let pinned_folder = PathBuf::from(format!("/proc/self/fd/{}", directory.as_raw_fd()));
    let mut temporary = match &png {
        StagedPng::Memory(bytes) => {
            let mut file = file::temporary_file(&pinned_folder, ".screenshot-")?;
            file.write_all(bytes)?;
            file.as_file().sync_data()?;
            Some(file)
        }
        StagedPng::Anonymous(_) => None,
    };
    for _ in 0..10000 {
        let name = if *index == 1 {
            format!("{stem}.png")
        } else {
            format!("{stem} ({index}).png")
        };
        *index = index.checked_add(1).ok_or(io::ErrorKind::AlreadyExists)?;
        let path = folder.join(&name);
        let result = match &png {
            StagedPng::Anonymous(inode) => fs::linkat(
                fs::CWD,
                format!("/proc/self/fd/{}", inode.as_raw_fd()),
                directory,
                name,
                AtFlags::SYMLINK_FOLLOW,
            )
            .map_err(io::Error::from),
            StagedPng::Memory(_) => {
                let file = temporary.take().ok_or(io::ErrorKind::NotFound)?;
                match file.persist_noclobber(pinned_folder.join(&name)) {
                    Ok(_) => Ok(()),
                    Err(error) => {
                        temporary = Some(error.file);
                        Err(error.error)
                    }
                }
            }
        };
        match result {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use lawn_toolkit::ui::bitmap::Format;

    #[test]
    fn source_file_names_hold_existing_files_and_only_publish_after_staging() {
        let temp = file::temporary_directory(&std::env::temp_dir(), "lawn-screenshot-").unwrap();
        let folder = temp.path().to_owned();
        let stem = "Screenshot 2026-12-26 at 10.11.12";
        let first = folder.join(format!("{stem}.png"));
        std::fs::write(&first, b"existing").unwrap();
        let mut image = Bitmap::new(4, 4, Format::Argb32Premultiplied);
        image.fill(0xff112233);
        let staged = PreparedFiles::prepare(
            folder.clone(),
            stem.into(),
            vec![image.clone(), image.clone()],
        )
        .unwrap();
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
        // Abort before publication. No staged pixels acquired a visible name.
        drop(staged);
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
        let saved = PreparedFiles::prepare(folder.clone(), stem.into(), vec![image.clone(), image])
            .unwrap()
            .publish();
        assert!(saved.complete);
        assert_eq!(
            saved.saved,
            [
                folder.join(format!("{stem} (2).png")),
                folder.join(format!("{stem} (3).png"))
            ]
        );
        assert_eq!(std::fs::read(&first).unwrap(), b"existing");
        for path in saved.saved {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                Bitmap::decode(&std::fs::read(&path).unwrap()).pixel(2, 2),
                0xff112233
            );
            assert_eq!(
                std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }
}
