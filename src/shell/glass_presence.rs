// Copyright 2026 Jordi Gomez <gnugomez@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use crate::{
    core::{
        look::{PresenceSpring, PresenceStyle},
        main_loop::main_loop,
    },
    render::glass::{BackdropItem, GlassParams},
    scene::motion::duration_scale,
};
use lawn_toolkit::{
    base::event_loop::EventLoop,
    ui::{
        animation::{Animation, Easing},
        frame_client::{FrameClient, FrameClientHandle, FrameClients, FrameControl},
        geometry::{PointF, Transform},
    },
};
use std::{
    cell::{Cell, RefCell},
    io,
    rc::{Rc, Weak},
    time::Duration,
};
const LAST_OF_GOING: f64 = 0.04;
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlassPresence {
    pub value: f64,
    pub opening: bool,
}
impl Default for GlassPresence {
    fn default() -> Self {
        Self {
            value: 1.,
            opening: true,
        }
    }
}
impl GlassPresence {
    pub fn spring(seconds: f64, stiffness: f64) -> f64 {
        let x = seconds.max(0.) * stiffness;
        1. - (1. + x) * (-x).exp()
    }
    pub fn progress(spring: &PresenceSpring, share: f64) -> f64 {
        let seconds = spring.duration / 1000.;
        let end = Self::spring(seconds, spring.stiffness);
        if share >= 1. || end <= 0. {
            1.
        } else {
            (Self::spring(share * seconds, spring.stiffness) / end).min(1.)
        }
    }
    pub fn is_whole(self) -> bool {
        self.value >= 1.
    }
    pub fn blur(self) -> f64 {
        if self.opening {
            if self.value > 0. { 1. } else { 0. }
        } else {
            if self.value >= 1. { 1. } else { 0. }
        }
    }
    pub fn lens(self, style: &PresenceStyle) -> f64 {
        self.value.powf(style.lens)
    }
    pub fn tint(self, style: &PresenceStyle) -> f64 {
        self.value.powf(style.tint)
    }
    pub fn rim(self, style: &PresenceStyle) -> f64 {
        self.value.powf(if self.opening {
            style.rim_open
        } else {
            style.rim_close
        })
    }
    pub fn glass_opacity(self) -> f64 {
        if self.opening {
            if self.value > 0. { 1. } else { 0. }
        } else {
            (self.value / LAST_OF_GOING).clamp(0., 1.)
        }
    }
    pub fn content_opacity(self) -> f64 {
        self.value
    }
    pub fn shadow_opacity(self) -> f64 {
        self.value
    }
    pub fn content_transform(self, style: &PresenceStyle) -> Transform {
        Transform {
            translation: PointF {
                x: 0.,
                y: -style.rise * (1. - self.value),
            },
            scale: 1. + style.swell * (1. - self.value),
        }
    }
}
fn present_material(
    glass: &mut GlassParams,
    radius: f64,
    style: &PresenceStyle,
    presence: GlassPresence,
) {
    let lens = presence.lens(style) as f32;
    let bevel = if glass.bevel > 0. {
        glass.bevel
    } else {
        radius as f32
    };
    glass.bevel = (bevel * lens).max(1.);
    glass.depth *= lens;
    glass.displacement *= lens.sqrt();
    let tint = presence.tint(style) as f32;
    glass.saturation = 1. + (glass.saturation - 1.) * tint;
    glass.tint_alpha *= tint;
    glass.rim *= presence.rim(style) as f32;
}
pub fn present_surface(
    mut surface: GlassParams,
    radius: f64,
    style: &PresenceStyle,
    presence: GlassPresence,
) -> GlassParams {
    if presence.is_whole() {
        return surface;
    }
    surface.blur_sigma *= presence.blur() as f32;
    present_material(&mut surface, radius, style, presence);
    surface.opacity *= presence.glass_opacity() as f32;
    surface
}
pub fn present_item(
    mut item: BackdropItem,
    mut material: GlassParams,
    style: &PresenceStyle,
    presence: GlassPresence,
) -> BackdropItem {
    if !presence.is_whole() {
        present_material(&mut material, item.radius, style, presence);
        item.opacity *= presence.glass_opacity() as f32;
    }
    item.glass = Some(material);
    item
}
pub fn present_backdrop(mut backdrop: GlassParams, presence: GlassPresence) -> GlassParams {
    backdrop.blur_sigma *= presence.blur() as f32;
    backdrop.aura_opacity *= presence.blur() as f32;
    backdrop
}

struct Run {
    animation: Animation,
    spring: PresenceSpring,
    from: f64,
    opening: bool,
    generation: u64,
    gone: Option<Box<dyn FnOnce()>>,
    _handle: Rc<FrameClientHandle>,
}
struct Client {
    owner: Weak<GlassPresenceAnimator>,
    generation: u64,
}
impl FrameClient for Client {
    fn tick(&self, time: u64, control: &FrameControl) {
        if let Some(owner) = self.owner.upgrade() {
            owner.tick(time, self.generation, control);
        } else {
            control.stop_ticking();
        }
    }
}
/// Original frame-paced presence. The window supplies its actual Toolkit
/// FrameClients registry (EmbeddedWindow::frames); the animator never owns
/// the window and schedules no independent refresh timer.
pub struct GlassPresenceAnimator {
    changed: Box<dyn Fn()>,
    event_loop: Weak<EventLoop>,
    state: Cell<GlassPresence>,
    run: RefCell<Option<Run>>,
    showing: Cell<bool>,
    hiding: Cell<bool>,
    generation: Cell<u64>,
}
impl GlassPresenceAnimator {
    pub fn new(changed: impl Fn() + 'static) -> io::Result<Rc<Self>> {
        let event_loop = main_loop().ok_or(io::ErrorKind::NotConnected)?;
        Ok(Rc::new(Self {
            changed: Box::new(changed),
            event_loop: Rc::downgrade(&event_loop),
            state: Cell::new(GlassPresence::default()),
            run: RefCell::default(),
            showing: Cell::new(false),
            hiding: Cell::new(false),
            generation: Cell::new(0),
        }))
    }
    pub fn state(&self) -> GlassPresence {
        self.state.get()
    }
    pub fn is_hiding(&self) -> bool {
        self.hiding.get()
    }
    fn bump(&self) -> u64 {
        let generation = self.generation.get().wrapping_add(1);
        self.generation.set(generation);
        generation
    }
    fn set(&self, value: f64, opening: bool) {
        self.state.set(GlassPresence {
            value: value.clamp(0., 1.),
            opening,
        });
        (self.changed)();
    }
    fn stop(&self, state: GlassPresence) {
        self.run.borrow_mut().take();
        self.bump();
        self.showing.set(false);
        self.hiding.set(false);
        self.set(state.value, state.opening);
    }
    pub fn set_none(&self) {
        self.stop(GlassPresence {
            value: 0.,
            opening: true,
        });
    }
    pub fn set_whole(&self) {
        self.stop(GlassPresence::default());
    }
    pub fn show(self: &Rc<Self>, frames: &FrameClients, spring: PresenceSpring) {
        if self.showing.get() || (!self.hiding.get() && self.state().is_whole()) {
            return;
        }
        let from = self.state().value;
        let generation = self.bump();
        self.hiding.set(false);
        self.showing.set(true);
        self.set(from, true);
        if self.generation.get() == generation {
            self.start(frames, spring, from, true, generation, None);
        }
    }
    pub fn hide(
        self: &Rc<Self>,
        frames: &FrameClients,
        spring: PresenceSpring,
        gone: Option<Box<dyn FnOnce()>>,
    ) {
        if self.hiding.get() {
            return;
        }
        self.showing.set(false);
        self.hiding.set(true);
        let generation = self.bump();
        let from = self.state().value;
        self.start(frames, spring, from, false, generation, gone);
    }
    fn start(
        self: &Rc<Self>,
        frames: &FrameClients,
        spring: PresenceSpring,
        from: f64,
        opening: bool,
        generation: u64,
        gone: Option<Box<dyn FnOnce()>>,
    ) {
        let mut animation = Animation::new();
        animation.duration =
            Duration::from_millis((spring.duration * duration_scale()).round().max(1.) as u64);
        animation.easing = Easing::Linear;
        animation.start();
        let handle = Rc::new(frames.add(Client {
            owner: Rc::downgrade(self),
            generation,
        }));
        self.run.replace(Some(Run {
            animation,
            spring,
            from,
            opening,
            generation,
            gone,
            _handle: handle.clone(),
        }));
        handle.start_ticking();
    }
    fn tick(self: &Rc<Self>, time: u64, generation: u64, control: &FrameControl) {
        let (value, opening, finished, gone) = {
            let mut run = self.run.borrow_mut();
            let Some(active) = run.as_mut().filter(|r| r.generation == generation) else {
                control.stop_ticking();
                return;
            };
            let Some(share) = active.animation.tick(time) else {
                control.stop_ticking();
                return;
            };
            let progress = GlassPresence::progress(&active.spring, share);
            let value = if active.opening {
                active.from + (1. - active.from) * progress
            } else {
                active.from * (1. - progress)
            };
            let opening = active.opening;
            let finished = !active.animation.is_running();
            let gone = if finished { active.gone.take() } else { None };
            if finished {
                run.take();
                control.stop_ticking();
            }
            (value, opening, finished, gone)
        };
        self.set(value, opening);
        if !finished || self.generation.get() != generation {
            return;
        }
        if opening {
            self.showing.set(false);
        } else if let Some(event_loop) = self.event_loop.upgrade() {
            let weak = Rc::downgrade(self);
            event_loop.post(move |_| {
                if let Some(owner) = weak.upgrade() {
                    if owner.hiding.get() && owner.generation.get() == generation {
                        owner.hiding.set(false);
                        if let Some(gone) = gone {
                            gone();
                        }
                    }
                }
            });
        }
    }
}
