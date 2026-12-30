// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.

//! Original BackdropFilter scratch/kept caches and GPU blur/glass draw.
#![allow(unsafe_code)]
use super::{
    backdrop_capture::BackdropCapture,
    damage::{BackdropFootprint, K_GAUSSIAN_MAX_REACH, backdrop_quality},
    egl_context::EglContext,
    egl_renderer::EglRenderer,
    gaussian_kernel::{set_gaussian_clamp, set_gaussian_kernel},
    gl_program::{GlProgram, clipped_fragment, fragment_precision_defines},
    gl_render_pass::BackdropSource,
    gl_texture::{GlTexture, owned_backdrop_bytes},
    glass::{BackdropItem, GlassParams, GlassRim},
    renderer::{Color, KeptBackdrop, Renderer, opaque_backdrop},
    rounded_shape::{RoundedShape, continuous_corners},
    shaders,
    shape_mask::{ShapeRaster, rasterize_shape},
    texture::{PixelFormat, Texture, labelled},
};
use glow::HasContext;
use lawn_toolkit::base::{event_loop::EventLoop, timer::Timer};
use lawn_toolkit::{
    base::geometry::{Point, PointF, Rect, RectF, Size},
    ui::path::Path,
};
use std::{
    cell::RefCell,
    collections::VecDeque,
    rc::Rc,
    time::{Duration, Instant},
};

const CACHED_SIZES: usize = 8;
const SCRATCH_STEP: i32 = 64;
const UNUSED_FRAMES: u64 = 60;
const OPAQUE_SIDE: i32 = 8;

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct User {
    scope: u64,
    owner: u64,
}
impl User {
    fn scoped(self) -> bool {
        self.scope != 0 && self.owner != 0
    }
}
#[derive(Default)]
struct Users {
    users: Vec<User>,
    anonymous: bool,
}
#[derive(Clone, Copy, PartialEq)]
struct FrostKey {
    size: Size,
    sigma: f32,
}

#[derive(Default)]
struct FrostResult {
    valid: Option<FrostKey>,
    texture: Option<Box<dyn Texture>>,
}
impl FrostResult {
    fn bytes(&self) -> u64 {
        owned_backdrop_bytes(self.texture.as_deref())
    }
    fn invalidate(&mut self) {
        self.valid = None;
    }
}

#[derive(Default)]
struct BackdropResult {
    base: Option<Box<dyn Texture>>,
    frost: FrostResult,
}
impl BackdropResult {
    // Frost derives from the content of this base's capture. Start a new
    // content generation before mutating it, even when frost is not drawn.
    fn base_for_write(&mut self) -> &mut Option<Box<dyn Texture>> {
        self.frost.invalidate();
        &mut self.base
    }
    fn bytes(&self) -> u64 {
        owned_backdrop_bytes(self.base.as_deref()) + self.frost.bytes()
    }
}

/// Private transient images. All four frost passes are ordered in the
/// renderer's context; the last pass reads `temp` into a distinct retained
/// result. None of these intermediate images escapes to another consumer.
struct FrostScratch {
    wide_size: Size,
    size: Size,
    used: u64,
    wide: Option<Box<dyn Texture>>,
    reduced: Option<Box<dyn Texture>>,
    temp: Option<Box<dyn Texture>>,
}
impl FrostScratch {
    fn bytes(&self) -> u64 {
        owned_backdrop_bytes(self.wide.as_deref())
            + owned_backdrop_bytes(self.reduced.as_deref())
            + owned_backdrop_bytes(self.temp.as_deref())
    }
}
fn frost_scratch(
    pool: &mut VecDeque<FrostScratch>,
    wide_size: Size,
    size: Size,
    frame: u64,
) -> &mut FrostScratch {
    if let Some(i) = pool
        .iter()
        .position(|s| s.wide_size == wide_size && s.size == size)
    {
        let entry = pool.remove(i).unwrap();
        pool.push_front(entry);
    } else {
        if pool.len() == CACHED_SIZES {
            pool.pop_back();
        }
        pool.push_front(FrostScratch {
            wide_size,
            size,
            used: frame,
            wide: None,
            reduced: None,
            temp: None,
        });
    }
    let entry = pool.front_mut().unwrap();
    entry.used = frame;
    entry
}
struct Scratch {
    coverage: Size,
    size: Size,
    used: u64,
    capture: BackdropCapture,
    temp: Option<Box<dyn Texture>>,
    result: BackdropResult,
    users: Users,
}
impl Scratch {
    fn bytes(&self) -> u64 {
        self.capture.bytes() + owned_backdrop_bytes(self.temp.as_deref()) + self.result.bytes()
    }

    fn new(coverage: Size, size: Size) -> Self {
        Self {
            coverage,
            size,
            used: 0,
            capture: BackdropCapture::default(),
            temp: None,
            result: BackdropResult::default(),
            users: Users::default(),
        }
    }
}
struct Mask {
    shape: Path,
    raster: ShapeRaster,
    used: u64,
    texture: Box<dyn Texture>,
    id: u64,
    anonymous: bool,
}
struct Kept {
    user: User,
    coverage: Rect,
    reduced: Size,
    allocated: Size,
    sigma: f32,
    changed: Rect,
    drawn: bool,
    mask_id: u64,
    used: u64,
    result: BackdropResult,
}
impl Kept {
    fn new(user: User) -> Self {
        Self {
            user,
            coverage: Rect::default(),
            reduced: Size::default(),
            allocated: Size::default(),
            sigma: 0.,
            changed: Rect::default(),
            drawn: false,
            mask_id: 0,
            used: 0,
            result: BackdropResult::default(),
        }
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BackdropHolding {
    pub scratch: usize,
    pub masks: usize,
    pub kept: usize,
}
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct BackdropMemoryStats {
    pub scratch_bytes: u64,
    pub mask_bytes: u64,
    pub kept_bytes: u64,
    pub opaque_bytes: u64,
    pub scratch_cap_bytes: u64,
    pub frame_scratch_bytes: u64,
    pub frame_protected_overage_bytes: u64,
    pub frame_cap_evictions: u64,
    pub frame_cap_evicted_bytes: u64,
    pub cap_evictions: u64,
    pub cap_evicted_bytes: u64,
}

pub(super) struct BackdropFilter {
    context: Rc<EglContext>,
    blur_program: GlProgram,
    mask_program: GlProgram,
    glass_program: GlProgram,
    frame: u64,
    next_mask_id: u64,
    scratch: VecDeque<Scratch>,
    frost_scratch: VecDeque<FrostScratch>,
    memory: BackdropMemoryStats,
    masks: VecDeque<Mask>,
    kept: VecDeque<Kept>,
    may_hold_unshown: bool,
    opaque: Option<Box<dyn Texture>>,
    opaque_color: Color,
    drawing: bool,
    release_delay: Duration,
    release_deadline: Option<(Instant, u64)>,
    release_timer: Option<Rc<Timer>>,
}
fn has_kept(kept: &VecDeque<Kept>, user: User) -> bool {
    kept.iter().any(|entry| entry.user == user)
}
fn fits_kept(kept: &VecDeque<Kept>, entry: &Scratch) -> bool {
    entry.users.anonymous
        || kept.iter().any(|k| {
            k.allocated == entry.size
                && (entry.coverage.is_empty() || entry.coverage == k.coverage.size())
                && entry.users.users.contains(&k.user)
        })
}
fn add_user(kept: &VecDeque<Kept>, users: &mut Users, user: User) {
    if users.anonymous {
        return;
    }
    if !user.scoped() {
        users.anonymous = true;
        users.users.clear();
        return;
    }
    users
        .users
        .retain(|&other| other == user || has_kept(kept, other));
    if !users.users.contains(&user) {
        users.users.push(user);
    }
}
impl BackdropFilter {
    pub(super) fn initialize(
        context: &Rc<EglContext>,
        override_fragment: Option<&str>,
    ) -> Option<Self> {
        let blur_fragment = format!(
            "{}{}",
            fragment_precision_defines(context),
            shaders::BLUR_FRAGMENT_SHADER
        );
        let mask_fragment = clipped_fragment(context, shaders::BLUR_MASK_FRAGMENT_SHADER, "");
        let glass_fragment = clipped_fragment(context, shaders::GLASS_FRAGMENT_SHADER, "");
        let make = |fragment: &str| {
            GlProgram::create(
                context.clone(),
                shaders::TEXTURE_VERTEX_SHADER,
                override_fragment.unwrap_or(fragment),
            )
            .ok()
        };
        Some(Self {
            context: context.clone(),
            blur_program: make(&blur_fragment)?,
            mask_program: make(&mask_fragment)?,
            glass_program: make(&glass_fragment)?,
            frame: 0,
            next_mask_id: 1,
            scratch: VecDeque::new(),
            frost_scratch: VecDeque::new(),
            memory: BackdropMemoryStats::default(),
            masks: VecDeque::new(),
            kept: VecDeque::new(),
            may_hold_unshown: false,
            opaque: None,
            opaque_color: Color::default(),
            drawing: false,
            release_delay: Duration::from_secs(5),
            release_deadline: None,
            release_timer: None,
        })
    }
    pub(super) fn reset_textures(&mut self) {
        self.opaque = None;
        self.scratch.clear();
        self.frost_scratch.clear();
        self.masks.clear();
        self.kept.clear();
        self.may_hold_unshown = false;
        self.release_deadline = None;
        if let Some(timer) = &self.release_timer {
            timer.stop();
        }
    }
    pub(super) fn frame_ended(&mut self) {
        self.drawing = false;
        self.frame += 1;
        let frame = self.frame;
        self.scratch.retain(|e| frame - e.used <= UNUSED_FRAMES);
        self.frost_scratch
            .retain(|e| frame - e.used <= UNUSED_FRAMES);
        self.masks.retain(|e| frame - e.used <= UNUSED_FRAMES);
        let old = self.kept.len();
        self.kept.retain(|e| frame - e.used <= UNUSED_FRAMES);
        self.may_hold_unshown |= self.kept.len() != old;
        self.trim_scratch_cache();
    }
    fn scratch_bytes(&self) -> u64 {
        self.scratch.iter().map(Scratch::bytes).sum::<u64>()
            + self
                .frost_scratch
                .iter()
                .map(FrostScratch::bytes)
                .sum::<u64>()
    }
    pub(super) fn set_scratch_cache_cap(&mut self, bytes: u64) {
        self.memory.scratch_cap_bytes = bytes;
    }
    pub(super) fn memory_stats(&self) -> BackdropMemoryStats {
        BackdropMemoryStats {
            scratch_bytes: self.scratch_bytes(),
            mask_bytes: self
                .masks
                .iter()
                .map(|mask| owned_backdrop_bytes(Some(mask.texture.as_ref())))
                .sum(),
            kept_bytes: self.kept.iter().map(|entry| entry.result.bytes()).sum(),
            opaque_bytes: owned_backdrop_bytes(self.opaque.as_deref()),
            ..self.memory
        }
    }
    fn trim_scratch_cache(&mut self) {
        let mut bytes = self.scratch_bytes();
        let limit = self.memory.scratch_cap_bytes;
        self.memory.frame_cap_evictions = 0;
        self.memory.frame_cap_evicted_bytes = 0;
        // The transient frost pool has no retained users. Prefer retiring its
        // older sets under the scratch budget.
        for index in (0..self.frost_scratch.len()).rev() {
            if limit == 0 || bytes <= limit {
                break;
            }
            if self.frame - self.frost_scratch[index].used <= 2 {
                continue;
            }
            let removed = self.frost_scratch.remove(index).unwrap().bytes();
            bytes -= removed;
            self.memory.frame_cap_evictions += 1;
            self.memory.frame_cap_evicted_bytes += removed;
        }
        // Preserve recent sets and retained users on any (even idle) output,
        // plus anonymous draws. A protected overage is intentional.
        for index in (0..self.scratch.len()).rev() {
            if limit == 0 || bytes <= limit {
                break;
            }
            let entry = &self.scratch[index];
            if self.frame - entry.used <= 2 || fits_kept(&self.kept, entry) {
                continue;
            }
            let removed = self.scratch.remove(index).unwrap().bytes();
            bytes -= removed;
            self.memory.frame_cap_evictions += 1;
            self.memory.frame_cap_evicted_bytes += removed;
        }
        self.memory.frame_scratch_bytes = bytes;
        self.memory.frame_protected_overage_bytes = if limit == 0 {
            0
        } else {
            bytes.saturating_sub(limit)
        };
        self.memory.cap_evictions += self.memory.frame_cap_evictions;
        self.memory.cap_evicted_bytes += self.memory.frame_cap_evicted_bytes;
    }
    pub(super) fn set_drawing(&mut self, drawing: bool) {
        self.drawing = drawing;
    }
    pub(super) fn set_release_delay(&mut self, delay: Duration) {
        self.release_delay = delay;
    }
    pub(super) fn release_deadline(&self) -> Option<Instant> {
        self.release_deadline.map(|e| e.0)
    }
    pub(super) fn schedule_release(filter: &Rc<RefCell<Self>>) {
        let mut f = filter.borrow_mut();
        if !f.may_hold_unshown || f.release_deadline.is_some() {
            return;
        }
        if f.release_timer.is_none() {
            if let Some(ev) = crate::core::main_loop::main_loop().or_else(EventLoop::current) {
                let timer = Timer::new(&ev);
                timer.set_single_shot(true);
                let weak = Rc::downgrade(filter);
                timer.on_timeout(move |_| {
                    if let Some(filter) = weak.upgrade() {
                        filter.borrow_mut().service_release(Instant::now());
                    }
                });
                f.release_timer = Some(timer);
            }
        }
        f.arm_release(Instant::now());
    }
    fn arm_release(&mut self, now: Instant) {
        self.release_deadline = Some((now + self.release_delay, self.frame));
        if let Some(timer) = &self.release_timer {
            let _ = timer.start_with(self.release_delay);
        }
    }
    pub(super) fn service_release(&mut self, now: Instant) {
        let Some((deadline, frames)) = self.release_deadline else {
            return;
        };
        if now < deadline {
            // Timerfd dispatch and a manual event-loop wake can be a few
            // ticks before the stored deadline; preserve the original wait.
            if let Some(timer) = &self.release_timer {
                let _ = timer.start_with(deadline.saturating_duration_since(now));
            }
            return;
        }
        if !self.may_hold_unshown {
            self.release_deadline = None;
            return;
        }
        if self.drawing || self.frame != frames {
            self.arm_release(now);
            return;
        }
        let context = self.context.clone();
        if let Ok(_current) = context.scoped_current() {
            self.release_unshown();
        }
        self.release_deadline = None;
        if let Some(timer) = &self.release_timer {
            timer.stop();
        }
    }
    pub(super) fn holding(&self) -> BackdropHolding {
        BackdropHolding {
            scratch: self.scratch.len() + self.frost_scratch.len(),
            masks: self.masks.len(),
            kept: self.kept.len(),
        }
    }
    pub(super) fn release_unshown(&mut self) {
        let kept = &self.kept;
        self.scratch.retain(|entry| fits_kept(kept, entry));
        self.frost_scratch.clear();
        self.masks
            .retain(|mask| mask.anonymous || kept.iter().any(|k| k.mask_id == mask.id));
        self.may_hold_unshown = false;
    }
    pub(super) fn keeps(&self, scope: u64, owner: u64) -> bool {
        self.kept.iter().any(|e| {
            e.user == User { scope, owner }
                && e.result.base.is_some()
                && !e.coverage.is_empty()
                && e.changed.is_empty()
        })
    }
    pub(super) fn kept_change(&self, scope: u64, owner: u64) -> Option<Rect> {
        self.kept
            .iter()
            .find(|e| {
                e.user == User { scope, owner }
                    && e.result.base.is_some()
                    && !e.drawn
                    && !e.coverage.is_empty()
            })
            .map(|e| e.changed)
    }
    pub(super) fn begin_pass(&mut self, scope: u64, kept: &[KeptBackdrop]) {
        let find = |owner| kept.iter().find(|e| e.owner == owner);
        let old = self.kept.len();
        self.kept.retain(|e| {
            e.user.scope != scope || (find(e.user.owner).is_some() && e.changed.is_empty())
        });
        self.may_hold_unshown |= old != self.kept.len();
        for e in &mut self.kept {
            if e.user.scope != scope {
                continue;
            }
            let backdrop = find(e.user.owner).expect("kept owner");
            if backdrop.stale {
                e.coverage = Rect::default();
                e.result.frost.invalidate();
            }
            e.changed = backdrop.changed;
            e.drawn = false;
            e.used = self.frame;
        }
    }
    fn scratch_index(&mut self, user: User, coverage: Size, size: Size, exact: bool) -> usize {
        let mut found = self
            .scratch
            .iter()
            .position(|e| e.coverage == coverage && e.size == size);
        if coverage.is_empty() && !exact {
            let area = |s: Size| i64::from(s.width) * i64::from(s.height);
            for (i, e) in self.scratch.iter().enumerate() {
                if !e.coverage.is_empty()
                    || e.size.width < size.width
                    || e.size.height < size.height
                {
                    continue;
                }
                if found.is_none_or(|j| area(e.size) < area(self.scratch[j].size)) {
                    found = Some(i);
                }
            }
        }
        if let Some(index) = found {
            let entry = self.scratch.remove(index).unwrap();
            self.scratch.push_front(entry);
        } else {
            if self.scratch.len() == CACHED_SIZES {
                self.scratch.pop_back();
            }
            self.scratch.push_front(Scratch::new(coverage, size));
            if self
                .kept
                .iter()
                .any(|e| e.user == user && !e.allocated.is_empty())
            {
                self.may_hold_unshown = true;
            }
        }
        self.scratch[0].used = self.frame;
        add_user(&self.kept, &mut self.scratch[0].users, user);
        0
    }
    fn kept_index(&mut self, user: User, opaque: bool, original: User) -> Option<usize> {
        if opaque && original.scoped() {
            let old = self.kept.len();
            self.kept.retain(|e| e.user != original);
            self.may_hold_unshown |= old != self.kept.len();
        }
        if !user.scoped() {
            return None;
        }
        let index = match self.kept.iter().position(|e| e.user == user) {
            None => {
                self.kept.push_front(Kept::new(user));
                0
            }
            Some(i) if !self.kept[i].drawn => i,
            Some(_) => return None,
        };
        self.kept[index].drawn = true;
        self.kept[index].used = self.frame;
        Some(index)
    }
}
fn source_rect(source: &BackdropSource) -> Rect {
    Rect::from_origin_size(
        Point::new(
            source.offset.x.round() as i32,
            source.offset.y.round() as i32,
        ),
        source.oriented(),
    )
}
fn mask_index(
    masks: &mut VecDeque<Mask>,
    next: &mut u64,
    frame: u64,
    renderer: &mut EglRenderer,
    shape: Path,
    raster: ShapeRaster,
) -> Option<usize> {
    if let Some(i) = masks
        .iter()
        .position(|e| e.raster == raster && e.shape == shape)
    {
        let e = masks.remove(i).unwrap();
        masks.push_front(e);
    } else {
        let image = rasterize_shape(&shape, &raster);
        let texture = labelled(
            renderer.create_owned_texture(
                image.size(),
                image.bits(),
                image.stride() as i32,
                PixelFormat::Rgba8888,
            ),
            "glass mask",
        )?;
        if masks.len() == CACHED_SIZES {
            masks.pop_back();
        }
        masks.push_front(Mask {
            shape,
            raster,
            used: 0,
            texture,
            id: *next,
            anonymous: false,
        });
        *next += 1;
    }
    masks[0].used = frame;
    Some(0)
}
fn draw_quad(
    renderer: &EglRenderer,
    program: &GlProgram,
    input: &dyn Texture,
    target: RectF,
    inverted: bool,
    share: [f32; 2],
) {
    let Some(texture) = input.downcast_ref::<GlTexture>() else {
        return;
    };
    let gl = renderer.context().gl().expect("active backdrop context");
    let [u, v] = share;
    let uv = if inverted {
        [0., 1., u, 1., 0., 1. - v, u, 1. - v]
    } else {
        [0., 0., u, 0., 0., v, u, v]
    };
    unsafe {
        gl.active_texture(glow::TEXTURE0);
        gl.bind_texture(glow::TEXTURE_2D, Some(texture.name()));
        gl.uniform_1_i32(program.uniform("uTexture").as_ref(), 0);
    }
    renderer.draw_arrays(
        gl,
        &renderer.quad_rect(target),
        Some(&uv),
        None,
        glow::TRIANGLE_STRIP,
    );
    unsafe {
        gl.bind_texture(glow::TEXTURE_2D, None);
    }
}
fn filter(
    renderer: &mut EglRenderer,
    program: &GlProgram,
    input: &dyn Texture,
    result: &mut Option<Box<dyn Texture>>,
    coverage: Rect,
    reduced: Size,
    allocated: Size,
    sigma: f32,
    horizontal: bool,
    repaint: Rect,
) -> bool {
    let context = renderer.context().clone();
    let gl = context.gl().expect("active backdrop context");
    let texels = Rect::new(
        0,
        allocated.height - reduced.height,
        reduced.width,
        reduced.height,
    );
    let used = [
        reduced.width as f32 / allocated.width as f32,
        reduced.height as f32 / allocated.height as f32,
    ];
    renderer.render_to_texture(result, Rect::from(allocated), repaint, |r| {
        unsafe {
            gl.use_program(program.name());
            gl.disable(glow::BLEND);
        }
        let scaled = sigma
            * if horizontal {
                reduced.width as f32 / coverage.width() as f32
            } else {
                reduced.height as f32 / coverage.height() as f32
            };
        set_gaussian_kernel(
            gl,
            program,
            scaled,
            if horizontal {
                1. / allocated.width as f32
            } else {
                0.
            },
            if horizontal {
                0.
            } else {
                1. / allocated.height as f32
            },
            K_GAUSSIAN_MAX_REACH,
        );
        set_gaussian_clamp(gl, program, texels, allocated);
        draw_quad(
            r,
            program,
            input,
            RectF::from(Rect::from(reduced)),
            true,
            used,
        );
    })
}
/// Full capture is only populated after an unbounded capture pass. A
/// regional base update does not produce a complete raw source; recompute
/// from the already-filtered base in that case, as on a warm cache miss.
enum FrostInput<'a> {
    FullCapture(&'a GlTexture),
    FilteredBase(&'a GlTexture),
}
impl FrostInput<'_> {
    fn texture(&self) -> &GlTexture {
        match self {
            Self::FullCapture(texture) | Self::FilteredBase(texture) => texture,
        }
    }
}

/// Source aura frost: prefilter while reducing horizontally and vertically,
/// then the residual separable Gaussian at the smaller size.
fn blur_frost(
    renderer: &mut EglRenderer,
    program: &GlProgram,
    frost: &mut FrostResult,
    pool: &mut VecDeque<FrostScratch>,
    frame: u64,
    input: FrostInput<'_>,
    allocated: Size,
    texels: Rect,
    used: [f32; 2],
    reduced: Size,
    texel_sigma: f32,
) -> Option<GlTexture> {
    let factor = 2.max((texel_sigma / 6.).ceil() as i32);
    let size = Size::new(
        1.max((reduced.width + factor - 1) / factor),
        1.max((reduced.height + factor - 1) / factor),
    );
    let key = FrostKey {
        size,
        sigma: texel_sigma,
    };
    if frost.valid == Some(key) {
        return frost
            .texture
            .as_deref()?
            .downcast_ref::<GlTexture>()
            .cloned();
    }
    frost.invalidate();
    let prefilter = factor as f32 / 2.;
    let rest = (texel_sigma * texel_sigma - prefilter * prefilter)
        .max(0.)
        .sqrt()
        / factor as f32;
    let wide = Size::new(size.width, reduced.height);
    let scratch = frost_scratch(pool, wide, size, frame);
    let context = renderer.context().clone();
    let gl = context.gl()?;
    let pass = |renderer: &mut EglRenderer,
                input: &dyn Texture,
                input_size: Size,
                input_texels: Rect,
                share: [f32; 2],
                output: &mut Option<Box<dyn Texture>>,
                output_size: Size,
                pass_sigma: f32,
                horizontal: bool| {
        renderer.render_to_texture(output, Rect::from(output_size), Rect::default(), |r| {
            unsafe {
                gl.use_program(program.name());
                gl.disable(glow::BLEND);
            }
            set_gaussian_kernel(
                gl,
                program,
                pass_sigma,
                if horizontal {
                    1. / input_size.width as f32
                } else {
                    0.
                },
                if horizontal {
                    0.
                } else {
                    1. / input_size.height as f32
                },
                K_GAUSSIAN_MAX_REACH,
            );
            set_gaussian_clamp(gl, program, input_texels, input_size);
            draw_quad(
                r,
                program,
                input,
                RectF::from(Rect::from(output_size)),
                true,
                share,
            );
        })
    };
    if !pass(
        renderer,
        input.texture(),
        allocated,
        texels,
        used,
        &mut scratch.wide,
        wide,
        prefilter,
        true,
    ) || !pass(
        renderer,
        scratch.wide.as_deref()?,
        wide,
        Rect::from(wide),
        [1., 1.],
        &mut scratch.reduced,
        size,
        prefilter,
        false,
    ) || !pass(
        renderer,
        scratch.reduced.as_deref()?,
        size,
        Rect::from(size),
        [1., 1.],
        &mut scratch.temp,
        size,
        rest,
        true,
    ) || !pass(
        renderer,
        scratch.temp.as_deref()?,
        size,
        Rect::from(size),
        [1., 1.],
        &mut frost.texture,
        size,
        rest,
        false,
    ) {
        return None;
    }
    if renderer.frame_failed() || context.observed_loss() {
        return None;
    }
    frost.valid = Some(key);
    frost
        .texture
        .as_deref()?
        .downcast_ref::<GlTexture>()
        .cloned()
}
fn sample_rect(
    gl: &glow::Context,
    program: &GlProgram,
    rect: RectF,
    coverage: Rect,
    share: [f32; 2],
) {
    unsafe {
        gl.uniform_4_f32(
            program.uniform("uSampleRect").as_ref(),
            (rect.x() - coverage.x() as f64) as f32 / coverage.width() as f32 * share[0],
            (rect.y() - coverage.y() as f64) as f32 / coverage.height() as f32 * share[1],
            rect.width() as f32 / coverage.width() as f32 * share[0],
            rect.height() as f32 / coverage.height() as f32 * share[1],
        );
    }
}
fn draw_items(
    renderer: &mut EglRenderer,
    gl: &glow::Context,
    mask_program: &GlProgram,
    program: &GlProgram,
    result: &GlTexture,
    frosted: Option<&GlTexture>,
    frost_size: Size,
    glass: &GlassParams,
    scale: f64,
    items: &[BackdropItem],
    target: &BackdropSource,
    bounds: Rect,
    coverage: Rect,
    scissor: Rect,
    texels: Rect,
    allocated: Size,
    used: [f32; 2],
    opaque: bool,
    saved: &[RoundedShape],
) {
    let target_rect = source_rect(target);
    let spread = (glass.aura_spread as f64 * scale) as f32;
    if spread > 0. && !opaque {
        let mut aura_rects = Vec::with_capacity(24 * 4);
        let mut aura_params = Vec::with_capacity(24 * 2);
        for item in items {
            if aura_params.len() / 2 >= 24 {
                break;
            }
            let opacity = item.opacity.clamp(0., 1.) * glass.aura_opacity.clamp(0., 1.);
            if opacity <= 0.001 || item.rect.is_empty() {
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
            let radius = item
                .radius
                .clamp(0., visible.width().min(visible.height()) * 0.5);
            aura_rects.extend([
                (visible.x() - bounds.x() as f64) as f32,
                (visible.y() - bounds.y() as f64) as f32,
                visible.width() as f32,
                visible.height() as f32,
            ]);
            aura_params.extend([radius as f32, opacity]);
        }
        let mut count = aura_params.len() / 2;
        if glass.aura_joined && count > 1 {
            let mut left = aura_rects[0];
            let mut top = aura_rects[1];
            let mut right = left + aura_rects[2];
            let mut bottom = top + aura_rects[3];
            let mut radius = aura_params[0];
            let mut opacity = aura_params[1];
            for i in 1..count {
                left = left.min(aura_rects[i * 4]);
                top = top.min(aura_rects[i * 4 + 1]);
                right = right.max(aura_rects[i * 4] + aura_rects[i * 4 + 2]);
                bottom = bottom.max(aura_rects[i * 4 + 1] + aura_rects[i * 4 + 3]);
                radius = radius.max(aura_params[i * 2]);
                opacity = opacity.max(aura_params[i * 2 + 1]);
            }
            aura_rects = vec![left, top, right - left, bottom - top];
            aura_params = vec![radius, opacity];
            count = 1;
        }
        if count > 0 {
            let aura_source = frosted.unwrap_or(result);
            let aura_share = if frosted.is_some() { [1., 1.] } else { used };
            unsafe {
                gl.use_program(mask_program.name());
            }
            renderer.state.replace_rounded_clips(saved.to_vec());
            renderer.apply_rounded_clip(gl, mask_program);
            if frosted.is_some() {
                set_gaussian_clamp(gl, mask_program, Rect::from(frost_size), frost_size);
            } else {
                set_gaussian_clamp(gl, mask_program, texels, allocated);
            }
            sample_rect(gl, mask_program, RectF::from(bounds), coverage, aura_share);
            let ta = glass.aura_tint[3].clamp(0., 1.);
            unsafe {
                gl.uniform_2_f32(
                    mask_program.uniform("uSize").as_ref(),
                    bounds.width() as f32,
                    bounds.height() as f32,
                );
                gl.uniform_1_f32(mask_program.uniform("uRadius").as_ref(), 0.);
                gl.uniform_1_f32(
                    mask_program.uniform("uOpacity").as_ref(),
                    glass.opacity.clamp(0., 1.),
                );
                gl.uniform_1_f32(mask_program.uniform("uHasShape").as_ref(), 0.);
                gl.uniform_4_f32(
                    mask_program.uniform("uFillTint").as_ref(),
                    glass.aura_tint[0] * ta,
                    glass.aura_tint[1] * ta,
                    glass.aura_tint[2] * ta,
                    ta,
                );
                gl.uniform_1_f32(mask_program.uniform("uFillMode").as_ref(), 0.);
                gl.uniform_4_f32(mask_program.uniform("uFillColor").as_ref(), 0., 0., 0., 0.);
                gl.uniform_1_i32(mask_program.uniform("uAuraCount").as_ref(), count as i32);
                gl.uniform_1_f32(mask_program.uniform("uAuraSpread").as_ref(), spread);
                gl.uniform_4_f32_slice(mask_program.uniform("uAuraRects").as_ref(), &aura_rects);
                gl.uniform_2_f32_slice(mask_program.uniform("uAuraParams").as_ref(), &aura_params);
            }
            draw_quad(
                renderer,
                mask_program,
                aura_source,
                RectF::from(bounds),
                false,
                [1., 1.],
            );
            unsafe {
                gl.uniform_1_i32(mask_program.uniform("uAuraCount").as_ref(), 0);
                gl.use_program(program.name());
            }
        }
    }
    unsafe {
        gl.uniform_1_f32(program.uniform("uHasShape").as_ref(), 0.);
    }
    let item_frost = if glass.items_read_aura { frosted } else { None };
    let item_source = item_frost.unwrap_or(result);
    let item_share = if item_frost.is_some() { [1., 1.] } else { used };
    if item_frost.is_some() {
        set_gaussian_clamp(gl, program, Rect::from(frost_size), frost_size);
        unsafe {
            gl.uniform_2_f32(
                program.uniform("uBackdropSize").as_ref(),
                frost_size.width as f32,
                frost_size.height as f32,
            );
        }
    }
    for item in items {
        let opacity = (glass.opacity * item.opacity).clamp(0., 1.);
        if opacity <= 0.001 || item.rect.is_empty() {
            continue;
        }
        let mut item_scissor = scissor;
        if !item.clip.is_empty() {
            item_scissor = item_scissor.intersected(
                target.framebuffer_rect(item.clip.to_enclosing_rect().intersected(target_rect)),
            );
        }
        if item_scissor
            .intersected(target.framebuffer_rect(item.rect.to_enclosing_rect()))
            .is_empty()
        {
            continue;
        }
        unsafe {
            gl.scissor(
                item_scissor.x(),
                item_scissor.y(),
                item_scissor.width().max(0),
                item_scissor.height().max(0),
            );
        }
        let radius = item
            .radius
            .clamp(0., item.rect.width().min(item.rect.height()) * 0.5);
        renderer.state.replace_rounded_clips(saved.to_vec());
        if glass.enabled {
            renderer.push_rounded_clip(RoundedShape {
                bounds: item.rect,
                radius,
                ..Default::default()
            });
            apply_glass_material(
                gl,
                program,
                item.material_override().unwrap_or(glass),
                coverage.size(),
                scale,
            );
        }
        renderer.apply_rounded_clip(gl, program);
        if item.circular {
            unsafe {
                gl.uniform_1_f32(program.uniform("uContinuousCorners").as_ref(), 0.);
            }
        }
        sample_rect(gl, program, item.rect, coverage, item_share);
        unsafe {
            gl.uniform_2_f32(
                program.uniform("uSize").as_ref(),
                item.rect.width() as f32,
                item.rect.height() as f32,
            );
            gl.uniform_1_f32(program.uniform("uRadius").as_ref(), radius as f32);
            gl.uniform_1_f32(program.uniform("uOpacity").as_ref(), opacity);
            if glass.enabled {
                gl.uniform_4_f32(
                    program.uniform("uLens").as_ref(),
                    0.,
                    0.,
                    item.rect.width() as f32,
                    item.rect.height() as f32,
                );
            }
        }
        draw_quad(renderer, program, item_source, item.rect, false, [1., 1.]);
        if item.circular {
            unsafe {
                gl.uniform_1_f32(
                    program.uniform("uContinuousCorners").as_ref(),
                    f32::from(continuous_corners()),
                );
            }
        }
    }
}
fn apply_glass_material(
    gl: &glow::Context,
    program: &GlProgram,
    glass: &GlassParams,
    coverage: Size,
    scale: f64,
) {
    let uniform = |name| program.uniform(name);
    unsafe {
        gl.uniform_2_f32(
            uniform("uCoverage").as_ref(),
            coverage.width as f32,
            coverage.height as f32,
        );
        gl.uniform_1_f32(
            uniform("uBevel").as_ref(),
            (glass.bevel.max(0.) as f64 * scale) as f32,
        );
        gl.uniform_1_f32(
            uniform("uDepth").as_ref(),
            (glass.depth.max(0.) as f64 * scale) as f32,
        );
        gl.uniform_1_f32(uniform("uEta").as_ref(), 1. / glass.ior.max(1.001));
        gl.uniform_1_f32(uniform("uProfile").as_ref(), glass.profile.max(1.01));
        gl.uniform_1_f32(
            uniform("uDisplacement").as_ref(),
            (glass.displacement as f64 * scale) as f32,
        );
        gl.uniform_1_f32(uniform("uChroma").as_ref(), glass.chroma.clamp(0., 1.));
        let angle = (glass.light_angle as f64 * std::f64::consts::PI / 180.) as f32;
        let light = [angle.cos(), angle.sin(), 0.38];
        let length = (light[0] * light[0] + light[1] * light[1] + light[2] * light[2]).sqrt();
        gl.uniform_3_f32(
            uniform("uLight").as_ref(),
            light[0] / length,
            light[1] / length,
            light[2] / length,
        );
        gl.uniform_3_f32(
            uniform("uSpecular").as_ref(),
            glass.specular_intensity.max(0.),
            glass.shininess.max(1.),
            glass.sheen.max(0.),
        );
        gl.uniform_2_f32(
            uniform("uAmbient").as_ref(),
            glass.ambient_occlusion.clamp(0., 1.),
            (glass.ambient_occlusion_radius.max(0.001) as f64 * scale) as f32,
        );
        gl.uniform_1_f32(uniform("uSaturation").as_ref(), glass.saturation.max(0.));
        gl.uniform_2_f32(
            uniform("uRim").as_ref(),
            glass.rim.clamp(0., 1.),
            1f32.max(scale as f32),
        );
        gl.uniform_1_f32(
            uniform("uRimReflects").as_ref(),
            f32::from(glass.rim_style == GlassRim::Reflection),
        );
        gl.uniform_4_f32(
            uniform("uTint").as_ref(),
            glass.tint_red,
            glass.tint_green,
            glass.tint_blue,
            glass.tint_alpha.clamp(0., 1.),
        );
    }
}
fn shape_bounds(shape: &Path) -> RectF {
    shape.bounding_rect().into()
}
struct ClipGuard<'a> {
    renderer: &'a mut EglRenderer,
    saved: Vec<RoundedShape>,
    context: Rc<EglContext>,
    was_scissored: bool,
    old_scissor: [i32; 4],
}
impl Drop for ClipGuard<'_> {
    fn drop(&mut self) {
        self.renderer
            .state
            .replace_rounded_clips(std::mem::take(&mut self.saved));
        if let Some(gl) = self.context.gl() {
            unsafe {
                gl.scissor(
                    self.old_scissor[0],
                    self.old_scissor[1],
                    self.old_scissor[2],
                    self.old_scissor[3],
                );
                if !self.was_scissored {
                    gl.disable(glow::SCISSOR_TEST);
                } else {
                    gl.enable(glow::SCISSOR_TEST);
                }
                gl.disable(glow::BLEND);
            }
        }
    }
}
impl BackdropFilter {
    pub(super) fn draw(
        &mut self,
        renderer: &mut EglRenderer,
        exact_lens: RectF,
        radius: i32,
        clip: Rect,
        glass: &GlassParams,
        scale: f64,
        shape: &Path,
        sources: &[BackdropSource],
        scope: u64,
        owner: u64,
        items: &[BackdropItem],
    ) {
        let Some(target) = sources.last() else {
            return;
        };
        let lens = exact_lens.to_enclosing_rect();
        let shaped = !shape.is_empty();
        let Some(area) = BackdropFootprint::new(
            exact_lens,
            (glass.enabled && shaped).then(|| shape_bounds(shape).scaled(scale)),
            clip,
            source_rect(&sources[0]),
        ) else {
            return;
        };
        let bounds = area.bounds;
        let Some(coverage) = area.reads(scale, glass) else {
            return;
        };
        let sigma = ((if glass.enabled {
            glass.blur_sigma.max(0.05)
        } else {
            glass.plain_sigma.max(0.05)
        }) as f64
            * scale) as f32;
        let quality = backdrop_quality(glass, scale);
        let opaque = if glass.ignores_opaque_backdrop {
            None
        } else {
            opaque_backdrop()
        };
        let reduced = if opaque.is_some() {
            Size::new(OPAQUE_SIDE, OPAQUE_SIDE)
        } else {
            Size::new(
                1.max((coverage.width() as f32 * quality).ceil() as i32),
                1.max((coverage.height() as f32 * quality).ceil() as i32),
            )
        };
        let reduced_bounds = Rect::from(reduced);
        let context = self.context.clone();
        let Some(gl) = context.gl() else {
            return;
        };
        let mut old_scissor = [0; 4];
        unsafe {
            gl.get_parameter_i32_slice(glow::SCISSOR_BOX, &mut old_scissor);
        }
        let was_scissored = unsafe { gl.is_enabled(glow::SCISSOR_TEST) };
        let mut scissor = target.framebuffer_rect(clip.intersected(source_rect(target)));
        if was_scissored {
            scissor = scissor.intersected(Rect::new(
                old_scissor[0],
                old_scissor[1],
                old_scissor[2],
                old_scissor[3],
            ));
        }
        if scissor
            .intersected(target.framebuffer_rect(bounds))
            .is_empty()
        {
            return;
        }
        let original = User { scope, owner };
        let user = if opaque.is_some() {
            User::default()
        } else {
            original
        };
        let kept_idx = self.kept_index(user, opaque.is_some(), original);
        let reused = kept_idx.is_some_and(|i| {
            let k = &self.kept[i];
            k.result.base.is_some()
                && k.coverage == coverage
                && k.reduced == reduced
                && k.sigma == sigma
        });
        let max_sigma = sigma
            * (reduced.width as f32 / coverage.width() as f32)
                .max(reduced.height as f32 / coverage.height() as f32);
        let kernel_reach = ((3.5 * max_sigma).ceil() as i32).clamp(0, K_GAUSSIAN_MAX_REACH);
        let mut redo = Rect::default();
        if reused {
            let changed = self.kept[kept_idx.unwrap()].changed;
            if !changed.is_empty() {
                let changed = RectF::from(changed).scaled(scale);
                let sx = reduced.width as f64 / coverage.width() as f64;
                let sy = reduced.height as f64 / coverage.height() as f64;
                let reach = kernel_reach + 2;
                redo = Rect::from_edges(
                    ((changed.left() - coverage.left() as f64) * sx).floor() as i32 - reach,
                    ((changed.top() - coverage.top() as f64) * sy).floor() as i32 - reach,
                    ((changed.right() - coverage.left() as f64) * sx).ceil() as i32 + reach,
                    ((changed.bottom() - coverage.top() as f64) * sy).ceil() as i32 + reach,
                )
                .intersected(reduced_bounds);
            }
        }
        let redoing = !redo.is_empty();
        let scratch_idx = if redoing && !glass.enabled {
            Some(self.scratch_index(
                user,
                Size::default(),
                self.kept[kept_idx.unwrap()].allocated,
                true,
            ))
        } else if opaque.is_none() && (!reused || redoing) {
            let step_up = |v| (v + SCRATCH_STEP - 1) / SCRATCH_STEP * SCRATCH_STEP;
            Some(if glass.enabled {
                self.scratch_index(user, coverage.size(), reduced, false)
            } else {
                self.scratch_index(
                    user,
                    Size::default(),
                    Size::new(step_up(reduced.width), step_up(reduced.height)),
                    false,
                )
            })
        } else {
            None
        };
        let allocated = if reused {
            self.kept[kept_idx.unwrap()].allocated
        } else if let Some(i) = scratch_idx {
            self.scratch[i].size
        } else {
            reduced
        };
        let allocated_bounds = Rect::from(allocated);
        let texels = Rect::new(
            0,
            allocated.height - reduced.height,
            reduced.width,
            reduced.height,
        );
        let used = [
            reduced.width as f32 / allocated.width as f32,
            reduced.height as f32 / allocated.height as f32,
        ];
        let saved = renderer.state.replace_rounded_clips(Vec::new());
        let guard = ClipGuard {
            renderer,
            saved,
            context: context.clone(),
            was_scissored,
            old_scissor,
        };
        let r = &mut *guard.renderer;
        let mut scratch = scratch_idx.map(|i| &mut self.scratch[i]);
        let mut kept = kept_idx.map(|i| &mut self.kept[i]);
        if let Some(color) = opaque {
            if self.opaque.is_none() || self.opaque_color != color {
                let byte = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
                let texel = [byte(color.r), byte(color.g), byte(color.b), 255];
                let pixels = texel.repeat((OPAQUE_SIDE * OPAQUE_SIDE) as usize);
                self.opaque = r.create_owned_texture(
                    reduced,
                    &pixels,
                    OPAQUE_SIDE * 4,
                    PixelFormat::Rgba8888,
                );
                if self.opaque.is_none() {
                    return;
                }
                self.opaque_color = color;
            }
        }
        let sampled = if redoing {
            redo.adjusted(
                -kernel_reach - 1,
                -kernel_reach - 1,
                kernel_reach + 1,
                kernel_reach + 1,
            )
            .intersected(reduced_bounds)
        } else {
            Rect::default()
        };
        if opaque.is_none() && (!reused || redoing) {
            let s = scratch.as_deref_mut().expect("backdrop scratch");
            if !s
                .capture
                .capture_backdrop(r, sources, coverage, reduced, allocated_bounds, sampled)
            {
                return;
            }
            let Some(source) = s.capture.source.as_deref() else {
                return;
            };
            let result = if let Some(k) = kept.as_deref_mut() {
                k.coverage = Rect::default();
                k.result.base_for_write()
            } else {
                s.result.base_for_write()
            };
            let rows = if redoing {
                redo.adjusted(0, -kernel_reach, 0, kernel_reach)
                    .intersected(reduced_bounds)
            } else {
                Rect::default()
            };
            if !filter(
                r,
                &self.blur_program,
                source,
                &mut s.temp,
                coverage,
                reduced,
                allocated,
                sigma,
                true,
                rows,
            ) {
                return;
            }
            let Some(temp) = s.temp.as_deref() else {
                return;
            };
            if !filter(
                r,
                &self.blur_program,
                temp,
                result,
                coverage,
                reduced,
                allocated,
                sigma,
                false,
                if redoing { redo } else { Rect::default() },
            ) {
                return;
            }
            if let Some(k) = kept.as_deref_mut() {
                k.coverage = coverage;
                if !redoing {
                    k.reduced = reduced;
                    k.allocated = allocated;
                    k.sigma = sigma;
                }
            }
        }
        if let Some(k) = kept.as_deref_mut() {
            k.changed = Rect::default();
        }
        let result = if opaque.is_some() {
            self.opaque.as_deref()
        } else if let Some(k) = kept.as_deref() {
            k.result.base.as_deref()
        } else {
            scratch.as_deref().and_then(|s| s.result.base.as_deref())
        };
        // Retain the same GL name while cache bookkeeping changes other fields.
        let Some(result) = result.and_then(|t| t.downcast_ref::<GlTexture>()).cloned() else {
            return;
        };
        let mut frosted = None;
        let mut frost_size = Size::default();
        let frost_shown = glass.enabled
            && glass.aura_sigma > 0.
            && glass.aura_spread > 0.
            && !items.is_empty()
            && opaque.is_none();
        if frost_shown && glass.aura_opacity <= 0.001 {
            if let Some(k) = kept.as_deref_mut() {
                k.result.frost.invalidate();
            }
        } else if frost_shown {
            let texel_sigma =
                glass.aura_sigma * scale as f32 * reduced.width as f32 / coverage.width() as f32;
            let captured = if !redoing {
                scratch
                    .as_deref()
                    .and_then(|s| s.capture.source.as_deref())
                    .and_then(|t| t.downcast_ref::<GlTexture>())
                    .cloned()
            } else {
                None
            };
            let frost = if let Some(k) = kept.as_deref_mut() {
                &mut k.result.frost
            } else {
                &mut scratch
                    .as_deref_mut()
                    .expect("anonymous frost scratch")
                    .result
                    .frost
            };
            let input = match &captured {
                Some(texture) => FrostInput::FullCapture(texture),
                None => FrostInput::FilteredBase(&result),
            };
            frosted = blur_frost(
                r,
                &self.blur_program,
                frost,
                &mut self.frost_scratch,
                self.frame,
                input,
                allocated,
                texels,
                used,
                reduced,
                texel_sigma,
            );
            frost_size = frost.valid.map_or(Size::default(), |key| key.size);
            // The shared working images can be released while idle even when
            // the final cached results remain visible.
            self.may_hold_unshown |= self
                .frost_scratch
                .front()
                .is_some_and(|s| s.used == self.frame);
        }
        let program = if glass.enabled {
            &self.glass_program
        } else {
            &self.mask_program
        };
        unsafe {
            gl.enable(glow::SCISSOR_TEST);
            gl.scissor(
                scissor.x(),
                scissor.y(),
                scissor.width().max(0),
                scissor.height().max(0),
            );
            gl.use_program(program.name());
        }
        r.state.replace_rounded_clips(guard.saved.clone());
        set_gaussian_clamp(gl, program, texels, allocated);
        unsafe {
            if !glass.enabled {
                gl.uniform_1_i32(program.uniform("uAuraCount").as_ref(), 0);
                gl.uniform_1_f32(program.uniform("uAuraSpread").as_ref(), 0.);
                gl.uniform_4_f32_slice(program.uniform("uFillTint").as_ref(), &glass.fill_tint);
                gl.uniform_1_f32(
                    program.uniform("uFillMode").as_ref(),
                    glass.fill_mode as f32,
                );
                gl.uniform_4_f32_slice(program.uniform("uFillColor").as_ref(), &glass.fill_color);
            } else {
                apply_glass_material(gl, program, glass, coverage.size(), scale);
                gl.uniform_2_f32(
                    program.uniform("uBackdropSize").as_ref(),
                    reduced.width as f32,
                    reduced.height as f32,
                );
                gl.uniform_2_f32_slice(program.uniform("uSampleLimit").as_ref(), &used);
            }
            gl.enable(glow::BLEND);
            gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
        }
        let mask = if items.is_empty() && shaped {
            let origin = shape_bounds(shape).top_left();
            let raster = ShapeRaster {
                scale,
                offset: PointF::new(
                    origin.x * scale - bounds.x() as f64,
                    origin.y * scale - bounds.y() as f64,
                ),
                size: bounds.size(),
            };
            let i = mask_index(
                &mut self.masks,
                &mut self.next_mask_id,
                self.frame,
                r,
                shape.translated(-origin.x, -origin.y),
                raster,
            );
            if let Some(i) = i {
                if !user.scoped() {
                    self.masks[i].anonymous = true;
                }
                Some(&self.masks[i])
            } else {
                None
            }
        } else {
            None
        };
        if let Some(k) = kept.as_deref_mut() {
            let id = mask.map_or(0, |m| m.id);
            if k.mask_id != 0 && k.mask_id != id {
                self.may_hold_unshown = true;
            }
            k.mask_id = id;
        }
        if !items.is_empty() {
            draw_items(
                r,
                gl,
                &self.mask_program,
                program,
                &result,
                frosted.as_ref(),
                frost_size,
                glass,
                scale,
                items,
                target,
                bounds,
                coverage,
                scissor,
                texels,
                allocated,
                used,
                opaque.is_some(),
                &guard.saved,
            );
        } else {
            if glass.enabled && !shaped {
                r.push_rounded_clip(RoundedShape {
                    bounds: RectF::from(bounds),
                    radius: radius.clamp(0, bounds.width().min(bounds.height()) / 2) as f64,
                    ..Default::default()
                });
            }
            r.apply_rounded_clip(gl, program);
            unsafe {
                gl.uniform_4_f32(
                    program.uniform("uSampleRect").as_ref(),
                    (bounds.x() - coverage.x()) as f32 / coverage.width() as f32 * used[0],
                    (bounds.y() - coverage.y()) as f32 / coverage.height() as f32 * used[1],
                    bounds.width() as f32 / coverage.width() as f32 * used[0],
                    bounds.height() as f32 / coverage.height() as f32 * used[1],
                );
                gl.uniform_2_f32(
                    program.uniform("uSize").as_ref(),
                    bounds.width() as f32,
                    bounds.height() as f32,
                );
                gl.uniform_1_f32(
                    program.uniform("uRadius").as_ref(),
                    radius.clamp(0, lens.width().min(lens.height()) / 2) as f32,
                );
                gl.uniform_1_f32(
                    program.uniform("uOpacity").as_ref(),
                    glass.opacity.clamp(0., 1.),
                );
                if glass.enabled {
                    gl.uniform_4_f32(
                        program.uniform("uLens").as_ref(),
                        (lens.x() - bounds.x()) as f32,
                        (lens.y() - bounds.y()) as f32,
                        lens.width() as f32,
                        lens.height() as f32,
                    );
                }
                gl.uniform_1_f32(program.uniform("uHasShape").as_ref(), f32::from(shaped));
                if shaped {
                    gl.active_texture(glow::TEXTURE1);
                    gl.bind_texture(
                        glow::TEXTURE_2D,
                        mask.and_then(|m| m.texture.downcast_ref::<GlTexture>())
                            .map(GlTexture::name),
                    );
                    gl.uniform_1_i32(program.uniform("uShape").as_ref(), 1);
                    gl.active_texture(glow::TEXTURE0);
                }
            }
            draw_quad(r, program, &result, RectF::from(bounds), false, [1., 1.]);
            if shaped {
                unsafe {
                    gl.active_texture(glow::TEXTURE1);
                    gl.bind_texture(glow::TEXTURE_2D, None);
                    gl.active_texture(glow::TEXTURE0);
                }
            }
        }
        result.metadata().label.set(Some("glass"));
        if let Some(s) = scratch {
            s.capture.label_textures();
            for t in [s.temp.as_deref(), s.result.base.as_deref()]
                .into_iter()
                .flatten()
            {
                t.metadata().label.set(Some("glass"));
            }
        }
    }
}
