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

**Remaining integration:** complete notification-card composition (including icons, thumbnails, banners and controls), the ClearButton/GroupHeader/Pill widget tree, and full source view-to-window binding (`NotificationUi`, embedded `setContentView`, popup grab, actual frame callbacks and visuals). No substitute stand-alone UI or guessed text metrics are used. Host code must supply the real measured dimensions, final layout presentation/visibility, and native frame registry. Actual desktop and appearance have not been verified.

Build with the pinned Toolkit `native-locale` feature and installed ICU4C development files (`libicu-dev` on Debian). Unit/integration tests use synthetic apps, private temp files, in-process authenticated D-Bus peers and controlled native process resolution. No real notification bus, installed applications, or user's notification history is read.

**Native centre-card text (optional `gpui-content`).** A GPUI content owner calls
`centre_card_content::init_content` on its App and retains one `CentreCardText`
per existing Centre row. Its `element_for_row` uses five real pinned Toolkit
Labels and the native GPUI text system to measure/paint the title, timestamp,
subtitle, markup body and stack-count text. The returned layout reserves the
source icon and thumbnail slots; the host supplies the thumbnail's failed
status. The measured height goes back into the row's existing deferred layout.
Compact bodies are clipped to four actual Toolkit line heights even with explicit
paragraph breaks (expanded limit: 1000). Before shaping, the optional native
presenter bounds each title/application-name preview to 4 KiB, body markup
to 64 KiB, styled payload (including every copied link) to 128 KiB and at
most 2048 spans. Explicit paragraph breaks are also limited to the current
line budget before shaping. Truncated previews end with an unlinked ellipsis;
a destination larger than 4 KiB is inert, never converted to a partial URI.
All cuts are at UTF-8 boundaries, and the original notification and history
remain unchanged. Body links use the last native prepaint inside those bounds.
The markup entity search examines only the source's allowed eleven-byte
window, including the opening ampersand, even when no semicolon occurs. The timestamp baseline uses the
actual unwrapped GPUI glyph line before either label paints. This is not a
standalone notification presenter: icons, thumbnails, close controls, stack
visuals and owning embedded Platform are separate. No extra Panel or Dock starts.
The native layout fixture uses the actual Centre history row in an isolated GPUI
TestApp, not physical GPU or desktop evidence:

```sh
cargo test --locked --features gpui-content-test --test shell_notifications \
  actual_gpui_centre_text_uses_row_layout_link_and_thumbnail_lifetime -- --exact
```
