// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::prelude::*;
use pyo3::types::PyModule;

use protocore::contracts::references::{normalize_ref, strip_sublocator};

#[pyfunction(name = "normalize_ref")]
#[pyo3(signature = (s, *, strip_extension=false, casefold=false))]
fn py_normalize_ref(s: Bound<'_, PyAny>, strip_extension: bool, casefold: bool) -> String {
    match s.extract::<String>() {
        Ok(text) => normalize_ref(&text, strip_extension, casefold),
        Err(_) => String::new(),
    }
}

#[pyfunction(name = "strip_sublocator")]
fn py_strip_sublocator(s: &str) -> String {
    strip_sublocator(s)
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = parent.py();
    let m = crate::compat::register_submodule(
        parent,
        "references",
        "protocore._native.contracts.references",
    )?;
    m.add_function(wrap_pyfunction!(py_normalize_ref, &m)?)?;
    m.add_function(wrap_pyfunction!(py_strip_sublocator, &m)?)?;
    let re = py.import("re")?;
    // Python tests import SUBLOCATOR_RE; provide a compatible pattern object.
    let compiled = re.call_method1("compile", (r"((?<!&)#.*|:\d+(?::\d+)?)$",))?;
    m.add("SUBLOCATOR_RE", compiled)?;
    Ok(())
}
