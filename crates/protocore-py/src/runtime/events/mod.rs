// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Bindings for the per-turn streaming envelope.

pub mod envelope;
pub mod memory;

use pyo3::prelude::*;
use pyo3::types::PyModule;

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m =
        crate::compat::register_submodule(parent, "events", "protocore._native.runtime.events")?;
    envelope::register(&m)?;
    memory::register(&m)?;
    Ok(())
}
