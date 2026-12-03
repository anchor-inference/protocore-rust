// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `LoopConstants` as a Python object.
//!
//! The class is the model base of the types area (`frozen_py_model!`) over
//! the crate's snapshot, held as `Arc<LoopConstants>`: a copy of the Python
//! object, a `model_copy` and the turn share one value rather than cloning 264
//! fields. What the class declares (`model_fields`, `model_json_schema`)
//! comes from the model catalog read off the pin; what an instance holds is
//! the crate's value; the checks are the crate's `validate()` - each field's
//! constraints, then the relationships between fields.

use std::ffi::CString;
use std::sync::Arc;

use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyDict, PyModule, PyType};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

use protocore::contracts::runtime_constants::{
    DECLARED_CONSTRAINTS, DECLARED_EXTRAS, FIELD_NAMES, LoopConstants, long_run_loop_guard,
};

use crate::frozen_py_model;
use crate::types::model::Given;
use crate::types::pydantic::{json_from_py, json_to_py};

/// The snapshot a Python `LoopConstants` holds: shared, never copied.
///
/// A `model_copy` with an update holds the snapshot it was copied from and
/// the update, whose types it has checked, and writes the update over the
/// snapshot the first time the Rust value is asked for: a copy that is only
/// read from Python never builds a snapshot of its own.
#[derive(Clone, Debug)]
pub struct LoopConstantsValue {
    base: Arc<LoopConstants>,
    update: Option<Arc<Map<String, Value>>>,
    written: std::sync::OnceLock<Arc<LoopConstants>>,
}

impl LoopConstantsValue {
    pub fn new(snapshot: Arc<LoopConstants>) -> Self {
        Self {
            base: snapshot,
            update: None,
            written: std::sync::OnceLock::new(),
        }
    }

    /// `base` with `update` over it; the update's types were checked
    /// (`LoopConstants::check_update`).
    fn updated(base: Arc<LoopConstants>, update: Map<String, Value>) -> Self {
        Self {
            base,
            update: Some(Arc::new(update)),
            written: std::sync::OnceLock::new(),
        }
    }

    /// The snapshot.
    pub fn snapshot(&self) -> &Arc<LoopConstants> {
        let Some(update) = &self.update else {
            return &self.base;
        };
        if self.written.get().is_none() {
            // The types were checked when the update was taken, so the
            // write cannot fail; were it to, the snapshot stays as it was.
            // Two threads writing at once write the same snapshot.
            let written = match self.base.with_update((**update).clone()) {
                Ok(written) => Arc::new(written),
                Err(_) => self.base.clone(),
            };
            let _ = self.written.set(written);
        }
        self.written.get().unwrap_or(&self.base)
    }
}

impl PartialEq for LoopConstantsValue {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(self.snapshot(), other.snapshot()) || self.snapshot() == other.snapshot()
    }
}

impl Serialize for LoopConstantsValue {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.snapshot().serialize(serializer)
    }
}

/// Reading a document is the types only (lax coercion, unknown names
/// refused): the constructor runs the checks after it, `model_copy` does not.
impl<'de> Deserialize<'de> for LoopConstantsValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let document = Map::<String, Value>::deserialize(deserializer)?;
        LoopConstants::read_document(document)
            .map(|value| Self::new(Arc::new(value)))
            .map_err(serde::de::Error::custom)
    }
}

/// Read a document without serde's map in between (the `Deserialize` above
/// gives the same answer).
fn load(document: Value) -> Result<LoopConstantsValue, String> {
    match document {
        Value::Object(document) => LoopConstants::read_document(document)
            .map(|value| LoopConstantsValue::new(Arc::new(value)))
            .map_err(|error| error.to_string()),
        other => crate::types::pydantic::load_value(other),
    }
}

fn checks(value: &LoopConstantsValue) -> Result<(), String> {
    value
        .snapshot()
        .validate()
        .map_err(|error| error.to_string())
}

frozen_py_model!(
    PyLoopConstants,
    "LoopConstants",
    "protocore.contracts.runtime_constants",
    LoopConstantsValue,
    interned = [],
    host = [],
    validate = checks,
    hooks = LoopConstantsHooks,
    load = load,
);

// ---- Pydantic's model: refused inputs and Python subclasses ------------------

/// The Python half of the class (`runtime_constants/subclass.py`): Pydantic's
/// model of `LoopConstants` and of each Python subclass.
const SUBCLASS_SOURCE: &str = include_str!("runtime_constants/subclass.py");

static SUBCLASS_MODULE: PyOnceLock<Py<PyModule>> = PyOnceLock::new();

fn subclass_module(py: Python<'_>) -> PyResult<Bound<'_, PyModule>> {
    let module = SUBCLASS_MODULE.get_or_try_init(py, || -> PyResult<Py<PyModule>> {
        let source = CString::new(SUBCLASS_SOURCE)
            .map_err(|error| pyo3::exceptions::PyValueError::new_err(error.to_string()))?;
        let module = PyModule::from_code(
            py,
            &source,
            c"<protocore._rs: LoopConstants model>",
            c"protocore.contracts._loop_constants_model",
        )?;
        // Nothing on disk holds it: like a module built into the extension,
        // it has no `__file__` (the name above is for tracebacks).
        module.delattr("__file__")?;
        module.call_method1(
            "install",
            (
                py.get_type::<PyLoopConstants>(),
                wrap_pyfunction!(relationship_error, py)?,
                wrap_pyfunction!(from_values, py)?,
                wrap_pyfunction!(rebuilds, py)?,
            ),
        )?;
        Ok(module.unbind())
    })?;
    Ok(module.bind(py).clone())
}

/// `model_rebuild` of a Python subclass of `LoopConstants`: its Pydantic
/// model is rebuilt, so a default its `model_fields` state now is the one the
/// subclass's constructors fill in, as Pydantic's rebuild of the class makes
/// it. Nothing for `LoopConstants` itself (`model_api::rebuild` reads its own
/// fields) and for a class that is not a subclass of it.
pub(crate) fn rebuild_subclass(
    cls: &Bound<'_, PyType>,
    force: bool,
    raise_errors: bool,
    types_namespace: Option<&Bound<'_, PyAny>>,
) -> PyResult<()> {
    let py = cls.py();
    if cls.is(py.get_type::<PyLoopConstants>())
        || !cls.is_subclass(&py.get_type::<PyLoopConstants>())?
    {
        return Ok(());
    }
    subclass_module(py)?.call_method1("rebuild", (cls, force, raise_errors, types_namespace))?;
    Ok(())
}

thread_local! {
    /// The value the next `LoopConstants.__new__` on this thread builds:
    /// `from_values` sets it to make an instance of a subclass.
    static PREPARED: std::cell::RefCell<Option<PyLoopConstants>> =
        const { std::cell::RefCell::new(None) };
}

/// `LoopConstants`' own answers beyond the model base.
struct LoopConstantsHooks;

impl crate::types::model::ModelHooks<PyLoopConstants> for LoopConstantsHooks {
    fn prepared() -> Option<PyLoopConstants> {
        PREPARED.with(|slot| slot.borrow_mut().take())
    }

    /// Pydantic's own model validates what the crate refused or cannot hold:
    /// the error is Pydantic's, and a value it accepts is accepted.
    fn refused(
        py: Python<'_>,
        input: crate::types::model::ModelInput<'_, '_>,
        err: PyErr,
    ) -> PyResult<Py<PyLoopConstants>> {
        let _ = err;
        let module = subclass_module(py)?;
        let native = py.get_type::<PyLoopConstants>();
        let made = match input {
            crate::types::model::ModelInput::Python(data) => {
                let data = match data {
                    Some(data) => data.clone(),
                    None => PyDict::new(py).into_any(),
                };
                module.call_method1("refused", (native, data, false))?
            }
            crate::types::model::ModelInput::Json(text) => {
                module.call_method1("refused", (native, text, true))?
            }
        };
        Ok(made.cast_into::<PyLoopConstants>()?.unbind())
    }

    /// A mapping of plain values read field by field, without a document
    /// map over it, the record of what it supplied kept as its names. An
    /// input the snapshot refuses or cannot hold is the shared reading's,
    /// which reports it as Pydantic does.
    fn build(py: Python<'_>, kwargs: &Bound<'_, PyDict>) -> Option<PyResult<PyLoopConstants>> {
        let keys = field_keys(py);
        let mut entries = Vec::with_capacity(kwargs.len());
        let mut names = Vec::with_capacity(kwargs.len());
        let mut next = 0;
        for (key, value) in kwargs.iter() {
            let key = key.cast_into::<pyo3::types::PyString>().ok()?;
            // A mapping in declaration order finds each name where the last
            // one left off; a name the class does not declare is refused by
            // the shared reading.
            let index = match keys.get(next) {
                Some(expected)
                    if expected.as_ptr() == key.as_ptr()
                        || expected.bind(py).to_str().ok()? == key.to_str().ok()? =>
                {
                    next
                }
                _ => {
                    let name = key.to_str().ok()?;
                    FIELD_NAMES.iter().position(|field| *field == name)?
                }
            };
            next = index + 1;
            let name = std::borrow::Cow::Borrowed(FIELD_NAMES[index]);
            entries.push((name.clone(), plain_value(&value)?));
            names.push(name);
        }
        let snapshot = LoopConstants::read_entries(entries).ok()?;
        snapshot.validate().ok()?;
        Some(Ok(PyLoopConstants {
            inner: Arc::new(LoopConstantsValue::new(Arc::new(snapshot))),
            given: crate::types::pydantic::GivenFields::flat(names),
            host: crate::types::model::HostFields::default(),
            pristine: false,
            assigned: Default::default(),
            private: Default::default(),
        }))
    }

    /// The snapshot with the update written over it, read field by field
    /// rather than through a document of every field; anything it cannot
    /// take as it stands (a value no field type reads, a number the snapshot
    /// cannot hold) goes the shared way.
    fn copy_with(
        this: &PyLoopConstants,
        update: &Bound<'_, PyDict>,
    ) -> Option<PyResult<PyLoopConstants>> {
        if !this.host.names().is_empty() {
            return None;
        }
        let mut document = Map::new();
        for (key, value) in update.iter() {
            let name = key.extract::<String>().ok()?;
            if unrepresentable(&value).unwrap_or(true) {
                return None;
            }
            document.insert(name, json_from_py(&value).ok()?);
        }
        LoopConstants::check_update(&document).ok()?;
        let updated = LoopConstantsValue::updated(this.inner.snapshot().clone(), document);
        Some(Ok(PyLoopConstants {
            inner: Arc::new(updated),
            given: this.given.clone(),
            host: this.host.clone(),
            pristine: false,
            assigned: Default::default(),
            private: Default::default(),
        }))
    }

    /// A field the snapshot cannot hold (an integer past 64 bits, a
    /// non-finite float) is written by Pydantic's model, which writes it as
    /// the reference does.
    fn dump_json(
        obj: &Bound<'_, PyAny>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> Option<PyResult<String>> {
        let native = obj.cast::<PyLoopConstants>().ok()?;
        let py = obj.py();
        let this = native.get();
        let held = this.host.names().into_iter().any(|name| {
            this.host
                .get(py, &name)
                .is_some_and(|value| unrepresentable(&value).unwrap_or(false))
        });
        if !held {
            return None;
        }
        Some(subclass_module(py).and_then(|module| {
            module
                .getattr("dump_json")?
                .call((obj,), kwargs)?
                .extract::<String>()
        }))
    }

    fn init_subclass(
        cls: &Bound<'_, PyType>,
        _model: &str,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<()> {
        let module = subclass_module(cls.py())?;
        module.call_method("init_subclass", (cls,), kwargs)?;
        Ok(())
    }
}

/// The crate's snapshot of validated `values` (a field per name), with the
/// fields it cannot hold - an integer past 64 bits, a non-finite float, a
/// value a `model_construct` or `model_copy` wrote unvalidated - kept as the
/// Python objects they are. An integer past 64 bits stands in the snapshot at
/// the nearest bound, so an ordering between fields still holds there.
fn snapshot_of_values<'py>(
    values: &Bound<'py, PyDict>,
) -> PyResult<(Arc<LoopConstants>, Given<'py>)> {
    let py = values.py();
    // The declared fields' objects, by identity: the snapshot depends on
    // nothing else, so the same objects make the same snapshot.
    let held = held_values(values)?;
    if let Some((snapshot, diverged)) = LAST_SNAPSHOT.with(|slot| {
        let slot = slot.borrow();
        let last = slot.as_ref()?;
        let same = last.held.len() == held.len()
            && last.held.iter().zip(&held).all(|(a, b)| match (a, b) {
                (Some(a), Some(b)) => a.as_ptr() == b.as_ptr(),
                (None, None) => true,
                _ => false,
            });
        same.then(|| {
            let diverged: Given<'py> = last
                .diverged
                .iter()
                .map(|(name, value)| (name.clone(), value.bind(py).clone()))
                .collect();
            (last.snapshot.clone(), diverged)
        })
    }) {
        return Ok((snapshot, diverged));
    }
    let (snapshot, diverged) = read_snapshot(&held)?;
    let snapshot = Arc::new(snapshot);
    LAST_SNAPSHOT.with(|slot| {
        *slot.borrow_mut() = Some(LastSnapshot {
            held: held
                .iter()
                .map(|v| v.as_ref().map(|v| v.clone().unbind()))
                .collect(),
            snapshot: snapshot.clone(),
            diverged: diverged
                .iter()
                .map(|(name, value)| (name.clone(), value.clone().unbind()))
                .collect(),
        });
    });
    Ok((snapshot, diverged))
}

/// The declared fields' values in `values`, in `FIELD_NAMES` order, looked
/// up by their interned names.
fn held_values<'py>(values: &Bound<'py, PyDict>) -> PyResult<Vec<Option<Bound<'py, PyAny>>>> {
    let py = values.py();
    field_keys(py)
        .iter()
        .map(|key| values.get_item(key.bind(py)))
        .collect()
}

/// The declared field names as interned Python strings, in `FIELD_NAMES`
/// order: a lookup by one of them reuses its cached hash, where a name made
/// afresh for every lookup is allocated and hashed each time.
fn field_keys(py: Python<'_>) -> &'static [Py<pyo3::types::PyString>] {
    static KEYS: PyOnceLock<Vec<Py<pyo3::types::PyString>>> = PyOnceLock::new();
    KEYS.get_or_init(py, || {
        FIELD_NAMES
            .iter()
            .map(|name| pyo3::types::PyString::intern(py, name).unbind())
            .collect()
    })
}

/// The snapshot `snapshot_of_values` made last on this thread, with the
/// objects it was made of. A subclass's validation reads its values twice -
/// the relationship check, then the instance - and the second read takes the
/// first one's snapshot when it is handed the same objects.
struct LastSnapshot {
    held: Vec<Option<Py<PyAny>>>,
    snapshot: Arc<LoopConstants>,
    diverged: Vec<(String, Py<PyAny>)>,
}

thread_local! {
    static LAST_SNAPSHOT: std::cell::RefCell<Option<LastSnapshot>> =
        const { std::cell::RefCell::new(None) };
}

/// The snapshot of the declared fields' values (`held`, in `FIELD_NAMES`
/// order), and the fields it cannot hold.
fn read_snapshot<'py>(held: &[Option<Bound<'py, PyAny>>]) -> PyResult<(LoopConstants, Given<'py>)> {
    // Every value one the snapshot holds as it is (the commonest case, a
    // mapping Pydantic validated): read field by field, nothing set aside.
    let plain: Option<Vec<(std::borrow::Cow<'static, str>, Value)>> = FIELD_NAMES
        .iter()
        .zip(held)
        .filter_map(|(name, value)| value.as_ref().map(|value| (name, value)))
        .map(|(name, value)| Some((std::borrow::Cow::Borrowed(*name), plain_value(value)?)))
        .collect();
    if let Some(entries) = plain
        && let Ok(snapshot) = LoopConstants::read_entries(entries)
    {
        return Ok((snapshot, Vec::new()));
    }
    let mut set_aside: Vec<usize> = Vec::new();
    for _ in 0..=FIELD_NAMES.len() {
        let mut diverged: Given<'py> = Vec::new();
        let mut document = Map::new();
        for (name, value) in FIELD_NAMES.iter().zip(held) {
            let Some(value) = value else {
                continue;
            };
            if set_aside.iter().any(|index| FIELD_NAMES[*index] == *name) {
                continue;
            }
            let is_int = value.is_instance_of::<pyo3::types::PyInt>()
                && !value.is_instance_of::<pyo3::types::PyBool>();
            if is_int && value.extract::<i64>().is_err() {
                let saturated = if value.lt(0)? { i64::MIN } else { i64::MAX };
                document.insert(name.to_string(), Value::from(saturated));
                diverged.push((name.to_string(), value.clone()));
                continue;
            }
            if value.is_instance_of::<pyo3::types::PyFloat>()
                && !value.extract::<f64>()?.is_finite()
            {
                // An infinity stands in the document as the largest float, so
                // the relationships between fields judge it as the reference
                // does; the field itself is held as given.
                if value.extract::<f64>()? == f64::INFINITY {
                    document.insert(name.to_string(), Value::from(f64::MAX));
                }
                diverged.push((name.to_string(), value.clone()));
                continue;
            }
            match json_from_py(value) {
                Ok(json) => {
                    document.insert(name.to_string(), json);
                }
                Err(_) => diverged.push((name.to_string(), value.clone())),
            }
        }
        // A field set aside after an earlier reading is held as given, after
        // the ones this pass held.
        for index in &set_aside {
            let name = FIELD_NAMES[*index];
            if let Some(value) = &held[*index]
                && !diverged.iter().any(|(held, _)| held == name)
            {
                diverged.push((name.to_string(), value.clone()));
            }
        }
        match LoopConstants::read_document(document) {
            Ok(snapshot) => return Ok((snapshot, diverged)),
            Err(errors) => {
                let mut moved = false;
                for error in &errors.0 {
                    let Some(field) = error.field.as_deref() else {
                        continue;
                    };
                    let name = field.split('.').next().unwrap_or(field);
                    let Some(index) = FIELD_NAMES.iter().position(|n| *n == name) else {
                        continue;
                    };
                    // Only a field the document held can be set aside.
                    if held[index].is_none() || set_aside.contains(&index) {
                        continue;
                    }
                    let in_document = FIELD_NAMES[index] == name
                        && held[index].as_ref().is_some_and(|value| {
                            !value.is_instance_of::<pyo3::types::PyFloat>()
                                || value.extract::<f64>().is_ok_and(f64::is_finite)
                        });
                    if !in_document {
                        continue;
                    }
                    set_aside.push(index);
                    moved = true;
                }
                if !moved {
                    return Err(pyo3::exceptions::PyTypeError::new_err(errors.to_string()));
                }
            }
        }
    }
    Err(pyo3::exceptions::PyTypeError::new_err(
        "LoopConstants: the values do not make a snapshot",
    ))
}

/// `value` as the document holds it, where it is what a field of the
/// snapshot holds as it is: a number the snapshot can hold, a bool, text,
/// nothing, or a list or tuple of text. Anything else is the shared reading's.
fn plain_value(value: &Bound<'_, PyAny>) -> Option<Value> {
    use pyo3::types::{PyBool, PyFloat, PyInt, PyList, PyString, PyTuple};
    if value.is_none() {
        return Some(Value::Null);
    }
    if value.is_exact_instance_of::<PyBool>() {
        return Some(Value::Bool(value.is_truthy().ok()?));
    }
    if value.is_exact_instance_of::<PyInt>() {
        return value.extract::<i64>().ok().map(Value::from);
    }
    if let Ok(number) = value.cast_exact::<PyFloat>() {
        return serde_json::Number::from_f64(number.value()).map(Value::Number);
    }
    if let Ok(text) = value.cast_exact::<PyString>() {
        return Some(Value::String(text.to_str().ok()?.to_string()));
    }
    let items: Vec<Bound<'_, PyAny>> = match (value.cast::<PyList>(), value.cast::<PyTuple>()) {
        (Ok(list), _) => list.iter().collect(),
        (_, Ok(tuple)) => tuple.iter().collect(),
        _ => return None,
    };
    items
        .iter()
        .map(|item| {
            item.cast_exact::<PyString>()
                .ok()
                .and_then(|text| Some(Value::String(text.to_str().ok()?.to_string())))
        })
        .collect::<Option<Vec<Value>>>()
        .map(Value::Array)
}

/// Whether `value` is a number the snapshot cannot hold: an integer past 64
/// bits or a non-finite float.
fn unrepresentable(value: &Bound<'_, PyAny>) -> PyResult<bool> {
    if value.is_instance_of::<pyo3::types::PyBool>() {
        return Ok(false);
    }
    if value.is_instance_of::<pyo3::types::PyInt>() {
        return Ok(value.extract::<i64>().is_err());
    }
    if value.is_instance_of::<pyo3::types::PyFloat>() {
        return Ok(!value.extract::<f64>()?.is_finite());
    }
    Ok(false)
}

/// The broken relationship between `values` (validated fields), as the
/// reference's `_validate_relationships` names it, or `None`.
#[pyfunction]
fn relationship_error(values: &Bound<'_, PyDict>) -> PyResult<Option<String>> {
    let (snapshot, _) = snapshot_of_values(values)?;
    // A snapshot never changes, so neither does its verdict: the last one is
    // kept with it (the same defaults validated again give the same snapshot).
    if let Some(verdict) = LAST_VERDICT.with(|slot| {
        let slot = slot.borrow();
        let (known, verdict) = slot.as_ref()?;
        Arc::ptr_eq(known, &snapshot).then(|| verdict.clone())
    }) {
        return Ok(verdict);
    }
    let verdict = snapshot
        .validate()
        .err()
        .and_then(|errors| errors.0.into_iter().find(|error| error.field.is_none()))
        .map(|error| error.message);
    LAST_VERDICT.with(|slot| *slot.borrow_mut() = Some((snapshot, verdict.clone())));
    Ok(verdict)
}

thread_local! {
    /// The snapshot `relationship_error` judged last on this thread, and its verdict.
    static LAST_VERDICT: std::cell::RefCell<Option<(Arc<LoopConstants>, Option<String>)>> =
        const { std::cell::RefCell::new(None) };
}

/// An instance of `cls` (`LoopConstants` or a Python subclass) holding
/// `values`, which Pydantic validated (or a `model_construct` / `model_copy`
/// wrote): the crate's snapshot of the declared fields, every value in the
/// instance dictionary, and `fields_set` as the record of what was supplied.
/// `model_rebuild(force=True)` calls so far (`model_api::rebuilds`): the
/// Pydantic model of the extension's class is made again when it moved.
#[pyfunction]
fn rebuilds() -> u64 {
    crate::types::model_api::rebuilds()
}

#[pyfunction]
fn from_values<'py>(
    cls: &Bound<'py, PyType>,
    values: &Bound<'py, PyDict>,
    fields_set: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = cls.py();
    let (snapshot, diverged) = snapshot_of_values(values)?;
    let supplied = PyDict::new(py);
    for name in fields_set.try_iter()? {
        let name = name?;
        if let Some(value) = values.get_item(&name)? {
            supplied.set_item(name, value)?;
        }
    }
    let value = PyLoopConstants {
        inner: std::sync::Arc::new(LoopConstantsValue::new(snapshot)),
        given: crate::types::pydantic::GivenFields::from_py(supplied.as_any())?,
        host: crate::types::model::HostFields::default().with(py, diverged),
        pristine: false,
        assigned: Default::default(),
        private: Default::default(),
    };
    PREPARED.with(|slot| *slot.borrow_mut() = Some(value));
    let made = py
        .get_type::<PyLoopConstants>()
        .getattr("__new__")
        .and_then(|new| new.call1((cls,)));
    PREPARED.with(|slot| slot.borrow_mut().take());
    let made = made?;
    // The mapping is the caller's to hand over (a fresh one, or a validated
    // model's own that nothing else reads): it becomes the dictionary.
    crate::types::model::replace_dict(&made, values)?;
    Ok(made)
}

crate::model_class_schema!(PyLoopConstants, "LoopConstants");
crate::model_class_text!(PyLoopConstants, "LoopConstants");

/// `LoopConstants.model_fields`: Pydantic's own `FieldInfo` of every field.
///
/// What a caller reflecting the class reads off a field is the reference's
/// `FieldInfo` surface - its `metadata` (the bound objects), its
/// `json_schema_extra`, `get_default()`, `is_required()` - so each field is a
/// real `pydantic.fields.FieldInfo` built from the annotation and description
/// the model catalog carries, the default an instance reads back, and the
/// constraints and extras the field declares (`DECLARED_CONSTRAINTS`,
/// `DECLARED_EXTRAS`, read off the pin with the rest of the crate's value).
/// They are built on first use - building one resolves annotations in the modules of
/// the package, which cannot be imported while the extension itself loads -
/// and once, so a field read twice is the same object.
#[pyclass(
    frozen,
    mapping,
    name = "_ModelFields",
    module = "protocore.contracts.runtime_constants"
)]
struct LoopFieldInfos {
    built: PyOnceLock<Py<PyDict>>,
}

impl LoopFieldInfos {
    fn fields<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let built = self.built.get_or_try_init(py, || build_field_infos(py))?;
        Ok(built.bind(py).clone())
    }
}

fn build_field_infos(py: Python<'_>) -> PyResult<Py<PyDict>> {
    let declared = crate::types::model_meta::declared_fields(py, "LoopConstants")?;
    let field = py.import("pydantic")?.getattr("Field")?;
    let field_info = py.import("pydantic.fields")?.getattr("FieldInfo")?;
    // The defaults as an instance reads them back: the crate's values,
    // which the catalog of the pin resolved (a default that names a
    // constant of another module included).
    let defaults = py.get_type::<PyLoopConstants>().call0()?;
    let out = PyDict::new(py);
    for (name, info) in declared.bind(py).iter() {
        let name: String = name.extract()?;
        let kwargs = PyDict::new(py);
        kwargs.set_item("default", defaults.getattr(name.as_str())?)?;
        let description = info.getattr("description")?;
        if !description.is_none() {
            kwargs.set_item("description", description)?;
        }
        if let Some((_, extra)) = DECLARED_EXTRAS.iter().find(|(field, _)| *field == name) {
            let extra: Value = serde_json::from_str(extra)
                .map_err(|error| pyo3::exceptions::PyValueError::new_err(error.to_string()))?;
            kwargs.set_item("json_schema_extra", json_to_py(py, &extra)?)?;
        }
        for (_, keyword, written) in DECLARED_CONSTRAINTS
            .iter()
            .filter(|(field, _, _)| *field == name)
        {
            // The value as written: `0.0` stays a float and `0` an int.
            let value: Value = serde_json::from_str(written)
                .map_err(|error| pyo3::exceptions::PyValueError::new_err(error.to_string()))?;
            kwargs.set_item(*keyword, json_to_py(py, &value)?)?;
        }
        let stated = field.call((), Some(&kwargs))?;
        let annotation = info.getattr("annotation")?;
        out.set_item(
            name,
            field_info.call_method1("from_annotated_attribute", (annotation, stated))?,
        )?;
    }
    Ok(out.unbind())
}

#[pymethods]
impl LoopFieldInfos {
    fn __getitem__<'py>(
        &self,
        py: Python<'py>,
        name: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.fields(py)?.as_any().get_item(name)
    }

    fn __contains__(&self, py: Python<'_>, name: &Bound<'_, PyAny>) -> PyResult<bool> {
        self.fields(py)?.contains(name)
    }

    fn __len__(&self, py: Python<'_>) -> PyResult<usize> {
        Ok(self.fields(py)?.len())
    }

    fn __iter__<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        Ok(self.fields(py)?.as_any().try_iter()?.into_any())
    }

    fn __eq__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<bool> {
        self.fields(py)?.as_any().eq(other)
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        Ok(self.fields(py)?.repr()?.to_string())
    }

    fn keys<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.fields(py)?.call_method0("keys")
    }

    fn values<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.fields(py)?.call_method0("values")
    }

    fn items<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.fields(py)?.call_method0("items")
    }

    #[pyo3(signature = (name, default=None))]
    fn get<'py>(
        &self,
        py: Python<'py>,
        name: &Bound<'py, PyAny>,
        default: Option<Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.fields(py)?.call_method1("get", (name, default))
    }

    fn copy<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.fields(py)?.call_method0("copy")
    }
}

#[pymethods]
impl PyLoopConstants {
    #[classattr]
    fn model_fields() -> LoopFieldInfos {
        LoopFieldInfos {
            built: PyOnceLock::new(),
        }
    }

    /// The class's configuration, as the reference states it.
    #[classattr]
    fn model_config(py: Python<'_>) -> PyResult<Py<PyDict>> {
        crate::types::model_meta::declared_config(py, "LoopConstants")
    }
}

#[pymethods]
impl PyLoopConstants {
    /// A field of another Pydantic model typed `LoopConstants` (or a
    /// subclass): validated by the class's `model_validate`, dumped by its
    /// `model_dump`.
    #[classmethod]
    fn __get_pydantic_core_schema__<'py>(
        cls: &Bound<'py, PyType>,
        source: &Bound<'py, PyAny>,
        handler: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let _ = (source, handler);
        subclass_module(cls.py())?.call_method1("core_schema", (cls,))
    }

    #[classmethod]
    fn __get_pydantic_json_schema__<'py>(
        cls: &Bound<'py, PyType>,
        core_schema: &Bound<'py, PyAny>,
        handler: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let _ = core_schema;
        subclass_module(cls.py())?.call_method1("json_schema", (cls, handler))
    }

    /// The serializer Pydantic uses for a value of the class it finds where
    /// nothing types it (`Any`): the instance's own dump.
    #[classattr]
    fn __pydantic_serializer__(py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(crate::types::model::field_schema_module(py)?
            .getattr("SERIALIZER")?
            .unbind())
    }

    /// Constants for runs of hundreds of turns: `LONG_RUN_LOOP_GUARD` over
    /// the defaults, `overrides` over both, validated as a constructor is.
    #[classmethod]
    #[pyo3(signature = (**overrides))]
    fn long_run(
        cls: &Bound<'_, PyType>,
        overrides: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = cls.py();
        let merged = long_run_guard(py)?;
        if let Some(overrides) = overrides {
            merged.update(overrides.as_mapping())?;
        }
        Ok(cls.call_method1("model_validate", (merged,))?.unbind())
    }
}

/// `LONG_RUN_LOOP_GUARD` as the reference binds it: a fresh `dict`.
pub(crate) fn long_run_guard(py: Python<'_>) -> PyResult<Bound<'_, PyDict>> {
    Ok(json_to_py(py, &Value::Object(long_run_loop_guard()))?
        .into_bound(py)
        .cast_into::<PyDict>()?)
}

/// The Python class `LoopConstants`.
pub(crate) fn loop_constants_class(py: Python<'_>) -> Bound<'_, PyType> {
    py.get_type::<PyLoopConstants>()
}

/// The snapshot `obj` stands for, shared.
///
/// A native `LoopConstants` (or a subclass) hands over its own value. Any
/// other object is read the way the reference's code reads it - field by
/// field, by attribute - into a snapshot without checks, a field it does not
/// carry taking its default: a host or a test may pass a stand-in that only
/// carries the fields the callee reads.
pub(crate) fn snapshot_of(obj: &Bound<'_, PyAny>) -> PyResult<Arc<LoopConstants>> {
    if let Ok(native) = obj.cast::<PyLoopConstants>() {
        let this = native.get();
        let py = obj.py();
        // A field Pydantic took and the snapshot cannot hold stands in it at
        // the nearest bound or the default; a turn reading it would compute
        // with another number than the reference, so it refuses instead.
        for name in this.host.names() {
            let Some(value) = this.host.get(py, &name) else {
                continue;
            };
            if !FIELD_NAMES.contains(&name.as_str()) {
                continue;
            }
            if unrepresentable(&value)? {
                return Err(pyo3::exceptions::PyOverflowError::new_err(format!(
                    "LoopConstants.{name}={} does not fit the native snapshot \
                     (a 64-bit integer, a finite float)",
                    value.repr()?
                )));
            }
        }
        return Ok(this.inner.snapshot().clone());
    }
    let mut document = Map::new();
    for name in FIELD_NAMES {
        if let Ok(value) = obj.getattr(name)
            && let Ok(json) = json_from_py(&value)
        {
            document.insert(name.to_string(), json);
        }
    }
    LoopConstants::read_document(document)
        .map(Arc::new)
        .map_err(|error| pyo3::exceptions::PyTypeError::new_err(error.to_string()))
}

/// `override_text(rc, name)`: the model-facing text constant `name` of `rc`,
/// its default when blank. `rc` is duck-typed: anything without the name
/// (`None` included) gets the default.
#[pyfunction]
fn override_text(rc: &Bound<'_, PyAny>, name: &str) -> PyResult<String> {
    let value = match rc.getattr(name) {
        Ok(value) => value,
        Err(error) if error.is_instance_of::<pyo3::exceptions::PyAttributeError>(rc.py()) => {
            rc.py().None().into_bound(rc.py())
        }
        Err(error) => return Err(error),
    };
    let own = value.extract::<String>().ok();
    if own.as_deref().is_none_or(|text| {
        text.chars()
            .all(protocore::runtime::text_analysis::pystr::is_space)
    }) && !protocore::contracts::runtime_constants::FIELD_NAMES.contains(&name)
    {
        return Err(pyo3::exceptions::PyKeyError::new_err(name.to_owned()));
    }
    Ok(protocore::contracts::runtime_constants::text_or_default(
        own.as_deref(),
        name,
    ))
}

pub(crate) fn register(rs: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = rs.py();
    let module = crate::surface::namespace::module(rs, "protocore.contracts.runtime_constants")?;
    crate::bind::leaves::add_function(
        &module,
        "protocore.contracts.runtime_constants",
        wrap_pyfunction!(override_text, &module)?,
    )?;
    module.add("LoopConstants", py.get_type::<PyLoopConstants>())?;
    module.add("LONG_RUN_LOOP_GUARD", long_run_guard(py)?)?;
    py.import("collections.abc")?
        .getattr("Mapping")?
        .call_method1("register", (py.get_type::<LoopFieldInfos>(),))?;
    Ok(())
}
