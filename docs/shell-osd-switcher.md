# OSD and switcher

Original source: Cutefish compositor e6f5c43e3d4bf772a574af28801e6d5046f64766.

## OSD

- src/shell/osd/osd_levels.rs exposes the original async reported-value service interface. Implementations must provide real backend state. Cutefish Framework's audio Backend/AudioModel and menubar Brightness/KeyboardBrightness platform owners are not in the base checkout; no substitute command/backend or real device operation was introduced.
- osd.rs implements original org.cutefish.Osd at /Osd, pending reports, volume/mute/microphone/brightness/layout/keyboard brightness, bar anchoring and level-item suppression, hold, settle/hide, source application/presence state.
- level_track.rs implements source metrics and native Toolkit Animation/FrameClients glides.
- native.rs binds the role and input/shadow/blur/material to actual ShellWindowSurface and original renderer, using host-provided measured module/knob geometry. The production Toolkit content tree and actual volume/screen/keyboard adapter are not supplied by these tests. No manually painted substitute GUI.

## Switcher

The existing src/wm/window_cycle_controller.rs remains the switching policy, activation and keyboard/pointer event filter owner. The port adds only its view adapter.

- src/switcher/application_info.rs uses the source's small desktop-entry parser, precedence, localized name, case/Class fallback, bounded Toolkit LRU, directory timestamp invalidation and cached misses. Client-provided application IDs may not escape the configured application directories. Bundle metadata and window-supplied icon overrides are applied per-window.
- switcher_view.rs contains exact source row layout, icon size, logical pixel-grid snapping (scale denominator), label constrained to panel, selection bounds/radius and pointer hit logic. Empty/tiny output cell arithmetic remains defined. The switcher's source is a scene overlay rather than another WM application role.
- Reuses actual WindowCycleView, EmbeddedWindow metadata, Scene Node, ShadowNode, renderer backdrop shader/material, texture mapping and window outline. Host supplies existing Toolkit IconImage/Label content, warm/preload operations and actual PanelTexture producer. The base Toolkit's headless embedded metadata API does not create the production retained widget tree; those host calls intentionally do not invent painting or fake icon pixels.

Verification: synthetic private application entries/settings, in-process Wayland-independent window manager fixture, native anonymous D-Bus peer for OSD and actual Mesa EGL surfaceless renderer for switcher. The EGL fixture provides a transparent texture with an opaque marker to verify the source panel and selection glass paint order, exact preserved marker, selection relocation and hidden backdrop. This verifies compositing of real native texture and shader pixels; it does not prove GPUI/Toolkit actual icon/text frame production, visual parity of full desktop, or live hardware.
