// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.contracts.tool_retrieval`: the searchable form of a tool, the
//! retrieval settings and the rank fusion.

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PySet, PyType};
use pyo3::wrap_pyfunction;

use crate::bind::leaves::add_function;
use crate::native_dataclass;

const MODULE: &str = "protocore.contracts.tool_retrieval";

native_dataclass!(
    PyToolDocument,
    "ToolDocument",
    "protocore.contracts.tool_retrieval"
);
native_dataclass!(
    PyRetrievalSettings,
    "RetrievalSettings",
    "protocore.contracts.tool_retrieval"
);

#[pymethods]
impl PyRetrievalSettings {
    /// The settings a run's constants snapshot asks for.
    #[classmethod]
    fn from_constants<'py>(
        cls: &Bound<'py, PyType>,
        rc: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let kwargs = PyDict::new(cls.py());
        for (field, constant) in [
            ("name_weight", "tool_retrieval_name_weight"),
            ("search_hint_weight", "tool_retrieval_search_hint_weight"),
            ("summary_weight", "tool_retrieval_summary_weight"),
            ("description_weight", "tool_retrieval_description_weight"),
            ("parameters_weight", "tool_retrieval_parameters_weight"),
            ("bm25_k1", "tool_retrieval_bm25_k1"),
            ("bm25_b", "tool_retrieval_bm25_b"),
            ("lexicon_weight", "tool_retrieval_lexicon_weight"),
            (
                "fusion_rank_constant",
                "tool_retrieval_fusion_rank_constant",
            ),
        ] {
            kwargs.set_item(field, rc.getattr(constant)?)?;
        }
        cls.call((), Some(&kwargs))
    }
}

/// Fuse several best-first rankings into one.
#[pyfunction]
#[pyo3(signature = (rankings, *, limit, rank_constant))]
fn reciprocal_rank_fusion<'py>(
    rankings: &Bound<'py, PyAny>,
    limit: &Bound<'py, PyAny>,
    rank_constant: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyList>> {
    let py = rankings.py();
    if limit.le(0)? {
        return Ok(PyList::empty(py));
    }
    let scores = PyDict::new(py);
    for ranking in rankings.try_iter()? {
        let seen = PySet::empty(py)?;
        for (index, name) in ranking?.try_iter()?.enumerate() {
            let name = name?;
            if seen.contains(&name)? {
                continue;
            }
            seen.add(&name)?;
            let position = index + 1;
            let share = 1.0_f64
                .into_pyobject(py)?
                .into_any()
                .div(rank_constant.add(position)?)?;
            let held = match scores.get_item(&name)? {
                Some(held) => held,
                None => 0.0_f64.into_pyobject(py)?.into_any(),
            };
            scores.set_item(&name, held.add(share)?)?;
        }
    }
    let keyed = PyList::empty(py);
    for (name, score) in scores.iter() {
        keyed.append((score.neg()?, name))?;
    }
    keyed.call_method0("sort")?;
    let out = PyList::empty(py);
    for item in keyed.try_iter()? {
        out.append(item?.get_item(1)?)?;
    }
    let sliced = py
        .import("builtins")?
        .getattr("slice")?
        .call1((py.None(), limit))?;
    out.as_any()
        .get_item(sliced)?
        .cast_into::<PyList>()
        .map_err(Into::into)
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_class::<PyToolDocument>()?;
    ns.add_class::<PyRetrievalSettings>()?;
    add_function(&ns, MODULE, wrap_pyfunction!(reciprocal_rank_fusion, &ns)?)?;
    Ok(())
}
