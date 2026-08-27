// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::sync::Mutex;

use indexmap::IndexMap;
use pyo3::prelude::*;
use pyo3::types::{PyList, PyModule};

use protocore::contracts::tool_registry::ToolVisibilityPolicy;
use protocore::runtime::tool_registry::{
    ToolView, compute_effective_surface, filter_by_whitelist, list_all, list_for_tenant, search,
};

use crate::compat::register_submodule;
use crate::contracts::tool_registry::policy_from_py;

/// The registry keeps the host's own tool objects, so what a lookup hands back
/// is the object that was registered rather than a copy of it.
pub(crate) type Catalogue = IndexMap<String, Py<PyAny>>;

/// A copy of the catalogue taken under the lock.
///
/// Every attribute a tool answers is read off this copy with the lock already
/// released. A tool's `definition` is a property the host wrote: it may reach
/// back into the registry, and it may release the interpreter to do I/O. Either
/// one, under a lock that does not recurse, is a deadlock — so the lock covers
/// the map and nothing else, which is what the reference implementation does
/// with its own.
pub(crate) type Snapshot = Vec<(String, Py<PyAny>)>;

/// Read the optional multilingual retrieval hint off a tool.
///
/// A plain tool that never declares one stays supported, and a hint that is not
/// a string is treated as absent. The hint joins the discovery corpus only.
pub(crate) fn search_hint(tool: &Bound<'_, PyAny>) -> String {
    tool.getattr("search_hint")
        .ok()
        .and_then(|value| value.extract::<String>().ok())
        .unwrap_or_default()
}

pub(crate) fn always_load(tool: &Bound<'_, PyAny>) -> bool {
    tool.getattr("always_load")
        .ok()
        .and_then(|value| value.is_truthy().ok())
        .unwrap_or(false)
}

pub(crate) fn tool_name(tool: &Bound<'_, PyAny>) -> PyResult<String> {
    tool.getattr("name")?.extract()
}

/// Build the catalogue's view of every registered tool, in registration order.
///
/// Only the paths that rank tools ask for this, because only they need what a
/// tool advertises; a plain listing reads nothing off the tool at all.
pub(crate) fn views(py: Python<'_>, tools: &Snapshot) -> PyResult<Vec<ToolView>> {
    let mut out = Vec::with_capacity(tools.len());
    for (name, tool) in tools {
        let tool = tool.bind(py);
        let description = tool
            .getattr("definition")?
            .getattr("description")?
            .extract::<String>()
            .unwrap_or_default();
        out.push(ToolView {
            name: name.clone(),
            description,
            search_hint: search_hint(tool),
            always_load: always_load(tool),
        });
    }
    Ok(out)
}

/// The names alone, for a listing that never reads a tool.
pub(crate) fn name_views(tools: &Snapshot) -> Vec<ToolView> {
    tools
        .iter()
        .map(|(name, _)| ToolView {
            name: name.clone(),
            description: String::new(),
            search_hint: String::new(),
            always_load: false,
        })
        .collect()
}

/// Hand a selection of catalogue positions back as the registered objects.
pub(crate) fn selected(py: Python<'_>, tools: &Snapshot, selection: Vec<usize>) -> PyResult<Py<PyAny>> {
    let items: Vec<Py<PyAny>> = selection
        .into_iter()
        .filter_map(|index| tools.get(index).map(|(_, tool)| tool.clone_ref(py)))
        .collect();
    Ok(PyList::new(py, items)?.into_any().unbind())
}

pub(crate) fn string_sequence(obj: Option<&Bound<'_, PyAny>>) -> PyResult<Option<Vec<String>>> {
    let Some(obj) = obj else {
        return Ok(None);
    };
    if obj.is_none() {
        return Ok(None);
    }
    let mut out = Vec::new();
    for entry in obj.try_iter()? {
        out.push(entry?.extract::<String>()?);
    }
    Ok(Some(out))
}

/// In-core, thread-safe, BM25-ranked tool catalogue.
///
/// Registration is idempotent on the tool's name, so re-registering the same
/// name replaces the binding in place — which is how a tenant override swaps an
/// implementation at admission time without disturbing the order anything else
/// is listed in.
#[pyclass(frozen, subclass, name = "ToolRegistry", module = "protocore.runtime.tool_registry")]
pub(crate) struct PyToolRegistry {
    tools: Mutex<Catalogue>,
}

impl PyToolRegistry {
    /// A copy of the catalogue, taken under the lock and used without it.
    fn snapshot(&self, py: Python<'_>) -> Snapshot {
        self.tools
            .lock()
            .expect("tool catalogue")
            .iter()
            .map(|(name, tool)| (name.clone(), tool.clone_ref(py)))
            .collect()
    }
}

#[pymethods]
impl PyToolRegistry {
    #[new]
    #[pyo3(signature = (tools=None))]
    fn new(tools: Option<Bound<'_, PyAny>>) -> PyResult<Self> {
        let registry = Self {
            tools: Mutex::new(IndexMap::new()),
        };
        if let Some(tools) = tools {
            if !tools.is_none() {
                for tool in tools.try_iter()? {
                    registry.register(tool?)?;
                }
            }
        }
        Ok(registry)
    }

    /// Register a tool; idempotent on its name.
    fn register(&self, tool: Bound<'_, PyAny>) -> PyResult<()> {
        let name = tool_name(&tool)?;
        self.tools
            .lock()
            .expect("tool catalogue")
            .insert(name, tool.unbind());
        Ok(())
    }

    /// Remove a tool by name; absent is not an error.
    fn unregister(&self, name: &str) {
        self.tools.lock().expect("tool catalogue").shift_remove(name);
    }

    /// The registered tool, or `None`.
    fn get(&self, py: Python<'_>, name: &str) -> Option<Py<PyAny>> {
        self.tools
            .lock()
            .expect("tool catalogue")
            .get(name)
            .map(|tool| tool.clone_ref(py))
    }

    /// Every registered tool, by name.
    fn list_all(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let tools = self.snapshot(py);
        let selection = list_all(&name_views(&tools));
        selected(py, &tools, selection)
    }

    /// The tools visible to a tenant once the visibility policy has run.
    ///
    /// The tenant id is part of the contract and unused: this catalogue is a
    /// single namespace, and a host that scopes per tenant supplies its own.
    fn list_for_tenant(
        &self,
        py: Python<'_>,
        tenant_id: &str,
        policy: Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let _ = tenant_id;
        let policy = policy_from_py(&policy)?;
        let tools = self.snapshot(py);
        let selection = list_for_tenant(&name_views(&tools), &policy);
        selected(py, &tools, selection)
    }

    /// Resolve a flat name list against the catalogue, dropping the unknown.
    fn filter_by_whitelist(&self, py: Python<'_>, names: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let names = string_sequence(Some(&names))?.unwrap_or_default();
        let tools = self.snapshot(py);
        let selection = filter_by_whitelist(&name_views(&tools), &names);
        selected(py, &tools, selection)
    }

    /// BM25 search across the policy-filtered pool.
    #[pyo3(signature = (query, *, top_k, tenant_id="".to_string(), whitelist=None, policy=None))]
    fn search(
        &self,
        py: Python<'_>,
        query: &str,
        top_k: i64,
        tenant_id: String,
        whitelist: Option<Bound<'_, PyAny>>,
        policy: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        let _ = tenant_id;
        let whitelist = string_sequence(whitelist.as_ref())?;
        let policy: Option<ToolVisibilityPolicy> = match policy {
            None => None,
            Some(obj) if obj.is_none() => None,
            Some(obj) => Some(policy_from_py(&obj)?),
        };
        let tools = self.snapshot(py);
        let selection = search(
            &views(py, &tools)?,
            query,
            top_k,
            whitelist.as_deref(),
            policy.as_ref(),
        );
        selected(py, &tools, selection)
    }

    /// The advertised surface for one turn: policy, then clip, then discovery.
    #[pyo3(signature = (tenant_id, policy, *, query="".to_string(), top_k=None))]
    fn compute_effective_surface(
        &self,
        py: Python<'_>,
        tenant_id: &str,
        policy: Bound<'_, PyAny>,
        query: String,
        top_k: Option<i64>,
    ) -> PyResult<Py<PyAny>> {
        let _ = tenant_id;
        let policy = policy_from_py(&policy)?;
        let tools = self.snapshot(py);
        let selection = compute_effective_surface(&views(py, &tools)?, &policy, &query, top_k);
        let mut definitions: Vec<Py<PyAny>> = Vec::with_capacity(selection.len());
        for index in selection {
            let Some((_, tool)) = tools.get(index) else {
                continue;
            };
            definitions.push(tool.bind(py).getattr("definition")?.unbind());
        }
        Ok(PyList::new(py, definitions)?.into_any().unbind())
    }

    fn __len__(&self) -> usize {
        self.tools.lock().expect("tool catalogue").len()
    }

    fn __contains__(&self, name: Bound<'_, PyAny>) -> bool {
        let Ok(name) = name.extract::<String>() else {
            return false;
        };
        self.tools
            .lock()
            .expect("tool catalogue")
            .contains_key(&name)
    }
}

/// A tool's optional multilingual retrieval hint.
///
/// Read off the tool rather than required of it, so a plain tool without the
/// declaration is still a tool. The hint joins the discovery corpus only,
/// never the wire description.
#[pyfunction]
#[pyo3(name = "_search_hint")]
fn search_hint_py(tool: &Bound<'_, PyAny>) -> String {
    search_hint(tool)
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "tool_registry",
        "protocore._native.runtime.tool_registry",
    )?;
    m.add_class::<PyToolRegistry>()?;
    m.add_function(wrap_pyfunction!(search_hint_py, &m)?)?;
    Ok(())
}
