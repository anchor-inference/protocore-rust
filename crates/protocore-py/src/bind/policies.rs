// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Python names of the turn policies, loop strategies and usage accounting.
//!
//! Every decision is the crate's (`protocore::runtime::<module>`); this side
//! reads the Python objects it is handed and builds the Python objects the
//! reference returns. The result records that are plain dataclasses
//! (`LoopGuardHit`, `DeadlineClockRestore`) and the exceptions stay the
//! facade's classes, copied from the pin and read from the facade module when
//! a function runs, never while the extension loads.

use pyo3::prelude::*;

pub(crate) mod class_coordinates;
mod classes;
mod correctness_glue;
mod deadline_clock;
mod engine;
mod execution_profile;
mod fire_lifecycle;
mod host_engine;
mod host_fns;
mod host_turn;
mod loop_guard;
mod loop_strategies;
mod per_iteration;
pub(crate) mod plan_stream;
mod policy_leaves;
mod pyvalue;
pub(crate) mod records;
mod registry;
pub(crate) mod turn_engine;

pub(crate) use fire_lifecycle::registry_replaced as lifecycle_registry_replaced;

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    deadline_clock::register(m)?;
    engine::register(m)?;
    execution_profile::register(m)?;
    fire_lifecycle::register(m)?;
    correctness_glue::register(m)?;
    loop_guard::register(m)?;
    loop_strategies::register(m)?;
    per_iteration::register(m)?;
    plan_stream::register(m)?;
    policy_leaves::register(m)?;
    classes::register(m)?;
    records::register(m)?;
    registry::register(m)?;
    Ok(())
}
