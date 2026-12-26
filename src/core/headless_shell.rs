// Copyright 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! Explicit virtual backend on top of the common session runtime.
use super::{
    compositor_shell::{HeadlessDependencies, HeadlessInitialization, init_headless},
    session_runtime::SessionRuntime,
};
use std::{io, ops::Deref};

/// The previous headless entry point is kept for library clients and tests.
pub use super::session_runtime::RuntimeDependencies as HeadlessShellDependencies;

/// Explicit no-DRM backend. The public common runtime remains accessible via
/// Deref, so existing callers cannot accidentally create another WM or seat.
pub struct HeadlessShell {
    pub headless: HeadlessInitialization,
    pub common: SessionRuntime,
}
impl Deref for HeadlessShell {
    type Target = SessionRuntime;
    fn deref(&self) -> &Self::Target {
        &self.common
    }
}
impl HeadlessShell {
    pub fn new(d: HeadlessShellDependencies<'_>) -> io::Result<Self> {
        d.options.validate_renderer()?;
        if !d.options.no_drm {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "headless backend requires --no-drm",
            ));
        }
        let common = SessionRuntime::new(d.clone())?;
        let headless = init_headless(
            HeadlessDependencies {
                event_loop: d.event_loop,
                scene: &common.scene,
                compositor: &common.compositor,
                window_manager: &common.windows,
                input_manager: &common.input,
                cursor: &common.cursor,
                session: &common.session,
                server: &common.wayland.server,
                display_manager: &common.display,
                input_method: Some(&common.wayland.restricted.input_method),
            },
            d.options.headless_outputs,
            d.instance,
            d.persistent_keys,
        )?;
        #[cfg(feature = "vulkan")]
        if d.options.renderer == super::compositor_options::RendererBackend::Vulkan {
            let renderer = crate::backend::headless::vulkan_headless::VulkanHeadless::new(
                common.compositor.clone(),
                common.scene.clone(),
                common.session.clone(),
                &headless.outputs,
            )?;
            headless
                .backend
                .install_render_hook(std::rc::Rc::new(move |generation| {
                    renderer.render(generation)
                }))?;
        }
        Ok(Self { headless, common })
    }
    pub fn listen_and_start(&self) -> io::Result<()> {
        self.common.listen_and_start()
    }
    pub fn shutdown(&self) -> io::Result<()> {
        self.headless.backend.stop_clock();
        self.headless.scene_sync.stop();
        self.common.shutdown()
    }
}
