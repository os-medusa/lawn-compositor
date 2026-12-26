// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
// Cutefish accelerator_delegate.{h,cpp}.
use super::{accelerator::Accelerator, actions::Action};
use lawn_toolkit::base::dbus::Connection;
use std::rc::Rc;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DelegateCall {
    pub service: &'static str,
    pub path: &'static str,
    pub method: &'static str,
    pub flag: Option<bool>,
}
impl DelegateCall {
    pub fn for_action(action: Action) -> Option<Self> {
        use Action::*;
        let (service, path, method, flag) = match action {
            ToggleAppList => ("org.cutefish.Launchpad", "/Launchpad", "toggle", None),
            TakeScreenshot | TakeScreenshotToClipboard => (
                "org.cutefish.Screenshot",
                "/Screenshot",
                "takeScreenshot",
                Some(action == TakeScreenshotToClipboard),
            ),
            TakePartialScreenshot | TakePartialScreenshotToClipboard => (
                "org.cutefish.Screenshot",
                "/Screenshot",
                "takePartialScreenshot",
                Some(action == TakePartialScreenshotToClipboard),
            ),
            StartCaptureMode | StopScreenRecording => (
                "org.cutefish.Screenshot",
                "/Screenshot",
                if action == StartCaptureMode {
                    "startCaptureMode"
                } else {
                    "stopRecording"
                },
                None,
            ),
            ToggleClipboardHistory => (
                "org.cutefish.ClipboardHistory",
                "/ClipboardHistory",
                "toggle",
                None,
            ),
            MediaPlayPause | MediaPause | MediaPrevious | MediaNext | MediaStop => (
                "org.cutefish.MenuBar",
                "/MenuBar",
                match action {
                    MediaPlayPause => "mediaPlayPause",
                    MediaPause => "mediaPause",
                    MediaPrevious => "mediaPrevious",
                    MediaNext => "mediaNext",
                    _ => "mediaStop",
                },
                None,
            ),
            VolumeDown
            | VolumeUp
            | VolumeMuteToggle
            | MicrophoneMuteToggle
            | BrightnessDown
            | BrightnessUp
            | KeyboardBrightnessDown
            | KeyboardBrightnessUp => (
                "org.cutefish.Osd",
                "/Osd",
                match action {
                    VolumeDown => "volumeDown",
                    VolumeUp => "volumeUp",
                    VolumeMuteToggle => "toggleMute",
                    MicrophoneMuteToggle => "toggleMicrophoneMute",
                    BrightnessDown => "brightnessDown",
                    BrightnessUp => "brightnessUp",
                    KeyboardBrightnessDown => "keyboardBrightnessDown",
                    _ => "keyboardBrightnessUp",
                },
                None,
            ),
            _ => return None,
        };
        Some(Self {
            service,
            path,
            method,
            flag,
        })
    }
    /// Identical one-way method dispatch on an explicitly supplied connection.
    pub async fn send(self, bus: &Connection) -> Result<(), lawn_toolkit::base::dbus::Error> {
        let p = bus.proxy(self.service, self.path, self.service);
        match self.flag {
            Some(b) => p.send(self.method, &(b,)).await,
            None => p.send(self.method, &()).await,
        }
    }
}
pub trait AcceleratorDelegate {
    fn invoke(&self, action: Action);
    /// Called by the accelerator controller for a real keyboard event, not
    /// by its public perform-without-key entry point.
    fn invoke_key(&self, action: Action, _key: Accelerator) {
        self.invoke(action);
    }
    fn run_command(&self, command: &str);
}
pub struct DBusAcceleratorDelegate {
    bus: Rc<dyn Fn() -> Option<Connection>>,
    pub launchpad_toggle: Option<Rc<dyn Fn()>>,
    pub launch_command: Option<Rc<dyn Fn(Vec<String>)>>,
}
impl Default for DBusAcceleratorDelegate {
    fn default() -> Self {
        Self::with_connection(|| Connection::session().ok())
    }
}
impl DBusAcceleratorDelegate {
    pub fn with_connection(bus: impl Fn() -> Option<Connection> + 'static) -> Self {
        Self {
            bus: Rc::new(bus),
            launchpad_toggle: None,
            launch_command: None,
        }
    }
}
impl AcceleratorDelegate for DBusAcceleratorDelegate {
    fn invoke(&self, action: Action) {
        if action == Action::ToggleAppList
            && let Some(toggle) = &self.launchpad_toggle
        {
            toggle();
            return;
        }
        if let Some(call) = DelegateCall::for_action(action)
            && let Some(bus) = (self.bus)()
        {
            let _ = async_io::block_on(call.send(&bus));
        }
    }
    fn run_command(&self, command: &str) {
        if let Some(launch) = &self.launch_command {
            launch(vec!["/bin/sh".into(), "-c".into(), command.into()]);
        }
    }
}
