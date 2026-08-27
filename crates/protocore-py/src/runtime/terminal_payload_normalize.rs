// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::prelude::*;
use pyo3::types::PyModule;

use protocore::runtime::terminal_payload_normalize as normalize;

use crate::compat::register_submodule;

/// Return `text` normalized for terminal-answer submission.
///
/// `sentinels` is accepted and not applied: the unescape already puts the
/// canonical markers in the message, and the parameter is here so a host
/// validator has a seam to read them from rather than re-deriving the set in
/// another repo.
#[pyfunction]
#[pyo3(
    name = "normalize_terminal_text",
    signature = (text, *, entity_unescape, sentinels = Vec::new())
)]
fn normalize_terminal_text_py(
    text: Option<String>,
    entity_unescape: bool,
    sentinels: Vec<String>,
) -> Option<String> {
    normalize::normalize_terminal_text(text.as_deref(), entity_unescape, &sentinels)
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "terminal_payload_normalize",
        "protocore._native.runtime.terminal_payload_normalize",
    )?;
    m.add_function(wrap_pyfunction!(normalize_terminal_text_py, &m)?)?;
    Ok(())
}
