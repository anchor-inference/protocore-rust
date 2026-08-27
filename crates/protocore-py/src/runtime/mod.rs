// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Bindings for the pure-core runtime utilities.

pub mod adaptive_safety_band;
pub mod answer_narration;
pub mod background;
pub mod candidate_delivery;
pub mod chain_parser;
pub mod compact_checkpoint;
pub mod context;
pub mod correctness_bind;
pub mod deadline_clock;
pub mod events;
pub mod execution_profile;
pub mod finalization_contract;
pub mod finalization_gate;
pub mod intent;
pub mod lanes;
pub mod live_control;
pub mod llm;
pub mod longfile_convergence;
pub mod loop_guard;
pub mod loop_state;
pub mod loop_strategies;
pub mod path_policy;
pub mod pending_reads;
pub mod permission_widen;
pub mod prompt_caching;
pub mod query;
pub mod query_engine;
pub mod read_dedup_cache;
pub mod resilience;
pub mod result_eviction;
pub mod rules_activation;
pub mod run_tool_preconditions;
pub mod run_work_budget;
pub mod runtime_constants;
pub mod session_tree;
pub mod skill_index;
pub mod soft_stop;
pub mod subagent_budget;
pub mod telemetry;
pub mod terminal_payload_normalize;
pub mod token_counting;
pub mod tool_dispatch;
pub mod tool_permission;
pub mod tool_pool;
pub mod tool_preconditions;
pub mod tool_registry;
pub mod tool_result_split;
pub mod tool_retrieval;
pub mod typed_hooks;
pub mod usage;
pub mod usage_ledger;
pub mod wire_format;

use pyo3::prelude::*;
use pyo3::types::PyModule;

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = crate::compat::register_submodule(parent, "runtime", "protocore._native.runtime")?;
    adaptive_safety_band::register(&m)?;
    answer_narration::register(&m)?;
    background::register(&m)?;
    candidate_delivery::register(&m)?;
    chain_parser::register(&m)?;
    compact_checkpoint::register(&m)?;
    context::register(&m)?;
    correctness_bind::register(&m)?;
    deadline_clock::register(&m)?;
    events::register(&m)?;
    execution_profile::register(&m)?;
    finalization_contract::register(&m)?;
    finalization_gate::register(&m)?;
    intent::register(&m)?;
    lanes::register(&m)?;
    live_control::register(&m)?;
    llm::register(&m)?;
    longfile_convergence::register(&m)?;
    loop_guard::register(&m)?;
    loop_state::register(&m)?;
    loop_strategies::register(&m)?;
    path_policy::register(&m)?;
    pending_reads::register(&m)?;
    permission_widen::register(&m)?;
    prompt_caching::register(&m)?;
    query::register(&m)?;
    query_engine::register(&m)?;
    read_dedup_cache::register(&m)?;
    resilience::register(&m)?;
    result_eviction::register(&m)?;
    rules_activation::register(&m)?;
    run_tool_preconditions::register(&m)?;
    run_work_budget::register(&m)?;
    runtime_constants::register(&m)?;
    session_tree::register(&m)?;
    skill_index::register(&m)?;
    soft_stop::register(&m)?;
    subagent_budget::register(&m)?;
    telemetry::register(&m)?;
    terminal_payload_normalize::register(&m)?;
    token_counting::register(&m)?;
    tool_dispatch::register(&m)?;
    tool_permission::register(&m)?;
    tool_pool::register(&m)?;
    tool_preconditions::register(&m)?;
    tool_registry::register(&m)?;
    tool_result_split::register(&m)?;
    tool_retrieval::register(&m)?;
    typed_hooks::register(&m)?;
    usage::register(&m)?;
    usage_ledger::register(&m)?;
    wire_format::register(&m)?;
    Ok(())
}
