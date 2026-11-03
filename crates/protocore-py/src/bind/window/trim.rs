// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.stale_result_trim`: `trim_stale_results`,
//! `stale_trim_batch_chars` and the module's helpers.
//!
//! The crate decides what to cut and writes the new texts
//! (`plan_stale_trim`); the pointer is rendered by the provider the caller
//! passed. The view hands every message the build does not rewrite back as
//! the object it was given, and builds a rewritten one as the reference does:
//! `block.model_copy(update={"content": ..., "metadata": {..., "stale_trimmed":
//! True}})` inside `message.model_copy(update={"content_blocks": ...})`.

use std::collections::{BTreeMap, HashSet};

use protocore::contracts::tool_roles::{ToolArgumentSlot, ToolRole, ToolRoleMap};
use protocore::runtime::stale_result_trim::{
    BatchCharsError, STALE_TRIMMED_METADATA_KEY, calls_of_the_latest_round, carried_lines,
    checked_stale_trim_batch_chars as core_batch, message_chars, plan_stale_trim,
    protected_prefixes, shortened, widest_rest,
};
use pyo3::exceptions::{PyOverflowError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFrozenSet, PyList, PyString, PyTuple};

use super::convert::{PyRender, history_of, message_of};
use crate::bind::leaves::add_function;
use crate::surface::namespace;
use crate::types::runtime_constants::snapshot_of;
use crate::types::tool_roles::PyToolRoleMap;

const MODULE: &str = "protocore.runtime.stale_result_trim";

/// The crate's role map for `roles`: the native map, a host's map read by
/// its mappings, or none for `None`.
pub(super) fn role_map(roles: Option<&Bound<'_, PyAny>>) -> PyResult<ToolRoleMap> {
    match roles {
        None => Ok(ToolRoleMap::default()),
        Some(obj) => match obj.cast::<PyToolRoleMap>() {
            Ok(native) => Ok(native.get().inner.clone()),
            Err(_) => duck_role_map(obj),
        },
    }
}

/// A role map of the host's own type, read by its two mappings (`roles`:
/// name to roles, `argument_aliases`: slot to spellings), members by value.
fn duck_role_map(obj: &Bound<'_, PyAny>) -> PyResult<ToolRoleMap> {
    let mut roles = Vec::new();
    for item in obj.getattr("roles")?.call_method0("items")?.try_iter()? {
        let (name, held): (String, Bound<'_, PyAny>) = item?.extract()?;
        let mut parsed = Vec::new();
        for role in held.try_iter()? {
            let value: String = role?.str()?.extract()?;
            parsed.push(
                ToolRole::from_value(&value)
                    .ok_or_else(|| PyTypeError::new_err(format!("{value:?} is not a ToolRole")))?,
            );
        }
        roles.push((name, parsed));
    }
    let mut aliases = Vec::new();
    for item in obj
        .getattr("argument_aliases")?
        .call_method0("items")?
        .try_iter()?
    {
        let (slot, names): (Bound<'_, PyAny>, Vec<String>) = item?.extract()?;
        let value: String = slot.str()?.extract()?;
        let slot = ToolArgumentSlot::from_value(&value)
            .ok_or_else(|| PyTypeError::new_err(format!("{value:?} is not a ToolArgumentSlot")))?;
        aliases.push((slot, names));
    }
    Ok(ToolRoleMap::declare(roles, aliases))
}

/// `str(x)` of every item.
fn str_set(items: Option<&Bound<'_, PyAny>>) -> PyResult<HashSet<String>> {
    let mut out = HashSet::new();
    if let Some(items) = items {
        for item in items.try_iter()? {
            out.insert(item?.str()?.to_str()?.to_string());
        }
    }
    Ok(out)
}

/// The string items of `items` (only a string can equal a call id).
fn string_items(items: Option<&Bound<'_, PyAny>>) -> PyResult<HashSet<String>> {
    let mut out = HashSet::new();
    if let Some(items) = items {
        for item in items.try_iter()? {
            let item = item?;
            if let Ok(text) = item.cast::<PyString>() {
                out.insert(text.to_str()?.to_string());
            }
        }
    }
    Ok(out)
}

fn frozenset<'py, I: IntoIterator<Item = String>>(
    py: Python<'py>,
    items: I,
) -> PyResult<Bound<'py, PyFrozenSet>> {
    PyFrozenSet::new(py, items.into_iter().collect::<Vec<_>>())
}

/// Return the view with stale oversized results cut to their head.
#[pyfunction]
#[pyo3(signature = (history, rc, prompts, *, pinned_ids = None, already_trimmed = None, roles = None))]
fn trim_stale_results<'py>(
    py: Python<'py>,
    history: &Bound<'py, PyAny>,
    rc: &Bound<'py, PyAny>,
    prompts: Bound<'py, PyAny>,
    pinned_ids: Option<&Bound<'py, PyAny>>,
    already_trimmed: Option<&Bound<'py, PyAny>>,
    roles: Option<&Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyTuple>> {
    let sticky = str_set(already_trimmed)?;
    let rc = snapshot_of(rc)?;
    let pinned = string_items(pinned_ids)?;
    let roles = role_map(roles)?;
    let (objects, snapshot) = history_of(history)?;
    let render = PyRender::provider(prompts);
    let plan = render.finish(plan_stale_trim(
        &snapshot,
        &rc,
        &|name, context| render.render(name, context),
        &pinned,
        sticky,
        &roles,
    ))?;
    let mut by_message: BTreeMap<usize, Vec<(usize, String)>> = BTreeMap::new();
    for rewrite in plan.rewrites {
        by_message
            .entry(rewrite.message)
            .or_default()
            .push((rewrite.block, rewrite.content));
    }
    let view = PyList::empty(py);
    for (index, message) in objects.iter().enumerate() {
        let Some(rewrites) = by_message.remove(&index) else {
            view.append(message)?;
            continue;
        };
        let blocks = PyList::new(
            py,
            message
                .getattr("content_blocks")?
                .try_iter()?
                .collect::<PyResult<Vec<_>>>()?,
        )?;
        for (block, content) in rewrites {
            let existing = blocks.get_item(block)?;
            let metadata = PyDict::new(py);
            metadata.update(
                existing
                    .getattr("metadata")?
                    .cast::<pyo3::types::PyMapping>()?,
            )?;
            metadata.set_item(STALE_TRIMMED_METADATA_KEY, true)?;
            let update = PyDict::new(py);
            update.set_item("content", content)?;
            update.set_item("metadata", metadata)?;
            let kwargs = PyDict::new(py);
            kwargs.set_item("update", update)?;
            blocks.set_item(
                block,
                existing.call_method("model_copy", (), Some(&kwargs))?,
            )?;
        }
        let update = PyDict::new(py);
        update.set_item("content_blocks", blocks)?;
        let kwargs = PyDict::new(py);
        kwargs.set_item("update", update)?;
        view.append(message.call_method("model_copy", (), Some(&kwargs))?)?;
    }
    PyTuple::new(
        py,
        [view.into_any(), frozenset(py, plan.sticky)?.into_any()],
    )
}

/// The trimmable excess a view must carry before a trim.
#[pyfunction]
fn stale_trim_batch_chars(rc: &Bound<'_, PyAny>) -> PyResult<i64> {
    core_batch(&*snapshot_of(rc)?).map_err(|error| match error {
        BatchCharsError::Infinite => PyOverflowError::new_err(error.to_string()),
        BatchCharsError::NotANumber => PyValueError::new_err(error.to_string()),
    })
}

/// The call ids of the last batch of tool calls in the view.
#[pyfunction]
fn _calls_of_the_latest_round<'py>(
    py: Python<'py>,
    history: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyFrozenSet>> {
    let (_, snapshot) = history_of(history)?;
    let ids: Vec<String> = calls_of_the_latest_round(&snapshot)
        .into_iter()
        .map(str::to_string)
        .collect();
    frozenset(py, ids)
}

/// The configured line prefixes, in the order they were written.
#[pyfunction]
fn _protected_prefixes<'py>(py: Python<'py>, raw: &str) -> PyResult<Bound<'py, PyTuple>> {
    PyTuple::new(py, protected_prefixes(raw))
}

fn prefixes_of(prefixes: &Bound<'_, PyAny>) -> PyResult<Vec<String>> {
    prefixes
        .try_iter()?
        .map(|item| item?.extract::<String>())
        .collect()
}

/// Lines of the cut part that identify the result and must be kept.
#[pyfunction]
fn _carried_lines(content: &str, head: i64, prefixes: &Bound<'_, PyAny>) -> PyResult<Vec<String>> {
    let prefixes = prefixes_of(prefixes)?;
    let refs: Vec<&str> = prefixes.iter().map(String::as_str).collect();
    Ok(carried_lines(content, head, &refs)
        .into_iter()
        .map(str::to_string)
        .collect())
}

/// The head, the lines that identify the result, and the pointer.
#[pyfunction]
fn _shortened(
    content: &str,
    head: i64,
    prefixes: &Bound<'_, PyAny>,
    prompts: Bound<'_, PyAny>,
    fresh_count: i64,
) -> PyResult<String> {
    let prefixes = prefixes_of(prefixes)?;
    let refs: Vec<&str> = prefixes.iter().map(String::as_str).collect();
    let render = PyRender::provider(prompts);
    render.finish(shortened(
        content,
        head,
        &refs,
        &|name, context| render.render(name, context),
        fresh_count,
    ))
}

/// An upper bound on everything `_shortened` adds after the head.
#[pyfunction]
fn _widest_rest(
    content: &str,
    prefixes: &Bound<'_, PyAny>,
    prompts: Bound<'_, PyAny>,
    fresh_count: i64,
) -> PyResult<i64> {
    let prefixes = prefixes_of(prefixes)?;
    let refs: Vec<&str> = prefixes.iter().map(String::as_str).collect();
    let render = PyRender::provider(prompts);
    render.finish(widest_rest(
        content,
        &refs,
        &|name, context| render.render(name, context),
        fresh_count,
    ))
}

/// Roughly how many characters a message puts into the request.
#[pyfunction]
fn _message_chars(
    message: &Bound<'_, PyAny>,
    sticky: &Bound<'_, PyAny>,
    limit: i64,
) -> PyResult<i64> {
    let message = message_of(message)?;
    let sticky = string_items(Some(sticky))?;
    Ok(message_chars(&message, &sticky, limit))
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = namespace::module(m, MODULE)?;
    add_function(&ns, MODULE, wrap_pyfunction!(trim_stale_results, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(stale_trim_batch_chars, &ns)?)?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(_calls_of_the_latest_round, &ns)?,
    )?;
    add_function(&ns, MODULE, wrap_pyfunction!(_protected_prefixes, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(_carried_lines, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(_shortened, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(_widest_rest, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(_message_chars, &ns)?)?;
    Ok(())
}
