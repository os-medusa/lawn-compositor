// Copyright 2026 Reion Wong <reionwong@gmail.com>
// Use of this source code is governed by a BSD-style license that can be
// found in the LICENSE file.
use lawn_toolkit::base::signal::Signal;

/// Each notification follows the mutation: clients already see the new rows.
#[derive(Default)]
pub struct ListModelSignals {
    pub rows_inserted: Signal<(i32, i32)>,
    pub rows_removed: Signal<(i32, i32)>,
    pub row_moved: Signal<(i32, i32)>,
    pub data_changed: Signal<(i32, i32)>,
    pub model_reset: Signal<()>,
}
