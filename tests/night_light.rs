// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_compositor::{
    core::main_loop::MainLoop, display::night_light::NightLight,
    render::color_transform::ColorTransform,
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::{Duration, Instant},
};
struct Fixture {
    _main: MainLoop,
    now: Rc<Cell<Instant>>,
    applied: Rc<RefCell<Vec<ColorTransform>>>,
    light: Rc<NightLight>,
}
impl Fixture {
    fn new() -> Self {
        let main = MainLoop::new().unwrap();
        let now = Rc::new(Cell::new(Instant::now()));
        let applied = Rc::new(RefCell::new(vec![]));
        let light = NightLight::with_clock(
            main.event_loop(),
            Rc::new({
                let applied = applied.clone();
                move |v| applied.borrow_mut().push(v)
            }),
            Rc::new({
                let now = now.clone();
                move || now.get()
            }),
        );
        Self {
            _main: main,
            now,
            applied,
            light,
        }
    }
    fn advance(&self, millis: u64) {
        self.now.set(self.now.get() + Duration::from_millis(millis));
        self.light.step_for_testing();
    }
}
fn near(a: f64, b: f64) {
    assert!((a - b).abs() < 1e-9);
}
#[test]
fn source_blue_goes_first_and_green_half_as_fast() {
    assert!(NightLight::transform_for(0.).is_identity());
    let half = NightLight::transform_for(0.5);
    assert_eq!((half.red, half.green, half.blue), (1., 0.75, 0.5));
    let full = NightLight::transform_for(1.);
    assert_eq!((full.green, full.blue), (0.5, 0.));
}
#[test]
fn source_without_duration_applies_at_once() {
    let f = Fixture::new();
    f.light.animate_to(0.5, 0);
    assert!(!f.light.is_animating());
    assert_eq!(f.light.strength(), 0.5);
    assert_eq!(*f.applied.borrow(), vec![NightLight::transform_for(0.5)]);
}
#[test]
fn source_strength_moves_linearly_over_duration() {
    let f = Fixture::new();
    f.light.animate_to(0.8, 1000);
    assert!(f.light.is_animating());
    assert!(f.applied.borrow().is_empty());
    f.advance(250);
    near(f.light.strength(), 0.2);
    f.advance(500);
    near(f.light.strength(), 0.6);
    assert!(f.light.is_animating());
    f.advance(300);
    assert_eq!(f.light.strength(), 0.8);
    assert!(!f.light.is_animating());
    assert_eq!(
        f.applied.borrow().last(),
        Some(&NightLight::transform_for(0.8))
    );
}
#[test]
fn source_new_target_starts_from_current_strength() {
    let f = Fixture::new();
    f.light.animate_to(1., 1000);
    f.advance(500);
    near(f.light.strength(), 0.5);
    f.light.animate_to(0., 1000);
    assert_eq!(f.light.target(), 0.);
    f.advance(500);
    near(f.light.strength(), 0.25);
    f.advance(500);
    assert_eq!(f.light.strength(), 0.);
    assert!(f.applied.borrow().last().unwrap().is_identity());
}
#[test]
fn source_strength_clamped_to_range() {
    let f = Fixture::new();
    f.light.animate_to(3., 0);
    assert_eq!(f.light.strength(), 1.);
    f.light.animate_to(-1., 0);
    assert_eq!(f.light.strength(), 0.);
}
#[test]
fn source_animating_to_current_strength_does_not_tick() {
    let f = Fixture::new();
    f.light.animate_to(0.5, 0);
    f.light.animate_to(0.5, 1000);
    assert!(!f.light.is_animating());
}
