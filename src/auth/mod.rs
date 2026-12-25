// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
//! Authentication components. No live display/session authentication owner is installed here.
pub mod auth_backend;
pub mod auth_controller;
pub mod auth_status;
pub mod auth_ui;
pub mod auth_view;
pub mod greetd_backend;
pub mod login_accounts;
pub mod login_sessions;
pub mod pam_backend;
pub mod secret;
#[cfg(test)]
mod tests;
