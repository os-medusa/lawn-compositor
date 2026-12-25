// SPDX-License-Identifier: BSD-3-Clause
//! Lawn compositor: a source-faithful Rust port of Cutefish Compositor.
//! The ported no-DRM owner is available; the full native desktop session is incomplete.
pub mod accelerators;
pub mod auth;
pub mod backend;
pub mod clipboard;
pub mod compositor;
pub mod computer_control;
pub mod core;
pub mod cursor;
pub mod decoration;
pub mod display;
pub mod input;
pub mod ipc;
pub mod render;
pub mod scene;
pub mod session;
pub mod shell;
pub mod wayland;
pub mod wm;
pub mod xwayland;

pub mod switcher;

pub mod tools;

pub mod toolkit;
