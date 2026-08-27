// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::prelude::*;
use pyo3::types::{PyList, PyModule};

use protocore::runtime::finalization_contract::{
    self as contract, CONTRACT_CLOSE_TAG, CONTRACT_OPEN_TAG,
};

use crate::compat::register_submodule;
use crate::contracts::attempt_ledger::wrap_declarations;

/// The leader's finalization-contract prompt section.
///
/// `workspace_visible_to_user` defaults true, so a caller that does not pass
/// it renders the block exactly as the unconditional version did.
#[pyfunction]
#[pyo3(
    name = "build_finalization_contract_block",
    signature = (*, workspace_visible_to_user = true)
)]
fn build_finalization_contract_block_py(workspace_visible_to_user: bool) -> String {
    contract::build_finalization_contract_block(workspace_visible_to_user)
}

/// Extract the declarations from a `<finalization_contract>` block.
///
/// Never raises: a malformed contract degrades to "no declarations", which the
/// gate reads as an unknown outcome.
#[pyfunction]
#[pyo3(name = "parse_finalization_contract")]
fn parse_finalization_contract_py(
    py: Python<'_>,
    text: Option<&str>,
) -> PyResult<Py<PyList>> {
    wrap_declarations(
        py,
        contract::parse_finalization_contract(text.unwrap_or("")),
    )
}

/// Whether a declared path is an unfilled template placeholder.
#[pyfunction]
#[pyo3(name = "_is_placeholder_path")]
fn is_placeholder_path_py(path: &str) -> bool {
    contract::is_placeholder_path(path)
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "finalization_contract",
        "protocore._native.runtime.finalization_contract",
    )?;
    m.add("CONTRACT_OPEN_TAG", CONTRACT_OPEN_TAG)?;
    m.add("CONTRACT_CLOSE_TAG", CONTRACT_CLOSE_TAG)?;
    m.add_function(wrap_pyfunction!(build_finalization_contract_block_py, &m)?)?;
    m.add_function(wrap_pyfunction!(parse_finalization_contract_py, &m)?)?;
    m.add_function(wrap_pyfunction!(is_placeholder_path_py, &m)?)?;
    m.add(
        "_PLACEHOLDER_PATHS",
        pyo3::types::PyFrozenSet::new(m.py(), contract::PLACEHOLDER_PATHS)?,
    )?;
    m.add("_RECEIPT_VISIBLE_RU", contract::RECEIPT_VISIBLE_RU)?;
    m.add("_RECEIPT_VISIBLE_EN", contract::RECEIPT_VISIBLE_EN)?;
    m.add("_RECEIPT_CHAT_ONLY_RU", contract::RECEIPT_CHAT_ONLY_RU)?;
    m.add("_RECEIPT_CHAT_ONLY_EN", contract::RECEIPT_CHAT_ONLY_EN)?;
    m.add(
        "_LEADER_FINALIZATION_CONTRACT_PROMPT",
        contract::LEADER_FINALIZATION_CONTRACT_PROMPT,
    )?;
    Ok(())
}
