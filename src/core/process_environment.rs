// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use std::ffi::OsString;
pub fn child_environment() -> Vec<(OsString, OsString)> {
    std::env::vars_os().collect()
}
