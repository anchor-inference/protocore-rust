// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Python objects of the host adapted to the crate's ports.
//!
//! * [`native`] - the registry of native classes implementing a port and
//!   the routing of a native or partial port.

// The adapters that classify host objects land next; until then the areas
// building native classes are the registry's only callers.
#![allow(dead_code, reason = "the adapters read the registry once they land")]

use pyo3::prelude::*;

pub(crate) mod native;

pub(crate) fn register(_m: &Bound<'_, PyModule>) -> PyResult<()> {
    Ok(())
}
