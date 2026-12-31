# Pinned source reference verification

The behavioral reference is immutable `os-medusa/cutefish-compositor`
`e6f5c43e3d4bf772a574af28801e6d5046f64766`. A separate C++ maintenance
worktree was on `74f6b59b5c7d8b288584fdc2a7e5137df2df3166`; it is not
the reference for the Rust port. All subsequent source reads must use the
pinned commit or its immutable export, not the maintenance branch.

The cross-comparison detected two concrete recent gaps: the pinned clock has
independent date/seconds toggles (restored in Stage 177), and the pinned
Wallpaper includes managed Medusa phase selection. Stages 175–176 cover the
static owner and capture, and Stage 177 ports the shared Core parser/selector;
the actual dynamic owner and secure-lock integration remain pending. The
recent native ShellWindow, ShellInput, ShellHost, ApplicationMenu, AppMenusModel,
BarBackdrop, WallpaperCache, and scene wallpaper source files were identical
between the two revisions.

The five differing shader source files already in the Rust tree were
independently compared byte-for-byte against the pinned source and all
matched exactly:

- `src/render/shaders/crossfade_fragment_shader.glsl`
- `src/render/shaders/external_fragment_shader.glsl`
- `src/render/shaders/hdr_color.glsl`
- `src/render/shaders/hdr_resolve_fragment_shader.glsl`
- `src/render/shaders/texture_fragment_shader.glsl`


## Further pinned-source revalidation

The following source paths differ between the pinned commit and the maintenance
branch and have existing port entries. This is an audit queue, not a finding
that each Rust implementation is incorrect: stages may have read the pinned
Git object directly, and tests confirm only their stated behavior. Review the
actual pinned diff and source tests before treating these entries as complete.
The current passing tests remain valid observations, not a claim of complete
reference equivalence.

| Source | Existing inventory status |
|---|---|
| `src/backend/drm/drm_backend.cpp` | partial |
| `src/backend/drm/drm_configuration_planner.cpp` | ported |
| `src/backend/drm/drm_configuration_planner.h` | ported |
| `src/backend/drm/drm_output.cpp` | partial |
| `src/backend/drm/drm_output.h` | partial |
| `src/backend/drm/drm_properties.cpp` | ported |
| `src/backend/drm/drm_properties.h` | ported |
| `src/backend/drm/scanout_controller.cpp` | ported |
| `src/backend/drm/scanout_controller.h` | ported |
| `src/compositor/buffer.cpp` | partial |
| `src/compositor/buffer.h` | partial |
| `src/compositor/compositor.cpp` | partial |
| `src/compositor/compositor.h` | partial |
| `src/compositor/output.h` | ported |
| `src/compositor/surface.cpp` | partial |
| `src/compositor/surface.h` | partial |
| `src/compositor/surface_observer.h` | partial |
| `src/core/compositor_options.cpp` | ported |
| `src/core/compositor_options.h` | ported |
| `src/input/drag.h` | partial |
| `src/input/input_manager.cpp` | partial |
| `src/input/input_manager.h` | partial |
| `src/input/seat.cpp` | partial |
| `src/input/seat.h` | partial |
| `src/input/xkb_tracker.cpp` | implemented |
| `src/input/xkb_tracker.h` | implemented |
| `src/render/color_description.h` | ported |
| `src/render/dmabuf_color_formats.h` | ported |
| `src/render/egl_context.cpp` | partial |
| `src/render/egl_context.h` | partial |
| `src/render/egl_dmabuf_importer.cpp` | implemented |
| `src/render/egl_render_target.cpp` | partial |
| `src/render/egl_render_target.h` | partial |
| `src/render/egl_renderer.cpp` | partial |
| `src/render/egl_renderer.h` | partial |
| `src/render/egl_renderer_draw.cpp` | partial |
| `src/render/gl_hdr_color.h` | implemented |
| `src/render/gl_render_pass.cpp` | partial |
| `src/render/gl_render_pass.h` | partial |
| `src/render/gl_texture.cpp` | implemented |
| `src/render/gl_texture.h` | implemented |
| `src/render/hdr_color.h` | implemented |
| `src/render/output_render_context.h` | ported |
| `src/render/renderer.h` | partial |
| `src/render/texture.h` | ported |
| `src/scene/damage_tracker.h` | ported |
| `src/scene/node.cpp` | ported |
| `src/scene/node.h` | ported |
| `src/scene/scene.cpp` | ported |
| `src/scene/scene.h` | ported |
| `src/scene/surface_node.cpp` | partial |
| `src/scene/surface_node.h` | partial |
| `src/scene/window_animation.cpp` | implemented |
| `src/scene/window_animation_render.cpp` | implemented |
| `src/wayland/protocol_globals.cpp` | partial |
| `src/wayland/protocol_globals.h` | partial |
| `src/wayland/protocols/dmabuf_feedback_manager.cpp` | ported |
| `src/wayland/protocols/dmabuf_feedback_manager.h` | ported |
| `src/wayland/protocols/linux_dmabuf.cpp` | ported |
| `src/wayland/protocols/linux_drm_syncobj.cpp` | ported |
| `src/wayland/protocols/wayland_keyboard_delegate.cpp` | ported |
| `src/wayland/protocols/wayland_keyboard_delegate.h` | ported |
| `src/wayland/protocols/wayland_pointer_delegate.cpp` | ported |
| `src/wayland/protocols/wayland_pointer_delegate.h` | ported |
| `src/wayland/protocols/wayland_touch_delegate.cpp` | ported |
| `src/wayland/protocols/wl_output.cpp` | partial |
| `src/wayland/protocols/wl_shm.cpp` | ported |
| `src/wayland/protocols/xdg_shell.cpp` | partial |
| `src/wayland/protocols/xdg_shell.h` | partial |
| `src/wayland/protocols/zwp_idle_inhibit_manager.cpp` | implemented |
| `src/wayland/serial_tracker.cpp` | ported |
| `src/wayland/serial_tracker.h` | ported |
| `src/wm/quit_all.cpp` | implemented |
| `src/wm/quit_all.h` | implemented |
| `src/wm/shell_surface.cpp` | partial |
| `src/wm/shell_surface.h` | partial |
| `src/wm/shell_surface_popup.cpp` | implemented |
| `src/wm/window_manager.cpp` | partial |
| `src/wm/window_manager.h` | partial |
| `src/wm/window_state.cpp` | partial |
| `src/wm/window_state.h` | partial |
| `src/wm/wm_shadow_controller_delegate.cpp` | implemented |

The source inventory continues to identify separately missing implementation and hardware/GPUI seams.

### Subsequent source changes, not silently incorporated

The reference remains e6f5c43e3d4bf772a574af28801e6d5046f64766. The later
C++ fork head b9331feaf41b332672d4f0d4302056552a5a8323 adds scene-damage and
callback-only scheduling changes, DisplayID/ICC and HDR Night Light and
luminance work. The existing Lawn issues #1–#7 track follow-up parity, including
physical inhibited modifier identity, animation-only GPU boost and bounded
performance counters. This is historical source-parity context: the former
GPU-boost parity target is intentionally retired in Lawn in favor of
driver-managed DVFS, not a release prerequisite. Remaining parity work must
be reconciled against the port and verified before release; no measured
battery or hardware savings are claimed here.
