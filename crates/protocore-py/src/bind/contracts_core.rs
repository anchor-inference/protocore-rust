// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Python objects of the core data contracts.

use pyo3::prelude::*;

mod attempt_ledger;
pub(crate) mod dataclass;
mod events;
mod evidence;
mod hooks;
mod llm;
mod middleware;
mod observability;
mod outcome;
mod reasoning_effort;
mod recovery;
mod resilience;
pub(crate) mod run_state;
mod step_settings;
pub(crate) mod stream_cut;
pub(crate) mod support;
mod tool_chunking;
mod tool_outcome;
mod tool_registry;
mod tool_retrieval;
mod tools;
mod turn_context;
mod turn_policy;

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    llm::register(m)?;
    stream_cut::register(m)?;
    tools::register(m)?;
    events::register(m)?;
    tool_chunking::register(m)?;
    reasoning_effort::register(m)?;
    turn_context::register(m)?;
    tool_retrieval::register(m)?;
    turn_policy::register(m)?;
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
