# Shell notifications

Reference: Cutefish compositor commit `e6f5c43e3d4bf772a574af28801e6d5046f64766`.

The service and its file-backed data plane use the original freedesktop and Cutefish D-Bus names (not Lawn-specific aliases). The D-Bus server publishes each object before taking its bus name with DoNotQueue. Notifications receive session IDs immediately, and asynchronous sender/image resolution completes in request order. Application mode, urgency, Do Not Disturb, same-id replacement, repeated copies, close reasons, action signals, and history behavior follow the source. The server's pending records and sender desktop entries use owned/weak Rust handles rather than keeping raw pointers across work.

- `notification.rs`, `notification_settings.rs`, `notification_images.rs`, `notification_models.rs`, `notification_server.rs`, `notifications.rs`: service, settings, raw image hints, history and banner models.
- `notification_motion.rs`: source easing and Tween restart behavior on Toolkit's own FrameClients clock.
- `notification_popups.rs`: model-driven popup state, 60% stack placement, hover-paused timeout, replacements, source click behavior; receives actual measured card heights and host FrameClients registry.
- `notification_centre.rs`: source row/group state and target layout, placement in resting work area, suppress banners, expanded groups, viewport animation eligibility using host presentation, delayed dismissal/commit, close reset.
- `notification_native.rs`: source top-level Notification role, NoFocus, exact native surface input region, rounded body shape and compositor background blur items/material (including separately blurred close control). Host supplies its actual frame and measured close geometry.
- `notification_card.rs`: source notification body markup into native Toolkit Label spans. This is not HTML execution or a new shaping renderer.
- `notification_controls.rs`: source contrast, glass material and arming logic of the clear control.

**Remaining integration:** production notification card widget layout/painting, the ClearButton/GroupHeader/Pill widget tree, card measurement and full source view-to-window binding (`NotificationUi`, embedded `setContentView`, popup grab, actual frame callbacks and visuals). No substitute stand-alone UI or guessed text metrics are used. Host code must supply the real measured dimensions, final layout presentation/visibility, and native frame registry. Actual desktop and appearance have not been verified.

Build with the pinned Toolkit `native-locale` feature and installed ICU4C development files (`libicu-dev` on Debian). Unit/integration tests use synthetic apps, private temp files, in-process authenticated D-Bus peers and controlled native process resolution. No real notification bus, installed applications, or user's notification history is read.
