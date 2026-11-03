// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Python objects of the core data contracts.

use pyo3::prelude::*;

mod attempt_ledger;
pub(crate) mod dataclass;
mod evidence;
mod hooks;
mod llm;
mod middleware;
mod observability;
mod outcome;
mod recovery;
mod resilience;
mod run_state;
mod step_settings;
pub(crate) mod support;
mod tool_outcome;
mod tool_registry;

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    llm::register(m)?;
    attempt_ledger::register(m)?;
    evidence::register(m)?;
    hooks::register(m)?;
    middleware::register(m)?;
    observability::register(m)?;
    resilience::register(m)?;
    step_settings::register(m)?;
    tool_outcome::register(m)?;
    outcome::register(m)?;
    recovery::register(m)?;
    run_state::register(m)?;
    tool_registry::register(m)?;
    Ok(())
}
