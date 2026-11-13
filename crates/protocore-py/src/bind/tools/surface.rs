// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.tool_surface` over the crate's caches.
//!
//! A tool of a request is read as the reference reads it: its own
//! `model_dump_json()` when it has one (else `str(tool)`), `name` and
//! `description` by `getattr` with `""` for a missing one. `ToolSurface` is
//! the pin's frozen dataclass, made by the extension with
//! `dataclasses.make_dataclass` (the same fields, order, `frozen=True`, the
//! pin's docstring and module), so `is_dataclass`, `fields` and `replace`
//! answer as on the pin. The three caches
//! are the crate's process-wide ones, published as read-only views
//! (`len`, `in`, iteration over the keys) under the reference's names.
//!
//! The estimate of a definition is the crate's, except when a host replaced
//! `tool_surface.estimate_tokens`: the reference's module calls that name for
//! every definition it has to cost, so `tool_surface_tokens` reads the name off
//! the module when the digest is not cached and calls what it finds with
//! `(text, constants)`.

use protocore::runtime::tool_surface as core;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyModule, PyTuple};

use crate::bind::leaves::{add_function, facade_attr};
use crate::surface::namespace;
use crate::types::runtime_constants::snapshot_of;

const MODULE: &str = "protocore.runtime.tool_surface";

fn optional_text(tool: &Bound<'_, PyAny>, name: &str) -> PyResult<String> {
    match tool.getattr_opt(name)? {
        Some(value) => value.str()?.extract(),
        None => Ok(String::new()),
    }
}

/// One definition as text. Tolerates a definition that is not a model.
#[pyfunction]
fn _serialise(tool: &Bound<'_, PyAny>) -> PyResult<String> {
    match tool.getattr_opt("model_dump_json")? {
        Some(dump) if dump.is_callable() => dump.call0()?.extract(),
        _ => tool.str()?.extract(),
    }
}

/// Name the surface ``tools`` describes.
#[pyfunction]
fn read_tool_surface<'py>(
    py: Python<'py>,
    tools: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let mut items = Vec::new();
    for tool in tools.try_iter()? {
        let tool = tool?;
        items.push(core::SurfaceItem {
            serialised: _serialise(&tool)?,
            name: optional_text(&tool, "name")?,
            description: optional_text(&tool, "description")?,
        });
    }
    let surface = core::read_tool_surface_parts(items);
    let kwargs = PyDict::new(py);
    kwargs.set_item("digest", &surface.digest)?;
    kwargs.set_item("names", PyTuple::new(py, &surface.names)?)?;
    kwargs.set_item("definitions", PyTuple::new(py, &surface.definitions)?)?;
    facade_attr(py, MODULE, "ToolSurface")?.call((), Some(&kwargs))
}

/// The token weight of the definitions, costed once per digest.
#[pyfunction]
fn tool_surface_tokens(surface: &Bound<'_, PyAny>, rc: &Bound<'_, PyAny>) -> PyResult<i64> {
    let py = surface.py();
    let snapshot = snapshot_of(rc)?;
    let read = core::ToolSurface {
        digest: surface.getattr("digest")?.extract()?,
        names: surface.getattr("names")?.extract()?,
        definitions: surface.getattr("definitions")?.extract()?,
    };
    // Read only when a definition has to be costed (the cache missed).
    let replaced = std::cell::OnceCell::new();
    core::tool_surface_tokens_with(&read, &snapshot, |text| {
        let found = match replaced.get() {
            Some(found) => found,
            None => {
                let held = facade_attr(py, MODULE, "estimate_tokens")?;
                let own = facade_attr(py, "protocore.runtime.token_counting", "estimate_tokens")?;
                replaced.get_or_init(|| (!held.is(&own)).then(|| held.unbind()))
            }
        };
        match found {
            None => Ok(protocore::runtime::token_counting::estimate_tokens(
                text, &snapshot,
            )),
            Some(estimate) => estimate.bind(py).call1((text, rc))?.extract(),
        }
    })
}

/// Drop every reader's claim on a digest this process can no longer explain.
#[pyfunction]
fn _forget_claims_for(digest: &str) {
    core::forget_claims_for(digest);
}

/// Whether ``audience`` still has to be told what the tools of ``digest`` do.
#[pyfunction]
fn surface_needs_describing(digest: &str, audience: &str) -> bool {
    core::surface_needs_describing(digest, audience)
}

/// Record that ``audience`` has now been sent the descriptions of ``digest``.
#[pyfunction]
fn note_surface_described(digest: &str, audience: &str) {
    core::note_surface_described(digest, audience);
}

/// What each tool of a digested surface does, or ``None`` if unknown here.
#[pyfunction]
fn surface_descriptions<'py>(
    py: Python<'py>,
    digest: &str,
) -> PyResult<Option<Bound<'py, PyDict>>> {
    let Some(known) = core::surface_descriptions(digest) else {
        return Ok(None);
    };
    let out = PyDict::new(py);
    for (name, description) in known {
        out.set_item(name, description)?;
    }
    Ok(Some(out))
}

/// Drop every remembered estimate, description and claim.
#[pyfunction]
fn forget_tool_surfaces() {
    core::forget_tool_surfaces();
}

#[derive(Clone, Copy)]
enum Which {
    Estimates,
    Descriptions,
    Described,
}

/// A read-only view of one of the crate's surface caches.
#[pyclass(
    frozen,
    name = "_SurfaceCache",
    module = "protocore.runtime.tool_surface"
)]
struct PySurfaceCache {
    which: Which,
}

impl PySurfaceCache {
    fn keys<'py>(&self, py: Python<'py>) -> PyResult<Vec<Bound<'py, PyAny>>> {
        let keys = core::cache_keys();
        Ok(match self.which {
            Which::Estimates => keys
                .estimates
                .into_iter()
                .map(|digest| digest.into_pyobject(py).map(|key| key.into_any()))
                .collect::<Result<_, _>>()?,
            Which::Descriptions => keys
                .descriptions
                .into_iter()
                .map(|digest| digest.into_pyobject(py).map(|key| key.into_any()))
                .collect::<Result<_, _>>()?,
            Which::Described => keys
                .described
                .into_iter()
                .map(|(digest, audience)| {
                    PyTuple::new(py, [digest, audience]).map(|key| key.into_any())
                })
                .collect::<Result<_, _>>()?,
        })
    }
}

#[pymethods]
impl PySurfaceCache {
    fn __len__(&self) -> usize {
        let (estimates, descriptions, described) = core::cache_sizes();
        match self.which {
            Which::Estimates => estimates,
            Which::Descriptions => descriptions,
            Which::Described => described,
        }
    }

    fn __contains__(&self, py: Python<'_>, key: &Bound<'_, PyAny>) -> PyResult<bool> {
        for known in self.keys(py)? {
            if known.eq(key)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn __iter__<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        Ok(PyList::new(py, self.keys(py)?)?
            .into_any()
            .try_iter()?
            .into_any())
    }
}

/// The pin's `ToolSurface`, as `dataclasses` makes it.
fn tool_surface_class<'py>(py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
    // The pin's annotations are strings (`from __future__ import annotations`).
    let fields = PyList::new(
        py,
        [
            ("digest", "str"),
            ("names", "tuple[str, ...]"),
            ("definitions", "tuple[str, ...]"),
        ],
    )?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("frozen", true)?;
    // `make_dataclass` reads string annotations against the module it is
    // given, which is not imported yet while the extension registers: make
    // it in `dataclasses` and move it after.
    kwargs.set_item("module", "dataclasses")?;
    let class = py
        .import("dataclasses")?
        .getattr("make_dataclass")?
        .call(("ToolSurface", fields), Some(&kwargs))?;
    class.setattr(
        "__doc__",
        "The tool surface of one request, named rather than quoted.",
    )?;
    class.setattr("__qualname__", "ToolSurface")?;
    class.setattr("__module__", MODULE)?;
    Ok(class)
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = namespace::module(m, MODULE)?;
    ns.add("ToolSurface", tool_surface_class(m.py())?)?;
    ns.add_class::<PySurfaceCache>()?;
    ns.add(
        "_estimates",
        PySurfaceCache {
            which: Which::Estimates,
        },
    )?;
    ns.add(
        "_descriptions",
        PySurfaceCache {
            which: Which::Descriptions,
        },
    )?;
    ns.add(
        "_described",
        PySurfaceCache {
            which: Which::Described,
        },
    )?;
    for function in [
        wrap_pyfunction!(_serialise, &ns)?,
        wrap_pyfunction!(read_tool_surface, &ns)?,
        wrap_pyfunction!(tool_surface_tokens, &ns)?,
        wrap_pyfunction!(_forget_claims_for, &ns)?,
        wrap_pyfunction!(surface_needs_describing, &ns)?,
        wrap_pyfunction!(note_surface_described, &ns)?,
        wrap_pyfunction!(surface_descriptions, &ns)?,
        wrap_pyfunction!(forget_tool_surfaces, &ns)?,
    ] {
        add_function(&ns, MODULE, function)?;
    }
    Ok(())
}
