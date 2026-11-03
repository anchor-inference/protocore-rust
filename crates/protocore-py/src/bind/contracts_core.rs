// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Python objects of the core data contracts.

use pyo3::prelude::*;

pub(crate) mod dataclass;
mod llm;
mod outcome;
mod recovery;
mod run_state;
pub(crate) mod support;
mod tool_registry;

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    llm::register(m)?;
    outcome::register(m)?;
    recovery::register(m)?;
    run_state::register(m)?;
    tool_registry::register(m)?;
    Ok(())
}
