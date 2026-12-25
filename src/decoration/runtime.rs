// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license in LICENSE.
// Source CompositorShell constructor, onThemeChanged and destruction.
// Keep the real owners alive outside core until its native/session startup
// integrates the remaining shell components.
use super::{
    decoration::DecorationProvider,
    decoration_theme::{Theme, ThemeObserver},
    shadow_node::ShadowProvider,
    theme_preferences::ThemePreferences,
};
use crate::{
    scene::node::NodeRef,
    wm::{
        shadow_controller::ShadowController, window::WindowHost, window_frame::FrameProvider,
        window_manager::WindowManager, wm_shadow_controller_delegate::WmShadowControllerDelegate,
    },
};
use lawn_toolkit::base::{dbus::Connection, event_loop::EventLoop};
use std::{
    path::PathBuf,
    rc::{Rc, Weak},
};
pub struct DecorationRuntime {
    pub theme: Rc<Theme>,
    pub preferences: Rc<ThemePreferences>,
    pub shadows: Rc<ShadowController>,
    frame: Rc<dyn FrameProvider>,
    manager: Weak<WindowManager>,
    root: NodeRef,
}
impl DecorationRuntime {
    /// Call before host windows are created, and while the tree is idle.
    /// Preferences load before providers, just as in the original constructor.
    pub fn new(manager: &Rc<WindowManager>, root: NodeRef, ev: &Rc<EventLoop>) -> Rc<Self> {
        let theme = Rc::new(Theme::default());
        let prefs = ThemePreferences::new(&theme, ev);
        Self::attach(manager, root, theme, prefs)
    }
    pub fn with_settings(
        manager: &Rc<WindowManager>,
        root: NodeRef,
        ev: &Rc<EventLoop>,
        path: PathBuf,
        bus: Option<Connection>,
        sender: &str,
    ) -> Rc<Self> {
        let theme = Rc::new(Theme::default());
        let prefs = ThemePreferences::with_settings(&theme, ev, path, bus, sender);
        Self::attach(manager, root, theme, prefs)
    }
    /// The caller may supply the theme already used by the rest of the shell.
    /// Keep the returned owner until shell destruction. This does not open a
    /// second connection or create another WM/renderer.
    pub fn attach(
        manager: &Rc<WindowManager>,
        root: NodeRef,
        theme: Rc<Theme>,
        preferences: Rc<ThemePreferences>,
    ) -> Rc<Self> {
        let tree = manager.surface_dispatcher();
        let frame: Rc<dyn FrameProvider> = DecorationProvider::new(&theme, manager, tree.clone());
        manager.set_frame_provider(Some(frame.clone()));
        let shadows = ShadowController::new(
            manager,
            Some(ShadowProvider::new(&theme)),
            Some(Rc::new(WmShadowControllerDelegate)),
        );
        let owner = Rc::new(Self {
            theme,
            preferences,
            shadows,
            frame,
            manager: Rc::downgrade(manager),
            root,
        });
        let observer: Rc<dyn ThemeObserver> = owner.clone();
        owner.theme.add_observer(&observer);
        owner.on_theme_changed();
        owner
    }
    pub fn release_render_resources(&self) {
        self.theme.clear_textures();
    }
}
impl ThemeObserver for DecorationRuntime {
    fn on_theme_changed(&self) {
        if let Some(m) = self.manager.upgrade() {
            let style = self.theme.visual_style();
            let tree = m.surface_dispatcher();
            if tree.try_read(|t| m.set_visual_style(t, style)).is_err() {
                let weak = Rc::downgrade(&m);
                tree.mutate_when_idle(move |t| {
                    if let Some(m) = weak.upgrade() {
                        m.set_visual_style(t, style);
                    }
                });
            }
        }
        // Decoration and shadow silhouettes are shaped at paint time.
        self.root.with(|n| n.notify_changed());
    }
}
impl Drop for DecorationRuntime {
    fn drop(&mut self) {
        if let Some(m) = self.manager.upgrade() {
            if m.frame_provider()
                .is_some_and(|f| Rc::ptr_eq(&f, &self.frame))
            {
                m.set_frame_provider(None);
            }
        }
        self.release_render_resources();
    }
}
