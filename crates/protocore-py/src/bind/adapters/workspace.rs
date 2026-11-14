// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `InMemoryWorkspace` (`tests_support/adapters.py:923`): the atomic
//! idempotent write (create, replace or unchanged by `(scope, scope_key,
//! path)`), hard quotas, the scratch LRU collection, the drift guard,
//! scope fan-out lexical search with reinforcement, tenant isolation and
//! scope teardown.
//!
//! Units are the contract's `WorkspaceUnit` objects (the types area's),
//! kept as given and replaced by their own `model_copy`; paths, quotas,
//! collection, ranking and orders are here.

use indexmap::IndexMap;
use protocore::exec::lock::{Level, LevelLock};
use protocore::tests_support::adapters::stores::sha256_hex;
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyList, PyTuple};

use super::asyncdef::{AsyncMethod, Kind};
use super::llm::{MODULE, ready};
use super::memory::{SUBSTRING_BONUS, normalise, token_jaccard};

const WORKSPACE: &str = "protocore.contracts.workspace";
pub(crate) const DEFAULT_MAX_BYTES: i64 = 1_048_576;
pub(crate) const DEFAULT_MAX_UNITS_PER_SCOPE: i64 = 256;
pub(crate) const DEFAULT_MAX_SCOPE_BYTES: i64 = 33_554_432;
pub(crate) const SEARCHABLE_TEXT_MAX_BYTES: i64 = 65_536;

type Key = (String, String, String, String);

fn error(py: Python<'_>, class: &str, message: String) -> PyErr {
    match py
        .import(WORKSPACE)
        .and_then(|m| m.getattr(class))
        .and_then(|c| c.call1((message,)))
    {
        Ok(e) => PyErr::from_value(e),
        Err(e) => e,
    }
}

/// `repr()` of a str, as Python writes it.
fn repr(py: Python<'_>, text: &str) -> PyResult<String> {
    Ok(text.into_pyobject(py)?.repr()?.to_string())
}

/// `_path_safe(path)`: a workspace-relative path, or `WorkspacePathError`.
fn path_safe(py: Python<'_>, path: &str) -> PyResult<String> {
    if path
        .trim_matches(|c: char| protocore::json_utils::pystr::is_py_space(u32::from(c)))
        .is_empty()
    {
        return Err(error(py, "WorkspacePathError", "empty path denied".into()));
    }
    let shown = || repr(py, path);
    if path.chars().any(|c| (c as u32) < 0x20) {
        return Err(error(
            py,
            "WorkspacePathError",
            format!("control character denied: {}", shown()?),
        ));
    }
    if path.contains('\\') {
        return Err(error(
            py,
            "WorkspacePathError",
            format!("backslash denied: {}", shown()?),
        ));
    }
    if path.starts_with('/') {
        return Err(error(
            py,
            "WorkspacePathError",
            format!("absolute path denied: {}", shown()?),
        ));
    }
    let parts: Vec<&str> = path.split('/').collect();
    if parts.contains(&"..") {
        return Err(error(
            py,
            "WorkspacePathError",
            format!("parent-traversal denied: {}", shown()?),
        ));
    }
    if parts.contains(&"") {
        return Err(error(
            py,
            "WorkspacePathError",
            format!("empty segment denied: {}", shown()?),
        ));
    }
    Ok(path.to_owned())
}

#[pyfunction]
fn _path_safe(py: Python<'_>, path: &str) -> PyResult<String> {
    path_safe(py, path)
}

#[derive(Default)]
struct Store {
    units: IndexMap<Key, Py<PyAny>>,
    counter: u64,
}

crate::gc::trace_fields!(Store { units });

/// `InMemoryWorkspace()`.
#[pyclass(
    module = "protocore.tests_support.adapters",
    name = "InMemoryWorkspace",
    subclass,
    dict,
    weakref,
    frozen
)]
pub(crate) struct PyInMemoryWorkspace {
    store: LevelLock<Store>,
}

crate::gc::gc_class!(PyInMemoryWorkspace {
    traverse: [store],
    clear_shared: [store]
});

fn s(unit: &Bound<'_, PyAny>, field: &str) -> PyResult<String> {
    unit.getattr(field)?.extract()
}

fn i(unit: &Bound<'_, PyAny>, field: &str) -> PyResult<i64> {
    unit.getattr(field)?.extract()
}

fn timestamp(value: &Bound<'_, PyAny>) -> PyResult<f64> {
    value.call_method0("timestamp")?.extract()
}

fn now(py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
    let datetime = py.import("datetime")?;
    datetime
        .getattr("datetime")?
        .call_method1("now", (datetime.getattr("UTC")?,))
}

fn copy<'py>(unit: &Bound<'py, PyAny>, update: &Bound<'py, PyDict>) -> PyResult<Bound<'py, PyAny>> {
    let kwargs = PyDict::new(unit.py());
    kwargs.set_item("update", update)?;
    unit.call_method("model_copy", (), Some(&kwargs))
}

/// `unit.model_copy(update={"content": None})`: the manifest without its body.
fn manifest<'py>(unit: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let update = PyDict::new(unit.py());
    update.set_item("content", unit.py().None())?;
    copy(unit, &update)
}

fn reinforced<'py>(
    unit: &Bound<'py, PyAny>,
    stamp: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let update = PyDict::new(unit.py());
    update.set_item("access_count", unit.getattr("access_count")?.add(1)?)?;
    update.set_item("last_accessed_at", stamp)?;
    copy(unit, &update)
}

fn scope_value(scope: &Bound<'_, PyAny>) -> PyResult<String> {
    scope.getattr("value")?.extract()
}

fn require_key(py: Python<'_>, scope: &Bound<'_, PyAny>, scope_key: &str) -> PyResult<()> {
    if scope_key.is_empty() {
        return Err(error(
            py,
            "WorkspacePathError",
            format!(
                "scope_key required for scope={}",
                scope.getattr("value")?.repr()?
            ),
        ));
    }
    Ok(())
}

fn unique(items: Vec<String>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    items
        .into_iter()
        .filter(|i| seen.insert(i.clone()))
        .collect()
}

fn strings(value: &Bound<'_, PyAny>) -> PyResult<Vec<String>> {
    if value.is_none() {
        return Ok(Vec::new());
    }
    value.try_iter()?.map(|v| v?.extract::<String>()).collect()
}

impl PyInMemoryWorkspace {
    fn scope_units(
        &self,
        py: Python<'_>,
        tenant: &str,
        scope: &str,
        scope_key: &str,
    ) -> Vec<Py<PyAny>> {
        self.store.with(|st| {
            st.units
                .iter()
                .filter(|((t, sv, sk, _), _)| t == tenant && sv == scope && sk == scope_key)
                .map(|(_, u)| u.clone_ref(py))
                .collect()
        })
    }

    fn scope_bytes(
        &self,
        py: Python<'_>,
        tenant: &str,
        scope: &str,
        scope_key: &str,
    ) -> PyResult<i64> {
        let mut total = 0;
        for unit in self.scope_units(py, tenant, scope, scope_key) {
            total += i(unit.bind(py), "size_bytes")?;
        }
        Ok(total)
    }

    fn new_id(&self) -> String {
        let n = self.store.with(|st| {
            st.counter += 1;
            st.counter
        });
        format!("ws-{n:06}")
    }

    /// `_gc`: evict the least recently touched scratch units, never the
    /// protected one, until within both caps; refuse when still over.
    #[allow(clippy::too_many_arguments)]
    fn gc(
        &self,
        py: Python<'_>,
        tenant: &str,
        scope: &Bound<'_, PyAny>,
        scope_key: &str,
        max_units: i64,
        max_scope_bytes: i64,
        protect_id: Option<&str>,
        refuse_if_over: bool,
    ) -> PyResult<Vec<String>> {
        let sv = scope_value(scope)?;
        let scratch_life = py
            .import(WORKSPACE)?
            .getattr("WorkspaceLifecycle")?
            .getattr("scratch")?;
        let over = || -> PyResult<bool> {
            let units = self.scope_units(py, tenant, &sv, scope_key);
            if max_units > 0 && units.len() as i64 > max_units {
                return Ok(true);
            }
            if max_scope_bytes > 0 {
                let mut total = 0;
                for unit in &units {
                    total += i(unit.bind(py), "size_bytes")?;
                }
                if total > max_scope_bytes {
                    return Ok(true);
                }
            }
            Ok(false)
        };
        let mut evicted = Vec::new();
        while over()? {
            let mut scratch = Vec::new();
            for unit in self.scope_units(py, tenant, &sv, scope_key) {
                let u = unit.bind(py);
                let id = s(u, "id")?;
                if u.getattr("lifecycle")?.is(&scratch_life) && Some(id.as_str()) != protect_id {
                    let last = u.getattr("last_accessed_at")?;
                    let stamp = if last.is_truthy()? {
                        last
                    } else {
                        u.getattr("created_at")?
                    };
                    let recency = if stamp.is_truthy()? {
                        timestamp(&stamp)?
                    } else {
                        0.0
                    };
                    scratch.push((recency, id, s(u, "scope_key")?, s(u, "path")?));
                }
            }
            if scratch.is_empty() {
                break;
            }
            scratch.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
            let (_, _, victim_key, victim_path) = scratch.swap_remove(0);
            let key = (
                tenant.to_owned(),
                sv.clone(),
                victim_key,
                victim_path.clone(),
            );
            self.store.with(|st| st.units.shift_remove(&key));
            evicted.push(victim_path);
        }
        if refuse_if_over && over()? {
            return Err(error(
                py,
                "WorkspaceQuotaExceededError",
                format!(
                    "scope {sv}/{scope_key} cannot admit a new unit within caps (units<={max_units}, bytes<={max_scope_bytes}) after evicting all reclaimable scratch units"
                ),
            ));
        }
        Ok(evicted)
    }
}

#[pymethods]
impl PyInMemoryWorkspace {
    #[new]
    #[pyo3(signature = (*_args, **_kwargs))]
    fn new(_args: &Bound<'_, PyTuple>, _kwargs: Option<&Bound<'_, PyDict>>) -> Self {
        Self {
            store: LevelLock::new(Level::Cell, Store::default()),
        }
    }

    #[classattr]
    fn default_max_bytes() -> i64 {
        DEFAULT_MAX_BYTES
    }

    #[classattr]
    fn default_max_units_per_scope() -> i64 {
        DEFAULT_MAX_UNITS_PER_SCOPE
    }

    #[classattr]
    fn default_max_scope_bytes() -> i64 {
        DEFAULT_MAX_SCOPE_BYTES
    }

    #[classattr]
    fn searchable_text_max_bytes() -> i64 {
        SEARCHABLE_TEXT_MAX_BYTES
    }

    #[getter]
    fn _counter(&self) -> u64 {
        self.store.with(|st| st.counter)
    }
}

fn arg<'py>(a: &Bound<'py, PyDict>, name: &str) -> PyResult<Bound<'py, PyAny>> {
    a.get_item(name)?
        .ok_or_else(|| PyTypeError::new_err(format!("missing argument {name:?}")))
}

fn cap(
    instance: &Bound<'_, PyAny>,
    a: &Bound<'_, PyDict>,
    name: &str,
    default: &str,
) -> PyResult<i64> {
    let given = arg(a, name)?;
    if given.is_none() {
        instance.getattr(default)?.extract()
    } else {
        given.extract()
    }
}

fn ws_of(i: &Bound<'_, PyAny>) -> PyResult<Py<PyInMemoryWorkspace>> {
    Ok(i.cast::<PyInMemoryWorkspace>()?.clone().unbind())
}

fn outcome(
    py: Python<'_>,
    unit: &Bound<'_, PyAny>,
    decision: &str,
    evicted: Vec<String>,
) -> PyResult<Py<PyAny>> {
    let workspace = py.import(WORKSPACE)?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("unit", manifest(unit)?)?;
    kwargs.set_item(
        "decision",
        workspace
            .getattr("WorkspaceWriteDecision")?
            .getattr(decision)?,
    )?;
    kwargs.set_item("evicted_paths", evicted)?;
    Ok(workspace
        .getattr("WorkspaceWriteOutcome")?
        .call((), Some(&kwargs))?
        .unbind())
}

fn write<'py>(
    py: Python<'py>,
    me: &PyInMemoryWorkspace,
    instance: &Bound<'py, PyAny>,
    a: &Bound<'py, PyDict>,
) -> PyResult<Py<PyAny>> {
    let workspace = py.import(WORKSPACE)?;
    let tenant: String = arg(a, "tenant_id")?.extract()?;
    let scope = arg(a, "scope")?;
    let scope_key: String = arg(a, "scope_key")?.extract()?;
    require_key(py, &scope, &scope_key)?;
    let path = path_safe(py, &arg(a, "path")?.extract::<String>()?)?;
    let content: Vec<u8> = arg(a, "content")?.extract()?;
    let lifecycle = {
        let given = arg(a, "lifecycle")?;
        if given.is_none() {
            workspace.getattr("DEFAULT_WORKSPACE_LIFECYCLE")?
        } else {
            given
        }
    };
    let content_type = arg(a, "content_type")?;
    let summary = arg(a, "summary")?;
    let hard_bytes = cap(instance, a, "max_bytes", "default_max_bytes")?;
    let cap_units = cap(
        instance,
        a,
        "max_units_per_scope",
        "default_max_units_per_scope",
    )?;
    let cap_scope_bytes = cap(instance, a, "max_scope_bytes", "default_max_scope_bytes")?;
    let cap_searchable = cap(
        instance,
        a,
        "searchable_text_max_bytes",
        "searchable_text_max_bytes",
    )?;
    let size = content.len() as i64;
    if hard_bytes > 0 && size > hard_bytes {
        return Err(error(
            py,
            "WorkspaceQuotaExceededError",
            format!(
                "unit {} is {size} bytes > per-unit cap {hard_bytes}",
                repr(py, &path)?
            ),
        ));
    }
    let sha = sha256_hex(&content);
    let new_meta = PyDict::new(py);
    let metadata = arg(a, "metadata")?;
    if metadata.is_truthy()? {
        new_meta.update(metadata.cast::<pyo3::types::PyMapping>()?)?;
    }
    let new_refs = unique(strings(&arg(a, "source_refs")?)?);
    let given_type = if content_type.is_truthy()? {
        Some(content_type.clone())
    } else {
        None
    };
    let binary = |given: Option<Bound<'py, PyAny>>| -> PyResult<Bound<'py, PyAny>> {
        Ok(given.unwrap_or("application/octet-stream".into_pyobject(py)?.into_any()))
    };
    let (searchable, ctype) = if content.contains(&0) {
        (String::new(), binary(given_type)?)
    } else {
        match std::str::from_utf8(&content) {
            Ok(decoded) => {
                let searchable = if cap_searchable <= 0 {
                    decoded.to_owned()
                } else {
                    decoded
                        .chars()
                        .take(usize::try_from(cap_searchable).unwrap_or(usize::MAX))
                        .collect()
                };
                let ctype =
                    given_type.unwrap_or("text/plain; charset=utf-8".into_pyobject(py)?.into_any());
                (searchable, ctype)
            }
            Err(_) => (String::new(), binary(given_type)?),
        }
    };
    let stamp = now(py)?;
    let sv = scope_value(&scope)?;
    let key: Key = (tenant.clone(), sv.clone(), scope_key.clone(), path.clone());
    let existing = me
        .store
        .with(|st| st.units.get(&key).map(|u| u.clone_ref(py)));
    let Some(existing) = existing else {
        if cap_scope_bytes > 0 {
            let mut projected = me.scope_bytes(py, &tenant, &sv, &scope_key)? + size;
            if projected > cap_scope_bytes {
                me.gc(
                    py,
                    &tenant,
                    &scope,
                    &scope_key,
                    0,
                    cap_scope_bytes - size,
                    None,
                    false,
                )?;
                projected = me.scope_bytes(py, &tenant, &sv, &scope_key)? + size;
                if projected > cap_scope_bytes {
                    return Err(error(
                        py,
                        "WorkspaceQuotaExceededError",
                        format!(
                            "scope {sv}/{scope_key} would exceed byte budget {cap_scope_bytes} (projected {projected})"
                        ),
                    ));
                }
            }
        }
        let kwargs = PyDict::new(py);
        let id = me.new_id();
        kwargs.set_item("id", &id)?;
        kwargs.set_item("tenant_id", &tenant)?;
        kwargs.set_item("scope", &scope)?;
        kwargs.set_item("scope_key", &scope_key)?;
        kwargs.set_item("path", &path)?;
        kwargs.set_item("lifecycle", &lifecycle)?;
        kwargs.set_item("size_bytes", size)?;
        kwargs.set_item("sha256", &sha)?;
        kwargs.set_item("content_type", &ctype)?;
        kwargs.set_item("searchable_text", &searchable)?;
        kwargs.set_item("summary", &summary)?;
        kwargs.set_item("metadata", &new_meta)?;
        kwargs.set_item("source_refs", &new_refs)?;
        kwargs.set_item("content", pyo3::types::PyBytes::new(py, &content))?;
        kwargs.set_item("version", 1)?;
        kwargs.set_item("created_at", &stamp)?;
        kwargs.set_item("updated_at", &stamp)?;
        let unit = workspace
            .getattr("WorkspaceUnit")?
            .call((), Some(&kwargs))?;
        me.store
            .with(|st| st.units.insert(key.clone(), unit.clone().unbind()));
        let evicted = match me.gc(
            py,
            &tenant,
            &scope,
            &scope_key,
            cap_units,
            cap_scope_bytes,
            Some(&id),
            true,
        ) {
            Ok(evicted) => evicted,
            Err(error) => {
                me.store.with(|st| st.units.shift_remove(&key));
                return Err(error);
            }
        };
        return outcome(py, &unit, "created", evicted);
    };
    let existing = existing.bind(py);
    let expected = arg(a, "expected_version")?;
    let version = existing.getattr("version")?;
    if !expected.is_none() && version.ne(&expected)? {
        return Err(error(
            py,
            "WorkspaceConflictError",
            format!(
                "workspace unit {} version drift: expected {}, live {}",
                repr(py, &path)?,
                expected.str()?,
                version.str()?
            ),
        ));
    }
    let unchanged = s(existing, "sha256")? == sha
        && existing.getattr("lifecycle")?.is(&lifecycle)
        && existing.getattr("summary")?.eq(&summary)?
        && existing.getattr("metadata")?.eq(&new_meta)?
        && strings(&existing.getattr("source_refs")?)? == new_refs;
    if unchanged {
        return outcome(py, existing, "unchanged", Vec::new());
    }
    let update = PyDict::new(py);
    update.set_item("lifecycle", &lifecycle)?;
    update.set_item("size_bytes", size)?;
    update.set_item("sha256", &sha)?;
    update.set_item("content_type", &ctype)?;
    update.set_item("searchable_text", &searchable)?;
    update.set_item("summary", &summary)?;
    update.set_item("metadata", &new_meta)?;
    update.set_item("source_refs", &new_refs)?;
    update.set_item("content", pyo3::types::PyBytes::new(py, &content))?;
    update.set_item("version", version.add(1)?)?;
    update.set_item("updated_at", &stamp)?;
    let replaced = copy(existing, &update)?;
    let replaced_id = s(&replaced, "id")?;
    me.store
        .with(|st| st.units.insert(key.clone(), replaced.clone().unbind()));
    let evicted = match me.gc(
        py,
        &tenant,
        &scope,
        &scope_key,
        cap_units,
        cap_scope_bytes,
        Some(&replaced_id),
        true,
    ) {
        Ok(evicted) => evicted,
        Err(error) => {
            let prior = existing.clone().unbind();
            me.store.with(|st| st.units.insert(key, prior));
            return Err(error);
        }
    };
    outcome(py, &replaced, "replaced", evicted)
}

fn ws_write(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let me = ws_of(i)?;
    let instance = i.clone().unbind();
    let a = a.clone().unbind();
    ready(i.py(), "InMemoryWorkspace.write", move |py| {
        write(py, me.get(), instance.bind(py), a.bind(py))
    })
}

fn ws_read(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let me = ws_of(i)?;
    let a = a.clone().unbind();
    ready(i.py(), "InMemoryWorkspace.read", move |py| {
        let a = a.bind(py);
        let tenant: String = arg(a, "tenant_id")?.extract()?;
        let scope = arg(a, "scope")?;
        let scope_key: String = arg(a, "scope_key")?.extract()?;
        let path = path_safe(py, &arg(a, "path")?.extract::<String>()?)?;
        let sv = scope_value(&scope)?;
        let key: Key = (tenant, sv.clone(), scope_key.clone(), path.clone());
        let unit = me
            .get()
            .store
            .with(|st| st.units.get(&key).map(|u| u.clone_ref(py)));
        let Some(unit) = unit else {
            return Err(error(
                py,
                "WorkspaceNotFoundError",
                format!(
                    "workspace unit {} not found in {sv}/{scope_key}",
                    repr(py, &path)?
                ),
            ));
        };
        let fresh = reinforced(unit.bind(py), &now(py)?)?;
        me.get()
            .store
            .with(|st| st.units.insert(key, fresh.clone().unbind()));
        Ok(fresh.unbind())
    })
}

fn ws_search(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let me = ws_of(i)?;
    let a = a.clone().unbind();
    ready(i.py(), "InMemoryWorkspace.search", move |py| {
        let a = a.bind(py);
        let workspace = py.import(WORKSPACE)?;
        let tenant: String = arg(a, "tenant_id")?.extract()?;
        let query: String = arg(a, "query")?.extract()?;
        let scopes = arg(a, "scopes")?;
        let eff_scopes = if scopes.is_truthy()? {
            PyTuple::new(py, scopes.try_iter()?.collect::<PyResult<Vec<_>>>()?)?
        } else {
            PyTuple::new(
                py,
                workspace
                    .getattr("WorkspaceScope")?
                    .try_iter()?
                    .collect::<PyResult<Vec<_>>>()?,
            )?
        };
        let scope_keys = arg(a, "scope_keys")?;
        let keys = if scope_keys.is_truthy()? {
            scope_keys
        } else {
            PyDict::new(py).into_any()
        };
        let lifecycles = arg(a, "lifecycles")?;
        let life_set = if lifecycles.is_truthy()? {
            Some(PyTuple::new(
                py,
                lifecycles.try_iter()?.collect::<PyResult<Vec<_>>>()?,
            )?)
        } else {
            None
        };
        let limit: i64 = arg(a, "limit")?.extract()?;
        let q = normalise(&query);
        let units: Vec<(Key, Py<PyAny>)> = me.get().store.with(|st| {
            st.units
                .iter()
                .filter(|(k, _)| k.0 == tenant)
                .map(|(k, u)| (k.clone(), u.clone_ref(py)))
                .collect()
        });
        let mut candidates: Vec<(f64, f64, Key, Py<PyAny>)> = Vec::new();
        for (key, unit) in units {
            let u = unit.bind(py);
            let scope = u.getattr("scope")?;
            if !eff_scopes.contains(&scope)? {
                continue;
            }
            let want = keys.call_method1("get", (&scope,))?;
            if want.is_none() || want.ne(&key.2)? {
                continue;
            }
            if let Some(lives) = &life_set
                && !lives.contains(u.getattr("lifecycle")?)?
            {
                continue;
            }
            let summary = u.getattr("summary")?;
            let summary: String = if summary.is_truthy()? {
                summary.extract()?
            } else {
                String::new()
            };
            let haystack = [s(u, "path")?, s(u, "searchable_text")?, summary].join(" ");
            let updated = timestamp(&u.getattr("updated_at")?)?;
            if q.is_empty() {
                candidates.push((updated, updated, key, unit));
                continue;
            }
            let bonus = if normalise(&haystack).contains(&q) {
                SUBSTRING_BONUS
            } else {
                0.0
            };
            let score = token_jaccard(&haystack, &query) + bonus;
            if score <= 0.0 {
                continue;
            }
            candidates.push((score, updated, key, unit));
        }
        candidates.sort_by(|x, y| y.0.total_cmp(&x.0).then_with(|| y.1.total_cmp(&x.1)));
        let top = protocore::tests_support::adapters::stores::py_head(
            &(0..candidates.len()).collect::<Vec<_>>(),
            limit,
        );
        let stamp = now(py)?;
        let hit = workspace.getattr("WorkspaceHit")?;
        let mut hits = Vec::new();
        for index in top {
            let (score, _, key, unit) = &candidates[index];
            let fresh = reinforced(unit.bind(py), &stamp)?;
            me.get()
                .store
                .with(|st| st.units.insert(key.clone(), fresh.clone().unbind()));
            let kwargs = PyDict::new(py);
            kwargs.set_item("unit", manifest(&fresh)?)?;
            kwargs.set_item("score", *score)?;
            hits.push(hit.call((), Some(&kwargs))?);
        }
        Ok(PyList::new(py, hits)?.into_any().unbind())
    })
}

fn life_filter<'py>(
    py: Python<'py>,
    lifecycles: &Bound<'py, PyAny>,
) -> PyResult<Option<Bound<'py, PyTuple>>> {
    Ok(if lifecycles.is_truthy()? {
        Some(PyTuple::new(
            py,
            lifecycles.try_iter()?.collect::<PyResult<Vec<_>>>()?,
        )?)
    } else {
        None
    })
}

fn ws_list(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let me = ws_of(i)?;
    let a = a.clone().unbind();
    ready(i.py(), "InMemoryWorkspace.list", move |py| {
        let a = a.bind(py);
        let tenant: String = arg(a, "tenant_id")?.extract()?;
        let scope = arg(a, "scope")?;
        let scope_key: String = arg(a, "scope_key")?.extract()?;
        require_key(py, &scope, &scope_key)?;
        let life_set = life_filter(py, &arg(a, "lifecycles")?)?;
        let limit: i64 = arg(a, "limit")?.extract()?;
        let offset: i64 = arg(a, "offset")?.extract()?;
        let mut rows = Vec::new();
        for unit in me
            .get()
            .scope_units(py, &tenant, &scope_value(&scope)?, &scope_key)
        {
            let u = unit.bind(py);
            if let Some(lives) = &life_set
                && !lives.contains(u.getattr("lifecycle")?)?
            {
                continue;
            }
            rows.push((timestamp(&u.getattr("updated_at")?)?, s(u, "id")?, unit));
        }
        rows.sort_by(|x, y| y.0.total_cmp(&x.0).then_with(|| y.1.cmp(&x.1)));
        let all = PyList::new(py, rows.into_iter().map(|(_, _, u)| u))?;
        let slice = py
            .import("builtins")?
            .getattr("slice")?
            .call1((offset, offset + limit))?;
        let page = all.as_any().get_item(slice)?;
        let out = PyList::empty(py);
        for unit in page.try_iter()? {
            out.append(manifest(&unit?)?)?;
        }
        Ok(out.into_any().unbind())
    })
}

fn ws_delete(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let me = ws_of(i)?;
    let a = a.clone().unbind();
    ready(i.py(), "InMemoryWorkspace.delete", move |py| {
        let a = a.bind(py);
        let tenant: String = arg(a, "tenant_id")?.extract()?;
        let scope = arg(a, "scope")?;
        let scope_key: String = arg(a, "scope_key")?.extract()?;
        let path = path_safe(py, &arg(a, "path")?.extract::<String>()?)?;
        let key: Key = (tenant, scope_value(&scope)?, scope_key, path.clone());
        let unit = me
            .get()
            .store
            .with(|st| st.units.get(&key).map(|u| u.clone_ref(py)));
        let Some(unit) = unit else {
            return Ok(PyBool::new(py, false).to_owned().into_any().unbind());
        };
        let expected = arg(a, "expected_version")?;
        let version = unit.bind(py).getattr("version")?;
        if !expected.is_none() && version.ne(&expected)? {
            return Err(error(
                py,
                "WorkspaceConflictError",
                format!(
                    "workspace unit {} version drift: expected {}, live {}",
                    repr(py, &path)?,
                    expected.str()?,
                    version.str()?
                ),
            ));
        }
        me.get().store.with(|st| st.units.shift_remove(&key));
        Ok(PyBool::new(py, true).to_owned().into_any().unbind())
    })
}

fn ws_clear_scope(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let me = ws_of(i)?;
    let a = a.clone().unbind();
    ready(i.py(), "InMemoryWorkspace.clear_scope", move |py| {
        let a = a.bind(py);
        let tenant: String = arg(a, "tenant_id")?.extract()?;
        let scope = arg(a, "scope")?;
        let scope_key: String = arg(a, "scope_key")?.extract()?;
        require_key(py, &scope, &scope_key)?;
        let life_set = life_filter(py, &arg(a, "lifecycles")?)?;
        let sv = scope_value(&scope)?;
        let mut victims = Vec::new();
        for unit in me.get().scope_units(py, &tenant, &sv, &scope_key) {
            let u = unit.bind(py);
            if let Some(lives) = &life_set
                && !lives.contains(u.getattr("lifecycle")?)?
            {
                continue;
            }
            victims.push((tenant.clone(), sv.clone(), scope_key.clone(), s(u, "path")?));
        }
        me.get().store.with(|st| {
            for key in &victims {
                st.units.shift_remove(key);
            }
        });
        Ok(victims.len().into_pyobject(py)?.into_any().unbind())
    })
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let co = Kind::Coroutine;
    let class = py.get_type::<PyInMemoryWorkspace>();
    // `lifecycle` defaults to the contract's `DEFAULT_WORKSPACE_LIFECYCLE`,
    // read at the call: the contract module imports the extension, so the
    // declaration cannot name it while the extension loads.
    AsyncMethod::install(
        &class,
        "write",
        "self, tenant_id, scope, scope_key, path, content, *, lifecycle=None, content_type=None, summary=None, metadata=None, source_refs=None, max_bytes=None, max_units_per_scope=None, max_scope_bytes=None, searchable_text_max_bytes=None, expected_version=None",
        co,
        ws_write,
    )?;
    AsyncMethod::install(
        &class,
        "read",
        "self, tenant_id, scope, scope_key, path",
        co,
        ws_read,
    )?;
    AsyncMethod::install(
        &class,
        "search",
        "self, tenant_id, query, *, scopes=None, scope_keys=None, lifecycles=None, limit=20",
        co,
        ws_search,
    )?;
    AsyncMethod::install(
        &class,
        "list",
        "self, tenant_id, scope, scope_key, *, lifecycles=None, limit=100, offset=0",
        co,
        ws_list,
    )?;
    AsyncMethod::install(
        &class,
        "delete",
        "self, tenant_id, scope, scope_key, path, *, expected_version=None",
        co,
        ws_delete,
    )?;
    AsyncMethod::install(
        &class,
        "clear_scope",
        "self, tenant_id, scope, scope_key, *, lifecycles=None",
        co,
        ws_clear_scope,
    )?;
    let publish = |name: &str, value: Bound<'_, PyAny>| {
        crate::surface::namespace::publish(m, MODULE, name, value)
    };
    publish("InMemoryWorkspace", class.into_any())?;
    publish("_path_safe", wrap_pyfunction!(_path_safe, m)?.into_any())?;
    Ok(())
}
