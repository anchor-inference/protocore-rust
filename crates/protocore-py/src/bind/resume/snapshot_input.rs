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
//! What is converted is held to an input budget first, walked without
//! recursion, so that a snapshot from an untrusted store cannot exhaust the
//! stack or the memory of the conversion: the nesting depth, the number of
//! values, and the characters of all text (keys included). Past any of the
//! three the resume is refused with `ValueError` naming the field and the
//! limit, before anything changed. The limits are read at each resume from
//! the environment:
//!
//! | variable | default | what |
//! |---|---|---|
//! | `PROTOCORE_SNAPSHOT_MAX_DEPTH` | 256 | levels of nesting below the payload |
//! | `PROTOCORE_SNAPSHOT_MAX_VALUES` | 16 777 216 | values (containers, scalars and keys) |
//! | `PROTOCORE_SNAPSHOT_MAX_TEXT` | 268 435 456 | characters of text and keys |

use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{
    PyBool, PyByteArray, PyBytes, PyDict, PyFloat, PyInt, PyList, PyMapping, PySequence, PyString,
    PyTuple,
};
use serde_json::{Map, Value};

/// The deepest nesting a snapshot may have. A message's metadata and a tool
/// call's arguments are held to `MAX_DATA_NESTING_DEPTH` (200) by their own
/// models, five levels below the payload
/// (`history[i].content_blocks[j].input`), so a payload an engine wrote
/// stays below 206. The conversion recurses once per level; 256 levels
/// convert on a thread of 256 KiB of stack (400 do, 600 overflow it), the
/// smallest the walks of the crate are held to.
pub const DEFAULT_MAX_DEPTH: usize = 256;
/// The most values a snapshot may hold: a history of 3 000 messages is about
/// 10^5; 2^24 leaves two orders of magnitude for long runs.
pub const DEFAULT_MAX_VALUES: usize = 1 << 24;
/// The most characters of text a snapshot may hold (2^28, at most 1 GiB as
/// UTF-8): far more than any context window, and the bound on what one
/// conversion copies.
pub const DEFAULT_MAX_TEXT: usize = 1 << 28;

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
    /// The budget the environment sets, the defaults otherwise.
    pub fn from_env() -> PyResult<Self> {
        Ok(Self {
            max_depth: env_limit("PROTOCORE_SNAPSHOT_MAX_DEPTH", DEFAULT_MAX_DEPTH)?,
            max_values: env_limit("PROTOCORE_SNAPSHOT_MAX_VALUES", DEFAULT_MAX_VALUES)?,
            max_text: env_limit("PROTOCORE_SNAPSHOT_MAX_TEXT", DEFAULT_MAX_TEXT)?,
        })
    }
}

/// What the walk has counted so far, over the whole snapshot.
struct Spent {
    values: usize,
    text: usize,
}

fn over(field: &str, what: String, variable: &str) -> PyErr {
    PyValueError::new_err(format!(
        "the snapshot is refused: field '{field}' {what} (the limit is set by {variable})"
    ))
}

/// Count `value` against the budget, without recursion.
fn walk<'py>(
    value: &Bound<'py, PyAny>,
    field: &str,
    budget: &SnapshotBudget,
    spent: &mut Spent,
) -> PyResult<()> {
    let mut stack: Vec<(Bound<'py, PyAny>, usize)> = vec![(value.clone(), 1)];
    while let Some((value, depth)) = stack.pop() {
        spent.values += 1;
        if spent.values > budget.max_values {
            return Err(over(
                field,
                format!("brings the snapshot past {} values", budget.max_values),
                "PROTOCORE_SNAPSHOT_MAX_VALUES",
            ));
        }
        let mut text = |chars: usize| -> PyResult<()> {
            spent.text = spent.text.saturating_add(chars);
            if spent.text > budget.max_text {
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
        };
        let mut children = |items: Vec<Bound<'py, PyAny>>| -> PyResult<()> {
            if items.is_empty() {
                return Ok(());
            }
            if depth >= budget.max_depth {
                return Err(over(
                    field,
                    format!("nests deeper than {} levels", budget.max_depth),
                    "PROTOCORE_SNAPSHOT_MAX_DEPTH",
                ));
            }
            stack.extend(items.into_iter().map(|item| (item, depth + 1)));
            Ok(())
        };
        if value.is_none()
            || value.is_instance_of::<PyInt>()
            || value.is_instance_of::<PyFloat>()
            || value.is_instance_of::<PyBool>()
        {
            continue;
        }
        if let Ok(string) = value.cast::<PyString>() {
            text(string.len()?)?;
        } else if let Ok(bytes) = value.cast::<PyBytes>() {
            text(bytes.as_bytes().len())?;
        } else if let Ok(bytes) = value.cast::<PyByteArray>() {
            text(bytes.len())?;
        } else if let Ok(dict) = value.cast::<PyDict>() {
            let mut items = Vec::with_capacity(dict.len() * 2);
            for (key, item) in dict.iter() {
                items.push(key);
                items.push(item);
            }
            children(items)?;
        } else if let Ok(list) = value.cast::<PyList>() {
            children(list.iter().collect())?;
        } else if let Ok(tuple) = value.cast::<PyTuple>() {
            children(tuple.iter().collect())?;
        } else if let Ok(mapping) = value.cast::<PyMapping>() {
            let mut items = Vec::new();
            for pair in mapping.items()?.iter() {
                let (key, item): (Bound<'py, PyAny>, Bound<'py, PyAny>) = pair.extract()?;
                items.push(key);
                items.push(item);
            }
            children(items)?;
        } else if let Ok(sequence) = value.cast::<PySequence>() {
            let mut items = Vec::new();
            for item in sequence.try_iter()? {
                items.push(item?);
            }
            children(items)?;
        }
    }
    Ok(())
}

/// The fields of `migrated` the resume reads, converted to JSON within the
/// budget; every other key is left unread.
pub fn snapshot_document(
    migrated: &Bound<'_, PyAny>,
    budget: &SnapshotBudget,
) -> PyResult<Map<String, Value>> {
    let Ok(payload) = migrated.cast::<PyDict>() else {
        // Not a dict: the conversion says what it is not.
        return pythonize::depythonize(migrated)
            .map_err(|e| PyValueError::new_err(format!("the snapshot is not JSON: {e}")));
    };
    let mut spent = Spent { values: 0, text: 0 };
    let mut out = Map::new();
    for (key, value) in payload.iter() {
        let Ok(key) = key.cast::<PyString>() else {
            continue;
        };
        let key = key.to_str()?;
        if !protocore::runtime::query_engine::resume::is_snapshot_field(key) {
            continue;
        }
        walk(&value, key, budget, &mut spent)?;
        let document: Value = pythonize::depythonize(&value).map_err(|e| {
            PyValueError::new_err(format!("the snapshot is not JSON: field '{key}': {e}"))
        })?;
        out.insert(key.to_owned(), document);
    }
    Ok(out)
}
