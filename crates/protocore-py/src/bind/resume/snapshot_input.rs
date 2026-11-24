// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The snapshot `resume_from_snapshot` is handed, as the document the crate
//! restores from.
//!
//! The reference reads the fields of the payload it knows and ignores the
//! rest, whatever they hold (`snapshot["future_extension"] = object()`
//! resumes). Only the payload's own fields
//! (`resume::is_snapshot_field`) are converted here; any other key is left
//! as it is, never read.
//!
//! What is read is held to an input budget, counted as it is read, before
//! anything is copied for it: the nesting depth, the number of values, and
//! the characters of all text (keys included). Past any of the three the
//! resume is refused with `ValueError` naming the field and the limit,
//! before anything changed. The limits are read at each resume from the
//! environment:
//!
//! | variable | default | what |
//! |---|---|---|
//! | `PROTOCORE_SNAPSHOT_MAX_DEPTH` | 256 (also the most it may be) | levels of nesting below the payload |
//! | `PROTOCORE_SNAPSHOT_MAX_VALUES` | 16 777 216 | values (containers, scalars and keys) |
//! | `PROTOCORE_SNAPSHOT_MAX_TEXT` | 268 435 456 | characters of text and keys |
//!
//! The budget is spent in two places, both before the work they guard:
//!
//! - [`precheck`], on the mapping as the host handed it, before the schema
//!   migration: the top-level keys (the migration copies the mapping, so an
//!   unknown key is not read but is counted), and, for a payload of an older
//!   version, every field the upcasters read (they rebuild the history).
//! - [`snapshot_document`], on the migrated payload: the conversion itself.
//!
//! Both are one loop over an explicit stack of open containers, never a
//! recursion, so the depth of the input costs heap and not the caller's
//! stack (a host thread started with a small `threading.stack_size()`); a
//! container's length is checked against what is left of the budget before
//! any of its items is read, so a refused input costs no more than the
//! budget allows. For the JSON types (`dict`, `list`, `tuple`, `str`, `int`,
//! `float`, `bool`, `None`) the count is exact; any other container (a
//! `Mapping`, a `Sequence`, a `set`, a dataclass) is counted by its `len()`
//! and read through its own protocol, as the conversion has always read it.

use pyo3::exceptions::{PyRuntimeError, PyValueError};
use pyo3::ffi;
use pyo3::prelude::*;
use pyo3::types::{
    PyBool, PyByteArray, PyBytes, PyDict, PyFloat, PyFrozenSet, PyInt, PyList, PyMapping,
    PySequence, PySet, PyString, PyTuple,
};
use serde_json::{Map, Number, Value};

/// The deepest nesting a snapshot may have, and the most
/// `PROTOCORE_SNAPSHOT_MAX_DEPTH` may ask for. A message's metadata and a
/// tool call's arguments are held to `MAX_DATA_NESTING_DEPTH` (200) by their
/// own models, five levels below the payload
/// (`history[i].content_blocks[j].input`), so a payload an engine wrote
/// stays below 206. The conversion here does not recurse; the bound is the
/// one the crate's own readers of the document (deserialisation, clone,
/// drop) are measured against on a worker and on a host thread of 256 KiB.
pub const DEFAULT_MAX_DEPTH: usize = 256;
/// The most values a snapshot may hold: a history of 3 000 messages is about
/// 10^5; 2^24 leaves two orders of magnitude for long runs.
pub const DEFAULT_MAX_VALUES: usize = 1 << 24;
/// The most characters of text a snapshot may hold (2^28, at most 1 GiB as
/// UTF-8): far more than any context window, and the bound on what one
/// conversion copies.
pub const DEFAULT_MAX_TEXT: usize = 1 << 28;

/// The keys an upcaster of an older payload reads besides the payload's own
/// fields (`_v3_to_v4`, `_v5_to_v6`, `_v6_to_v7`).
const UPCASTER_INPUT_FIELDS: &[&str] = &[
    "run_work_ledger",
    "subagent_tree_budget",
    "pending_approval_tool_call_id",
    "context_manager_pinned_tools",
];

/// The input budget of one resume.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SnapshotBudget {
    /// The deepest nesting below the payload.
    pub max_depth: usize,
    /// The most values.
    pub max_values: usize,
    /// The most characters of text and keys.
    pub max_text: usize,
}

impl Default for SnapshotBudget {
    fn default() -> Self {
        Self {
            max_depth: DEFAULT_MAX_DEPTH,
            max_values: DEFAULT_MAX_VALUES,
            max_text: DEFAULT_MAX_TEXT,
        }
    }
}

fn env_limit(name: &str, default: usize) -> PyResult<usize> {
    match std::env::var(name) {
        Err(_) => Ok(default),
        Ok(text) => text.trim().parse::<usize>().map_err(|_| {
            PyValueError::new_err(format!(
                "{name}='{text}' is not a whole number of zero or more"
            ))
        }),
    }
}

impl SnapshotBudget {
    /// The budget the environment sets, the defaults otherwise. The depth
    /// may be lowered, never raised past [`DEFAULT_MAX_DEPTH`].
    pub fn from_env() -> PyResult<Self> {
        let max_depth = env_limit("PROTOCORE_SNAPSHOT_MAX_DEPTH", DEFAULT_MAX_DEPTH)?;
        if max_depth > DEFAULT_MAX_DEPTH {
            return Err(PyValueError::new_err(format!(
                "PROTOCORE_SNAPSHOT_MAX_DEPTH={max_depth} is past {DEFAULT_MAX_DEPTH}, the deepest \
                 nesting a native engine reads a snapshot at"
            )));
        }
        Ok(Self {
            max_depth,
            max_values: env_limit("PROTOCORE_SNAPSHOT_MAX_VALUES", DEFAULT_MAX_VALUES)?,
            max_text: env_limit("PROTOCORE_SNAPSHOT_MAX_TEXT", DEFAULT_MAX_TEXT)?,
        })
    }
}

/// What has been counted so far, over the whole snapshot.
#[derive(Default)]
struct Spent {
    values: usize,
    text: usize,
}

fn over(field: &str, what: String, variable: &str) -> PyErr {
    PyValueError::new_err(format!(
        "the snapshot is refused: field '{field}' {what} (the limit is set by {variable})"
    ))
}

fn not_json(field: &str, detail: impl std::fmt::Display) -> PyErr {
    PyValueError::new_err(format!(
        "the snapshot is not JSON: field '{field}': {detail}"
    ))
}

impl Spent {
    fn values(&mut self, n: usize, budget: &SnapshotBudget, field: &str) -> PyResult<()> {
        self.values = self.values.saturating_add(n);
        if self.values > budget.max_values {
            return Err(over(
                field,
                format!("brings the snapshot past {} values", budget.max_values),
                "PROTOCORE_SNAPSHOT_MAX_VALUES",
            ));
        }
        Ok(())
    }

    /// Whether `n` more values still fit, without spending them: the check
    /// a container's length takes before any item is read.
    fn room_for(&self, n: usize, budget: &SnapshotBudget, field: &str) -> PyResult<()> {
        if self.values.saturating_add(n) > budget.max_values {
            return Err(over(
                field,
                format!("brings the snapshot past {} values", budget.max_values),
                "PROTOCORE_SNAPSHOT_MAX_VALUES",
            ));
        }
        Ok(())
    }

    fn text(&mut self, chars: usize, budget: &SnapshotBudget, field: &str) -> PyResult<()> {
        self.text = self.text.saturating_add(chars);
        if self.text > budget.max_text {
            return Err(over(
                field,
                format!(
                    "brings the snapshot past {} characters of text",
                    budget.max_text
                ),
                "PROTOCORE_SNAPSHOT_MAX_TEXT",
            ));
        }
        Ok(())
    }
}

/// The next entry of a dict, read in place (`PyDict_Next`); a dict whose
/// size changed under the walk is the interpreter's `RuntimeError`.
fn dict_next<'py>(
    dict: &Bound<'py, PyDict>,
    position: &mut ffi::Py_ssize_t,
    len: usize,
) -> PyResult<Option<(Bound<'py, PyAny>, Bound<'py, PyAny>)>> {
    if dict.len() != len {
        return Err(PyRuntimeError::new_err(
            "dictionary changed size during iteration",
        ));
    }
    let (mut key, mut value) = (std::ptr::null_mut(), std::ptr::null_mut());
    // SAFETY: `dict` is a live dict and the GIL is held (`Bound`); the call
    // only reads the entry at `position` and moves it on. It is bounds-checked
    // against the dict's current table on every call, so a dict changed by
    // Python code between two calls is read safely (and caught above).
    let found = unsafe { ffi::PyDict_Next(dict.as_ptr(), position, &mut key, &mut value) };
    if found == 0 {
        return Ok(None);
    }
    let py = dict.py();
    // SAFETY: both pointers are borrowed references the dict holds, valid
    // until Python code runs; a strong reference is taken of each at once,
    // before anything else can run.
    let pair = unsafe {
        (
            Bound::from_borrowed_ptr(py, key),
            Bound::from_borrowed_ptr(py, value),
        )
    };
    Ok(Some(pair))
}

/// Where the items of an open container come from.
enum Source<'py> {
    /// A dict, read in place.
    Dict {
        dict: Bound<'py, PyDict>,
        position: ffi::Py_ssize_t,
        len: usize,
    },
    /// A list, read by index.
    List(Bound<'py, PyList>, usize),
    /// A tuple, read by index.
    Tuple(Bound<'py, PyTuple>, usize),
    /// Any other sequence, read by index up to the length it stated.
    Sequence(Bound<'py, PySequence>, usize, usize),
    /// Keys and values read out of a mapping or a dataclass.
    Pairs(Bound<'py, PyList>, Bound<'py, PyList>, usize),
}

/// What an open container has built so far.
enum Built {
    Array(Vec<Value>),
    Object(Map<String, Value>, Option<String>),
}

struct Open<'py> {
    source: Source<'py>,
    depth: usize,
    built: Built,
}

/// One step of a container: its next item (with the key it goes under, for
/// a mapping), or the end.
enum Step<'py> {
    Item(Option<Bound<'py, PyAny>>, Bound<'py, PyAny>),
    End,
}

impl<'py> Open<'py> {
    fn next(&mut self) -> PyResult<Step<'py>> {
        let step = match &mut self.source {
            Source::Dict {
                dict,
                position,
                len,
            } => match dict_next(dict, position, *len)? {
                Some((key, value)) => Step::Item(Some(key), value),
                None => Step::End,
            },
            Source::List(list, index) => {
                // A list changed by Python code under the walk ends where it
                // ends now.
                if *index < list.len() {
                    *index += 1;
                    Step::Item(None, list.get_item(*index - 1)?)
                } else {
                    Step::End
                }
            }
            Source::Tuple(tuple, index) => {
                if *index < tuple.len() {
                    *index += 1;
                    Step::Item(None, tuple.get_item(*index - 1)?)
                } else {
                    Step::End
                }
            }
            Source::Sequence(sequence, index, len) => {
                if *index < *len {
                    *index += 1;
                    Step::Item(None, sequence.get_item(*index - 1)?)
                } else {
                    Step::End
                }
            }
            Source::Pairs(keys, values, index) => {
                if *index < keys.len() {
                    *index += 1;
                    Step::Item(
                        Some(keys.get_item(*index - 1)?),
                        values.get_item(*index - 1)?,
                    )
                } else {
                    Step::End
                }
            }
        };
        Ok(step)
    }

    fn finish(self) -> Value {
        match self.built {
            Built::Array(items) => Value::Array(items),
            Built::Object(map, _) => Value::Object(map),
        }
    }
}

/// What one value is: a scalar converted, or a container to open with the
/// number of items it holds.
enum Read<'py> {
    Scalar(Value),
    Container(Source<'py>, usize, bool),
}

fn type_name(value: &Bound<'_, PyAny>) -> String {
    value
        .get_type()
        .qualname()
        .map_or_else(|_| "unknown".to_owned(), |name| name.to_string())
}

/// Read one value, in the order (and with the outcomes) of the conversion
/// the bindings used before (`pythonize::depythonize` into a JSON value):
/// `None`, `bool`, `int`, `list`/`tuple`, `dict`, `str`, `bytes`, `float`,
/// `set`, any `Sequence`, any `Mapping`, a dataclass. A string's characters
/// are spent before it is copied.
fn read<'py>(
    value: &Bound<'py, PyAny>,
    field: &str,
    budget: &SnapshotBudget,
    spent: &mut Spent,
    build: bool,
) -> PyResult<Read<'py>> {
    let py = value.py();
    if value.is_none() {
        return Ok(Read::Scalar(Value::Null));
    }
    if value.is_instance_of::<PyBool>() {
        return Ok(Read::Scalar(Value::Bool(value.is_truthy()?)));
    }
    if let Ok(int) = value.cast::<PyInt>() {
        let number = if let Ok(n) = int.extract::<i64>() {
            Number::from(n)
        } else if let Ok(n) = int.extract::<u64>() {
            Number::from(n)
        } else if field == "history" {
            // The data of a message (its metadata, a tool call's arguments)
            // is a Python integer of any size on the pin; the counters of the
            // run are held to 64 bits (accepted deviation 13).
            return Ok(Read::Scalar(crate::types::model_bigint::stand_in(value)?));
        } else {
            return Err(not_json(field, "JSON number out of range"));
        };
        return Ok(Read::Scalar(Value::Number(number)));
    }
    if let Ok(list) = value.cast::<PyList>() {
        let len = list.len();
        return Ok(Read::Container(Source::List(list.clone(), 0), len, false));
    }
    if let Ok(tuple) = value.cast::<PyTuple>() {
        let len = tuple.len();
        return Ok(Read::Container(Source::Tuple(tuple.clone(), 0), len, false));
    }
    if let Ok(dict) = value.cast::<PyDict>() {
        let len = dict.len();
        return Ok(Read::Container(
            Source::Dict {
                dict: dict.clone(),
                position: 0,
                len,
            },
            len,
            true,
        ));
    }
    if let Ok(string) = value.cast::<PyString>() {
        spent.text(string.len()?, budget, field)?;
        if !build {
            return Ok(Read::Scalar(Value::Null));
        }
        let text = string.to_cow().map_err(|e| not_json(field, e))?;
        return Ok(Read::Scalar(Value::String(text.into_owned())));
    }
    if let Ok(bytes) = value.cast::<PyBytes>() {
        spent.text(bytes.as_bytes().len(), budget, field)?;
        return Err(not_json(
            field,
            "invalid type: byte array, expected any valid JSON value",
        ));
    }
    if let Ok(bytes) = value.cast::<PyByteArray>() {
        spent.text(bytes.len(), budget, field)?;
        return Err(not_json(
            field,
            "unexpected type: 'bytearray' object is not an instance of 'bytes'",
        ));
    }
    if value.is_instance_of::<PyFloat>() {
        let float: f64 = value.extract()?;
        return Ok(Read::Scalar(
            Number::from_f64(float).map_or(Value::Null, Value::Number),
        ));
    }
    // At most `len` items of `iterable`: what a container that states its
    // length yields past it (a subclass's own `__iter__`, a mapping whose
    // `__len__` says less than its keys give) is not read, so the budget
    // counted for `len` is what the read can cost.
    let first = |len: usize, iterable: &Bound<'py, PyAny>| -> PyResult<Bound<'py, PyList>> {
        let list = PyList::empty(py);
        for item in iterable.try_iter()?.take(len) {
            list.append(item?)?;
        }
        Ok(list)
    };
    let as_list = |len: usize, iterable: &Bound<'py, PyAny>| -> PyResult<Read<'py>> {
        spent.room_for(len, budget, field)?;
        let list = first(len, iterable)?;
        let len = list.len();
        Ok(Read::Container(Source::List(list, 0), len, false))
    };
    if let Ok(set) = value.cast::<PySet>() {
        return as_list(set.len(), value);
    }
    if let Ok(set) = value.cast::<PyFrozenSet>() {
        return as_list(set.len(), value);
    }
    if let Ok(sequence) = value.cast::<PySequence>() {
        let len = sequence.len()?;
        return Ok(Read::Container(
            Source::Sequence(sequence.clone(), 0, len),
            len,
            false,
        ));
    }
    if let Ok(mapping) = value.cast::<PyMapping>() {
        let len = mapping.len()?;
        spent.room_for(len.saturating_mul(2), budget, field)?;
        let keys = first(len, &value.call_method0(pyo3::intern!(py, "keys"))?)?;
        let values = first(len, &value.call_method0(pyo3::intern!(py, "values"))?)?;
        let len = keys.len();
        return Ok(Read::Container(Source::Pairs(keys, values, 0), len, true));
    }
    if let Some(fields) = value.getattr_opt(pyo3::intern!(py, "__dataclass_fields__"))? {
        let fields = fields
            .cast::<PyDict>()
            .map_err(|e| not_json(field, PyErr::from(e)))?;
        let len = fields.len();
        spent.room_for(len.saturating_mul(2), budget, field)?;
        let attributes = value.getattr(pyo3::intern!(py, "__dict__"))?;
        let attributes = attributes
            .cast::<PyDict>()
            .map_err(|e| not_json(field, PyErr::from(e)))?;
        let keys = fields.keys();
        let values = PyList::empty(py);
        for key in keys.iter() {
            let item = attributes
                .get_item(&key)?
                .ok_or_else(|| pyo3::exceptions::PyKeyError::new_err(key.clone().unbind()))?;
            values.append(item)?;
        }
        return Ok(Read::Container(Source::Pairs(keys, values, 0), len, true));
    }
    Err(not_json(
        field,
        format!("unsupported type {}", type_name(value)),
    ))
}

/// Convert `value` within the budget (`build`), or only count it against
/// the budget (`!build`, the result is then a placeholder). One loop over
/// an explicit stack of open containers: the depth of the value is never
/// the depth of a Rust or a C stack.
fn convert(
    value: &Bound<'_, PyAny>,
    field: &str,
    budget: &SnapshotBudget,
    spent: &mut Spent,
    build: bool,
    base: usize,
) -> PyResult<Value> {
    let mut stack: Vec<Open<'_>> = Vec::new();
    let mut next: Option<Bound<'_, PyAny>> = Some(value.clone());
    loop {
        // A value to read: the root, or the item a container just gave.
        let done = if let Some(value) = next.take() {
            spent.values(1, budget, field)?;
            let depth = stack.last().map_or(base + 1, |open| open.depth + 1);
            match read(&value, field, budget, spent, build)? {
                Read::Scalar(scalar) => Some(scalar),
                Read::Container(source, len, mapping) => {
                    if len > 0 && depth >= budget.max_depth {
                        return Err(over(
                            field,
                            format!("nests deeper than {} levels", budget.max_depth),
                            "PROTOCORE_SNAPSHOT_MAX_DEPTH",
                        ));
                    }
                    // Every item (and every key) is a value: the length is
                    // held to what is left before any of them is read.
                    let items = if mapping { len.saturating_mul(2) } else { len };
                    spent.room_for(items, budget, field)?;
                    let capacity = if build { len } else { 0 };
                    let built = if mapping {
                        Built::Object(Map::with_capacity(capacity), None)
                    } else {
                        Built::Array(Vec::with_capacity(capacity))
                    };
                    stack.push(Open {
                        source,
                        depth,
                        built,
                    });
                    None
                }
            }
        } else {
            None
        };
        if let Some(done) = done {
            match stack.last_mut() {
                None => return Ok(done),
                Some(open) => match &mut open.built {
                    Built::Array(items) => {
                        if build {
                            items.push(done);
                        }
                    }
                    Built::Object(map, key) => {
                        if let Some(key) = key.take() {
                            map.insert(key, done);
                        }
                    }
                },
            }
        }
        // The next item of the innermost open container, or close it.
        let Some(open) = stack.last_mut() else {
            continue;
        };
        match open.next()? {
            Step::Item(key, item) => {
                if let Some(key) = key {
                    spent.values(1, budget, field)?;
                    let Ok(key) = key.cast::<PyString>() else {
                        return Err(not_json(
                            field,
                            format!(
                                "unexpected type: '{}' object is not an instance of 'str'",
                                type_name(&key)
                            ),
                        ));
                    };
                    spent.text(key.len()?, budget, field)?;
                    let key = key.to_cow().map_err(|e| not_json(field, e))?;
                    if let Built::Object(_, pending) = &mut open.built {
                        *pending = build.then(|| key.into_owned());
                    }
                }
                next = Some(item);
            }
            Step::End => {
                let Some(closed) = stack.pop() else {
                    continue;
                };
                let closed = closed.finish();
                match stack.last_mut() {
                    None => return Ok(closed),
                    Some(parent) => match &mut parent.built {
                        Built::Array(items) => {
                            if build {
                                items.push(closed);
                            }
                        }
                        Built::Object(map, key) => {
                            if let Some(key) = key.take() {
                                map.insert(key, closed);
                            }
                        }
                    },
                }
            }
        }
    }
}

/// Whether `key` is read by the resume of a payload at `current`, or (for an
/// older payload) by an upcaster on the way.
fn is_read(key: &str, current: bool) -> bool {
    protocore::runtime::query_engine::resume::is_snapshot_field(key)
        || (!current && UPCASTER_INPUT_FIELDS.contains(&key))
}

/// The top-level fields of `payload` that `is_read`, one at a time, read
/// in place; the walk stops at the first refusal.
fn each_read_field<'py>(
    payload: &Bound<'py, PyDict>,
    current: bool,
    mut body: impl FnMut(&str, &Bound<'py, PyAny>) -> PyResult<()>,
) -> PyResult<()> {
    let len = payload.len();
    let mut position = 0;
    while let Some((key, value)) = dict_next(payload, &mut position, len)? {
        let Ok(key) = key.cast::<PyString>() else {
            continue;
        };
        let key = key.to_str()?;
        if is_read(key, current) {
            body(key, &value)?;
        }
    }
    Ok(())
}

/// The budget of the mapping the host handed over, spent before the schema
/// migration copies it: every top-level key is counted (the copy is of all
/// of them), and a payload of an older version, which the upcasters rebuild,
/// is counted wherever they read it. A value that is not a dict is left to
/// the migration, which refuses it before it copies anything.
pub fn precheck(snapshot: &Bound<'_, PyAny>, budget: &SnapshotBudget) -> PyResult<()> {
    let Ok(payload) = snapshot.cast::<PyDict>() else {
        return Ok(());
    };
    let mut spent = Spent::default();
    if payload.len() > budget.max_values {
        return Err(PyValueError::new_err(format!(
            "the snapshot is refused: its top level ({} keys) brings the snapshot past {} values \
             (the limit is set by PROTOCORE_SNAPSHOT_MAX_VALUES)",
            payload.len(),
            budget.max_values
        )));
    }
    spent.values = payload.len();
    let current = payload
        .get_item(protocore::contracts::snapshot::SNAPSHOT_SCHEMA_KEY)?
        .is_some_and(|version| {
            !version.is_instance_of::<PyBool>()
                && version.extract::<i64>().ok()
                    == Some(protocore::contracts::snapshot::SNAPSHOT_SCHEMA_VERSION)
        });
    if current {
        // The migration of a payload at the current version copies the
        // mapping and nothing under it; the conversion counts the rest.
        return Ok(());
    }
    each_read_field(payload, false, |key, value| {
        if key == "history" {
            return convert_history(value, budget, &mut spent, None)
                .map(drop)
                .map_err(|error| refused_by_model(key, value, error));
        }
        convert(value, key, budget, &mut spent, false, 0)
            .map(drop)
            .map_err(|error| refused_by_model(key, value, error))
    })
}

/// A value the budget refuses for its depth where the pin's model refuses it
/// too: `history` (every item is a `Message`, whose own validator refuses
/// metadata and arguments nested past its limit) and `run_cause`. The pin
/// raises the model's `ValidationError`, so that is what is raised, made by
/// validating the value with the model; a value the model takes is left to
/// the budget's `ValueError` (deviation 13).
fn refused_by_model(key: &str, value: &Bound<'_, PyAny>, error: PyErr) -> PyErr {
    let py = value.py();
    if !error.is_instance_of::<PyValueError>(py)
        || !error.value(py).to_string().contains("nests deeper than")
    {
        return error;
    }
    let check = |module: &str, class: &str, item: &Bound<'_, PyAny>| -> Option<PyErr> {
        let model = crate::bind::leaves::facade_attr(py, module, class).ok()?;
        model.call_method1("model_validate", (item,)).err()
    };
    let refused = match key {
        "history" => value.try_iter().ok().and_then(|items| {
            items.flatten().find_map(|item| {
                check("protocore.contracts.types", "Message", &item)
                    .filter(|raised| raised.is_instance_of::<PyValueError>(py))
            })
        }),
        "run_cause" => check("protocore.contracts.outcome", "RunCause", value)
            .filter(|raised| raised.is_instance_of::<PyValueError>(py)),
        _ => None,
    };
    refused.unwrap_or(error)
}

/// The messages of the snapshot's `history` that were handed over as
/// messages, not as documents.
pub struct GivenMessage {
    /// Where the message stands in `history`.
    pub index: usize,
    /// The message as the crate holds it.
    pub message: std::sync::Arc<protocore::contracts::types::Message>,
    /// The host's own object, when the host handed one: it stays the
    /// history's object of that message. A document the host handed that
    /// only a model could read (one holding a `datetime` or bytes) has none.
    pub object: Option<Py<PyAny>>,
}

/// What a snapshot is converted to.
pub struct SnapshotInput {
    /// The document: the fields the resume reads, as JSON. A history item
    /// that is in `given` stands in it as `null`, unread.
    pub document: Map<String, Value>,
    /// The history items that are messages already, in order of index.
    pub given: Vec<GivenMessage>,
}

/// The fields of `migrated` the resume reads, converted to JSON within the
/// budget; every other key is left unread.
pub fn snapshot_document(
    migrated: &Bound<'_, PyAny>,
    budget: &SnapshotBudget,
) -> PyResult<SnapshotInput> {
    let mut spent = Spent::default();
    let mut given = Vec::new();
    let Ok(payload) = migrated.cast::<PyDict>() else {
        // Not a dict: the conversion says what it is not.
        let value = convert(migrated, "<snapshot>", budget, &mut spent, true, 0)?;
        return match value {
            Value::Object(map) => Ok(SnapshotInput {
                document: map,
                given,
            }),
            other => Err(PyValueError::new_err(format!(
                "the snapshot is not JSON: invalid type: {}, expected a map",
                json_kind(&other)
            ))),
        };
    };
    let mut out = Map::new();
    each_read_field(payload, true, |key, value| {
        let document = if key == "history" {
            convert_history(value, budget, &mut spent, Some(&mut given))
        } else {
            convert(value, key, budget, &mut spent, true, 0)
        }
        .map_err(|error| refused_by_model(key, value, error))?;
        out.insert(key.to_owned(), document);
        Ok(())
    })?;
    Ok(SnapshotInput {
        document: out,
        given,
    })
}

/// Whether `error` is the refusal of a value the conversion cannot read
/// (`not_json`), as opposed to one of the budget.
fn is_unreadable(error: &PyErr, py: Python<'_>) -> bool {
    error.is_instance_of::<PyValueError>(py)
        && error
            .value(py)
            .to_string()
            .starts_with("the snapshot is not JSON: field 'history'")
}

/// The items of a `history` that is a sequence, read by index.
enum HistoryItems<'py> {
    List(Bound<'py, PyList>),
    Tuple(Bound<'py, PyTuple>),
    /// Any other sequence (`engine.history` of another engine), read by
    /// index up to the length it stated.
    Indexed(Bound<'py, PyAny>, usize),
}

impl<'py> HistoryItems<'py> {
    fn len(&self) -> usize {
        match self {
            Self::List(list) => list.len(),
            Self::Tuple(tuple) => tuple.len(),
            Self::Indexed(_, len) => *len,
        }
    }

    /// The item at `at`; a list changed by Python code under the walk ends
    /// where it ends now.
    fn get(&self, at: usize) -> PyResult<Option<Bound<'py, PyAny>>> {
        if at >= self.len() {
            return Ok(None);
        }
        match self {
            Self::List(list) => list.get_item(at).map(Some),
            Self::Tuple(tuple) => tuple.get_item(at).map(Some),
            Self::Indexed(sequence, _) => sequence.get_item(at).map(Some),
        }
    }
}

/// The snapshot's `history`, item by item, as the reference reads it
/// (`[Message.model_validate(m) for m in history]`): a `Message` is taken
/// as it is, a mapping is read as JSON (and, when it holds what JSON cannot -
/// a `datetime`, bytes - validated by the model), and anything else is the
/// model's own refusal. With `given` (a conversion, not a count) the items
/// that are messages are listed there and stand as `null` in the document.
fn convert_history(
    value: &Bound<'_, PyAny>,
    budget: &SnapshotBudget,
    spent: &mut Spent,
    mut given: Option<&mut Vec<GivenMessage>>,
) -> PyResult<Value> {
    const FIELD: &str = "history";
    let py = value.py();
    let build = given.is_some();
    // Only a list or a tuple is read item by item; anything else goes
    // through the general conversion, as it always has.
    let items_of = if let Ok(list) = value.cast::<PyList>() {
        HistoryItems::List(list.clone())
    } else if let Ok(tuple) = value.cast::<PyTuple>() {
        HistoryItems::Tuple(tuple.clone())
    } else if !(value.is_instance_of::<PyString>()
        || value.is_instance_of::<PyBytes>()
        || value.is_instance_of::<PyByteArray>()
        || value.is_instance_of::<PyDict>()
        || value.is_instance_of::<PySet>()
        || value.is_instance_of::<PyFrozenSet>()
        || value.cast::<PyMapping>().is_ok())
        && let Ok(len) = value.len()
        && value.hasattr(pyo3::intern!(py, "__getitem__"))?
    {
        HistoryItems::Indexed(value.clone(), len)
    } else {
        return convert(value, FIELD, budget, spent, build, 0);
    };
    let len = items_of.len();
    spent.values(1, budget, FIELD)?;
    if len > 0 && 1 >= budget.max_depth {
        return Err(over(
            FIELD,
            format!("nests deeper than {} levels", budget.max_depth),
            "PROTOCORE_SNAPSHOT_MAX_DEPTH",
        ));
    }
    spent.room_for(len, budget, FIELD)?;
    let mut items = Vec::with_capacity(if build { len } else { 0 });
    let mut at = 0;
    while let Some(item) = items_of.get(at)? {
        if let Some(message) = crate::types::contracts::types::shared_message(&item) {
            // A message: nothing of it is read as a document.
            spent.values(1, budget, FIELD)?;
            if let Some(given) = given.as_deref_mut() {
                given.push(GivenMessage {
                    index: at,
                    message,
                    object: Some(item.unbind()),
                });
                items.push(Value::Null);
            }
            at += 1;
            continue;
        }
        match convert(&item, FIELD, budget, spent, build, 1) {
            Ok(document) => {
                if build {
                    items.push(document);
                }
            }
            // Counted only: whether the model takes the item is for the
            // conversion itself to say.
            Err(error) if !build && is_unreadable(&error, py) => {}
            Err(error) if is_unreadable(&error, py) => {
                // What JSON cannot hold, the model may: it says whether it
                // takes the item, and what it refuses is its refusal.
                let model =
                    crate::bind::leaves::facade_attr(py, "protocore.contracts.types", "Message")?;
                let made = model.call_method1("model_validate", (&item,))?;
                let Some(message) = crate::types::contracts::types::shared_message(&made) else {
                    return Err(error);
                };
                if let Some(given) = given.as_deref_mut() {
                    given.push(GivenMessage {
                        index: at,
                        message,
                        object: None,
                    });
                    items.push(Value::Null);
                }
            }
            Err(error) => return Err(error),
        }
        at += 1;
    }
    Ok(Value::Array(items))
}

fn json_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "unit value",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "sequence",
        Value::Object(_) => "map",
    }
}
