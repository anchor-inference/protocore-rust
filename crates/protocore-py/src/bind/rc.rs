// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Binding of `LoopConstants`, its provider, the token budgets and the
//! native token estimator.

mod budgets;
mod estimator;
mod provider;

use pyo3::prelude::*;

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    crate::types::runtime_constants::register(m)?;
    estimator::register(m)?;
    budgets::register(m)?;
    provider::register(m)?;
    Ok(())
}
