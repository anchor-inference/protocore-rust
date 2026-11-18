// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Binding of the dispatch area: tool dispatch, permissions, preconditions, intent and outcomes.
//!
//! Every decision is the crate's; this side converts the Python objects it
//! is handed and registers the names the facade imports from the extension.

use pyo3::prelude::*;

pyo3::create_exception!(
    protocore._rs,
    NonToolResultShape,
    pyo3::exceptions::PyTypeError,
    "What a tool returned in place of a ToolResult; the message is its type's name."
);

mod child;
mod common;
mod deferred;
mod delegation;
mod dispatcher;
mod engine_calls;
mod history_calls;
mod host_dispatcher;
mod intent;
mod outcomes;
mod pairing;
mod parked_call;
mod permission;
mod post_init;
mod preconditions;
mod private_names;
mod query_names;
mod round_guards;
mod run_preconditions;
mod semaphore;
mod widen;

pub(crate) use deferred::outcome_from_py;
pub(crate) use dispatcher::outcome_to_py;
pub(crate) use intent::record_of as intent_record_of;

pub(crate) use host_dispatcher::host_dispatcher;
#[allow(
    unused_imports,
    reason = "installed by the engine area, which may land after this"
)]
pub(crate) use intent::install_record_hooks;

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    widen::register(m)?;
    child::register(m)?;
    permission::register(m)?;
    outcomes::register(m)?;
    intent::register(m)?;
    preconditions::register(m)?;
    run_preconditions::register(m)?;
    dispatcher::register(m)?;
    private_names::register(m)?;
    query_names::register(m)?;
    engine_calls::register(m)?;
    round_guards::register(m)?;
    deferred::register(m)?;
    semaphore::register(m)?;
    parked_call::register(m)?;
    history_calls::register(m)?;
    m.add(
        "NonToolResultShape",
        m.py().get_type::<NonToolResultShape>(),
    )?;
    delegation::register(m)?;
    pairing::register(m)?;
    Ok(())
}
