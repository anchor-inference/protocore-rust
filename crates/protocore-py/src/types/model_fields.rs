// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The fields of a model instance as Python objects, in one pass.
//!
//! A model's first field read writes every declared field into the instance
//! dictionary (`model.rs`). Doing that through a JSON document - serialise the
//! Rust value into a `serde_json::Value`, convert the document into Python,
//! look each field up by a fresh key string, read it again as its declaration
//! says and intern its name - cost about a third of a microsecond per field,
//! which a model with hundreds of fields (`LoopConstants`) pays on every
//! instance. Here the Rust value is serialised straight into the Python
//! objects of its fields: a serde serializer takes each field of the
//! top-level struct (or map) as the value serialises it, and every per-model
//! fact the read needs - the interned key, the field's position in the
//! catalog, whether its annotation is a plain scalar - is computed once per
//! model ([`Layout`]).
//!
//! What a field reads back is unchanged: the JSON form read back, so a float
//! JSON cannot hold is `None`; a field whose annotation is not a plain scalar
//! is read again as its declaration says (`model_meta::as_declared_value`).

use std::cell::RefCell;
use std::collections::HashMap;

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFloat, PyList, PyString};
use serde::Serialize;
use serde::ser::{self, Impossible};

use crate::types::model::HostFields;

/// What reading the fields of one model needs, computed once.
pub(crate) struct Layout {
    pub names: Vec<&'static str>,
    /// Each name interned, the key the instance dictionary holds it under.
    pub keys: Vec<Py<PyString>>,
    annotations: Vec<&'static str>,
    module: &'static str,
    /// The annotation holds what JSON reads back as it is.
    scalar: Vec<bool>,
    /// The annotation is a mapping or a sequence: what a first read of the
    /// field makes is an object a caller can change in place, and the rest of
    /// the model's fields are not read with it.
    container: Vec<bool>,
    /// The annotation names a model: what a read makes of the field holds
    /// models that keep a record of their own, which is the record of the
    /// model they are read from, under the field.
    nested: Vec<bool>,
    position: HashMap<&'static str, usize>,
    /// The object each field holds on an instance built from no input, where
    /// that is a number or text: a value equal to it reads back as that same
    /// object instead of a new one.
    defaults: std::sync::OnceLock<Vec<Option<Py<PyAny>>>>,
}

impl Layout {
    /// Whether the model declares a field `name`.
    pub(crate) fn declares(&self, name: &str) -> bool {
        self.position.contains_key(name)
    }

    /// Whether the model declares `name` as a mapping or a sequence.
    pub(crate) fn is_container(&self, name: &str) -> bool {
        self.position
            .get(name)
            .is_some_and(|index| self.container[*index])
    }

    /// The position of `name`, looked for at `hint` first: a value
    /// serialises its fields in the order the catalog declares them, mostly.
    fn find(&self, name: &str, hint: usize) -> Option<usize> {
        if self.names.get(hint).is_some_and(|known| *known == name) {
            return Some(hint);
        }
        self.position.get(name).copied()
    }
}

const SCALARS: &[&str] = &[
    "int",
    "float",
    "bool",
    "str",
    "int | None",
    "float | None",
    "bool | None",
    "str | None",
];

/// The heads of the annotations of a mapping or a sequence field.
const CONTAINERS: &[&str] = &["dict[", "list[", "tuple[", "Sequence["];

type Pairs = Vec<(&'static str, Py<PyAny>)>;

/// What answers a field before the declared reading (an interned member).
pub(crate) type Special<'a> = dyn Fn(&str, &Bound<'_, PyAny>) -> Option<PyResult<Py<PyAny>>> + 'a;

thread_local! {
    /// The layouts built on this thread (each built once per thread and
    /// never dropped: a handful of small tables).
    static LAYOUTS: RefCell<HashMap<String, &'static Layout>> = RefCell::new(HashMap::new());
    /// The fields of an instance built from no input, per model: `None`
    /// where they cannot be shared.
    static PRISTINE: RefCell<HashMap<String, Option<Pairs>>> = RefCell::new(HashMap::new());
}

/// The layout of `model`, built on first use. A model the catalog does not
/// declare has no fields.
pub(crate) fn layout(py: Python<'_>, model: &str) -> &'static Layout {
    if let Some(known) = LAYOUTS.with(|all| all.borrow().get(model).copied()) {
        return known;
    }
    let declared = crate::types::model_meta::declared(model);
    let module = declared.first().map(|(_, _, m)| *m).unwrap_or("");
    let built: &'static Layout = Box::leak(Box::new(Layout {
        names: declared.iter().map(|(n, _, _)| *n).collect(),
        keys: declared
            .iter()
            .map(|(n, _, _)| PyString::intern(py, n).unbind())
            .collect(),
        annotations: declared.iter().map(|(_, a, _)| *a).collect(),
        module,
        scalar: declared
            .iter()
            .map(|(_, a, _)| SCALARS.contains(a))
            .collect(),
        container: declared
            .iter()
            .map(|(_, a, _)| CONTAINERS.iter().any(|head| a.starts_with(head)))
            .collect(),
        nested: declared
            .iter()
            .map(|(_, a, _)| crate::types::model_meta::holds_model_annotation(py, a))
            .collect(),
        position: declared
            .iter()
            .enumerate()
            .map(|(i, (n, _, _))| (*n, i))
            .collect(),
        defaults: std::sync::OnceLock::new(),
    }));
    LAYOUTS.with(|all| all.borrow_mut().insert(model.to_string(), built));
    built
}

/// Every declared field of `model` held by `inner` or `host`, in the
/// catalog's order, as a Python reader gets it. `special` answers a field
/// first (an interned enumeration member).
pub(crate) fn field_values<T: Serialize>(
    py: Python<'_>,
    model: &str,
    inner: &T,
    host: &HostFields,
    special: &Special<'_>,
) -> PyResult<Pairs> {
    let layout = layout(py, model);
    let only = ONLY.with(|only| only.borrow().clone());
    let mut read: Vec<Option<Py<PyAny>>> = (0..layout.names.len()).map(|_| None).collect();
    let mut sink = Sink {
        py,
        layout,
        read: &mut read,
        next: 0,
        only: only.clone(),
        held: host.names(),
        failure: None,
    };
    match inner.serialize(&mut sink) {
        Ok(()) => {}
        Err(Refusal::Failed) => {
            return Err(sink.failure.take().unwrap_or_else(|| {
                pyo3::exceptions::PyValueError::new_err("serialisation failed")
            }));
        }
        Err(Refusal::Shape) => {
            // Not a struct or a map of named fields: read the whole value.
            read.iter_mut().for_each(|slot| *slot = None);
            let written = pythonize::pythonize(py, inner)
                .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))?;
            let written = crate::types::model_bigint::decode(py, written)?;
            if let Ok(object) = written.cast::<PyDict>() {
                for (index, name) in layout.names.iter().enumerate() {
                    if let Some(value) = object.get_item(*name)? {
                        read[index] = Some(as_json_reads(py, value)?.unbind());
                    }
                }
            }
        }
    }
    let mut out = Vec::with_capacity(layout.names.len());
    for (index, slot) in read.into_iter().enumerate() {
        let name = layout.names[index];
        if only.as_deref().is_some_and(|only| only != name) {
            continue;
        }
        if let Some(value) = host.get(py, name) {
            out.push((name, value.unbind()));
            continue;
        }
        let Some(raw) = slot else {
            // A field the value's serialisation leaves out (a default it
            // omits) reads as the field's default, as the reference holds it.
            if let Some(default) = omitted_default(py, model, name)? {
                out.push((name, default));
            }
            continue;
        };
        let raw = raw.into_bound(py);
        if let Some(answer) = special(name, &raw) {
            out.push((name, answer?));
            continue;
        }
        if layout.scalar[index] {
            out.push((name, raw.unbind()));
            continue;
        }
        let read = crate::types::model_meta::reading_fields(|| {
            crate::types::model_meta::as_declared_value(
                py,
                raw.unbind(),
                layout.annotations[index],
                layout.module,
            )
        })?;
        out.push((name, frozen_sequence(py, model, name, read)?));
    }
    Ok(out)
}

/// Give the models a read of the fields of `model` made (`values`) the record
/// of what their caller supplied that `given`, the record of the model they
/// are read from, holds under their field: `Message(content_blocks=[{"text":
/// "x"}]).content_blocks[0].model_fields_set` is `{"text"}`, as the reference
/// keeps it, and not the keys of the document the Rust value writes. Read
/// when a nested model's own record is asked for.
pub(crate) fn nest_records(
    py: Python<'_>,
    model: &str,
    values: &[(&'static str, Py<PyAny>)],
    given: &crate::types::pydantic::GivenFields,
    host: &HostFields,
) -> PyResult<()> {
    if !given.is_recorded() {
        return Ok(());
    }
    let layout = layout(py, model);
    let held = host.names();
    for (name, value) in values {
        // An object the caller handed over is the caller's, with its own record.
        if held.iter().any(|held| held == name) {
            continue;
        }
        let Some(index) = layout.position.get(name).copied() else {
            continue;
        };
        if !layout.nested[index] {
            continue;
        }
        // The object a model with no input holds for a default is shared by
        // its instances: no record of one of them is its.
        if layout
            .defaults
            .get()
            .and_then(|all| all[index].as_ref())
            .is_some_and(|default| default.bind(py).is(value.bind(py)))
        {
            continue;
        }
        let mut path = vec![crate::types::pydantic::Down::Key((*name).to_owned())];
        crate::types::pydantic::nest_under(value.bind(py), given, &mut path, 0)?;
    }
    Ok(())
}

/// The default of a declared field that is not required, made as Pydantic
/// makes it for a caller who leaves the field out.
fn omitted_default(py: Python<'_>, model: &str, name: &str) -> PyResult<Option<Py<PyAny>>> {
    let declared = crate::types::model_meta::declared_fields(py, model)?;
    let Some(info) = declared.bind(py).get_item(name)? else {
        return Ok(None);
    };
    if info.call_method0("is_required")?.is_truthy()? {
        return Ok(None);
    }
    let keywords = PyDict::new(py);
    keywords.set_item("call_default_factory", true)?;
    Ok(Some(
        info.call_method("get_default", (), Some(&keywords))?
            .unbind(),
    ))
}

fn frozen_sequence(
    py: Python<'_>,
    model: &str,
    field: &str,
    value: Py<PyAny>,
) -> PyResult<Py<PyAny>> {
    if !crate::types::model_meta::FROZEN_SEQUENCES.contains(&(model, field)) {
        return Ok(value);
    }
    match value.bind(py).cast::<PyList>() {
        Ok(items) => Ok(items.to_tuple().into_any().unbind()),
        Err(_) => Ok(value),
    }
}

thread_local! {
    static ONLY: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Run `read` (a `field_values` of some model) for the one field `name`.
pub(crate) fn only_field<T>(name: &str, read: impl FnOnce() -> PyResult<T>) -> PyResult<T> {
    let before = ONLY.with(|only| only.replace(Some(name.to_string())));
    let out = read();
    ONLY.with(|only| *only.borrow_mut() = before);
    out
}

/// Whether a field's value is held back from the instance dictionary until
/// the field is asked for: a container that takes changes in place, a model,
/// or a tuple holding one. Until it is handed out, nobody can have changed
/// it, and the model's dumps read the Rust value alone.
pub(crate) fn held_back(value: &Bound<'_, PyAny>) -> PyResult<bool> {
    crate::rt::depth::level(value.py(), c" while reading a field", || {
        use pyo3::types::{PyBool, PyByteArray, PyInt, PySet, PyTuple};
        if value.is_none()
            || value.is_exact_instance_of::<PyString>()
            || value.is_exact_instance_of::<PyInt>()
            || value.is_exact_instance_of::<PyBool>()
            || value.is_exact_instance_of::<PyFloat>()
        {
            return Ok(false);
        }
        if value.is_instance_of::<PyDict>()
            || value.is_instance_of::<PyList>()
            || value.is_instance_of::<PySet>()
            || value.is_instance_of::<PyByteArray>()
        {
            return Ok(true);
        }
        if let Ok(items) = value.cast::<PyTuple>() {
            for item in items.iter() {
                if held_back(&item)? {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        crate::types::model::is_model_type(&value.get_type())
    })
}

/// Write the values of `values` that are not held back into an instance
/// dictionary; hand back the one named `wanted`, if it is among them.
pub(crate) fn fill_unheld(
    dict: &Bound<'_, PyDict>,
    model: &str,
    values: Vec<(&'static str, Py<PyAny>)>,
    wanted: Option<&str>,
) -> PyResult<Option<Py<PyAny>>> {
    let py = dict.py();
    let mut found = None;
    let mut kept = Vec::with_capacity(values.len());
    for (name, value) in values {
        if Some(name) == wanted {
            found = Some(value.clone_ref(py));
            kept.push((name, value));
            continue;
        }
        if !held_back(value.bind(py))? {
            kept.push((name, value));
        }
    }
    fill(dict, model, kept)?;
    Ok(found)
}

/// Write `values` into an instance dictionary under the interned keys of
/// `model`.
pub(crate) fn fill(
    dict: &Bound<'_, PyDict>,
    model: &str,
    values: Vec<(&'static str, Py<PyAny>)>,
) -> PyResult<()> {
    let py = dict.py();
    let layout = layout(py, model);
    let mut next = 0;
    for (name, value) in values {
        match layout.find(name, next) {
            Some(index) => {
                next = index + 1;
                dict.set_item(layout.keys[index].bind(py), value)?
            }
            None => dict.set_item(PyString::intern(py, name), value)?,
        }
    }
    Ok(())
}

/// `value` as reading its JSON form back gives it: a non-finite float is
/// `null` there, at any depth.
pub(crate) fn as_json_reads<'py>(
    py: Python<'py>,
    value: Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    crate::rt::depth::level(py, c" while reading a field", || {
        if let Ok(number) = value.cast::<PyFloat>() {
            return Ok(match number.value().is_finite() {
                true => value,
                false => py.None().into_bound(py),
            });
        }
        if let Ok(items) = value.cast::<PyList>() {
            for index in 0..items.len() {
                let item = items.get_item(index)?;
                if item.is_instance_of::<PyFloat>()
                    || item.is_instance_of::<PyList>()
                    || item.is_instance_of::<PyDict>()
                {
                    let read = as_json_reads(py, item.clone())?;
                    if !read.is(&item) {
                        items.set_item(index, read)?;
                    }
                }
            }
            return Ok(value);
        }
        if let Ok(entries) = value.cast::<PyDict>() {
            let mut changed = Vec::new();
            for (key, item) in entries.iter() {
                if item.is_instance_of::<PyFloat>()
                    || item.is_instance_of::<PyList>()
                    || item.is_instance_of::<PyDict>()
                {
                    let read = as_json_reads(py, item.clone())?;
                    if !read.is(&item) {
                        changed.push((key, read));
                    }
                }
            }
            for (key, read) in changed {
                entries.set_item(key, read)?;
            }
        }
        Ok(value)
    })
}

/// The fields of an instance of `model` built from no input: every one its
/// default. Computed once per model by `compute` and handed out after when
/// every value is immutable (a number, text, `None`, an enumeration member,
/// a tuple or frozenset of those), so instances cannot share a container a
/// caller could change; otherwise computed for each instance.
pub(crate) fn pristine_values(
    py: Python<'_>,
    model: &str,
    compute: impl FnOnce() -> PyResult<Pairs>,
) -> PyResult<Pairs> {
    let known = PRISTINE.with(|all| {
        all.borrow().get(model).map(|kept| {
            kept.as_ref().map(|values| {
                values
                    .iter()
                    .map(|(name, value)| (*name, value.clone_ref(py)))
                    .collect::<Pairs>()
            })
        })
    });
    match known {
        Some(Some(values)) => return Ok(values),
        Some(None) => return compute(),
        None => {}
    }
    let values = compute()?;
    let layout = layout(py, model);
    let _ = layout.defaults.set(
        layout
            .names
            .iter()
            .map(|name| {
                values
                    .iter()
                    .find(|(field, _)| field == name)
                    .map(|(_, value)| value.bind(py))
                    .filter(|value| {
                        value.is_exact_instance_of::<pyo3::types::PyInt>()
                            || value.is_exact_instance_of::<PyFloat>()
                            || value.is_exact_instance_of::<PyString>()
                    })
                    .map(|value| value.clone().unbind())
            })
            .collect(),
    );
    let mut shareable = true;
    for (_, value) in &values {
        if !immutable(value.bind(py))? {
            shareable = false;
            break;
        }
    }
    let kept = shareable.then(|| {
        values
            .iter()
            .map(|(name, value)| (*name, value.clone_ref(py)))
            .collect()
    });
    PRISTINE.with(|all| all.borrow_mut().insert(model.to_string(), kept));
    Ok(values)
}

/// Whether nobody can change `value` in place.
fn immutable(value: &Bound<'_, PyAny>) -> PyResult<bool> {
    crate::rt::depth::level(value.py(), c" while reading a field", || {
        use pyo3::types::{PyBool, PyFrozenSet, PyInt, PyTuple};
        if value.is_none()
            || value.is_exact_instance_of::<PyBool>()
            || value.is_exact_instance_of::<PyInt>()
            || value.is_exact_instance_of::<PyFloat>()
            || value.is_exact_instance_of::<PyString>()
        {
            return Ok(true);
        }
        if let Ok(items) = value.cast_exact::<PyTuple>() {
            for item in items.iter() {
                if !immutable(&item)? {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        if let Ok(items) = value.cast_exact::<PyFrozenSet>() {
            for item in items.iter() {
                if !immutable(&item)? {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        // An enumeration member is a singleton of its class.
        let enum_type = value.py().import("enum")?.getattr("Enum")?;
        value.is_instance(&enum_type)
    })
}

// ---- the serializer ---------------------------------------------------------

/// Why the one-pass read stopped.
#[derive(Debug)]
enum Refusal {
    /// The value is not a struct or a map of named fields.
    Shape,
    /// Converting a field failed (the error is in the sink).
    Failed,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Refusal::Shape => "not a record",
            Refusal::Failed => "a field failed",
        })
    }
}

impl std::error::Error for Refusal {}

impl ser::Error for Refusal {
    fn custom<M: std::fmt::Display>(_msg: M) -> Self {
        Refusal::Shape
    }
}

struct Sink<'a, 'py> {
    py: Python<'py>,
    layout: &'static Layout,
    read: &'a mut Vec<Option<Py<PyAny>>>,
    /// Where the next field is expected.
    next: usize,
    /// The one field wanted, when only one is.
    only: Option<String>,
    /// The fields the model holds an object for: a reader gets that object,
    /// so what the value holds there is not read.
    held: Vec<String>,
    failure: Option<PyErr>,
}

impl Sink<'_, '_> {
    fn put<T: ?Sized + Serialize>(&mut self, name: &str, value: &T) -> Result<(), Refusal> {
        let Some(index) = self.layout.find(name, self.next) else {
            return Ok(());
        };
        self.next = index + 1;
        if self.only.as_deref().is_some_and(|only| only != name) {
            return Ok(());
        }
        if self.held.iter().any(|held| held == name) {
            return Ok(());
        }
        if let Some(Some(default)) = self.layout.defaults.get().map(|all| &all[index])
            && value
                .serialize(SameAs(default.bind(self.py)))
                .unwrap_or(false)
        {
            self.read[index] = Some(default.clone_ref(self.py));
            return Ok(());
        }
        let converted = pythonize::pythonize(self.py, value)
            .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))
            .and_then(|object| crate::types::model_bigint::decode(self.py, object))
            .and_then(|object| as_json_reads(self.py, object));
        match converted {
            Ok(object) => {
                self.read[index] = Some(object.unbind());
                Ok(())
            }
            Err(error) => {
                self.failure = Some(error);
                Err(Refusal::Failed)
            }
        }
    }
}

macro_rules! refuse {
    ($($name:ident($($arg:ty),*) -> $ok:ty;)*) => {
        $(fn $name(self, $(_: $arg),*) -> Result<$ok, Refusal> { Err(Refusal::Shape) })*
    };
}

impl<'s, 'a, 'py> ser::Serializer for &'s mut Sink<'a, 'py> {
    type Ok = ();
    type Error = Refusal;
    type SerializeSeq = Impossible<(), Refusal>;
    type SerializeTuple = Impossible<(), Refusal>;
    type SerializeTupleStruct = Impossible<(), Refusal>;
    type SerializeTupleVariant = Impossible<(), Refusal>;
    type SerializeMap = MapSink<'s, 'a, 'py>;
    type SerializeStruct = &'s mut Sink<'a, 'py>;
    type SerializeStructVariant = Impossible<(), Refusal>;

    refuse! {
        serialize_bool(bool) -> ();
        serialize_i8(i8) -> ();
        serialize_i16(i16) -> ();
        serialize_i32(i32) -> ();
        serialize_i64(i64) -> ();
        serialize_u8(u8) -> ();
        serialize_u16(u16) -> ();
        serialize_u32(u32) -> ();
        serialize_u64(u64) -> ();
        serialize_f32(f32) -> ();
        serialize_f64(f64) -> ();
        serialize_char(char) -> ();
        serialize_str(&str) -> ();
        serialize_bytes(&[u8]) -> ();
        serialize_none() -> ();
        serialize_unit() -> ();
        serialize_unit_struct(&'static str) -> ();
        serialize_unit_variant(&'static str, u32, &'static str) -> ();
        serialize_seq(Option<usize>) -> Self::SerializeSeq;
        serialize_tuple(usize) -> Self::SerializeTuple;
        serialize_tuple_struct(&'static str, usize) -> Self::SerializeTupleStruct;
        serialize_tuple_variant(&'static str, u32, &'static str, usize) -> Self::SerializeTupleVariant;
        serialize_struct_variant(&'static str, u32, &'static str, usize) -> Self::SerializeStructVariant;
    }

    fn serialize_some<T: ?Sized + Serialize>(self, _: &T) -> Result<(), Refusal> {
        Err(Refusal::Shape)
    }

    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        value: &T,
    ) -> Result<(), Refusal> {
        value.serialize(self)
    }

    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: &T,
    ) -> Result<(), Refusal> {
        Err(Refusal::Shape)
    }

    fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap, Refusal> {
        Ok(MapSink {
            sink: self,
            key: None,
        })
    }

    fn serialize_struct(self, _: &'static str, _: usize) -> Result<Self::SerializeStruct, Refusal> {
        Ok(self)
    }
}

impl ser::SerializeStruct for &mut Sink<'_, '_> {
    type Ok = ();
    type Error = Refusal;

    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), Refusal> {
        self.put(key, value)
    }

    fn end(self) -> Result<(), Refusal> {
        Ok(())
    }
}

struct MapSink<'s, 'a, 'py> {
    sink: &'s mut Sink<'a, 'py>,
    key: Option<String>,
}

impl ser::SerializeMap for MapSink<'_, '_, '_> {
    type Ok = ();
    type Error = Refusal;

    fn serialize_key<T: ?Sized + Serialize>(&mut self, key: &T) -> Result<(), Refusal> {
        self.key = Some(key.serialize(KeyText)?);
        Ok(())
    }

    fn serialize_value<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), Refusal> {
        let key = self.key.take().ok_or(Refusal::Shape)?;
        self.sink.put(&key, value)
    }

    fn end(self) -> Result<(), Refusal> {
        Ok(())
    }
}

/// A map key that is text; anything else is not a field name.
struct KeyText;

impl ser::Serializer for KeyText {
    type Ok = String;
    type Error = Refusal;
    type SerializeSeq = Impossible<String, Refusal>;
    type SerializeTuple = Impossible<String, Refusal>;
    type SerializeTupleStruct = Impossible<String, Refusal>;
    type SerializeTupleVariant = Impossible<String, Refusal>;
    type SerializeMap = Impossible<String, Refusal>;
    type SerializeStruct = Impossible<String, Refusal>;
    type SerializeStructVariant = Impossible<String, Refusal>;

    refuse! {
        serialize_bool(bool) -> String;
        serialize_i8(i8) -> String;
        serialize_i16(i16) -> String;
        serialize_i32(i32) -> String;
        serialize_i64(i64) -> String;
        serialize_u8(u8) -> String;
        serialize_u16(u16) -> String;
        serialize_u32(u32) -> String;
        serialize_u64(u64) -> String;
        serialize_f32(f32) -> String;
        serialize_f64(f64) -> String;
        serialize_char(char) -> String;
        serialize_bytes(&[u8]) -> String;
        serialize_none() -> String;
        serialize_unit() -> String;
        serialize_unit_struct(&'static str) -> String;
        serialize_seq(Option<usize>) -> Self::SerializeSeq;
        serialize_tuple(usize) -> Self::SerializeTuple;
        serialize_tuple_struct(&'static str, usize) -> Self::SerializeTupleStruct;
        serialize_tuple_variant(&'static str, u32, &'static str, usize) -> Self::SerializeTupleVariant;
        serialize_map(Option<usize>) -> Self::SerializeMap;
        serialize_struct(&'static str, usize) -> Self::SerializeStruct;
        serialize_struct_variant(&'static str, u32, &'static str, usize) -> Self::SerializeStructVariant;
    }

    fn serialize_str(self, value: &str) -> Result<String, Refusal> {
        Ok(value.to_string())
    }

    fn serialize_unit_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
    ) -> Result<String, Refusal> {
        Ok(variant.to_string())
    }

    fn serialize_some<T: ?Sized + Serialize>(self, _: &T) -> Result<String, Refusal> {
        Err(Refusal::Shape)
    }

    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        value: &T,
    ) -> Result<String, Refusal> {
        value.serialize(self)
    }

    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: &T,
    ) -> Result<String, Refusal> {
        Err(Refusal::Shape)
    }
}

/// Whether a serialised scalar is the Python object it is compared with:
/// the same type and value (a float the same bits, so `-0.0` is not `0.0`).
struct SameAs<'a, 'py>(&'a Bound<'py, PyAny>);

macro_rules! differs {
    ($($name:ident($($arg:ty),*) -> $ok:ty;)*) => {
        $(fn $name(self, $(_: $arg),*) -> Result<$ok, Refusal> { Ok(false) })*
    };
}

impl SameAs<'_, '_> {
    fn int(&self, value: i128) -> bool {
        self.0.is_exact_instance_of::<pyo3::types::PyInt>()
            && self.0.extract::<i128>().is_ok_and(|held| held == value)
    }
}

impl ser::Serializer for SameAs<'_, '_> {
    type Ok = bool;
    type Error = Refusal;
    type SerializeSeq = Impossible<bool, Refusal>;
    type SerializeTuple = Impossible<bool, Refusal>;
    type SerializeTupleStruct = Impossible<bool, Refusal>;
    type SerializeTupleVariant = Impossible<bool, Refusal>;
    type SerializeMap = Impossible<bool, Refusal>;
    type SerializeStruct = Impossible<bool, Refusal>;
    type SerializeStructVariant = Impossible<bool, Refusal>;

    differs! {
        serialize_bool(bool) -> bool;
        serialize_char(char) -> bool;
        serialize_bytes(&[u8]) -> bool;
        serialize_none() -> bool;
        serialize_unit() -> bool;
        serialize_unit_struct(&'static str) -> bool;
        serialize_unit_variant(&'static str, u32, &'static str) -> bool;
    }

    fn serialize_i8(self, v: i8) -> Result<bool, Refusal> {
        Ok(self.int(v.into()))
    }
    fn serialize_i16(self, v: i16) -> Result<bool, Refusal> {
        Ok(self.int(v.into()))
    }
    fn serialize_i32(self, v: i32) -> Result<bool, Refusal> {
        Ok(self.int(v.into()))
    }
    fn serialize_i64(self, v: i64) -> Result<bool, Refusal> {
        Ok(self.int(v.into()))
    }
    fn serialize_u8(self, v: u8) -> Result<bool, Refusal> {
        Ok(self.int(v.into()))
    }
    fn serialize_u16(self, v: u16) -> Result<bool, Refusal> {
        Ok(self.int(v.into()))
    }
    fn serialize_u32(self, v: u32) -> Result<bool, Refusal> {
        Ok(self.int(v.into()))
    }
    fn serialize_u64(self, v: u64) -> Result<bool, Refusal> {
        Ok(self.int(v.into()))
    }

    fn serialize_f32(self, v: f32) -> Result<bool, Refusal> {
        self.serialize_f64(v.into())
    }

    fn serialize_f64(self, v: f64) -> Result<bool, Refusal> {
        Ok(self
            .0
            .cast_exact::<PyFloat>()
            .is_ok_and(|held| held.value().to_bits() == v.to_bits()))
    }

    fn serialize_str(self, v: &str) -> Result<bool, Refusal> {
        Ok(self
            .0
            .cast_exact::<PyString>()
            .is_ok_and(|held| held.to_str().is_ok_and(|text| text == v)))
    }

    fn serialize_some<T: ?Sized + Serialize>(self, value: &T) -> Result<bool, Refusal> {
        value.serialize(self)
    }

    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        value: &T,
    ) -> Result<bool, Refusal> {
        value.serialize(self)
    }

    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: &T,
    ) -> Result<bool, Refusal> {
        Ok(false)
    }

    fn serialize_seq(self, _: Option<usize>) -> Result<Self::SerializeSeq, Refusal> {
        Err(Refusal::Shape)
    }
    fn serialize_tuple(self, _: usize) -> Result<Self::SerializeTuple, Refusal> {
        Err(Refusal::Shape)
    }
    fn serialize_tuple_struct(
        self,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleStruct, Refusal> {
        Err(Refusal::Shape)
    }
    fn serialize_tuple_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeTupleVariant, Refusal> {
        Err(Refusal::Shape)
    }
    fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap, Refusal> {
        Err(Refusal::Shape)
    }
    fn serialize_struct(self, _: &'static str, _: usize) -> Result<Self::SerializeStruct, Refusal> {
        Err(Refusal::Shape)
    }
    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: usize,
    ) -> Result<Self::SerializeStructVariant, Refusal> {
        Err(Refusal::Shape)
    }
}

/// The JSON form of the fields `names` of `inner`, without serialising the
/// rest of it; `None` where `inner` is not a struct or a map of named
/// fields.
pub(crate) fn picked_fields<T: Serialize>(
    inner: &T,
    names: &[&str],
) -> Option<Vec<(String, serde_json::Value)>> {
    let mut pick = Pick {
        names,
        found: Vec::new(),
        key: None,
    };
    match inner.serialize(&mut pick) {
        Ok(()) => Some(pick.found),
        Err(_) => None,
    }
}

struct Pick<'n> {
    names: &'n [&'n str],
    found: Vec<(String, serde_json::Value)>,
    key: Option<String>,
}

impl Pick<'_> {
    fn take<T: ?Sized + Serialize>(&mut self, name: &str, value: &T) -> Result<(), Refusal> {
        if self.names.contains(&name) {
            let json = serde_json::to_value(value).map_err(|_| Refusal::Failed)?;
            self.found.push((name.to_string(), json));
        }
        Ok(())
    }
}

impl<'s, 'n> ser::Serializer for &'s mut Pick<'n> {
    type Ok = ();
    type Error = Refusal;
    type SerializeSeq = Impossible<(), Refusal>;
    type SerializeTuple = Impossible<(), Refusal>;
    type SerializeTupleStruct = Impossible<(), Refusal>;
    type SerializeTupleVariant = Impossible<(), Refusal>;
    type SerializeMap = &'s mut Pick<'n>;
    type SerializeStruct = &'s mut Pick<'n>;
    type SerializeStructVariant = Impossible<(), Refusal>;

    refuse! {
        serialize_bool(bool) -> ();
        serialize_i8(i8) -> ();
        serialize_i16(i16) -> ();
        serialize_i32(i32) -> ();
        serialize_i64(i64) -> ();
        serialize_u8(u8) -> ();
        serialize_u16(u16) -> ();
        serialize_u32(u32) -> ();
        serialize_u64(u64) -> ();
        serialize_f32(f32) -> ();
        serialize_f64(f64) -> ();
        serialize_char(char) -> ();
        serialize_str(&str) -> ();
        serialize_bytes(&[u8]) -> ();
        serialize_none() -> ();
        serialize_unit() -> ();
        serialize_unit_struct(&'static str) -> ();
        serialize_unit_variant(&'static str, u32, &'static str) -> ();
        serialize_seq(Option<usize>) -> Self::SerializeSeq;
        serialize_tuple(usize) -> Self::SerializeTuple;
        serialize_tuple_struct(&'static str, usize) -> Self::SerializeTupleStruct;
        serialize_tuple_variant(&'static str, u32, &'static str, usize) -> Self::SerializeTupleVariant;
        serialize_struct_variant(&'static str, u32, &'static str, usize) -> Self::SerializeStructVariant;
    }

    fn serialize_some<T: ?Sized + Serialize>(self, _: &T) -> Result<(), Refusal> {
        Err(Refusal::Shape)
    }

    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        value: &T,
    ) -> Result<(), Refusal> {
        value.serialize(self)
    }

    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: &T,
    ) -> Result<(), Refusal> {
        Err(Refusal::Shape)
    }

    fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap, Refusal> {
        Ok(self)
    }

    fn serialize_struct(self, _: &'static str, _: usize) -> Result<Self::SerializeStruct, Refusal> {
        Ok(self)
    }
}

impl ser::SerializeStruct for &mut Pick<'_> {
    type Ok = ();
    type Error = Refusal;

    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), Refusal> {
        self.take(key, value)
    }

    fn end(self) -> Result<(), Refusal> {
        Ok(())
    }
}

impl ser::SerializeMap for &mut Pick<'_> {
    type Ok = ();
    type Error = Refusal;

    fn serialize_key<T: ?Sized + Serialize>(&mut self, key: &T) -> Result<(), Refusal> {
        self.key = Some(key.serialize(KeyText)?);
        Ok(())
    }

    fn serialize_value<T: ?Sized + Serialize>(&mut self, value: &T) -> Result<(), Refusal> {
        let key = self.key.take().ok_or(Refusal::Shape)?;
        self.take(&key, value)
    }

    fn end(self) -> Result<(), Refusal> {
        Ok(())
    }
}
