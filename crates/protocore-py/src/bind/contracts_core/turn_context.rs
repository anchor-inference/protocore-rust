// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.contracts.turn_context`: `TurnContextRequest`.

use pyo3::prelude::*;

use crate::native_dataclass;

const MODULE: &str = "protocore.contracts.turn_context";

native_dataclass!(
    PyTurnContextRequest,
    "TurnContextRequest",
    "protocore.contracts.turn_context"
);

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_class::<PyTurnContextRequest>()?;
    Ok(())
}
