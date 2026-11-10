// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.longfile_convergence` over
//! `protocore::runtime::longfile_convergence`.
//!
//! `_int_field` and `_tool_use_block` read Python objects the way the pin
//! reads them (an `int` that is not a `bool`; a block's `name`, then its
//! `arguments` mapping or its `arguments_json` through `json.loads`), so they
//! are answered on the objects themselves. `_SafeFormatDict` is the pin's
//! `dict` subclass, made with `type()`; its `__missing__` logs the pin's
//! warning and renders the placeholder literally.

use protocore::contracts::tool_roles::ToolRole;
use protocore::runtime::longfile_convergence::{
    self as core, ForcedRole, LongfileState, with_state,
};
use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyCFunction, PyDict, PyInt, PyModule, PyString, PyTuple};

use crate::bind::leaves::{add_function, facade_attr, publish_lazy};
use crate::surface::namespace;
use crate::types::runtime_constants::snapshot_of;

use super::common::{frozenset, logger, native_engine};

const MODULE: &str = "protocore.runtime.longfile_convergence";

fn tool_role_class(py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
    facade_attr(py, "protocore.contracts.tool_roles", "ToolRole")
}

/// The forced role `role` (a `ToolRole` member) names.
fn forced_role(role: &Bound<'_, PyAny>) -> PyResult<ForcedRole> {
    let value: String = role.getattr("value")?.extract()?;
    match ToolRole::from_value(&value) {
        Some(ToolRole::AppendsPath) => Ok(ForcedRole::AppendsPath),
        Some(ToolRole::FinalizesPath) => Ok(ForcedRole::FinalizesPath),
        _ => Err(PyValueError::new_err(format!(
            "{value} is not a role the convergence driver forces"
        ))),
    }
}

fn role_object(py: Python<'_>, role: ForcedRole) -> PyResult<Py<PyAny>> {
    Ok(tool_role_class(py)?
        .call1((role.role().as_str(),))?
        .unbind())
}

/// `byte_producing_tools(engine)`: a frozenset.
#[pyfunction]
fn byte_producing_tools(engine: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let native = native_engine(engine)?;
    let names = core::byte_producing_tools(&native.config().tool_roles);
    Ok(frozenset(engine.py(), names)?.into_any().unbind())
}

/// `_warn_no_byte_producing_tools(engine)`.
#[pyfunction]
fn _warn_no_byte_producing_tools(engine: &Bound<'_, PyAny>) -> PyResult<()> {
    with_state(&native_engine(engine)?, |s, _, cx| {
        s.warn_no_byte_producing_tools(cx);
    });
    Ok(())
}

/// `forced_tool_name(engine, role)`.
#[pyfunction]
fn forced_tool_name(
    engine: &Bound<'_, PyAny>,
    role: &Bound<'_, PyAny>,
) -> PyResult<Option<String>> {
    let role = forced_role(role)?;
    Ok(with_state(&native_engine(engine)?, |_, _, cx| {
        core::forced_tool_name(cx, role)
    }))
}

/// `sealing_tool_name(engine)`.
#[pyfunction]
fn sealing_tool_name(engine: &Bound<'_, PyAny>) -> PyResult<Option<String>> {
    Ok(core::sealing_tool_name(
        &native_engine(engine)?.config().tool_roles,
    ))
}

/// `is_enabled(engine)`.
#[pyfunction]
fn is_enabled(engine: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(core::is_enabled(&native_engine(engine)?.rc()))
}

/// `_int_field(payload, key)`: a strictly positive `int` that is not a
/// `bool`, else `None`.
#[pyfunction]
fn _int_field<'py>(
    payload: &Bound<'py, PyAny>,
    key: &Bound<'py, PyAny>,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    let raw = payload.call_method1("get", (key,))?;
    if !raw.is_instance_of::<PyInt>() || raw.is_instance_of::<PyBool>() {
        return Ok(None);
    }
    Ok(if raw.gt(0)? { Some(raw) } else { None })
}

/// `(delta, total, lines)` of a byte-producing result.
type ByteResult = (i64, Option<i64>, Option<i64>);

/// `_parse_byte_result(engine, tool_call, content)`.
#[pyfunction]
fn _parse_byte_result(
    engine: &Bound<'_, PyAny>,
    tool_call: &Bound<'_, PyAny>,
    content: &Bound<'_, PyAny>,
) -> PyResult<Option<ByteResult>> {
    let native = native_engine(engine)?;
    // `json.loads` of anything but a string is a `TypeError` the pin catches.
    let Ok(content) = content.extract::<String>() else {
        return Ok(None);
    };
    let call = super::common::tool_call(tool_call)?;
    Ok(core::parse_byte_result(
        &native.config().tool_roles,
        &call,
        &content,
    ))
}

/// `_appends(engine, name)`.
#[pyfunction]
fn _appends(engine: &Bound<'_, PyAny>, name: &str) -> PyResult<bool> {
    Ok(core::appends(
        &native_engine(engine)?.config().tool_roles,
        name,
    ))
}

/// `_resolve_write_path(engine, tool_call)`.
#[pyfunction]
fn _resolve_write_path(
    engine: &Bound<'_, PyAny>,
    tool_call: &Bound<'_, PyAny>,
) -> PyResult<Option<String>> {
    let native = native_engine(engine)?;
    let call = super::common::tool_call(tool_call)?;
    Ok(core::write_path(&native.config().tool_roles, &call).map(str::to_string))
}

/// `observe_tool_result(engine, tool_call, content, *, is_error, keep_truncated=False)`.
#[pyfunction]
#[pyo3(signature = (engine, tool_call, content, *, is_error, keep_truncated = false))]
fn observe_tool_result(
    engine: &Bound<'_, PyAny>,
    tool_call: &Bound<'_, PyAny>,
    content: &Bound<'_, PyAny>,
    is_error: bool,
    keep_truncated: bool,
) -> PyResult<()> {
    let native = native_engine(engine)?;
    if !core::is_enabled(&native.rc()) {
        return Ok(());
    }
    let call = super::common::tool_call(tool_call)?;
    // A body that is not a string parses as "no bytes", as the pin's
    // `json.loads` failure does.
    let content: String = content.extract().unwrap_or_default();
    with_state(&native, |s, clock, cx| {
        s.observe_tool_result(cx, clock, &call, &content, is_error, keep_truncated);
    });
    Ok(())
}

/// `_resolve_file_lines(engine, tool_call, reported_lines, *, fallback)`.
#[pyfunction]
#[pyo3(signature = (engine, tool_call, reported_lines, *, fallback))]
fn _resolve_file_lines(
    engine: &Bound<'_, PyAny>,
    tool_call: &Bound<'_, PyAny>,
    reported_lines: Option<i64>,
    fallback: i64,
) -> PyResult<i64> {
    let native = native_engine(engine)?;
    let call = super::common::tool_call(tool_call)?;
    let probe = LongfileState {
        active_file_lines: fallback,
        ..LongfileState::default()
    };
    Ok(with_state(&native, |_, _, cx| {
        probe.resolve_file_lines(cx, &call, reported_lines)
    }))
}

/// `note_truncated_mutation(engine, path)`.
#[pyfunction]
fn note_truncated_mutation(engine: &Bound<'_, PyAny>, path: Option<String>) -> PyResult<()> {
    with_state(&native_engine(engine)?, |s, _, cx| {
        s.note_truncated_mutation(cx.rc, path.as_deref());
    });
    Ok(())
}

/// `register_turn_byte_production(engine, *, added_bytes)`.
#[pyfunction]
#[pyo3(signature = (engine, *, added_bytes))]
fn register_turn_byte_production(engine: &Bound<'_, PyAny>, added_bytes: bool) -> PyResult<()> {
    with_state(&native_engine(engine)?, |_, clock, cx| {
        core::register_turn_byte_production(cx.rc, clock, added_bytes);
    });
    Ok(())
}

/// `register_completed_turn(engine)`.
#[pyfunction]
fn register_completed_turn(engine: &Bound<'_, PyAny>) -> PyResult<()> {
    with_state(&native_engine(engine)?, |_, clock, cx| {
        core::register_completed_turn(cx.rc, clock);
    });
    Ok(())
}

macro_rules! state_query {
    ($($name:ident: $ty:ty = |$s:ident, $clock:ident, $cx:ident| $body:expr;)*) => {$(
        #[pyfunction]
        fn $name(engine: &Bound<'_, PyAny>) -> PyResult<$ty> {
            Ok(with_state(&native_engine(engine)?, |$s, $clock, $cx| {
                let _ = (&$clock, &$cx);
                $body
            }))
        }
    )*};
}

state_query! {
    active_file_bytes: i64 = |s, clock, cx| s.active_file_bytes();
    finalize_permitted: bool = |s, clock, cx| s.finalize_permitted(cx.rc);
    _below_expected_floor: bool = |s, clock, cx| s.below_expected_floor(cx.rc);
    plausibly_complete: bool = |s, clock, cx| s.plausibly_complete(cx.rc);
    _plateau_reached: bool = |s, clock, cx| s.plateau_reached(cx.rc);
    active_path_truncation_seen: bool = |s, clock, cx| s.active_path_truncation_seen();
    append_breaker_tripped: bool = |s, clock, cx| s.append_breaker_tripped(cx.rc);
    _stall_detected: bool = |s, clock, cx| s.stall_detected(cx.rc, clock);
    terminal_seal_required: bool = |s, clock, cx| s.terminal_seal_required(cx.rc);
    peek_force_next_tool: Option<String> = |s, clock, cx| s.peek_force_next_tool().map(str::to_string);
    take_force_next_tool: Option<String> = |s, clock, cx| s.take_force_next_tool();
}

/// `_finalize_floor(rc)`.
#[pyfunction]
fn _finalize_floor(rc: &Bound<'_, PyAny>) -> PyResult<i64> {
    Ok(core::finalize_floor(&*snapshot_of(rc)?))
}

/// `decide_next_forced_tool(engine)`: a `ToolRole` member or `None`.
#[pyfunction]
fn decide_next_forced_tool(engine: &Bound<'_, PyAny>) -> PyResult<Option<Py<PyAny>>> {
    let decided = with_state(&native_engine(engine)?, |s, clock, cx| {
        s.decide_next_forced_tool(cx.rc, clock)
    });
    decided
        .map(|role| role_object(engine.py(), role))
        .transpose()
}

/// `commit_forced_append(engine)`.
#[pyfunction]
fn commit_forced_append(engine: &Bound<'_, PyAny>) -> PyResult<()> {
    with_state(&native_engine(engine)?, |s, clock, _| {
        s.commit_forced_append(clock);
    });
    Ok(())
}

/// `commit_forced_finalize(engine)`.
#[pyfunction]
fn commit_forced_finalize(engine: &Bound<'_, PyAny>) -> PyResult<()> {
    with_state(&native_engine(engine)?, |s, _, _| {
        s.commit_forced_finalize()
    });
    Ok(())
}

/// `set_force_next_tool(engine, tool_name)`.
#[pyfunction]
fn set_force_next_tool(engine: &Bound<'_, PyAny>, tool_name: &Bound<'_, PyAny>) -> PyResult<()> {
    let hint = match tool_name.extract::<String>() {
        Ok(name) if tool_name.is_instance_of::<PyString>() => core::ForceHint::Name(name),
        _ if tool_name.is_none() => core::ForceHint::Unset,
        _ => core::ForceHint::Other,
    };
    with_state(&native_engine(engine)?, |s, _, _| s.force_next_tool = hint);
    Ok(())
}

/// `build_continue_message(engine)`.
#[pyfunction]
fn build_continue_message(engine: &Bound<'_, PyAny>) -> PyResult<String> {
    let native = native_engine(engine)?;
    let history = native.history();
    with_state(&native, |s, _, cx| s.build_continue_message(cx, &history))
        .map_err(|e| PyValueError::new_err(e.0))
}

/// `_active_file_tail(engine, chars)`.
#[pyfunction]
fn _active_file_tail(engine: &Bound<'_, PyAny>, chars: i64) -> PyResult<String> {
    let native = native_engine(engine)?;
    let history = native.history();
    Ok(with_state(&native, |s, _, cx| {
        s.active_file_tail(cx, &history, chars)
    }))
}

/// `_tool_use_block(block)`: `(name, arguments)` or `None`.
#[pyfunction]
fn _tool_use_block<'py>(block: &Bound<'py, PyAny>) -> PyResult<Option<Bound<'py, PyTuple>>> {
    let py = block.py();
    let getattr_or_none = |name: &str| -> PyResult<Bound<'py, PyAny>> {
        match block.getattr(name) {
            Ok(value) => Ok(value),
            Err(err) if err.is_instance_of::<pyo3::exceptions::PyAttributeError>(py) => {
                Ok(py.None().into_bound(py))
            }
            Err(err) => Err(err),
        }
    };
    let name = getattr_or_none("name")?;
    if !name.is_instance_of::<PyString>() {
        return Ok(None);
    }
    let raw_args = getattr_or_none("arguments")?;
    if raw_args.is_instance_of::<PyDict>() {
        return Ok(Some(PyTuple::new(py, [name, raw_args])?));
    }
    let raw_json = getattr_or_none("arguments_json")?;
    if raw_json.is_instance_of::<PyString>() {
        let parsed = match py.import("json")?.call_method1("loads", (raw_json,)) {
            Ok(parsed) => parsed,
            Err(err)
                if err.is_instance_of::<PyValueError>(py)
                    || err.is_instance_of::<PyTypeError>(py) =>
            {
                return Ok(None);
            }
            Err(err) => return Err(err),
        };
        if parsed.is_instance_of::<PyDict>() {
            return Ok(Some(PyTuple::new(py, [name, parsed])?));
        }
    }
    Ok(None)
}

/// `_SafeFormatDict.__missing__(self, key)`.
fn safe_format_missing(args: &Bound<'_, PyTuple>) -> PyResult<String> {
    let key = args.get_item(1)?;
    let shown = key.repr()?.to_string();
    tracing::warn!(
        target: core::LOGGER,
        "longfile continue message references unknown placeholder {}; known keys are path, file_bytes, file_lines, expected_floor_bytes, tail",
        shown,
    );
    Ok(format!("{{{}}}", key.str()?))
}

fn safe_format_dict(py: Python<'_>) -> PyResult<Py<PyAny>> {
    let missing = PyCFunction::new_closure(
        py,
        Some(c"__missing__"),
        None,
        |args: &Bound<'_, PyTuple>, _kwargs: Option<&Bound<'_, PyDict>>| safe_format_missing(args),
    )?;
    // A builtin is no descriptor; `partialmethod` binds the instance as
    // the first argument, as a method defined in the class body is bound.
    let functools = py.import("functools")?;
    let method = functools.getattr("partialmethod")?.call1((missing,))?;
    let namespace = PyDict::new(py);
    namespace.set_item("__missing__", method)?;
    namespace.set_item("__module__", MODULE)?;
    namespace.set_item("__qualname__", "_SafeFormatDict")?;
    let builtins = py.import("builtins")?;
    let dict = builtins.getattr("dict")?;
    Ok(builtins
        .getattr("type")?
        .call1(("_SafeFormatDict", PyTuple::new(py, [dict])?, namespace))?
        .unbind())
}

fn lazy(py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
    Ok(match name {
        "_logger" => Some(logger(py, MODULE)?),
        "_SafeFormatDict" => Some(safe_format_dict(py)?),
        _ => None,
    })
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = namespace::module(m, MODULE)?;
    ns.add("_ROLES_WARNED_ATTR", core::ROLES_WARNED_ATTR)?;
    ns.add("FORCE_NEXT_TOOL_ATTR", core::FORCE_NEXT_TOOL_ATTR)?;
    ns.add("_TURN_ADDED_BYTES_ATTR", core::TURN_ADDED_BYTES_ATTR)?;
    for function in [
        wrap_pyfunction!(byte_producing_tools, &ns)?,
        wrap_pyfunction!(_warn_no_byte_producing_tools, &ns)?,
        wrap_pyfunction!(forced_tool_name, &ns)?,
        wrap_pyfunction!(sealing_tool_name, &ns)?,
        wrap_pyfunction!(is_enabled, &ns)?,
        wrap_pyfunction!(_int_field, &ns)?,
        wrap_pyfunction!(_parse_byte_result, &ns)?,
        wrap_pyfunction!(_appends, &ns)?,
        wrap_pyfunction!(_resolve_write_path, &ns)?,
        wrap_pyfunction!(observe_tool_result, &ns)?,
        wrap_pyfunction!(_resolve_file_lines, &ns)?,
        wrap_pyfunction!(note_truncated_mutation, &ns)?,
        wrap_pyfunction!(register_turn_byte_production, &ns)?,
        wrap_pyfunction!(register_completed_turn, &ns)?,
        wrap_pyfunction!(active_file_bytes, &ns)?,
        wrap_pyfunction!(_finalize_floor, &ns)?,
        wrap_pyfunction!(finalize_permitted, &ns)?,
        wrap_pyfunction!(_below_expected_floor, &ns)?,
        wrap_pyfunction!(plausibly_complete, &ns)?,
        wrap_pyfunction!(_plateau_reached, &ns)?,
        wrap_pyfunction!(active_path_truncation_seen, &ns)?,
        wrap_pyfunction!(append_breaker_tripped, &ns)?,
        wrap_pyfunction!(_stall_detected, &ns)?,
        wrap_pyfunction!(decide_next_forced_tool, &ns)?,
        wrap_pyfunction!(terminal_seal_required, &ns)?,
        wrap_pyfunction!(commit_forced_append, &ns)?,
        wrap_pyfunction!(commit_forced_finalize, &ns)?,
        wrap_pyfunction!(set_force_next_tool, &ns)?,
        wrap_pyfunction!(peek_force_next_tool, &ns)?,
        wrap_pyfunction!(take_force_next_tool, &ns)?,
        wrap_pyfunction!(build_continue_message, &ns)?,
        wrap_pyfunction!(_active_file_tail, &ns)?,
        wrap_pyfunction!(_tool_use_block, &ns)?,
    ] {
        add_function(&ns, MODULE, function)?;
    }
    publish_lazy(m, MODULE, lazy)
}
