// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Binding of `LoopConstants`, its provider, the token budgets, the native
//! token estimator, the constants registry contract and `json_utils`.

pub(crate) mod budgets;
mod config;
mod estimator;
pub(crate) mod json_utils;
mod provider;
mod registry;

use pyo3::prelude::*;

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    crate::types::runtime_constants::register(m)?;
    estimator::register(m)?;
    budgets::register(m)?;
    provider::register(m)?;
    config::register(m)?;
    registry::register(m)?;
    json_utils::register(m)?;
    Ok(())
}
