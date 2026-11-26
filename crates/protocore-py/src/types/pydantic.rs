// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::cell::Cell;
use std::collections::HashMap;

use pyo3::PyClass;
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFloat, PyList, PyModule, PyString, PyTuple};
use pythonize::pythonize;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use protocore::constants::MAX_DATA_NESTING_DEPTH;

pub fn pydantic_validation_error(py: Python<'_>, title: &str, message: &str) -> PyErr {
    let result = (|| -> PyResult<PyErr> {
        let pydantic = py.import("pydantic")?;
        let ve = pydantic.getattr("ValidationError")?;
        let line = PyDict::new(py);
        line.set_item("type", "value_error")?;
        line.set_item("loc", PyList::empty(py))?;
        line.set_item("input", py.None())?;
        let ctx = PyDict::new(py);
        ctx.set_item("error", message)?;
        line.set_item("ctx", ctx)?;
        let lines = PyList::new(py, [line])?;
        let exc = ve.call_method1("from_exception_data", (title, lines))?;
        Ok(PyErr::from_value(exc))
    })();
    result.unwrap_or_else(|_| PyValueError::new_err(message.to_string()))
}

/// One error the reference raises against a named field, so a caller catching
/// it reads the field it was raised about rather than the whole model.
pub fn pydantic_field_error(py: Python<'_>, title: &str, field: &str, message: &str) -> PyErr {
    let result = (|| -> PyResult<PyErr> {
        let pydantic = py.import("pydantic")?;
        let ve = pydantic.getattr("ValidationError")?;
        let line = PyDict::new(py);
        line.set_item("type", "value_error")?;
        line.set_item("loc", PyList::new(py, [field])?)?;
        line.set_item("input", py.None())?;
        let ctx = PyDict::new(py);
        ctx.set_item("error", message)?;
        line.set_item("ctx", ctx)?;
        let lines = PyList::new(py, [line])?;
        let exc = ve.call_method1("from_exception_data", (title, lines))?;
        Ok(PyErr::from_value(exc))
    })();
    result.unwrap_or_else(|_| PyValueError::new_err(message.to_string()))
}

/// Refuse a non-finite float in a field the reference declares a validator for.
///
/// The three fields that carry a caller's own structure — a turn's metadata, a
/// tool result's metadata and an event's payload — are documented to hold
/// control flags and side-channels, never a sentinel non-finite float, and JSON
/// writes one out as `null`. So they fail closed: a value that cannot survive
/// the round trip is refused where it is supplied rather than being quietly
/// nulled on the way out. Nowhere else does: a field the reference lets a
/// non-finite float into keeps taking one.
pub fn reject_non_finite(
    py: Python<'_>,
    model: &str,
    field: &str,
    obj: &Bound<'_, PyAny>,
) -> PyResult<()> {
    // The qualified name is written only for a message: the walk finds
    // nothing, as a rule.
    match walk(obj)? {
        Some(end) => Err(pydantic_field_error(py, model, field, &{
            let named = format!("{model}.{field}");
            describe(&end, &named, &named)?
        })),
        None => Ok(()),
    }
}

/// `_scan_for_non_finite(value, field=field, path=path)`: the walk of
/// [`reject_non_finite`] over any value, refusing with the reference's
/// `ValueError` worded with `field` and the path from `path` on.
pub fn scan_for_non_finite(obj: &Bound<'_, PyAny>, field: &str, path: &str) -> PyResult<()> {
    match walk(obj)? {
        Some(end) => Err(pyo3::exceptions::PyValueError::new_err(describe(
            &end, field, path,
        )?)),
        None => Ok(()),
    }
}

/// The same refusal, reading the field off a document a validator was handed.
///
/// The field's own type is judged first, as the reference does (a validator
/// runs on a value already known to be `dict[str, Any]`): a value that is not a
/// mapping is `dict_type`, a key that is not text is `string_type` at
/// `(field, key, "[key]")`, one error for each.
pub fn reject_non_finite_in(
    py: Python<'_>,
    model: &str,
    field: &str,
    document: &Bound<'_, PyAny>,
) -> PyResult<()> {
    let held = match document.cast::<PyDict>() {
        Ok(mapping) => mapping.get_item(field)?,
        Err(_) => document.getattr(field).ok(),
    };
    // `None` is a value only where the field is optional (`ui_payload`).
    let optional = field == "ui_payload";
    let Some(value) = held.filter(|value| !(optional && value.is_none())) else {
        return Ok(());
    };
    // Pydantic's `dict` takes any mapping, not only a `dict`.
    if !value.is_instance_of::<PyDict>()
        && !value.is_instance(&py.import("collections.abc")?.getattr("Mapping")?)?
    {
        return Err(field_type_error(
            py,
            model,
            field,
            "dict_type",
            &value,
            None,
        ));
    }
    let mut lines = Vec::new();
    if let Ok(dict) = value.cast::<PyDict>() {
        // The usual case: no view, no list, nothing built unless a key is wrong.
        for (key, _) in dict.iter() {
            if !key.is_instance_of::<pyo3::types::PyString>() {
                lines.push(key);
            }
        }
    } else {
        for key in value.call_method0("keys")?.try_iter()? {
            let key = key?;
            if !key.is_instance_of::<pyo3::types::PyString>() {
                lines.push(key);
            }
        }
    }
    if !lines.is_empty() {
        return Err(field_type_error(
            py,
            model,
            field,
            "string_type",
            &value,
            Some(lines),
        ));
    }
    // Pydantic's `dict` made a `dict` of a mapping given, and its validator
    // walks that one.
    if value.is_instance_of::<PyDict>() {
        return reject_non_finite(py, model, field, &value);
    }
    let copy = PyDict::new(py);
    copy.update(value.cast::<pyo3::types::PyMapping>()?)?;
    reject_non_finite(py, model, field, copy.as_any())
}

/// A `ValidationError` for a field whose value is not the type it declares.
fn field_type_error(
    py: Python<'_>,
    model: &str,
    field: &str,
    kind: &str,
    value: &Bound<'_, PyAny>,
    keys: Option<Vec<Bound<'_, PyAny>>>,
) -> PyErr {
    let build = || -> PyResult<PyErr> {
        let lines = PyList::empty(py);
        let add = |loc: Vec<Bound<'_, PyAny>>, input: &Bound<'_, PyAny>| -> PyResult<()> {
            let line = PyDict::new(py);
            line.set_item("type", kind)?;
            line.set_item("loc", PyTuple::new(py, loc)?)?;
            line.set_item("input", input)?;
            lines.append(line)
        };
        match keys {
            None => add(vec![PyString::new(py, field).into_any()], value)?,
            Some(keys) => {
                for key in keys {
                    let shown = if key.is_exact_instance_of::<pyo3::types::PyInt>() {
                        key.clone()
                    } else {
                        key.str()?.into_any()
                    };
                    add(
                        vec![
                            PyString::new(py, field).into_any(),
                            shown,
                            PyString::new(py, "[key]").into_any(),
                        ],
                        &key,
                    )?;
                }
            }
        }
        let exc = py
            .import("pydantic_core")?
            .getattr("ValidationError")?
            .call_method1("from_exception_data", (model, lines))?;
        Ok(PyErr::from_value(exc))
    };
    build().unwrap_or_else(|error| error)
}

/// Where a walk of [`walk_non_finite`] stopped.
enum Stopped {
    /// A float that is not finite.
    NonFinite(f64),
    /// A container nested past the bound.
    TooDeep,
}

/// One step from a container to a child, kept until a message needs the path.
enum Step<'py> {
    Key(Bound<'py, PyAny>),
    Index(usize),
}

/// A node of the walk: the step that led to it from its parent.
struct Hop<'py> {
    parent: Option<usize>,
    step: Step<'py>,
}

/// The first thing wrong under a value, said the way the reference says it.
///
/// The reference walks with a stack, so it meets the last child of a container
/// first; the order is kept, because it decides which of several non-finite
/// floats the message names. Nothing is allocated for a value that has only
/// scalars under it, and a path is written only for the message.
fn describe(end: &WalkEnd<'_>, field: &str, root: &str) -> PyResult<String> {
    let mut steps = Vec::new();
    let mut at = end.at;
    while let Some(index) = at {
        steps.push(&end.nodes[index].step);
        at = end.nodes[index].parent;
    }
    steps.reverse();
    let written = path_text(root, &steps)?;
    Ok(match end.stopped {
        Stopped::NonFinite(value) => {
            // Named the way the reference names it: `nan` rather than `NaN`.
            let named = if value.is_nan() {
                "nan".to_string()
            } else {
                format!("{value}")
            };
            format!(
                "{field} may not contain non-finite floats (nan/inf/-inf) — found {named} at \
                 {written}; JSON has no lossless representation (it would silently become null/None)"
            )
        }
        Stopped::TooDeep => format!(
            "{field} is nested deeper than {MAX_DATA_NESTING_DEPTH} levels — gave up at {written}; \
             a structure this deep is not a value this field carries and walking it would \
             exhaust the interpreter stack"
        ),
    })
}

fn path_text(field: &str, steps: &[&Step<'_>]) -> PyResult<String> {
    let mut text = field.to_string();
    for step in steps {
        match step {
            Step::Key(key) => {
                text.push('.');
                text.push_str(&key.str()?.to_string_lossy());
            }
            Step::Index(index) => text.push_str(&format!("[{index}]")),
        }
    }
    Ok(text)
}

fn is_container(item: &Bound<'_, PyAny>) -> bool {
    item.is_instance_of::<PyDict>()
        || item.is_instance_of::<PyList>()
        || item.is_instance_of::<PyTuple>()
}

fn walk<'py>(obj: &Bound<'py, PyAny>) -> PyResult<Option<WalkEnd<'py>>> {
    let mut nodes: Vec<Hop<'py>> = Vec::new();
    // (value, node that led to it, depth); the root has no node.
    let mut stack: Vec<(Bound<'py, PyAny>, Option<usize>, usize)> = Vec::new();
    let mut current = Some((obj.clone(), None, 0usize));
    while let Some((item, node, depth)) = current.take().or_else(|| stack.pop()) {
        if item.is_instance_of::<PyFloat>() {
            let value: f64 = item.extract()?;
            if !value.is_finite() {
                return Ok(Some(WalkEnd::of(Stopped::NonFinite(value), node, nodes)));
            }
            continue;
        }
        if !is_container(&item) {
            continue;
        }
        if depth >= MAX_DATA_NESTING_DEPTH {
            return Ok(Some(WalkEnd::of(Stopped::TooDeep, node, nodes)));
        }
        let mut push = |value: Bound<'py, PyAny>, step: Step<'py>| {
            // A scalar can neither be wrong nor hold anything that is.
            if value.is_instance_of::<PyFloat>() || is_container(&value) {
                nodes.push(Hop { parent: node, step });
                stack.push((value, Some(nodes.len() - 1), depth + 1));
            }
        };
        if let Ok(dict) = item.cast::<PyDict>() {
            for (key, value) in dict.iter() {
                push(value, Step::Key(key));
            }
        } else {
            for (index, value) in item.try_iter()?.enumerate() {
                push(value?, Step::Index(index));
            }
        }
    }
    Ok(None)
}

/// The steps from the root to where the walk stopped, with the nodes that hold them.
struct WalkEnd<'py> {
    stopped: Stopped,
    nodes: Vec<Hop<'py>>,
    at: Option<usize>,
}

impl<'py> WalkEnd<'py> {
    fn of(stopped: Stopped, at: Option<usize>, nodes: Vec<Hop<'py>>) -> Self {
        Self { stopped, nodes, at }
    }
}

/// A copy of a live bag, one container deep and then another.
///
/// A dump hands back the model's content, not the model's own containers: a
/// caller that edits what a dump gave it has not edited the model. What is
/// inside stays as it is, which is how a value JSON cannot state — a
/// non-finite float, an object a host put in a bag — survives a dump that is
/// not asked for the document form.
pub fn copied_containers<'py>(
    py: Python<'py>,
    obj: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    crate::rt::depth::level(py, c" while copying a value", || {
        if let Ok(dict) = obj.cast::<PyDict>() {
            let out = PyDict::new(py);
            for (key, value) in dict.iter() {
                out.set_item(key, copied_containers(py, &value)?)?;
            }
            return Ok(out.into_any());
        }
        if let Ok(list) = obj.cast::<PyList>() {
            let mut items: Vec<Bound<'py, PyAny>> = Vec::with_capacity(list.len());
            for item in list.iter() {
                items.push(copied_containers(py, &item)?);
            }
            return Ok(PyList::new(py, items)?.into_any());
        }
        Ok(obj.clone())
    })
}

/// A Python object read as serde data, as `pythonize::depythonize` reads it, on a stack the depth of the object
/// cannot overrun. `depythonize` recurses on the thread's stack, four frames to a level, and a document a model
/// holds is up to [`DOCUMENT_DEPTH`] levels (the JSON text of a dump of 255 levels read back: 254 levels of
/// `ToolResult.metadata` ended a thread of 256 KiB): below [`protocore::exec::stack::RED_ZONE`] it runs on a heap
/// segment. Every read of a Python object into serde data in the crate is this one.
pub fn depythonize<'a, 'py, T>(obj: &'a Bound<'py, PyAny>) -> Result<T, pythonize::PythonizeError>
where
    T: serde::Deserialize<'a>,
{
    protocore::exec::stack::deep(|| pythonize::depythonize(obj))
}

/// Convert a Python object to JSON.
///
/// Plain data goes straight across. A value that is a model rather than data —
/// one of these classes, or a sequence of them — is converted the way the model
/// converts itself, so a caller writing a model into a field that holds one is
/// writing what it means rather than something the walk refuses.
pub fn json_from_py(obj: &Bound<'_, PyAny>) -> PyResult<Value> {
    match depythonize(obj) {
        Ok(value) => Ok(value),
        Err(_) => py_to_value(obj),
    }
}

/// Digits an integer of a JSON text may have: the pin's reader refuses more,
/// as Python's `int()` does by default.
const MAX_JSON_INT_DIGITS: usize = 4300;

thread_local! {
    /// Set while the extension reads a text of its own making back into a model
    /// (`model_to_host`): an integer of any number of digits is read, where a
    /// caller's text is refused past 4300.
    static OWN_TEXT: Cell<bool> = const { Cell::new(false) };
}

/// Run `read` with the texts it reads taken as the extension's own.
pub fn reading_own_text<T>(read: impl FnOnce() -> T) -> T {
    let before = OWN_TEXT.with(|own| own.replace(true));
    let done = read();
    OWN_TEXT.with(|own| own.set(before));
    done
}

/// What Pydantic raises for text that is not JSON.
pub fn pydantic_json_invalid(py: Python<'_>, title: &str, text: &str, error: &str) -> PyErr {
    let made = (|| -> PyResult<PyErr> {
        let entry = PyDict::new(py);
        entry.set_item("type", "json_invalid")?;
        entry.set_item("loc", pyo3::types::PyTuple::empty(py))?;
        entry.set_item("input", text)?;
        let ctx = PyDict::new(py);
        ctx.set_item("error", error)?;
        entry.set_item("ctx", ctx)?;
        let exc = py
            .import("pydantic")?
            .getattr("ValidationError")?
            .call_method1("from_exception_data", (title, PyList::new(py, [entry])?))?;
        Ok(PyErr::from_value(exc))
    })();
    made.unwrap_or_else(|_| PyValueError::new_err(format!("Invalid JSON: {error}")))
}

/// How deep `serde_json` reads a text (its own recursion limit): a text nested
/// deeper is read by Python's reader, and the reference's, which stops at 200,
/// is asked first.
pub const SERDE_JSON_DEPTH: usize = 128;

/// Whether `text` opens more than `limit` arrays and objects at once, strings
/// and their escapes left out. A scan of the bytes, nothing is read or built.
pub fn nests_deeper_than(text: &str, limit: usize) -> bool {
    let (mut depth, mut in_string, mut escaped) = (0usize, false, false);
    for &byte in text.as_bytes() {
        if in_string {
            match (escaped, byte) {
                (true, _) => escaped = false,
                (false, b'\\') => escaped = true,
                (false, b'"') => in_string = false,
                _ => {}
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'[' | b'{' => {
                depth += 1;
                if depth > limit {
                    return true;
                }
            }
            b']' | b'}' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    false
}

/// What the reference's reader (`pydantic_core.from_json`) makes of a text
/// nested deeper than `serde_json` reads: nothing for a text it reads (the
/// caller's reader goes on), the `ValidationError` (`json_invalid`) it is
/// refused with for a text nested past the 200 levels it stops at. The reader
/// holds no recursion of its own that a text could exhaust, whatever its depth.
pub fn refuse_deep_text(py: Python<'_>, title: &str, text: &str) -> PyResult<()> {
    if !nests_deeper_than(text, SERDE_JSON_DEPTH) {
        return Ok(());
    }
    match py
        .import("pydantic_core")?
        .getattr("from_json")?
        .call1((text,))
    {
        Ok(_) => Ok(()),
        Err(error) if error.is_instance_of::<PyValueError>(py) => Err(pydantic_json_invalid(
            py,
            title,
            text,
            &error.value(py).to_string(),
        )),
        Err(error) => Err(error),
    }
}

/// Whether `error` is `serde_json`'s refusal of a text nested too deep.
pub fn is_depth_refusal(error: &serde_json::Error) -> bool {
    error.classify() == serde_json::error::Category::Syntax
        && error.to_string().starts_with("recursion limit exceeded")
}

/// Read a JSON document into Python, so a text can go through the same reader
/// a mapping does and be measured by the same checks.
pub fn json_text_to_py(py: Python<'_>, title: &str, text: &str) -> PyResult<Py<PyAny>> {
    // An integer past 64 bits is an integer to Pydantic's reader and a float
    // to serde's: Python's reader takes it whole.
    if crate::types::model_bigint::may_hold(text) {
        // Python's reader takes any depth the interpreter does; the
        // reference's stops at 200.
        if !OWN_TEXT.with(Cell::get) {
            refuse_deep_text(py, title, text)?;
        }
        let loaded = if OWN_TEXT.with(Cell::get) {
            crate::types::model_bigint::loads(py, text)
        } else {
            py.import("json")?.call_method1("loads", (text,))
        };
        match loaded {
            Ok(read) => return Ok(read.unbind()),
            // The pin's reader refuses an integer of more than 4300 digits
            // (as Python's does) with its own error, naming the place.
            Err(error)
                if error.is_instance_of::<PyValueError>(py)
                    && error.value(py).to_string().starts_with("Exceeds the limit") =>
            {
                if let Some((line, column)) =
                    crate::types::model_bigint::out_of_range(text, MAX_JSON_INT_DIGITS)
                {
                    return Err(pydantic_json_invalid(
                        py,
                        title,
                        text,
                        &format!("number out of range at line {line} column {column}"),
                    ));
                }
            }
            Err(_) => {}
        }
    }
    match read_text::<Value>(text) {
        Ok(value) => json_to_py(py, &value),
        Err(e) => {
            // A text nested past what serde reads is Python's to read, unless
            // the reference's reader refuses it first.
            if is_depth_refusal(&e) && !OWN_TEXT.with(Cell::get) {
                refuse_deep_text(py, title, text)?;
            }
            // Pydantic's JSON reader takes `NaN` and `Infinity`, which strict
            // JSON does not: a document carrying one is read as Python reads
            // it, so the field's own check says what is wrong with it.
            if let Ok(read) = py.import("json")?.call_method1("loads", (text,)) {
                return Ok(read.unbind());
            }
            Err(pydantic_validation_error(py, title, &e.to_string()))
        }
    }
}

/// The document a text the crate wrote is, for a dump that changes some of it
/// and writes it again. An integer past 64 bits is in the text as its digits
/// (`model_bigint`), which serde reads as a float: a text that may carry one is
/// read by Python's reader, and the integer stands in the document.
pub fn document_of_text(py: Python<'_>, text: &str) -> PyResult<Value> {
    if crate::types::model_bigint::may_hold(text) {
        let read = crate::types::model_bigint::loads(py, text)?;
        return json_from_py(&read);
    }
    match read_text(text) {
        Ok(document) => Ok(document),
        // serde reads 128 levels; a document the crate wrote nests as deep as
        // the value it was written from (the reference's dump reaches 255),
        // and Python's reader takes it.
        Err(error) if is_depth_refusal(&error) => {
            let read = crate::types::model_bigint::loads(py, text)?;
            json_from_py(&read)
        }
        Err(error) => Err(PyValueError::new_err(error.to_string())),
    }
}

/// The same conversion for a value that has already been established as data.
fn plain_json(obj: &Bound<'_, PyAny>) -> PyResult<Value> {
    depythonize(obj).map_err(|e| PyValueError::new_err(e.to_string()))
}

/// Any serde value as Python objects, an integer past 64 bits (a stand-in in a
/// document, `json_utils::marker`) as the integer. The one way out of the
/// crate for a document: `pythonize::pythonize` alone would hand the host the
/// stand-in's object, key and hex text, for it to write into a text
/// (`clippy.toml` denies it everywhere else).
#[allow(clippy::disallowed_methods)]
pub fn to_py<'py, T: Serialize + ?Sized>(
    py: Python<'py>,
    value: &T,
) -> PyResult<Bound<'py, PyAny>> {
    let object = protocore::exec::stack::deep(|| pythonize(py, value))?;
    crate::types::model_bigint::decode(py, object)
}

pub fn json_to_py(py: Python<'_>, value: &Value) -> PyResult<Py<PyAny>> {
    Ok(to_py(py, value)?.unbind())
}

pub fn dump_json<T: Serialize>(value: &T) -> PyResult<String> {
    protocore::exec::stack::deep(|| protocore::json_utils::marker::to_string(value))
        .map_err(|e| PyValueError::new_err(e.to_string()))
}

pub fn dump_value<T: Serialize>(value: &T) -> PyResult<Value> {
    protocore::exec::stack::deep(|| serde_json::to_value(value))
        .map_err(|e| PyValueError::new_err(e.to_string()))
}

/// A text read by serde as `T`, on a stack the depth of the text cannot
/// overrun. serde reads 128 levels and recurses on the thread's stack to do
/// it (a level is several frames, each the size a debug build gives it):
/// below [`protocore::exec::stack::RED_ZONE`] the read runs on a heap segment.
/// Every read of a text into serde data in the crate is this one.
pub fn read_text<T: DeserializeOwned>(text: &str) -> serde_json::Result<T> {
    protocore::exec::stack::deep(|| serde_json::from_str(text))
}

pub fn load_json<T: DeserializeOwned>(text: &str) -> Result<T, String> {
    read_text(text).map_err(|e| e.to_string())
}

/// A document read by serde as `T`, on a stack the depth of the document
/// cannot overrun: a model holds a document up to [`DOCUMENT_DEPTH`] levels
/// deep, and serde walks it a level to several frames (a debug level of a
/// dict is more than 3 KiB). Every read of a document into a typed value in
/// the crate is this one.
pub fn read_value<T: DeserializeOwned>(value: Value) -> serde_json::Result<T> {
    protocore::exec::stack::deep(|| serde_json::from_value(value))
}

pub fn load_value<T: DeserializeOwned>(value: Value) -> Result<T, String> {
    read_value(value).map_err(|e| e.to_string())
}

/// Hand a contract value back as the facade's own class.
///
/// The facade class is resolved at call time and validates the dump, so a
/// caller reads back the native class rather than a mapping, whichever module
/// the value came from.
pub fn wrap_model<T: Serialize>(
    py: Python<'_>,
    module: &str,
    class_name: &str,
    value: &T,
) -> PyResult<Py<PyAny>> {
    let dumped = json_to_py(py, &dump_value(value)?)?;
    Ok(py
        .import(module)?
        .getattr(class_name)?
        .call_method1("model_validate", (dumped,))?
        .unbind())
}

/// Read a contract value off whatever the caller passed.
pub fn read_model<T: DeserializeOwned>(obj: &Bound<'_, PyAny>, title: &str) -> PyResult<T> {
    load_value(py_to_value(obj)?).map_err(|e| pydantic_validation_error(obj.py(), title, &e))
}

pub fn register_submodule<'py>(
    parent: &Bound<'py, PyModule>,
    name: &str,
    qualified: &str,
) -> PyResult<Bound<'py, PyModule>> {
    let py = parent.py();
    let m = PyModule::new(py, name)?;
    parent.add_submodule(&m)?;
    py.import("sys")?
        .getattr("modules")?
        .cast::<PyDict>()?
        .set_item(qualified, &m)?;
    Ok(m)
}

pub fn forbid_extra(
    py: Python<'_>,
    title: &str,
    kwargs: Option<&Bound<'_, PyDict>>,
    allowed: &[&str],
) -> PyResult<()> {
    let Some(kwargs) = kwargs else {
        return Ok(());
    };
    for key in kwargs.keys() {
        let name: String = key.extract()?;
        if !allowed.iter().any(|a| *a == name) {
            return Err(pydantic_validation_error(
                py,
                title,
                &format!("Extra inputs are not permitted [{name}]"),
            ));
        }
    }
    Ok(())
}

/// Merge positional args (in field order) with kwargs; reject extras and duplicates.
pub fn merge_args_kwargs<'py>(
    py: Python<'py>,
    title: &str,
    fields: &[&str],
    args: &Bound<'py, PyTuple>,
    kwargs: Option<&Bound<'py, PyDict>>,
) -> PyResult<Bound<'py, PyDict>> {
    if args.len() > fields.len() {
        return Err(pydantic_validation_error(
            py,
            title,
            "too many positional arguments",
        ));
    }
    let out = PyDict::new(py);
    for (i, arg) in args.iter().enumerate() {
        out.set_item(fields[i], arg)?;
    }
    if let Some(kw) = kwargs {
        for (k, v) in kw.iter() {
            let name: String = k.extract()?;
            if !fields.iter().any(|f| *f == name) {
                return Err(pydantic_validation_error(
                    py,
                    title,
                    &format!("Extra inputs are not permitted [{name}]"),
                ));
            }
            if out.contains(name.as_str())? {
                return Err(pyo3::exceptions::PyTypeError::new_err(format!(
                    "got multiple values for argument '{name}'"
                )));
            }
            out.set_item(name, v)?;
        }
    }
    Ok(out)
}

pub fn require_field<'py>(
    py: Python<'py>,
    title: &str,
    fields: &Bound<'py, PyDict>,
    name: &str,
) -> PyResult<Bound<'py, PyAny>> {
    match fields.get_item(name)? {
        Some(v) if !v.is_none() => Ok(v),
        _ => Err(pydantic_validation_error(
            py,
            title,
            &format!("Field required [{name}]"),
        )),
    }
}

pub fn optional_field<'py>(
    fields: &Bound<'py, PyDict>,
    name: &str,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    match fields.get_item(name)? {
        Some(v) if !v.is_none() => Ok(Some(v)),
        _ => Ok(None),
    }
}

pub fn extract_f64(v: &Bound<'_, PyAny>) -> PyResult<f64> {
    if let Ok(f) = v.extract::<f64>() {
        return Ok(f);
    }
    Ok(v.extract::<i64>()? as f64)
}

pub fn extract_i64(v: &Bound<'_, PyAny>) -> PyResult<i64> {
    if let Ok(i) = v.extract::<i64>() {
        return Ok(i);
    }
    Ok(v.extract::<f64>()? as i64)
}

pub fn intern_enum_iter<'py>(
    cls: &Bound<'py, pyo3::types::PyType>,
    names: &[&str],
) -> PyResult<Bound<'py, PyAny>> {
    let py = cls.py();
    let members = PyList::empty(py);
    for name in names {
        members.append(cls.getattr(*name)?)?;
    }
    members.call_method0("__iter__")
}

pub fn intern_enum_hash(py: Python<'_>, wire: &str) -> PyResult<isize> {
    pyo3::types::PyString::new(py, wire).hash()
}

/// What assigning `field` of a frozen model raises: Pydantic's
/// `frozen_instance` error against the field, with the value as its input.
pub fn frozen_error(py: Python<'_>, title: &str, field: &str, input: &Bound<'_, PyAny>) -> PyErr {
    let result = (|| -> PyResult<PyErr> {
        let line = PyDict::new(py);
        line.set_item("type", "frozen_instance")?;
        line.set_item("loc", PyTuple::new(py, [field])?)?;
        line.set_item("input", input)?;
        let lines = PyList::new(py, [line])?;
        let exc = py
            .import("pydantic")?
            .getattr("ValidationError")?
            .call_method1("from_exception_data", (title, lines))?;
        Ok(PyErr::from_value(exc))
    })();
    result.unwrap_or_else(|error| error)
}

pub fn forbid_unknown_value_keys(
    py: Python<'_>,
    title: &str,
    value: &Value,
    allowed: &[&str],
) -> PyResult<()> {
    let Some(obj) = value.as_object() else {
        return Ok(());
    };
    for key in obj.keys() {
        if !allowed.iter().any(|a| a == key) {
            return Err(pydantic_validation_error(
                py,
                title,
                &format!("Extra inputs are not permitted [{key}]"),
            ));
        }
    }
    Ok(())
}

/// Convert an arbitrary Python object to JSON.
///
/// The walk is depth-bounded: a container that reaches itself, directly or
/// through a cycle, is unreachable by a plain recursive descent and would
/// otherwise exhaust the native stack and take the interpreter down with it.
/// A caller's input is never allowed to do that, so an over-deep value is
/// refused the way any other invalid input is.
/// The document a model makes of itself, whatever else it holds.
///
/// A dump asked for without naming a form hands back what the fields hold — a
/// stamp as a `datetime`, a member of an enumeration as that member, a
/// sequence in the container its declaration names. A reader turning a value
/// into data wants the document instead, so it asks for that form by name. A
/// model that does not know the keyword is asked the only way it can be.
pub fn dumped_document<'py>(obj: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let kwargs = PyDict::new(obj.py());
    kwargs.set_item("mode", "json")?;
    match obj.call_method("model_dump", (), Some(&kwargs)) {
        Ok(dumped) => Ok(dumped),
        Err(_) => obj.call_method0("model_dump"),
    }
}

/// The same document, asked for so this package can read a value back out of
/// it rather than to answer a caller.
///
/// The difference is what a serialiser declared on the object's class is
/// allowed to reach: an answer is the class's to respell, a read-back is not.
pub fn read_document<'py>(obj: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    while_reading_back(|| dumped_document(obj))
}

thread_local! {
    /// How deep this package is inside reading a model back out of an object.
    static READING_BACK: Cell<usize> = const { Cell::new(0) };
}

struct ReadingBack;

impl ReadingBack {
    fn open() -> Self {
        READING_BACK.with(|depth| depth.set(depth.get() + 1));
        Self
    }
}

impl Drop for ReadingBack {
    fn drop(&mut self) {
        READING_BACK.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

/// Do something inside a read-back.
///
/// The reference never reads a model back through its own serialisation — it
/// keeps the object it was handed. This package holds a native value instead,
/// so it asks the object for a document and reads that; a serialiser declared
/// on the object's class must not reach the ask, or a class that respells a
/// field would be read back, and validated, as the respelling rather than as
/// what it holds. A dump asked for to ANSWER a caller is not one of these, and
/// a value a serialiser itself hands back is not being read back either.
pub fn while_reading_back<T>(read: impl FnOnce() -> PyResult<T>) -> PyResult<T> {
    let _open = ReadingBack::open();
    read()
}

/// Whether the dump being taken is one this package asked for itself.
fn reading_back() -> bool {
    READING_BACK.with(|depth| depth.get() > 0)
}

pub fn py_to_value(obj: &Bound<'_, PyAny>) -> PyResult<Value> {
    py_to_value_at(obj, &Path::Root, 0)
}

/// How many containers a model's document holds above one of its fields:
/// the document itself, and the wrapper `split_host` reads it through.
pub const FIELD_LEVELS: usize = 2;

/// [`py_to_value`] of a value `depth` containers into a document, as the
/// document of a model measures what a field holds.
pub fn py_to_value_below(obj: &Bound<'_, PyAny>, depth: usize) -> PyResult<Value> {
    py_to_value_at(obj, &Path::Root, depth)
}

thread_local! {
    static PLAIN_ONLY: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
    /// Set when a non-finite float was written into a document as `null`.
    static LOSSY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether a document was written with a non-finite float turned into
/// `null` since this was last asked (and forget it).
pub fn take_lossy() -> bool {
    LOSSY.with(|lossy| lossy.replace(false))
}

/// `py_to_value`, saying too whether everything it read was plain data
/// (mappings, lists, tuples, text, numbers, `None`): then the document says
/// all there is to say about what the caller supplied.
pub fn py_to_value_plain(obj: &Bound<'_, PyAny>) -> PyResult<(Value, bool)> {
    let before = PLAIN_ONLY.with(|plain| plain.replace(true));
    let read = py_to_value_at(obj, &Path::Root, 0);
    let plain = PLAIN_ONLY.with(|plain| plain.replace(before && plain.get()));
    Ok((read?, plain))
}

impl GivenFields {
    /// The record a plain document the caller handed over makes.
    pub fn from_plain(document: &Value) -> Self {
        Self(Some(std::sync::Arc::new(Entry::new(Kept::Compact(
            Skeleton::of(document),
            std::sync::OnceLock::new(),
        )))))
    }
}

/// Where a value sits in what was handed over, written out only for an
/// error.
enum Path<'a> {
    Root,
    Key(&'a Path<'a>, &'a str),
    Index(&'a Path<'a>, usize),
}

impl std::fmt::Display for Path<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Path::Root => f.write_str("$"),
            Path::Key(parent, key) => write!(f, "{parent}.{key}"),
            Path::Index(parent, index) => write!(f, "{parent}[{index}]"),
        }
    }
}

/// The value of a leaf the commonest way (`None`, an exact `bool`, `int`
/// within 64 bits, `float` or `str`), which recurses nowhere and so has no
/// stack to measure; `None` for anything else, which [`py_to_value_at`]
/// reads with the depth of the stack taken.
#[inline]
fn exact_leaf(obj: &Bound<'_, PyAny>) -> PyResult<Option<Value>> {
    if obj.is_none() {
        return Ok(Some(Value::Null));
    }
    if obj.is_exact_instance_of::<pyo3::types::PyBool>() {
        return Ok(Some(Value::Bool(obj.is_truthy()?)));
    }
    if obj.is_exact_instance_of::<pyo3::types::PyInt>() {
        if let Ok(value) = obj.extract::<i64>() {
            return Ok(Some(Value::from(value)));
        }
        if let Ok(value) = obj.extract::<u64>() {
            return Ok(Some(Value::from(value)));
        }
        return Ok(None);
    }
    if obj.is_exact_instance_of::<PyFloat>() {
        let value: f64 = obj.extract()?;
        return Ok(Some(serde_json::Number::from_f64(value).map_or_else(
            || {
                LOSSY.with(|lossy| lossy.set(true));
                Value::Null
            },
            Value::Number,
        )));
    }
    if let Ok(text) = obj.cast_exact::<pyo3::types::PyString>() {
        return Ok(Some(Value::String(text.to_str()?.to_string())));
    }
    Ok(None)
}

/// How many containers deep a value is read into a document (what a native
/// model holds in Rust). The reference's validators stop a field at 200
/// (`MAX_DATA_NESTING_DEPTH`, kept by the field's own check), its JSON writer
/// at 256 levels of a `dict[str, Any]`: a value nested as deep as the writer
/// reaches is held and written, as the reference does. A value nested deeper
/// is refused where it would have to be held in a document (the reference
/// holds it and refuses only to write it as JSON); a field the model holds as
/// the caller's own object takes any depth.
pub const DOCUMENT_DEPTH: usize = 256;

fn py_to_value_at(obj: &Bound<'_, PyAny>, path: &Path<'_>, depth: usize) -> PyResult<Value> {
    // A leaf nested past the limit is refused as before (the body below).
    if (depth < DOCUMENT_DEPTH || obj.is_none())
        && let Some(leaf) = exact_leaf(obj)?
    {
        return Ok(leaf);
    }
    crate::rt::depth::level(obj.py(), c" while encoding a JSON object", || {
        if obj.is_none() {
            return Ok(Value::Null);
        }
        if depth >= DOCUMENT_DEPTH {
            return Err(pydantic_validation_error(
                obj.py(),
                "Value",
                &format!("nested deeper than {DOCUMENT_DEPTH} levels — gave up at {path}"),
            ));
        }
        // The commonest values, answered before anything is looked up on them.
        if obj.is_exact_instance_of::<pyo3::types::PyBool>() {
            return Ok(Value::Bool(obj.is_truthy()?));
        }
        if obj.is_exact_instance_of::<pyo3::types::PyInt>() {
            if let Ok(value) = obj.extract::<i64>() {
                return Ok(Value::from(value));
            }
            if let Ok(value) = obj.extract::<u64>() {
                return Ok(Value::from(value));
            }
            // Past 64 bits: the document stands it in
            // (`model_bigint`), and every conversion out writes it back.
            return crate::types::model_bigint::stand_in(obj);
        }
        if obj.is_exact_instance_of::<PyFloat>() {
            let value: f64 = obj.extract()?;
            return Ok(serde_json::Number::from_f64(value).map_or_else(
                || {
                    LOSSY.with(|lossy| lossy.set(true));
                    Value::Null
                },
                Value::Number,
            ));
        }
        if let Ok(text) = obj.cast_exact::<pyo3::types::PyString>() {
            return Ok(Value::String(text.to_str()?.to_string()));
        }
        // Bytes travel as the standard base64 a JSON dump writes them as.
        if obj.is_instance_of::<pyo3::types::PyBytes>() {
            let text = obj
                .py()
                .import("base64")?
                .call_method1("b64encode", (obj,))?
                .call_method1("decode", ("ascii",))?
                .extract::<String>()?;
            return Ok(Value::String(text));
        }
        if let Ok(dict) = obj.cast::<PyDict>() {
            let mut map = serde_json::Map::with_capacity(dict.len());
            for (k, v) in dict.iter() {
                let key: String = k.extract()?;
                let child = py_to_value_at(&v, &Path::Key(path, &key), depth + 1)?;
                map.insert(key, child);
            }
            return Ok(Value::Object(map));
        }
        if let Ok(list) = obj.cast::<PyList>() {
            let mut arr = Vec::with_capacity(list.len());
            for (i, item) in list.iter().enumerate() {
                arr.push(py_to_value_at(&item, &Path::Index(path, i), depth + 1)?);
            }
            return Ok(Value::Array(arr));
        }
        // A read-only view of a mapping (what a frozen field holds) is the
        // mapping it views.
        if obj
            .get_type()
            .name()
            .is_ok_and(|name| name == "mappingproxy")
            && let Ok(viewed) = obj.call_method0("copy")
            && viewed.is_instance_of::<PyDict>()
        {
            return py_to_value_at(&viewed, path, depth);
        }
        if let Ok(tuple) = obj.cast::<PyTuple>() {
            let mut arr = Vec::with_capacity(tuple.len());
            for (i, item) in tuple.iter().enumerate() {
                arr.push(py_to_value_at(&item, &Path::Index(path, i), depth + 1)?);
            }
            return Ok(Value::Array(arr));
        }
        // A field declared as a set holds one, and a dump of it hands one back, so
        // the same value goes round again through a validator.
        if obj.is_instance_of::<pyo3::types::PySet>()
            || obj.is_instance_of::<pyo3::types::PyFrozenSet>()
        {
            let mut arr = Vec::new();
            for (i, item) in obj.try_iter()?.enumerate() {
                arr.push(py_to_value_at(&item?, &Path::Index(path, i), depth + 1)?);
            }
            return Ok(Value::Array(arr));
        }
        // Past plain data: what a caller handed over may carry a record of its
        // own (a model's fields set), which the document does not.
        PLAIN_ONLY.with(|plain| plain.set(false));
        // A model of this package's own classes: its document is its Rust value's.
        if let Some(read) =
            crate::types::model::native_read(obj, crate::types::model::NativePart::Document)
        {
            return read;
        }
        if let Ok(b) = obj.extract::<bool>()
            && obj.is_instance_of::<pyo3::types::PyBool>()
        {
            return Ok(Value::Bool(b));
        }
        // JSON has one thing to say about a non-finite float and says it as
        // `null`, which is what the reference writes out too. Carrying it that far
        // is what lets a field that takes arbitrary data take one at all.
        if obj.is_instance_of::<PyFloat>() {
            let value: f64 = obj.extract()?;
            if !value.is_finite() {
                LOSSY.with(|lossy| lossy.set(true));
                return Ok(Value::Null);
            }
        }
        if let Ok(s) = obj.extract::<String>()
            && obj.is_instance_of::<pyo3::types::PyString>()
        {
            return Ok(Value::String(s));
        }
        // A `datetime`, `date` or `time` is data as the text pydantic-core writes
        // for it: its own offset (rounded to the second), or none.
        if let Some(text) = crate::types::model_datetime::json_text(obj)? {
            return Ok(Value::String(text));
        }
        if obj.hasattr("model_dump")?
            && let Ok(dumped) = read_document(obj)
        {
            return py_to_value_at(&dumped, path, depth + 1);
        }
        if let Ok(val) = obj.getattr("value")
            && val.is_instance_of::<pyo3::types::PyString>()
            && let Ok(s) = val.extract::<String>()
        {
            return Ok(Value::String(s));
        }
        if let Ok(s) = obj.extract::<String>() {
            return Ok(Value::String(s));
        }
        // A frozen dataclass carries no dump method, so its declared fields are
        // what a value of one is: read them by name rather than refusing the
        // object outright.
        if let Ok(fields) = obj.getattr("__dataclass_fields__")
            && let Ok(names) = fields.try_iter()
        {
            let mut map = serde_json::Map::new();
            for name in names {
                let name: String = name?.extract()?;
                let child = py_to_value_at(
                    &obj.getattr(name.as_str())?,
                    &Path::Key(path, &name),
                    depth + 1,
                )?;
                map.insert(name.clone(), child);
            }
            if !map.is_empty() {
                return Ok(Value::Object(map));
            }
        }
        plain_json(obj)
    })
}

/// A mapping as data, with anything that will not go through JSON standing in
/// as nothing.
///
/// A bag a host writes into may hold a live object, and a dump keyword is
/// decided by which keys are there rather than by what is under them — a key
/// that cannot be written out is still a key, and a bag with something in it
/// is still not the empty one a field defaults to.
pub fn lenient_map(dict: &Bound<'_, PyDict>) -> PyResult<serde_json::Map<String, Value>> {
    let mut map = serde_json::Map::new();
    for (key, value) in dict.iter() {
        let key = key.str()?.to_string_lossy().into_owned();
        // Measured where the field's document puts it: under the field's own
        // mapping, which is a level of the model's document.
        map.insert(
            key,
            py_to_value_below(&value, FIELD_LEVELS + 1).unwrap_or(Value::Null),
        );
    }
    Ok(map)
}

pub fn kwargs_to_value(kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Value> {
    match kwargs {
        Some(d) => py_to_value(d.as_any()),
        None => Ok(Value::Object(serde_json::Map::new())),
    }
}

/// Resolve an interned member of one of the facade's `StrEnum` classes.
///
/// The facade is imported at call time rather than at module load: the native
/// module is built first and the facade is what imports it.
pub fn facade_member(
    py: Python<'_>,
    module: &str,
    class_name: &str,
    member: &str,
) -> PyResult<Py<PyAny>> {
    Ok(py
        .import(module)?
        .getattr(class_name)?
        .getattr(member)?
        .unbind())
}

// ---- model_dump ---------------------------------------------------------

/// A dumped value in the shape serde saw it, not the shape JSON flattens it to.
///
/// `serde_json::Value` writes a model's fields and a plain mapping's entries as
/// the same object, and the reference treats the two differently: it drops a
/// model field holding nothing while leaving a mapping's entries alone, and it
/// measures a model field against that field's default while a mapping is just
/// data. Keeping them apart here is what lets a dump answer the same way.
#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    Leaf(Value),
    Seq(Vec<Node>),
    Map(Vec<(String, Node)>),
    Struct(&'static str, Vec<(String, Node)>),
}

/// The named entries of a mapping or of a model's fields, in order.
type Entries = Vec<(String, Node)>;

impl Node {
    /// The entries under this value, the name of the model they belong to
    /// where they are a model's fields, and nothing where they are not.
    fn entries(&self) -> Option<(&Entries, Option<&'static str>)> {
        match self {
            Node::Struct(name, fields) => Some((fields, Some(name))),
            Node::Map(entries) => Some((entries, None)),
            _ => None,
        }
    }
}

#[derive(Debug)]
pub struct NodeError(String);

impl std::fmt::Display for NodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NodeError {}

impl serde::ser::Error for NodeError {
    fn custom<T: std::fmt::Display>(msg: T) -> Self {
        NodeError(msg.to_string())
    }
}

/// Serialise a value into a [`Node`], keeping struct and map apart.
pub fn dump_node<T: Serialize>(value: &T) -> PyResult<Node> {
    value
        .serialize(NodeSerializer)
        .map_err(|e| PyValueError::new_err(e.to_string()))
}

struct NodeSerializer;

struct SeqBuilder(Vec<Node>);
struct MapBuilder {
    entries: Vec<(String, Node)>,
    key: Option<String>,
    model: Option<&'static str>,
}

fn leaf<T: Into<Value>>(v: T) -> Result<Node, NodeError> {
    Ok(Node::Leaf(v.into()))
}

impl serde::Serializer for NodeSerializer {
    type Ok = Node;
    type Error = NodeError;
    type SerializeSeq = SeqBuilder;
    type SerializeTuple = SeqBuilder;
    type SerializeTupleStruct = SeqBuilder;
    type SerializeTupleVariant = SeqBuilder;
    type SerializeMap = MapBuilder;
    type SerializeStruct = MapBuilder;
    type SerializeStructVariant = MapBuilder;

    fn serialize_bool(self, v: bool) -> Result<Node, NodeError> {
        leaf(v)
    }
    fn serialize_i8(self, v: i8) -> Result<Node, NodeError> {
        leaf(v)
    }
    fn serialize_i16(self, v: i16) -> Result<Node, NodeError> {
        leaf(v)
    }
    fn serialize_i32(self, v: i32) -> Result<Node, NodeError> {
        leaf(v)
    }
    fn serialize_i64(self, v: i64) -> Result<Node, NodeError> {
        leaf(v)
    }
    fn serialize_i128(self, v: i128) -> Result<Node, NodeError> {
        Ok(Node::Leaf(
            serde_json::to_value(v).map_err(|e| NodeError(e.to_string()))?,
        ))
    }
    fn serialize_u8(self, v: u8) -> Result<Node, NodeError> {
        leaf(v)
    }
    fn serialize_u16(self, v: u16) -> Result<Node, NodeError> {
        leaf(v)
    }
    fn serialize_u32(self, v: u32) -> Result<Node, NodeError> {
        leaf(v)
    }
    fn serialize_u64(self, v: u64) -> Result<Node, NodeError> {
        leaf(v)
    }
    fn serialize_u128(self, v: u128) -> Result<Node, NodeError> {
        Ok(Node::Leaf(
            serde_json::to_value(v).map_err(|e| NodeError(e.to_string()))?,
        ))
    }
    fn serialize_f32(self, v: f32) -> Result<Node, NodeError> {
        self.serialize_f64(v as f64)
    }
    fn serialize_f64(self, v: f64) -> Result<Node, NodeError> {
        match serde_json::Number::from_f64(v) {
            Some(n) => Ok(Node::Leaf(Value::Number(n))),
            None => Ok(Node::Leaf(Value::Null)),
        }
    }
    fn serialize_char(self, v: char) -> Result<Node, NodeError> {
        leaf(v.to_string())
    }
    fn serialize_str(self, v: &str) -> Result<Node, NodeError> {
        leaf(v)
    }
    fn serialize_bytes(self, v: &[u8]) -> Result<Node, NodeError> {
        Ok(Node::Seq(
            v.iter().map(|b| Node::Leaf((*b).into())).collect(),
        ))
    }
    fn serialize_none(self) -> Result<Node, NodeError> {
        Ok(Node::Leaf(Value::Null))
    }
    fn serialize_some<T: ?Sized + Serialize>(self, v: &T) -> Result<Node, NodeError> {
        v.serialize(self)
    }
    fn serialize_unit(self) -> Result<Node, NodeError> {
        Ok(Node::Leaf(Value::Null))
    }
    fn serialize_unit_struct(self, _name: &'static str) -> Result<Node, NodeError> {
        Ok(Node::Leaf(Value::Null))
    }
    fn serialize_unit_variant(
        self,
        _name: &'static str,
        _index: u32,
        variant: &'static str,
    ) -> Result<Node, NodeError> {
        leaf(variant)
    }
    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        _name: &'static str,
        v: &T,
    ) -> Result<Node, NodeError> {
        v.serialize(self)
    }
    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _name: &'static str,
        _index: u32,
        variant: &'static str,
        v: &T,
    ) -> Result<Node, NodeError> {
        Ok(Node::Map(vec![(
            variant.to_string(),
            v.serialize(NodeSerializer)?,
        )]))
    }
    fn serialize_seq(self, len: Option<usize>) -> Result<SeqBuilder, NodeError> {
        Ok(SeqBuilder(Vec::with_capacity(len.unwrap_or(0))))
    }
    fn serialize_tuple(self, len: usize) -> Result<SeqBuilder, NodeError> {
        Ok(SeqBuilder(Vec::with_capacity(len)))
    }
    fn serialize_tuple_struct(
        self,
        _name: &'static str,
        len: usize,
    ) -> Result<SeqBuilder, NodeError> {
        Ok(SeqBuilder(Vec::with_capacity(len)))
    }
    fn serialize_tuple_variant(
        self,
        _name: &'static str,
        _index: u32,
        _variant: &'static str,
        len: usize,
    ) -> Result<SeqBuilder, NodeError> {
        Ok(SeqBuilder(Vec::with_capacity(len)))
    }
    fn serialize_map(self, len: Option<usize>) -> Result<MapBuilder, NodeError> {
        Ok(MapBuilder {
            entries: Vec::with_capacity(len.unwrap_or(0)),
            key: None,
            model: None,
        })
    }
    fn serialize_struct(self, name: &'static str, len: usize) -> Result<MapBuilder, NodeError> {
        Ok(MapBuilder {
            entries: Vec::with_capacity(len),
            key: None,
            model: Some(name),
        })
    }
    fn serialize_struct_variant(
        self,
        name: &'static str,
        _index: u32,
        _variant: &'static str,
        len: usize,
    ) -> Result<MapBuilder, NodeError> {
        Ok(MapBuilder {
            entries: Vec::with_capacity(len),
            key: None,
            model: Some(name),
        })
    }
}

impl serde::ser::SerializeSeq for SeqBuilder {
    type Ok = Node;
    type Error = NodeError;
    fn serialize_element<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), NodeError> {
        self.0.push(v.serialize(NodeSerializer)?);
        Ok(())
    }
    fn end(self) -> Result<Node, NodeError> {
        Ok(Node::Seq(self.0))
    }
}

impl serde::ser::SerializeTuple for SeqBuilder {
    type Ok = Node;
    type Error = NodeError;
    fn serialize_element<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), NodeError> {
        serde::ser::SerializeSeq::serialize_element(self, v)
    }
    fn end(self) -> Result<Node, NodeError> {
        Ok(Node::Seq(self.0))
    }
}

impl serde::ser::SerializeTupleStruct for SeqBuilder {
    type Ok = Node;
    type Error = NodeError;
    fn serialize_field<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), NodeError> {
        serde::ser::SerializeSeq::serialize_element(self, v)
    }
    fn end(self) -> Result<Node, NodeError> {
        Ok(Node::Seq(self.0))
    }
}

impl serde::ser::SerializeTupleVariant for SeqBuilder {
    type Ok = Node;
    type Error = NodeError;
    fn serialize_field<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), NodeError> {
        serde::ser::SerializeSeq::serialize_element(self, v)
    }
    fn end(self) -> Result<Node, NodeError> {
        Ok(Node::Seq(self.0))
    }
}

/// A mapping key is text by the time it reaches a dump, whatever it is in Rust.
fn key_text<T: ?Sized + Serialize>(key: &T) -> Result<String, NodeError> {
    match key.serialize(NodeSerializer)? {
        Node::Leaf(Value::String(s)) => Ok(s),
        Node::Leaf(other) => Ok(protocore::json_utils::marker::text(&other)),
        _ => Err(NodeError("mapping key is not a scalar".to_string())),
    }
}

impl serde::ser::SerializeMap for MapBuilder {
    type Ok = Node;
    type Error = NodeError;
    fn serialize_key<T: ?Sized + Serialize>(&mut self, key: &T) -> Result<(), NodeError> {
        self.key = Some(key_text(key)?);
        Ok(())
    }
    fn serialize_value<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), NodeError> {
        let key = self
            .key
            .take()
            .ok_or_else(|| NodeError("mapping value without a key".to_string()))?;
        self.entries.push((key, v.serialize(NodeSerializer)?));
        Ok(())
    }
    fn end(self) -> Result<Node, NodeError> {
        Ok(Node::Map(self.entries))
    }
}

impl serde::ser::SerializeStruct for MapBuilder {
    type Ok = Node;
    type Error = NodeError;
    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        name: &'static str,
        v: &T,
    ) -> Result<(), NodeError> {
        self.entries
            .push((name.to_string(), v.serialize(NodeSerializer)?));
        Ok(())
    }
    fn skip_field(&mut self, _name: &'static str) -> Result<(), NodeError> {
        Ok(())
    }
    fn end(self) -> Result<Node, NodeError> {
        Ok(match self.model {
            Some(name) => Node::Struct(name, self.entries),
            None => Node::Map(self.entries),
        })
    }
}

impl serde::ser::SerializeStructVariant for MapBuilder {
    type Ok = Node;
    type Error = NodeError;
    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        name: &'static str,
        v: &T,
    ) -> Result<(), NodeError> {
        serde::ser::SerializeStruct::serialize_field(self, name, v)
    }
    fn skip_field(&mut self, _name: &'static str) -> Result<(), NodeError> {
        Ok(())
    }
    fn end(self) -> Result<Node, NodeError> {
        serde::ser::SerializeStruct::end(self)
    }
}

// ---- what a caller asked a dump to leave out ----------------------------

/// A field selection, as `include` and `exclude` are written.
///
/// A leaf selects the whole value under it; a keyed selection reaches into it.
/// `__all__` stands for every entry at that level and merges with whatever the
/// same selection says about one of them by name or by position.
#[derive(Clone, Debug, PartialEq)]
enum Sel {
    All,
    Keys(Vec<(SelKey, Sel)>),
}

#[derive(Clone, Debug, PartialEq)]
enum SelKey {
    Name(String),
    Index(i64),
    Every,
}

fn merge_sel(a: Option<Sel>, b: Option<Sel>) -> Option<Sel> {
    protocore::exec::stack::deep(|| match (a, b) {
        (None, other) | (other, None) => other,
        (Some(Sel::All), _) | (_, Some(Sel::All)) => Some(Sel::All),
        (Some(Sel::Keys(mut left)), Some(Sel::Keys(right))) => {
            for (key, sel) in right {
                match left.iter_mut().find(|(k, _)| *k == key) {
                    Some(slot) => {
                        let merged = merge_sel(Some(slot.1.clone()), Some(sel));
                        slot.1 = merged.unwrap_or(Sel::All);
                    }
                    None => left.push((key, sel)),
                }
            }
            Some(Sel::Keys(left))
        }
    })
}

impl Sel {
    fn lookup(&self, key: &SelKey) -> Option<Sel> {
        match self {
            Sel::All => Some(Sel::All),
            Sel::Keys(entries) => {
                let named = entries
                    .iter()
                    .find(|(k, _)| k == key)
                    .map(|(_, s)| s.clone());
                let every = entries
                    .iter()
                    .find(|(k, _)| *k == SelKey::Every)
                    .map(|(_, s)| s.clone());
                merge_sel(named, every)
            }
        }
    }

    /// Whether this level names a position counted from the end.
    fn has_negative_index(&self) -> bool {
        match self {
            Sel::All => false,
            Sel::Keys(entries) => entries
                .iter()
                .any(|(key, _)| matches!(key, SelKey::Index(index) if *index < 0)),
        }
    }

    fn for_name(&self, name: &str) -> Option<Sel> {
        self.lookup(&SelKey::Name(name.to_string()))
    }

    /// A position selects by its own index and by the negative one that names
    /// it from the end, the way a caller writing `-1` means the last entry.
    fn for_index(&self, index: usize, len: usize) -> Option<Sel> {
        let from_end = index as i64 - len as i64;
        merge_sel(
            self.lookup(&SelKey::Index(index as i64)),
            self.lookup(&SelKey::Index(from_end)),
        )
    }
}

/// The models that declare a serialiser of their own.
///
/// A model that wraps its own serialisation reads the dump's selectors from
/// inside that function, so a selector of the wrong shape is reported as a
/// failure of the serialiser rather than as a plain type error. A keyword the
/// method does not take is refused before the serialiser is reached, and stays
/// the plain error it is. Only one model here declares such a function.
const WRAPPING_SERIALIZERS: [(&str, &str); 1] = [("TextBlock", "_omit_default_visibility")];

/// The serialiser the model being dumped declares, if it declares one.
fn wrapping_serializer<T: ?Sized>() -> Option<&'static str> {
    let model = crate::types::model_meta::model_for::<T>()?;
    WRAPPING_SERIALIZERS
        .iter()
        .find(|(owner, _)| *owner == model)
        .map(|(_, function)| *function)
}

/// One selector error as the model's own serialiser reports it.
fn as_reported_by(err: PyErr, function: Option<&str>, json_mode: bool) -> PyErr {
    let Some(function) = function else {
        return err;
    };
    crate::rt::gil::py_enter(|py| {
        let message = format!(
            "Error calling function `{function}`: TypeError: {}",
            err.value(py)
        );
        let message = match json_mode {
            true => format!("Error serializing to JSON: PydanticSerializationError: {message}"),
            false => message,
        };
        let built = (|| -> PyResult<PyErr> {
            let cls = py
                .import("pydantic_core")?
                .getattr("PydanticSerializationError")?;
            Ok(PyErr::from_value(cls.call1((message.clone(),))?))
        })();
        built.unwrap_or_else(|_| PyValueError::new_err(message))
    })
}

/// A field typed as the abstract `Sequence[...]`: Pydantic serialises it
/// through a function that cannot count from the end of it.
fn is_abstract_sequence(annotation: &str) -> bool {
    annotation.starts_with("Sequence[")
}

/// Pydantic's `PydanticSerializationError`, worded as `model_dump_json`
/// words it when `document`.
fn serialization_error(message: &str, document: bool) -> PyErr {
    let message = match document {
        true => format!("Error serializing to JSON: PydanticSerializationError: {message}"),
        false => message.to_string(),
    };
    crate::rt::gil::py_enter(|py| {
        let built = (|| -> PyResult<PyErr> {
            let cls = py
                .import("pydantic_core")?
                .getattr("PydanticSerializationError")?;
            Ok(PyErr::from_value(cls.call1((message.clone(),))?))
        })();
        built.unwrap_or_else(|_| PyValueError::new_err(message))
    })
}

fn selector_type_error(label: &str) -> PyErr {
    pyo3::exceptions::PyTypeError::new_err(format!("`{label}` argument must be a set or dict."))
}

fn parse_selector(label: &str, obj: &Bound<'_, PyAny>) -> PyResult<Option<Sel>> {
    if obj.is_none() {
        return Ok(None);
    }
    Ok(Some(parse_selection(label, obj)?))
}

fn parse_selection(label: &str, obj: &Bound<'_, PyAny>) -> PyResult<Sel> {
    crate::rt::depth::level(obj.py(), c" while reading a selection", || {
        let py = obj.py();
        if let Ok(dict) = obj.cast::<PyDict>() {
            let mut entries = Vec::new();
            for (key, value) in dict.iter() {
                let Some(key) = selection_key(&key)? else {
                    continue;
                };
                entries.push((key, parse_nested_selection(label, &value)?));
            }
            return Ok(Sel::Keys(entries));
        }
        let is_collection = obj.is_instance_of::<PyList>()
            || obj.is_instance_of::<PyTuple>()
            || obj.is_instance(&py.get_type::<pyo3::types::PySet>())?
            || obj.is_instance(&py.get_type::<pyo3::types::PyFrozenSet>())?;
        if !is_collection {
            return Err(selector_type_error(label));
        }
        let mut entries = Vec::new();
        for item in obj.try_iter()? {
            if let Some(key) = selection_key(&item?)? {
                entries.push((key, Sel::All));
            }
        }
        Ok(Sel::Keys(entries))
    })
}

/// A selection written against one entry: a container reaches further in,
/// anything else selects the whole entry.
fn parse_nested_selection(label: &str, obj: &Bound<'_, PyAny>) -> PyResult<Sel> {
    let py = obj.py();
    let reaches_in = obj.is_instance_of::<PyDict>()
        || obj.is_instance_of::<PyList>()
        || obj.is_instance_of::<PyTuple>()
        || obj.is_instance(&py.get_type::<pyo3::types::PySet>())?
        || obj.is_instance(&py.get_type::<pyo3::types::PyFrozenSet>())?;
    if reaches_in {
        parse_selection(label, obj)
    } else {
        Ok(Sel::All)
    }
}

fn selection_key(obj: &Bound<'_, PyAny>) -> PyResult<Option<SelKey>> {
    if let Ok(name) = obj.extract::<String>()
        && obj.is_instance_of::<pyo3::types::PyString>()
    {
        return Ok(Some(if name == "__all__" {
            SelKey::Every
        } else {
            SelKey::Name(name)
        }));
    }
    if obj.is_instance_of::<pyo3::types::PyBool>() {
        return Ok(None);
    }
    if let Ok(index) = obj.extract::<i64>() {
        return Ok(Some(SelKey::Index(index)));
    }
    Ok(None)
}

// ---- what a caller asked a dump for -------------------------------------

/// Every keyword the reference's `model_dump` answers to.
const DUMP_KEYWORDS: [&str; 14] = [
    "mode",
    "include",
    "exclude",
    "context",
    "by_alias",
    "exclude_unset",
    "exclude_defaults",
    "exclude_none",
    "exclude_computed_fields",
    "round_trip",
    "warnings",
    "fallback",
    "serialize_as_any",
    "polymorphic_serialization",
];

/// Every keyword the reference's `model_dump_json` answers to.
const DUMP_JSON_KEYWORDS: [&str; 15] = [
    "indent",
    "ensure_ascii",
    "include",
    "exclude",
    "context",
    "by_alias",
    "exclude_unset",
    "exclude_defaults",
    "exclude_none",
    "exclude_computed_fields",
    "round_trip",
    "warnings",
    "fallback",
    "serialize_as_any",
    "polymorphic_serialization",
];

/// A dump request, read off the call the way the reference reads it.
///
/// None of these models declares a serialisation alias, so `by_alias` names the
/// same fields either way and is carried without changing the answer. The rest
/// of the keywords the reference accepts and does not let change a dump of
/// these models are accepted here on the same terms: a caller passing one gets
/// the dump, and a caller misspelling one gets told.
pub struct DumpOptions {
    pub mode: Option<String>,
    pub indent: Option<usize>,
    pub ensure_ascii: bool,
    include: Option<Sel>,
    exclude: Option<Sel>,
    exclude_unset: bool,
    exclude_defaults: bool,
    exclude_none: bool,
    /// `round_trip` or `exclude_computed_fields`: the computed fields stay
    /// out, at every level.
    omit_computed: bool,
    /// Asked of `model_dump_json`, whose failures Pydantic reports as JSON
    /// serialisation errors.
    document: bool,
    /// The keywords as the caller wrote them, for a serialiser that asks.
    asked: Option<Py<PyDict>>,
}

fn unexpected_keyword(py: Python<'_>, method: &str, accepted: &[&str], name: &str) -> PyErr {
    crate::types::interpreter::unexpected_keyword(
        py,
        &format!("BaseModel.{method}"),
        std::iter::once("self").chain(accepted.iter().copied()),
        name,
    )
}

fn no_positional(method: &str, count: usize) -> PyErr {
    pyo3::exceptions::PyTypeError::new_err(format!(
        "BaseModel.{method}() takes 1 positional argument but {} were given",
        count + 1
    ))
}

impl DumpOptions {
    fn parse(
        method: &str,
        accepted: &[&str],
        args: &Bound<'_, PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
        serializer: Option<&str>,
    ) -> PyResult<Self> {
        let reported = |err: PyErr| as_reported_by(err, serializer, method.ends_with("json"));
        if !args.is_empty() {
            return Err(no_positional(method, args.len()));
        }
        let mut opts = Self {
            mode: None,
            indent: None,
            ensure_ascii: false,
            include: None,
            exclude: None,
            exclude_unset: false,
            exclude_defaults: false,
            exclude_none: false,
            omit_computed: false,
            document: method.ends_with("json"),
            asked: kwargs.map(|kwargs| kwargs.clone().unbind()),
        };
        let Some(kwargs) = kwargs else {
            return Ok(opts);
        };
        for (key, value) in kwargs.iter() {
            let name: String = key.extract()?;
            if !accepted.iter().any(|a| *a == name) {
                return Err(unexpected_keyword(key.py(), method, accepted, &name));
            }
            match name.as_str() {
                "mode" => opts.mode = value.extract::<Option<String>>()?,
                "indent" => opts.indent = value.extract::<Option<usize>>()?,
                "ensure_ascii" => opts.ensure_ascii = value.is_truthy()?,
                "include" => opts.include = parse_selector("include", &value).map_err(reported)?,
                "exclude" => opts.exclude = parse_selector("exclude", &value).map_err(reported)?,
                "exclude_unset" => opts.exclude_unset = value.is_truthy()?,
                "exclude_defaults" => opts.exclude_defaults = value.is_truthy()?,
                "exclude_none" => opts.exclude_none = value.is_truthy()?,
                "round_trip" | "exclude_computed_fields" => {
                    opts.omit_computed |= value.is_truthy()?
                }
                _ => {}
            }
        }
        Ok(opts)
    }

    fn filters(&self) -> bool {
        self.include.is_some()
            || self.exclude.is_some()
            || self.exclude_unset
            || self.exclude_defaults
            || self.exclude_none
            || self.omit_computed
    }

    fn json_mode(&self) -> bool {
        self.mode.as_deref() == Some("json")
    }
}

// ---- what a caller supplied ---------------------------------------------

/// What a caller handed a model when it built it.
///
/// The reference keeps, on every instance, the fields the caller actually
/// supplied, and `exclude_unset` answers out of that record — for a nested
/// model too, out of the record that nested model kept for itself. A native
/// model is a fully populated struct and keeps no such record, so the
/// constructors and the validators keep the caller's input here, nested models
/// included.
///
/// The record is written as JSON: an object records a model's supplied fields
/// by name, an array records a sequence position by position, `true` says the
/// value under it was supplied whole, and null says no record was kept. A value
/// the runtime built for itself has no caller and so no record, and there is no
/// true answer to what a caller left unset on it — asking for one says so
/// rather than inventing it.
#[derive(Clone, Debug, Default)]
pub struct GivenFields(Option<std::sync::Arc<Entry>>);

/// A record, and where a model made as a field of another reads it from.
#[derive(Debug)]
struct Entry {
    kept: Kept,
    /// Set once, on a model read out of another's field: its record is the
    /// one its parent holds at that place ([`GivenFields::redirect_under`]).
    under: std::sync::OnceLock<Box<Under>>,
}

impl Entry {
    fn new(kept: Kept) -> Self {
        Self {
            kept,
            under: std::sync::OnceLock::new(),
        }
    }

    /// The record kept as the model was built, when it is the model's own.
    fn own(&self) -> Option<&Kept> {
        self.under.get().is_none().then_some(&self.kept)
    }
}

/// One step down a record.
#[derive(Clone, Debug)]
pub enum Down {
    Key(String),
    Index(usize),
}

/// The place of a nested model's record in its parent's.
#[derive(Debug)]
struct Under {
    parent: GivenFields,
    path: Vec<Down>,
    /// The record found there, once asked for (`None`: the parent holds no
    /// record of a model at that place).
    found: std::sync::OnceLock<Option<Value>>,
}

impl Under {
    fn record(&self) -> Option<&Value> {
        // Not `get_or_init`: the parent's record may take the GIL while
        // another thread holding it waits for this cell. Two threads that
        // both find the record find the same one; the first set stands.
        if self.found.get().is_none() {
            let _ = self.found.set(self.find());
        }
        self.found.get().and_then(Option::as_ref)
    }

    fn find(&self) -> Option<Value> {
        let mut at = self.parent.record()?;
        for step in &self.path {
            at = match (step, at) {
                (Down::Key(key), Value::Object(map)) => map.get(key)?,
                (Down::Index(index), Value::Array(items)) => items.get(*index)?,
                _ => return None,
            };
        }
        matches!(at, Value::Object(_)).then(|| at.clone())
    }
}

thread_local! {
    /// What the next [`NativePart::Under`](crate::types::model::NativePart)
    /// read of a model hands it.
    static UNDER: std::cell::RefCell<Option<(GivenFields, Vec<Down>)>> =
        const { std::cell::RefCell::new(None) };
}

/// The parent and the path [`nest_under`] left for the model it is reading.
pub fn take_under() -> Option<(GivenFields, Vec<Down>)> {
    UNDER.with(|slot| slot.borrow_mut().take())
}

/// Give every native model in `value` (a model, or the lists, tuples and
/// dictionaries of them) the record `parent` holds at `path` plus the step
/// down to it.
pub fn nest_under(
    value: &Bound<'_, PyAny>,
    parent: &GivenFields,
    path: &mut Vec<Down>,
    depth: usize,
) -> PyResult<()> {
    if value.is_none()
        || value.is_instance_of::<pyo3::types::PyString>()
        || value.is_instance_of::<pyo3::types::PyBool>()
        || value.is_instance_of::<pyo3::types::PyInt>()
        || depth > 4
    {
        return Ok(());
    }
    if let Ok(items) = value.cast::<PyList>() {
        for (index, item) in items.iter().enumerate() {
            path.push(Down::Index(index));
            nest_under(&item, parent, path, depth + 1)?;
            path.pop();
        }
        return Ok(());
    }
    if let Ok(items) = value.cast::<PyTuple>() {
        for (index, item) in items.iter().enumerate() {
            path.push(Down::Index(index));
            nest_under(&item, parent, path, depth + 1)?;
            path.pop();
        }
        return Ok(());
    }
    if let Ok(entries) = value.cast::<PyDict>() {
        for (key, item) in entries.iter() {
            let Ok(key) = key.extract::<String>() else {
                continue;
            };
            path.push(Down::Key(key));
            nest_under(&item, parent, path, depth + 1)?;
            path.pop();
        }
        return Ok(());
    }
    UNDER.with(|slot| *slot.borrow_mut() = Some((parent.clone(), path.clone())));
    let read = crate::types::model::native_read(value, crate::types::model::NativePart::Under);
    // A value no native class reads left the payload where it was put.
    UNDER.with(|slot| slot.borrow_mut().take());
    read.transpose().map(drop)
}

/// A record as it was kept: written out, or the names of a flat input (every
/// value whole), written out the first time a reader asks for the record.
#[derive(Debug)]
enum Kept {
    Shaped(Value),
    Flat(
        Vec<std::borrow::Cow<'static, str>>,
        std::sync::OnceLock<Value>,
    ),
    /// The keywords of a constructor call, one of them a list of models
    /// held by the records those models keep themselves: written out the
    /// first time a reader asks for the record. For a model made of many
    /// models (a request of a long history), whose record nobody may ever
    /// read.
    Later(Vec<(String, LaterField)>, std::sync::OnceLock<Value>),
    /// The record of a plain document a caller handed over, held as two
    /// buffers (the key names, and the nodes in order) and written out as
    /// the record the first time a reader asks for it: a model built from a
    /// dictionary is read back by `exclude_unset` seldom, and the record of
    /// a history of messages is made once for each.
    Compact(Skeleton, std::sync::OnceLock<Value>),
}

/// The keys and the shape of a document, in the order of a walk down it.
#[derive(Debug)]
pub struct Skeleton {
    names: String,
    nodes: Vec<Bone>,
}

/// One step of a [`Skeleton`].
#[derive(Debug, Clone, Copy)]
enum Bone {
    /// A value supplied whole.
    Leaf,
    /// A list of this many values, which follow.
    List(u32),
    /// An object of this many entries, each a `Key` and its value.
    Object(u32),
    /// A key: its end in the names (it starts where the last one ended).
    Key(u32),
}

impl Skeleton {
    fn of(value: &Value) -> Self {
        let mut made = Self {
            names: String::new(),
            nodes: Vec::new(),
        };
        made.add(value);
        made
    }

    fn add(&mut self, value: &Value) {
        match value {
            Value::Object(map) => protocore::exec::stack::deep(|| {
                self.nodes
                    .push(Bone::Object(u32::try_from(map.len()).unwrap_or(u32::MAX)));
                for (name, item) in map {
                    self.names.push_str(name);
                    self.nodes.push(Bone::Key(
                        u32::try_from(self.names.len()).unwrap_or(u32::MAX),
                    ));
                    self.add(item);
                }
            }),
            Value::Array(items) => protocore::exec::stack::deep(|| {
                self.nodes
                    .push(Bone::List(u32::try_from(items.len()).unwrap_or(u32::MAX)));
                for item in items {
                    self.add(item);
                }
            }),
            _ => self.nodes.push(Bone::Leaf),
        }
    }

    /// The record written out.
    fn written(&self) -> Value {
        let mut at = 0usize;
        let mut from = 0usize;
        self.read(&mut at, &mut from)
    }

    fn read(&self, at: &mut usize, from: &mut usize) -> Value {
        let bone = self.nodes[*at];
        *at += 1;
        match bone {
            Bone::Leaf | Bone::Key(_) => Value::Bool(true),
            Bone::List(count) => protocore::exec::stack::deep(|| {
                let mut items = Vec::with_capacity(count as usize);
                for _ in 0..count {
                    items.push(self.read(at, from));
                }
                Value::Array(items)
            }),
            Bone::Object(count) => protocore::exec::stack::deep(|| {
                let mut map = serde_json::Map::with_capacity(count as usize);
                for _ in 0..count {
                    let Bone::Key(end) = self.nodes[*at] else {
                        break;
                    };
                    *at += 1;
                    let name = self.names[*from..end as usize].to_owned();
                    *from = end as usize;
                    let item = self.read(at, from);
                    map.insert(name, item);
                }
                Value::Object(map)
            }),
        }
    }
}

/// What one keyword of a record written later holds
/// ([`GivenFields::of_keywords_later`]).
#[derive(Debug)]
pub enum LaterField {
    /// The record of the keyword's value, written out.
    Shaped(Value),
    /// A list of models, each by the record it keeps (shared, not copied).
    Models(Vec<GivenFields>),
}

/// What an unwritten record reads as (never reached: a record is written
/// before it is read).
static NO_RECORD: Value = Value::Null;

impl Kept {
    fn value(&self) -> &Value {
        match self {
            Kept::Shaped(value) => value,
            Kept::Flat(names, written) => {
                // Written once; the write takes no lock and runs no Python,
                // and a second writer's value is the same one.
                if written.get().is_none() {
                    let _ = written.set(Value::Object(
                        names
                            .iter()
                            .map(|name| (name.to_string(), Value::Bool(true)))
                            .collect(),
                    ));
                }
                written.get().unwrap_or(&NO_RECORD)
            }
            Kept::Compact(skeleton, written) => {
                if written.get().is_none() {
                    let _ = written.set(skeleton.written());
                }
                written.get().unwrap_or(&NO_RECORD)
            }
            Kept::Later(fields, written) => {
                // As above: no lock, no Python, the same value from any
                // writer.
                if written.get().is_none() {
                    let record = fields
                        .iter()
                        .map(|(name, field)| {
                            let record = match field {
                                LaterField::Shaped(value) => value.clone(),
                                LaterField::Models(models) => Value::Array(
                                    models
                                        .iter()
                                        .map(|given| given.record().cloned().unwrap_or(Value::Null))
                                        .collect(),
                                ),
                            };
                            (name.clone(), record)
                        })
                        .collect();
                    let _ = written.set(Value::Object(record));
                }
                written.get().unwrap_or(&NO_RECORD)
            }
        }
    }
}

impl GivenFields {
    /// No record: nobody supplied this value field by field.
    pub fn unrecorded() -> Self {
        Self(None)
    }

    /// The record a caller's input makes.
    pub fn of(value: Value) -> Self {
        Self(Some(std::sync::Arc::new(Entry::new(Kept::Shaped(value)))))
    }

    /// The record of an input that supplied `names`, each value whole (no
    /// model under any of them).
    pub fn flat(names: Vec<std::borrow::Cow<'static, str>>) -> Self {
        Self(Some(std::sync::Arc::new(Entry::new(Kept::Flat(
            names,
            std::sync::OnceLock::new(),
        )))))
    }

    /// The record the keywords of a constructor call make.
    pub fn from_kwargs(kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        match kwargs {
            Some(dict) => Ok(Self::of(shape_of_py(dict.as_any())?)),
            None => Ok(Self::flat(Vec::new())),
        }
    }

    /// The record the keywords of a constructor call make, `fields` in the
    /// keywords' order, written out when it is first asked for: what
    /// [`from_kwargs`](Self::from_kwargs) writes at once, for keywords one
    /// of which holds so many models that copying their records is the cost
    /// of the call.
    pub fn of_keywords_later(fields: Vec<(String, LaterField)>) -> Self {
        Self(Some(std::sync::Arc::new(Entry::new(Kept::Later(
            fields,
            std::sync::OnceLock::new(),
        )))))
    }

    /// The record of one keyword's value, written out
    /// ([`LaterField::Shaped`]).
    pub fn shape_of(obj: &Bound<'_, PyAny>) -> PyResult<Value> {
        shape_of_py(obj)
    }

    /// The record whatever a validator was handed makes.
    pub fn from_py(obj: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(Self::of(shape_of_py(obj)?))
    }

    /// The record a decoded document makes.
    pub fn from_value(value: &Value) -> Self {
        Self::of(shape_of_value(value))
    }

    /// Add to a record the fields a copy replaced.
    pub fn with(&self, update: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        let Some(update) = update else {
            return Ok(self.clone());
        };
        // A flat record stays flat under an update of whole values.
        if let Some(Kept::Flat(names, _)) = self.0.as_deref().and_then(Entry::own)
            && update.iter().all(|(key, value)| {
                key.is_instance_of::<pyo3::types::PyString>()
                    && (value.is_none()
                        || value.is_instance_of::<pyo3::types::PyString>()
                        || value.is_instance_of::<pyo3::types::PyBool>()
                        || value.is_instance_of::<pyo3::types::PyInt>()
                        || value.is_instance_of::<PyFloat>())
            })
        {
            let mut names = names.clone();
            for key in update.keys() {
                let key: String = key.extract()?;
                if !names.iter().any(|name| *name == key) {
                    names.push(std::borrow::Cow::Owned(key));
                }
            }
            return Ok(Self::flat(names));
        }
        let Some(Value::Object(base)) = self.record().cloned() else {
            return Ok(self.clone());
        };
        let mut base = base;
        if let Value::Object(added) = shape_of_py(update.as_any())? {
            for (key, value) in added {
                base.insert(key, value);
            }
        }
        Ok(Self::of(Value::Object(base)))
    }

    fn record(&self) -> Option<&Value> {
        let entry = self.0.as_deref()?;
        if let Some(under) = entry.under.get()
            && let Some(found) = under.record()
        {
            return Some(found);
        }
        Some(entry.kept.value())
    }

    /// Say that this is the record of a model made as a field of the one
    /// `parent` is the record of, at `path`: it reads as what `parent`
    /// holds there when it holds a record of a model there. Once: the first
    /// place stands.
    pub fn redirect_under(&self, parent: &GivenFields, path: Vec<Down>) {
        if let Some(entry) = self.0.as_deref()
            && parent.is_recorded()
        {
            let _ = entry.under.set(Box::new(Under {
                parent: parent.clone(),
                path,
                found: std::sync::OnceLock::new(),
            }));
        }
    }

    /// The record itself (`None`: no record was kept).
    pub fn record_value(&self) -> Option<&Value> {
        self.record()
    }

    /// Whether a record of the supplied fields was kept.
    pub fn is_recorded(&self) -> bool {
        self.0.is_some()
    }

    /// Whether the record says a caller supplied `name` (no when no record
    /// was kept).
    pub fn names_field(&self, name: &str) -> bool {
        match self.0.as_deref().map(|entry| (entry, entry.own())) {
            None => false,
            Some((_, Some(Kept::Flat(names, _)))) => names.iter().any(|known| known == name),
            Some((_, Some(Kept::Later(fields, written)))) if written.get().is_none() => {
                fields.iter().any(|(known, _)| known == name)
            }
            Some(_) => {
                matches!(self.record(), Some(Value::Object(fields)) if fields.contains_key(name))
            }
        }
    }

    /// `model_fields_set`: the names the record says a caller supplied (none
    /// when no record was kept).
    pub fn names(&self) -> Vec<String> {
        if let Some(Kept::Flat(names, _)) = self.0.as_deref().and_then(Entry::own) {
            return names.iter().map(|name| name.to_string()).collect();
        }
        // The names of a record written later are its keywords, in the
        // order the record lists them; nothing under them is written out.
        if let Some(Kept::Later(fields, written)) = self.0.as_deref().and_then(Entry::own)
            && written.get().is_none()
        {
            let keys: serde_json::Map<String, Value> = fields
                .iter()
                .map(|(name, _)| (name.clone(), Value::Null))
                .collect();
            return keys.keys().cloned().collect();
        }
        match self.record() {
            Some(Value::Object(fields)) => fields.keys().cloned().collect(),
            _ => Vec::new(),
        }
    }
}

/// The keywords that ask a model for its own record, built once.
static UNSET_ONLY: pyo3::sync::PyOnceLock<Py<PyDict>> = pyo3::sync::PyOnceLock::new();

fn unset_only(py: Python<'_>) -> PyResult<&Bound<'_, PyDict>> {
    Ok(UNSET_ONLY
        .get_or_try_init(py, || -> PyResult<Py<PyDict>> {
            let kwargs = PyDict::new(py);
            kwargs.set_item("exclude_unset", true)?;
            kwargs.set_item("mode", "json")?;
            Ok(kwargs.unbind())
        })?
        .bind(py))
}

/// Read the record a Python value makes of what was supplied under it.
fn shape_of_py(obj: &Bound<'_, PyAny>) -> PyResult<Value> {
    shape_of_py_at(obj, 0)
}

/// [`shape_of_py`] `depth` containers down. Below
/// [`MAX_DATA_NESTING_DEPTH`] containers the record says the value was
/// supplied whole: the walk is the first thing a constructor does with what
/// it was handed, before any validator could refuse a payload nested past
/// the bound by name, and a record that deep would only ever be read for a
/// model nested inside it.
fn shape_of_py_at(obj: &Bound<'_, PyAny>, depth: usize) -> PyResult<Value> {
    // A scalar has nothing under it, and is much the commonest thing a caller
    // hands over, so it is answered before anything is looked up on it.
    if obj.is_none()
        || obj.is_instance_of::<pyo3::types::PyString>()
        || obj.is_instance_of::<pyo3::types::PyBool>()
        || obj.is_instance_of::<pyo3::types::PyInt>()
        || obj.is_instance_of::<PyFloat>()
    {
        return Ok(Value::Bool(true));
    }
    if depth >= MAX_DATA_NESTING_DEPTH {
        return Ok(Value::Bool(true));
    }
    crate::rt::depth::level(obj.py(), c" while reading what was supplied", || {
        if let Ok(dict) = obj.cast::<PyDict>() {
            let mut map = serde_json::Map::new();
            for (key, value) in dict.iter() {
                map.insert(
                    key.str()?.to_string_lossy().into_owned(),
                    shape_of_py_at(&value, depth + 1)?,
                );
            }
            return Ok(Value::Object(map));
        }
        if obj.is_instance_of::<PyList>() || obj.is_instance_of::<PyTuple>() {
            let mut items = Vec::new();
            for item in obj.try_iter()? {
                items.push(shape_of_py_at(&item?, depth + 1)?);
            }
            return Ok(Value::Array(items));
        }
        // A model keeps its own record; read it by asking the model what a caller
        // left unset, which is the record itself.
        if let Some(read) =
            crate::types::model::native_read(obj, crate::types::model::NativePart::Record)
        {
            return read;
        }
        if obj.hasattr("model_dump")? {
            let kwargs = unset_only(obj.py())?;
            return while_reading_back(|| match obj.call_method("model_dump", (), Some(kwargs)) {
                Ok(dumped) => shape_of_py_at(&dumped, depth + 1),
                Err(_) => Ok(Value::Null),
            });
        }
        Ok(Value::Bool(true))
    })
}

/// Whether one constructor argument was supplied, and in what shape.
///
/// A binding's constructor takes its arguments already typed, so what it can
/// still see is whether an optional one arrived at all and, for one that
/// carries a model or a mapping, what that value records for itself.
pub trait Supplied {
    fn supplied(&self) -> PyResult<Option<Value>>;
}

macro_rules! supplied_scalar {
    ($($ty:ty),* $(,)?) => {
        $(
            impl Supplied for $ty {
                fn supplied(&self) -> PyResult<Option<Value>> {
                    Ok(Some(Value::Bool(true)))
                }
            }
        )*
    };
}

supplied_scalar!(
    String, bool, i8, i16, i32, i64, u8, u16, u32, u64, usize, f32, f64
);

impl<T: Supplied> Supplied for Option<T> {
    fn supplied(&self) -> PyResult<Option<Value>> {
        match self {
            Some(value) => value.supplied(),
            None => Ok(None),
        }
    }
}

impl<T> Supplied for Vec<T> {
    fn supplied(&self) -> PyResult<Option<Value>> {
        Ok(Some(Value::Bool(true)))
    }
}

impl Supplied for Bound<'_, PyAny> {
    fn supplied(&self) -> PyResult<Option<Value>> {
        if self.is_none() {
            Ok(None)
        } else {
            Ok(Some(shape_of_py(self)?))
        }
    }
}

/// The record a constructor's named arguments and extra keywords make.
pub fn given_fields(
    named: &[(&str, &dyn Supplied)],
    kwargs: Option<&Bound<'_, PyDict>>,
) -> PyResult<GivenFields> {
    let mut map = serde_json::Map::new();
    for (name, value) in named {
        if let Some(shape) = value.supplied()? {
            map.insert((*name).to_string(), shape);
        }
    }
    if let Some(kwargs) = kwargs
        && let Value::Object(extra) = shape_of_py(kwargs.as_any())?
    {
        for (key, value) in extra {
            map.insert(key, value);
        }
    }
    Ok(GivenFields::of(Value::Object(map)))
}

/// The record positional and keyword arguments make, read in field order.
pub fn given_positional(
    fields: &[&str],
    args: &Bound<'_, PyTuple>,
    kwargs: Option<&Bound<'_, PyDict>>,
) -> PyResult<GivenFields> {
    let mut map = serde_json::Map::new();
    for (index, name) in fields.iter().enumerate() {
        if index < args.len() {
            map.insert((*name).to_string(), shape_of_py(&args.get_item(index)?)?);
        }
    }
    if let Some(kwargs) = kwargs
        && let Value::Object(extra) = shape_of_py(kwargs.as_any())?
    {
        for (key, value) in extra {
            map.insert(key, value);
        }
    }
    Ok(GivenFields::of(Value::Object(map)))
}

fn shape_of_value(value: &Value) -> Value {
    protocore::exec::stack::deep(|| match value {
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), shape_of_value(v)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(shape_of_value).collect()),
        _ => Value::Bool(true),
    })
}

fn unrecorded_error() -> PyErr {
    pyo3::exceptions::PyNotImplementedError::new_err(
        "exclude_unset has no answer for a value the runtime built: a native model \
         carries no record of what a caller supplied unless a caller built it",
    )
}

// ---- turning a dump request into deletions ------------------------------

/// Where a value sits inside a dump.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Seg {
    Key(String),
    Index(usize),
}

/// Fields serde carries as a variant tag and the reference declares as an
/// ordinary field with a fixed default.
///
/// A block's `kind` picks the variant on the way in, so it can never read back
/// as anything but the value the reference's default for that block pins it to
/// — which makes it a field sitting at its default, and a dump that leaves
/// defaults out leaves it out. Serde cannot decode the block without the tag,
/// so the probe that measures every other field against its default has to be
/// told about this one.
const VARIANT_TAGS: [(&str, &str); 6] = [
    ("ContentBlock", "kind"),
    ("TextBlock", "kind"),
    ("ThinkingBlock", "kind"),
    ("ImageRefBlock", "kind"),
    ("ToolUseBlock", "kind"),
    ("ToolResultBlock", "kind"),
];

/// Fields the reference validates the default of before storing it.
///
/// Validating a mapping's default leaves the stored value a different object
/// from the default it was built out of, so the two never compare equal and
/// the field is never left out as one sitting at its default. Only the two
/// mappings the verification contracts declare that way behave like this.
const VALIDATED_DEFAULTS: [(&str, &str); 2] = [
    ("RequirementsManifest", "requirements"),
    ("EvidenceRecord", "metadata"),
];

/// The models that declare fields with a serialiser of their own
/// (`serialized = [...]` of the model base), by name. Read without a lock;
/// a class adds its entry once, when it is made.
type SerializedFields = Vec<(&'static str, &'static [&'static str])>;

static SERIALIZED: arc_swap::ArcSwapOption<SerializedFields> =
    arc_swap::ArcSwapOption::const_empty();

/// Record that `model` has a serialiser over each of `fields`.
pub fn register_serialized(model: &'static str, fields: &'static [&'static str]) {
    if fields.is_empty() {
        return;
    }
    SERIALIZED.rcu(|held| {
        let mut all: SerializedFields = held.as_deref().cloned().unwrap_or_default();
        if !all.iter().any(|(known, _)| *known == model) {
            all.push((model, fields));
        }
        Some(std::sync::Arc::new(all))
    });
}

/// Whether a serialiser is declared over `name` of `model`: pydantic measures
/// no such field against its default, at any depth of a dump.
fn is_serialized(model: Option<&str>, name: &str) -> bool {
    let Some(model) = model else {
        return false;
    };
    SERIALIZED.load().as_deref().is_some_and(|all| {
        all.iter()
            .any(|(known, fields)| *known == model && fields.contains(&name))
    })
}

fn is_validated_default(model: Option<&'static str>, name: &str) -> bool {
    let Some(model) = model else {
        return false;
    };
    VALIDATED_DEFAULTS
        .iter()
        .any(|(owner, field)| *owner == model && *field == name)
}

fn is_variant_tag(model: Option<&'static str>, name: &str) -> bool {
    let Some(model) = model else {
        return false;
    };
    VARIANT_TAGS
        .iter()
        .any(|(owner, field)| *owner == model && *field == name)
}

/// What a dump request comes to: the entries to delete, and where.
#[derive(Debug, Default, Clone)]
pub struct DumpPlan {
    drop_keys: Vec<String>,
    drop_indices: Vec<usize>,
    keys: Vec<(String, DumpPlan)>,
    indices: Vec<(usize, DumpPlan)>,
}

impl DumpPlan {
    fn is_empty(&self) -> bool {
        self.drop_keys.is_empty()
            && self.drop_indices.is_empty()
            && self.keys.is_empty()
            && self.indices.is_empty()
    }
}

/// What a model's fields hold when nobody supplies them.
///
/// A native model keeps no table of its own defaults; serde does, in the
/// attributes that let a field be absent from a document. So a field is
/// measured against its default by taking it out of the dump and reading the
/// value back: what comes back in its place is what the field defaults to, and
/// a field that cannot be taken out is one the reference declares as required,
/// which has no default to be equal to.
struct DefaultProbe<T> {
    full: Value,
    stated: Option<Value>,
    /// The defaults a rebuild made the dumped class's, by field, as the
    /// class's dump of each writes it: the top level is measured against
    /// these, not against what serde's attributes fill in.
    rebuilt: Option<serde_json::Map<String, Value>>,
    /// The defaults of the native models nested in the dumped one, as its
    /// schema holds them (`RebuiltDefaults::nested`), by model.
    nested: Vec<(String, Vec<(String, Value)>)>,
    subject: std::marker::PhantomData<T>,
}

/// The defaults a dump with `exclude_defaults=True` measures against where a
/// rebuild changed them.
#[derive(Default)]
pub struct RebuiltDefaults {
    /// The dumped class's own (field, the default's JSON).
    pub top: Vec<(String, Value)>,
    /// The native models nested in it, with the defaults of each that the
    /// dumped class's schema was made with: the schema embeds the nested
    /// class's as they were when the dumped class was made or rebuilt, so a
    /// rebuild of the nested class afterwards is not seen by it.
    pub nested: Vec<(String, Vec<(String, Value)>)>,
}

thread_local! {
    /// The defaults a rebuild made the class's whose dump runs on this
    /// thread now (`with_rebuilt_defaults`), taken by the first plan the dump
    /// makes: the plan of its own top level, never a nested model's.
    static REBUILT_DEFAULTS: std::cell::RefCell<Option<RebuiltDefaults>> =
        const { std::cell::RefCell::new(None) };
}

/// Run `dump` with `defaults` as the defaults its `exclude_defaults` is
/// measured against.
pub fn with_rebuilt_defaults<R>(defaults: Option<RebuiltDefaults>, dump: impl FnOnce() -> R) -> R {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            REBUILT_DEFAULTS.with(|held| held.borrow_mut().take());
        }
    }
    if defaults.is_none() {
        return dump();
    }
    REBUILT_DEFAULTS.with(|held| *held.borrow_mut() = defaults);
    let _reset = Reset;
    dump()
}

fn entry_at<'a>(value: &'a Value, path: &[Seg]) -> Option<&'a Value> {
    let mut here = value;
    for seg in path {
        here = match (here, seg) {
            (Value::Object(map), Seg::Key(key)) => map.get(key)?,
            (Value::Array(items), Seg::Index(index)) => items.get(*index)?,
            _ => return None,
        };
    }
    Some(here)
}

fn entry_at_mut<'a>(value: &'a mut Value, path: &[Seg]) -> Option<&'a mut Value> {
    let mut here = value;
    for seg in path {
        here = match (here, seg) {
            (Value::Object(map), Seg::Key(key)) => map.get_mut(key)?,
            (Value::Array(items), Seg::Index(index)) => items.get_mut(*index)?,
            _ => return None,
        };
    }
    Some(here)
}

fn take_field(value: &mut Value, path: &[Seg], name: &str) -> bool {
    match entry_at_mut(value, path) {
        Some(Value::Object(map)) => map.shift_remove(name).is_some(),
        _ => false,
    }
}

fn field_at<'a>(value: &'a Value, path: &[Seg], name: &str) -> Option<&'a Value> {
    match entry_at(value, path) {
        Some(Value::Object(map)) => map.get(name),
        _ => None,
    }
}

impl<T: Serialize + DeserializeOwned> DefaultProbe<T> {
    fn new(inner: &T, stated: Option<Value>, rebuilt: Option<RebuiltDefaults>) -> PyResult<Self> {
        let mut probe = Self {
            full: dump_value(inner)?,
            stated,
            rebuilt: None,
            nested: Vec::new(),
            subject: std::marker::PhantomData,
        };
        if let Some(rebuilt) = rebuilt {
            if !rebuilt.top.is_empty() {
                probe.rebuilt = Some(probe.as_written(&[], &rebuilt.top)?);
            }
            probe.nested = rebuilt.nested;
        }
        Ok(probe)
    }

    /// The defaults the dumped class's schema holds for the native model
    /// nested at `path`, if a rebuild changed any.
    fn nested_written(
        &self,
        path: &[Seg],
        model: &str,
    ) -> Option<PyResult<serde_json::Map<String, Value>>> {
        let (_, defaults) = self.nested.iter().find(|(known, _)| known == model)?;
        Some(self.as_written(path, defaults))
    }

    /// Each rebuilt default as the model at `path` writes it: put in place of
    /// the field's value and read back, so it is measured as the field's own
    /// dump is written (a member of an enumeration as its value, a moment
    /// as its text).
    fn as_written(
        &self,
        path: &[Seg],
        rebuilt: &[(String, Value)],
    ) -> PyResult<serde_json::Map<String, Value>> {
        let mut candidate = self.full.clone();
        if let Some(Value::Object(map)) = entry_at_mut(&mut candidate, path) {
            for (name, value) in rebuilt {
                map.insert(name.clone(), value.clone());
            }
        }
        let names: Vec<&str> = rebuilt.iter().map(|(name, _)| name.as_str()).collect();
        let read = self.read_back(&candidate);
        let Some(Value::Object(read)) = read.as_ref().and_then(|read| entry_at(read, path)) else {
            crate::surface::unbuilt::note_unbuilt_hit();
            return Err(crate::surface::unbuilt::UnbuiltError::new_err(format!(
                "a dump with exclude_defaults=True measuring {} against the default a rebuild made the class's is not \
                 built: the native model cannot hold that default (area types)",
                names.join(", ")
            )));
        };
        Ok(names
            .iter()
            .filter_map(|name| {
                read.get(*name)
                    .map(|value| ((*name).to_string(), value.clone()))
            })
            .collect())
    }

    fn read_back(&self, candidate: &Value) -> Option<Value> {
        protocore::exec::stack::deep(|| {
            let decoded: T = serde_json::from_value(candidate.clone()).ok()?;
            serde_json::to_value(&decoded).ok()
        })
    }

    /// What each of one model's fields defaults to, and nothing where the
    /// field has no default.
    fn defaults_at(
        &self,
        path: &[Seg],
        names: &[String],
        rebuilt: Option<&serde_json::Map<String, Value>>,
    ) -> HashMap<String, Option<Value>> {
        let mut out: HashMap<String, Option<Value>> = HashMap::new();
        let mut names: Vec<String> = names.to_vec();
        // A model whose class a rebuild changed a default of (the dumped
        // class at the top, a nested one as the schema holds it) is measured
        // against that default.
        if let Some(rebuilt) = rebuilt {
            names.retain(|name| match rebuilt.get(name) {
                Some(value) => {
                    out.insert(name.clone(), Some(value.clone()));
                    false
                }
                None => true,
            });
        }
        // A model that states its own defaults is taken at its word; the probe
        // only answers for what it leaves unsaid.
        if let Some(stated) = &self.stated {
            names.retain(|name| match field_at(stated, path, name) {
                Some(value) => {
                    out.insert(name.clone(), Some(value.clone()));
                    false
                }
                None => true,
            });
        }
        if names.is_empty() {
            return out;
        }
        let names = &names[..];
        let mut candidate = self.full.clone();
        let mut took_all = true;
        for name in names {
            if !take_field(&mut candidate, path, name) {
                took_all = false;
            }
        }
        if took_all && let Some(read) = self.read_back(&candidate) {
            for name in names {
                out.insert(name.clone(), field_at(&read, path, name).cloned());
            }
            return out;
        }
        for name in names {
            let mut one = self.full.clone();
            if !take_field(&mut one, path, name) {
                out.insert(name.clone(), None);
                continue;
            }
            let default = self
                .read_back(&one)
                .and_then(|read| field_at(&read, path, name).cloned());
            out.insert(name.clone(), default);
        }
        out
    }
}

/// The dump a tree holds, as plain JSON.
fn node_value(node: &Node) -> Value {
    protocore::exec::stack::deep(|| match node {
        Node::Leaf(value) => value.clone(),
        Node::Seq(items) => Value::Array(items.iter().map(node_value).collect()),
        Node::Map(entries) | Node::Struct(_, entries) => Value::Object(
            entries
                .iter()
                .map(|(key, child)| (key.clone(), node_value(child)))
                .collect(),
        ),
    })
}

/// A selection that reaches no further is no restriction on what is under it.
fn narrow(sel: &Sel) -> Option<&Sel> {
    match sel {
        Sel::All => None,
        Sel::Keys(_) => Some(sel),
    }
}

/// What a record of supplied fields says about one entry under it.
///
/// Nothing means the value was supplied whole and nothing under it is filtered.
fn given_child<'a>(given: Option<&'a Value>, seg: &Seg) -> PyResult<Option<&'a Value>> {
    let Some(given) = given else {
        return Ok(None);
    };
    match (given, seg) {
        (Value::Object(map), Seg::Key(key)) => Ok(map.get(key)),
        (Value::Array(items), Seg::Index(index)) => Ok(items.get(*index)),
        (Value::Null, _) => Err(unrecorded_error()),
        _ => Ok(None),
    }
}

struct PlanContext<'a, T> {
    opts: &'a DumpOptions,
    probe: Option<DefaultProbe<T>>,
    /// The fields a declared serialiser has something to say about.
    respelled: &'a [String],
}

fn build_plan<T: Serialize + DeserializeOwned>(
    ctx: &PlanContext<'_, T>,
    node: &Node,
    path: &mut Vec<Seg>,
    include: Option<&Sel>,
    exclude: Option<&Sel>,
    given: Option<&Value>,
) -> PyResult<DumpPlan> {
    protocore::exec::stack::grow(|| {
        let mut plan = DumpPlan::default();
        match node {
            Node::Leaf(_) => Ok(plan),
            Node::Seq(items) => {
                let len = items.len();
                for (index, child) in items.iter().enumerate() {
                    let inc = match include {
                        None => Some(Sel::All),
                        Some(sel) => sel.for_index(index, len),
                    };
                    let Some(inc) = inc else {
                        plan.drop_indices.push(index);
                        continue;
                    };
                    let exc = exclude.and_then(|sel| sel.for_index(index, len));
                    if exc.as_ref() == Some(&Sel::All) {
                        plan.drop_indices.push(index);
                        continue;
                    }
                    let seg = Seg::Index(index);
                    let child_given = given_child(given, &seg)?;
                    path.push(seg);
                    let sub = build_plan(
                        ctx,
                        child,
                        path,
                        narrow(&inc),
                        exc.as_ref().and_then(narrow),
                        child_given,
                    );
                    path.pop();
                    let sub = sub?;
                    if !sub.is_empty() {
                        plan.indices.push((index, sub));
                    }
                }
                Ok(plan)
            }
            _ => {
                let Some((entries, model)) = node.entries() else {
                    return Ok(plan);
                };
                let is_model = model.is_some();
                if is_model && ctx.opts.exclude_unset && matches!(given, Some(Value::Null)) {
                    return Err(unrecorded_error());
                }
                // A computed field is in the dump without being a field: nobody
                // sets it and it has no default, so only the selections and
                // `exclude_none` reach it.
                let declared = model
                    .map(crate::types::model_meta::declared)
                    .unwrap_or_default();
                let computed = |name: &str| {
                    !declared.is_empty() && !declared.iter().any(|(f, _, _)| *f == name)
                };
                let names: Vec<String> = entries
                    .iter()
                    .map(|(key, _)| key.clone())
                    .filter(|key| !computed(key))
                    .collect();
                let defaults = match (is_model, ctx.opts.exclude_defaults, &ctx.probe) {
                    (true, true, Some(probe)) => {
                        let nested = match (path.is_empty(), model) {
                            (false, Some(model)) => {
                                probe.nested_written(path, model).transpose()?
                            }
                            _ => None,
                        };
                        let here = if path.is_empty() {
                            probe.rebuilt.as_ref()
                        } else {
                            nested.as_ref()
                        };
                        Some(probe.defaults_at(path, &names, here))
                    }
                    _ => None,
                };
                for (name, child) in entries {
                    if is_model && ctx.opts.omit_computed && computed(name) {
                        plan.drop_keys.push(name.clone());
                        continue;
                    }
                    if is_model
                        && matches!(child, Node::Seq(_))
                        && declared.iter().any(|(f, annotation, _)| {
                            *f == name && is_abstract_sequence(annotation)
                        })
                        && [include, exclude].iter().any(|sel| {
                            sel.and_then(|sel| sel.for_name(name))
                                .is_some_and(|sel| sel.has_negative_index())
                        })
                    {
                        return Err(serialization_error(
                            "Error calling function `serialize_sequence_via_list`: ValueError: \
                         Negative indices cannot be used to exclude items on unsized iterables",
                            ctx.opts.document,
                        ));
                    }
                    let inc = match include {
                        None => Some(Sel::All),
                        Some(sel) => sel.for_name(name),
                    };
                    let Some(inc) = inc else {
                        plan.drop_keys.push(name.clone());
                        continue;
                    };
                    let exc = exclude.and_then(|sel| sel.for_name(name));
                    if exc.as_ref() == Some(&Sel::All) {
                        plan.drop_keys.push(name.clone());
                        continue;
                    }
                    if is_model && ctx.opts.exclude_none && matches!(child, Node::Leaf(Value::Null))
                    {
                        plan.drop_keys.push(name.clone());
                        continue;
                    }
                    if is_model
                        && ctx.opts.exclude_unset
                        && !computed(name)
                        && matches!(given, Some(Value::Object(map)) if !map.contains_key(name))
                    {
                        plan.drop_keys.push(name.clone());
                        continue;
                    }
                    if ctx.opts.exclude_defaults && is_variant_tag(model, name) {
                        plan.drop_keys.push(name.clone());
                        continue;
                    }
                    // A field a serialiser respells is written out whatever it
                    // holds: what a default is measured against is the model's own
                    // value, and the serialiser is what decides the answer.
                    if let Some(defaults) = &defaults
                        && !computed(name)
                        && !is_validated_default(model, name)
                        && !is_serialized(model, name)
                        && !(path.is_empty() && ctx.respelled.iter().any(|field| field == name))
                        && matches!(defaults.get(name), Some(Some(value)) if *value == node_value(child))
                    {
                        plan.drop_keys.push(name.clone());
                        continue;
                    }
                    let seg = Seg::Key(name.clone());
                    let child_given = given_child(given, &seg)?;
                    path.push(seg);
                    let sub = build_plan(
                        ctx,
                        child,
                        path,
                        narrow(&inc),
                        exc.as_ref().and_then(narrow),
                        child_given,
                    );
                    path.pop();
                    let sub = sub?;
                    if !sub.is_empty() {
                        plan.keys.push((name.clone(), sub));
                    }
                }
                Ok(plan)
            }
        }
    })
}

// ---- carrying the deletions out -----------------------------------------

fn apply_plan_py(py: Python<'_>, obj: Py<PyAny>, plan: &DumpPlan) -> PyResult<Py<PyAny>> {
    crate::rt::depth::level(py, c" while writing a dump", || {
        if plan.is_empty() {
            return Ok(obj);
        }
        let bound = obj.bind(py);
        if let Ok(dict) = bound.cast::<PyDict>() {
            for key in &plan.drop_keys {
                if dict.contains(key.as_str())? {
                    dict.del_item(key.as_str())?;
                }
            }
            for (key, sub) in &plan.keys {
                if let Some(child) = dict.get_item(key.as_str())? {
                    dict.set_item(key.as_str(), apply_plan_py(py, child.unbind(), sub)?)?;
                }
            }
            return Ok(obj);
        }
        if let Ok(list) = bound.cast::<PyList>() {
            let mut kept: Vec<Py<PyAny>> = Vec::with_capacity(list.len());
            for (index, item) in list.iter().enumerate() {
                if plan.drop_indices.contains(&index) {
                    continue;
                }
                let item = match plan.indices.iter().find(|(i, _)| *i == index) {
                    Some((_, sub)) => apply_plan_py(py, item.unbind(), sub)?,
                    None => item.unbind(),
                };
                kept.push(item);
            }
            return Ok(PyList::new(py, kept)?.unbind().into_any());
        }
        Ok(obj)
    })
}

fn apply_plan_value(value: Value, plan: &DumpPlan) -> Value {
    protocore::exec::stack::deep(|| {
        if plan.is_empty() {
            return value;
        }
        match value {
            Value::Object(map) => {
                let mut kept = serde_json::Map::new();
                for (key, child) in map {
                    if plan.drop_keys.contains(&key) {
                        continue;
                    }
                    let child = match plan.keys.iter().find(|(name, _)| *name == key) {
                        Some((_, sub)) => apply_plan_value(child, sub),
                        None => child,
                    };
                    kept.insert(key, child);
                }
                Value::Object(kept)
            }
            Value::Array(items) => Value::Array(
                items
                    .into_iter()
                    .enumerate()
                    .filter(|(index, _)| !plan.drop_indices.contains(index))
                    .map(
                        |(index, item)| match plan.indices.iter().find(|(i, _)| *i == index) {
                            Some((_, sub)) => apply_plan_value(item, sub),
                            None => item,
                        },
                    )
                    .collect(),
            ),
            other => other,
        }
    })
}

// ---- what a class written in Python says about a field ------------------

/// The instance a dump was asked of, where the class it was built as is not
/// one of this package's own.
///
/// An extension type has no class body, so nothing can be declared over a
/// model built as one of this package's classes and there is nothing here to
/// read. A class written in Python around one is where a decorator can be
/// written, and that is the instance a dump has to consult.
pub fn written_in_python<'py, C: PyClass>(slf: &PyRef<'py, C>) -> Option<Bound<'py, PyAny>> {
    let obj = slf
        .into_pyobject(slf.py())
        .unwrap_or_else(|never| match never {})
        .to_owned();
    match obj.as_any().is_exact_instance_of::<C>() {
        true => None,
        false => Some(obj.into_any()),
    }
}

/// When a declared serialiser runs.
#[derive(Clone, Copy)]
enum WhenUsed {
    Always,
    UnlessNone,
    Json,
    JsonUnlessNone,
}

impl WhenUsed {
    fn read(text: &str) -> Self {
        match text {
            "unless-none" => Self::UnlessNone,
            "json" => Self::Json,
            "json-unless-none" => Self::JsonUnlessNone,
            _ => Self::Always,
        }
    }

    fn runs(self, json: bool, nothing: bool) -> bool {
        let in_this_mode = match self {
            Self::Always | Self::UnlessNone => true,
            Self::Json | Self::JsonUnlessNone => json,
        };
        let skips_nothing = matches!(self, Self::UnlessNone | Self::JsonUnlessNone);
        in_this_mode && !(skips_nothing && nothing)
    }
}

/// One serialiser a class written in Python declares over a model's fields.
struct DeclaredSerializer {
    /// The name that class holds the decorator under.
    attr: String,
    /// The fields it was named with; `*` stands for every one of them.
    fields: Vec<String>,
    /// A wrapping serialiser is also handed what the model would have written.
    wrap: bool,
    when_used: WhenUsed,
}

/// What a wrapping serialiser calls to have a value written the way the model
/// writes it.
///
/// The field's own value is answered with the dump already made of it. Anything
/// else is written the way data is written, which is the most that can be said
/// about a value the model does not hold.
#[pyclass(frozen)]
struct WrittenBy {
    value: Py<PyAny>,
    written: Py<PyAny>,
    json: bool,
}

crate::gc::gc_class!(WrittenBy {
    traverse: [value, written]
});

#[pymethods]
impl WrittenBy {
    fn __call__(&self, py: Python<'_>, value: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        if value.is(self.value.bind(py)) {
            return Ok(self.written.clone_ref(py));
        }
        if self.json {
            return json_to_py(py, &py_to_value(value)?);
        }
        Ok(value.clone().unbind())
    }
}

/// What a serialiser that asks is told about the dump it is running inside.
///
/// pydantic hands its serialisers an object of its own here, built by the
/// machinery that drives them, and nothing outside pydantic can build one.
/// This answers the same questions about the dump actually being made.
#[pyclass(frozen, name = "SerializationInfo")]
struct AskedFor {
    #[pyo3(get)]
    field_name: String,
    #[pyo3(get)]
    mode: String,
    #[pyo3(get)]
    exclude_unset: bool,
    #[pyo3(get)]
    exclude_defaults: bool,
    #[pyo3(get)]
    exclude_none: bool,
    asked: Option<Py<PyDict>>,
}

crate::gc::gc_class!(AskedFor { traverse: [asked] });

/// Whether the installed Pydantic is 2.14 or later (read once).
fn pydantic_from_2_14(py: Python<'_>) -> PyResult<bool> {
    static FROM_2_14: pyo3::sync::PyOnceLock<bool> = pyo3::sync::PyOnceLock::new();
    FROM_2_14
        .get_or_try_init(py, || {
            let version: String = py.import("pydantic")?.getattr("VERSION")?.extract()?;
            let mut parts = version.split('.').map(|part| {
                part.chars()
                    .take_while(char::is_ascii_digit)
                    .collect::<String>()
                    .parse::<u32>()
                    .unwrap_or(0)
            });
            let (major, minor) = (parts.next().unwrap_or(0), parts.next().unwrap_or(0));
            Ok((major, minor) >= (2, 14))
        })
        .copied()
}

#[pymethods]
impl AskedFor {
    fn mode_is_json(&self) -> bool {
        self.mode == "json"
    }

    /// Naming is unasked for until a caller asks for it, and stays unanswered
    /// rather than answered `False`, which is a different thing to say.
    #[getter]
    fn by_alias(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.given(py, "by_alias")
    }

    #[getter]
    fn round_trip(&self, py: Python<'_>) -> PyResult<bool> {
        self.stated(py, "round_trip")
    }

    #[getter]
    fn serialize_as_any(&self, py: Python<'_>) -> PyResult<bool> {
        self.stated(py, "serialize_as_any")
    }

    /// Up to Pydantic 2.13 a round trip leaves the computed fields out of
    /// what the field's serialiser is inside, and says so here; from 2.14
    /// only a caller's `exclude_computed_fields` does.
    #[getter]
    fn exclude_computed_fields(&self, py: Python<'_>) -> PyResult<bool> {
        Ok(self.stated(py, "exclude_computed_fields")?
            || (self.stated(py, "round_trip")? && !pydantic_from_2_14(py)?))
    }

    #[getter]
    fn polymorphic_serialization(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.given(py, "polymorphic_serialization")
    }

    /// Pydantic's text of the object.
    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        let repr =
            |value: Py<PyAny>| -> PyResult<String> { Ok(value.bind(py).repr()?.to_string()) };
        let flag = |value: bool| if value { "True" } else { "False" };
        Ok(format!(
            "SerializationInfo(include=None, exclude=None, context={}, mode={}, by_alias={}, \
             exclude_unset={}, exclude_defaults={}, exclude_none={}, exclude_computed_fields={}, \
             round_trip={}, serialize_as_any={})",
            repr(self.given(py, "context")?)?,
            repr(
                pyo3::types::PyString::new(py, &self.mode)
                    .into_any()
                    .unbind()
            )?,
            flag(self.stated(py, "by_alias")?),
            flag(self.exclude_unset),
            flag(self.exclude_defaults),
            flag(self.exclude_none),
            flag(self.exclude_computed_fields(py)?),
            flag(self.stated(py, "round_trip")?),
            flag(self.stated(py, "serialize_as_any")?),
        ))
    }

    /// What a caller selected is stated about the model, not about one field
    /// of it, so a field serialiser is told nothing here.
    #[getter]
    fn include(&self, py: Python<'_>) -> Py<PyAny> {
        py.None()
    }

    #[getter]
    fn exclude(&self, py: Python<'_>) -> Py<PyAny> {
        py.None()
    }

    #[getter]
    fn context(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.given(py, "context")
    }
}

impl AskedFor {
    /// One keyword as the caller wrote it, or nothing where it was not written.
    fn given(&self, py: Python<'_>, name: &str) -> PyResult<Py<PyAny>> {
        let Some(asked) = &self.asked else {
            return Ok(py.None());
        };
        Ok(match asked.bind(py).get_item(name)? {
            Some(value) => value.unbind(),
            None => py.None(),
        })
    }

    fn stated(&self, py: Python<'_>, name: &str) -> PyResult<bool> {
        let Some(asked) = &self.asked else {
            return Ok(false);
        };
        match asked.bind(py).get_item(name)? {
            Some(value) => value.is_truthy(),
            None => Ok(false),
        }
    }
}

/// The field serialisers a class written in Python declares over a model.
///
/// pydantic's decorator leaves a proxy in the declaring class's own dictionary,
/// carrying the fields it was named with and how it means to be called, and
/// that is what is read here. Reading it there rather than out of
/// `__pydantic_decorators__` is what makes it run at all: that record is
/// assembled by pydantic's own metaclass, and a class deriving from an
/// extension type never goes through one.
fn declared_serializers(obj: &Bound<'_, PyAny>) -> PyResult<Vec<DeclaredSerializer>> {
    let mut declared: Vec<DeclaredSerializer> = Vec::new();
    let classes: Vec<Bound<'_, PyAny>> = obj
        .get_type()
        .getattr("__mro__")?
        .try_iter()?
        .collect::<PyResult<_>>()?;
    // A class declares over what it derives from, so the bases are read first
    // and a name written again further down replaces the one written above it.
    for class in classes.iter().rev() {
        let Ok(namespace) = class.getattr("__dict__") else {
            continue;
        };
        let Ok(items) = namespace.call_method0("items") else {
            continue;
        };
        for item in items.try_iter()? {
            let (name, member): (String, Bound<'_, PyAny>) = item?.extract()?;
            let Some(info) = field_serializer_info(&member)? else {
                continue;
            };
            declared.retain(|other| other.attr != name);
            declared.push(DeclaredSerializer {
                attr: name,
                fields: info.getattr("fields")?.extract()?,
                wrap: info.getattr("mode")?.extract::<String>()? == "wrap",
                when_used: WhenUsed::read(&info.getattr("when_used")?.extract::<String>()?),
            });
        }
    }
    Ok(declared)
}

/// What pydantic's decorator left behind, where the member carries one.
fn field_serializer_info<'py>(member: &Bound<'py, PyAny>) -> PyResult<Option<Bound<'py, PyAny>>> {
    if !member.hasattr("wrapped")? {
        return Ok(None);
    }
    let Ok(info) = member.getattr("decorator_info") else {
        return Ok(None);
    };
    let named = info.get_type().name()?;
    match named.to_str()? == "FieldSerializerDecoratorInfo" {
        true => Ok(Some(info)),
        false => Ok(None),
    }
}

/// Every field a declared serialiser respells, and what it respells it as.
///
/// A field the dump no longer carries is not asked for: what a caller left out
/// stays out, whatever a serialiser would have said about it.
fn respelled(
    obj: &Bound<'_, PyAny>,
    declared: &[DeclaredSerializer],
    carried: &[String],
    written: &dyn Fn(&str) -> PyResult<Py<PyAny>>,
    json: bool,
    opts: &DumpOptions,
) -> PyResult<Vec<(String, Py<PyAny>)>> {
    let py = obj.py();
    let mut out: Vec<(String, Py<PyAny>)> = Vec::new();
    for entry in declared {
        let every = entry.fields.iter().any(|field| field == "*");
        for name in carried {
            if !every && !entry.fields.iter().any(|field| field == name) {
                continue;
            }
            let Ok(value) = obj.getattr(name.as_str()) else {
                continue;
            };
            if !entry.when_used.runs(json, value.is_none()) {
                continue;
            }
            let serializer = obj.getattr(entry.attr.as_str())?;
            let mut call: Vec<Py<PyAny>> = vec![value.clone().unbind()];
            if entry.wrap {
                let handler = WrittenBy {
                    value: value.clone().unbind(),
                    written: written(name)?,
                    json,
                };
                call.push(Py::new(py, handler)?.into_any());
            }
            if asks_what_for(&serializer, entry.wrap)? {
                let asked = AskedFor {
                    field_name: name.clone(),
                    mode: match json {
                        true => "json".to_string(),
                        false => "python".to_string(),
                    },
                    exclude_unset: opts.exclude_unset,
                    exclude_defaults: opts.exclude_defaults,
                    exclude_none: opts.exclude_none,
                    asked: opts.asked.as_ref().map(|asked| asked.clone_ref(py)),
                };
                call.push(Py::new(py, asked)?.into_any());
            }
            let answer = serializer
                .call1(PyTuple::new(py, call)?)
                .map_err(|err| as_a_serialisation_failure(py, &serializer, err, json))?;
            out.retain(|(already, _)| already != name);
            out.push((name.clone(), answer.unbind()));
        }
    }
    Ok(out)
}

/// A failure raised inside a serialiser, reported the way pydantic reports one.
///
/// A caller catches the failure the reference raises, not the one the
/// serialiser wrote, so the original is named inside it rather than let out.
fn as_a_serialisation_failure(
    py: Python<'_>,
    serializer: &Bound<'_, PyAny>,
    raised: PyErr,
    json: bool,
) -> PyErr {
    let Ok(core) = py.import("pydantic_core") else {
        return raised;
    };
    let Ok(failure) = core.getattr("PydanticSerializationError") else {
        return raised;
    };
    let named = serializer
        .getattr("__name__")
        .and_then(|name| name.extract::<String>())
        .unwrap_or_else(|_| "serializer".to_string());
    let raised = raised.value(py);
    let stated = format!(
        "Error calling function `{named}`: {}: {raised}",
        raised
            .get_type()
            .name()
            .map(|n| n.to_string())
            .unwrap_or_default()
    );
    let stated = match json {
        true => format!("Error serializing to JSON: PydanticSerializationError: {stated}"),
        false => stated,
    };
    match failure.call1((stated,)) {
        Ok(built) => PyErr::from_value(built),
        Err(err) => err,
    }
}

/// A serialiser's answer as data.
///
/// What a serialiser hands back is a value it produced, not a value handed to a
/// model, so a model among its answers is asked for its own document —
/// serialisers and all — rather than read back the way an argument is.
fn answer_as_value(answer: &Bound<'_, PyAny>) -> PyResult<Value> {
    if answer.hasattr("model_dump")? {
        return py_to_value(&dumped_document(answer)?);
    }
    py_to_value(answer)
}

/// A serialiser's answer as a dump in python mode holds it.
///
/// A dump in python mode hands back what the fields hold, so most of what a
/// serialiser answers with goes into it as it is — a moment stays a moment.
/// A model is the exception: the reference writes one out as its own mapping
/// rather than putting the model itself in the dump.
fn answered_in_python(py: Python<'_>, answer: Py<PyAny>) -> PyResult<Py<PyAny>> {
    let bound = answer.bind(py);
    match bound.hasattr("model_dump")? {
        true => Ok(bound.call_method0("model_dump")?.unbind()),
        false => Ok(answer),
    }
}

/// Whether a serialiser asked to be told about the dump it runs inside.
///
/// pydantic decides that from how many arguments the function takes, and so
/// does this: the value, the handler a wrapping one is also given, and then one
/// more where it wants to be told. What counts is what a caller must pass
/// positionally — the first argument always, and after it only the ones with
/// nothing to fall back on — so a serialiser that states a default, or gathers
/// what it is given, is not read as asking.
fn asks_what_for(serializer: &Bound<'_, PyAny>, wrap: bool) -> PyResult<bool> {
    let py = serializer.py();
    let inspect = py.import("inspect")?;
    let parameter = inspect.getattr("Parameter")?;
    let empty = parameter.getattr("empty")?;
    let positional = [
        parameter.getattr("POSITIONAL_ONLY")?,
        parameter.getattr("POSITIONAL_OR_KEYWORD")?,
    ];
    let parameters = inspect
        .call_method1("signature", (serializer,))?
        .getattr("parameters")?
        .call_method0("values")?;
    let mut taken = 0usize;
    for (index, entry) in parameters.try_iter()?.enumerate() {
        let entry = entry?;
        let kind = entry.getattr("kind")?;
        if !positional
            .iter()
            .any(|known| kind.eq(known).unwrap_or(false))
        {
            continue;
        }
        if index == 0 || entry.getattr("default")?.is(&empty) {
            taken += 1;
        }
    }
    Ok(taken > if wrap { 2 } else { 1 })
}

/// A dump that hands back a mapping, with every declared field respelled.
fn respell_py(
    py: Python<'_>,
    derived: Option<Bound<'_, PyAny>>,
    dumped: Py<PyAny>,
    opts: &DumpOptions,
    json: bool,
) -> PyResult<Py<PyAny>> {
    let Some(obj) = derived.filter(|_| !reading_back()) else {
        return Ok(dumped);
    };
    let declared = declared_serializers(&obj)?;
    if declared.is_empty() {
        return Ok(dumped);
    }
    let Ok(mapping) = dumped.bind(py).cast::<PyDict>() else {
        return Ok(dumped);
    };
    let mapping = mapping.clone();
    let carried: Vec<String> = mapping
        .keys()
        .iter()
        .filter_map(|key| key.extract::<String>().ok())
        .collect();
    let written = |name: &str| -> PyResult<Py<PyAny>> {
        Ok(match mapping.get_item(name)? {
            Some(value) => value.unbind(),
            None => py.None(),
        })
    };
    for (name, answer) in respelled(&obj, &declared, &carried, &written, json, opts)? {
        let value = match json {
            true => json_to_py(py, &answer_as_value(answer.bind(py))?)?,
            false => answered_in_python(py, answer)?,
        };
        mapping.set_item(name, value)?;
    }
    Ok(dumped)
}

/// A dump that hands back a document, with every declared field respelled.
fn respell_value(
    derived: Option<Bound<'_, PyAny>>,
    dumped: Value,
    opts: &DumpOptions,
) -> PyResult<Value> {
    let Some(obj) = derived.filter(|_| !reading_back()) else {
        return Ok(dumped);
    };
    let declared = declared_serializers(&obj)?;
    if declared.is_empty() {
        return Ok(dumped);
    }
    let Value::Object(mut map) = dumped else {
        return Ok(dumped);
    };
    let py = obj.py();
    let carried: Vec<String> = map.keys().cloned().collect();
    let source = map.clone();
    let written = |name: &str| -> PyResult<Py<PyAny>> {
        match source.get(name) {
            Some(value) => json_to_py(py, value),
            None => Ok(py.None()),
        }
    };
    for (name, answer) in respelled(&obj, &declared, &carried, &written, true, opts)? {
        map.insert(name, answer_as_value(answer.bind(py))?);
    }
    Ok(Value::Object(map))
}

// ---- the dump a model answers with --------------------------------------

fn dump_plan<T: Serialize + DeserializeOwned>(
    inner: &T,
    stated: Option<&T>,
    given: &GivenFields,
    opts: &DumpOptions,
    respelled: &[String],
) -> PyResult<DumpPlan> {
    // Only the first plan of a dump is its own top level.
    let rebuilt = REBUILT_DEFAULTS.with(|held| held.borrow_mut().take());
    if !opts.filters() {
        return Ok(DumpPlan::default());
    }
    let record = match (opts.exclude_unset, given.record()) {
        (true, None) => return Err(unrecorded_error()),
        (true, Some(record)) => Some(record),
        (false, _) => None,
    };
    let probe = match opts.exclude_defaults {
        true => Some(DefaultProbe::new(
            inner,
            match stated {
                Some(stated) => Some(dump_value(stated)?),
                None => None,
            },
            rebuilt,
        )?),
        false => None,
    };
    let ctx = PlanContext {
        opts,
        probe,
        respelled,
    };
    let node = dump_node(inner)?;
    let mut path = Vec::new();
    build_plan(
        &ctx,
        &node,
        &mut path,
        opts.include.as_ref().and_then(narrow),
        opts.exclude.as_ref().and_then(narrow),
        record,
    )
}

/// A dump a model has made, before the class it was asked of has its say.
///
/// The two are separate because a serialiser is Python, and Python written
/// against a model that is not frozen may write to the very instance being
/// dumped. Everything that reads the model is done by the time one runs, and
/// the borrow is given up with it.
pub struct Dumped {
    value: Py<PyAny>,
    document: Value,
    opts: DumpOptions,
    derived: Option<Py<PyAny>>,
}

/// Let the class a model was built as respell what it declared a serialiser
/// over, and hand back the mapping.
pub fn respelled_dump<C: PyClass>(
    py: Python<'_>,
    slf: PyRef<'_, C>,
    dumped: Dumped,
) -> PyResult<Py<PyAny>> {
    drop(slf);
    let json = dumped.opts.json_mode();
    let derived = dumped.derived.map(|obj| obj.into_bound(py));
    respell_py(py, derived, dumped.value, &dumped.opts, json)
}

/// The same, for a dump that hands back the document rather than the mapping.
pub fn respelled_document<C: PyClass>(
    py: Python<'_>,
    slf: PyRef<'_, C>,
    dumped: Dumped,
) -> PyResult<String> {
    drop(slf);
    let derived = dumped.derived.map(|obj| obj.into_bound(py));
    write_json(
        &respell_value(derived, dumped.document, &dumped.opts)?,
        &dumped.opts,
    )
}

/// The fields a class written in Python has something to say about, where the
/// answer changes what a dump request means.
///
/// Only `exclude_defaults` asks: pydantic measures a field against its default
/// unless a serialiser is declared over it, and a field the plan drops can no
/// longer be respelled.
fn respelled_fields(
    derived: Option<&Bound<'_, PyAny>>,
    opts: &DumpOptions,
) -> PyResult<Vec<String>> {
    let Some(obj) = derived.filter(|_| opts.exclude_defaults && !reading_back()) else {
        return Ok(Vec::new());
    };
    let mut named = Vec::new();
    for entry in declared_serializers(obj)? {
        named.extend(entry.fields);
    }
    Ok(named)
}

/// Answer a `model_dump` call, given the dump the model makes of itself.
///
/// Every model routes its dump through here so that a keyword a caller writes
/// means on this package what it means on the reference: a field left out stays
/// out, and a keyword that is not one of the reference's is refused rather than
/// quietly dropped.
pub fn model_dump_with<T, F>(
    py: Python<'_>,
    inner: &T,
    given: &GivenFields,
    derived: Option<Bound<'_, PyAny>>,
    args: &Bound<'_, PyTuple>,
    kwargs: Option<&Bound<'_, PyDict>>,
    dumped: F,
) -> PyResult<Dumped>
where
    T: Serialize + DeserializeOwned,
    F: FnOnce(Python<'_>, Option<&str>) -> PyResult<Py<PyAny>>,
{
    let opts = DumpOptions::parse(
        "model_dump",
        &DUMP_KEYWORDS,
        args,
        kwargs,
        wrapping_serializer::<T>(),
    )?;
    let respelled = respelled_fields(derived.as_ref(), &opts)?;
    let plan = dump_plan(inner, None, given, &opts, &respelled)?;
    let out = dumped(py, opts.mode.as_deref())?;
    let out = as_declared_unless_json::<T>(py, apply_plan_py(py, out, &plan)?, &opts)?;
    Ok(Dumped {
        value: out,
        document: Value::Null,
        opts,
        derived: derived.map(|obj| obj.unbind()),
    })
}

/// A dump in python mode hands back what the fields hold; the JSON mode hands
/// back the document, and a caller reads that byte for byte.
fn as_declared_unless_json<T: ?Sized>(
    py: Python<'_>,
    dumped: Py<PyAny>,
    opts: &DumpOptions,
) -> PyResult<Py<PyAny>> {
    if opts.json_mode() {
        return Ok(dumped);
    }
    match crate::types::model_meta::model_for::<T>() {
        Some(model) => crate::types::model_meta::as_declared(py, dumped, model),
        None => Ok(dumped),
    }
}

/// Answer a `model_dump` call for a model that states its own defaults.
///
/// Serde reads a field's default out of the model being able to do without it
/// in a document. A model written out in full every time — a configuration
/// whose every field is always present — gives that no purchase, and states
/// its defaults itself instead. That statement is what a request to leave
/// defaults out is measured against.
pub fn model_dump_stated<T: Serialize + DeserializeOwned>(
    py: Python<'_>,
    inner: &T,
    stated: &T,
    given: &GivenFields,
    derived: Option<Bound<'_, PyAny>>,
    args: &Bound<'_, PyTuple>,
    kwargs: Option<&Bound<'_, PyDict>>,
) -> PyResult<Dumped> {
    let opts = DumpOptions::parse(
        "model_dump",
        &DUMP_KEYWORDS,
        args,
        kwargs,
        wrapping_serializer::<T>(),
    )?;
    let respelled = respelled_fields(derived.as_ref(), &opts)?;
    let plan = dump_plan(inner, Some(stated), given, &opts, &respelled)?;
    let out = json_to_py(py, &dump_value(inner)?)?;
    let out = as_declared_unless_json::<T>(py, apply_plan_py(py, out, &plan)?, &opts)?;
    Ok(Dumped {
        value: out,
        document: Value::Null,
        opts,
        derived: derived.map(|obj| obj.unbind()),
    })
}

/// Answer a `model_dump_json` call for a model that states its own defaults.
pub fn model_dump_json_stated<T: Serialize + DeserializeOwned>(
    inner: &T,
    stated: &T,
    given: &GivenFields,
    derived: Option<Bound<'_, PyAny>>,
    args: &Bound<'_, PyTuple>,
    kwargs: Option<&Bound<'_, PyDict>>,
) -> PyResult<Dumped> {
    let opts = DumpOptions::parse(
        "model_dump_json",
        &DUMP_JSON_KEYWORDS,
        args,
        kwargs,
        wrapping_serializer::<T>(),
    )?;
    let respelled = respelled_fields(derived.as_ref(), &opts)?;
    let plan = dump_plan(inner, Some(stated), given, &opts, &respelled)?;
    Ok(Dumped {
        value: args.py().None(),
        document: apply_plan_value(dump_value(inner)?, &plan),
        opts,
        derived: derived.map(|obj| obj.unbind()),
    })
}

/// Answer a `model_dump` call for a model whose dump is its own serialisation.
pub fn model_dump<T: Serialize + DeserializeOwned>(
    py: Python<'_>,
    inner: &T,
    given: &GivenFields,
    derived: Option<Bound<'_, PyAny>>,
    args: &Bound<'_, PyTuple>,
    kwargs: Option<&Bound<'_, PyDict>>,
) -> PyResult<Dumped> {
    model_dump_with(py, inner, given, derived, args, kwargs, |py, _mode| {
        json_to_py(py, &dump_value(inner)?)
    })
}

/// Answer a `model_dump_json` call, given the document the model makes of
/// itself.
pub fn model_dump_json_with<T, F>(
    inner: &T,
    given: &GivenFields,
    derived: Option<Bound<'_, PyAny>>,
    args: &Bound<'_, PyTuple>,
    kwargs: Option<&Bound<'_, PyDict>>,
    dumped: F,
) -> PyResult<Dumped>
where
    T: Serialize + DeserializeOwned,
    F: FnOnce() -> PyResult<Value>,
{
    let opts = DumpOptions::parse(
        "model_dump_json",
        &DUMP_JSON_KEYWORDS,
        args,
        kwargs,
        wrapping_serializer::<T>(),
    )?;
    let respelled = respelled_fields(derived.as_ref(), &opts)?;
    let plan = dump_plan(inner, None, given, &opts, &respelled)?;
    Ok(Dumped {
        value: args.py().None(),
        document: apply_plan_value(dumped()?, &plan),
        opts,
        derived: derived.map(|obj| obj.unbind()),
    })
}

/// Answer a `model_dump_json` call for a model whose document is its own
/// serialisation.
pub fn model_dump_json<T: Serialize + DeserializeOwned>(
    inner: &T,
    given: &GivenFields,
    derived: Option<Bound<'_, PyAny>>,
    args: &Bound<'_, PyTuple>,
    kwargs: Option<&Bound<'_, PyDict>>,
) -> PyResult<Dumped> {
    model_dump_json_with(inner, given, derived, args, kwargs, || dump_value(inner))
}

fn write_json(value: &Value, opts: &DumpOptions) -> PyResult<String> {
    write_json_layout(
        value,
        &JsonLayout {
            indent: opts.indent,
            ensure_ascii: opts.ensure_ascii,
        },
    )
}

/// How a document is laid out: `model_dump_json`'s `indent` and
/// `ensure_ascii`.
pub struct JsonLayout {
    pub indent: Option<usize>,
    pub ensure_ascii: bool,
}

/// Write `value` laid out as `opts` says.
pub fn write_json_layout(value: &Value, opts: &JsonLayout) -> PyResult<String> {
    // An integer past 64 bits stands in the document as an object
    // (`protocore::json_utils::marker`): written out as the number it is.
    let text = match opts.indent {
        None => protocore::json_utils::marker::document_to_string(value)
            .map_err(|e| PyValueError::new_err(e.to_string()))?,
        Some(width) => {
            let pad = " ".repeat(width);
            let formatter = serde_json::ser::PrettyFormatter::with_indent(pad.as_bytes());
            let out = protocore::json_utils::marker::document_to_vec_with(value, formatter)
                .map_err(|e| PyValueError::new_err(e.to_string()))?;
            String::from_utf8(out).map_err(|e| PyValueError::new_err(e.to_string()))?
        }
    };
    Ok(if opts.ensure_ascii {
        escape_non_ascii(&text)
    } else {
        text
    })
}

/// Write every character outside ASCII as an escape.
///
/// A JSON document's structure is ASCII throughout, so anything above it sits
/// inside a string and can be replaced by the escape that names it.
fn escape_non_ascii(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch.is_ascii() {
            out.push(ch);
            continue;
        }
        let mut buf = [0u16; 2];
        for unit in ch.encode_utf16(&mut buf) {
            out.push_str(&format!("\\u{unit:04x}"));
        }
    }
    out
}
