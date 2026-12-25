// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
// Synthetic app icons only. Uses pinned Toolkit's actual image decoding,
// fitted artwork selection, resvg and premultiplied Bitmap raster.
use lawn_compositor::shell::common::file_theme_icon::{FileIconCache, FileThemeIcon};
use lawn_toolkit::{
    base::{event_loop::EventLoop, file::TemporaryDirectory, geometry::Size},
    ui::{
        bitmap::{Bitmap, Format},
        icon_theme_lookup::Resolved,
    },
};
use std::{
    cell::Cell,
    path::Path,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
fn png(path: &Path, color: u32) {
    let mut b = Bitmap::new(10, 10, Format::Argb32Premultiplied);
    b.fill(color);
    assert!(b.save_png(path));
}
fn until(ev: &EventLoop, p: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    while !p() {
        ev.dispatch().unwrap();
        assert!(Instant::now() < end, "file icon worker timeout");
        std::thread::sleep(Duration::from_millis(1));
    }
}
#[test]
fn source_absolute_icon_key_coalesces_waiters_and_warms_real_fitted_fractional_raster() {
    let ev = EventLoop::new().unwrap();
    let dir = TemporaryDirectory::new().unwrap();
    let icons = dir.path().join("icons");
    let fitted = dir.path().join("icons@40px");
    std::fs::create_dir(&icons).unwrap();
    std::fs::create_dir(&fitted).unwrap();
    let path = icons.join("app.png");
    png(&path, 0xffff0000);
    png(&fitted.join("app.png"), 0xff00ff00);
    let cache = FileIconCache::with_resolver(
        &ev,
        Arc::new(|_, _, _, _| panic!("absolute path must not search icon themes")),
    );
    let done = Rc::new(Cell::new(0));
    for _ in 0..2 {
        assert!(!cache.is_ready(
            "Fixture",
            path.to_str().unwrap(),
            32,
            1.25,
            Some(Box::new({
                let done = done.clone();
                move || done.set(done.get() + 1)
            }))
        ));
    }
    assert_eq!(cache.pending_count(), 1);
    assert!(
        cache
            .bitmap("Fixture", path.to_str().unwrap(), 32, 1.25)
            .is_none()
    );
    until(&ev, || done.get() == 2);
    assert_eq!(cache.pending_count(), 0);
    assert_eq!(cache.cached_count(), 1);
    assert!(cache.is_ready("Fixture", path.to_str().unwrap(), 32, 1.25, None));
    let raster = cache
        .bitmap("Fixture", path.to_str().unwrap(), 32, 1.25)
        .unwrap();
    assert_eq!(raster.size(), Size::new(40, 40));
    assert_eq!(raster.format(), Format::Rgba8888Premultiplied);
    assert_eq!(raster.pixel(20, 20), 0xff00ff00);
    assert!(!cache.is_ready("Fixture", path.to_str().unwrap(), 32, 1., None));
    until(&ev, || cache.pending_count() == 0);
    let raster = cache
        .bitmap("Fixture", path.to_str().unwrap(), 32, 1.)
        .unwrap();
    assert_eq!(raster.size(), Size::new(32, 32));
    assert_eq!(raster.pixel(16, 16), 0xffff0000);
    assert!(!cache.is_ready("AnotherTheme", path.to_str().unwrap(), 32, 1., None));
    until(&ev, || cache.pending_count() == 0);
    assert_eq!(cache.cached_count(), 3);
}
#[test]
fn source_mixed_preload_dedup_native_svg_worker_and_missing_file_completion() {
    let ev = EventLoop::new().unwrap();
    let dir = TemporaryDirectory::new().unwrap();
    let svg = dir.path().join("app.svg");
    std::fs::write(&svg,r##"<svg xmlns="http://www.w3.org/2000/svg" width="12" height="12" viewBox="0 0 12 12"><rect width="12" height="12" fill="#123456"/></svg>"##).unwrap();
    let png_path = dir.path().join("absolute.png");
    png(&png_path, 0xffaabbcc);
    let owner = std::thread::current().id();
    let reads = Arc::new(Mutex::new(vec![]));
    let cache = FileIconCache::with_resolver(
        &ev,
        Arc::new({
            let reads = reads.clone();
            let svg = svg.clone();
            move |theme, name, size, scale| {
                assert_ne!(std::thread::current().id(), owner);
                reads
                    .lock()
                    .unwrap()
                    .push((theme.to_owned(), name.to_owned(), size, scale));
                Some(Resolved {
                    path: svg.clone(),
                    ..Default::default()
                })
            }
        }),
    );
    assert!(cache.is_ready(
        "Fixture",
        "fixture-themed",
        16,
        1.5,
        Some(Box::new(|| panic!("named icons are immediately ready")))
    ));
    assert!(reads.lock().unwrap().is_empty());
    let done = Rc::new(Cell::new(0));
    let missing = dir.path().join("missing.svg");
    let names = vec![
        "fixture-themed".into(),
        "fixture-themed".into(),
        png_path.to_str().unwrap().into(),
        missing.to_str().unwrap().into(),
    ];
    cache.preload(
        "Fixture",
        names.clone(),
        16,
        1.5,
        Some(Box::new({
            let done = done.clone();
            move || done.set(done.get() + 1)
        })),
    );
    assert_eq!(cache.pending_count(), 3);
    until(&ev, || done.get() == 1);
    assert_eq!(reads.lock().unwrap().len(), 1);
    let named = cache.bitmap("Fixture", "fixture-themed", 16, 1.5).unwrap();
    assert_eq!(named.size(), Size::new(24, 24));
    assert_eq!(named.pixel(12, 12), 0xff123456);
    assert!(cache.is_ready("Fixture", missing.to_str().unwrap(), 16, 1.5, None));
    assert!(
        cache
            .bitmap("Fixture", missing.to_str().unwrap(), 16, 1.5)
            .is_none()
    );
    cache.preload(
        "Fixture",
        names,
        16,
        1.5,
        Some(Box::new({
            let done = done.clone();
            move || done.set(done.get() + 1)
        })),
    );
    assert_eq!(done.get(), 2);
    assert_eq!(cache.pending_count(), 0);
}
#[test]
fn source_view_destruction_suppresses_only_its_repaint_shared_worker_still_warms_live_view() {
    let ev = EventLoop::new().unwrap();
    let dir = TemporaryDirectory::new().unwrap();
    let path = dir.path().join("app.png");
    png(&path, 0xffabcdef);
    let cache = FileIconCache::with_resolver(&ev, Arc::new(|_, _, _, _| None));
    let dead = FileThemeIcon::new(path.to_str().unwrap(), 24.);
    let live = FileThemeIcon::new(path.to_str().unwrap(), 24.);
    assert!(!dead.ready(
        &cache,
        "Fixture",
        1.,
        Box::new(|| panic!("retired view repainted"))
    ));
    drop(dead);
    let done = Rc::new(Cell::new(false));
    assert!(!live.ready(
        &cache,
        "Fixture",
        1.,
        Box::new({
            let done = done.clone();
            move || done.set(true)
        })
    ));
    until(&ev, || done.get());
    assert_eq!(
        live.bitmap(&cache, "Fixture", 1.).unwrap().pixel(12, 12),
        0xffabcdef
    );
    assert!(live.ready(
        &cache,
        "Fixture",
        1.,
        Box::new(|| panic!("cached file must not schedule repaint"))
    ));
}
