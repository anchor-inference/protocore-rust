// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Binding of the in-memory adapters.

use pyo3::prelude::*;

pub(crate) mod asyncdef;
pub(crate) mod llm;
pub(crate) mod records;
pub(crate) mod registry;
pub(crate) mod runtime;
pub(crate) mod stores;
pub(crate) mod then;
pub(crate) mod work;

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    llm::register(m)?;
    stores::register(m)?;
    records::register(m)?;
    registry::register(m)?;
    work::register(m)?;
    runtime::register(m)?;
    Ok(())
}
