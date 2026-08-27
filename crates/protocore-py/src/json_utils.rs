// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyModule};
use pythonize::{depythonize, pythonize};
use serde_json::Value;

use protocore::constants::MAX_DATA_NESTING_DEPTH;
use protocore::json_utils::{
    is_strict_json_text, json_diff, parse_complete_json, parse_complete_json_any,
    strip_thinking, structured_json_candidates, structured_json_strings, JSONNestingDepthExceeded
        as NativeDepth, OutputParserException as NativeParse, PartialJSONParser as NativePartial,
    RobustStreamingJSONParser as NativeRobust, StreamingJSONParser as NativeStreaming,
};

pyo3::create_exception!(
    json_utils,
    OutputParserException,
    PyValueError,
    "Raised when defensive parsing cannot recover any JSON value."
);
pyo3::create_exception!(
    json_utils,
    JSONNestingDepthExceeded,
    OutputParserException,
    "Raised when a payload nests deeper than the parser is willing to walk."
);

/// The prefix a refusal on depth carries.
///
/// The pure layer folds the depth refusal into its one parse error and keeps
/// the distinction in the message — its own slice extractor reads it back the
/// same way. This is where the class comes back, so a caller catching the
/// narrower exception catches it.
const NESTING_REFUSAL_PREFIX: &str = "json nesting exceeds";

fn parse_err(err: NativeParse) -> PyErr {
    if err.0.starts_with(NESTING_REFUSAL_PREFIX) {
        return JSONNestingDepthExceeded::new_err(err.0);
    }
    OutputParserException::new_err(err.0)
}

fn depth_err(err: NativeDepth) -> PyErr {
    JSONNestingDepthExceeded::new_err(err.0)
}

fn to_py(py: Python<'_>, value: &Value) -> PyResult<Py<PyAny>> {
    Ok(pythonize(py, value)?.unbind())
}

fn from_py(obj: &Bound<'_, PyAny>) -> PyResult<Value> {
    depythonize(obj).map_err(|e| PyValueError::new_err(e.to_string()))
}

#[pyfunction(name = "parse_complete_json")]
#[pyo3(signature = (text, max_depth=MAX_DATA_NESTING_DEPTH))]
fn py_parse_complete_json(py: Python<'_>, text: &str, max_depth: usize) -> PyResult<Py<PyAny>> {
    match parse_complete_json(text, max_depth) {
        Ok(map) => to_py(py, &Value::Object(map)),
        Err(err) => Err(parse_err(err)),
    }
}

#[pyfunction(name = "parse_complete_json_any")]
#[pyo3(signature = (text, max_depth=MAX_DATA_NESTING_DEPTH))]
fn py_parse_complete_json_any(py: Python<'_>, text: &str, max_depth: usize) -> PyResult<Py<PyAny>> {
    match parse_complete_json_any(text, max_depth) {
        Ok(value) => to_py(py, &value),
        Err(err) => Err(parse_err(err)),
    }
}

#[pyfunction(name = "is_strict_json_text")]
#[pyo3(signature = (text, max_depth=MAX_DATA_NESTING_DEPTH))]
fn py_is_strict_json_text(text: &str, max_depth: usize) -> bool {
    is_strict_json_text(text, max_depth)
}

#[pyfunction(name = "strip_thinking")]
fn py_strip_thinking(text: &str) -> String {
    strip_thinking(text)
}

#[pyfunction(name = "structured_json_candidates")]
fn py_structured_json_candidates(py: Python<'_>, text: &str) -> PyResult<Py<PyAny>> {
    let values: Vec<Value> = structured_json_candidates(text)
        .into_iter()
        .map(Value::Object)
        .collect();
    to_py(py, &Value::Array(values))
}

#[pyfunction(name = "structured_json_strings")]
fn py_structured_json_strings(text: &str) -> Vec<String> {
    structured_json_strings(text)
}

#[pyfunction(name = "_json_diff")]
#[pyo3(signature = (old, new, path=""))]
fn py_json_diff<'py>(
    py: Python<'py>,
    old: &Bound<'py, PyAny>,
    new: &Bound<'py, PyAny>,
    path: &str,
) -> PyResult<Py<PyAny>> {
    let old_v = from_py(old)?;
    let new_v = from_py(new)?;
    let patches = json_diff(&old_v, &new_v, path);
    to_py(py, &Value::Array(patches))
}

#[pyfunction(name = "_coerce_generation_text")]
fn py_coerce_generation_text(generation: &Bound<'_, PyAny>) -> PyResult<String> {
    if let Ok(s) = generation.extract::<String>() {
        return Ok(s);
    }
    if let Ok(text) = generation.getattr("text") {
        if let Ok(s) = text.extract::<String>() {
            return Ok(s);
        }
    }
    if let Ok(dict) = generation.cast::<PyDict>() {
        if let Some(value) = dict.get_item("text")? {
            if let Ok(s) = value.extract::<String>() {
                return Ok(s);
            }
        }
    }
    Ok(generation.str()?.to_string())
}

#[pyclass(subclass, name = "PartialJSONParser", module = "protocore.json_utils")]
struct PyPartialJSONParser {
    inner: NativePartial,
}

#[pymethods]
impl PyPartialJSONParser {
    #[new]
    #[pyo3(signature = (max_depth=MAX_DATA_NESTING_DEPTH))]
    fn new(max_depth: usize) -> Self {
        Self {
            inner: NativePartial::new(max_depth),
        }
    }

    #[getter]
    fn max_depth(&self) -> usize {
        self.inner.max_depth
    }

    fn parse(&self, py: Python<'_>, text: &str) -> PyResult<Py<PyAny>> {
        match self.inner.try_parse_with_flag(text) {
            Err(err) => Err(depth_err(err)),
            Ok((None, _)) => Ok(py.None()),
            Ok((Some(value), _)) => to_py(py, &value),
        }
    }

    fn parse_with_flag(&self, py: Python<'_>, text: &str) -> PyResult<(Py<PyAny>, bool)> {
        match self.inner.try_parse_with_flag(text) {
            Err(err) => Err(depth_err(err)),
            Ok((None, repaired)) => Ok((py.None(), repaired)),
            Ok((Some(value), repaired)) => Ok((to_py(py, &value)?, repaired)),
        }
    }

    fn repair(&self, text: &str) -> PyResult<String> {
        self.inner
            .repair(text)
            .map_err(|e| parse_err(e))
    }
}

#[pyclass(subclass, name = "StreamingJSONParser", module = "protocore.json_utils")]
struct PyStreamingJSONParser {
    inner: NativeStreaming,
}

#[pymethods]
impl PyStreamingJSONParser {
    #[new]
    #[pyo3(signature = (max_depth=MAX_DATA_NESTING_DEPTH))]
    fn new(max_depth: usize) -> Self {
        Self {
            inner: NativeStreaming::new(max_depth),
        }
    }

    fn reset(&mut self) {
        self.inner.reset();
    }

    #[getter]
    fn buffer_text(&self) -> String {
        self.inner.buffer_text().to_string()
    }

    fn consume(&mut self, py: Python<'_>, chunk: &str) -> PyResult<Py<PyAny>> {
        match self.inner.consume(chunk) {
            Err(err) => Err(depth_err(err)),
            Ok(None) => Ok(py.None()),
            Ok(Some(value)) => to_py(py, &value),
        }
    }
}

#[pyclass(subclass, name = "RobustStreamingJSONParser", module = "protocore.json_utils")]
struct PyRobustStreamingJSONParser {
    inner: NativeRobust,
}

#[pymethods]
impl PyRobustStreamingJSONParser {
    #[new]
    #[pyo3(signature = (max_depth=MAX_DATA_NESTING_DEPTH))]
    fn new(max_depth: usize) -> Self {
        Self {
            inner: NativeRobust::new(max_depth),
        }
    }

    #[pyo3(signature = (chunk, emit_partial=true))]
    fn consume(&mut self, py: Python<'_>, chunk: &str, emit_partial: bool) -> PyResult<Py<PyAny>> {
        match self.inner.consume(chunk, emit_partial) {
            Err(err) => Err(depth_err(err)),
            Ok(None) => Ok(py.None()),
            Ok(Some(value)) => to_py(py, &value),
        }
    }

    #[pyo3(signature = (raw_fallback=""))]
    fn finalize(&mut self, py: Python<'_>, raw_fallback: &str) -> PyResult<Py<PyAny>> {
        match self.inner.finalize(raw_fallback) {
            Ok(value) => to_py(py, &value),
            Err(err) => Err(parse_err(err)),
        }
    }
}

#[pyclass(subclass, name = "JsonOutputParser", module = "protocore.json_utils")]
struct PyJsonOutputParser {
    pydantic_object: Option<Py<PyAny>>,
    max_depth: usize,
    partial: NativePartial,
}

#[pymethods]
impl PyJsonOutputParser {
    #[new]
    #[pyo3(signature = (pydantic_object=None, max_depth=MAX_DATA_NESTING_DEPTH))]
    fn new(pydantic_object: Option<Py<PyAny>>, max_depth: usize) -> Self {
        Self {
            pydantic_object,
            max_depth,
            partial: NativePartial::new(max_depth),
        }
    }

    #[getter]
    fn pydantic_object(&self, py: Python<'_>) -> Option<Py<PyAny>> {
        self.pydantic_object.as_ref().map(|o| o.clone_ref(py))
    }

    fn get_format_instructions(&self, py: Python<'_>) -> PyResult<String> {
        let Some(obj) = &self.pydantic_object else {
            return Ok("Return a valid JSON object and nothing else.".into());
        };
        let schema = obj.bind(py).call_method0("model_json_schema")?;
        let json_mod = py.import("json")?;
        let kwargs = PyDict::new(py);
        kwargs.set_item("ensure_ascii", true)?;
        kwargs.set_item("indent", 2)?;
        let dumped = json_mod.call_method("dumps", (schema,), Some(&kwargs))?;
        Ok(format!(
            "Return a JSON object that strictly matches this JSON Schema:\n{}",
            dumped.extract::<String>()?
        ))
    }

    fn parse(&self, py: Python<'_>, text: &str) -> PyResult<Py<PyAny>> {
        let parsed = self
            .partial
            .try_parse_with_flag(text)
            .map_err(depth_err)?
            .0
            .ok_or_else(|| OutputParserException::new_err("invalid_json_output"))?;
        self.validate(py, parsed)
    }

    #[pyo3(signature = (generations, partial=false))]
    fn parse_result(
        &self,
        py: Python<'_>,
        generations: Bound<'_, PyAny>,
        partial: bool,
    ) -> PyResult<Py<PyAny>> {
        let seq = generations.extract::<Vec<Py<PyAny>>>()?;
        if seq.is_empty() {
            return Err(OutputParserException::new_err("empty_generation_result"));
        }
        let text = py_coerce_generation_text(seq[0].bind(py))?;
        if partial {
            return match self.partial.try_parse_with_flag(&text).map_err(depth_err)? {
                (None, _) => Ok(py.None()),
                (Some(value), _) => self.validate(py, value),
            };
        }
        self.parse(py, &text)
    }

    #[pyo3(signature = (chunks, yield_diffs=false, include_partial=true))]
    fn parse_stream(
        &self,
        py: Python<'_>,
        chunks: Bound<'_, PyAny>,
        yield_diffs: bool,
        include_partial: bool,
    ) -> PyResult<Py<PyAny>> {
        let mut parser = NativeRobust::new(self.max_depth);
        let mut previous: Option<Value> = None;
        let mut out = Vec::new();
        for chunk in chunks.try_iter()? {
            let chunk: String = chunk?.extract()?;
            let Some(parsed) = parser.consume(&chunk, include_partial).map_err(depth_err)? else {
                continue;
            };
            let validated_py = self.validate(py, parsed)?;
            if yield_diffs {
                let validated = self.to_json_value(py, validated_py.bind(py))?;
                if let Some(prev) = &previous {
                    let patches = json_diff(prev, &validated, "");
                    out.push(to_py(py, &Value::Array(patches))?);
                } else {
                    out.push(to_py(py, &validated)?);
                }
                previous = Some(validated);
            } else {
                out.push(validated_py);
            }
        }
        Ok(PyList::new(py, out)?.unbind().into_any())
    }

    fn parse_stream_final(&self, py: Python<'_>, chunks: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let mut parser = NativeRobust::new(self.max_depth);
        let mut final_value: Option<Value> = None;
        let mut raw = String::new();
        for chunk in chunks.try_iter()? {
            let chunk: String = chunk?.extract()?;
            raw.push_str(&chunk);
            if let Some(parsed) = parser.consume(&chunk, true).map_err(depth_err)? {
                final_value = Some(parsed);
            }
        }
        let data = match final_value {
            Some(v) => v,
            None => parser
                .finalize(&raw)
                .map_err(|e| parse_err(e))?,
        };
        self.validate(py, data)
    }
}

impl PyJsonOutputParser {
    fn validate(&self, py: Python<'_>, data: Value) -> PyResult<Py<PyAny>> {
        let py_data = to_py(py, &data)?;
        let Some(obj) = &self.pydantic_object else {
            return Ok(py_data);
        };
        match obj.bind(py).call_method1("model_validate", (py_data,)) {
            Ok(result) => Ok(result.unbind()),
            Err(err) => {
                let msg = err.value(py).str()?.to_string();
                Err(OutputParserException::new_err(format!(
                    "pydantic_validation_failed:{msg}"
                )))
            }
        }
    }

    fn to_json_value(&self, py: Python<'_>, obj: &Bound<'_, PyAny>) -> PyResult<Value> {
        if let Ok(dumped) = crate::compat::dumped_document(obj) {
            return from_py(&dumped);
        }
        from_py(obj)
    }
}

/// Whether a text opens more containers than the bound allows.
#[pyfunction(name = "_exceeds_nesting_depth")]
fn py_exceeds_nesting_depth(text: &str, max_depth: usize) -> bool {
    protocore::json_utils::exceeds_nesting_depth(text, max_depth)
}

/// Refuse a document nested deeper than the bound, before any parser sees it.
#[pyfunction(name = "_reject_deep_nesting")]
fn py_reject_deep_nesting(text: &str, max_depth: usize) -> PyResult<()> {
    protocore::json_utils::reject_deep_nesting(text, max_depth).map_err(depth_err)
}

/// Parse one JSON value, falling back to the literal form some models emit.
#[pyfunction(name = "_parse_any")]
#[pyo3(signature = (candidate, *, max_depth=MAX_DATA_NESTING_DEPTH))]
fn py_parse_any(py: Python<'_>, candidate: &str, max_depth: usize) -> PyResult<Py<PyAny>> {
    match protocore::json_utils::parse_any(candidate, max_depth) {
        Ok(value) => to_py(py, &value),
        Err(err) => Err(parse_err(err)),
    }
}

/// The first balanced document inside mixed text.
#[pyfunction(name = "_extract_json_slice")]
#[pyo3(signature = (text, *, max_depth=MAX_DATA_NESTING_DEPTH))]
fn py_extract_json_slice(text: &str, max_depth: usize) -> PyResult<String> {
    protocore::json_utils::extract_json_slice(text, max_depth).map_err(parse_err)
}

/// One JSON Pointer token with its two reserved characters escaped.
#[pyfunction(name = "_escape_json_pointer_token")]
fn py_escape_json_pointer_token(token: &str) -> String {
    protocore::json_utils::escape_json_pointer_token(token)
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = parent.py();
    let m = PyModule::new(py, "json_utils")?;
    m.add(
        "OutputParserException",
        m.py().get_type::<OutputParserException>(),
    )?;
    m.add(
        "JSONNestingDepthExceeded",
        m.py().get_type::<JSONNestingDepthExceeded>(),
    )?;
    m.add_function(wrap_pyfunction!(py_strip_thinking, &m)?)?;
    m.add_function(wrap_pyfunction!(py_parse_complete_json, &m)?)?;
    m.add_function(wrap_pyfunction!(py_parse_complete_json_any, &m)?)?;
    m.add_function(wrap_pyfunction!(py_is_strict_json_text, &m)?)?;
    m.add_function(wrap_pyfunction!(py_structured_json_candidates, &m)?)?;
    m.add_function(wrap_pyfunction!(py_structured_json_strings, &m)?)?;
    m.add_function(wrap_pyfunction!(py_json_diff, &m)?)?;
    m.add_function(wrap_pyfunction!(py_coerce_generation_text, &m)?)?;
    m.add_function(wrap_pyfunction!(py_exceeds_nesting_depth, &m)?)?;
    m.add_function(wrap_pyfunction!(py_reject_deep_nesting, &m)?)?;
    m.add_function(wrap_pyfunction!(py_parse_any, &m)?)?;
    m.add_function(wrap_pyfunction!(py_extract_json_slice, &m)?)?;
    m.add_function(wrap_pyfunction!(py_escape_json_pointer_token, &m)?)?;
    m.add("THINK_TAG_PATTERN", protocore::json_utils::THINK_TAG_PATTERN)?;
    m.add(
        "THINK_TAG_UNCLOSED_PATTERN",
        protocore::json_utils::THINK_TAG_UNCLOSED_PATTERN,
    )?;
    m.add("JSON_FENCE_PATTERN", protocore::json_utils::JSON_FENCE_PATTERN)?;
    m.add_class::<PyPartialJSONParser>()?;
    m.add_class::<PyStreamingJSONParser>()?;
    m.add_class::<PyRobustStreamingJSONParser>()?;
    m.add_class::<PyJsonOutputParser>()?;
    m.setattr("strip_thinking_tokens", m.getattr("strip_thinking")?)?;
    parent.add_submodule(&m)?;
    py.import("sys")?
        .getattr("modules")?
        .set_item("protocore._native.json_utils", &m)?;
    Ok(())
}
