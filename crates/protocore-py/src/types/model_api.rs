// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The class-level names of `pydantic.BaseModel` a native model answers for
//! beside the ones the model base builds: `model_rebuild`,
//! `model_computed_fields`, `model_post_init`, `model_validate_strings`,
//! `model_parametrized_name` and the version 1 names (`dict`, `json`,
//! `copy`, `parse_obj`, `parse_raw`, `parse_file`, `from_orm`, `construct`,
//! `schema`, `schema_json`, `validate`, `update_forward_refs`).
//!
//! Where Pydantic's own function only calls the version 2 names a native
//! class answers, that function is put on the class as it is
//! ([`borrowed`]): its signature, its deprecation warning and its words are
//! the installed Pydantic's. The rest are written in `model/pydantic_api.py`.
//!
//! **`model_rebuild`.** A native class is complete from the start, so
//! `model_rebuild()` answers `None`, as Pydantic's does of a complete model.
//! `model_rebuild(force=True)` reads the class's `model_fields` again: a
//! field whose `FieldInfo` now states another default (or default factory)
//! than the catalog declares takes it from then on, for every constructor
//! of exactly that class - Pydantic's rebuilt schema is the class's own -,
//! and its JSON schema states it; a dump with `exclude_defaults=True`
//! measures the class's fields against it ([`rebuilt_defaults_for_dump`]).
//! Setting the default back and rebuilding again takes the catalog's default
//! back. A Python subclass takes the defaults the copies of its parent's
//! fields state when it is made ([`inherit`]). A constructor or a dump of a
//! class with no changed default pays one atomic read ([`merged`]).

use std::collections::HashMap;
use std::ffi::CString;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use protocore::exec::lock::{Level, LevelLock};

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyModule, PyType};

/// What a constructor of a rebuilt class puts in for a field left out.
enum Changed {
    /// A default other than the catalog's.
    Value(Py<PyAny>),
    /// A default factory other than the catalog's.
    Factory(Py<PyAny>),
}

type Defaults = Arc<Vec<(String, Changed)>>;

/// The changed defaults of each rebuilt class, by the address of its type
/// object, with the type itself (so the address names it while the entry
/// lives) and, for a native class itself (not a Python subclass), the name
/// of its model.
type Table = HashMap<usize, (Py<PyType>, Defaults, Option<String>)>;

/// The changed defaults of the native models a class's schema was made with,
/// by the address of the class's type object, with the type itself: what the
/// class's schema embeds of a nested model is that model's defaults as they
/// were when the class was made or rebuilt, so a rebuild of the nested class
/// after that is not seen by the class's dump.
type Nested = HashMap<usize, (Py<PyType>, Arc<Vec<(String, Defaults)>>)>;

/// Whether any class was rebuilt with a changed default: read by every
/// constructor first.
static ANY: AtomicBool = AtomicBool::new(false);

/// Whether any class's schema embeds a nested model's changed default.
static ANY_NESTED: AtomicBool = AtomicBool::new(false);

static VIEWS: LevelLock<Option<Nested>> = LevelLock::new(Level::Cell, None);

/// The changed defaults of each rebuilt class, by the address of its type
/// object (a class object lives as long as an entry names it: its type is
/// held below).
static CHANGED: LevelLock<Option<Table>> = LevelLock::new(Level::Cell, None);

/// The models whose constructors read the changed defaults
/// ([`note_reader`]): a rebuild of another class that changes a default is
/// refused rather than ignored.
static READERS: LevelLock<Vec<&'static str>> = LevelLock::new(Level::Cell, Vec::new());

/// `model`'s constructors put in the changed defaults of a rebuild.
pub(crate) fn note_reader(model: &'static str) {
    READERS.with(|readers| {
        if !readers.contains(&model) {
            readers.push(model);
        }
    });
}

fn reads_defaults(model: &str) -> bool {
    READERS.with(|readers| readers.contains(&model))
}

fn defaults_of(cls: &Bound<'_, PyType>) -> Option<Defaults> {
    if !ANY.load(Ordering::Acquire) {
        return None;
    }
    let key = cls.as_ptr() as usize;
    CHANGED.with(|held| {
        held.as_ref()?
            .get(&key)
            .map(|(_, defaults, _)| defaults.clone())
    })
}

/// `given` with the changed defaults of `cls` put in for the fields it leaves
/// out (a new dictionary), or `None` when `cls` changed none: what a
/// constructor reads in place of `given`, while what the caller supplied is
/// still `given` alone.
pub(crate) fn merged<'py>(
    cls: &Bound<'py, PyType>,
    given: Option<&Bound<'py, PyAny>>,
) -> PyResult<Option<Bound<'py, PyDict>>> {
    let Some(defaults) = defaults_of(cls) else {
        return Ok(None);
    };
    let py = cls.py();
    let given = match given {
        Some(given) => match given.cast::<PyDict>() {
            Ok(given) => Some(given.clone()),
            // Not a mapping: refused as it would be without a rebuild.
            Err(_) => return Ok(None),
        },
        None => None,
    };
    let out = PyDict::new(py);
    let copy = py
        .import("pydantic._internal._utils")?
        .getattr("smart_deepcopy")?;
    for (name, changed) in defaults.iter() {
        if given
            .as_ref()
            .is_some_and(|given| given.contains(name).unwrap_or(false))
        {
            continue;
        }
        let value = match changed {
            Changed::Value(value) => copy.call1((value,))?,
            Changed::Factory(factory) => factory.bind(py).call0()?,
        };
        out.set_item(name, value)?;
    }
    if let Some(given) = given {
        out.update(given.as_mapping())?;
    }
    Ok(Some(out))
}

/// The defaults a dump of an instance of `cls` asked `exclude_defaults`
/// measures its fields against where a rebuild made one the class's: each
/// changed field with its default as JSON (a factory's made now, as Pydantic
/// calls it for the comparison), for `pydantic::with_rebuilt_defaults`;
/// `None` when nothing is asked or nothing changed (one atomic read).
pub(crate) fn rebuilt_defaults_for_dump(
    cls: &Bound<'_, PyType>,
    kwargs: Option<&Bound<'_, PyDict>>,
) -> PyResult<Option<crate::types::pydantic::RebuiltDefaults>> {
    if !ANY.load(Ordering::Acquire) && !ANY_NESTED.load(Ordering::Acquire) {
        return Ok(None);
    }
    let Some(asked) = kwargs
        .map(|k| k.get_item("exclude_defaults"))
        .transpose()?
        .flatten()
    else {
        return Ok(None);
    };
    if !asked.is_truthy()? {
        return Ok(None);
    }
    let py = cls.py();
    let as_json = |defaults: &Defaults| -> PyResult<Vec<(String, serde_json::Value)>> {
        let mut out = Vec::with_capacity(defaults.len());
        for (name, changed) in defaults.iter() {
            let value = match changed {
                Changed::Value(value) => value.bind(py).clone(),
                Changed::Factory(factory) => factory.bind(py).call0()?,
            };
            // A default of a field the crate does not hold (a host field)
            // has no JSON; the dump compares it as an object
            // (`class_default`).
            let Ok(json) = crate::types::pydantic::json_from_py(&value) else {
                continue;
            };
            out.push((name.clone(), json));
        }
        Ok(out)
    };
    let mut rebuilt = crate::types::pydantic::RebuiltDefaults::default();
    if let Some(defaults) = defaults_of(cls) {
        rebuilt.top = as_json(&defaults)?;
    }
    if ANY_NESTED.load(Ordering::Acquire) {
        let key = cls.as_ptr() as usize;
        let view = VIEWS.with(|held| held.as_ref()?.get(&key).map(|(_, view)| view.clone()));
        for (model, defaults) in view.iter().flat_map(|view| view.iter()) {
            rebuilt.nested.push((model.clone(), as_json(defaults)?));
        }
    }
    if rebuilt.top.is_empty() && rebuilt.nested.is_empty() {
        return Ok(None);
    }
    Ok(Some(rebuilt))
}

/// The default the class `cls` (the native `model` or a subclass of it)
/// states for `field` as its constructors fill it in: a default a rebuild
/// made the class's, else the catalog's; `None` for a field with no default.
pub(crate) fn class_default<'py>(
    py: Python<'py>,
    cls: &Bound<'py, PyType>,
    model: &str,
    field: &str,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    if let Some(defaults) = defaults_of(cls)
        && let Some((_, changed)) = defaults.iter().find(|(name, _)| name == field)
    {
        return Ok(Some(match changed {
            Changed::Value(value) => value.bind(py).clone(),
            Changed::Factory(factory) => factory.bind(py).call0()?,
        }));
    }
    let declared = crate::types::model_meta::declared_fields(py, model)?;
    let Some(info) = declared.bind(py).get_item(field)? else {
        return Ok(None);
    };
    let info = info.cast::<crate::types::model_meta::PyFieldInfo>()?;
    Ok(info
        .get()
        .catalog_resolve(py)?
        .map(|value| value.into_bound(py)))
}

/// `cls.model_rebuild(force=..., raise_errors=..., _parent_namespace_depth=..., _types_namespace=...)`.
pub(crate) fn rebuild(
    cls: &Bound<'_, PyType>,
    model: &str,
    force: bool,
    raise_errors: bool,
    types_namespace: Option<&Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>> {
    let py = cls.py();
    // A Python subclass's own fields are a Pydantic model of their own.
    if let Ok(shadow) = cls
        .getattr("__dict__")
        .and_then(|dict| dict.get_item("__protocore_fields__"))
    {
        let kwargs = PyDict::new(py);
        kwargs.set_item("force", force)?;
        kwargs.set_item("raise_errors", raise_errors)?;
        if let Some(namespace) = types_namespace {
            kwargs.set_item("_types_namespace", namespace)?;
        }
        shadow.call_method("model_rebuild", (), Some(&kwargs))?;
    }
    if model == "LoopConstants" {
        crate::types::runtime_constants::rebuild_subclass(
            cls,
            force,
            raise_errors,
            types_namespace,
        )?;
    }
    if !force {
        return Ok(py.None());
    }
    adopt(cls, model)?;
    REBUILDS.fetch_add(1, Ordering::AcqRel);
    Ok(pyo3::types::PyBool::new(py, true)
        .to_owned()
        .into_any()
        .unbind())
}

/// A Python subclass of `model` was made: the defaults the copies of its
/// parent's fields state (`cls.model_fields`, made by `model/subclass.py`)
/// are the class's from the start, as Pydantic builds a subclass from its
/// parent's `FieldInfo` as it stands then - a default a rebuild changed
/// before the subclass was made, or one assigned and not rebuilt yet.
pub(crate) fn inherit(cls: &Bound<'_, PyType>, model: &str) -> PyResult<()> {
    adopt(cls, model)
}

/// How many times a class was rebuilt with `force=True`.
static REBUILDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// `model_rebuild(force=True)` calls so far: a Pydantic model kept beside a
/// native class (`LoopConstants`'s) is made again when it moved.
pub(crate) fn rebuilds() -> u64 {
    REBUILDS.load(Ordering::Acquire)
}

/// The defaults `cls.model_fields` states now, other than the catalog's,
/// made the class's: what its constructors put in (`merged`), its schema
/// states and its dumps measure against.
fn adopt(cls: &Bound<'_, PyType>, model: &str) -> PyResult<()> {
    let py = cls.py();
    let fields = cls.getattr(pyo3::intern!(py, "model_fields"))?;
    let mut changed = Vec::new();
    for (name, _, _) in crate::types::model_meta::declared(model) {
        let Ok(info) = fields.get_item(name) else {
            continue;
        };
        if let Some(found) = crate::types::model_meta::changed_default(py, model, name, &info)? {
            changed.push((
                name.to_string(),
                match found {
                    crate::types::model_meta::ChangedDefault::Value(value) => Changed::Value(value),
                    crate::types::model_meta::ChangedDefault::Factory(factory) => {
                        Changed::Factory(factory)
                    }
                },
            ));
        }
    }
    if !changed.is_empty() && !reads_defaults(model) {
        crate::surface::unbuilt::note_unbuilt_hit();
        return Err(crate::surface::unbuilt::UnbuiltError::new_err(format!(
            "{model}.model_rebuild(force=True) with a changed default of {} is not built: the \
             constructor of the native {model} reads its defaults from the crate (area types)",
            changed
                .iter()
                .map(|(name, _)| name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    let key = cls.as_ptr() as usize;
    let native = cls.qualname()? == model
        && cls
            .getattr(pyo3::intern!(py, "__module__"))?
            .extract::<String>()?
            .starts_with("protocore.");
    let entry = (!changed.is_empty()).then(|| {
        (
            cls.clone().unbind(),
            Arc::new(changed),
            native.then(|| model.to_string()),
        )
    });
    // What the table held before is let go of after the lock: dropping a
    // Python object may run Python code.
    let (replaced, view) = CHANGED.with(|held| {
        let table = held.get_or_insert_with(HashMap::new);
        let replaced = match entry {
            Some(entry) => table.insert(key, entry),
            None => table.remove(&key),
        };
        ANY.store(!table.is_empty(), Ordering::Release);
        // The class's schema is made now, with the defaults the native
        // models are made with at this moment.
        let view: Vec<(String, Defaults)> = table
            .values()
            .filter_map(|(_, defaults, native)| {
                native
                    .as_ref()
                    .map(|model| (model.clone(), defaults.clone()))
            })
            .collect();
        (replaced, view)
    });
    let view_before = VIEWS.with(|views| {
        let views = views.get_or_insert_with(HashMap::new);
        let before = if view.is_empty() {
            views.remove(&key)
        } else {
            views.insert(key, (cls.clone().unbind(), Arc::new(view)))
        };
        ANY_NESTED.store(!views.is_empty(), Ordering::Release);
        before
    });
    drop(replaced);
    drop(view_before);
    Ok(())
}

/// The JSON schema of `cls` with the changed defaults of its rebuild stated.
pub(crate) fn rebuilt_schema(cls: &Bound<'_, PyType>, schema: Py<PyAny>) -> PyResult<Py<PyAny>> {
    let Some(defaults) = defaults_of(cls) else {
        return Ok(schema);
    };
    let py = cls.py();
    let Ok(properties) = schema
        .bind(py)
        .get_item("properties")
        .and_then(|p| p.cast_into::<PyDict>().map_err(Into::into))
    else {
        return Ok(schema);
    };
    for (name, changed) in defaults.iter() {
        let Changed::Value(value) = changed else {
            // A factory's value is not part of a schema, as Pydantic writes it.
            if let Some(property) = properties.get_item(name)?
                && let Ok(property) = property.cast::<PyDict>()
                && property.contains("default")?
            {
                property.del_item("default")?;
            }
            continue;
        };
        if let Some(property) = properties.get_item(name)?
            && let Ok(property) = property.cast::<PyDict>()
        {
            let json = crate::types::pydantic::json_from_py(value.bind(py))
                .and_then(|json| crate::types::pydantic::json_to_py(py, &json));
            if let Ok(json) = json {
                property.set_item("default", json)?;
            }
        }
    }
    Ok(schema)
}

// ---- the names taken from Pydantic -----------------------------------------

/// `pydantic.BaseModel.__dict__[name]`: the function (or classmethod) the
/// native class holds under the same name.
pub(crate) fn borrowed(py: Python<'_>, name: &str) -> PyResult<Py<PyAny>> {
    Ok(py
        .import("pydantic")?
        .getattr("BaseModel")?
        .getattr("__dict__")?
        .get_item(name)?
        .unbind())
}

const API_SOURCE: &str = include_str!("model/pydantic_api.py");

static API_MODULE: pyo3::sync::PyOnceLock<Py<PyModule>> = pyo3::sync::PyOnceLock::new();

/// `model/pydantic_api.py`, made once.
pub(crate) fn api_module(py: Python<'_>) -> PyResult<Bound<'_, PyModule>> {
    let module = API_MODULE.get_or_try_init(py, || -> PyResult<_> {
        let source = CString::new(API_SOURCE)
            .map_err(|error| pyo3::exceptions::PyValueError::new_err(error.to_string()))?;
        let module = PyModule::from_code(
            py,
            &source,
            c"<protocore._rs: model pydantic api>",
            c"protocore._rs_model_pydantic_api",
        )?;
        module.delattr("__file__")?;
        module.call_method1(
            "install",
            (
                py.get_type::<crate::surface::unbuilt::UnbuiltError>(),
                wrap_pyfunction!(computed_returns, &module)?,
                wrap_pyfunction!(refuse_strings, &module)?,
            ),
        )?;
        Ok(module.unbind())
    })?;
    Ok(module.bind(py).clone())
}

/// The models of the pin whose class declares private attributes: Pydantic
/// gives each `init_private_attributes` as its `model_post_init`.
const WITH_PRIVATE_ATTRIBUTES: &[&str] = &["AttemptLedger"];

/// `model_post_init` of `model`: Pydantic's own (it does nothing), or for a
/// model with private attributes the initialiser Pydantic puts there, which
/// finds them initialised already (`model/pydantic_api.py`).
pub(crate) fn post_init(py: Python<'_>, model: &str) -> PyResult<Py<PyAny>> {
    if WITH_PRIVATE_ATTRIBUTES.contains(&model) {
        return written(py, "init_private_attributes");
    }
    borrowed(py, "model_post_init")
}

/// A name of `model/pydantic_api.py`, for the class to hold.
pub(crate) fn written(py: Python<'_>, name: &str) -> PyResult<Py<PyAny>> {
    Ok(api_module(py)?.getattr(name)?.unbind())
}

/// `model_computed_fields` of the native models: one descriptor for all of
/// them (an object per class would be kept by the collector for every model).
pub(crate) fn computed_fields_attribute(py: Python<'_>) -> PyResult<Py<PyAny>> {
    Ok(api_module(py)?
        .call_method0("made_model_computed_fields")?
        .unbind())
}

/// `model_validate_strings` of the native models, one classmethod for all.
pub(crate) fn validate_strings_method(py: Python<'_>) -> PyResult<Py<PyAny>> {
    Ok(api_module(py)?
        .call_method0("made_validate_strings_method")?
        .unbind())
}

/// The reference's error for `cls.model_validate_strings(given)`, which the native reading
/// refused with `refused` (`model/refusal.py`, loaded here, on the first refusal).
#[pyfunction]
fn refuse_strings<'py>(
    cls: &Bound<'py, PyAny>,
    given: &Bound<'py, PyAny>,
    refused: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    crate::types::model::refusal_module(cls.py())?
        .call_method1("refuse_strings", (cls, given, refused))
}

/// The return type of each computed field of `model`.
#[pyfunction]
fn computed_returns<'py>(py: Python<'py>, model: &str) -> PyResult<Bound<'py, PyDict>> {
    let out = PyDict::new(py);
    for name in crate::types::model_meta::computed_fields(model) {
        out.set_item(
            *name,
            crate::types::model_meta::computed_return(py, model, name)?,
        )?;
    }
    Ok(out)
}
