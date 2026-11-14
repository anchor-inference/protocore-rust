// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `InMemoryMemory` (`tests_support/adapters.py:567`): the two-stage
//! idempotent write (a lexical similarity gate, then create, merge or
//! skip), the drift guard, per-scope caps, scope fan-out recall and search
//! with reinforcement, tenant isolation.
//!
//! Records are the contract's `MemoryRecord` objects (the types area's),
//! kept as given and replaced by their own `model_copy`; the gate, the
//! ranking, the orders and the trims are here.

use std::collections::HashSet;

use indexmap::IndexMap;
use protocore::exec::lock::{Level, LevelLock};
use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyTuple};

use super::asyncdef::{AsyncMethod, Kind};
use super::llm::{MODULE, ready};

const MEMORY: &str = "protocore.contracts.memory";
/// `default_similarity_threshold`.
pub(crate) const DEFAULT_SIMILARITY_THRESHOLD: f64 = 0.85;
/// `default_max_records_per_scope` (0 is unbounded).
pub(crate) const DEFAULT_MAX_RECORDS_PER_SCOPE: i64 = 0;
/// What a substring match adds to a ranked record's score.
pub(crate) const SUBSTRING_BONUS: f64 = 0.5;

/// `_normalise_memory_text`: lower case, white space collapsed.
pub(crate) fn normalise(text: &str) -> String {
    let lowered = text.to_lowercase();
    lowered
        .split(|c: char| protocore::json_utils::pystr::is_py_space(u32::from(c)))
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// `_token_jaccard`: the Jaccard index of the two texts' word sets.
pub(crate) fn token_jaccard(a: &str, b: &str) -> f64 {
    let a = normalise(a);
    let b = normalise(b);
    let ta: HashSet<&str> = a.split(' ').filter(|w| !w.is_empty()).collect();
    let tb: HashSet<&str> = b.split(' ').filter(|w| !w.is_empty()).collect();
    if ta.is_empty() || tb.is_empty() {
        return 0.0;
    }
    ta.intersection(&tb).count() as f64 / ta.union(&tb).count() as f64
}

#[pyfunction]
fn _normalise_memory_text(text: &str) -> String {
    normalise(text)
}

#[pyfunction]
fn _token_jaccard(a: &str, b: &str) -> f64 {
    token_jaccard(a, b)
}

#[derive(Default)]
struct Store {
    records: IndexMap<(String, String), Py<PyAny>>,
    counter: u64,
}

crate::gc::trace_fields!(Store { records });

/// `InMemoryMemory()`.
#[pyclass(
    module = "protocore.tests_support.adapters",
    name = "InMemoryMemory",
    subclass,
    dict,
    weakref,
    frozen
)]
pub(crate) struct PyInMemoryMemory {
    store: LevelLock<Store>,
}

crate::gc::gc_class!(PyInMemoryMemory {
    traverse: [store],
    clear_shared: [store]
});

fn s(record: &Bound<'_, PyAny>, field: &str) -> PyResult<String> {
    record.getattr(field)?.extract()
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

fn error(py: Python<'_>, class: &str, message: String) -> PyErr {
    match py
        .import(MEMORY)
        .and_then(|m| m.getattr(class))
        .and_then(|c| c.call1((message,)))
    {
        Ok(e) => PyErr::from_value(e),
        Err(e) => e,
    }
}

fn copy<'py>(
    record: &Bound<'py, PyAny>,
    update: &Bound<'py, PyDict>,
) -> PyResult<Bound<'py, PyAny>> {
    let kwargs = PyDict::new(record.py());
    kwargs.set_item("update", update)?;
    record.call_method("model_copy", (), Some(&kwargs))
}

/// `list(dict.fromkeys(items))`: first occurrences, in order.
fn unique(items: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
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

impl PyInMemoryMemory {
    fn records(&self, py: Python<'_>, tenant: &str) -> Vec<Py<PyAny>> {
        self.store.with(|s| {
            s.records
                .iter()
                .filter(|((t, _), _)| t == tenant)
                .map(|(_, r)| r.clone_ref(py))
                .collect()
        })
    }

    fn put(&self, tenant: &str, record: &Bound<'_, PyAny>) -> PyResult<()> {
        let id = s(record, "id")?;
        let record = record.clone().unbind();
        self.store
            .with(|st| st.records.insert((tenant.to_owned(), id), record));
        Ok(())
    }

    /// `_trim_bucket`: drop the least recently touched rows past `cap`.
    fn trim(
        &self,
        py: Python<'_>,
        tenant: &str,
        scope: &Bound<'_, PyAny>,
        scope_key: &str,
        cap: i64,
    ) -> PyResult<()> {
        let mut rows = Vec::new();
        for rec in self.records(py, tenant) {
            let r = rec.bind(py);
            if r.getattr("scope")?.is(scope) && s(r, "scope_key")? == scope_key {
                let last = r.getattr("last_accessed_at")?;
                let stamp = if last.is_truthy()? {
                    last
                } else {
                    r.getattr("created_at")?
                };
                let recency = if stamp.is_truthy()? {
                    timestamp(&stamp)?
                } else {
                    0.0
                };
                rows.push((recency, s(r, "id")?));
            }
        }
        let cap = usize::try_from(cap).unwrap_or(0);
        if rows.len() <= cap {
            return Ok(());
        }
        rows.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
        self.store.with(|st| {
            for (_, id) in &rows[cap..] {
                st.records.shift_remove(&(tenant.to_owned(), id.clone()));
            }
        });
        Ok(())
    }

    /// `_rank`: the matching records by score, reinforced.
    #[allow(clippy::too_many_arguments)]
    fn rank(
        &self,
        py: Python<'_>,
        tenant: &str,
        query: &str,
        scopes: &Bound<'_, PyAny>,
        scope_keys: &Bound<'_, PyAny>,
        kinds: &Bound<'_, PyAny>,
        limit: i64,
    ) -> PyResult<Py<PyAny>> {
        let memory = py.import(MEMORY)?;
        let scope_class = memory.getattr("MemoryScope")?;
        let global = scope_class.getattr("global_")?;
        let eff_scopes = if scopes.is_truthy()? {
            PyTuple::new(py, scopes.try_iter()?.collect::<PyResult<Vec<_>>>()?)?.into_any()
        } else {
            memory.getattr("DEFAULT_RECALL_SCOPES")?
        };
        let keys = if scope_keys.is_truthy()? {
            scope_keys.clone()
        } else {
            PyDict::new(py).into_any()
        };
        let kind_set: Option<Vec<String>> = if kinds.is_truthy()? {
            Some(strings(kinds)?)
        } else {
            None
        };
        let q = normalise(query);
        let mut candidates: Vec<(f64, f64, Py<PyAny>)> = Vec::new();
        for rec in self.records(py, tenant) {
            let r = rec.bind(py);
            let scope = r.getattr("scope")?;
            if !eff_scopes.contains(&scope)? {
                continue;
            }
            if !scope.is(&global) {
                let want = keys.call_method1("get", (&scope,))?;
                if want.is_none() || want.ne(r.getattr("scope_key")?)? {
                    continue;
                }
            }
            if let Some(kinds) = &kind_set
                && !kinds.contains(&s(r, "kind")?)
            {
                continue;
            }
            let updated = timestamp(&r.getattr("updated_at")?)?;
            if q.is_empty() {
                candidates.push((updated, updated, rec));
                continue;
            }
            let text = s(r, "text")?;
            let bonus = if normalise(&text).contains(&q) {
                SUBSTRING_BONUS
            } else {
                0.0
            };
            let score = token_jaccard(&text, query) + bonus;
            if score <= 0.0 {
                continue;
            }
            candidates.push((score, updated, rec));
        }
        candidates.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| b.1.total_cmp(&a.1)));
        let top = protocore::tests_support::adapters::stores::py_head(
            &(0..candidates.len()).collect::<Vec<_>>(),
            limit,
        );
        let stamp = now(py)?;
        let hit = memory.getattr("MemoryHit")?;
        let mut hits = Vec::new();
        for i in top {
            let (score, _, rec) = &candidates[i];
            let r = rec.bind(py);
            let update = PyDict::new(py);
            update.set_item("access_count", r.getattr("access_count")?.add(1)?)?;
            update.set_item("last_accessed_at", &stamp)?;
            let reinforced = copy(r, &update)?;
            self.put(tenant, &reinforced)?;
            let kwargs = PyDict::new(py);
            kwargs.set_item("record", reinforced)?;
            kwargs.set_item("score", *score)?;
            hits.push(hit.call((), Some(&kwargs))?);
        }
        Ok(PyList::new(py, hits)?.into_any().unbind())
    }
}

#[pymethods]
impl PyInMemoryMemory {
    #[new]
    #[pyo3(signature = (*_args, **_kwargs))]
    fn new(_args: &Bound<'_, PyTuple>, _kwargs: Option<&Bound<'_, PyDict>>) -> Self {
        Self {
            store: LevelLock::new(Level::Cell, Store::default()),
        }
    }

    #[classattr]
    fn default_similarity_threshold() -> f64 {
        DEFAULT_SIMILARITY_THRESHOLD
    }

    #[classattr]
    fn default_max_records_per_scope() -> i64 {
        DEFAULT_MAX_RECORDS_PER_SCOPE
    }

    #[getter]
    fn _counter(&self) -> u64 {
        self.store.with(|s| s.counter)
    }

    fn _new_id(&self) -> String {
        let n = self.store.with(|s| {
            s.counter += 1;
            s.counter
        });
        format!("mem-{n:06}")
    }
}

fn arg<'py>(a: &Bound<'py, PyDict>, name: &str) -> PyResult<Bound<'py, PyAny>> {
    a.get_item(name)?
        .ok_or_else(|| PyTypeError::new_err(format!("missing argument {name:?}")))
}

fn mem_of(i: &Bound<'_, PyAny>) -> PyResult<Py<PyInMemoryMemory>> {
    Ok(i.cast::<PyInMemoryMemory>()?.clone().unbind())
}

/// `write(...)`: create, merge or skip.
fn write(
    py: Python<'_>,
    me: &PyInMemoryMemory,
    instance: &Bound<'_, PyAny>,
    a: &Bound<'_, PyDict>,
) -> PyResult<Py<PyAny>> {
    let memory = py.import(MEMORY)?;
    let tenant: String = arg(a, "tenant_id")?.extract()?;
    let scope = arg(a, "scope")?;
    let mut scope_key: String = arg(a, "scope_key")?.extract()?;
    let text_obj = arg(a, "text")?;
    let text: String = text_obj.extract()?;
    if text.is_empty() || !text_obj.call_method0("strip")?.is_truthy()? {
        return Err(PyValueError::new_err("memory text must be non-empty"));
    }
    let global = memory.getattr("MemoryScope")?.getattr("global_")?;
    let is_global = scope.is(&global);
    if !is_global && scope_key.is_empty() {
        return Err(PyValueError::new_err(format!(
            "scope_key required for scope={}",
            scope.getattr("value")?.repr()?
        )));
    }
    if is_global {
        scope_key = String::new();
    }
    let kind: String = arg(a, "kind")?.extract()?;
    let threshold_arg = arg(a, "similarity_threshold")?;
    let threshold: f64 = if threshold_arg.is_none() {
        instance
            .getattr("default_similarity_threshold")?
            .extract()?
    } else {
        threshold_arg.extract()?
    };
    let cap_arg = arg(a, "max_records_per_scope")?;
    let cap: i64 = if cap_arg.is_none() {
        instance
            .getattr("default_max_records_per_scope")?
            .extract()?
    } else {
        cap_arg.extract()?
    };
    let new_refs = unique(strings(&arg(a, "source_refs")?)?);
    let metadata = arg(a, "metadata")?;
    let new_meta = PyDict::new(py);
    if metadata.is_truthy()? {
        new_meta.update(metadata.cast::<pyo3::types::PyMapping>()?)?;
    }
    let salience = arg(a, "salience")?;
    let expected_version = arg(a, "expected_version")?;
    let provenance = arg(a, "provenance")?;

    // The gate over the (scope, scope_key, kind) bucket.
    let mut best: Option<Bound<'_, PyAny>> = None;
    let mut best_sim = 0.0;
    for rec in me.records(py, &tenant) {
        let r = rec.bind(py);
        if !r.getattr("scope")?.is(&scope)
            || s(r, "scope_key")? != scope_key
            || s(r, "kind")? != kind
        {
            continue;
        }
        let sim = token_jaccard(&s(r, "text")?, &text);
        if sim > best_sim {
            best_sim = sim;
            best = Some(r.clone());
        }
    }
    let stamp = now(py)?;
    let decision = memory.getattr("MemoryWriteDecision")?;
    let result = |record: &Bound<'_, PyAny>, which: &str| -> PyResult<Py<PyAny>> {
        let kwargs = PyDict::new(py);
        kwargs.set_item("record", record)?;
        kwargs.set_item("decision", decision.getattr(which)?)?;
        kwargs.set_item("similarity", best_sim)?;
        Ok(memory
            .getattr("MemoryWriteResult")?
            .call((), Some(&kwargs))?
            .unbind())
    };
    let best = match best {
        Some(best) if best_sim >= threshold => best,
        _ => {
            let kwargs = PyDict::new(py);
            kwargs.set_item("id", me._new_id())?;
            kwargs.set_item("tenant_id", &tenant)?;
            kwargs.set_item("scope", &scope)?;
            kwargs.set_item("scope_key", &scope_key)?;
            kwargs.set_item("kind", &kind)?;
            kwargs.set_item("text", &text_obj)?;
            kwargs.set_item("metadata", &new_meta)?;
            kwargs.set_item("source_refs", &new_refs)?;
            kwargs.set_item("salience", &salience)?;
            kwargs.set_item("provenance", &provenance)?;
            kwargs.set_item("version", 1)?;
            kwargs.set_item("created_at", &stamp)?;
            kwargs.set_item("updated_at", &stamp)?;
            let record = memory.getattr("MemoryRecord")?.call((), Some(&kwargs))?;
            me.put(&tenant, &record)?;
            if cap > 0 {
                me.trim(py, &tenant, &scope, &scope_key, cap)?;
            }
            return result(&record, "created");
        }
    };
    let version = best.getattr("version")?;
    if !expected_version.is_none() && version.ne(&expected_version)? {
        return Err(error(
            py,
            "MemoryConflictError",
            format!(
                "memory {} version drift: expected {}, live {}",
                s(&best, "id")?,
                expected_version.str()?,
                version.str()?
            ),
        ));
    }
    let best_refs = strings(&best.getattr("source_refs")?)?;
    let mut all_refs = best_refs.clone();
    all_refs.extend(new_refs);
    let merged_refs = unique(all_refs);
    let merged_meta = PyDict::new(py);
    merged_meta.update(best.getattr("metadata")?.cast::<pyo3::types::PyMapping>()?)?;
    merged_meta.update(new_meta.as_mapping())?;
    let best_text = s(&best, "text")?;
    let normalised_equal = normalise(&best_text) == normalise(&text);
    let adds_information = !normalised_equal
        || merged_refs != best_refs
        || merged_meta.ne(best.getattr("metadata")?)?
        || salience.gt(best.getattr("salience")?)?;
    if !adds_information {
        return result(&best, "skipped");
    }
    let update = PyDict::new(py);
    let longer = text.chars().count() > best_text.chars().count();
    update.set_item(
        "text",
        if longer {
            text_obj.clone()
        } else {
            best.getattr("text")?
        },
    )?;
    update.set_item("metadata", merged_meta)?;
    update.set_item("source_refs", merged_refs)?;
    let best_salience = best.getattr("salience")?;
    update.set_item(
        "salience",
        if salience.gt(&best_salience)? {
            salience
        } else {
            best_salience
        },
    )?;
    update.set_item(
        "provenance",
        if provenance.is_none() {
            best.getattr("provenance")?
        } else {
            provenance
        },
    )?;
    update.set_item("version", version.add(1)?)?;
    update.set_item("updated_at", stamp)?;
    let merged = copy(&best, &update)?;
    me.put(&tenant, &merged)?;
    result(&merged, "merged")
}

fn mem_write(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let me = mem_of(i)?;
    let instance = i.clone().unbind();
    let a = a.clone().unbind();
    ready(i.py(), "InMemoryMemory.write", move |py| {
        write(py, me.get(), instance.bind(py), a.bind(py))
    })
}

fn mem_rank(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let me = mem_of(i)?;
    let a = a.clone().unbind();
    ready(i.py(), "InMemoryMemory.recall", move |py| {
        let a = a.bind(py);
        let tenant: String = arg(a, "tenant_id")?.extract()?;
        let query: String = arg(a, "query")?.extract()?;
        let limit: i64 = arg(a, "limit")?.extract()?;
        me.get().rank(
            py,
            &tenant,
            &query,
            &arg(a, "scopes")?,
            &arg(a, "scope_keys")?,
            &arg(a, "kinds")?,
            limit,
        )
    })
}

fn mem_get(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let me = mem_of(i)?;
    let key: (String, String) = (
        arg(a, "tenant_id")?.extract()?,
        arg(a, "memory_id")?.extract()?,
    );
    ready(i.py(), "InMemoryMemory.get", move |py| {
        let found = me
            .get()
            .store
            .with(|s| s.records.get(&key).map(|r| r.clone_ref(py)));
        found.ok_or_else(|| {
            error(
                py,
                "MemoryNotFoundError",
                format!("memory {} not found", key.1),
            )
        })
    })
}

fn mem_delete(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let me = mem_of(i)?;
    let key: (String, String) = (
        arg(a, "tenant_id")?.extract()?,
        arg(a, "memory_id")?.extract()?,
    );
    let expected = arg(a, "expected_version")?.unbind();
    ready(i.py(), "InMemoryMemory.delete", move |py| {
        let found = me
            .get()
            .store
            .with(|s| s.records.get(&key).map(|r| r.clone_ref(py)));
        let Some(rec) = found else {
            return Ok(pyo3::types::PyBool::new(py, false)
                .to_owned()
                .into_any()
                .unbind());
        };
        let expected = expected.bind(py);
        let version = rec.bind(py).getattr("version")?;
        if !expected.is_none() && version.ne(expected)? {
            return Err(error(
                py,
                "MemoryConflictError",
                format!(
                    "memory {} version drift: expected {}, live {}",
                    key.1,
                    expected.str()?,
                    version.str()?
                ),
            ));
        }
        me.get().store.with(|s| s.records.shift_remove(&key));
        Ok(pyo3::types::PyBool::new(py, true)
            .to_owned()
            .into_any()
            .unbind())
    })
}

fn mem_list(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let me = mem_of(i)?;
    let a = a.clone().unbind();
    ready(i.py(), "InMemoryMemory.list", move |py| {
        let a = a.bind(py);
        let tenant: String = arg(a, "tenant_id")?.extract()?;
        let scope = arg(a, "scope")?;
        let scope_key = arg(a, "scope_key")?;
        let kinds = arg(a, "kinds")?;
        let kind_set: Option<Vec<String>> = if kinds.is_truthy()? {
            Some(strings(&kinds)?)
        } else {
            None
        };
        let limit: i64 = arg(a, "limit")?.extract()?;
        let offset: i64 = arg(a, "offset")?.extract()?;
        let mut rows = Vec::new();
        for rec in me.get().records(py, &tenant) {
            let r = rec.bind(py);
            if !scope.is_none() && !r.getattr("scope")?.is(&scope) {
                continue;
            }
            if !scope_key.is_none() && r.getattr("scope_key")?.ne(&scope_key)? {
                continue;
            }
            if let Some(kinds) = &kind_set
                && !kinds.contains(&s(r, "kind")?)
            {
                continue;
            }
            rows.push((timestamp(&r.getattr("updated_at")?)?, s(r, "id")?, rec));
        }
        rows.sort_by(|x, y| y.0.total_cmp(&x.0).then_with(|| y.1.cmp(&x.1)));
        // `rows[offset : offset + limit]` with Python's slice rules.
        let all = PyList::new(py, rows.into_iter().map(|(_, _, r)| r))?;
        Ok(all
            .as_any()
            .get_item(slice_of(py, offset, limit)?)?
            .unbind())
    })
}

fn slice_of(py: Python<'_>, offset: i64, limit: i64) -> PyResult<Bound<'_, PyAny>> {
    py.import("builtins")?
        .getattr("slice")?
        .call1((offset, offset + limit))
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let co = Kind::Coroutine;
    let class = py.get_type::<PyInMemoryMemory>();
    AsyncMethod::install(
        &class,
        "write",
        "self, tenant_id, scope, scope_key, text, *, kind='fact', metadata=None, source_refs=None, salience=0.0, similarity_threshold=None, max_records_per_scope=None, expected_version=None, provenance=None",
        co,
        mem_write,
    )?;
    AsyncMethod::install(
        &class,
        "recall",
        "self, tenant_id, query, *, scopes=None, scope_keys=None, kinds=None, limit=10",
        co,
        mem_rank,
    )?;
    AsyncMethod::install(
        &class,
        "search",
        "self, tenant_id, query, *, scopes=None, scope_keys=None, kinds=None, limit=20",
        co,
        mem_rank,
    )?;
    AsyncMethod::install(&class, "get", "self, tenant_id, memory_id", co, mem_get)?;
    AsyncMethod::install(
        &class,
        "delete",
        "self, tenant_id, memory_id, *, expected_version=None",
        co,
        mem_delete,
    )?;
    AsyncMethod::install(
        &class,
        "list",
        "self, tenant_id, *, scope=None, scope_key=None, kinds=None, limit=100, offset=0",
        co,
        mem_list,
    )?;
    let publish = |name: &str, value: Bound<'_, PyAny>| {
        crate::surface::namespace::publish(m, MODULE, name, value)
    };
    publish("InMemoryMemory", class.into_any())?;
    publish(
        "_normalise_memory_text",
        wrap_pyfunction!(_normalise_memory_text, m)?.into_any(),
    )?;
    publish(
        "_token_jaccard",
        wrap_pyfunction!(_token_jaccard, m)?.into_any(),
    )?;
    Ok(())
}
