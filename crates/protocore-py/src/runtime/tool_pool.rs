// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::HashSet;

use pyo3::prelude::*;
use pyo3::types::{PyList, PyModule};

use protocore::runtime::tool_pool::{PoolEntry, selected_indexes};

use crate::compat::register_submodule;
use crate::contracts::tool_registry::policy_from_py;

/// Build the per-turn tool pool: top-K by retrieval, pinned first.
///
/// The registry is read through the protocol every implementation carries, so
/// a host's own registry assembles the same way the core one does. The tools
/// that come back are the registry's own objects — the caller needs both the
/// schema it shows the model and the tool it dispatches through.
///
/// `context_query` empty means no retrieval: the policy-filtered catalog comes
/// back in name order. `whitelist` absent means no narrowing; present and
/// empty means the same, because a dispatch that named no tools is not a
/// dispatch with none.
#[pyfunction]
#[pyo3(
    name = "assemble_tool_pool",
    signature = (
        *,
        registry,
        tenant_id,
        visibility_policy,
        context_query = String::new(),
        max_tools_in_context,
        whitelist = None,
    )
)]
fn assemble_tool_pool_py(
    py: Python<'_>,
    registry: Bound<'_, PyAny>,
    tenant_id: Bound<'_, PyAny>,
    visibility_policy: Bound<'_, PyAny>,
    context_query: String,
    max_tools_in_context: i64,
    whitelist: Option<Bound<'_, PyAny>>,
) -> PyResult<Py<PyList>> {
    let listed = registry.call_method1(
        "list_for_tenant",
        (tenant_id, visibility_policy.clone()),
    )?;
    let mut tools: Vec<Py<PyAny>> = Vec::new();
    let mut entries: Vec<PoolEntry> = Vec::new();
    for item in listed.try_iter()? {
        let tool = item?;
        let name: String = tool.getattr("name")?.extract()?;
        // The description is only read once the catalog has to be clipped, but
        // it is read here so a tool that cannot describe itself fails in the
        // same place whichever path the assembly takes.
        let description: String = tool
            .getattr("definition")?
            .getattr("description")?
            .extract()
            .unwrap_or_default();
        entries.push(PoolEntry { name, description });
        tools.push(tool.unbind());
    }

    let allowed: Option<Vec<String>> = match &whitelist {
        None => None,
        Some(value) if value.is_none() => None,
        Some(value) => Some(value.extract()?),
    };
    let pinned: HashSet<String> = policy_from_py(&visibility_policy)?.pinned;

    let picked = selected_indexes(
        &entries,
        allowed.as_deref(),
        &context_query,
        max_tools_in_context,
        &pinned,
    );
    let out = PyList::empty(py);
    for idx in picked {
        out.append(&tools[idx])?;
    }
    Ok(out.unbind())
}

/// Assemble a pool when the concrete registry is in hand.
///
/// Forwards to the protocol reading above; it exists as a typed seam for a
/// caller that knows which registry it holds and wants to say so.
#[pyfunction]
#[pyo3(
    name = "assemble_tool_pool_from_concrete",
    signature = (
        *,
        registry,
        tenant_id,
        visibility_policy,
        context_query = String::new(),
        max_tools_in_context,
        whitelist = None,
    )
)]
fn assemble_tool_pool_from_concrete_py(
    py: Python<'_>,
    registry: Bound<'_, PyAny>,
    tenant_id: Bound<'_, PyAny>,
    visibility_policy: Bound<'_, PyAny>,
    context_query: String,
    max_tools_in_context: i64,
    whitelist: Option<Bound<'_, PyAny>>,
) -> PyResult<Py<PyList>> {
    assemble_tool_pool_py(
        py,
        registry,
        tenant_id,
        visibility_policy,
        context_query,
        max_tools_in_context,
        whitelist,
    )
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(parent, "tool_pool", "protocore._native.runtime.tool_pool")?;
    m.add_function(wrap_pyfunction!(assemble_tool_pool_py, &m)?)?;
    m.add_function(wrap_pyfunction!(assemble_tool_pool_from_concrete_py, &m)?)?;
    Ok(())
}
