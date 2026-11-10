// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Binding of the terminal area: how a turn ends: terminal finalize, forced terminal call, soft stop, long-file convergence, narration, candidate delivery and pending reads.
//!
//! Every decision is the crate's; this side converts the Python objects it
//! is handed and registers the names the facade imports from the extension.

use pyo3::prelude::*;

pub(crate) fn register(_m: &Bound<'_, PyModule>) -> PyResult<()> {
    Ok(())
}
