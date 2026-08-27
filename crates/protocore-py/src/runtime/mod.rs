// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Bindings for the pure-core runtime utilities.

pub mod chain_parser;
pub mod context;
pub mod events;
pub mod loop_state;
pub mod token_counting;
pub mod tool_dispatch;
pub mod tool_permission;
pub mod tool_preconditions;
pub mod tool_registry;
pub mod tool_retrieval;
pub mod wire_format;

use pyo3::prelude::*;
use pyo3::types::PyModule;

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = crate::compat::register_submodule(parent, "runtime", "protocore._native.runtime")?;
    chain_parser::register(&m)?;
    context::register(&m)?;
    events::register(&m)?;
    loop_state::register(&m)?;
    token_counting::register(&m)?;
    tool_dispatch::register(&m)?;
    tool_permission::register(&m)?;
    tool_preconditions::register(&m)?;
    tool_registry::register(&m)?;
    tool_retrieval::register(&m)?;
    wire_format::register(&m)?;
    Ok(())
}
