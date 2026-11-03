// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Python objects of the core data contracts.

use pyo3::prelude::*;

mod llm;
pub(crate) mod support;
mod tool_registry;

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    llm::register(m)?;
    tool_registry::register(m)?;
    Ok(())
}
