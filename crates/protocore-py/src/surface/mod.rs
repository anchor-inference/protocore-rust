// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the facade reads from the extension besides the bound types.

use pyo3::prelude::*;

pub(crate) mod facade_signatures;
pub mod namespace;
pub mod unbuilt;

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    unbuilt::register(m)
}
