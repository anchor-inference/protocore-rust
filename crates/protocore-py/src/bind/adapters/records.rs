// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The skill store of `tests_support/adapters.py`, the extension's private
//! twin the engine tests and the benchmark build a turn from.
//!
//! It keeps the host's objects as given, in native maps with the
//! reference's order (`dict` insertion order: re-assigning a key keeps its
//! place, `pop` closes the gap). Its logic - keys, filters, slices - is
//! here; the values are the facade's contract classes (the types area's),
//! read through their attributes and built by their class.

use std::collections::HashMap;

use indexmap::IndexMap;
use protocore::exec::lock::{Level, LevelLock};
use protocore::tests_support::adapters::stores::sha256_hex;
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

macro_rules! store_class {
    ($rust:ident, $name:literal, $state:ty) => {
        #[pyclass(module = "protocore._rs._testing", name = $name, subclass, dict, weakref, frozen)]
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
        crate::gc::gc_class!($rust {
            traverse: [state],
            clear_shared: [state]
        });
    };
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
    publish("InMemorySkillStore", skills.into_any())?;
    Ok(())
}
