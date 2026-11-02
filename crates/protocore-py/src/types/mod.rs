// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Native types as Python objects: models, dataclasses and their Pydantic surface.

use pyo3::prelude::*;

pub mod dataclass;
pub mod model_catalog;
pub mod model_meta;
pub mod pydantic;
pub mod runtime_constants;
pub mod tool_roles;

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    tool_roles::register(m)?;
    Ok(())
}
