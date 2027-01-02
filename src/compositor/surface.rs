// Copyright 2015 The Chromium Authors
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE.chromium file.
// Upstream: chromium/src/components/exo/surface.h, surface.cc
// Revision: 7acd40ddefff49c9d36144999aafdbb674dbd07a

//! Surface's buffer attachment, commit state, damage and frame callbacks.
//! SubSurface hierarchy ordering lives in sub_surface.rs; scene nodes, protocol
//! observers (through SurfaceHierarchy) and DRM timeline events are integrated separately.
use super::{
    buffer::{Buffer, BufferRelease, ShmBuffer},
    menu_model::{GtkMenuAddress, MenuModel},
    sub_surface::SurfaceId,
    surface_mapping::{NO_SIZE, SurfaceMapping, Transform, ViewportError, clamp_damage},
    surface_observer::ReceivedCommit,
    texture_upload::{PendingSurfaceUploads, TextureUploadDebt},
};
use crate::render::{
    color_description::ColorDescription,
    drm_syncobj::SyncobjTimeline,
    glass::{BackdropItem, GlassParams},
    presentation::{PresentationContent, PresentationResult, PresentationSubmission},
    sync_fence::{FenceStatus, SyncFence},
    texture::PixelFormat,
};
use crate::scene::surface_node::{Blur, SubsurfaceBlur};
use lawn_toolkit::base::{
    geometry::{Point, Rect, RectF, Size},
    region::Region,
};
use lawn_toolkit::ui::{
    geometry::RectF as UiRectF,
    path::{FillRule, Path},
};
use std::{
    collections::{BTreeMap, VecDeque},
    rc::{Rc, Weak},
};

/// Metadata and lifetime methods from the original virtual Buffer interface.
/// Native texture, scanout and DRM syncobj operations will be integrated with
/// those modules, rather than conflating the buffer's lifetime with its pixels.
pub(super) mod sealed {
    pub trait Sealed {}
}
impl sealed::Sealed for ShmBuffer {}
impl sealed::Sealed for super::dmabuf_buffer::DmaBufBuffer {}

pub trait SurfaceBuffer: sealed::Sealed {
    fn capture_shm(&self) -> Option<&ShmBuffer> {
        None
    }
    fn buffer(&self) -> &Buffer;
    fn size(&self) -> Size;
    fn format(&self) -> PixelFormat;
    fn stride(&self) -> i32;
    /// None for buffers sampled directly by the renderer; Some(false) for a SHM fault.
    /// Sealed native implementations lend a pointer only while owned bitmap
    /// storage or guarded SHM storage is valid. It must not be retained.
    fn with_pixel_access(&self, read: &mut dyn FnMut(*const u8, usize)) -> Option<bool>;
    fn implicit_fences(&self) -> Vec<SyncFence> {
        Vec::new()
    }
    fn supports_explicit_sync(&self) -> bool {
        false
    }
    /// A compositor-owned panel texture, distinct from an imported client DMA-BUF.
    fn shared_texture(&self) -> Option<Rc<dyn crate::render::texture::Texture>> {
        None
    }
    fn imported_texture(&self) -> Option<Rc<super::dmabuf_buffer::ImportedTexture>> {
        None
    }
    fn scanout_buffer(&self) -> Option<&dyn crate::render::scanout::ScanoutBuffer> {
        None
    }
    fn scanout_attributes(&self) -> Option<&crate::render::dmabuf::DmaBufAttributes> {
        self.scanout_buffer()
            .map(|buffer| buffer.scanout_attributes())
    }
}

impl SurfaceBuffer for ShmBuffer {
    fn capture_shm(&self) -> Option<&ShmBuffer> {
        Some(self)
    }
    fn buffer(&self) -> &Buffer {
        self.buffer()
    }
    fn size(&self) -> Size {
        self.size()
    }
    fn format(&self) -> PixelFormat {
        self.format()
    }
    fn stride(&self) -> i32 {
        ShmBuffer::stride(self)
    }
    fn with_pixel_access(&self, read: &mut dyn FnMut(*const u8, usize)) -> Option<bool> {
        Some(ShmBuffer::with_pixel_access(self, read).1)
    }
}

pub type FrameCallback = Box<dyn FnOnce(Option<u32>)>;

#[derive(Clone, Default)]
struct State {
    mapping: SurfaceMapping,
    offset: Point,
    opaque_region: Region,
    input_region: Option<Region>,
    color_description: ColorDescription,
    background_blur: Blur,
    blur_region: Option<Region>,
    subsurface_blur: SubsurfaceBlur,
    content_glass_items: Vec<BackdropItem>,
    content_glass: GlassParams,
}

/// Weak, so destroying a committed wl_buffer does not erase the size.
struct BufferAttachment {
    buffer: Option<Weak<dyn SurfaceBuffer>>,
    size: Size,
}

impl BufferAttachment {
    fn new(buffer: Option<&Rc<dyn SurfaceBuffer>>) -> Self {
        Self {
            buffer: buffer.map(Rc::downgrade),
            size: buffer.map_or(NO_SIZE, |b| b.size()),
        }
    }
    fn buffer(&self) -> Option<Rc<dyn SurfaceBuffer>> {
        self.buffer.as_ref().and_then(Weak::upgrade)
    }
}

/// Unset pending attachment means no attach request, not a null attachment.
#[derive(Default)]
struct ExtendedState {
    basic: State,
    buffer: Option<BufferAttachment>,
    damage: Region,
    buffer_damage: Region,
    full_damage: bool,
    frame_callbacks: Vec<FrameCallback>,
    acquire_fence: SyncFence,
    acquire_point: Option<(Rc<dyn SyncobjTimeline>, u64)>,
    release: Option<Rc<dyn BufferRelease>>,
}

impl ExtendedState {
    fn size(&self) -> Size {
        self.buffer.as_ref().map_or(NO_SIZE, |b| b.size)
    }
    fn cancel(&mut self) {
        for callback in std::mem::take(&mut self.frame_callbacks) {
            callback(None);
        }
        if let Some(release) = self.release.take() {
            release.signal(SyncFence::default());
        }
    }
}

pub(super) struct CommitRequest {
    state: ExtendedState,
    buffer: Option<Rc<dyn SurfaceBuffer>>,
    fences: Vec<SyncFence>,
    synchronized: bool,
    presentation: Option<Rc<PresentationContent>>,
    pub(super) wait_failed: bool,
}

impl CommitRequest {
    pub(super) fn facts(&self, surface: SurfaceId) -> ReceivedCommit {
        ReceivedCommit {
            surface,
            attached_buffer: self.buffer.is_some(),
        }
    }

    /// Inspect the captured input and effective attachment, never the
    /// surface's later mutable pending state. An initial bufferless commit
    /// may omit its input region; content requires an explicitly empty
    /// one. A pending prepared mapping cannot be reused after detaching.
    pub(super) fn passive_shell_input(&self, mapped: &mut bool) -> bool {
        if let Some(attachment) = &self.state.buffer {
            let next = !attachment.size.is_empty();
            if *mapped && !next {
                return false;
            }
            *mapped = next;
        }
        match &self.state.basic.input_region {
            Some(region) => region.is_empty(),
            None => !*mapped,
        }
    }

    pub(super) fn fences(&self) -> impl Iterator<Item = std::os::fd::BorrowedFd<'_>> {
        self.fences.iter().flat_map(SyncFence::watch_fds)
    }

    fn poll_fences(&mut self) {
        self.fences.retain_mut(|fence| {
            if self.wait_failed {
                return true;
            }
            match fence.retire_signaled() {
                FenceStatus::Signaled => false,
                FenceStatus::Pending => true,
                FenceStatus::Failed => {
                    self.wait_failed = true;
                    true
                }
            }
        });
    }

    pub(super) fn is_ready(&mut self) -> bool {
        self.poll_fences();
        self.wait_failed || self.fences.is_empty()
    }
}

impl Drop for CommitRequest {
    fn drop(&mut self) {
        self.state.cancel();
        if let Some(buffer) = self.buffer.take() {
            buffer.buffer().on_detach(true);
        }
    }
}

/// Owns the copy claim until the renderer finishes, including on failure.
pub struct UploadBuffer {
    buffer: Rc<dyn SurfaceBuffer>,
    pub damage: Region,
    copy_claim: bool,
}

impl UploadBuffer {
    pub fn buffer(&self) -> &Rc<dyn SurfaceBuffer> {
        &self.buffer
    }
}

impl Drop for UploadBuffer {
    fn drop(&mut self) {
        if self.copy_claim {
            self.buffer.buffer().on_copy_finished();
        }
    }
}

/// An explicit null attach clears the texture. Destruction of an already
/// uploaded wl_buffer does not. The native renderer consumes this result.
pub enum TextureUpdate {
    Unchanged,
    Clear,
    Upload(UploadBuffer),
}

/// Source shell surface placement metadata, in global logical coordinates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PlacementEdge {
    #[default]
    None,
    Top,
    Bottom,
    Left,
    Right,
    TopLeft,
    BottomLeft,
    TopRight,
    BottomRight,
}
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PlacementAnchor {
    pub rect: Rect,
    pub anchor: PlacementEdge,
    pub gravity: PlacementEdge,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WindowLevel {
    #[default]
    Normal,
    Floating,
    AboveDock,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ResizeAnchor {
    #[default]
    TopLeft,
    Center,
}

fn ui_rect(rect: Rect) -> UiRectF {
    UiRectF {
        x: f64::from(rect.x()),
        y: f64::from(rect.y()),
        width: f64::from(rect.width()),
        height: f64::from(rect.height()),
    }
}

// Same fill intersection as the source's Skia Path::intersected. Reuse a
// curve-preserving boolean library on Toolkit's existing Kurbo verbs, rather
// than polygonizing Beziers or adding a second path representation.
fn clipped_blur_shape(rect: Rect, shape: &Path, keep_glass_shape: bool) -> Path {
    if rect.is_empty() || shape.is_empty() {
        return Path::new();
    }
    let outer = ui_rect(rect);
    let inner = shape.control_point_rect();
    if keep_glass_shape
        || (inner.width != 0.
            && inner.height != 0.
            && inner.x >= outer.x
            && inner.y >= outer.y
            && inner.right() <= outer.right()
            && inner.bottom() <= outer.bottom())
    {
        return shape.clone();
    }
    let raw = shape.to_bez_path();
    let mut closed = kurbo::BezPath::new();
    let mut open = false;
    // Filling implicitly closes each subpath (the source SkPathOp also does).
    for &verb in raw.elements() {
        use kurbo::PathEl::*;
        let finite = match verb {
            MoveTo(p) | LineTo(p) => p.is_finite(),
            QuadTo(a, b) => a.is_finite() && b.is_finite(),
            CurveTo(a, b, c) => a.is_finite() && b.is_finite() && c.is_finite(),
            ClosePath => true,
        };
        if !finite {
            return Path::new();
        }
        match verb {
            MoveTo(_) => {
                if open {
                    closed.close_path();
                }
                closed.push(verb);
                open = true;
            }
            ClosePath => {
                if open {
                    closed.close_path();
                }
                open = false;
            }
            _ => closed.push(verb),
        }
    }
    if open {
        closed.close_path();
    }
    let mut bounds = Path::new();
    bounds.add_rect(outer);
    let fill = match shape.fill_rule {
        FillRule::Winding => linesweeper::FillRule::NonZero,
        FillRule::EvenOdd => linesweeper::FillRule::EvenOdd,
    };
    let Ok(contours) = linesweeper::binary_op(
        &closed,
        &bounds.to_bez_path(),
        fill,
        linesweeper::BinaryOp::Intersection,
    ) else {
        return Path::new();
    };
    let mut result = Path::new();
    for contour in contours.into_contours() {
        result.add_path(&Path::from_bez_path(contour.path, FillRule::Winding));
    }
    result
}

/// Immediate independent address from an application-menu protocol source.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MenuAddress {
    pub service: String,
    pub path: String,
}

fn same_menu(a: &Option<Rc<dyn MenuModel>>, b: &Option<Rc<dyn MenuModel>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => Rc::ptr_eq(a, b),
        _ => false,
    }
}

pub struct Surface {
    placement_anchor: Option<PlacementAnchor>,
    menu_sources: BTreeMap<u64, MenuAddress>,
    next_menu_source: u64,
    menu_address: MenuAddress,
    gtk_menu_address: GtkMenuAddress,
    main_menu: Option<Rc<dyn MenuModel>>,
    dock_menu: Option<Rc<dyn MenuModel>>,
    dock_badge: u32,
    pub(crate) dock_metadata_changed:
        lawn_toolkit::base::signal::Signal<(Option<Rc<dyn MenuModel>>, u32)>,
    skip_taskbar: bool,
    level: WindowLevel,
    resize_anchor: ResizeAnchor,
    server_resize: bool,
    restore_id: String,
    restore_size: Size,
    requested_position: Option<Point>,
    body_shape: Path,
    casts_shadow: bool,
    shadow_opacity: f32,
    opacity: f32,
    fullscreen_bars: Option<i32>,
    fullscreen_bars_push: bool,
    has_viewport: bool,
    has_fractional_scale: bool,
    has_color_management: bool,
    pending: ExtendedState,
    cached: ExtendedState,
    current: ExtendedState,
    cached_buffer: Option<Rc<dyn SurfaceBuffer>>,
    upload_buffer: Option<Rc<dyn SurfaceBuffer>>,
    texture_dirty: TextureUploadDebt,
    upload_damage: Region,
    commit_damage: Region,
    upload_all: bool,
    needs_commit_surface: bool,
    // Wire-requested size, ahead of synchronized/fence-held application.
    requested_buffer_size: Size,
    external_input_region: Option<Region>,
    local_hit_test_region: Region,
    in_flight_frame_callbacks: Vec<FrameCallback>,
    frame_generation: u64,
    held_commits: VecDeque<CommitRequest>,
    pending_presentation: Option<Rc<PresentationContent>>,
    cached_presentation: Option<Rc<PresentationContent>>,
    // The scene SurfaceNode will own applied content once scene integration lands.
    current_presentation: Option<Rc<PresentationContent>>,
    presentations: Vec<Weak<PresentationContent>>,
}

impl Default for Surface {
    fn default() -> Self {
        Self {
            placement_anchor: None,
            menu_sources: BTreeMap::new(),
            next_menu_source: 0,
            menu_address: MenuAddress::default(),
            gtk_menu_address: GtkMenuAddress::default(),
            main_menu: None,
            dock_menu: None,
            dock_badge: 0,
            dock_metadata_changed: Default::default(),
            skip_taskbar: false,
            level: WindowLevel::Normal,
            resize_anchor: ResizeAnchor::TopLeft,
            server_resize: false,
            restore_id: String::new(),
            restore_size: NO_SIZE,
            requested_position: None,
            body_shape: Path::new(),
            casts_shadow: true,
            shadow_opacity: 1.0,
            opacity: 1.0,
            fullscreen_bars: None,
            fullscreen_bars_push: false,
            has_viewport: false,
            has_fractional_scale: false,
            has_color_management: false,
            pending: ExtendedState::default(),
            cached: ExtendedState::default(),
            current: ExtendedState::default(),
            cached_buffer: None,
            upload_buffer: None,
            texture_dirty: TextureUploadDebt::default(),
            upload_damage: Region::default(),
            commit_damage: Region::default(),
            upload_all: true,
            needs_commit_surface: false,
            requested_buffer_size: NO_SIZE,
            external_input_region: None,
            local_hit_test_region: Region::default(),
            in_flight_frame_callbacks: Vec::new(),
            frame_generation: 0,
            held_commits: VecDeque::new(),
            pending_presentation: None,
            cached_presentation: None,
            current_presentation: None,
            presentations: Vec::new(),
        }
    }
}

impl Surface {
    pub(super) fn indexed(id: SurfaceId, queue: &PendingSurfaceUploads) -> Self {
        let mut surface = Self::default();
        surface.texture_dirty = queue.bind(id);
        surface
    }

    /// Removing live membership must precede destruction observers. This
    /// does not settle any buffer claim; the existing Surface drop does.
    pub(super) fn retire_texture_upload(&mut self) {
        self.texture_dirty.take();
    }

    pub fn add_menu_source(&mut self) -> u64 {
        self.next_menu_source += 1;
        self.menu_sources
            .insert(self.next_menu_source, MenuAddress::default());
        self.next_menu_source
    }
    pub fn menu_address(&self) -> &MenuAddress {
        &self.menu_address
    }
    pub(super) fn set_menu_address(&mut self, source: u64, address: MenuAddress) -> bool {
        let Some(entry) = self.menu_sources.get_mut(&source) else {
            return false;
        };
        *entry = address;
        self.update_menu_address()
    }
    pub(super) fn remove_menu_source(&mut self, source: u64) -> bool {
        self.menu_sources.remove(&source);
        self.update_menu_address()
    }
    fn update_menu_address(&mut self) -> bool {
        let address = self
            .menu_sources
            .values()
            .rev()
            .find(|entry| !entry.service.is_empty() && !entry.path.is_empty())
            .cloned()
            .unwrap_or_default();
        if address == self.menu_address {
            return false;
        }
        self.menu_address = address;
        true
    }
    pub fn gtk_menu_address(&self) -> &GtkMenuAddress {
        &self.gtk_menu_address
    }
    pub(super) fn set_gtk_menu_address(&mut self, address: GtkMenuAddress) -> bool {
        if address == self.gtk_menu_address {
            return false;
        }
        self.gtk_menu_address = address;
        true
    }
    pub fn main_menu(&self) -> Option<&Rc<dyn MenuModel>> {
        self.main_menu.as_ref()
    }
    pub fn dock_menu(&self) -> Option<&Rc<dyn MenuModel>> {
        self.dock_menu.as_ref()
    }
    pub(super) fn set_main_menu(&mut self, menu: Option<Rc<dyn MenuModel>>) -> bool {
        if same_menu(&self.main_menu, &menu) {
            return false;
        }
        self.main_menu = menu;
        true
    }
    pub(super) fn set_dock_menu(&mut self, menu: Option<Rc<dyn MenuModel>>) -> bool {
        if same_menu(&self.dock_menu, &menu) {
            return false;
        }
        self.dock_menu = menu;
        self.dock_metadata_changed
            .emit((self.dock_menu.clone(), self.dock_badge));
        true
    }

    pub(crate) fn dock_badge(&self) -> u32 {
        self.dock_badge
    }
    pub(crate) fn set_dock_badge(&mut self, count: u32) {
        let count = count.min(100);
        if self.dock_badge != count {
            self.dock_badge = count;
            self.dock_metadata_changed
                .emit((self.dock_menu.clone(), count));
        }
    }
    pub fn skip_taskbar(&self) -> bool {
        self.skip_taskbar
    }
    pub(super) fn set_skip_taskbar(&mut self, value: bool) -> bool {
        if self.skip_taskbar == value {
            return false;
        }
        self.skip_taskbar = value;
        true
    }
    pub fn level(&self) -> WindowLevel {
        self.level
    }
    pub(super) fn set_level(&mut self, value: WindowLevel) -> bool {
        if self.level == value {
            return false;
        }
        self.level = value;
        true
    }
    pub fn resize_anchor(&self) -> ResizeAnchor {
        self.resize_anchor
    }
    pub fn set_resize_anchor(&mut self, value: ResizeAnchor) {
        self.resize_anchor = value;
    }
    pub fn server_resize(&self) -> bool {
        self.server_resize
    }
    pub fn set_server_resize(&mut self, value: bool) {
        self.server_resize = value;
    }
    pub fn restore_id(&self) -> &str {
        &self.restore_id
    }
    pub fn set_restore_id(&mut self, value: String) {
        self.restore_id = value;
    }
    pub fn restore_size(&self) -> Size {
        self.restore_size
    }
    pub fn set_restore_size(&mut self, value: Size) {
        self.restore_size = value;
    }
    pub fn requested_position(&self) -> Option<Point> {
        self.requested_position
    }
    pub fn set_requested_position(&mut self, value: Option<Point>) {
        self.requested_position = value;
    }
    pub fn body_shape(&self) -> &Path {
        &self.body_shape
    }
    pub(super) fn set_body_shape(&mut self, value: Path) -> bool {
        if self.body_shape == value {
            return false;
        }
        self.body_shape = value;
        true
    }
    pub fn casts_shadow(&self) -> bool {
        self.casts_shadow
    }
    pub(super) fn set_casts_shadow(&mut self, value: bool) -> bool {
        if self.casts_shadow == value {
            return false;
        }
        self.casts_shadow = value;
        true
    }
    pub fn shadow_opacity(&self) -> f32 {
        self.shadow_opacity
    }
    pub(super) fn set_shadow_opacity(&mut self, value: f32) -> bool {
        if self.shadow_opacity == value {
            return false;
        }
        self.shadow_opacity = value;
        true
    }
    pub fn opacity(&self) -> f32 {
        self.opacity
    }
    pub(super) fn set_opacity(&mut self, value: f32) -> bool {
        if self.opacity == value {
            return false;
        }
        self.opacity = value;
        true
    }

    pub fn always_on_top(&self) -> bool {
        self.level != WindowLevel::Normal
    }
    pub fn has_fullscreen_bars(&self) -> bool {
        self.fullscreen_bars.is_some()
    }
    pub fn fullscreen_bars_height(&self) -> i32 {
        self.fullscreen_bars.unwrap_or(0)
    }
    pub fn fullscreen_bars_push(&self) -> bool {
        self.fullscreen_bars_push
    }
    pub(super) fn set_fullscreen_bars(&mut self, height: Option<i32>, push: bool) -> bool {
        let pushing = height.is_some() && push;
        if self.fullscreen_bars == height && self.fullscreen_bars_push == pushing {
            return false;
        }
        self.fullscreen_bars = height;
        self.fullscreen_bars_push = pushing;
        true
    }

    pub fn placement_anchor(&self) -> Option<PlacementAnchor> {
        self.placement_anchor
    }
    pub fn set_placement_anchor(&mut self, anchor: Option<PlacementAnchor>) {
        self.placement_anchor = anchor;
    }
    pub fn attach(&mut self, buffer: Option<&Rc<dyn SurfaceBuffer>>, offset: Point) {
        self.pending.buffer = Some(BufferAttachment::new(buffer));
        self.pending.basic.offset = offset;
    }

    /// wl_surface's effective pending attachment and persistent buffer scale
    /// are validated at the commit request, even when application is deferred.
    pub fn pending_buffer_size_valid(&self) -> bool {
        let size = self
            .pending
            .buffer
            .as_ref()
            .map_or(self.requested_buffer_size, |b| b.size);
        let scale = self.pending.basic.mapping.buffer_scale.max(1);
        size.is_empty() || (size.width % scale == 0 && size.height % scale == 0)
    }

    /// Some(false) explicitly detaches; None leaves existing content unchanged.
    pub fn pending_attachment(&self) -> Option<bool> {
        self.pending
            .buffer
            .as_ref()
            .map(|attachment| attachment.buffer().is_some())
    }

    /// A non-null attachment for this commit, and whether that buffer supports syncobj.
    pub(crate) fn pending_attachment_explicit_sync(&self) -> Option<bool> {
        self.pending
            .buffer
            .as_ref()
            .and_then(BufferAttachment::buffer)
            .map(|buffer| buffer.supports_explicit_sync())
    }

    pub fn has_pending_attached_buffer(&self) -> bool {
        self.pending
            .buffer
            .as_ref()
            .and_then(BufferAttachment::buffer)
            .is_some()
    }

    pub fn set_acquire_fence(&mut self, fence: SyncFence) {
        self.pending.acquire_fence = fence;
    }

    pub fn set_acquire_point(&mut self, timeline: Rc<dyn SyncobjTimeline>, point: u64) {
        self.pending.acquire_point = Some((timeline, point));
    }

    pub fn set_buffer_release(&mut self, release: Option<Rc<dyn BufferRelease>>) {
        if let Some(old) = self.pending.release.take() {
            if !release.as_ref().is_some_and(|r| Rc::ptr_eq(r, &old)) {
                old.signal(SyncFence::default());
            }
        }
        self.pending.release = release;
    }

    // Original protocols accumulate these requests in pending BasicState.
    pub fn set_background_blur(&mut self, rect: Rect, radius: i32) {
        let state = &mut self.pending.basic;
        state.background_blur.rect = rect;
        state.background_blur.radius = radius;
        state.blur_region = None;
        state.background_blur.items.clear();
    }
    pub fn set_background_blur_region(&mut self, region: &Region) {
        self.set_background_blur(region.bounding_rect(), 0);
        self.pending.basic.background_blur.shape = Path::new();
        self.pending.basic.blur_region = Some(region.clone());
    }
    pub fn set_background_blur_shape(&mut self, shape: Path) {
        self.pending.basic.background_blur.shape = shape;
    }
    pub fn set_background_blur_items(&mut self, items: &[BackdropItem], room: RectF) {
        let state = &mut self.pending.basic;
        state.background_blur.items = items.to_vec();
        state.background_blur.radius = 0;
        state.background_blur.shape = Path::new();
        state.blur_region = None;
        let mut bounds = room;
        for item in items {
            if item.opacity <= 0.001 || item.rect.is_empty() {
                continue;
            }
            let visible = if item.clip.is_empty() {
                item.rect
            } else {
                item.rect.intersected(item.clip)
            };
            if visible.is_empty() {
                continue;
            }
            bounds = if bounds.is_empty() {
                visible
            } else {
                bounds.united(visible)
            };
        }
        let spread = f64::from(state.background_blur.glass.aura_spread).max(0.);
        if !bounds.is_empty() && spread > 0. {
            bounds = bounds.adjusted(-spread, -spread, spread, spread);
        }
        state.background_blur.rect = if bounds.is_empty() {
            Rect::default()
        } else {
            bounds.to_enclosing_rect()
        };
    }
    pub fn set_glass(&mut self, glass: GlassParams) {
        self.pending.basic.background_blur.glass = glass;
    }
    pub fn pending_glass(&self) -> &GlassParams {
        &self.pending.basic.background_blur.glass
    }
    pub fn glass(&self) -> &GlassParams {
        &self.current.basic.background_blur.glass
    }
    pub fn background_blur_is_region(&self) -> bool {
        self.current.basic.blur_region.is_some()
    }
    pub fn background_blur_rect(&self) -> Rect {
        self.current.basic.background_blur.rect
    }
    pub fn background_blur_radius(&self) -> i32 {
        self.current.basic.background_blur.radius
    }
    pub fn background_blur_items(&self) -> &[BackdropItem] {
        &self.current.basic.background_blur.items
    }
    pub fn background_blur_shape(&self) -> Path {
        let blur = &self.current.basic.background_blur;
        clipped_blur_shape(blur.rect, &blur.shape, blur.glass.enabled)
    }
    pub fn set_subsurface_blur(&mut self, rect: Rect, radius: i32) {
        self.pending.basic.subsurface_blur.rect = rect;
        self.pending.basic.subsurface_blur.radius = radius;
    }
    pub fn set_subsurface_blur_shape(&mut self, shape: Path) {
        self.pending.basic.subsurface_blur.shape = shape;
    }
    pub fn set_subsurface_blur_fill(&mut self, fill: GlassParams) {
        self.pending.basic.subsurface_blur.glass = fill;
    }
    pub fn subsurface_blur_rect(&self) -> Rect {
        self.current.basic.subsurface_blur.rect
    }
    pub fn subsurface_blur_radius(&self) -> i32 {
        self.current.basic.subsurface_blur.radius
    }
    pub fn subsurface_blur_fill(&self) -> &GlassParams {
        &self.current.basic.subsurface_blur.glass
    }
    pub fn subsurface_blur_shape(&self) -> Path {
        let blur = &self.current.basic.subsurface_blur;
        clipped_blur_shape(blur.rect, &blur.shape, false)
    }
    pub fn set_content_glass(&mut self, items: &[BackdropItem], glass: GlassParams) {
        self.pending.basic.content_glass_items = items.to_vec();
        self.pending.basic.content_glass = glass;
    }
    pub fn content_glass_items(&self) -> &[BackdropItem] {
        &self.current.basic.content_glass_items
    }
    pub fn content_glass(&self) -> &GlassParams {
        &self.current.basic.content_glass
    }
    fn apply_background_blur_region(&mut self) {
        // Preserve the raw client region; recompute at each applied commit so
        // it follows content size even if the client hasn't sent a new region.
        let content = Region::from(Rect::from_origin_size(
            Point::default(),
            self.content_size(),
        ));
        let state = &mut self.current.basic;
        let Some(region) = &state.blur_region else {
            return;
        };
        let region = region.intersected(&content);
        state.background_blur.rect = region.bounding_rect();
        let mut shape = Path::new();
        if (2..=256).contains(&region.rect_count()) {
            shape.fill_rule = FillRule::Winding;
            for &rect in &region {
                shape.add_rect(ui_rect(rect));
            }
        }
        state.background_blur.shape = shape;
    }
    pub(super) fn scene_background_blur(&self) -> Blur {
        let mut blur = self.current.basic.background_blur.clone();
        blur.shape = self.background_blur_shape();
        blur
    }
    pub(super) fn scene_subsurface_blur(&self) -> SubsurfaceBlur {
        let mut blur = self.current.basic.subsurface_blur.clone();
        blur.shape = self.subsurface_blur_shape();
        blur.rect = blur.rect.intersected(Rect::from_origin_size(
            Point::default(),
            self.content_size(),
        ));
        blur
    }

    pub fn has_fractional_scale(&self) -> bool {
        self.has_fractional_scale
    }
    pub fn set_has_fractional_scale(&mut self, value: bool) {
        self.has_fractional_scale = value;
    }
    pub fn has_viewport(&self) -> bool {
        self.has_viewport
    }
    pub fn set_has_viewport(&mut self, value: bool) {
        self.has_viewport = value;
    }
    pub fn set_crop(&mut self, crop: Option<RectF>) {
        self.pending.basic.mapping.crop = crop;
    }
    pub fn set_viewport(&mut self, viewport: Option<Size>) {
        self.pending.basic.mapping.viewport = viewport;
    }
    pub fn set_buffer_scale(&mut self, scale: i32) {
        self.pending.basic.mapping.buffer_scale = scale;
    }
    pub fn set_client_scale(&mut self, scale: f64) {
        self.pending.basic.mapping.set_client_scale(scale);
    }
    pub fn has_color_management(&self) -> bool {
        self.has_color_management
    }
    pub fn set_has_color_management(&mut self, value: bool) {
        self.has_color_management = value;
    }
    pub fn set_color_description(&mut self, description: ColorDescription) {
        self.pending.basic.color_description = description;
    }
    pub fn color_description(&self) -> ColorDescription {
        self.current.basic.color_description
    }
    pub fn set_buffer_transform(&mut self, transform: Transform) {
        self.pending.basic.mapping.buffer_transform = transform;
    }
    pub fn set_opaque_region(&mut self, region: &Region) {
        self.pending.basic.opaque_region = region.clone();
    }
    pub fn set_input_region(&mut self, region: &Region) {
        self.pending.basic.input_region = Some(region.clone());
    }
    pub fn reset_input_region(&mut self) {
        self.pending.basic.input_region = None;
    }

    pub fn damage(&mut self, rect: Rect) {
        self.pending.damage += Region::from(clamp_damage(rect));
    }
    pub fn damage_buffer(&mut self, rect: Rect) {
        self.pending.buffer_damage += Region::from(clamp_damage(rect));
    }
    pub fn request_frame_callback(&mut self, callback: impl FnOnce(Option<u32>) + 'static) {
        self.pending.frame_callbacks.push(Box::new(callback));
    }

    pub fn request_presentation_callback(
        &mut self,
        callback: impl FnOnce(&PresentationResult) + 'static,
    ) {
        if self.pending_presentation.is_none() {
            let content = Rc::new(PresentationContent::default());
            self.presentations.retain(|item| item.strong_count() != 0);
            self.presentations.push(Rc::downgrade(&content));
            self.pending_presentation = Some(content);
        }
        self.pending_presentation
            .as_ref()
            .expect("created content")
            .add(callback);
    }

    pub fn presentation_content(&self) -> Option<&Rc<PresentationContent>> {
        self.current_presentation.as_ref()
    }

    /// The compositor calls this only for the relevant output.
    pub fn abandon_unsubmitted_presentation(&mut self, submission: &PresentationSubmission) {
        if !submission.contains(self.presentation_content()) {
            self.current_presentation = None;
        }
    }

    /// Called from scene mapping when the node becomes effectively invisible.
    pub fn presentation_visibility_changed(&mut self, effectively_visible: bool) {
        if !effectively_visible {
            self.current_presentation = None;
        }
    }

    pub fn mapping(&self) -> &SurfaceMapping {
        &self.current.basic.mapping
    }
    pub fn offset(&self) -> Point {
        self.current.basic.offset
    }
    pub fn opaque_region(&self) -> &Region {
        &self.current.basic.opaque_region
    }
    pub fn input_region(&self) -> Option<&Region> {
        self.current.basic.input_region.as_ref()
    }
    /// The next commit's actual input state. Absence is not an explicit
    /// empty region. Read within the existing surface transaction.
    pub(super) fn pending_input_region(&self) -> Option<&Region> {
        self.pending.basic.input_region.as_ref()
    }
    pub fn buffer(&self) -> Option<Rc<dyn SurfaceBuffer>> {
        self.current
            .buffer
            .as_ref()
            .and_then(BufferAttachment::buffer)
    }
    pub fn buffer_size(&self) -> Size {
        self.current.size()
    }
    pub fn content_size(&self) -> Size {
        self.mapping().content_size(self.buffer_size())
    }
    pub fn cached_content_size(&self) -> Size {
        self.cached.basic.mapping.content_size(
            self.cached
                .buffer
                .as_ref()
                .map_or(self.buffer_size(), |b| b.size),
        )
    }
    pub fn cached_viewport_error(&self) -> ViewportError {
        self.cached.basic.mapping.viewport_error(
            self.cached.buffer.as_ref().map(|b| b.size),
            self.buffer_size(),
        )
    }

    /// Read-only protocol validation of every surviving CU in the selected
    /// prefix. Its buffer attachment is applied to the projection before
    /// checking that CU's coordinates. A later valid crop may not erase an
    /// invalid predecessor during cache compaction.
    pub(super) fn projected_viewport_error<'a>(
        &self,
        requests: impl Iterator<Item = &'a CommitRequest>,
    ) -> ViewportError {
        let mut size = if self.needs_commit_surface {
            let error = self.cached_viewport_error();
            if error != ViewportError::None {
                return error;
            }
            self.cached
                .buffer
                .as_ref()
                .map_or(self.buffer_size(), |b| b.size)
        } else {
            self.buffer_size()
        };
        for request in requests {
            if let Some(attachment) = &request.state.buffer {
                size = attachment.size;
            }
            let error = request
                .state
                .basic
                .mapping
                .viewport_error(Some(size), self.buffer_size());
            if error != ViewportError::None {
                return error;
            }
        }
        ViewportError::None
    }

    pub fn has_contents(&self) -> bool {
        !self.buffer_size().is_empty()
    }
    pub fn pending_damage(&self) -> &Region {
        &self.pending.damage
    }
    pub fn damage_region(&self) -> Region {
        self.mapping().damage_region(
            self.buffer_size(),
            &self.current.damage,
            &self.current.buffer_damage,
        )
    }
    /// Damage introduced by the latest applied commit, independent of queued uploads.
    pub fn current_commit_damage(&self) -> &Region {
        &self.commit_damage
    }
    pub fn pending_frame_callback_count(&self) -> usize {
        self.pending.frame_callbacks.len()
    }
    pub fn committed_frame_callback_count(&self) -> usize {
        self.current.frame_callbacks.len()
    }
    pub fn in_flight_frame_callback_count(&self) -> usize {
        self.in_flight_frame_callbacks.len()
    }
    pub(super) fn submitted_callback_generation(&self) -> Option<u64> {
        (!self.in_flight_frame_callbacks.is_empty()).then_some(self.frame_generation)
    }
    pub fn held_commit_count(&self) -> usize {
        self.held_commits.len()
    }
    /// Standalone surface utility. Production hierarchy callers reserve an
    /// exact CU and stage it only through SurfaceHierarchy.
    pub fn commit(&mut self) {
        self.commit_request(false);
    }
    pub fn cache_commit(&mut self) {
        self.commit_request(true);
    }

    fn commit_request(&mut self, synchronized: bool) {
        let request = self.take_commit_request(synchronized);
        if !request.wait_failed {
            self.held_commits.push_back(request);
            self.apply_ready_commits();
        }
    }

    // The hierarchy snapshots pending state before waiting for an older
    // commit in its synchronized group.
    pub(super) fn take_commit_request(&mut self, synchronized: bool) -> CommitRequest {
        let state = std::mem::take(&mut self.pending);
        self.pending.basic = state.basic.clone();
        self.pending.basic.offset = Point::default();
        if let Some(attachment) = &state.buffer {
            self.requested_buffer_size = attachment.size;
        }
        let buffer = state.buffer.as_ref().and_then(BufferAttachment::buffer);
        if let Some(buffer) = &buffer {
            buffer.buffer().on_attach(true);
        }
        let mut request = CommitRequest {
            state,
            buffer,
            fences: Vec::new(),
            synchronized,
            presentation: self.pending_presentation.take(),
            wait_failed: false,
        };
        let timeline = request.state.acquire_point.take();
        if let Some(buffer) = &request.buffer {
            if let Some((timeline, point)) = &timeline {
                if let Some(wait) = timeline.signal_event_fd(*point) {
                    request.fences.push(SyncFence::new(wait));
                } else {
                    request.state.acquire_fence = timeline.export_fence(*point);
                    // No export is not a completed timeline wait.
                    request.wait_failed = request.state.acquire_fence.is_empty();
                }
            }
            if !request.state.acquire_fence.is_empty() {
                // A multi-fd dependency may not be exportable to a native API,
                // but every member remains a real compositor-side acquire wait.
                request.fences.push(request.state.acquire_fence.duplicate());
            } else if timeline.is_none() {
                request.fences = buffer.implicit_fences();
            }
            // An ext-image-copy destination may still be written by a lost
            // GL context. Do not let a reattach bypass its independent
            // capture completion claim, even with a new acquire point.
            request.wait_failed |= buffer.buffer().capture_write_active();
            request.poll_fences();
        }
        request
    }

    pub fn apply_ready_commits(&mut self) {
        while let Some(request) = self.held_commits.front_mut() {
            if !request.is_ready() {
                break;
            }
            let mut request = self.held_commits.pop_front().expect("front was present");
            if !request.wait_failed {
                self.apply_commit(&mut request);
            }
        }
    }

    pub(super) fn apply_commit(&mut self, request: &mut CommitRequest) {
        let incoming = &mut request.state;
        // Keep the replaced content until the commit state is fully applied.
        let _replaced_applied = self.current_presentation.clone();
        let _replaced_cached =
            std::mem::replace(&mut self.cached_presentation, request.presentation.take());
        self.needs_commit_surface = true;
        self.cached.full_damage |= self.cached.basic.mapping != incoming.basic.mapping
            || self
                .cached
                .buffer
                .as_ref()
                .zip(incoming.buffer.as_ref())
                .is_some_and(|(old, new)| old.size != new.size);
        let offset = Point::new(
            self.cached
                .basic
                .offset
                .x
                .saturating_add(incoming.basic.offset.x),
            self.cached
                .basic
                .offset
                .y
                .saturating_add(incoming.basic.offset.y),
        );
        self.cached.basic = incoming.basic.clone();
        self.cached.basic.offset = offset;
        if incoming.buffer.is_some() {
            if let Some(old) = self.cached_buffer.take() {
                old.buffer().on_detach(true);
            }
            self.cached_buffer = request.buffer.take();
            self.cached.buffer = incoming.buffer.take();
            if let Some(old) = self.cached.release.take() {
                if !incoming
                    .release
                    .as_ref()
                    .is_some_and(|r| Rc::ptr_eq(&old, r))
                {
                    old.signal(SyncFence::default());
                }
            }
            self.cached.acquire_fence = std::mem::take(&mut incoming.acquire_fence);
            self.cached.release = incoming.release.take();
        }
        incoming.acquire_fence.reset();
        if let Some(release) = incoming.release.take() {
            release.signal(SyncFence::default());
        }
        self.cached.damage += incoming.damage.clone();
        self.cached.buffer_damage += incoming.buffer_damage.clone();
        self.cached
            .frame_callbacks
            .append(&mut incoming.frame_callbacks);
        if !request.synchronized {
            self.apply_cached_state();
        }
    }

    pub(super) fn cached_attachment_pending(&self) -> bool {
        self.cached.buffer.is_some()
    }

    /// Apply the ready state of this surface when hierarchy synchronization permits it.
    pub fn apply_cached_state(&mut self) {
        if !self.needs_commit_surface {
            return;
        }
        self.needs_commit_surface = false;
        let _replaced = std::mem::replace(
            &mut self.current_presentation,
            self.cached_presentation.take(),
        );
        self.current.damage = self.damage_region();
        self.current.buffer_damage = Region::default();
        let old_size = self.content_size();
        let colors_changed =
            self.current.basic.color_description != self.cached.basic.color_description;
        let mapping_changed = self.current.basic.mapping != self.cached.basic.mapping;
        let offset = Point::new(
            self.current
                .basic
                .offset
                .x
                .saturating_add(self.cached.basic.offset.x),
            self.current
                .basic
                .offset
                .y
                .saturating_add(self.cached.basic.offset.y),
        );
        self.current.basic = self.cached.basic.clone();
        self.current.basic.offset = offset;
        self.cached.basic.offset = Point::default();
        if self.cached.buffer.is_some() {
            let incoming = self.cached_buffer.take();
            // Attach before detach; the cached storage claim is then transferred.
            if let Some(buffer) = &incoming {
                buffer.buffer().on_attach(false);
            }
            if let Some(outgoing) = self.buffer() {
                outgoing.buffer().on_detach(false);
            }
            if let Some(buffer) = &incoming {
                buffer.buffer().on_detach(true);
            }
            if let Some(buffer) = &incoming {
                buffer
                    .buffer()
                    .set_acquire_fence(std::mem::take(&mut self.cached.acquire_fence));
                if let Some(release) = self.cached.release.take() {
                    buffer.buffer().add_release(release);
                }
            } else if let Some(release) = self.cached.release.take() {
                release.signal(SyncFence::default());
            }
            self.cached.acquire_fence.reset();
            self.current.buffer = self.cached.buffer.take();
            if let Some(buffer) = &incoming {
                if !buffer.buffer().retains_client_storage() {
                    buffer.buffer().on_copy_queued();
                }
            }
            let replaced = std::mem::replace(&mut self.upload_buffer, incoming);
            self.texture_dirty.mark();
            if let Some(buffer) = replaced {
                if !buffer.buffer().retains_client_storage() {
                    buffer.buffer().on_copy_finished();
                }
            }
        }
        if mapping_changed || self.cached.full_damage {
            self.upload_all = true;
        } else if !self.upload_all {
            self.upload_damage += self.cached.buffer_damage.clone();
            for &rect in &self.cached.damage {
                self.upload_damage += Region::from(
                    self.mapping()
                        .surface_rect_to_buffer(self.buffer_size(), rect),
                );
            }
        }
        self.commit_damage = self.mapping().damage_region(
            self.buffer_size(),
            &self.cached.damage,
            &self.cached.buffer_damage,
        );
        self.current.damage += std::mem::take(&mut self.cached.damage);
        self.current.buffer_damage += std::mem::take(&mut self.cached.buffer_damage);
        self.current
            .frame_callbacks
            .append(&mut self.cached.frame_callbacks);
        if colors_changed
            || ((mapping_changed || self.cached.full_damage)
                && (!old_size.is_empty()
                    || self.mapping().crop.is_some()
                    || self.mapping().viewport.is_some()))
        {
            let geometry_damage = Region::from(Rect::from_origin_size(Point::default(), old_size))
                .united(&Region::from(Rect::from_origin_size(
                    Point::default(),
                    self.content_size(),
                )));
            self.current.damage += geometry_damage.clone();
            self.commit_damage += geometry_damage;
        }
        self.cached.full_damage = false;
        self.current.damage = self.damage_region();
        self.current.buffer_damage = Region::default();
        self.apply_background_blur_region();
        self.update_hit_test_region();
        if !self.has_contents() {
            self.current_presentation = None;
        }
    }

    pub fn set_external_input_region(&mut self, region: Option<Region>) {
        self.external_input_region = region;
        self.update_hit_test_region();
    }

    fn update_hit_test_region(&mut self) {
        let content = Region::from(Rect::from_origin_size(
            Point::default(),
            self.content_size(),
        ));
        self.local_hit_test_region = self
            .input_region()
            .map_or_else(|| content.clone(), |region| region.intersected(&content));
        if let Some(region) = &self.external_input_region {
            self.local_hit_test_region = self.local_hit_test_region.intersected(region);
        }
    }

    pub fn local_hit_test_region(&self) -> &Region {
        &self.local_hit_test_region
    }
    pub fn hit_test(&self, point: Point) -> bool {
        self.local_hit_test_region.contains(point)
    }
    pub fn is_fully_opaque(&self) -> bool {
        let size = self.content_size();
        !size.is_empty()
            && (self.buffer().is_some_and(|b| !b.format().has_alpha())
                || self
                    .opaque_region()
                    .contains_rect(Rect::from_origin_size(Point::default(), size)))
    }

    /// The same applied dirty bit consumed by begin_texture_update.
    /// Hidden deferred copies and null attachments also retain this debt.
    pub(super) fn texture_update_pending(&self) -> bool {
        self.texture_dirty.pending()
    }

    /// An applied attachment still owns a queued client-copy claim.
    /// Imported/direct buffers have independent storage lifetime and need
    /// no renderer acquisition merely to settle such a claim.
    pub(super) fn has_pending_copy_claim(&self) -> bool {
        self.texture_update_pending()
            && self
                .upload_buffer
                .as_ref()
                .is_some_and(|buffer| !buffer.buffer().retains_client_storage())
    }

    /// Original canDeferTextureUpload's buffer-only conditions. The actual
    /// scene node mapping/visibility is evaluated by the owning hierarchy.
    pub(super) fn can_defer_copy(&self) -> bool {
        self.texture_update_pending()
            && self.upload_buffer.as_ref().is_some_and(|buffer| {
                !buffer.buffer().retains_client_storage()
                    && buffer.buffer().attach_count() == 1
                    && !buffer.buffer().is_released()
            })
    }

    pub fn defer_texture_upload(&mut self) {
        self.upload_all = true;
        self.upload_damage = Region::default();
        self.current.damage = Region::default();
        self.current.buffer_damage = Region::default();
    }

    /// The state/lifetime portion of original updateTexture. Does not upload
    /// pixels itself. Only a new attachment makes released SHM eligible again.
    pub fn begin_texture_update(&mut self) -> TextureUpdate {
        if !self.texture_dirty.take() {
            return TextureUpdate::Unchanged;
        }
        self.current.damage = Region::default();
        self.current.buffer_damage = Region::default();
        let upload = self.upload_buffer.take();
        let copy_claim = upload
            .as_ref()
            .is_some_and(|b| !b.buffer().retains_client_storage());
        let Some(buffer) = upload.or_else(|| self.buffer()) else {
            return if self.has_contents() {
                TextureUpdate::Unchanged
            } else {
                TextureUpdate::Clear
            };
        };
        let damage = if std::mem::replace(&mut self.upload_all, false) {
            Region::from(Rect::from_origin_size(Point::default(), buffer.size()))
        } else {
            self.upload_damage.clone()
        };
        self.upload_damage = Region::default();
        TextureUpdate::Upload(UploadBuffer {
            buffer,
            damage,
            copy_claim,
        })
    }

    /// For nonzero generations the native scene supplies its effective visibility.
    /// Pass generation zero for the original manual frame-submit test path.
    pub fn frame_submitted(&mut self, generation: u64, effectively_visible: bool) {
        if generation != 0 && (!self.has_contents() || !effectively_visible) {
            return;
        }
        if self.current.frame_callbacks.is_empty() {
            return;
        }
        self.frame_generation = generation;
        self.in_flight_frame_callbacks
            .append(&mut self.current.frame_callbacks);
    }

    /// Callback-only pacing must not overwrite the generation of an in-flight render.
    pub(super) fn complete_current_frame_callbacks(&mut self, time_ms: u32) {
        for callback in std::mem::take(&mut self.current.frame_callbacks) {
            callback(Some(time_ms));
        }
    }

    pub fn frame_discarded(&mut self, generation: u64) {
        if generation != self.frame_generation {
            return;
        }
        self.in_flight_frame_callbacks
            .append(&mut self.current.frame_callbacks);
        self.current.frame_callbacks = std::mem::take(&mut self.in_flight_frame_callbacks);
    }

    pub fn frame_drawn(&mut self, time_ms: u32, generation: u64) {
        if generation != self.frame_generation {
            return;
        }
        for callback in std::mem::take(&mut self.in_flight_frame_callbacks) {
            callback(Some(time_ms));
        }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        self.held_commits.clear();
        for content in std::mem::take(&mut self.presentations) {
            if let Some(content) = content.upgrade() {
                content.complete(&PresentationResult::default());
            }
        }
        if let Some(buffer) = self.cached_buffer.take() {
            buffer.buffer().on_detach(true);
        }
        self.pending.cancel();
        self.cached.cancel();
        self.current.cancel();
        for callback in std::mem::take(&mut self.in_flight_frame_callbacks) {
            callback(None);
        }
        if let Some(buffer) = self.buffer() {
            buffer.buffer().on_detach(false);
        }
        if let Some(buffer) = self.upload_buffer.take() {
            if !buffer.buffer().retains_client_storage() {
                buffer.buffer().on_copy_finished();
            }
        }
    }
}

#[cfg(test)]
mod commit_wait_tests {
    use super::*;
    use std::{io::Write, os::unix::net::UnixStream};

    #[test]
    fn receipt_retires_completed_members_only_from_the_private_wait_set() {
        use crate::compositor::shell_buffer::ShellBitmapBuffer;
        use lawn_toolkit::ui::bitmap::{Bitmap, Format};

        let (first, mut first_signal) = UnixStream::pair().unwrap();
        let (second, second_signal) = UnixStream::pair().unwrap();
        let acquire = SyncFence::merge(vec![
            SyncFence::new(first.into()),
            SyncFence::new(second.into()),
        ]);
        first_signal.write_all(&[1]).unwrap();
        let mut surface = Surface::default();
        let buffer: Rc<dyn SurfaceBuffer> =
            ShellBitmapBuffer::new(Bitmap::new(1, 1, Format::Argb32Premultiplied));
        surface.attach(Some(&buffer), Point::default());
        surface.set_acquire_fence(acquire);

        let mut request = surface.take_commit_request(true);
        assert_eq!(request.fences().count(), 1);
        assert_eq!(request.state.acquire_fence.watch_fds().count(), 2);
        assert!(!request.is_ready());
        assert!(!request.wait_failed);

        drop(second_signal);
        assert!(request.is_ready());
        assert!(request.wait_failed);
    }
}
