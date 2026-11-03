// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.prompt_caching`: `MAX_BREAKPOINTS` and
//! `apply_system_and_3`.
//!
//! The placement is the crate's; it reads only each message's role, which is
//! taken from the Python message as the reference reads it (`msg.role is
//! MessageRole.system`), so no message is converted. The breakpoints are the
//! facade's `CacheBreakpoint` objects, carrying `cache_ttl` as it was passed.

use protocore::runtime::prompt_caching::{MAX_BREAKPOINTS, placements};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList};

use crate::bind::leaves::{add_function, facade_attr};
use crate::surface::namespace;

const MODULE: &str = "protocore.runtime.prompt_caching";

/// Compute cache breakpoint placements for ``messages``.
#[pyfunction]
#[pyo3(signature = (messages, *, cache_ttl = None))]
fn apply_system_and_3<'py>(
    py: Python<'py>,
    messages: &Bound<'py, PyAny>,
    cache_ttl: Option<Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyList>> {
    let cache_ttl = match cache_ttl {
        Some(ttl) => ttl,
        None => "5m".into_pyobject(py)?.into_any(),
    };
    let out = PyList::empty(py);
    if !messages.is_truthy()? {
        return Ok(out);
    }
    let system = facade_attr(py, "protocore.contracts.types", "MessageRole")?.getattr("system")?;
    let len = messages.len()?;
    let mut failure: Option<PyErr> = None;
    let placed = placements(len, |index| {
        if failure.is_some() {
            return false;
        }
        match messages.get_item(index).and_then(|m| m.getattr("role")) {
            Ok(role) => role.is(&system),
            Err(error) => {
                failure = Some(error);
                false
            }
        }
    });
    if let Some(error) = failure {
        return Err(error);
    }
    let class = facade_attr(py, "protocore.contracts.llm", "CacheBreakpoint")?;
    for (index, placement) in placed {
        let kwargs = PyDict::new(py);
        kwargs.set_item("message_index", index)?;
        kwargs.set_item("cache_control_type", &cache_ttl)?;
        kwargs.set_item("rationale", placement.as_str())?;
        out.append(class.call((), Some(&kwargs))?)?;
    }
    Ok(out)
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = namespace::module(m, MODULE)?;
    ns.add("MAX_BREAKPOINTS", MAX_BREAKPOINTS)?;
    add_function(&ns, MODULE, wrap_pyfunction!(apply_system_and_3, &ns)?)?;
    Ok(())
}
