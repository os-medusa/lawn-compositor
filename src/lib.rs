// SPDX-License-Identifier: BSD-3-Clause
//! Lawn compositor: a source-faithful Rust port of Cutefish Compositor.
//! This crate is currently a library of ported modules, not a usable Wayland session.
pub mod backend;
pub mod clipboard;
pub mod compositor;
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
