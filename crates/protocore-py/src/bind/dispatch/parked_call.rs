// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Private names of `protocore.runtime.query` that rebuild a parked call
//! from the transcript and check an approval against it:
//! `_tool_call_from_history` (`query.py:11040`), `_apply_updated_input`
//! (`:11065`), `_parsed_arguments` (`:12910`) and
//! `_assert_history_has_matching_pending_tool_use` (`:12929`).
//!
//! They read the reference's duck-typed engine (`history`,
//! `pending_interrupts`, `open_intents`) and call the module's own names
//! (`find_intent`, `find_interrupt_for_call`, the fingerprint) through the
//! facade module, as the reference reads its globals.

use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyString};

use crate::bind::leaves::{add_function, facade_attr};
use crate::engine::core::QueryEngineCore;
use crate::engine::view::native_engine;

const MODULE: &str = "protocore.runtime.query";
const TYPES: &str = "protocore.contracts.types";

/// `json.loads(text or "{}")`, with `TypeError` / `ValueError` handed back
/// to the caller to decide on.
fn loads_or<'py>(text: &Bound<'py, PyAny>) -> PyResult<Result<Bound<'py, PyAny>, PyErr>> {
    let py = text.py();
    let source = if text.is_truthy()? {
        text.clone()
    } else {
        PyString::new(py, "{}").into_any()
    };
    match py.import("json")?.getattr("loads")?.call1((source,)) {
        Ok(value) => Ok(Ok(value)),
        Err(e) if e.is_instance_of::<PyTypeError>(py) || e.is_instance_of::<PyValueError>(py) => {
            Ok(Err(e))
        }
        Err(e) => Err(e),
    }
}

fn tool_call<'py>(
    py: Python<'py>,
    id: &Bound<'py, PyAny>,
    name: &Bound<'py, PyAny>,
    arguments: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let kwargs = PyDict::new(py);
    kwargs.set_item("id", id)?;
    kwargs.set_item("name", name)?;
    kwargs.set_item("arguments", arguments)?;
    facade_attr(py, TYPES, "ToolCall")?.call((), Some(&kwargs))
}

/// `_tool_call_from_history(engine, tool_call_id)`: the parked call as the
/// transcript recorded it.
#[pyfunction]
fn _tool_call_from_history<'py>(
    engine: &Bound<'py, PyAny>,
    tool_call_id: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = engine.py();
    let use_block = facade_attr(py, TYPES, "ToolUseBlock")?;
    for message in engine.getattr("history")?.try_iter()? {
        for block in message?.getattr("content_blocks")?.try_iter()? {
            let block = block?;
            if !(block.is_instance(&use_block)?
                && block.getattr("tool_call_id")?.eq(tool_call_id)?)
            {
                continue;
            }
            let arguments = match loads_or(&block.getattr("arguments_json")?)? {
                Ok(value) if value.is_instance_of::<PyDict>() => value,
                _ => PyDict::new(py).into_any(),
            };
            return tool_call(py, tool_call_id, &block.getattr("name")?, &arguments);
        }
    }
    Err(PyErr::from_value(
        facade_attr(py, MODULE, "InterruptResolutionError")?.call1((format!(
            "the call {} an interrupt parked is not in this run's history; the snapshot and \
             the interrupt describe different runs",
            tool_call_id.repr()?
        ),))?,
    ))
}

/// `_apply_updated_input(engine, tool_call, updated_input)`: the approved
/// call with the corrected arguments; the `tool_use` block and the durable
/// record's fingerprint are rewritten with it.
#[pyfunction]
fn _apply_updated_input<'py>(
    engine: &Bound<'py, PyAny>,
    tool_call: &Bound<'py, PyAny>,
    updated_input: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = engine.py();
    let id = tool_call.getattr("id")?;
    let name = tool_call.getattr("name")?;
    let arguments = PyDict::new(py);
    arguments.call_method1("update", (updated_input,))?;
    let corrected = self::tool_call(py, &id, &name, &arguments)?;
    let dumps_kwargs = PyDict::new(py);
    dumps_kwargs.set_item("ensure_ascii", false)?;
    let arguments_json = py
        .import("json")?
        .getattr("dumps")?
        .call((corrected.getattr("arguments")?,), Some(&dumps_kwargs))?;
    let use_block = facade_attr(py, TYPES, "ToolUseBlock")?;
    let history = engine.getattr("history")?;
    let messages: Vec<Bound<'py, PyAny>> = history.try_iter()?.collect::<PyResult<_>>()?;
    for (index, message) in messages.iter().enumerate() {
        let blocks = PyList::new(
            py,
            message
                .getattr("content_blocks")?
                .try_iter()?
                .collect::<PyResult<Vec<_>>>()?,
        )?;
        let rewritten = PyList::empty(py);
        for block in blocks.iter() {
            if block.is_instance(&use_block)? && block.getattr("tool_call_id")?.eq(&id)? {
                let update = PyDict::new(py);
                update.set_item("arguments_json", &arguments_json)?;
                let kwargs = PyDict::new(py);
                kwargs.set_item("update", update)?;
                rewritten.append(block.call_method("model_copy", (), Some(&kwargs))?)?;
            } else {
                rewritten.append(block)?;
            }
        }
        if rewritten.ne(&blocks)? {
            let update = PyDict::new(py);
            update.set_item("content_blocks", rewritten)?;
            let kwargs = PyDict::new(py);
            kwargs.set_item("update", update)?;
            history.set_item(index, message.call_method("model_copy", (), Some(&kwargs))?)?;
        }
    }
    // `intent = find_intent(engine.open_intents, tool_call.id)` and the
    // record's fingerprint rewritten in place: on the native engine the
    // records are the crate's, written where they live.
    let fingerprint = || -> PyResult<Bound<'py, PyAny>> {
        facade_attr(py, MODULE, "_intent_fingerprint")?
            .call1((corrected.getattr("name")?, corrected.getattr("arguments")?))
    };
    // The reference reads the module's global `find_intent` (`query.py:11092`):
    // a host that replaced it is asked, over the engine's live list, which
    // record to rewrite.
    let find = facade_attr(py, MODULE, "find_intent")?;
    let native_find = py
        .import("protocore._rs.runtime.intent")?
        .getattr("find_intent")?;
    if engine.is_instance_of::<QueryEngineCore>() && find.is(&native_find) {
        let native = native_engine(engine)?;
        let call_id: String = id.extract()?;
        let found = native.with_state_host(|s| {
            protocore::runtime::intent::find_intent(&s.open_intents, &call_id).is_some()
        });
        if found {
            let digest: String = fingerprint()?.extract()?;
            native.with_state_host(|s| {
                if let Some(at) = protocore::runtime::intent::find_intent(&s.open_intents, &call_id)
                {
                    s.open_intents[at].arguments_fingerprint = digest;
                }
            });
        }
    } else {
        let intent = find.call1((engine.getattr("open_intents")?, &id))?;
        if !intent.is_none() {
            intent.setattr("arguments_fingerprint", fingerprint()?)?;
        }
    }
    Ok(corrected)
}

/// `_parsed_arguments(arguments_json)`: the values a stored `tool_use`
/// block stands for; text that is not JSON stands for itself.
#[pyfunction]
fn _parsed_arguments<'py>(arguments_json: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    Ok(match loads_or(arguments_json)? {
        Ok(value) => value,
        Err(_) => arguments_json.clone(),
    })
}

/// `_assert_history_has_matching_pending_tool_use(engine, tool_call)`:
/// refuse a call this run holds no approval for, or whose name or
/// arguments differ from the parked `tool_use`.
#[pyfunction]
fn _assert_history_has_matching_pending_tool_use(
    engine: &Bound<'_, PyAny>,
    tool_call: &Bound<'_, PyAny>,
) -> PyResult<()> {
    let py = engine.py();
    let id = tool_call.getattr("id")?;
    let name = tool_call.getattr("name")?;
    let pending = engine.getattr("pending_interrupts")?;
    let approval = facade_attr(py, MODULE, "InterruptKind")?.getattr("approval")?;
    let parked = facade_attr(py, MODULE, "find_interrupt_for_call")?.call1((&pending, &id))?;
    if parked.is_none() || !parked.getattr("kind")?.is(&approval) {
        let expected = PyList::empty(py);
        for item in facade_attr(py, MODULE, "interrupts_of_kind")?
            .call1((&pending, &approval))?
            .try_iter()?
        {
            expected.append(item?.getattr("tool_call_id")?)?;
        }
        return Err(PyValueError::new_err(format!(
            "approved tool call is not a parked approval: expected one of {}, got {}",
            expected.repr()?,
            id.repr()?
        )));
    }
    let fingerprint = facade_attr(py, MODULE, "_intent_fingerprint")?;
    let parsed = facade_attr(py, MODULE, "_parsed_arguments")?;
    let expected_fingerprint = fingerprint.call1((&name, tool_call.getattr("arguments")?))?;
    let use_block = facade_attr(py, TYPES, "ToolUseBlock")?;
    for message in engine.getattr("history")?.try_iter()? {
        for block in message?.getattr("content_blocks")?.try_iter()? {
            let block = block?;
            if !block.is_instance(&use_block)? || block.getattr("tool_call_id")?.ne(&id)? {
                continue;
            }
            let block_name = block.getattr("name")?;
            if block_name.ne(&name)? {
                return Err(PyValueError::new_err(format!(
                    "approved tool call does not match pending tool name: {}",
                    id.str()?
                )));
            }
            let seen = fingerprint.call1((
                &block_name,
                parsed.call1((block.getattr("arguments_json")?,))?,
            ))?;
            if seen.ne(&expected_fingerprint)? {
                return Err(PyValueError::new_err(format!(
                    "approved tool call does not match pending tool input: {}",
                    id.str()?
                )));
            }
            return Ok(());
        }
    }
    Err(PyValueError::new_err(format!(
        "approved tool call is not pending in history: {}",
        id.str()?
    )))
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    for function in [
        wrap_pyfunction!(_tool_call_from_history, &ns)?,
        wrap_pyfunction!(_apply_updated_input, &ns)?,
        wrap_pyfunction!(_parsed_arguments, &ns)?,
        wrap_pyfunction!(_assert_history_has_matching_pending_tool_use, &ns)?,
    ] {
        add_function(&ns, MODULE, function)?;
    }
    Ok(())
}
