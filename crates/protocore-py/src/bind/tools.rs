// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Binding of the tool registry, retrieval, surface and the built-in tools.
//!
//! Built: `runtime.stemmers`, `runtime.text_analysis`,
//! `runtime.tool_retrieval`, `runtime.tool_surface`, `runtime.tool_registry`
//! (over the crate's modules of the same names). The deferral and the
//! built-in tools are still stand-ins (`docs/native/tools.md`).

use pyo3::prelude::*;

mod ask_user;
mod deferral;
mod deferral_engine;
mod memory;
mod memory_tools;
mod native_class;
mod registry;
mod retrieval;
mod script;
mod surface;
mod text;
mod tool_search;
mod tool_search_tool;

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    text::register(m)?;
    retrieval::register(m)?;
    surface::register(m)?;
    registry::register(m)?;
    ask_user::register(m)?;
    memory::register(m)?;
    tool_search::register(m)?;
    deferral::register(m)?;
    Ok(())
}
