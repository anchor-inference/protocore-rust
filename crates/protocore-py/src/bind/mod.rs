// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Python names of the crate's modules, one file per area.

use pyo3::prelude::*;

pub mod adapters;
pub mod context;
pub mod hooks;
pub mod leaves;
pub mod prompts;
pub mod providers;
pub mod rc;
pub mod snapshot;
pub mod tools;
pub mod window;

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    leaves::register(m)?;
    rc::register(m)?;
    prompts::register(m)?;
    snapshot::register(m)?;
    tools::register(m)?;
    context::register(m)?;
    window::register(m)?;
    hooks::register(m)?;
    providers::register(m)?;
    adapters::register(m)?;
    Ok(())
}
