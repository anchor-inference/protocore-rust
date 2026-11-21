// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The extension's private native twins of six in-memory adapters, in
//! `protocore._rs._testing`: the LLM provider, blob store and event stream
//! the engine takes as its native ports, and the hook manager, skill store
//! and tool registry a turn is built with beside them. The engine's tests
//! and the benchmark measure the native turn on them. The package's
//! `protocore.tests_support` is the pin's Python and does not use them.

use pyo3::prelude::*;

pub(crate) mod asyncdef;
pub(crate) mod llm;
pub(crate) mod records;
pub(crate) mod registry;
pub(crate) mod stores;
pub(crate) mod then;

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    llm::register(m)?;
    stores::register(m)?;
    records::register(m)?;
    registry::register(m)?;
    Ok(())
}
