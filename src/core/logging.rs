// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
pub use lawn_toolkit::base::logging::{LogCategory, LogLevel};
use std::sync::{Arc, OnceLock};
pub fn set_logging_rules(rules: &str) {
    lawn_toolkit::base::logging::set_rules(rules);
}
macro_rules! category {
    ($function:ident,$name:literal) => {
        pub fn $function() -> &'static LogCategory {
            static CATEGORY: OnceLock<Arc<LogCategory>> = OnceLock::new();
            CATEGORY.get_or_init(|| LogCategory::new($name, LogLevel::Info))
        }
    };
}
category!(cf_wayland, "cutefish.wayland");
category!(cf_session, "cutefish.session");
category!(cf_drm, "cutefish.drm");
category!(cf_render, "cutefish.render");
category!(cf_scene, "cutefish.scene");
category!(cf_compositor, "cutefish.compositor");
category!(cf_input, "cutefish.input");
category!(cf_input_transitions, "cutefish.input.transitions");
category!(cf_cursor_transitions, "cutefish.cursor.transitions");
