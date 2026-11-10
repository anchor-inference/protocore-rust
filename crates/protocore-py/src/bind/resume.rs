// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Binding of the resume area: resuming a run: snapshots, interrupts, background work, skills and live control.
//!
//! Every decision is the crate's; this side converts the Python objects it
//! is handed and registers the names the facade imports from the extension.

use pyo3::prelude::*;

pub(crate) fn register(_m: &Bound<'_, PyModule>) -> PyResult<()> {
    Ok(())
}
