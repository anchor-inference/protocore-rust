// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Python names of the crate's modules, one file per area.

use pyo3::prelude::*;

pub mod adapters;
pub mod context;
pub mod context_manager;
pub mod contracts_core;
pub mod contracts_stores;
pub mod dispatch;
pub mod hooks;
pub mod leaves;
pub mod policies;
pub mod prompts;
pub mod providers;
pub mod query_a;
pub mod query_b;
pub mod rc;
pub mod resume;
pub mod snapshot;
pub mod stream;
pub mod terminal;
pub mod tools;
pub mod window;

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    leaves::register(m)?;
    rc::register(m)?;
    contracts_core::register(m)?;
    contracts_stores::register(m)?;
    prompts::register(m)?;
    snapshot::register(m)?;
    tools::register(m)?;
    context::register(m)?;
    context_manager::register(m)?;
    policies::register(m)?;
    window::register(m)?;
    hooks::register(m)?;
    providers::register(m)?;
    adapters::register(m)?;
    stream::register(m)?;
    dispatch::register(m)?;
    terminal::register(m)?;
    resume::register(m)?;
    query_a::register(m)?;
    query_b::register(m)?;
    Ok(())
}
