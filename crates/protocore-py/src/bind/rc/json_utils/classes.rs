// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The classes of `protocore.json_utils`: the atoms and frames of the
//! repair, the partial and streaming parsers, the incremental view, the
//! robust stream parser and `JsonOutputParser`.
//!
//! The view and the robust parser build their trees as Python objects
//! ([`PyTree`]): a snapshot is a fresh copy of the open spine whose finished
//! containers are shared with the view, as the reference's are, and
//! equality is Python's `==`.

use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyDict, PyList, PyString, PyTuple, PyType};

use protocore::json_utils::output::{NO_SCHEMA_INSTRUCTIONS, SCHEMA_INSTRUCTIONS_LEAD};
use protocore::json_utils::parse::cleanup_dangling_tokens;
use protocore::json_utils::view::{
    IncrementalPartialView, RobustError, RobustState, Slot, Snapshot, TreeBuilder, robust_consume,
    robust_finalize, settle_emission,
};
use protocore::json_utils::{
    Cause, DEFAULT_MAX_DEPTH, DumpOptions, ParseError, PartialJSONParser, PyStr,
    StreamingJSONParser, dumps,
};

use super::convert::{
    output_parser_exception, py_error, py_text, py_value, text_arg, value_of, with_interpreter,
};

static UNSET: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
static AMBIGUOUS: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
static VALIDATION_ERROR: PyOnceLock<Py<PyAny>> = PyOnceLock::new();

fn sentinel<'py>(py: Python<'py>, cell: &'static PyOnceLock<Py<PyAny>>) -> Bound<'py, PyAny> {
    cell.get_or_init(py, || {
        py.get_type::<pyo3::types::PyAny>()
            .call0()
            .map_or_else(|_| py.None(), Bound::unbind)
    })
    .bind(py)
    .clone()
}

/// `_UNSET`: no value yet.
pub(super) fn unset(py: Python<'_>) -> Bound<'_, PyAny> {
    sentinel(py, &UNSET)
}

/// `_AMBIGUOUS`: the view cannot decide.
pub(super) fn ambiguous(py: Python<'_>) -> Bound<'_, PyAny> {
    sentinel(py, &AMBIGUOUS)
}

/// A depth bound argument: a Python `int` (one past `i64` bounds nothing a
/// document can reach, so it is clamped).
pub(super) fn depth_arg(value: Option<&Bound<'_, PyAny>>) -> PyResult<i64> {
    let Some(value) = value else {
        return Ok(DEFAULT_MAX_DEPTH);
    };
    if !value.is_instance_of::<pyo3::types::PyInt>() {
        return Err(PyTypeError::new_err(format!(
            "max_depth must be int, not {}",
            value.get_type().name()?
        )));
    }
    match value.extract::<i64>() {
        Ok(depth) => Ok(depth),
        Err(_) => Ok(if value.lt(0)? { i64::MIN } else { i64::MAX }),
    }
}

fn optional<'py>(py: Python<'py>, value: Option<&Py<PyAny>>) -> Bound<'py, PyAny> {
    value.map_or_else(|| unset(py), |value| value.bind(py).clone())
}

fn from_optional(value: &Bound<'_, PyAny>) -> Option<Py<PyAny>> {
    (!value.is(unset(value.py()))).then(|| value.clone().unbind())
}

fn robust_error(py: Python<'_>, error: RobustError<PyErr>) -> PyErr {
    match error {
        RobustError::Parse(error) => py_error(py, error),
        RobustError::Build(error) => error,
    }
}

// --- the tree of Python objects ------------------------------------------------------

/// The view's tree as Python `dict`s and `list`s.
pub(super) struct PyTree<'py> {
    pub(super) py: Python<'py>,
}

impl TreeBuilder for PyTree<'_> {
    type Node = Py<PyAny>;
    type Error = PyErr;

    fn clone_node(&mut self, node: &Py<PyAny>) -> Py<PyAny> {
        node.clone_ref(self.py)
    }

    fn container(&mut self, is_object: bool) -> PyResult<Py<PyAny>> {
        Ok(if is_object {
            PyDict::new(self.py).into_any().unbind()
        } else {
            PyList::empty(self.py).into_any().unbind()
        })
    }

    fn place(&mut self, container: &mut Py<PyAny>, slot: &Slot, value: Py<PyAny>) -> PyResult<()> {
        let container = container.bind(self.py);
        match slot {
            Slot::Key(key) => container.set_item(py_text(self.py, key)?, value),
            Slot::Index(index) => {
                let list = container.cast::<PyList>()?;
                if *index == list.len() {
                    list.append(value)
                } else {
                    list.set_item(*index, value)
                }
            }
        }
    }

    fn copy(&mut self, container: &Py<PyAny>, is_object: bool) -> PyResult<Py<PyAny>> {
        let container = container.bind(self.py);
        Ok(if is_object {
            container.cast::<PyDict>()?.copy()?.into_any().unbind()
        } else {
            // `list(container)`: one slice of the whole list, which CPython
            // copies as a block (the item pointers and their references)
            // rather than item by item through the iterator protocol.
            let list = container.cast::<PyList>()?;
            list.get_slice(0, list.len()).into_any().unbind()
        })
    }

    fn value(&mut self, value: protocore::json_utils::Value) -> PyResult<Py<PyAny>> {
        Ok(py_value(self.py, &value)?.unbind())
    }

    fn eq(&mut self, left: &Py<PyAny>, right: &Py<PyAny>) -> PyResult<bool> {
        left.bind(self.py).eq(right.bind(self.py))
    }

    fn ne(&mut self, left: &Py<PyAny>, right: &Py<PyAny>) -> PyResult<bool> {
        left.bind(self.py).ne(right.bind(self.py))
    }
}

// --- _Atom and _Frame ---------------------------------------------------------------

/// `_Atom`: one string literal, one whitespace run, or one other character.
#[pyclass(name = "_Atom", module = "protocore.json_utils")]
pub(super) struct PyAtom {
    #[pyo3(get, set)]
    kind: Py<PyAny>,
    #[pyo3(get, set)]
    text: Py<PyAny>,
    #[pyo3(get, set)]
    closed: Py<PyAny>,
}

crate::gc::gc_class!(PyAtom {
    traverse: [kind, text, closed]
});

impl PyAtom {
    pub(super) fn build(py: Python<'_>, kind: &str, text: &PyStr, closed: bool) -> PyResult<Self> {
        Ok(Self {
            kind: PyString::new(py, kind).into_any().unbind(),
            text: py_text(py, text)?.unbind(),
            closed: pyo3::types::PyBool::new(py, closed)
                .to_owned()
                .into_any()
                .unbind(),
        })
    }
}

#[pymethods]
impl PyAtom {
    #[new]
    #[pyo3(signature = (kind, text, *, closed = None))]
    fn new(py: Python<'_>, kind: Py<PyAny>, text: Py<PyAny>, closed: Option<Py<PyAny>>) -> Self {
        Self {
            kind,
            text,
            closed: closed.unwrap_or_else(|| {
                pyo3::types::PyBool::new(py, true)
                    .to_owned()
                    .into_any()
                    .unbind()
            }),
        }
    }
}

/// `_Frame`: one open container plus the slot it occupies in its parent.
#[pyclass(name = "_Frame", module = "protocore.json_utils")]
pub(super) struct PyFrame {
    #[pyo3(get, set)]
    container: Py<PyAny>,
    #[pyo3(get, set)]
    is_object: Py<PyAny>,
    #[pyo3(get, set)]
    key: Py<PyAny>,
    #[pyo3(get, set)]
    slot: Py<PyAny>,
}

crate::gc::gc_class!(PyFrame {
    traverse: [container, is_object, key, slot]
});

#[pymethods]
impl PyFrame {
    #[new]
    #[pyo3(signature = (container, *, is_object, slot))]
    fn new(py: Python<'_>, container: Py<PyAny>, is_object: Py<PyAny>, slot: Py<PyAny>) -> Self {
        Self {
            container,
            is_object,
            key: py.None(),
            slot,
        }
    }
}

// --- PartialJSONParser ----------------------------------------------------------------

/// `PartialJSONParser`: repair-and-parse for truncated JSON.
#[pyclass(name = "PartialJSONParser", module = "protocore.json_utils", subclass)]
pub(super) struct PyPartialJSONParser {
    pub(super) inner: PartialJSONParser,
}

fn value_or_none<'py>(
    py: Python<'py>,
    value: Option<protocore::json_utils::Value>,
) -> PyResult<Bound<'py, PyAny>> {
    match value {
        Some(value) => py_value(py, &value),
        None => Ok(py.None().into_bound(py)),
    }
}

#[pymethods]
impl PyPartialJSONParser {
    #[new]
    #[pyo3(signature = (*, max_depth = None), text_signature = "(*, max_depth=200)")]
    fn new(max_depth: Option<&Bound<'_, PyAny>>) -> PyResult<Self> {
        Ok(Self {
            inner: PartialJSONParser::new(depth_arg(max_depth)?),
        })
    }

    #[getter]
    fn max_depth(&self) -> i64 {
        self.inner.max_depth
    }

    #[setter]
    fn set_max_depth(&mut self, value: &Bound<'_, PyAny>) -> PyResult<()> {
        self.inner.max_depth = depth_arg(Some(value))?;
        Ok(())
    }

    /// Parse complete JSON or repair an incomplete JSON prefix.
    fn parse<'py>(&self, py: Python<'py>, text: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
        let text = text_arg(text, "text")?;
        let parsed = with_interpreter(|| self.inner.parse(&text)).map_err(|e| py_error(py, e))?;
        value_or_none(py, parsed)
    }

    /// Parse complete JSON or repair an incomplete JSON prefix; with the
    /// flag that says it was repaired.
    fn parse_with_flag<'py>(
        &self,
        py: Python<'py>,
        text: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyTuple>> {
        let text = text_arg(text, "text")?;
        let (value, repaired) =
            with_interpreter(|| self.inner.parse_with_flag(&text)).map_err(|e| py_error(py, e))?;
        PyTuple::new(
            py,
            [
                value_or_none(py, value)?,
                pyo3::types::PyBool::new(py, repaired).to_owned().into_any(),
            ],
        )
    }

    /// Repair an incomplete JSON payload to a parseable state.
    fn repair<'py>(
        &self,
        py: Python<'py>,
        text: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let text = text_arg(text, "text")?;
        let repaired =
            with_interpreter(|| self.inner.repair(&text)).map_err(|e| py_error(py, e))?;
        py_text(py, &repaired)
    }

    fn _cleanup_dangling_tokens<'py>(
        &self,
        py: Python<'py>,
        candidate: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let candidate = text_arg(candidate, "candidate")?;
        py_text(py, &cleanup_dangling_tokens(candidate.as_bytes()))
    }
}

// --- StreamingJSONParser ---------------------------------------------------------------

/// `StreamingJSONParser`: emits the first complete JSON value.
#[pyclass(
    name = "StreamingJSONParser",
    module = "protocore.json_utils",
    subclass
)]
pub(super) struct PyStreamingJSONParser {
    pub(super) inner: StreamingJSONParser,
}

#[pymethods]
impl PyStreamingJSONParser {
    #[new]
    #[pyo3(signature = (*, max_depth = None), text_signature = "(*, max_depth=200)")]
    fn new(max_depth: Option<&Bound<'_, PyAny>>) -> PyResult<Self> {
        Ok(Self {
            inner: StreamingJSONParser::new(depth_arg(max_depth)?),
        })
    }

    #[getter]
    fn max_depth(&self) -> i64 {
        self.inner.max_depth
    }

    #[setter]
    fn set_max_depth(&mut self, value: &Bound<'_, PyAny>) -> PyResult<()> {
        self.inner.max_depth = depth_arg(Some(value))?;
        Ok(())
    }

    /// Reset parser state so a new payload can be consumed.
    fn reset(&mut self) {
        self.inner.reset();
    }

    /// Current accumulated buffer (for partial-repair fallback).
    #[getter]
    fn buffer_text<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        py_text(py, &self.inner.buffer_text())
    }

    #[getter]
    fn _buffer<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let chars = self
            .inner
            .buffer_text()
            .code_points()
            .map(|cp| {
                let mut one = PyStr::new();
                one.push(cp);
                py_text(py, &one)
            })
            .collect::<PyResult<Vec<_>>>()?;
        PyList::new(py, chars)
    }

    #[getter]
    fn _depth(&self) -> i64 {
        self.inner.depth()
    }

    #[getter]
    fn _in_string(&self) -> bool {
        self.inner.in_string()
    }

    #[getter]
    fn _escape(&self) -> bool {
        self.inner.escape()
    }

    #[getter]
    fn _started(&self) -> bool {
        self.inner.started()
    }

    /// Feed one chunk; the parsed value when fully balanced, else `None`.
    fn consume<'py>(
        &mut self,
        py: Python<'py>,
        chunk: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let chunk = text_arg(chunk, "chunk")?;
        let parsed =
            with_interpreter(|| self.inner.consume(&chunk)).map_err(|e| py_error(py, e))?;
        value_or_none(py, parsed)
    }

    fn _consume_char<'py>(
        &mut self,
        py: Python<'py>,
        char: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let text = text_arg(char, "char")?;
        let mut points = text.code_points();
        let (Some(cp), None) = (points.next(), points.next()) else {
            return Err(PyTypeError::new_err("_consume_char takes one character"));
        };
        let parsed =
            with_interpreter(|| self.inner.consume_char(cp)).map_err(|e| py_error(py, e))?;
        value_or_none(py, parsed)
    }
}

// --- _IncrementalPartialView -------------------------------------------------------------

/// `_IncrementalPartialView`: a live mirror of `PartialJSONParser.parse`
/// over a growing buffer.
#[pyclass(name = "_IncrementalPartialView", module = "protocore.json_utils")]
pub(super) struct PyIncrementalPartialView {
    pub(super) inner: IncrementalPartialView<Py<PyAny>>,
}

/// The containers and scalars of the tree the view built and handed out
/// (a host may store the view in one of them).
#[pymethods]
impl PyIncrementalPartialView {
    fn __traverse__(&self, visit: pyo3::PyVisit<'_>) -> Result<(), pyo3::PyTraverseError> {
        crate::gc::guarded(|| self.inner.nodes().try_for_each(|node| visit.call(node)))
    }

    fn __clear__(&mut self) {
        drop(std::mem::replace(
            &mut self.inner,
            IncrementalPartialView::new(),
        ));
    }
}

#[pymethods]
impl PyIncrementalPartialView {
    #[new]
    fn new() -> Self {
        Self {
            inner: IncrementalPartialView::new(),
        }
    }

    /// Drop all state, as after a complete value was emitted.
    fn reset(&mut self) {
        self.inner.reset();
    }

    #[getter]
    fn supported(&self) -> bool {
        self.inner.supported
    }

    #[setter]
    fn set_supported(&mut self, value: bool) {
        self.inner.supported = value;
    }

    #[getter]
    fn tree_dirty(&self) -> bool {
        self.inner.tree_dirty
    }

    #[setter]
    fn set_tree_dirty(&mut self, value: bool) {
        self.inner.tree_dirty = value;
    }

    #[getter]
    fn pending<'py>(&self, py: Python<'py>) -> Bound<'py, PyAny> {
        optional(py, self.inner.pending.as_ref())
    }

    #[setter]
    fn set_pending(&mut self, value: &Bound<'_, PyAny>) {
        self.inner.pending = from_optional(value);
    }

    #[getter]
    fn emitted_pending<'py>(&self, py: Python<'py>) -> Bound<'py, PyAny> {
        optional(py, self.inner.emitted_pending.as_ref())
    }

    #[setter]
    fn set_emitted_pending(&mut self, value: &Bound<'_, PyAny>) {
        self.inner.emitted_pending = from_optional(value);
    }

    #[getter]
    fn _state(&self) -> u8 {
        self.inner.state()
    }

    /// Feed the same characters the accumulator just took.
    fn consume(&mut self, py: Python<'_>, chunk: &Bound<'_, PyAny>) -> PyResult<()> {
        let chunk = text_arg(chunk, "chunk")?;
        with_interpreter(|| self.inner.consume(&mut PyTree { py }, &chunk))
    }

    /// The partial value, `None`, or `_AMBIGUOUS`.
    fn snapshot<'py>(&mut self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        Ok(
            match with_interpreter(|| self.inner.snapshot(&mut PyTree { py }))? {
                Snapshot::Nothing => py.None().into_bound(py),
                Snapshot::Ambiguous => ambiguous(py),
                Snapshot::Value(value) => value.into_bound(py),
            },
        )
    }
}

// --- RobustStreamingJSONParser -------------------------------------------------------------

/// `RobustStreamingJSONParser`: streaming with partial-repair emission.
#[pyclass(
    name = "RobustStreamingJSONParser",
    module = "protocore.json_utils",
    subclass
)]
pub(super) struct PyRobustStreamingJSONParser {
    #[pyo3(get, set)]
    streaming: Py<PyStreamingJSONParser>,
    #[pyo3(get, set)]
    partial: Py<PyPartialJSONParser>,
    #[pyo3(get, set)]
    _view: Py<PyIncrementalPartialView>,
    state: RobustState<Py<PyAny>>,
}

crate::gc::gc_class!(PyRobustStreamingJSONParser {
    traverse: [streaming, partial, _view]
});

impl PyRobustStreamingJSONParser {
    pub(super) fn build(py: Python<'_>, max_depth: i64) -> PyResult<Self> {
        Ok(Self {
            streaming: Py::new(
                py,
                PyStreamingJSONParser {
                    inner: StreamingJSONParser::new(max_depth),
                },
            )?,
            partial: Py::new(
                py,
                PyPartialJSONParser {
                    inner: PartialJSONParser::new(max_depth),
                },
            )?,
            _view: Py::new(py, PyIncrementalPartialView::new())?,
            state: RobustState::default(),
        })
    }

    pub(super) fn consume_chunk(
        &mut self,
        py: Python<'_>,
        chunk: &PyStr,
        emit_partial: bool,
    ) -> PyResult<Option<Py<PyAny>>> {
        let mut streaming = self.streaming.borrow_mut(py);
        let partial = self.partial.borrow(py);
        let mut view = self._view.borrow_mut(py);
        with_interpreter(|| {
            robust_consume(
                &mut PyTree { py },
                &mut streaming.inner,
                &partial.inner,
                &mut view.inner,
                &mut self.state,
                chunk,
                emit_partial,
            )
        })
        .map_err(|error| robust_error(py, error))
    }

    pub(super) fn finalize_with(
        &self,
        py: Python<'_>,
        raw_fallback: &PyStr,
    ) -> PyResult<Py<PyAny>> {
        let streaming = self.streaming.borrow(py);
        let partial = self.partial.borrow(py);
        with_interpreter(|| {
            robust_finalize(
                &mut PyTree { py },
                &streaming.inner,
                &partial.inner,
                &self.state,
                raw_fallback,
            )
        })
        .map_err(|error| robust_error(py, error))
    }
}

#[pymethods]
impl PyRobustStreamingJSONParser {
    #[new]
    #[pyo3(signature = (*, max_depth = None), text_signature = "(*, max_depth=200)")]
    fn new(py: Python<'_>, max_depth: Option<&Bound<'_, PyAny>>) -> PyResult<Self> {
        Self::build(py, depth_arg(max_depth)?)
    }

    #[getter]
    fn _last_partial<'py>(&self, py: Python<'py>) -> Bound<'py, PyAny> {
        optional(py, self.state.last_partial.as_ref())
    }

    #[setter(_last_partial)]
    fn set_last_partial(&mut self, value: &Bound<'_, PyAny>) {
        self.state.last_partial = from_optional(value);
    }

    #[getter]
    fn _recheck(&self) -> bool {
        self.state.recheck
    }

    #[setter(_recheck)]
    fn set_recheck(&mut self, value: bool) {
        self.state.recheck = value;
    }

    #[getter]
    fn _last_complete<'py>(&self, py: Python<'py>) -> Bound<'py, PyAny> {
        self.state
            .last_complete
            .as_ref()
            .map_or_else(|| py.None().into_bound(py), |value| value.bind(py).clone())
    }

    #[setter(_last_complete)]
    fn set_last_complete(&mut self, value: &Bound<'_, PyAny>) {
        self.state.last_complete = (!value.is_none()).then(|| value.clone().unbind());
    }

    /// Consume a chunk; a complete or partial JSON value, or `None`.
    #[pyo3(signature = (chunk, *, emit_partial = true))]
    fn consume<'py>(
        &mut self,
        py: Python<'py>,
        chunk: &Bound<'py, PyAny>,
        emit_partial: bool,
    ) -> PyResult<Bound<'py, PyAny>> {
        let chunk = text_arg(chunk, "chunk")?;
        Ok(self
            .consume_chunk(py, &chunk, emit_partial)?
            .map_or_else(|| py.None().into_bound(py), |value| value.into_bound(py)))
    }

    /// Record that `value` is what a caller has now been shown.
    fn _settle_emission(&mut self, py: Python<'_>, value: &Bound<'_, PyAny>) {
        let mut view = self._view.borrow_mut(py);
        let value = (!value.is_none()).then(|| value.clone().unbind());
        settle_emission(&mut PyTree { py }, &mut view.inner, &mut self.state, value);
    }

    /// The last complete value, or one final partial repair.
    #[pyo3(signature = (raw_fallback = None), text_signature = "(raw_fallback='')")]
    fn finalize(
        &self,
        py: Python<'_>,
        raw_fallback: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        let fallback = match raw_fallback {
            Some(text) => text_arg(text, "raw_fallback")?,
            None => PyStr::new(),
        };
        self.finalize_with(py, &fallback)
    }
}

// --- JsonOutputParser -------------------------------------------------------------------

/// `JsonOutputParser[TModel]`: a Pydantic-aware JSON output parser.
#[pyclass(name = "JsonOutputParser", module = "protocore.json_utils", subclass)]
pub(super) struct PyJsonOutputParser {
    #[pyo3(get, set)]
    pydantic_object: Py<PyAny>,
    max_depth: i64,
    #[pyo3(get, set)]
    partial_parser: Py<PyPartialJSONParser>,
}

crate::gc::gc_class!(PyJsonOutputParser {
    traverse: [pydantic_object, partial_parser]
});

fn validation_error_class(py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
    let class = VALIDATION_ERROR.get_or_try_init(py, || -> PyResult<Py<PyAny>> {
        Ok(py.import("pydantic")?.getattr("ValidationError")?.unbind())
    })?;
    Ok(class.bind(py).clone())
}

impl PyJsonOutputParser {
    fn validate<'py>(
        &self,
        py: Python<'py>,
        data: Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let model = self.pydantic_object.bind(py);
        if model.is_none() {
            return Ok(data);
        }
        match model.call_method1("model_validate", (data,)) {
            Ok(validated) => Ok(validated),
            Err(error) if error.is_instance(py, &validation_error_class(py)?) => {
                let exc = output_parser_exception(py)?.call1((format!(
                    "pydantic_validation_failed:{}",
                    error.value(py).str()?
                ),))?;
                exc.setattr("__cause__", error.value(py))?;
                Err(PyErr::from_value(exc))
            }
            Err(error) => Err(error),
        }
    }

    fn parse_text<'py>(&self, py: Python<'py>, text: &PyStr) -> PyResult<Bound<'py, PyAny>> {
        let parsed = {
            let parser = self.partial_parser.borrow(py);
            with_interpreter(|| parser.inner.parse(text)).map_err(|e| py_error(py, e))?
        };
        match parsed {
            Some(value) => self.validate(py, py_value(py, &value)?),
            None => Err(py_error(
                py,
                ParseError::OutputParser {
                    message: "invalid_json_output".to_string(),
                    cause: Cause::None,
                },
            )),
        }
    }
}

#[pymethods]
impl PyJsonOutputParser {
    #[new]
    #[pyo3(
        signature = (pydantic_object = None, *, max_depth = None),
        text_signature = "(pydantic_object=None, *, max_depth=200)"
    )]
    fn new(
        py: Python<'_>,
        pydantic_object: Option<Py<PyAny>>,
        max_depth: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let max_depth = depth_arg(max_depth)?;
        Ok(Self {
            pydantic_object: pydantic_object.unwrap_or_else(|| py.None()),
            max_depth,
            partial_parser: Py::new(
                py,
                PyPartialJSONParser {
                    inner: PartialJSONParser::new(max_depth),
                },
            )?,
        })
    }

    #[classmethod]
    fn __class_getitem__<'py>(
        cls: &Bound<'py, PyType>,
        item: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        cls.py()
            .import("types")?
            .getattr("GenericAlias")?
            .call1((cls, item))
    }

    #[getter]
    fn max_depth(&self) -> i64 {
        self.max_depth
    }

    #[setter]
    fn set_max_depth(&mut self, value: &Bound<'_, PyAny>) -> PyResult<()> {
        self.max_depth = depth_arg(Some(value))?;
        Ok(())
    }

    /// Return JSON Schema-formatted prompt instruction suffix.
    fn get_format_instructions(&self, py: Python<'_>) -> PyResult<String> {
        let model = self.pydantic_object.bind(py);
        if model.is_none() {
            return Ok(NO_SCHEMA_INSTRUCTIONS.to_string());
        }
        let schema = value_of(&model.call_method0("model_json_schema")?)?;
        let options = DumpOptions {
            indent: Some(2),
            ..DumpOptions::default()
        };
        let text = with_interpreter(|| dumps(&schema, options))
            .map_err(|error| py_error(py, ParseError::from(error)))?;
        Ok(format!("{SCHEMA_INSTRUCTIONS_LEAD}{text}"))
    }

    /// Parse `text` to a Pydantic instance (or the raw value without a schema).
    fn parse<'py>(&self, py: Python<'py>, text: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
        let text = text_arg(text, "text")?;
        self.parse_text(py, &text)
    }

    /// Parse a list of generation-shaped objects (str, `.text`, or dict).
    #[pyo3(signature = (generations, *, partial = false))]
    fn parse_result<'py>(
        &self,
        py: Python<'py>,
        generations: &Bound<'py, PyAny>,
        partial: bool,
    ) -> PyResult<Bound<'py, PyAny>> {
        if !generations.is_truthy()? {
            return Err(py_error(
                py,
                ParseError::OutputParser {
                    message: "empty_generation_result".to_string(),
                    cause: Cause::None,
                },
            ));
        }
        let first = generations.get_item(0)?;
        let text = super::coerce_generation_text(&first)?;
        let text = text_arg(&text, "text")?;
        if partial {
            let parsed = {
                let parser = self.partial_parser.borrow(py);
                with_interpreter(|| parser.inner.parse(&text)).map_err(|e| py_error(py, e))?
            };
            return match parsed {
                Some(value) => self.validate(py, py_value(py, &value)?),
                None => Ok(py.None().into_bound(py)),
            };
        }
        self.parse_text(py, &text)
    }

    /// Stream-parse `chunks`; yield validated values or RFC 6902 diffs.
    #[pyo3(signature = (chunks, *, yield_diffs = false, include_partial = true))]
    fn parse_stream(
        slf: &Bound<'_, Self>,
        chunks: &Bound<'_, PyAny>,
        yield_diffs: bool,
        include_partial: bool,
    ) -> PyJsonOutputStream {
        PyJsonOutputStream {
            parser: slf.clone().unbind(),
            chunks: chunks.clone().unbind(),
            yield_diffs,
            include_partial,
            running: None,
            previous: None,
            finished: false,
        }
    }

    /// Consume all `chunks`; the final validated value.
    fn parse_stream_final<'py>(
        &self,
        py: Python<'py>,
        chunks: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let mut parser = PyRobustStreamingJSONParser::build(py, self.max_depth)?;
        let mut last: Option<Py<PyAny>> = None;
        let mut raw = PyStr::new();
        for chunk in chunks.try_iter()? {
            let chunk = text_arg(&chunk?, "chunk")?;
            raw.push_pystr(&chunk);
            if let Some(parsed) = parser.consume_chunk(py, &chunk, true)? {
                last = Some(parsed);
            }
        }
        let last = match last {
            Some(value) => value,
            None => parser.finalize_with(py, &raw)?,
        };
        self.validate(py, last.into_bound(py))
    }

    fn _validate<'py>(
        &self,
        py: Python<'py>,
        data: Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.validate(py, data)
    }
}

/// The generator `JsonOutputParser.parse_stream` returns: lazy, and done
/// after the first exception it raises, as a generator is.
#[pyclass(name = "_JsonOutputStream", module = "protocore.json_utils")]
pub(super) struct PyJsonOutputStream {
    parser: Py<PyJsonOutputParser>,
    chunks: Py<PyAny>,
    yield_diffs: bool,
    include_partial: bool,
    running: Option<(PyRobustStreamingJSONParser, Py<pyo3::types::PyIterator>)>,
    previous: Option<Py<PyAny>>,
    finished: bool,
}

crate::gc::gc_class!(PyJsonOutputStream {
    traverse: [parser, chunks, previous],
    clear: [previous, running]
});

impl PyJsonOutputStream {
    fn step(&mut self, py: Python<'_>) -> PyResult<Option<Py<PyAny>>> {
        if self.running.is_none() {
            let max_depth = self.parser.borrow(py).max_depth;
            let iterator = self.chunks.bind(py).try_iter()?.unbind();
            self.running = Some((PyRobustStreamingJSONParser::build(py, max_depth)?, iterator));
        }
        loop {
            let Some((robust, iterator)) = self.running.as_mut() else {
                return Ok(None);
            };
            let mut chunks = iterator.bind(py).clone();
            let Some(chunk) = chunks.next() else {
                return Ok(None);
            };
            let chunk = text_arg(&chunk?, "chunk")?;
            let Some(parsed) = robust.consume_chunk(py, &chunk, self.include_partial)? else {
                continue;
            };
            let validated = self.parser.borrow(py).validate(py, parsed.into_bound(py))?;
            let out = match (&self.previous, self.yield_diffs) {
                (Some(previous), true) => super::json_diff_objects(
                    previous.bind(py),
                    &validated,
                    &PyString::new(py, "").into_any(),
                )?
                .into_any()
                .unbind(),
                _ => validated.clone().unbind(),
            };
            self.previous = Some(validated.unbind());
            return Ok(Some(out));
        }
    }
}

#[pymethods]
impl PyJsonOutputStream {
    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __next__(&mut self, py: Python<'_>) -> PyResult<Option<Py<PyAny>>> {
        if self.finished {
            return Ok(None);
        }
        match self.step(py) {
            Ok(Some(value)) => Ok(Some(value)),
            Ok(None) => {
                self.finished = true;
                Ok(None)
            }
            Err(error) => {
                self.finished = true;
                Err(error)
            }
        }
    }
}

pub(super) fn register(namespace: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = namespace.py();
    namespace.add("_Atom", py.get_type::<PyAtom>())?;
    namespace.add("_Frame", py.get_type::<PyFrame>())?;
    namespace.add("PartialJSONParser", py.get_type::<PyPartialJSONParser>())?;
    namespace.add(
        "StreamingJSONParser",
        py.get_type::<PyStreamingJSONParser>(),
    )?;
    namespace.add(
        "_IncrementalPartialView",
        py.get_type::<PyIncrementalPartialView>(),
    )?;
    namespace.add(
        "RobustStreamingJSONParser",
        py.get_type::<PyRobustStreamingJSONParser>(),
    )?;
    namespace.add("JsonOutputParser", py.get_type::<PyJsonOutputParser>())?;
    namespace.add("_UNSET", unset(py))?;
    namespace.add("_AMBIGUOUS", ambiguous(py))?;
    Ok(())
}
