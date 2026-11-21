// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.providers.text_tool_calls` over
//! `protocore::providers::text_tool_calls`.
//!
//! The guard and the DSML grammar are the crate's. A grammar in a guard is
//! either the native `DsmlGrammar` (read in Rust, its calls handed back as
//! `TextToolCall` objects) or any host object with the protocol's shape,
//! asked through its own methods. `ParsedText` is the pin's field-only
//! dataclass, copied by the facade; the guard builds it by its class.

use protocore::providers::text_tool_calls::{
    self as core, BARS, CANON_CLOSE, CANON_OPEN, CallList, DEFAULT_HOLD_LIMIT, DSML_CLOSE,
    DSML_NAME, DSML_OPEN, DsmlGrammar, FULLWIDTH_BAR, ParsedText, TextToolCall,
    TextToolCallGrammar, TextToolCallGuard,
};
use pyo3::exceptions::{PyRecursionError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyString, PyTuple, PyType};

use super::support::{Field, declare_dataclass, frozen_error};
use crate::bind::rc::json_utils::convert::py_value;
use crate::surface::namespace;

const MODULE: &str = "protocore.providers.text_tool_calls";

/// `TextToolCall(name, arguments)`: a frozen dataclass with slots.
#[pyclass(
    module = "protocore.providers.text_tool_calls",
    name = "TextToolCall",
    frozen
)]
pub(crate) struct PyTextToolCall {
    name: Py<PyAny>,
    arguments: Py<PyAny>,
}

crate::gc::gc_class!(PyTextToolCall {
    traverse: [name, arguments]
});

impl PyTextToolCall {
    fn of(py: Python<'_>, call: &TextToolCall) -> PyResult<Py<Self>> {
        let arguments = PyDict::new(py);
        for (key, value) in &call.arguments {
            arguments.set_item(key, py_value(py, value)?)?;
        }
        Py::new(
            py,
            Self {
                name: PyString::new(py, &call.name).into_any().unbind(),
                arguments: arguments.into_any().unbind(),
            },
        )
    }

    fn fields<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(py, [self.name.bind(py), self.arguments.bind(py)])
    }
}

#[pymethods]
impl PyTextToolCall {
    #[new]
    fn new(name: Py<PyAny>, arguments: Py<PyAny>) -> Self {
        Self { name, arguments }
    }

    #[getter]
    fn name(&self, py: Python<'_>) -> Py<PyAny> {
        self.name.clone_ref(py)
    }

    #[getter]
    fn arguments(&self, py: Python<'_>) -> Py<PyAny> {
        self.arguments.clone_ref(py)
    }

    /// `json.dumps(self.arguments, ensure_ascii=False)`.
    #[getter]
    fn arguments_json<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let kwargs = PyDict::new(py);
        kwargs.set_item("ensure_ascii", false)?;
        py.import("json")?
            .call_method("dumps", (self.arguments.bind(py),), Some(&kwargs))
    }

    fn __setattr__(&self, py: Python<'_>, name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(frozen_error(py, name))
    }

    fn __delattr__(&self, py: Python<'_>, name: &str) -> PyResult<()> {
        Err(frozen_error(py, name))
    }

    fn __richcmp__(
        slf: &Bound<'_, Self>,
        other: &Bound<'_, PyAny>,
        op: pyo3::basic::CompareOp,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        if !other.get_type().is(slf.get_type()) {
            return Ok(py.NotImplemented());
        }
        let other = other.cast::<Self>()?;
        let mine = slf.get().fields(py)?;
        let theirs = other.get().fields(py)?;
        match op {
            pyo3::basic::CompareOp::Eq => Ok(mine
                .eq(theirs)?
                .into_pyobject(py)?
                .to_owned()
                .into_any()
                .unbind()),
            pyo3::basic::CompareOp::Ne => Ok(mine
                .ne(theirs)?
                .into_pyobject(py)?
                .to_owned()
                .into_any()
                .unbind()),
            _ => Ok(py.NotImplemented()),
        }
    }

    fn __hash__(&self, py: Python<'_>) -> PyResult<isize> {
        self.fields(py)?.hash()
    }

    fn __repr__(slf: &Bound<'_, Self>) -> PyResult<String> {
        let py = slf.py();
        let me = slf.get();
        Ok(format!(
            "{}(name={}, arguments={})",
            slf.get_type().qualname()?,
            me.name.bind(py).repr()?,
            me.arguments.bind(py).repr()?
        ))
    }

    fn __reduce__<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyTuple>> {
        let py = slf.py();
        PyTuple::new(
            py,
            [slf.get_type().into_any(), slf.get().fields(py)?.into_any()],
        )
    }
}

/// The calls a grammar recovered, as Python objects: the tuple of the
/// native grammar, or whatever a host's `parse` put in `calls`.
struct PyCalls {
    calls: Option<Py<PyAny>>,
    truthy: bool,
}

impl CallList for PyCalls {
    fn empty() -> Self {
        Self {
            calls: None,
            truthy: false,
        }
    }

    fn has_calls(&self) -> bool {
        self.truthy
    }
}

/// A grammar of a guard.
enum Grammar {
    Native(Py<PyAny>),
    Host(Py<PyAny>),
}

impl Grammar {
    fn of(object: &Bound<'_, PyAny>) -> Self {
        if object
            .get_type()
            .is(object.py().get_type::<PyDsmlGrammar>())
        {
            Grammar::Native(object.clone().unbind())
        } else {
            Grammar::Host(object.clone().unbind())
        }
    }

    fn object(&self) -> &Py<PyAny> {
        match self {
            Grammar::Native(object) | Grammar::Host(object) => object,
        }
    }
}

fn recursion(error: core::DsmlError) -> PyErr {
    PyRecursionError::new_err(error.0)
}

impl TextToolCallGrammar for Grammar {
    type Calls = PyCalls;
    type Error = PyErr;

    fn markers(&self) -> PyResult<Vec<String>> {
        match self {
            Grammar::Native(_) => Ok(DsmlGrammar::marker_list()),
            Grammar::Host(object) => crate::rt::gil::py_enter(|py| {
                object
                    .bind(py)
                    .getattr("markers")?
                    .try_iter()?
                    .map(|marker| marker?.extract::<String>())
                    .collect()
            }),
        }
    }

    fn is_call_block(&self, held: &str) -> PyResult<bool> {
        match self {
            Grammar::Native(_) => Ok(DsmlGrammar::is_block(held)),
            Grammar::Host(object) => crate::rt::gil::py_enter(|py| {
                object
                    .bind(py)
                    .call_method1("is_call_block", (held,))?
                    .is_truthy()
            }),
        }
    }

    fn parse(&self, held: &str) -> PyResult<Option<ParsedText<PyCalls>>> {
        crate::rt::gil::py_enter(|py| match self {
            Grammar::Native(_) => {
                let Some(parsed) = DsmlGrammar::parse_held(held)
                    .map_err(|error| recursion(core::DsmlError(error.to_string())))?
                else {
                    return Ok(None);
                };
                let calls = parsed
                    .calls
                    .iter()
                    .map(|call| PyTextToolCall::of(py, call))
                    .collect::<PyResult<Vec<_>>>()?;
                let truthy = !calls.is_empty();
                Ok(Some(ParsedText {
                    prose: parsed.prose,
                    calls: PyCalls {
                        calls: Some(PyTuple::new(py, calls)?.into_any().unbind()),
                        truthy,
                    },
                }))
            }
            Grammar::Host(object) => {
                let parsed = object.bind(py).call_method1("parse", (held,))?;
                if parsed.is_none() {
                    return Ok(None);
                }
                let calls = parsed.getattr("calls")?;
                let truthy = calls.is_truthy()?;
                let prose = parsed.getattr("prose")?.extract::<String>()?;
                Ok(Some(ParsedText {
                    prose,
                    calls: PyCalls {
                        calls: Some(calls.unbind()),
                        truthy,
                    },
                }))
            }
        })
    }
}

/// `ParsedText(prose=..., calls=...)` of the facade.
fn parsed_text(py: Python<'_>, parsed: ParsedText<PyCalls>) -> PyResult<Py<PyAny>> {
    let class = py.import(MODULE)?.getattr("ParsedText")?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("prose", parsed.prose)?;
    match parsed.calls.calls {
        Some(calls) if parsed.calls.truthy => kwargs.set_item("calls", calls)?,
        _ => kwargs.set_item("calls", PyTuple::empty(py))?,
    }
    Ok(class.call((), Some(&kwargs))?.unbind())
}

/// `TextToolCallGuard(grammars, *, hold_limit=DEFAULT_HOLD_LIMIT)`.
#[pyclass(
    module = "protocore.providers.text_tool_calls",
    name = "TextToolCallGuard"
)]
pub(crate) struct PyTextToolCallGuard {
    guard: TextToolCallGuard<Grammar>,
}

/// The grammar objects the guard was given.
#[pymethods]
impl PyTextToolCallGuard {
    fn __traverse__(&self, visit: pyo3::PyVisit<'_>) -> Result<(), pyo3::PyTraverseError> {
        crate::gc::guarded(|| {
            self.guard
                .grammars()
                .iter()
                .try_for_each(|grammar| match grammar {
                    Grammar::Native(object) | Grammar::Host(object) => visit.call(object),
                })
        })
    }
}

#[pymethods]
impl PyTextToolCallGuard {
    #[new]
    #[pyo3(signature = (grammars, *, hold_limit = DEFAULT_HOLD_LIMIT as i64))]
    fn new(grammars: &Bound<'_, PyAny>, hold_limit: i64) -> PyResult<Self> {
        if hold_limit < 1 {
            return Err(PyValueError::new_err("hold_limit must be positive"));
        }
        let grammars = grammars
            .try_iter()?
            .map(|grammar| grammar.map(|g| Grammar::of(&g)))
            .collect::<PyResult<Vec<_>>>()?;
        let guard = TextToolCallGuard::new(grammars, hold_limit)
            .map_err(|error| PyValueError::new_err(error.to_string()))??;
        Ok(Self { guard })
    }

    #[getter]
    fn holding(&self) -> bool {
        self.guard.holding()
    }

    #[getter]
    fn _grammars<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(
            py,
            self.guard
                .grammars()
                .iter()
                .map(|g| g.object().clone_ref(py)),
        )
    }

    #[getter]
    fn _hold_limit(&self) -> usize {
        self.guard.hold_limit()
    }

    fn feed(&mut self, text: &str) -> PyResult<String> {
        self.guard.feed(text)
    }

    fn finish(&mut self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let parsed = self.guard.finish()?;
        parsed_text(py, parsed)
    }
}

/// `DsmlGrammar`.
#[pyclass(
    module = "protocore.providers.text_tool_calls",
    name = "DsmlGrammar",
    subclass
)]
pub(crate) struct PyDsmlGrammar;

#[pymethods]
impl PyDsmlGrammar {
    #[new]
    fn new() -> Self {
        Self
    }

    /// Interned, as the pin's class constant is.
    #[classattr]
    fn name(py: Python<'_>) -> Py<pyo3::types::PyString> {
        pyo3::types::PyString::intern(py, DSML_NAME).unbind()
    }

    #[classattr]
    fn markers(py: Python<'_>) -> PyResult<Py<PyTuple>> {
        Ok(PyTuple::new(py, DsmlGrammar::marker_list())?.unbind())
    }

    fn is_call_block(&self, held: &str) -> bool {
        DsmlGrammar::is_block(held)
    }

    fn parse(&self, py: Python<'_>, held: &str) -> PyResult<Py<PyAny>> {
        match Grammar::Native(py.None()).parse(held)? {
            Some(parsed) => parsed_text(py, parsed),
            None => Ok(py.None()),
        }
    }
}

#[pyfunction]
fn _canonical(text: &str) -> String {
    core::canonical(text)
}

#[pyfunction]
fn _looks_like_json(value: &str) -> bool {
    core::looks_like_json(value)
}

#[pyfunction]
fn _dsml_arguments<'py>(py: Python<'py>, body: &str) -> PyResult<Bound<'py, PyDict>> {
    let arguments =
        core::dsml_arguments(body).map_err(|error| PyRecursionError::new_err(error.to_string()))?;
    let out = PyDict::new(py);
    for (key, value) in &arguments {
        out.set_item(key, py_value(py, value)?)?;
    }
    Ok(out)
}

fn compile<'py>(py: Python<'py>, pattern: &str) -> PyResult<Bound<'py, PyAny>> {
    let re = py.import("re")?;
    re.call_method1("compile", (pattern, re.getattr("DOTALL")?))
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let call = py.get_type::<PyTextToolCall>();
    declare_dataclass(
        &call,
        vec![
            Field {
                name: "name",
                annotation: "str",
                default: None,
            },
            Field {
                name: "arguments",
                annotation: "dict[str, Any]",
                default: None,
            },
        ],
        true,
    )?;
    call.setattr("__slots__", ("name", "arguments"))?;
    let publish = |name: &str, value: Bound<'_, PyAny>| namespace::publish(m, MODULE, name, value);
    publish(
        "DEFAULT_HOLD_LIMIT",
        DEFAULT_HOLD_LIMIT.into_pyobject(py)?.into_any(),
    )?;
    publish("TextToolCall", call.into_any())?;
    publish(
        "TextToolCallGuard",
        py.get_type::<PyTextToolCallGuard>().into_any(),
    )?;
    publish(
        "_FULLWIDTH_BAR",
        FULLWIDTH_BAR.into_pyobject(py)?.into_any(),
    )?;
    publish("_BARS", PyTuple::new(py, BARS)?.into_any())?;
    publish("_DSML_OPEN", PyTuple::new(py, DSML_OPEN)?.into_any())?;
    publish("_DSML_CLOSE", PyTuple::new(py, DSML_CLOSE)?.into_any())?;
    publish("_CANON_OPEN", CANON_OPEN.into_pyobject(py)?.into_any())?;
    publish("_CANON_CLOSE", CANON_CLOSE.into_pyobject(py)?.into_any())?;
    publish("_BLOCK", compile(py, core::BLOCK_PATTERN)?)?;
    publish("_INVOKE", compile(py, core::INVOKE_PATTERN)?)?;
    publish("_PARAMETER", compile(py, core::PARAMETER_PATTERN)?)?;
    publish("_canonical", wrap_pyfunction!(_canonical, m)?.into_any())?;
    publish(
        "_dsml_arguments",
        wrap_pyfunction!(_dsml_arguments, m)?.into_any(),
    )?;
    publish(
        "_looks_like_json",
        wrap_pyfunction!(_looks_like_json, m)?.into_any(),
    )?;
    let grammar: Bound<'_, PyType> = py.get_type::<PyDsmlGrammar>();
    publish("DSML", grammar.call0()?)?;
    publish("DsmlGrammar", grammar.into_any())?;
    Ok(())
}
