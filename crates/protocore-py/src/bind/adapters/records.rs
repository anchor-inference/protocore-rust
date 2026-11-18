// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The record stores of `tests_support/adapters.py`: sessions, runs, todos,
//! the search index, skills and the tool registry.
//!
//! These keep the host's objects as given (a session read back is the
//! session stored, as in the reference), in native maps with the
//! reference's order (`dict` insertion order: re-assigning a key keeps its
//! place, `pop` closes the gap). Their logic - keys, filters, slices,
//! ranking - is here; the values are the facade's contract classes (the
//! types area's), read through their attributes and built by their class.

use std::collections::HashMap;

use indexmap::IndexMap;
use protocore::exec::lock::{Level, LevelLock};
use protocore::tests_support::adapters::stores::{py_head, sha256_hex};
use pyo3::exceptions::{PyKeyError, PyTypeError};
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyBytes, PyDict, PyList, PyTuple};

use super::asyncdef::{AsyncMethod, Kind};
use super::llm::{MODULE, ready};

type Key = (String, String);

fn arg<'py>(a: &Bound<'py, PyDict>, name: &str) -> PyResult<Bound<'py, PyAny>> {
    a.get_item(name)?
        .ok_or_else(|| PyTypeError::new_err(format!("missing argument {name:?}")))
}

fn text(a: &Bound<'_, PyDict>, name: &str) -> PyResult<String> {
    arg(a, name)?.extract()
}

fn attr(object: &Bound<'_, PyAny>, name: &str) -> PyResult<String> {
    object.getattr(name)?.extract()
}

fn error(py: Python<'_>, module: &str, class: &str, message: &str) -> PyErr {
    match py
        .import(module)
        .and_then(|m| m.getattr(class))
        .and_then(|c| c.call1((message,)))
    {
        Ok(value) => PyErr::from_value(value),
        Err(error) => error,
    }
}

fn none(py: Python<'_>) -> PyResult<Py<PyAny>> {
    Ok(py.None())
}

fn list_of(py: Python<'_>, items: Vec<Py<PyAny>>) -> PyResult<Py<PyAny>> {
    Ok(PyList::new(py, items)?.into_any().unbind())
}

fn boolean(py: Python<'_>, value: bool) -> Py<PyAny> {
    PyBool::new(py, value).to_owned().into_any().unbind()
}

/// `items[:limit]`.
fn head(py: Python<'_>, items: &[Py<PyAny>], limit: i64) -> Vec<Py<PyAny>> {
    let indices: Vec<usize> = (0..items.len()).collect();
    py_head(&indices, limit)
        .into_iter()
        .map(|i| items[i].clone_ref(py))
        .collect()
}

fn clone_all(py: Python<'_>, items: &[Py<PyAny>]) -> Vec<Py<PyAny>> {
    items.iter().map(|i| i.clone_ref(py)).collect()
}

macro_rules! store_class {
    ($rust:ident, $name:literal, $state:ty) => {
        #[pyclass(module = "protocore.tests_support.adapters", name = $name, subclass, dict, weakref, frozen)]
        pub(crate) struct $rust {
            state: LevelLock<$state>,
        }

        #[pymethods]
        impl $rust {
            #[new]
            #[pyo3(signature = (*_args, **_kwargs))]
            fn new(_args: &Bound<'_, PyTuple>, _kwargs: Option<&Bound<'_, PyDict>>) -> Self {
                Self {
                    state: LevelLock::new(Level::Cell, Default::default()),
                }
            }
        }

        impl $rust {
            fn of(instance: &Bound<'_, PyAny>) -> PyResult<Py<$rust>> {
                Ok(instance.cast::<$rust>()?.clone().unbind())
            }
        }

        // The records the store keeps are the host's objects, which may
        // refer back to the store.
        crate::gc::gc_class!($rust { traverse: [state], clear_shared: [state] });
    };
}

// Sessions -------------------------------------------------------------------

#[derive(Default)]
struct Sessions {
    sessions: IndexMap<Key, Py<PyAny>>,
    messages: HashMap<Key, Vec<Py<PyAny>>>,
}

crate::gc::trace_fields!(Sessions { sessions, messages });

store_class!(PyInMemorySessionStore, "InMemorySessionStore", Sessions);

const SESSION: &str = "protocore.contracts.session";

fn session_create(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let me = PyInMemorySessionStore::of(i)?;
    let session = arg(a, "session")?;
    let key = (attr(&session, "tenant_id")?, attr(&session, "id")?);
    let session = session.unbind();
    ready(i.py(), "InMemorySessionStore.create", move |py| {
        me.get().state.with(|s| s.sessions.insert(key, session));
        none(py)
    })
}

fn session_get(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let me = PyInMemorySessionStore::of(i)?;
    let (id, tenant) = (text(a, "session_id")?, text(a, "tenant_id")?);
    ready(i.py(), "InMemorySessionStore.get", move |py| {
        let found = me.get().state.with(|s| {
            s.sessions
                .get(&(tenant, id.clone()))
                .map(|v| v.clone_ref(py))
        });
        found.ok_or_else(|| error(py, SESSION, "SessionNotFoundError", &id))
    })
}

fn session_append(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let me = PyInMemorySessionStore::of(i)?;
    let (id, tenant) = (text(a, "session_id")?, text(a, "tenant_id")?);
    let message = arg(a, "message")?.unbind();
    ready(i.py(), "InMemorySessionStore.append_message", move |py| {
        let key = (tenant, id.clone());
        let known = me.get().state.with(|s| {
            if !s.sessions.contains_key(&key) {
                return false;
            }
            s.messages.entry(key).or_default().push(message);
            true
        });
        if known {
            none(py)
        } else {
            Err(error(py, SESSION, "SessionNotFoundError", &id))
        }
    })
}

fn session_list_messages(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let me = PyInMemorySessionStore::of(i)?;
    let (id, tenant) = (text(a, "session_id")?, text(a, "tenant_id")?);
    let since = arg(a, "since")?.unbind();
    let limit: i64 = arg(a, "limit")?.extract()?;
    ready(i.py(), "InMemorySessionStore.list_messages", move |py| {
        let key = (tenant, id.clone());
        let messages = me.get().state.with(|s| {
            s.sessions
                .contains_key(&key)
                .then(|| clone_all(py, s.messages.get(&key).map_or(&[][..], Vec::as_slice)))
        });
        let Some(mut messages) = messages else {
            return Err(error(py, SESSION, "SessionNotFoundError", &id));
        };
        let since = since.bind(py);
        if !since.is_none() {
            let mut kept = Vec::new();
            for m in messages {
                if m.bind(py).getattr("created_at")?.gt(since)? {
                    kept.push(m);
                }
            }
            messages = kept;
        }
        list_of(py, head(py, &messages, limit))
    })
}

// Runs -----------------------------------------------------------------------

#[derive(Default)]
struct Runs {
    runs: IndexMap<Key, Py<PyAny>>,
}

crate::gc::trace_fields!(Runs { runs });

store_class!(PyInMemoryRunStore, "InMemoryRunStore", Runs);

const RUN: &str = "protocore.contracts.run";

fn run_lookup(py: Python<'_>, me: &Py<PyInMemoryRunStore>, key: &Key) -> PyResult<Py<PyAny>> {
    me.get()
        .state
        .with(|s| s.runs.get(key).map(|v| v.clone_ref(py)))
        .ok_or_else(|| error(py, RUN, "RunNotFoundError", &key.1))
}

fn run_create(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let me = PyInMemoryRunStore::of(i)?;
    let run = arg(a, "run")?;
    let key = (attr(&run, "tenant_id")?, attr(&run, "id")?);
    let run = run.unbind();
    ready(i.py(), "InMemoryRunStore.create", move |py| {
        me.get().state.with(|s| s.runs.insert(key, run));
        none(py)
    })
}

fn run_get(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let me = PyInMemoryRunStore::of(i)?;
    let key = (text(a, "tenant_id")?, text(a, "run_id")?);
    ready(i.py(), "InMemoryRunStore.get", move |py| {
        run_lookup(py, &me, &key)
    })
}

/// `run.model_copy(update={field: value})` stored back.
fn run_update(
    i: &Bound<'_, PyAny>,
    a: &Bound<'_, PyDict>,
    field: &'static str,
    given: &str,
) -> PyResult<Py<PyAny>> {
    let me = PyInMemoryRunStore::of(i)?;
    let key = (text(a, "tenant_id")?, text(a, "run_id")?);
    let value = arg(a, given)?.unbind();
    ready(i.py(), "InMemoryRunStore.update", move |py| {
        let run = run_lookup(py, &me, &key)?;
        let update = PyDict::new(py);
        update.set_item(field, value)?;
        let kwargs = PyDict::new(py);
        kwargs.set_item("update", update)?;
        let copied = run
            .bind(py)
            .call_method("model_copy", (), Some(&kwargs))?
            .unbind();
        me.get().state.with(|s| s.runs.insert(key, copied));
        none(py)
    })
}

fn run_update_status(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    run_update(i, a, "status", "status")
}

fn run_flush_terminal(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    run_update(i, a, "detail_blob_ref", "detail_blob_ref")
}

fn run_list(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let me = PyInMemoryRunStore::of(i)?;
    let tenant = text(a, "tenant_id")?;
    let filters = arg(a, "filters")?.unbind();
    let limit: i64 = arg(a, "limit")?.extract()?;
    ready(i.py(), "InMemoryRunStore.list", move |py| {
        let mut items: Vec<Py<PyAny>> = me.get().state.with(|s| {
            s.runs
                .iter()
                .filter(|((t, _), _)| *t == tenant)
                .map(|(_, r)| r.clone_ref(py))
                .collect()
        });
        let filters = filters.bind(py);
        if filters.is_truthy()? {
            let getattr = py.import("builtins")?.getattr("getattr")?;
            let mut kept = Vec::new();
            'runs: for run in items {
                for item in filters.call_method0("items")?.try_iter()? {
                    let (k, v): (Bound<'_, PyAny>, Bound<'_, PyAny>) = item?.extract()?;
                    if !getattr.call1((run.bind(py), k, py.None()))?.eq(v)? {
                        continue 'runs;
                    }
                }
                kept.push(run);
            }
            items = kept;
        }
        list_of(py, head(py, &items, limit))
    })
}

// Todos ----------------------------------------------------------------------

#[derive(Default)]
struct Todos {
    store: HashMap<Key, Vec<Py<PyAny>>>,
}

crate::gc::trace_fields!(Todos { store });

store_class!(PyInMemoryTodoStorage, "InMemoryTodoStorage", Todos);

fn todo_read(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let me = PyInMemoryTodoStorage::of(i)?;
    let key = (text(a, "tenant_id")?, text(a, "session_id")?);
    ready(i.py(), "InMemoryTodoStorage.read", move |py| {
        let items = me
            .get()
            .state
            .with(|s| clone_all(py, s.store.get(&key).map_or(&[][..], Vec::as_slice)));
        list_of(py, items)
    })
}

fn todo_write(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let me = PyInMemoryTodoStorage::of(i)?;
    let key = (text(a, "tenant_id")?, text(a, "session_id")?);
    let todos = arg(a, "todos")?
        .try_iter()?
        .map(|t| t.map(Bound::unbind))
        .collect::<PyResult<Vec<_>>>()?;
    ready(i.py(), "InMemoryTodoStorage.write", move |py| {
        me.get().state.with(|s| s.store.insert(key, todos));
        none(py)
    })
}

// Search ---------------------------------------------------------------------

#[derive(Default)]
struct Docs {
    docs: IndexMap<Key, Py<PyAny>>,
}

crate::gc::trace_fields!(Docs { docs });

store_class!(PyInMemorySearchIndex, "InMemorySearchIndex", Docs);

fn search_index(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let me = PyInMemorySearchIndex::of(i)?;
    let doc = arg(a, "doc")?;
    let key = (attr(&doc, "tenant_id")?, attr(&doc, "doc_id")?);
    let doc = doc.unbind();
    ready(i.py(), "InMemorySearchIndex.index", move |py| {
        me.get().state.with(|s| s.docs.insert(key, doc));
        none(py)
    })
}

fn search_delete(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let me = PyInMemorySearchIndex::of(i)?;
    let key = (text(a, "tenant_id")?, text(a, "doc_id")?);
    ready(i.py(), "InMemorySearchIndex.delete", move |py| {
        Ok(boolean(
            py,
            me.get().state.with(|s| s.docs.shift_remove(&key).is_some()),
        ))
    })
}

/// `search`: every doc of the tenant matching the filters whose fields,
/// lowered and joined, contain the lowered query; score 1.0.
fn search_search(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let me = PyInMemorySearchIndex::of(i)?;
    let query: String = text(a, "query")?;
    let tenant = text(a, "tenant_id")?;
    let filters = arg(a, "filters")?.unbind();
    let limit: i64 = arg(a, "limit")?.extract()?;
    ready(i.py(), "InMemorySearchIndex.search", move |py| {
        let q = query.to_lowercase();
        let docs: Vec<(String, Py<PyAny>)> = me.get().state.with(|s| {
            s.docs
                .iter()
                .filter(|((t, _), _)| *t == tenant)
                .map(|((_, id), d)| (id.clone(), d.clone_ref(py)))
                .collect()
        });
        let filters = filters.bind(py);
        let hit_class = py.import("protocore.contracts.search")?.getattr("Hit")?;
        let mut hits = Vec::new();
        'docs: for (doc_id, doc) in docs {
            let fields = doc.bind(py).getattr("fields")?;
            if filters.is_truthy()? {
                for item in filters.call_method0("items")?.try_iter()? {
                    let (k, v): (Bound<'_, PyAny>, Bound<'_, PyAny>) = item?.extract()?;
                    if fields.call_method1("get", (k,))?.ne(v)? {
                        continue 'docs;
                    }
                }
            }
            let mut blob = Vec::new();
            for value in fields.call_method0("values")?.try_iter()? {
                blob.push(value?.str()?.to_string().to_lowercase());
            }
            if !q.is_empty() && !blob.join(" ").contains(&q) {
                continue;
            }
            let kwargs = PyDict::new(py);
            kwargs.set_item("doc_id", doc_id)?;
            kwargs.set_item("score", 1.0)?;
            kwargs.set_item("fields", fields)?;
            hits.push(hit_class.call((), Some(&kwargs))?.unbind());
        }
        list_of(py, head(py, &hits, limit))
    })
}

// Skills ---------------------------------------------------------------------

#[derive(Default)]
struct Skills {
    store: IndexMap<Key, (Py<PyAny>, String)>,
    files: HashMap<Key, IndexMap<String, Vec<u8>>>,
    enabled: HashMap<Key, bool>,
}

crate::gc::trace_fields!(Skills { store });

store_class!(PyInMemorySkillStore, "InMemorySkillStore", Skills);

const SKILLS: &str = "protocore.contracts.skills";
const TYPES: &str = "protocore.contracts.types";

fn build<'py>(
    py: Python<'py>,
    module: &str,
    class: &str,
    fields: &[(&str, Bound<'py, PyAny>)],
) -> PyResult<Bound<'py, PyAny>> {
    let kwargs = PyDict::new(py);
    for (k, v) in fields {
        kwargs.set_item(*k, v)?;
    }
    py.import(module)?.getattr(class)?.call((), Some(&kwargs))
}

fn index_entry<'py>(
    py: Python<'py>,
    id: Bound<'py, PyAny>,
    name: Bound<'py, PyAny>,
    description: Bound<'py, PyAny>,
    enabled: bool,
) -> PyResult<Bound<'py, PyAny>> {
    build(
        py,
        SKILLS,
        "SkillIndexEntry",
        &[
            ("id", id),
            ("name", name),
            ("description", description),
            ("enabled", PyBool::new(py, enabled).to_owned().into_any()),
        ],
    )
}

impl PyInMemorySkillStore {
    fn entries(
        &self,
        py: Python<'_>,
        account: &str,
        names: Option<&[String]>,
        enabled_only: bool,
    ) -> PyResult<Py<PyAny>> {
        let rows: Vec<(Py<PyAny>, bool)> = self.state.with(|s| {
            s.store
                .iter()
                .filter(|((t, _), _)| t == account)
                .map(|(key, (manifest, _))| {
                    (
                        manifest.clone_ref(py),
                        s.enabled.get(key).copied().unwrap_or(true),
                    )
                })
                .collect()
        });
        let mut out = Vec::new();
        for (manifest, enabled) in rows {
            let manifest = manifest.bind(py);
            if let Some(names) = names {
                let name: String = attr(manifest, "name")?;
                if !names.contains(&name) {
                    continue;
                }
            }
            if enabled_only && !enabled {
                continue;
            }
            out.push(
                index_entry(
                    py,
                    manifest.getattr("id")?,
                    manifest.getattr("name")?,
                    manifest.getattr("description")?,
                    enabled,
                )?
                .unbind(),
            );
        }
        list_of(py, out)
    }
}

#[pymethods]
impl PyInMemorySkillStore {
    /// Test helper: add a file to the bundle overlay.
    fn put_file(&self, account_id: String, skill_id: String, path: String, body: Vec<u8>) {
        self.state.with(|s| {
            s.files
                .entry((account_id, skill_id))
                .or_default()
                .insert(path, body);
        });
    }
}

fn skill_list(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let me = PyInMemorySkillStore::of(i)?;
    let account = text(a, "account_id")?;
    ready(i.py(), "InMemorySkillStore.list", move |py| {
        me.get().entries(py, &account, None, true)
    })
}

fn skill_subset(
    i: &Bound<'_, PyAny>,
    a: &Bound<'_, PyDict>,
    enabled_only: bool,
) -> PyResult<Py<PyAny>> {
    let me = PyInMemorySkillStore::of(i)?;
    let account = text(a, "account_id")?;
    let names = arg(a, "names")?
        .try_iter()?
        .map(|n| n?.extract::<String>())
        .collect::<PyResult<Vec<_>>>()?;
    ready(i.py(), "InMemorySkillStore.list_subset", move |py| {
        me.get().entries(py, &account, Some(&names), enabled_only)
    })
}

fn skill_list_subset(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    skill_subset(i, a, false)
}

fn skill_list_enabled_subset(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    skill_subset(i, a, true)
}

fn skill_load(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let me = PyInMemorySkillStore::of(i)?;
    let key = (text(a, "account_id")?, text(a, "skill_id")?);
    ready(i.py(), "InMemorySkillStore.load", move |py| {
        let found = me
            .get()
            .state
            .with(|s| s.store.get(&key).map(|(m, b)| (m.clone_ref(py), b.clone())));
        let Some((manifest, body)) = found else {
            // `self._store[key]`: the KeyError of the tuple.
            return Err(PyKeyError::new_err((
                PyTuple::new(py, [&key.0, &key.1])?.unbind(),
            )));
        };
        Ok(build(
            py,
            SKILLS,
            "SkillBundle",
            &[
                ("manifest", manifest.into_bound(py)),
                ("body", body.into_pyobject(py)?.into_any()),
            ],
        )?
        .unbind())
    })
}

fn skill_upsert(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let me = PyInMemorySkillStore::of(i)?;
    let account = text(a, "account_id")?;
    let manifest = arg(a, "manifest")?;
    let id = attr(&manifest, "id")?;
    let manifest = manifest.unbind();
    let body = text(a, "body")?;
    ready(i.py(), "InMemorySkillStore.upsert", move |py| {
        me.get()
            .state
            .with(|s| s.store.insert((account, id), (manifest, body)));
        none(py)
    })
}

/// `create` and `update`: a manifest of the payload under `skill_id`.
fn skill_write(
    py: Python<'_>,
    me: &Py<PyInMemorySkillStore>,
    account: String,
    skill_id: String,
    payload: &Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    let manifest = build(
        py,
        TYPES,
        "SkillManifest",
        &[
            ("id", skill_id.clone().into_pyobject(py)?.into_any()),
            ("name", payload.getattr("name")?),
            ("description", payload.getattr("description")?),
            ("tenant_id", account.clone().into_pyobject(py)?.into_any()),
        ],
    )?;
    let body: String = attr(payload, "body_md")?;
    let enabled: bool = payload.getattr("enabled")?.extract()?;
    let key = (account, skill_id.clone());
    me.get().state.with(|s| {
        s.store.insert(key.clone(), (manifest.unbind(), body));
        s.enabled.insert(key, enabled);
    });
    Ok(index_entry(
        py,
        skill_id.into_pyobject(py)?.into_any(),
        payload.getattr("name")?,
        payload.getattr("description")?,
        enabled,
    )?
    .unbind())
}

fn skill_create(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let me = PyInMemorySkillStore::of(i)?;
    let account = text(a, "account_id")?;
    let payload = arg(a, "payload")?.unbind();
    ready(i.py(), "InMemorySkillStore.create", move |py| {
        let new_id: String = py.import("uuid")?.call_method0("uuid4")?.str()?.extract()?;
        skill_write(py, &me, account, new_id, payload.bind(py))
    })
}

fn skill_update(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let me = PyInMemorySkillStore::of(i)?;
    let account = text(a, "account_id")?;
    let skill_id = text(a, "skill_id")?;
    let payload = arg(a, "payload")?.unbind();
    ready(i.py(), "InMemorySkillStore.update", move |py| {
        let known = me
            .get()
            .state
            .with(|s| s.store.contains_key(&(account.clone(), skill_id.clone())));
        if !known {
            return Err(error(
                py,
                SKILLS,
                "SkillNotFoundError",
                &format!("skill {skill_id} not found"),
            ));
        }
        skill_write(py, &me, account, skill_id, payload.bind(py))
    })
}

fn skill_delete(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let me = PyInMemorySkillStore::of(i)?;
    let key = (text(a, "account_id")?, text(a, "skill_id")?);
    ready(i.py(), "InMemorySkillStore.delete", move |py| {
        me.get().state.with(|s| {
            s.store.shift_remove(&key);
            s.enabled.remove(&key);
        });
        none(py)
    })
}

fn skill_set_enabled(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let me = PyInMemorySkillStore::of(i)?;
    let key = (text(a, "account_id")?, text(a, "skill_id")?);
    let enabled: bool = arg(a, "enabled")?.is_truthy()?;
    ready(i.py(), "InMemorySkillStore.set_enabled", move |py| {
        me.get().state.with(|s| s.enabled.insert(key, enabled));
        none(py)
    })
}

fn file_ref<'py>(
    py: Python<'py>,
    path: &str,
    body: &[u8],
    mime: Bound<'py, PyAny>,
) -> PyResult<Py<PyAny>> {
    let hash = sha256_hex(body);
    Ok(build(
        py,
        SKILLS,
        "SkillFileRef",
        &[
            ("path", path.into_pyobject(py)?.into_any()),
            ("size_bytes", body.len().into_pyobject(py)?.into_any()),
            ("mime_type", mime),
            ("content_hash", hash.into_pyobject(py)?.into_any()),
        ],
    )?
    .unbind())
}

fn skill_list_files(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let me = PyInMemorySkillStore::of(i)?;
    let key = (text(a, "account_id")?, text(a, "skill_id")?);
    ready(i.py(), "InMemorySkillStore.list_files", move |py| {
        let (bundle, legacy) = me.get().state.with(|s| {
            (
                s.files.get(&key).cloned(),
                s.store.get(&key).map(|(_, body)| body.clone()),
            )
        });
        if bundle.is_none() && legacy.is_none() {
            return list_of(py, Vec::new());
        }
        let skills = py.import(SKILLS)?;
        let entry_path = skills.getattr("SKILL_ENTRY_PATH")?;
        let entry_mime = skills.getattr("SKILL_ENTRY_MIME_TYPE")?;
        let Some(bundle) = bundle else {
            let body = legacy.unwrap_or_default();
            let path: String = entry_path.extract()?;
            return list_of(py, vec![file_ref(py, &path, body.as_bytes(), entry_mime)?]);
        };
        let mut out = Vec::new();
        for (path, body) in &bundle {
            let mime = if entry_path.eq(path)? {
                entry_mime.clone()
            } else {
                "application/octet-stream".into_pyobject(py)?.into_any()
            };
            out.push(file_ref(py, path, body, mime)?);
        }
        list_of(py, out)
    })
}

fn skill_load_file(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let me = PyInMemorySkillStore::of(i)?;
    let key = (text(a, "account_id")?, text(a, "skill_id")?);
    let path = text(a, "path")?;
    ready(i.py(), "InMemorySkillStore.load_file", move |py| {
        let bundle = me
            .get()
            .state
            .with(|s| s.files.get(&key).map(|b| b.get(&path).cloned()));
        let found = match bundle {
            Some(found) => found,
            None => {
                let entry_path = py.import(SKILLS)?.getattr("SKILL_ENTRY_PATH")?;
                if entry_path.ne(&path)? {
                    None
                } else {
                    me.get()
                        .state
                        .with(|s| s.store.get(&key).map(|(_, body)| body.as_bytes().to_vec()))
                }
            }
        };
        Ok(match found {
            Some(body) => PyBytes::new(py, &body).into_any().unbind(),
            None => py.None(),
        })
    })
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let co = Kind::Coroutine;
    let sessions = py.get_type::<PyInMemorySessionStore>();
    AsyncMethod::install(&sessions, "create", "self, session", co, session_create)?;
    AsyncMethod::install(
        &sessions,
        "get",
        "self, session_id, tenant_id",
        co,
        session_get,
    )?;
    AsyncMethod::install(
        &sessions,
        "append_message",
        "self, session_id, tenant_id, message",
        co,
        session_append,
    )?;
    AsyncMethod::install(
        &sessions,
        "list_messages",
        "self, session_id, tenant_id, *, since=None, limit=200",
        co,
        session_list_messages,
    )?;
    let runs = py.get_type::<PyInMemoryRunStore>();
    AsyncMethod::install(&runs, "create", "self, run", co, run_create)?;
    AsyncMethod::install(&runs, "get", "self, run_id, tenant_id", co, run_get)?;
    AsyncMethod::install(
        &runs,
        "update_status",
        "self, run_id, tenant_id, status",
        co,
        run_update_status,
    )?;
    AsyncMethod::install(
        &runs,
        "list",
        "self, tenant_id, *, filters=None, limit=100",
        co,
        run_list,
    )?;
    AsyncMethod::install(
        &runs,
        "flush_terminal",
        "self, run_id, tenant_id, detail_blob_ref",
        co,
        run_flush_terminal,
    )?;
    let todos = py.get_type::<PyInMemoryTodoStorage>();
    AsyncMethod::install(&todos, "read", "self, session_id, tenant_id", co, todo_read)?;
    AsyncMethod::install(
        &todos,
        "write",
        "self, session_id, tenant_id, todos",
        co,
        todo_write,
    )?;
    let search = py.get_type::<PyInMemorySearchIndex>();
    AsyncMethod::install(&search, "index", "self, doc", co, search_index)?;
    AsyncMethod::install(
        &search,
        "search",
        "self, query, tenant_id, *, filters=None, limit=20",
        co,
        search_search,
    )?;
    AsyncMethod::install(
        &search,
        "delete",
        "self, doc_id, tenant_id",
        co,
        search_delete,
    )?;
    let skills = py.get_type::<PyInMemorySkillStore>();
    AsyncMethod::install(&skills, "list", "self, account_id", co, skill_list)?;
    AsyncMethod::install(
        &skills,
        "load",
        "self, account_id, skill_id",
        co,
        skill_load,
    )?;
    AsyncMethod::install(
        &skills,
        "upsert",
        "self, account_id, manifest, body",
        co,
        skill_upsert,
    )?;
    AsyncMethod::install(
        &skills,
        "create",
        "self, account_id, payload",
        co,
        skill_create,
    )?;
    AsyncMethod::install(
        &skills,
        "update",
        "self, account_id, skill_id, payload",
        co,
        skill_update,
    )?;
    AsyncMethod::install(
        &skills,
        "delete",
        "self, account_id, skill_id",
        co,
        skill_delete,
    )?;
    AsyncMethod::install(
        &skills,
        "set_enabled",
        "self, account_id, skill_id, *, enabled",
        co,
        skill_set_enabled,
    )?;
    AsyncMethod::install(
        &skills,
        "list_subset",
        "self, account_id, names",
        co,
        skill_list_subset,
    )?;
    AsyncMethod::install(
        &skills,
        "list_enabled_subset",
        "self, account_id, names",
        co,
        skill_list_enabled_subset,
    )?;
    AsyncMethod::install(
        &skills,
        "list_files",
        "self, account_id, skill_id",
        co,
        skill_list_files,
    )?;
    AsyncMethod::install(
        &skills,
        "load_file",
        "self, account_id, skill_id, path",
        co,
        skill_load_file,
    )?;
    let publish = |name: &str, value: Bound<'_, PyAny>| {
        crate::surface::namespace::publish(m, MODULE, name, value)
    };
    publish("InMemorySessionStore", sessions.into_any())?;
    publish("InMemoryRunStore", runs.into_any())?;
    publish("InMemoryTodoStorage", todos.into_any())?;
    publish("InMemorySearchIndex", search.into_any())?;
    publish("InMemorySkillStore", skills.into_any())?;
    Ok(())
}
