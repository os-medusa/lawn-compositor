//
// Modelled on chromium/src/ash/wm/wm_event.h (revision
// 7acd40ddefff49c9d36144999aafdbb674dbd07a).
use lawn_toolkit::base::geometry::Rect;
/// Original WM event variants. SetBounds carries its requested bounds as a
/// typed enum payload rather than an unsafe subclass downcast.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WmEvent {
    Normal,
    Maximize,
    Minimize,
    Fullscreen,
    SnapPrimary,
    SnapSecondary,
    Restore,
    SetBounds(Rect),
    ToggleMaximize,
    ToggleFullscreen,
    WorkAreaChanged,
}
