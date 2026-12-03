// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Private names of `protocore.runtime.query` built over the crate code the
//! turn runs: the constants and dataclasses of the module (`values`), the
//! engine's counters and predicates (`engine_calls`), the events and history
//! appends (`events`), the coroutines and async generators (`drives`,
//! `awaits`), the seams that consult a policy set (`consult`) and the
//! core's policy set itself (`core_policies`).
//! Each name calls the function the turn calls; none keeps logic of its own.

mod awaits;
mod common;
mod consult;
pub(crate) mod core_policies;
mod drives;
mod end_message;
mod engine_calls;
mod events;
mod values;

use pyo3::prelude::*;

use crate::surface::namespace;

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = namespace::module(m, common::MODULE)?;
    values::register(&ns)?;
    engine_calls::register(&ns)?;
    events::register(&ns)?;
    drives::register(&ns)?;
    awaits::register(&ns)?;
    consult::register(&ns)?;
    end_message::register(&ns)?;
    crate::bind::leaves::publish_lazy(m, common::MODULE, values::lazy)?;
    Ok(())
}
