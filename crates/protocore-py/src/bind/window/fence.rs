// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.untrusted_output`: the fence around a tool's outside
//! text. The digest and the decision are the crate's; without a renderer the
//! crate renders with its bundled templates, with one the renderer is called
//! as the reference calls it (`render(name, **context)`). A fenced outcome is
//! `dataclasses.replace` of the given one.

use protocore::runtime::untrusted_output::{
    FENCE_ID_HEX, UNTRUSTED_TOOL_OUTPUT_TEMPLATE, fence_id as core_fence_id,
    fence_untrusted_output as core_fence, wants_fence,
};
use pyo3::prelude::*;
use pyo3::types::PyDict;

use super::convert::{PyRender, outcome_of, replace};
use crate::bind::leaves::add_function;
use crate::surface::namespace;

const MODULE: &str = "protocore.runtime.untrusted_output";

/// The id of the fence around ``text``: the head of its SHA-256 digest.
#[pyfunction]
fn fence_id(text: &str) -> String {
    core_fence_id(text)
}

fn fence(text: &str, tool_name: &str, render: Option<Bound<'_, PyAny>>) -> PyResult<String> {
    match render.filter(|r| !r.is_none()) {
        None => core_fence(text, tool_name, None)
            .map_err(|error| pyo3::exceptions::PyRuntimeError::new_err(error.to_string())),
        Some(render) => {
            let render = PyRender::keywords(render);
            render.finish(core_fence(
                text,
                tool_name,
                Some(&|name, context| render.render(name, context)),
            ))
        }
    }
}

/// ``text`` inside the fence that marks it as data from ``tool_name``.
#[pyfunction]
#[pyo3(signature = (text, *, tool_name, render = None))]
fn fence_untrusted_output(
    text: &str,
    tool_name: &str,
    render: Option<Bound<'_, PyAny>>,
) -> PyResult<String> {
    fence(text, tool_name, render)
}

/// The fence around an empty text, for sizing the room it needs.
#[pyfunction]
#[pyo3(signature = (*, tool_name, render = None))]
fn fence_overhead_text(tool_name: &str, render: Option<Bound<'_, PyAny>>) -> PyResult<String> {
    fence("", tool_name, render)
}

/// ``outcome`` with its text fenced, when it is marked untrusted.
#[pyfunction]
#[pyo3(signature = (outcome, *, render = None))]
fn fence_untrusted_result<'py>(
    outcome: &Bound<'py, PyAny>,
    render: Option<Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = outcome.py();
    let native = outcome_of(outcome)?;
    if !wants_fence(&native) {
        return Ok(outcome.clone());
    }
    let fenced = fence(&native.content, &native.tool_call.name, render)?;
    let changes = PyDict::new(py);
    changes.set_item("content", fenced)?;
    let canonical = outcome.getattr("canonical_content")?;
    if canonical.is_none() && native.canonical_ref.is_none() {
        changes.set_item("canonical_content", outcome.getattr("content")?)?;
    } else {
        changes.set_item("canonical_content", canonical)?;
    }
    replace(outcome, &changes)
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = namespace::module(m, MODULE)?;
    ns.add(
        "UNTRUSTED_TOOL_OUTPUT_TEMPLATE",
        UNTRUSTED_TOOL_OUTPUT_TEMPLATE,
    )?;
    ns.add("_FENCE_ID_HEX", FENCE_ID_HEX)?;
    for function in [
        wrap_pyfunction!(fence_id, &ns)?,
        wrap_pyfunction!(fence_untrusted_output, &ns)?,
        wrap_pyfunction!(fence_overhead_text, &ns)?,
        wrap_pyfunction!(fence_untrusted_result, &ns)?,
    ] {
        add_function(&ns, MODULE, function)?;
    }
    Ok(())
}
