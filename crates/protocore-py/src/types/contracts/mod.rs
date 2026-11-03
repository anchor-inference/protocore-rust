// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The Python objects of the contracts: one file per module of
//! `protocore.contracts`, over the crate's `protocore::contracts`.

use pyo3::prelude::*;

pub mod constants;
pub mod interrupt;
pub mod llm;
pub mod types;

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    constants::register(m)?;
    interrupt::register(m)?;
    llm::register(m)?;
    types::register(m)?;
    Ok(())
}
