//! Authentication transport, views and compositor-owned native auth runtime.
pub mod auth_backend;
pub mod auth_controller;
pub mod auth_status;
pub mod auth_ui;
pub mod auth_view;
pub mod greetd_backend;
pub mod login_accounts;
pub mod login_sessions;
pub mod pam_backend;
pub mod runtime;
pub mod secret;
#[cfg(test)]
mod tests;
