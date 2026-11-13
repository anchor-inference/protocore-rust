// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Python names of the context manager, session compaction and session memory.

pub(crate) mod common;
pub(crate) mod host_pass;
pub(crate) mod manager;
mod records;
pub(crate) mod replaced;
mod session_compaction;
mod session_memory;

use pyo3::prelude::*;

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    manager::register(m)?;
    session_memory::register(m)?;
    session_compaction::register(m)?;
    host_pass::register(m)?;
    Ok(())
}
