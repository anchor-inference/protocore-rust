// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Binding of the in-memory adapters.

use pyo3::prelude::*;

pub(crate) mod asyncdef;
pub(crate) mod coro;
pub(crate) mod llm;

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    coro::register(m)?;
    llm::register(m)?;
    Ok(())
}
