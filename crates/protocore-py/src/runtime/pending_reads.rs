// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use indexmap::IndexMap;
use pyo3::prelude::*;
use pyo3::types::{PyList, PyModule, PyTuple};
use serde_json::Value;

use protocore::runtime::pending_reads::{self as gate, FORCED_TOOL_NAME};

use crate::compat::{py_to_value, register_submodule};

/// The name the reference's logger carries, which a caller filters on.
const LOGGER_NAME: &str = "protocore.runtime.pending_reads";

/// Write one already-formatted diagnostic through the host's own logging.
///
/// Every state the gate can be in leaves one of these behind, and a caller
/// reads them back off the record, so they go through the interpreter's
/// logging rather than any parallel channel this crate could invent.
fn warn(py: Python<'_>, message: &str) -> PyResult<()> {
    let logger = py
        .import("protocore.logging_utils")?
        .call_method1("get_logger", (LOGGER_NAME,))?;
    logger.call_method1("warning", (message,))?;
    Ok(())
}

fn rc_of<'py>(engine: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    engine.getattr("config")?.getattr("rc")
}

fn run_id_of(engine: &Bound<'_, PyAny>) -> PyResult<String> {
    engine.getattr("config")?.getattr("run_id")?.extract()
}

fn pending_of(engine: &Bound<'_, PyAny>) -> PyResult<Vec<String>> {
    engine.getattr("_pending_read_paths")?.extract()
}

fn set_members(engine: &Bound<'_, PyAny>, name: &str) -> PyResult<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for item in engine.getattr(name)?.try_iter()? {
        out.push(item?.extract()?);
    }
    Ok(out)
}

/// Whether the read-back gate is enabled for this engine.
#[pyfunction]
#[pyo3(name = "is_enabled")]
fn is_enabled_py(engine: Bound<'_, PyAny>) -> PyResult<bool> {
    rc_of(&engine)?.getattr("pending_reads_enabled")?.extract()
}

/// Remember a successful read and clear whatever it satisfies.
fn record_read(engine: &Bound<'_, PyAny>, read_path: &str) -> PyResult<()> {
    engine
        .getattr("_pending_reads_satisfied")?
        .call_method1("add", (gate::normalise(read_path),))?;
    let pending = pending_of(engine)?;
    let remaining: Vec<String> = pending
        .iter()
        .filter(|declared| !gate::same_file(declared, read_path))
        .cloned()
        .collect();
    if remaining.len() != pending.len() {
        let py = engine.py();
        engine.setattr("_pending_read_paths", PyList::new(py, remaining)?)?;
        // A productive forced turn buys back the whole budget: what is bounded
        // is the run of CONSECUTIVE turns that cleared nothing, so a caller
        // working through five declared files is never starved by its own
        // progress.
        engine.setattr("_pending_reads_forced_attempts", 0_i64)?;
    }
    Ok(())
}

/// Add newly declared paths to the pending set, subject to the cap.
fn record_declarations(engine: &Bound<'_, PyAny>, declared: &[String]) -> PyResult<()> {
    let py = engine.py();
    let cap: i64 = rc_of(engine)?
        .getattr("pending_reads_max_paths")?
        .extract()?;
    let run_id = run_id_of(engine)?;
    let satisfied = set_members(engine, "_pending_reads_satisfied")?;
    let abandoned = set_members(engine, "_pending_reads_abandoned")?;
    for path in declared {
        let held = engine.getattr("_pending_read_paths")?;
        let current: Vec<String> = held.extract()?;
        if current.len() as i64 >= cap {
            warn(py, &gate::cap_reached_line(&run_id, cap, path))?;
            return Ok(());
        }
        if gate::matches_any(&satisfied, path) || gate::matches_any(&abandoned, path) {
            continue;
        }
        if gate::matches_any(&current, path) {
            continue;
        }
        held.call_method1("append", (path,))?;
    }
    Ok(())
}

/// Fold one tool result into the pending read-back set.
///
/// Two independent effects, in this order. A successful read clears every
/// pending entry it satisfies, resets the consecutive-attempt counter, and is
/// remembered for the rest of the run, so a path read BEFORE a tool declared
/// it is never forced at all — the contract is that the file was opened, not
/// that the runtime coerced it. And a successful result carrying declared
/// paths adds them, skipping ones already read, ones already given up on, and
/// anything past the cap; several declarations in one turn accumulate, because
/// a fan-out of three delegations owes three sets of reads.
///
/// An ERROR result never engages the gate: a tool that failed may name files
/// it never finished writing, and forcing reads of those would spend the whole
/// attempt budget on files that cannot exist.
#[pyfunction]
#[pyo3(name = "observe_tool_result")]
#[pyo3(signature = (engine, tool_call, metadata, *, is_error))]
fn observe_tool_result_py(
    engine: Bound<'_, PyAny>,
    tool_call: Bound<'_, PyAny>,
    metadata: Option<Bound<'_, PyAny>>,
    is_error: bool,
) -> PyResult<()> {
    if !is_enabled_py(engine.clone())? {
        return Ok(());
    }
    let name: String = tool_call.getattr("name")?.extract()?;
    if name == FORCED_TOOL_NAME && !is_error {
        let arguments = tool_call.getattr("arguments")?;
        let read = match py_to_value(&arguments)? {
            Value::Object(map) => {
                let args: IndexMap<String, Value> = map.into_iter().collect();
                gate::resolve_path_from_args(&args)
            }
            _ => None,
        };
        if let Some(read_path) = read {
            record_read(&engine, &read_path)?;
        }
    }
    if is_error {
        return Ok(());
    }
    let carried = match metadata {
        None => None,
        Some(obj) if obj.is_none() => None,
        Some(obj) => match py_to_value(&obj)? {
            Value::Object(map) => Some(map.into_iter().collect::<IndexMap<String, Value>>()),
            _ => None,
        },
    };
    let declared = gate::declared_paths(carried.as_ref());
    if !declared.is_empty() {
        record_declarations(&engine, &declared)?;
    }
    Ok(())
}

/// The paths the caller still owes a read, in declaration order.
#[pyfunction]
#[pyo3(name = "pending_paths")]
fn pending_paths_py(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    Ok(PyTuple::new(py, pending_of(&engine)?)?.into_any().unbind())
}

/// The tool to force on this stream, or `None` to force nothing.
#[pyfunction]
#[pyo3(name = "peek_forced_tool")]
fn peek_forced_tool_py(engine: Bound<'_, PyAny>) -> PyResult<Option<String>> {
    let enabled = is_enabled_py(engine.clone())?;
    let pending = pending_of(&engine)?;
    let attempts: i64 = engine
        .getattr("_pending_reads_forced_attempts")?
        .extract()?;
    let max_attempts: i64 = rc_of(&engine)?
        .getattr("pending_reads_max_forced_attempts")?
        .extract()?;
    Ok(gate::peek_forced_tool(enabled, pending.len(), attempts, max_attempts).map(str::to_string))
}

/// Spend one attempt on the pending set.
///
/// Called ONLY when the read tool was actually named on the request. A turn
/// where the tool could not be forced is not charged: unlike an obligation the
/// caller declared up front, an unforceable read-back is not a promise broken,
/// and charging for a turn the model was never offered the tool on would spend
/// the budget on streams that could not possibly have paid it.
///
/// The charge lands BEFORE the stream rather than after its result, because
/// the turn that matters most for the bound is the one where the model ignores
/// the forced choice and returns no call at all.
///
/// This is also the one point at which the gate provably engaged, so it is
/// where the engagement is recorded.
#[pyfunction]
#[pyo3(name = "charge_forced_attempt")]
fn charge_forced_attempt_py(engine: Bound<'_, PyAny>) -> PyResult<()> {
    let py = engine.py();
    let attempts: i64 = engine
        .getattr("_pending_reads_forced_attempts")?
        .extract()?;
    let charged = attempts + 1;
    engine.setattr("_pending_reads_forced_attempts", charged)?;
    let max_attempts: i64 = rc_of(&engine)?
        .getattr("pending_reads_max_forced_attempts")?
        .extract()?;
    let pending = pending_of(&engine)?;
    warn(
        py,
        &gate::forced_line(&run_id_of(&engine)?, charged, max_attempts, &pending),
    )
}

/// Record a turn on which the gate WANTED to force a read and could not.
///
/// Neither such turn is charged, so without this line the run looks exactly
/// like one in which the gate never engaged at all: the same absent forced
/// choice, the same untouched counter, the same silence. Those two states
/// demand opposite fixes — one is a surface problem, the other a declaration
/// problem — and telling them apart after the fact is the whole point of it.
///
/// Purely diagnostic: it reads state and writes a record, and no caller
/// branches on it.
#[pyfunction]
#[pyo3(name = "note_not_forced")]
#[pyo3(signature = (engine, *, reason))]
fn note_not_forced_py(engine: Bound<'_, PyAny>, reason: &str) -> PyResult<()> {
    if !is_enabled_py(engine.clone())? {
        return Ok(());
    }
    let py = engine.py();
    let attempts: i64 = engine
        .getattr("_pending_reads_forced_attempts")?
        .extract()?;
    let max_attempts: i64 = rc_of(&engine)?
        .getattr("pending_reads_max_forced_attempts")?
        .extract()?;
    let pending = pending_of(&engine)?;
    warn(
        py,
        &gate::not_forced_line(
            &run_id_of(&engine)?,
            reason,
            attempts,
            max_attempts,
            &pending,
        ),
    )
}

/// Give up on the pending set once its attempt budget is spent.
///
/// Returns the abandoned paths, so the caller can say so in the run's event
/// stream. They are remembered and never forced again, the counter resets, and
/// the agent gets its full freedom back at once — a file that does not exist,
/// or a model that will not read the one it was given, costs a bounded number
/// of turns and then nothing at all. A LATER declaration of a DIFFERENT file
/// still engages the gate normally: the budget bounds one unproductive streak,
/// not the mechanism for the rest of the run.
#[pyfunction]
#[pyo3(name = "release_exhausted")]
fn release_exhausted_py(py: Python<'_>, engine: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let empty = || PyTuple::empty(py).into_any().unbind();
    if !is_enabled_py(engine.clone())? {
        return Ok(empty());
    }
    let pending = pending_of(&engine)?;
    let attempts: i64 = engine
        .getattr("_pending_reads_forced_attempts")?
        .extract()?;
    let max_attempts: i64 = rc_of(&engine)?
        .getattr("pending_reads_max_forced_attempts")?
        .extract()?;
    if pending.is_empty() || !gate::attempts_exhausted(attempts, max_attempts) {
        return Ok(empty());
    }
    let normalised: Vec<String> = pending.iter().map(|path| gate::normalise(path)).collect();
    engine
        .getattr("_pending_reads_abandoned")?
        .call_method1("update", (PyList::new(py, normalised)?,))?;
    engine.setattr("_pending_read_paths", PyList::empty(py))?;
    engine.setattr("_pending_reads_forced_attempts", 0_i64)?;
    warn(
        py,
        &gate::release_exhausted_line(&run_id_of(&engine)?, max_attempts, &pending),
    )?;
    Ok(PyTuple::new(py, pending)?.into_any().unbind())
}

/// Resolve a file path out of a tool call's arguments.
///
/// Both spellings are accepted: the read tool's canonical field is
/// `file_path`, `path` is its alias, and the model reaches for either.
#[pyfunction]
#[pyo3(name = "_resolve_path_from_args")]
fn resolve_path_from_args_py(args: &Bound<'_, PyAny>) -> PyResult<Option<String>> {
    let stated: indexmap::IndexMap<String, serde_json::Value> =
        crate::compat::load_value(crate::compat::py_to_value(args)?)
            .map_err(pyo3::exceptions::PyValueError::new_err)?;
    Ok(gate::resolve_path_from_args(&stated))
}

/// Normalise a path for comparison: POSIX separators, no leading `./`.
#[pyfunction]
#[pyo3(name = "_normalise")]
fn normalise_py(path: &str) -> String {
    gate::normalise(path)
}

/// Whether reading one path satisfies a declaration of the other.
#[pyfunction]
#[pyo3(name = "_same_file")]
fn same_file_py(declared: &str, read: &str) -> bool {
    gate::same_file(declared, read)
}

/// Whether this run has already read a path, or an equivalent form of it.
#[pyfunction]
#[pyo3(name = "_already_read")]
fn already_read_py(engine: &Bound<'_, PyAny>, path: &str) -> PyResult<bool> {
    Ok(gate::matches_any(
        &set_members(engine, "_pending_reads_satisfied")?,
        path,
    ))
}

/// Whether the gate has already given up on a path this run.
#[pyfunction]
#[pyo3(name = "_abandoned")]
fn abandoned_py(engine: &Bound<'_, PyAny>, path: &str) -> PyResult<bool> {
    Ok(gate::matches_any(
        &set_members(engine, "_pending_reads_abandoned")?,
        path,
    ))
}

/// The declared read-back paths a tool result carries.
///
/// Tolerant by construction: the value crosses a tool boundary, so anything
/// that is not a list of non-empty strings is ignored rather than raised on.
#[pyfunction]
#[pyo3(name = "_declared_paths")]
fn declared_paths_py(metadata: Option<&Bound<'_, PyAny>>) -> PyResult<Vec<String>> {
    let Some(metadata) = metadata.filter(|value| !value.is_none()) else {
        return Ok(Vec::new());
    };
    let stated: indexmap::IndexMap<String, serde_json::Value> =
        match crate::compat::load_value(crate::compat::py_to_value(metadata)?) {
            Ok(stated) => stated,
            Err(_) => return Ok(Vec::new()),
        };
    Ok(gate::declared_paths(Some(&stated)))
}

/// Remember a successful read and clear whatever it satisfies.
#[pyfunction]
#[pyo3(name = "_record_read")]
fn record_read_py(engine: &Bound<'_, PyAny>, read_path: &str) -> PyResult<()> {
    record_read(engine, read_path)
}

/// Add newly declared paths to the pending set, subject to the cap.
#[pyfunction]
#[pyo3(name = "_record_declarations")]
fn record_declarations_py(engine: &Bound<'_, PyAny>, declared: Vec<String>) -> PyResult<()> {
    record_declarations(engine, &declared)
}

/// Whether the forced-read budget is spent.
#[pyfunction]
#[pyo3(name = "_attempts_exhausted")]
fn attempts_exhausted_py(forced_attempts: i64, max_forced_attempts: i64) -> bool {
    gate::attempts_exhausted(forced_attempts, max_forced_attempts)
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "pending_reads",
        "protocore._native.runtime.pending_reads",
    )?;
    m.add("FORCED_TOOL_NAME", FORCED_TOOL_NAME)?;
    m.add_function(wrap_pyfunction!(is_enabled_py, &m)?)?;
    m.add_function(wrap_pyfunction!(observe_tool_result_py, &m)?)?;
    m.add_function(wrap_pyfunction!(pending_paths_py, &m)?)?;
    m.add_function(wrap_pyfunction!(peek_forced_tool_py, &m)?)?;
    m.add_function(wrap_pyfunction!(charge_forced_attempt_py, &m)?)?;
    m.add_function(wrap_pyfunction!(note_not_forced_py, &m)?)?;
    m.add_function(wrap_pyfunction!(release_exhausted_py, &m)?)?;
    for function in [
        wrap_pyfunction!(resolve_path_from_args_py, &m)?,
        wrap_pyfunction!(normalise_py, &m)?,
        wrap_pyfunction!(same_file_py, &m)?,
        wrap_pyfunction!(already_read_py, &m)?,
        wrap_pyfunction!(abandoned_py, &m)?,
        wrap_pyfunction!(declared_paths_py, &m)?,
        wrap_pyfunction!(record_read_py, &m)?,
        wrap_pyfunction!(record_declarations_py, &m)?,
        wrap_pyfunction!(attempts_exhausted_py, &m)?,
    ] {
        m.add_function(function)?;
    }
    Ok(())
}
