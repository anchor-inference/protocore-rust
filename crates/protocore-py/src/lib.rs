// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore._native` — PyO3 extension for the drop-in Python package.
//!
//! Public imports go through `python/protocore/` and must not mention this
//! module. The extension is empty of runtime types until the corresponding
//! community files are exported; it already reports the lockstep version so
//! a future `maturin develop` smoke test has something to import.

use pyo3::prelude::*;

#[pymodule]
fn _native(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("__version__", protocore::VERSION)?;
    m.add("UPSTREAM_COMMIT", protocore::UPSTREAM_COMMIT)?;
    Ok(())
}
