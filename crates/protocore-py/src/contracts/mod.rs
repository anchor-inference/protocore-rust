// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

pub mod ask_user;
pub mod attempt_ledger;
pub mod hooks;
pub mod lean_tool_surface;
pub mod llm;
pub mod memory;
#[macro_use]
pub mod py_model;
pub mod references;
pub mod resilience;
pub mod runtime_constants;
pub mod search;
pub mod skills;
pub mod terminal_answer_validation;
pub mod tool_action_preconditions;
pub mod tool_chunking;
pub mod tool_registry;
pub mod tools;
pub mod types;
pub mod verification;
pub mod workspace;

use pyo3::prelude::*;
use pyo3::types::PyModule;

use crate::compat::register_submodule;

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let contracts = register_submodule(parent, "contracts", "protocore._native.contracts")?;
    types::register(&contracts)?;
    runtime_constants::register(&contracts)?;
    references::register(&contracts)?;
    lean_tool_surface::register(&contracts)?;
    attempt_ledger::register(&contracts)?;
    tool_chunking::register(&contracts)?;
    memory::register(&contracts)?;
    workspace::register(&contracts)?;
    resilience::register(&contracts)?;
    skills::register(&contracts)?;
    terminal_answer_validation::register(&contracts)?;
    tool_action_preconditions::register(&contracts)?;
    ask_user::register(&contracts)?;
    tools::register(&contracts)?;
    verification::register(&contracts)?;
    llm::register(&contracts)?;
    hooks::register(&contracts)?;
    search::register(&contracts)?;
    tool_registry::register(&contracts)?;
    Ok(())
}
