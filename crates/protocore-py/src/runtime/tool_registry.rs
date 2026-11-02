// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyModule};

use protocore::contracts::tool_registry::ToolVisibilityPolicy;
use protocore::runtime::tool_registry::{
    ToolView, compute_effective_surface, filter_by_whitelist, floored_visible_tools, list_all,
    list_for_tenant, search,
};

use crate::compat::register_submodule;
use crate::contracts::tool_registry::policy_from_py;

/// The catalogue a registry decides from, held the way the reference holds it.
///
/// The reference keeps a plain dictionary of name to tool, and a caller that
/// has already resolved a tool writes it straight in rather than going back
/// through registration. So this is that dictionary and not a copy of it:
/// every read the registry makes goes through it, and a write from outside is
/// seen by the next read. The tools in it are the host's own objects, so what
/// a lookup hands back is the object that was put there.
///
/// The re-entrant lock beside it is the reference's own, for the same reason:
/// the catalogue is written from a background task and read from the per-turn
/// generator, and a caller that wants both to see one consistent change holds
/// the same lock the registry holds.
pub(crate) struct Catalogue {
    tools: Py<PyDict>,
    lock: Option<Py<PyAny>>,
}

impl Catalogue {
    /// A catalogue with the re-entrant lock the registry guards it with.
    pub(crate) fn locked(py: Python<'_>) -> PyResult<Self> {
        Ok(Self {
            tools: PyDict::new(py).unbind(),
            lock: Some(py.import("threading")?.call_method0("RLock")?.unbind()),
        })
    }

    /// A catalogue with no lock, for a double that is never shared.
    pub(crate) fn plain(py: Python<'_>) -> Self {
        Self {
            tools: PyDict::new(py).unbind(),
            lock: None,
        }
    }

    /// The mapping itself, for a caller that reaches into it.
    pub(crate) fn tools(&self, py: Python<'_>) -> Py<PyDict> {
        self.tools.clone_ref(py)
    }

    /// The lock the registry guards the mapping with.
    pub(crate) fn lock(&self, py: Python<'_>) -> Option<Py<PyAny>> {
        self.lock.as_ref().map(|lock| lock.clone_ref(py))
    }

    /// Run one step with the lock held, the way `with self._lock:` does.
    fn holding<T>(
        &self,
        py: Python<'_>,
        step: impl FnOnce(&Bound<'_, PyDict>) -> PyResult<T>,
    ) -> PyResult<T> {
        let Some(lock) = self.lock.as_ref() else {
            return step(self.tools.bind(py));
        };
        let lock = lock.bind(py);
        lock.call_method0("acquire")?;
        let outcome = step(self.tools.bind(py));
        lock.call_method0("release")?;
        outcome
    }

    /// A copy of the catalogue, taken under the lock and used without it.
    ///
    /// Every attribute a tool answers is read off this copy with the lock
    /// already released. A tool's `definition` is a property the host wrote:
    /// it may reach back into the registry, and it may release the interpreter
    /// to do I/O. Either one, under a lock that a second holder is waiting on,
    /// is a stall — so the lock covers the map and nothing else, which is what
    /// the reference does with its own.
    pub(crate) fn snapshot(&self, py: Python<'_>) -> PyResult<Snapshot> {
        self.holding(py, |tools| {
            let mut out = Snapshot::with_capacity(tools.len());
            for (key, value) in tools.iter() {
                let Ok(name) = key.extract::<String>() else {
                    continue;
                };
                out.push((name, value.unbind()));
            }
            Ok(out)
        })
    }

    pub(crate) fn insert(
        &self,
        py: Python<'_>,
        name: &str,
        tool: Bound<'_, PyAny>,
    ) -> PyResult<()> {
        self.holding(py, |tools| tools.set_item(name, tool))
    }

    pub(crate) fn remove(&self, py: Python<'_>, name: &str) -> PyResult<()> {
        self.holding(py, |tools| {
            if tools.contains(name)? {
                tools.del_item(name)?;
            }
            Ok(())
        })
    }

    pub(crate) fn get(&self, py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
        self.holding(py, |tools| {
            Ok(tools.get_item(name)?.map(|tool| tool.unbind()))
        })
    }

    pub(crate) fn len(&self, py: Python<'_>) -> PyResult<usize> {
        self.holding(py, |tools| Ok(tools.len()))
    }

    pub(crate) fn contains(&self, py: Python<'_>, name: &str) -> PyResult<bool> {
        self.holding(py, |tools| tools.contains(name))
    }
}

/// The catalogue's contents as a list, read once and used without the lock.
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
pub(crate) fn selected(
    py: Python<'_>,
    tools: &Snapshot,
    selection: Vec<usize>,
) -> PyResult<Py<PyAny>> {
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
#[pyclass(
    frozen,
    subclass,
    name = "ToolRegistry",
    module = "protocore.runtime.tool_registry"
)]
pub(crate) struct PyToolRegistry {
    tools: Catalogue,
}

#[pymethods]
impl PyToolRegistry {
    #[new]
    #[pyo3(signature = (tools=None))]
    fn new(py: Python<'_>, tools: Option<Bound<'_, PyAny>>) -> PyResult<Self> {
        let registry = Self {
            tools: Catalogue::locked(py)?,
        };
        if let Some(tools) = tools {
            if !tools.is_none() {
                for tool in tools.try_iter()? {
                    registry.register(py, tool?)?;
                }
            }
        }
        Ok(registry)
    }

    /// The catalogue itself, name to tool.
    ///
    /// This is the mapping the registry decides from, not a reading of it: a
    /// caller that has already resolved a tool writes it in here and the very
    /// next lookup finds it, which is how the reference is used.
    #[getter]
    #[pyo3(name = "_tools")]
    fn tools_map(&self, py: Python<'_>) -> Py<PyDict> {
        self.tools.tools(py)
    }

    /// The re-entrant lock the catalogue is guarded by.
    ///
    /// The catalogue is written from a background task and read from the
    /// per-turn generator. A caller that needs several of its own reads and
    /// writes to see one consistent catalogue holds this, the same object the
    /// registry holds while it reads.
    #[getter]
    #[pyo3(name = "_lock")]
    fn lock(&self, py: Python<'_>) -> Option<Py<PyAny>> {
        self.tools.lock(py)
    }

    /// Register a tool; idempotent on its name.
    fn register(&self, py: Python<'_>, tool: Bound<'_, PyAny>) -> PyResult<()> {
        let name = tool_name(&tool)?;
        self.tools.insert(py, &name, tool)
    }

    /// Remove a tool by name; absent is not an error.
    fn unregister(&self, py: Python<'_>, name: &str) -> PyResult<()> {
        self.tools.remove(py, name)
    }

    /// The registered tool, or `None`.
    fn get(&self, py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
        self.tools.get(py, name)
    }

    /// Every registered tool, by name.
    fn list_all(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let tools = self.tools.snapshot(py)?;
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
        let tools = self.tools.snapshot(py)?;
        let selection = list_for_tenant(&name_views(&tools), &policy);
        selected(py, &tools, selection)
    }

    /// Resolve a flat name list against the catalogue, dropping the unknown.
    fn filter_by_whitelist(&self, py: Python<'_>, names: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let names = string_sequence(Some(&names))?.unwrap_or_default();
        let tools = self.tools.snapshot(py)?;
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
        let tools = self.tools.snapshot(py)?;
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
        let tools = self.tools.snapshot(py)?;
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

    /// The policy-visible tools with the pinned floor re-admitted.
    ///
    /// A tenant whitelist that omits a forced-pinned tool would otherwise take
    /// the core surface floor away from that tenant, which is the collapse the
    /// floor exists to prevent; a tool the model has just pinned would be
    /// dispatch-callable and yet absent from the next turn's schema. So both
    /// are put back, and `blocked` still wins — an operator can hard-deny a
    /// tool against the floor.
    #[pyo3(name = "_floored_visible_tools")]
    fn floored_visible(
        &self,
        py: Python<'_>,
        tenant_id: &str,
        policy: Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let _ = tenant_id;
        let policy = policy_from_py(&policy)?;
        let tools = self.tools.snapshot(py)?;
        let selection = floored_visible_tools(&name_views(&tools), &policy);
        selected(py, &tools, selection)
    }

    fn __len__(&self, py: Python<'_>) -> PyResult<usize> {
        self.tools.len(py)
    }

    fn __contains__(&self, py: Python<'_>, name: Bound<'_, PyAny>) -> PyResult<bool> {
        let Ok(name) = name.extract::<String>() else {
            return Ok(false);
        };
        self.tools.contains(py, &name)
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
