// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.constants` and `protocore.runtime.error_kinds`: the crate's
//! constants under the pin's names.

use protocore::constants::{INTEGER_CONSTANTS, TEXT_CONSTANTS};
use protocore::runtime::error_kinds::INTERNAL_ERROR_KIND;
use pyo3::prelude::*;

use crate::surface::namespace::publish;

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    for (name, value) in INTEGER_CONSTANTS {
        publish(m, "protocore.constants", name, value)?;
    }
    for (name, value) in TEXT_CONSTANTS {
        publish(m, "protocore.constants", name, value)?;
    }
    publish(
        m,
        "protocore.runtime.error_kinds",
        "INTERNAL_ERROR_KIND",
        INTERNAL_ERROR_KIND,
    )?;
    Ok(())
}
