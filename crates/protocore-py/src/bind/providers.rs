// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Binding of the pure providers.

use pyo3::prelude::*;

pub(crate) mod support;
pub(crate) mod text_tool_calls;

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    text_tool_calls::register(m)?;
    Ok(())
}
