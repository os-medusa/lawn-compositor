// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
// accelerator_delegate.cpp: verify the actual outbound messages on a closed in-process channel.
use futures_lite::StreamExt;
use lawn_compositor::accelerators::{actions::Action::*, delegate::DelegateCall};
use lawn_toolkit::base::dbus::Connection;
use std::time::Duration;
#[test]
fn delegate_sends_original_no_reply_message_path_member_and_body() {
    async_io::block_on(async {
        use zbus::{
            Guid, MessageStream,
            connection::{Builder, socket::Channel},
            message::Flags,
        };
        let (a, b) = Channel::pair();
        let guid = Guid::generate();
        let s = Builder::authenticated_socket(a, guid.clone())
            .unwrap()
            .p2p()
            .unique_name(":1.10")
            .unwrap()
            .build()
            .await
            .unwrap();
        let peer = Builder::authenticated_socket(b, guid)
            .unwrap()
            .p2p()
            .unique_name(":1.11")
            .unwrap()
            .build()
            .await
            .unwrap();
        let conn = Connection::from_native(s);
        let mut rx = MessageStream::from(&peer);
        for (a, service, path, method, flag) in [
            (
                ToggleAppList,
                "org.cutefish.Launchpad",
                "/Launchpad",
                "toggle",
                None,
            ),
            (
                TakeScreenshot,
                "org.cutefish.Screenshot",
                "/Screenshot",
                "takeScreenshot",
                Some(false),
            ),
            (
                TakeScreenshotToClipboard,
                "org.cutefish.Screenshot",
                "/Screenshot",
                "takeScreenshot",
                Some(true),
            ),
            (
                TakePartialScreenshot,
                "org.cutefish.Screenshot",
                "/Screenshot",
                "takePartialScreenshot",
                Some(false),
            ),
            (
                TakePartialScreenshotToClipboard,
                "org.cutefish.Screenshot",
                "/Screenshot",
                "takePartialScreenshot",
                Some(true),
            ),
            (
                StartCaptureMode,
                "org.cutefish.Screenshot",
                "/Screenshot",
                "startCaptureMode",
                None,
            ),
            (
                StopScreenRecording,
                "org.cutefish.Screenshot",
                "/Screenshot",
                "stopRecording",
                None,
            ),
            (
                ToggleClipboardHistory,
                "org.cutefish.ClipboardHistory",
                "/ClipboardHistory",
                "toggle",
                None,
            ),
            (
                MediaPlayPause,
                "org.cutefish.MenuBar",
                "/MenuBar",
                "mediaPlayPause",
                None,
            ),
            (
                MediaPause,
                "org.cutefish.MenuBar",
                "/MenuBar",
                "mediaPause",
                None,
            ),
            (
                MediaPrevious,
                "org.cutefish.MenuBar",
                "/MenuBar",
                "mediaPrevious",
                None,
            ),
            (
                MediaNext,
                "org.cutefish.MenuBar",
                "/MenuBar",
                "mediaNext",
                None,
            ),
            (
                MediaStop,
                "org.cutefish.MenuBar",
                "/MenuBar",
                "mediaStop",
                None,
            ),
            (
                VolumeMuteToggle,
                "org.cutefish.Osd",
                "/Osd",
                "toggleMute",
                None,
            ),
            (VolumeUp, "org.cutefish.Osd", "/Osd", "volumeUp", None),
            (VolumeDown, "org.cutefish.Osd", "/Osd", "volumeDown", None),
            (
                MicrophoneMuteToggle,
                "org.cutefish.Osd",
                "/Osd",
                "toggleMicrophoneMute",
                None,
            ),
            (
                BrightnessDown,
                "org.cutefish.Osd",
                "/Osd",
                "brightnessDown",
                None,
            ),
            (
                BrightnessUp,
                "org.cutefish.Osd",
                "/Osd",
                "brightnessUp",
                None,
            ),
            (
                KeyboardBrightnessDown,
                "org.cutefish.Osd",
                "/Osd",
                "keyboardBrightnessDown",
                None,
            ),
            (
                KeyboardBrightnessUp,
                "org.cutefish.Osd",
                "/Osd",
                "keyboardBrightnessUp",
                None,
            ),
        ] {
            let call = DelegateCall::for_action(a).unwrap();
            call.send(&conn).await.unwrap();
            let msg =
                futures_lite::future::or(async { rx.next().await.unwrap().unwrap() }, async {
                    async_io::Timer::after(Duration::from_secs(2)).await;
                    panic!("no one-way message for {a:?}")
                })
                .await;
            let h = msg.header();
            assert_eq!(h.destination().unwrap().as_str(), service);
            assert_eq!(h.interface().unwrap().as_str(), service);
            assert_eq!(h.path().unwrap().as_str(), path);
            assert_eq!(h.member().unwrap().as_str(), method);
            assert!(
                msg.primary_header()
                    .flags()
                    .contains(Flags::NoReplyExpected)
            );
            if let Some(b) = flag {
                assert_eq!(msg.body().deserialize::<bool>().unwrap(), b);
            } else {
                assert!(msg.body().is_empty());
            }
        }
    });
}
