// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Bindings for the pure-core runtime utilities.

pub mod answer_narration;
pub mod candidate_delivery;
pub mod chain_parser;
pub mod context;
pub mod deadline_clock;
pub mod events;
pub mod execution_profile;
pub mod intent;
pub mod lanes;
pub mod live_control;
pub mod llm;
pub mod longfile_convergence;
pub mod loop_guard;
pub mod loop_state;
pub mod pending_reads;
pub mod prompt_caching;
pub mod query_engine;
pub mod result_eviction;
pub mod run_tool_preconditions;
pub mod run_work_budget;
pub mod runtime_constants;
pub mod skill_index;
pub mod soft_stop;
pub mod subagent_budget;
pub mod token_counting;
pub mod tool_dispatch;
pub mod tool_permission;
pub mod tool_preconditions;
pub mod tool_registry;
pub mod tool_retrieval;
pub mod usage;
pub mod usage_ledger;
pub mod wire_format;

use pyo3::prelude::*;
use pyo3::types::PyModule;

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = crate::compat::register_submodule(parent, "runtime", "protocore._native.runtime")?;
    answer_narration::register(&m)?;
    candidate_delivery::register(&m)?;
    chain_parser::register(&m)?;
    context::register(&m)?;
    deadline_clock::register(&m)?;
    events::register(&m)?;
    execution_profile::register(&m)?;
    intent::register(&m)?;
    lanes::register(&m)?;
    live_control::register(&m)?;
    llm::register(&m)?;
    longfile_convergence::register(&m)?;
    loop_guard::register(&m)?;
    loop_state::register(&m)?;
    pending_reads::register(&m)?;
    prompt_caching::register(&m)?;
    query_engine::register(&m)?;
    result_eviction::register(&m)?;
    run_tool_preconditions::register(&m)?;
    run_work_budget::register(&m)?;
    runtime_constants::register(&m)?;
    skill_index::register(&m)?;
    soft_stop::register(&m)?;
    subagent_budget::register(&m)?;
    token_counting::register(&m)?;
    tool_dispatch::register(&m)?;
    tool_permission::register(&m)?;
    tool_preconditions::register(&m)?;
    tool_registry::register(&m)?;
    tool_retrieval::register(&m)?;
    usage::register(&m)?;
    usage_ledger::register(&m)?;
    wire_format::register(&m)?;
    Ok(())
}
