// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::{HashMap, HashSet};

use pyo3::exceptions::PyAttributeError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyModule};

use protocore::runtime::tool_retrieval::{self, DEFAULT_MAX_QUERY_TERMS, ToolRetrievalCandidate};

/// A candidate tool with its searchable text.
#[pyclass(
    frozen,
    subclass,
    name = "ToolRetrievalCandidate",
    module = "protocore.runtime.tool_retrieval"
)]
#[derive(Clone)]
pub(crate) struct PyToolRetrievalCandidate {
    pub(crate) inner: ToolRetrievalCandidate,
}

#[pymethods]
impl PyToolRetrievalCandidate {
    #[new]
    #[pyo3(signature = (name, description, text))]
    fn new(name: String, description: String, text: String) -> Self {
        Self {
            inner: ToolRetrievalCandidate {
                name,
                description,
                text,
            },
        }
    }

    #[getter]
    fn name(&self) -> String {
        self.inner.name.clone()
    }

    #[getter]
    fn description(&self) -> String {
        self.inner.description.clone()
    }

    /// Full searchable corpus: name, description and hint, lowercased.
    #[getter]
    fn text(&self) -> String {
        self.inner.text.clone()
    }

    fn __setattr__(&self, name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(PyAttributeError::new_err(format!(
            "cannot assign to field '{name}'"
        )))
    }

    fn __eq__(&self, other: Bound<'_, PyAny>) -> bool {
        other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false)
    }

    fn __hash__(&self) -> isize {
        let mut acc = 0isize;
        for field in [&self.inner.name, &self.inner.description, &self.inner.text] {
            for byte in field.as_bytes() {
                acc = acc.wrapping_mul(31).wrapping_add(*byte as isize);
            }
        }
        acc
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        let mut parts = Vec::new();
        for (label, value) in [
            ("name", &self.inner.name),
            ("description", &self.inner.description),
            ("text", &self.inner.text),
        ] {
            let rendered = value.clone().into_pyobject(py)?.repr()?.to_string();
            parts.push(format!("{label}={rendered}"));
        }
        Ok(format!("ToolRetrievalCandidate({})", parts.join(", ")))
    }
}

/// Read a candidate off whatever the caller passed: the native class itself,
/// or anything carrying the same three attributes.
fn candidate_from_py(obj: &Bound<'_, PyAny>) -> PyResult<ToolRetrievalCandidate> {
    if let Ok(own) = obj.cast::<PyToolRetrievalCandidate>() {
        return Ok(own.get().inner.clone());
    }
    Ok(ToolRetrievalCandidate {
        name: obj.getattr("name")?.extract()?,
        description: obj.getattr("description")?.extract()?,
        text: obj.getattr("text")?.extract()?,
    })
}

fn candidates_from_py(candidates: &Bound<'_, PyAny>) -> PyResult<Vec<ToolRetrievalCandidate>> {
    let mut out = Vec::new();
    for item in candidates.try_iter()? {
        out.push(candidate_from_py(&item?)?);
    }
    Ok(out)
}

fn candidates_to_py(
    py: Python<'_>,
    candidates: Vec<ToolRetrievalCandidate>,
) -> PyResult<Py<PyList>> {
    let out = PyList::empty(py);
    for inner in candidates {
        out.append(Py::new(py, PyToolRetrievalCandidate { inner })?)?;
    }
    Ok(out.unbind())
}

fn idf_from_py(idf: &Bound<'_, PyAny>) -> PyResult<HashMap<String, f64>> {
    idf.extract()
}

/// Build a retrieval candidate from a tool name and description.
#[pyfunction]
#[pyo3(name = "build_candidate")]
#[pyo3(signature = (name, description, hint=String::new()))]
fn build_candidate_py(name: &str, description: &str, hint: String) -> PyToolRetrievalCandidate {
    PyToolRetrievalCandidate {
        inner: tool_retrieval::build_candidate(name, description, &hint),
    }
}

/// BM25 score for one candidate against `query`.
#[pyfunction]
#[pyo3(name = "bm25_score")]
fn bm25_score_py(
    query: &str,
    candidate: Bound<'_, PyAny>,
    avgdl: f64,
    idf: Bound<'_, PyAny>,
) -> PyResult<f64> {
    Ok(tool_retrieval::bm25_score(
        query,
        &candidate_from_py(&candidate)?,
        avgdl,
        &idf_from_py(&idf)?,
    ))
}

/// Compute inverse-document-frequency over the candidate corpus.
#[pyfunction]
#[pyo3(name = "compute_idf")]
fn compute_idf_py(py: Python<'_>, candidates: Bound<'_, PyAny>) -> PyResult<Py<PyDict>> {
    let idf = tool_retrieval::compute_idf(&candidates_from_py(&candidates)?);
    let out = PyDict::new(py);
    for (term, weight) in idf {
        out.set_item(term, weight)?;
    }
    Ok(out.unbind())
}

/// Compute average document length, in tokens, over the corpus.
#[pyfunction]
#[pyo3(name = "compute_avgdl")]
fn compute_avgdl_py(candidates: Bound<'_, PyAny>) -> PyResult<f64> {
    Ok(tool_retrieval::compute_avgdl(&candidates_from_py(
        &candidates,
    )?))
}

/// Reduce a long query to its top-`max_terms` tokens by IDF weight.
#[pyfunction]
#[pyo3(name = "reduce_query")]
#[pyo3(signature = (text, idf, *, max_terms=DEFAULT_MAX_QUERY_TERMS))]
fn reduce_query_py(text: &str, idf: Bound<'_, PyAny>, max_terms: usize) -> PyResult<Vec<String>> {
    Ok(tool_retrieval::reduce_query(
        text,
        &idf_from_py(&idf)?,
        max_terms,
    ))
}

/// Return top-K candidates by BM25 score, with pinned tools always included.
#[pyfunction]
#[pyo3(name = "retrieve_tools")]
#[pyo3(signature = (query, candidates, *, top_k, pinned=None, query_max_terms=DEFAULT_MAX_QUERY_TERMS))]
fn retrieve_tools_py(
    py: Python<'_>,
    query: &str,
    candidates: Bound<'_, PyAny>,
    top_k: i64,
    pinned: Option<Bound<'_, PyAny>>,
    query_max_terms: usize,
) -> PyResult<Py<PyList>> {
    let pinned: HashSet<String> = match pinned {
        None => HashSet::new(),
        Some(value) => value.extract()?,
    };
    let found = tool_retrieval::retrieve_tools(
        query,
        &candidates_from_py(&candidates)?,
        top_k,
        &pinned,
        query_max_terms,
    );
    candidates_to_py(py, found)
}

/// Zero-score fallback for queries BM25 cannot match exactly.
#[pyfunction]
#[pyo3(name = "normalized_fallback_match")]
#[pyo3(signature = (query, candidates, *, top_k))]
fn normalized_fallback_match_py(
    py: Python<'_>,
    query: &str,
    candidates: Bound<'_, PyAny>,
    top_k: i64,
) -> PyResult<Py<PyList>> {
    let found =
        tool_retrieval::normalized_fallback_match(query, &candidates_from_py(&candidates)?, top_k);
    candidates_to_py(py, found)
}

/// Lowercase, split on word boundaries, drop stopwords.
#[pyfunction]
#[pyo3(name = "_tokenize")]
fn tokenize_py(text: &str) -> Vec<String> {
    tool_retrieval::tokenize(text)
}

/// Loose normalised match between one query token and one document token.
#[pyfunction]
#[pyo3(name = "_tokens_match")]
fn tokens_match_py(query_token: &str, doc_token: &str) -> bool {
    tool_retrieval::tokens_match(query_token, doc_token)
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = crate::compat::register_submodule(
        parent,
        "tool_retrieval",
        "protocore._native.runtime.tool_retrieval",
    )?;
    m.add_class::<PyToolRetrievalCandidate>()?;
    m.add_function(wrap_pyfunction!(build_candidate_py, &m)?)?;
    m.add_function(wrap_pyfunction!(bm25_score_py, &m)?)?;
    m.add_function(wrap_pyfunction!(compute_idf_py, &m)?)?;
    m.add_function(wrap_pyfunction!(compute_avgdl_py, &m)?)?;
    m.add_function(wrap_pyfunction!(reduce_query_py, &m)?)?;
    m.add_function(wrap_pyfunction!(retrieve_tools_py, &m)?)?;
    m.add_function(wrap_pyfunction!(normalized_fallback_match_py, &m)?)?;
    m.add_function(wrap_pyfunction!(tokenize_py, &m)?)?;
    m.add_function(wrap_pyfunction!(tokens_match_py, &m)?)?;
    let py = m.py();
    m.add(
        "_STOPWORDS_EN",
        pyo3::types::PyFrozenSet::new(py, tool_retrieval::STOPWORDS_EN)?,
    )?;
    m.add(
        "_STOPWORDS_RU",
        pyo3::types::PyFrozenSet::new(py, tool_retrieval::STOPWORDS_RU)?,
    )?;
    m.add(
        "_STOPWORDS",
        pyo3::types::PyFrozenSet::new(py, tool_retrieval::STOPWORDS.iter())?,
    )?;
    m.add("_BM25_K1", tool_retrieval::BM25_K1)?;
    m.add("_BM25_B", tool_retrieval::BM25_B)?;
    m.add("_DEFAULT_MAX_QUERY_TERMS", DEFAULT_MAX_QUERY_TERMS)?;
    m.add(
        "_FALLBACK_MIN_TOKEN_LEN",
        tool_retrieval::FALLBACK_MIN_TOKEN_LEN,
    )?;
    m.add(
        "_FALLBACK_MIN_PREFIX_LEN",
        tool_retrieval::FALLBACK_MIN_PREFIX_LEN,
    )?;
    Ok(())
}
