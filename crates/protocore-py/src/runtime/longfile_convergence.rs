// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use indexmap::IndexMap;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyModule};
use serde_json::Value;

use protocore::runtime::longfile_convergence::{
    self as lfc, ConvergenceState, FINALIZE_FILE_TOOL_NAME, FORCE_NEXT_TOOL_ATTR,
    TURN_ADDED_BYTES_ATTR,
};

use crate::compat::{py_to_value, register_submodule};
use crate::contracts::runtime_constants::snapshot_from_py;

/// The logger name the reference's own diagnostics carry.
const LOGGER_NAME: &str = "protocore.runtime.longfile_convergence";

fn warn(py: Python<'_>, message: &str) -> PyResult<()> {
    py.import("protocore.logging_utils")?
        .call_method1("get_logger", (LOGGER_NAME,))?
        .call_method1("warning", (message,))?;
    Ok(())
}

fn rc_of(
    engine: &Bound<'_, PyAny>,
) -> PyResult<protocore::contracts::runtime_constants::RuntimeConstants> {
    snapshot_from_py(&engine.getattr("config")?.getattr("rc")?)
}

fn strings_of(engine: &Bound<'_, PyAny>, name: &str) -> PyResult<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for item in engine.getattr(name)?.try_iter()? {
        out.push(item?.extract()?);
    }
    Ok(out)
}

fn read_state(engine: &Bound<'_, PyAny>) -> PyResult<ConvergenceState> {
    let mut appends: IndexMap<String, i64> = IndexMap::new();
    let held = engine.getattr("_longfile_appends_per_path")?;
    for key in held.call_method0("keys")?.try_iter()? {
        let key = key?;
        let name: String = key.extract()?;
        let count: i64 = held.get_item(&key)?.extract()?;
        appends.insert(name, count);
    }
    Ok(ConvergenceState {
        active_path: engine.getattr("_longfile_active_path")?.extract()?,
        active_file_bytes: engine.getattr("_longfile_active_file_bytes")?.extract()?,
        active_file_lines: engine.getattr("_longfile_active_file_lines")?.extract()?,
        last_mutation_truncated: engine
            .getattr("_longfile_last_mutation_truncated")?
            .extract()?,
        finalized: engine.getattr("_longfile_finalized")?.extract()?,
        mutation_deltas: engine.getattr("_longfile_mutation_deltas")?.extract()?,
        truncated_paths: strings_of(engine, "_longfile_truncated_paths")?,
        appends_per_path: appends,
        turns_since_last_byte_adding_mutation: engine
            .getattr("_turns_since_last_byte_adding_mutation")?
            .extract()?,
        forced_appends: engine.getattr("_longfile_forced_appends")?.extract()?,
        forced_finalizes: engine.getattr("_longfile_forced_finalizes")?.extract()?,
    })
}

/// Write the state back, mutating the collections the host owns in place.
///
/// The loose collections are the caller's own objects, so they are emptied and
/// refilled rather than replaced: a host holding a reference to one keeps
/// seeing what the run is doing to it.
fn write_state(engine: &Bound<'_, PyAny>, state: &ConvergenceState) -> PyResult<()> {
    let py = engine.py();
    engine.setattr("_longfile_active_path", state.active_path.clone())?;
    engine.setattr("_longfile_active_file_bytes", state.active_file_bytes)?;
    engine.setattr("_longfile_active_file_lines", state.active_file_lines)?;
    engine.setattr(
        "_longfile_last_mutation_truncated",
        state.last_mutation_truncated,
    )?;
    engine.setattr("_longfile_finalized", state.finalized)?;
    engine.setattr(
        "_turns_since_last_byte_adding_mutation",
        state.turns_since_last_byte_adding_mutation,
    )?;
    engine.setattr("_longfile_forced_appends", state.forced_appends)?;
    engine.setattr("_longfile_forced_finalizes", state.forced_finalizes)?;

    let deltas = engine.getattr("_longfile_mutation_deltas")?;
    deltas.call_method0("clear")?;
    deltas.call_method1("extend", (PyList::new(py, &state.mutation_deltas)?,))?;

    let truncated = engine.getattr("_longfile_truncated_paths")?;
    truncated.call_method0("clear")?;
    truncated.call_method1("update", (PyList::new(py, &state.truncated_paths)?,))?;

    let appends = engine.getattr("_longfile_appends_per_path")?;
    appends.call_method0("clear")?;
    let rebuilt = PyDict::new(py);
    for (path, count) in &state.appends_per_path {
        rebuilt.set_item(path, count)?;
    }
    appends.call_method1("update", (rebuilt,))?;
    Ok(())
}

/// A call's arguments as data, whichever way the caller carries them.
fn call_arguments(tool_call: &Bound<'_, PyAny>) -> PyResult<IndexMap<String, Value>> {
    let Ok(arguments) = tool_call.getattr("arguments") else {
        return Ok(IndexMap::new());
    };
    Ok(match py_to_value(&arguments)? {
        Value::Object(map) => map.into_iter().collect(),
        _ => IndexMap::new(),
    })
}

/// Whether the convergence driver is enabled for this engine.
#[pyfunction]
#[pyo3(name = "is_enabled")]
fn is_enabled_py(engine: Bound<'_, PyAny>) -> PyResult<bool> {
    engine
        .getattr("config")?
        .getattr("rc")?
        .getattr("longfile_convergence_enabled")?
        .extract()
}

/// Record one tool result's effect on byte production.
#[pyfunction]
#[pyo3(name = "observe_tool_result")]
#[pyo3(signature = (engine, tool_call, content, *, is_error, keep_truncated=false))]
fn observe_tool_result_py(
    engine: Bound<'_, PyAny>,
    tool_call: Bound<'_, PyAny>,
    content: &str,
    is_error: bool,
    keep_truncated: bool,
) -> PyResult<()> {
    if !is_enabled_py(engine.clone())? {
        return Ok(());
    }
    let name: String = tool_call.getattr("name")?.extract()?;
    let args = call_arguments(&tool_call)?;
    let mut state = read_state(&engine)?;
    let added =
        lfc::observe_tool_result(&mut state, &name, &args, content, is_error, keep_truncated);
    write_state(&engine, &state)?;
    if added {
        engine.setattr(TURN_ADDED_BYTES_ATTR, true)?;
    }
    Ok(())
}

/// Mark the active file's tail mid-content and record the truncation latch.
#[pyfunction]
#[pyo3(name = "note_truncated_mutation")]
fn note_truncated_mutation_py(engine: Bound<'_, PyAny>, path: Option<String>) -> PyResult<()> {
    if !is_enabled_py(engine.clone())? {
        return Ok(());
    }
    let mut state = read_state(&engine)?;
    lfc::note_truncated_mutation(&mut state, path.as_deref());
    write_state(&engine, &state)
}

/// Advance the stall clock for one completed assistant turn.
#[pyfunction]
#[pyo3(name = "register_turn_byte_production")]
#[pyo3(signature = (engine, *, added_bytes))]
fn register_turn_byte_production_py(engine: Bound<'_, PyAny>, added_bytes: bool) -> PyResult<()> {
    if !is_enabled_py(engine.clone())? {
        return Ok(());
    }
    if added_bytes {
        return Ok(());
    }
    let advanced: i64 = engine
        .getattr("_turns_since_last_byte_adding_mutation")?
        .extract::<i64>()?
        + 1;
    engine.setattr("_turns_since_last_byte_adding_mutation", advanced)
}

/// Read and clear the per-turn flag, then advance the stall clock.
///
/// Called exactly once per completed assistant turn, at both seams. The flag
/// is cleared whether or not the driver is enabled, so a later enable does not
/// meet a stale one.
#[pyfunction]
#[pyo3(name = "register_completed_turn")]
fn register_completed_turn_py(engine: Bound<'_, PyAny>) -> PyResult<()> {
    let added_bytes = engine
        .getattr(TURN_ADDED_BYTES_ATTR)
        .ok()
        .and_then(|value| value.is_truthy().ok())
        .unwrap_or(false);
    engine.setattr(TURN_ADDED_BYTES_ATTR, false)?;
    register_turn_byte_production_py(engine, added_bytes)
}

/// Bytes currently written for the active large-file artifact.
#[pyfunction]
#[pyo3(name = "active_file_bytes")]
fn active_file_bytes_py(engine: Bound<'_, PyAny>) -> PyResult<i64> {
    Ok(lfc::active_file_bytes(&read_state(&engine)?))
}

/// Whether the active file is large enough to permit a forced seal.
#[pyfunction]
#[pyo3(name = "finalize_permitted")]
fn finalize_permitted_py(engine: Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(lfc::finalize_permitted(
        &read_state(&engine)?,
        &rc_of(&engine)?,
    ))
}

/// Whether the file is both at its floor and not on a truncated tail.
#[pyfunction]
#[pyo3(name = "plausibly_complete")]
fn plausibly_complete_py(engine: Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(lfc::plausibly_complete(
        &read_state(&engine)?,
        &rc_of(&engine)?,
    ))
}

/// Whether the bound path has had a truncation recorded this run.
#[pyfunction]
#[pyo3(name = "active_path_truncation_seen")]
fn active_path_truncation_seen_py(engine: Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(lfc::active_path_truncation_seen(&read_state(&engine)?))
}

/// Whether the active path has hit the per-path forced-append breaker.
#[pyfunction]
#[pyo3(name = "append_breaker_tripped")]
fn append_breaker_tripped_py(engine: Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(lfc::append_breaker_tripped(
        &read_state(&engine)?,
        &rc_of(&engine)?,
    ))
}

/// The forced tool for the next assistant stream, or `None` to force nothing.
#[pyfunction]
#[pyo3(name = "decide_next_forced_tool")]
fn decide_next_forced_tool_py(engine: Bound<'_, PyAny>) -> PyResult<Option<String>> {
    if !is_enabled_py(engine.clone())? {
        return Ok(None);
    }
    Ok(
        lfc::decide_next_forced_tool(&read_state(&engine)?, &rc_of(&engine)?)
            .map(|tool| tool.as_str().to_string()),
    )
}

/// Whether there is an artifact worth sealing at the end of the run.
#[pyfunction]
#[pyo3(name = "terminal_seal_required")]
fn terminal_seal_required_py(engine: Bound<'_, PyAny>) -> PyResult<bool> {
    if !is_enabled_py(engine.clone())? {
        return Ok(false);
    }
    Ok(lfc::terminal_seal_required(
        &read_state(&engine)?,
        &rc_of(&engine)?,
    ))
}

/// Charge one forced append against the per-run budget.
#[pyfunction]
#[pyo3(name = "commit_forced_append")]
fn commit_forced_append_py(engine: Bound<'_, PyAny>) -> PyResult<()> {
    let charged: i64 = engine
        .getattr("_longfile_forced_appends")?
        .extract::<i64>()?
        + 1;
    engine.setattr("_longfile_forced_appends", charged)?;
    engine.setattr("_turns_since_last_byte_adding_mutation", 0_i64)
}

/// Charge one forced seal against the per-run budget.
#[pyfunction]
#[pyo3(name = "commit_forced_finalize")]
fn commit_forced_finalize_py(engine: Bound<'_, PyAny>) -> PyResult<()> {
    let charged: i64 = engine
        .getattr("_longfile_forced_finalizes")?
        .extract::<i64>()?
        + 1;
    engine.setattr("_longfile_forced_finalizes", charged)
}

/// Record the forced choice for the next assistant stream.
#[pyfunction]
#[pyo3(name = "set_force_next_tool")]
fn set_force_next_tool_py(engine: Bound<'_, PyAny>, tool_name: &str) -> PyResult<()> {
    engine.setattr(FORCE_NEXT_TOOL_ATTR, tool_name)
}

/// Read the pending forced choice WITHOUT consuming it.
///
/// The stream builder has to inspect the hint before popping it: a clipped
/// surface may not carry the tool, and burning the budget on a stream the
/// model was never offered it on is exactly the failure that drops the force
/// silently while the message and the charge are already settled.
#[pyfunction]
#[pyo3(name = "peek_force_next_tool")]
fn peek_force_next_tool_py(engine: Bound<'_, PyAny>) -> PyResult<Option<String>> {
    Ok(engine
        .getattr(FORCE_NEXT_TOOL_ATTR)
        .ok()
        .and_then(|value| value.extract::<String>().ok()))
}

/// Pop the pending forced choice, consumed once.
///
/// A caller that has to gate the pop on the tool being on the surface peeks
/// first and calls this only then; otherwise the hint is dropped while the
/// model is never offered the tool.
#[pyfunction]
#[pyo3(name = "take_force_next_tool")]
fn take_force_next_tool_py(engine: Bound<'_, PyAny>) -> PyResult<Option<String>> {
    let Some(held) = engine.getattr(FORCE_NEXT_TOOL_ATTR).ok() else {
        return Ok(None);
    };
    if !held.is_none() {
        engine.setattr(FORCE_NEXT_TOOL_ATTR, engine.py().None())?;
    }
    Ok(held.extract::<String>().ok())
}

/// Every write call the transcript still carries a body for, in order.
fn history_calls(engine: &Bound<'_, PyAny>) -> PyResult<Vec<(String, IndexMap<String, Value>)>> {
    let mut calls: Vec<(String, IndexMap<String, Value>)> = Vec::new();
    for message in engine.getattr("history")?.try_iter()? {
        let message = message?;
        let Ok(blocks) = message.getattr("content_blocks") else {
            continue;
        };
        for block in blocks.try_iter()? {
            let block = block?;
            let Ok(name) = block.getattr("name") else {
                continue;
            };
            let Ok(name) = name.extract::<String>() else {
                continue;
            };
            // A block carries its arguments either already parsed or as the
            // JSON the wire brought; both spellings are read.
            let args = if let Ok(arguments) = block.getattr("arguments") {
                match py_to_value(&arguments)? {
                    Value::Object(map) => map.into_iter().collect(),
                    _ => IndexMap::new(),
                }
            } else if let Ok(raw) = block.getattr("arguments_json") {
                match raw.extract::<String>() {
                    Ok(text) => match serde_json::from_str::<Value>(&text) {
                        Ok(Value::Object(map)) => map.into_iter().collect(),
                        _ => continue,
                    },
                    Err(_) => continue,
                }
            } else {
                continue;
            };
            calls.push((name, args));
        }
    }
    Ok(calls)
}

/// Build the bilingual continue message with its tail anchor.
///
/// States the file's current bytes and lines and no byte target — stating one
/// made a weak model pad a legitimately small file — forbids stopping, and
/// never says the work is safe on disk. The floor is kept among the fields it
/// will substitute purely so an existing override that still names it keeps
/// formatting.
/// The tail of the active file: the last characters the model wrote to it.
///
/// Core has no workspace read, so the anchor comes from the model's OWN most
/// recent content-mutating call to the active path — that call's body is
/// exactly what was just appended, and its tail is where to continue from. A
/// history whose bodies have been compacted away yields nothing, which is
/// acceptable: the byte count and the directive still stand. Never raises.
#[pyfunction]
#[pyo3(name = "_active_file_tail")]
fn active_file_tail_py(engine: Bound<'_, PyAny>, chars: i64) -> PyResult<String> {
    let state = read_state(&engine)?;
    Ok(lfc::active_file_tail(
        &state,
        chars,
        &history_calls(&engine)?,
    ))
}

#[pyfunction]
#[pyo3(name = "build_continue_message")]
fn build_continue_message_py(engine: Bound<'_, PyAny>) -> PyResult<String> {
    let py = engine.py();
    let state = read_state(&engine)?;
    let rc = rc_of(&engine)?;
    let tail = lfc::active_file_tail(
        &state,
        rc.longfile_tail_anchor_chars,
        &history_calls(&engine)?,
    );
    let fields = lfc::continue_message_fields(&state, &rc, &tail);
    let (english, unknown_en) =
        lfc::render_continue_message(&rc.longfile_continue_message_en, &fields);
    let (russian, unknown_ru) =
        lfc::render_continue_message(&rc.longfile_continue_message_ru, &fields);
    let mut reported: Vec<String> = Vec::new();
    for name in unknown_en.into_iter().chain(unknown_ru) {
        if reported.iter().any(|seen| seen == &name) {
            continue;
        }
        warn(
            py,
            &format!(
                "longfile continue message references unknown placeholder '{name}'; known keys are path, file_bytes, file_lines, expected_floor_bytes, tail"
            ),
        )?;
        reported.push(name);
    }
    Ok(format!("{english}\n\n{russian}"))
}

/// Read a strictly positive whole number out of a result payload.
#[pyfunction]
#[pyo3(name = "_int_field")]
fn int_field_py(payload: &Bound<'_, PyAny>, key: &str) -> PyResult<Option<i64>> {
    let Ok(stated) = crate::compat::py_to_value(payload) else {
        return Ok(None);
    };
    let serde_json::Value::Object(map) = stated else {
        return Ok(None);
    };
    Ok(lfc::int_field(&map, key))
}

/// Parse a write result into the bytes it added, the file's size and its lines.
///
/// Never raises: a parse failure is "no bytes", which advances the stall
/// counter, and that is the safe direction — drive more production, never a
/// premature seal.
#[pyfunction]
#[pyo3(name = "_parse_byte_result")]
fn parse_byte_result_py(
    tool_call: &Bound<'_, PyAny>,
    content: &str,
) -> PyResult<Option<(i64, Option<i64>, Option<i64>)>> {
    let name: String = tool_call.getattr("name")?.extract()?;
    Ok(lfc::parse_byte_result(&name, content))
}

/// The file a write call targets, or nothing when it names none.
#[pyfunction]
#[pyo3(name = "_resolve_write_path")]
fn resolve_write_path_py(tool_call: &Bound<'_, PyAny>) -> PyResult<Option<String>> {
    let arguments = tool_call.getattr("arguments")?;
    if arguments.cast::<PyDict>().is_err() {
        return Ok(None);
    }
    resolve_path_from_args_py(&arguments)
}

/// Resolve a file path out of a call's arguments.
#[pyfunction]
#[pyo3(name = "_resolve_path_from_args")]
fn resolve_path_from_args_py(args: &Bound<'_, PyAny>) -> PyResult<Option<String>> {
    let stated: indexmap::IndexMap<String, serde_json::Value> =
        match crate::compat::load_value(crate::compat::py_to_value(args)?) {
            Ok(stated) => stated,
            Err(_) => return Ok(None),
        };
    Ok(lfc::resolve_path_from_args(&stated))
}

/// The full-file line count after a byte-adding mutation.
#[pyfunction]
#[pyo3(name = "_resolve_file_lines", signature = (tool_call, reported_lines, *, fallback))]
fn resolve_file_lines_py(
    tool_call: &Bound<'_, PyAny>,
    reported_lines: Option<i64>,
    fallback: i64,
) -> PyResult<i64> {
    let name: String = tool_call.getattr("name")?.extract()?;
    let arguments = tool_call.getattr("arguments")?;
    let stated: indexmap::IndexMap<String, serde_json::Value> =
        crate::compat::load_value(crate::compat::py_to_value(&arguments)?).unwrap_or_default();
    Ok(lfc::resolve_file_lines(
        &name,
        &stated,
        reported_lines,
        fallback,
    ))
}

/// The smallest a file may be before a forced seal is permitted.
#[pyfunction]
#[pyo3(name = "_finalize_floor")]
fn finalize_floor_py(rc: &Bound<'_, PyAny>) -> PyResult<i64> {
    Ok(lfc::finalize_floor(&snapshot_from_py(rc)?))
}

/// Whether the active file is below its expected-complete floor.
#[pyfunction]
#[pyo3(name = "_below_expected_floor")]
fn below_expected_floor_py(engine: Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(lfc::below_expected_floor(
        &read_state(&engine)?,
        &rc_of(&engine)?,
    ))
}

/// Whether the body has stopped growing across the recent mutations.
#[pyfunction]
#[pyo3(name = "_plateau_reached")]
fn plateau_reached_py(engine: Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(lfc::plateau_reached(
        &read_state(&engine)?,
        &rc_of(&engine)?,
    ))
}

/// Whether the run has stalled on a file it tried to produce large.
#[pyfunction]
#[pyo3(name = "_stall_detected")]
fn stall_detected_py(engine: Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(lfc::stall_detected(&read_state(&engine)?, &rc_of(&engine)?))
}

/// A tool-use block as the name it calls and the arguments it calls with.
///
/// Tolerant of the block's shape: the arguments arrive as a mapping or as the
/// text of one.
#[pyfunction]
#[pyo3(name = "_tool_use_block")]
fn tool_use_block_py(
    py: Python<'_>,
    block: &Bound<'_, PyAny>,
) -> PyResult<Option<(String, Py<PyAny>)>> {
    let Ok(name) = block.getattr("name") else {
        return Ok(None);
    };
    let Ok(name) = name.extract::<String>() else {
        return Ok(None);
    };
    if let Ok(arguments) = block.getattr("arguments")
        && let Ok(mapping) = arguments.cast::<PyDict>()
    {
        return Ok(Some((name, mapping.clone().into_any().unbind())));
    }
    let Ok(stated) = block.getattr("arguments_json") else {
        return Ok(None);
    };
    let Ok(text) = stated.extract::<String>() else {
        return Ok(None);
    };
    let Ok(serde_json::Value::Object(parsed)) = serde_json::from_str::<serde_json::Value>(&text)
    else {
        return Ok(None);
    };
    Ok(Some((
        name,
        crate::compat::json_to_py(py, &serde_json::Value::Object(parsed))?,
    )))
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "longfile_convergence",
        "protocore._native.runtime.longfile_convergence",
    )?;
    m.add("FINALIZE_FILE_TOOL_NAME", FINALIZE_FILE_TOOL_NAME)?;
    m.add("FORCE_NEXT_TOOL_ATTR", FORCE_NEXT_TOOL_ATTR)?;
    m.add_function(wrap_pyfunction!(is_enabled_py, &m)?)?;
    m.add_function(wrap_pyfunction!(observe_tool_result_py, &m)?)?;
    m.add_function(wrap_pyfunction!(note_truncated_mutation_py, &m)?)?;
    m.add_function(wrap_pyfunction!(register_turn_byte_production_py, &m)?)?;
    m.add_function(wrap_pyfunction!(register_completed_turn_py, &m)?)?;
    m.add_function(wrap_pyfunction!(active_file_bytes_py, &m)?)?;
    m.add_function(wrap_pyfunction!(finalize_permitted_py, &m)?)?;
    m.add_function(wrap_pyfunction!(plausibly_complete_py, &m)?)?;
    m.add_function(wrap_pyfunction!(active_path_truncation_seen_py, &m)?)?;
    m.add_function(wrap_pyfunction!(append_breaker_tripped_py, &m)?)?;
    m.add_function(wrap_pyfunction!(decide_next_forced_tool_py, &m)?)?;
    m.add_function(wrap_pyfunction!(terminal_seal_required_py, &m)?)?;
    m.add_function(wrap_pyfunction!(commit_forced_append_py, &m)?)?;
    m.add_function(wrap_pyfunction!(commit_forced_finalize_py, &m)?)?;
    m.add_function(wrap_pyfunction!(set_force_next_tool_py, &m)?)?;
    m.add_function(wrap_pyfunction!(peek_force_next_tool_py, &m)?)?;
    m.add_function(wrap_pyfunction!(take_force_next_tool_py, &m)?)?;
    m.add_function(wrap_pyfunction!(active_file_tail_py, &m)?)?;
    for function in [
        wrap_pyfunction!(int_field_py, &m)?,
        wrap_pyfunction!(parse_byte_result_py, &m)?,
        wrap_pyfunction!(resolve_write_path_py, &m)?,
        wrap_pyfunction!(resolve_path_from_args_py, &m)?,
        wrap_pyfunction!(resolve_file_lines_py, &m)?,
        wrap_pyfunction!(finalize_floor_py, &m)?,
        wrap_pyfunction!(below_expected_floor_py, &m)?,
        wrap_pyfunction!(plateau_reached_py, &m)?,
        wrap_pyfunction!(stall_detected_py, &m)?,
        wrap_pyfunction!(tool_use_block_py, &m)?,
    ] {
        m.add_function(function)?;
    }
    m.add(
        "_BYTE_MUTATION_TOOLS",
        pyo3::types::PyFrozenSet::new(m.py(), lfc::BYTE_MUTATION_TOOLS)?,
    )?;
    m.add("_TURN_ADDED_BYTES_ATTR", lfc::TURN_ADDED_BYTES_ATTR)?;
    m.add_function(wrap_pyfunction!(build_continue_message_py, &m)?)?;
    Ok(())
}
