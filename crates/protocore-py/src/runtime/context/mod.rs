// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Bindings for context assembly.

pub mod budgets;
pub mod compaction;
pub mod manager;
pub mod session_memory;

use pyo3::prelude::*;
use pyo3::types::PyModule;

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = crate::compat::register_submodule(
        parent,
        "context",
        "protocore._native.runtime.context",
    )?;
    budgets::register(&m)?;
    compaction::register(&m)?;
    manager::register(&m)?;
    session_memory::register(&m)?;
    Ok(())
}
