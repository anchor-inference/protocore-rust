// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `InMemoryToolRegistry` (`tests_support/adapters.py:2111`): tools by
//! name in registration order, groups by name, and the minimal surface the
//! reference computes (policy filter, pinned tools outside the `top_k`
//! clip, a substring rank for `search`).
//!
//! The tools and groups are the host's objects, kept as given; groups are
//! built by the contract's own `make_tool_group`, and `policy_admits` is the
//! contract's.

use indexmap::IndexMap;
use protocore::exec::lock::{Level, LevelLock};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyTuple};

use super::llm::MODULE;

const REGISTRY: &str = "protocore.contracts.tool_registry";

#[derive(Default)]
struct Registry {
    tools: IndexMap<String, Py<PyAny>>,
    groups: IndexMap<String, Py<PyAny>>,
}

crate::gc::trace_fields!(Registry { tools, groups });

#[pyclass(
    module = "protocore.tests_support.adapters",
    name = "InMemoryToolRegistry",
    subclass,
    dict,
    weakref,
    frozen
)]
pub(crate) struct PyInMemoryToolRegistry {
    state: LevelLock<Registry>,
}

crate::gc::gc_class!(PyInMemoryToolRegistry {
    traverse: [state],
    clear_shared: [state]
});

fn name_of(tool: &Bound<'_, PyAny>) -> PyResult<String> {
    tool.getattr("name")?.extract()
}

/// The values of a mapping, in its order, sorted by name (a stable sort).
fn sorted_by_name<'py>(
    py: Python<'py>,
    mut items: Vec<(String, Py<PyAny>)>,
) -> PyResult<Bound<'py, PyList>> {
    items.sort_by(|a, b| a.0.cmp(&b.0));
    PyList::new(py, items.into_iter().map(|(_, v)| v))
}

fn names(value: &Bound<'_, PyAny>) -> PyResult<Vec<String>> {
    value.try_iter()?.map(|n| n?.extract::<String>()).collect()
}

impl PyInMemoryToolRegistry {
    fn tools(&self, py: Python<'_>) -> Vec<(String, Py<PyAny>)> {
        self.state.with(|s| {
            s.tools
                .iter()
                .map(|(k, v)| (k.clone(), v.clone_ref(py)))
                .collect()
        })
    }

    /// `list_for_tenant`: the policy's visible set (all when empty), less
    /// its blocked names.
    fn visible(
        &self,
        py: Python<'_>,
        policy: &Bound<'_, PyAny>,
    ) -> PyResult<Vec<(String, Py<PyAny>)>> {
        let visible = policy.getattr("visible")?;
        let blocked = policy.getattr("blocked")?;
        let restrict = visible.is_truthy()?;
        let mut out = Vec::new();
        for (name, tool) in self.tools(py) {
            if restrict && !visible.contains(&name)? {
                continue;
            }
            if blocked.contains(&name)? {
                continue;
            }
            out.push((name, tool));
        }
        Ok(out)
    }
}

#[pymethods]
impl PyInMemoryToolRegistry {
    #[new]
    #[pyo3(signature = (*_args, **_kwargs))]
    fn new(_args: &Bound<'_, PyTuple>, _kwargs: Option<&Bound<'_, PyDict>>) -> Self {
        Self {
            state: LevelLock::new(Level::Cell, Registry::default()),
        }
    }

    fn register(&self, tool: &Bound<'_, PyAny>) -> PyResult<()> {
        let name = name_of(tool)?;
        let tool = tool.clone().unbind();
        self.state.with(|s| s.tools.insert(name, tool));
        Ok(())
    }

    #[pyo3(signature = (name, description, *, dynamic = false, prefix = None, load = "auto".to_owned(), instructions = String::new()))]
    // The reference's keyword parameters, one argument each.
    #[allow(clippy::too_many_arguments)]
    fn declare_group(
        &self,
        py: Python<'_>,
        name: String,
        description: Bound<'_, PyAny>,
        dynamic: bool,
        prefix: Option<Bound<'_, PyAny>>,
        load: String,
        instructions: String,
    ) -> PyResult<()> {
        let kwargs = PyDict::new(py);
        kwargs.set_item("dynamic", dynamic)?;
        kwargs.set_item("prefix", prefix)?;
        kwargs.set_item("load", load)?;
        kwargs.set_item("instructions", instructions)?;
        let group = py
            .import(REGISTRY)?
            .getattr("make_tool_group")?
            .call((&name, description), Some(&kwargs))?
            .unbind();
        self.state.with(|s| s.groups.insert(name, group));
        Ok(())
    }

    fn undeclare_group(&self, name: &str) {
        self.state.with(|s| s.groups.shift_remove(name));
    }

    fn tool_groups<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let groups = self.state.with(|s| {
            s.groups
                .values()
                .map(|g| g.clone_ref(py))
                .collect::<Vec<_>>()
        });
        let mut keyed = Vec::new();
        for group in groups {
            keyed.push((group.bind(py).getattr("name")?.extract::<String>()?, group));
        }
        sorted_by_name(py, keyed)
    }

    fn unregister(&self, name: &str) {
        self.state.with(|s| s.tools.shift_remove(name));
    }

    fn get(&self, py: Python<'_>, name: &str) -> Option<Py<PyAny>> {
        self.state
            .with(|s| s.tools.get(name).map(|t| t.clone_ref(py)))
    }

    fn list_all<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        sorted_by_name(py, self.tools(py))
    }

    fn list_for_tenant<'py>(
        &self,
        py: Python<'py>,
        tenant_id: &Bound<'_, PyAny>,
        policy: &Bound<'_, PyAny>,
    ) -> PyResult<Bound<'py, PyList>> {
        let _ = tenant_id;
        PyList::new(py, self.visible(py, policy)?.into_iter().map(|(_, t)| t))
    }

    fn filter_by_whitelist<'py>(
        &self,
        py: Python<'py>,
        names: &Bound<'_, PyAny>,
    ) -> PyResult<Bound<'py, PyList>> {
        let wanted = self::names(names)?;
        let found = self.state.with(|s| {
            wanted
                .iter()
                .filter_map(|n| s.tools.get(n).map(|t| (n.clone(), t.clone_ref(py))))
                .collect::<Vec<_>>()
        });
        sorted_by_name(py, found)
    }

    #[pyo3(signature = (query, *, top_k, tenant_id = String::new(), whitelist = None, policy = None, retrieval = None))]
    #[allow(clippy::too_many_arguments)]
    fn search<'py>(
        &self,
        py: Python<'py>,
        query: &str,
        top_k: i64,
        tenant_id: String,
        whitelist: Option<Bound<'_, PyAny>>,
        policy: Option<Bound<'_, PyAny>>,
        retrieval: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Bound<'py, PyList>> {
        let _ = (tenant_id, retrieval);
        let mut pool = self.tools(py);
        if let Some(whitelist) = whitelist.filter(|w| !w.is_none()) {
            let allow = names(&whitelist)?;
            pool.retain(|(name, _)| allow.contains(name));
        }
        if let Some(policy) = policy.filter(|p| !p.is_none()) {
            let admits = py.import(REGISTRY)?.getattr("policy_admits")?;
            let mut kept = Vec::new();
            for (name, tool) in pool {
                if admits.call1((&policy, &name))?.is_truthy()? {
                    kept.push((name, tool));
                }
            }
            pool = kept;
        }
        let q = query.to_lowercase();
        let q = protocore::providers::context_window::py_strip(&q).to_owned();
        let clip = |n: usize| -> usize {
            let top = top_k;
            let len = n as i64;
            (if top < 0 {
                (len + top).max(0)
            } else {
                top.min(len)
            }) as usize
        };
        if q.is_empty() {
            pool.sort_by(|a, b| a.0.cmp(&b.0));
            let end = clip(pool.len());
            return PyList::new(py, pool.into_iter().take(end).map(|(_, t)| t));
        }
        let mut scored = Vec::new();
        for (name, tool) in pool {
            let description: String = tool
                .bind(py)
                .getattr("definition")?
                .getattr("description")?
                .extract()?;
            let score = i32::from(description.to_lowercase().contains(&q));
            scored.push((score, name, tool));
        }
        scored.sort_by(|a, b| (-a.0, &a.1).cmp(&(-b.0, &b.1)));
        let end = clip(scored.len());
        PyList::new(py, scored.into_iter().take(end).map(|(_, _, t)| t))
    }

    #[pyo3(signature = (tenant_id, policy, *, query = String::new(), top_k = None, retrieval = None))]
    fn compute_effective_surface<'py>(
        &self,
        py: Python<'py>,
        tenant_id: &Bound<'_, PyAny>,
        policy: &Bound<'_, PyAny>,
        query: String,
        top_k: Option<i64>,
        retrieval: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Bound<'py, PyList>> {
        let _ = (tenant_id, query, retrieval);
        let tools = self.visible(py, policy)?;
        let out = PyList::empty(py);
        let Some(top_k) = top_k.filter(|k| *k > 0) else {
            for (_, tool) in tools {
                out.append(tool.bind(py).getattr("definition")?)?;
            }
            return Ok(out);
        };
        let mut pinned = names(&policy.getattr("pinned")?)?;
        pinned.extend(names(&policy.getattr("forced_pinned")?)?);
        let getattr = py.import("builtins")?.getattr("getattr")?;
        let mut others = 0;
        for (name, tool) in tools {
            let tool = tool.bind(py);
            let always = getattr.call1((tool, "always_load", false))?.is_truthy()?;
            if pinned.contains(&name) || always {
                out.append(tool.getattr("definition")?)?;
            } else if others < top_k {
                out.append(tool.getattr("definition")?)?;
                others += 1;
            }
        }
        Ok(out)
    }
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    crate::surface::namespace::publish(
        m,
        MODULE,
        "InMemoryToolRegistry",
        py.get_type::<PyInMemoryToolRegistry>().into_any(),
    )
}
