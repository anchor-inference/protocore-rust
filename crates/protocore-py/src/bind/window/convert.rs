// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Reading the Python objects the window's functions are handed.
//!
//! A message is the types area's Python object: it is read through its own
//! `model_dump_json` into the crate's `Message`, so any object that dumps as
//! the reference's model does is read the same way. The crate's answer then
//! refers back to the objects by position.

use std::cell::RefCell;
use std::sync::Arc;

use protocore::contracts::types::Message;
use protocore::ports::PortError;
use protocore::ports::engine_view::HistorySnapshot;
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyString};
use serde_json::{Map, Value};

use crate::types::pydantic::json_to_py;

/// The crate's `Message` for a Python message.
pub(super) fn message_of(obj: &Bound<'_, PyAny>) -> PyResult<Arc<Message>> {
    let dumped = obj.call_method0("model_dump_json")?;
    let text = dumped.cast::<PyString>()?.to_str()?;
    serde_json::from_str::<Message>(text)
        .map(Arc::new)
        .map_err(|error| PyValueError::new_err(format!("not a message: {error}")))
}

/// The Python messages of a sequence and the history they make.
pub(super) fn history_of<'py>(
    seq: &Bound<'py, PyAny>,
) -> PyResult<(Vec<Bound<'py, PyAny>>, HistorySnapshot)> {
    let mut objects = Vec::new();
    let mut history = HistorySnapshot::new();
    for item in seq.try_iter()? {
        let item = item?;
        history.push(message_of(&item)?);
        objects.push(item);
    }
    Ok((objects, history))
}

/// A JSON object as a Python `dict`.
pub(super) fn dict_of<'py>(
    py: Python<'py>,
    map: &Map<String, Value>,
) -> PyResult<Bound<'py, PyDict>> {
    Ok(json_to_py(py, &Value::Object(map.clone()))?
        .into_bound(py)
        .cast_into::<PyDict>()?)
}

/// A prompt renderer over a Python object, for the crate's `Render`: the
/// object's own exception is kept and raised again once the crate returns.
/// A Python renderer as a Rust call.
type RenderCall<'py> = Box<dyn Fn(&str, &Map<String, Value>) -> PyResult<String> + 'py>;

pub(super) struct PyRender<'py> {
    call: RenderCall<'py>,
    error: RefCell<Option<PyErr>>,
}

impl<'py> PyRender<'py> {
    pub(super) fn new(call: impl Fn(&str, &Map<String, Value>) -> PyResult<String> + 'py) -> Self {
        Self {
            call: Box::new(call),
            error: RefCell::new(None),
        }
    }

    /// `prompts.render(name, context)` of an `IPromptTemplateProvider`.
    pub(super) fn provider(prompts: Bound<'py, PyAny>) -> Self {
        Self::new(move |name, context| {
            let py = prompts.py();
            let context = dict_of(py, context)?;
            prompts.call_method1("render", (name, context))?.extract()
        })
    }

    /// `render(name, **context)` of a callable (`QueryEngine.prompt_text`).
    pub(super) fn keywords(render: Bound<'py, PyAny>) -> Self {
        Self::new(move |name, context| {
            let py = render.py();
            let context = dict_of(py, context)?;
            render.call((name,), Some(&context))?.extract()
        })
    }

    /// The crate-side call.
    pub(super) fn render(
        &self,
        name: &str,
        context: &Map<String, Value>,
    ) -> Result<String, PortError> {
        match (self.call)(name, context) {
            Ok(text) => Ok(text),
            Err(error) => {
                *self.error.borrow_mut() = Some(error);
                Err(PortError::exception(["Exception"], "the renderer raised"))
            }
        }
    }

    /// The crate's result with the renderer's own exception put back.
    pub(super) fn finish<T>(&self, result: Result<T, PortError>) -> PyResult<T> {
        match result {
            Ok(value) => Ok(value),
            Err(error) => Err(self
                .error
                .borrow_mut()
                .take()
                .unwrap_or_else(|| PyValueError::new_err(error.to_string()))),
        }
    }
}

/// `str(obj)`.
pub(super) fn py_str(obj: &Bound<'_, PyAny>) -> PyResult<String> {
    Ok(obj.str()?.to_str()?.to_string())
}

/// The crate's view of a dispatch outcome: the fields the window's
/// functions decide on. `metadata` carries only the untrusted mark (`is
/// True`), the one key the crate reads; the rest stays on the Python object.
pub(super) fn outcome_of(
    obj: &Bound<'_, PyAny>,
) -> PyResult<protocore::runtime::tool_dispatch::DispatchOutcome> {
    use protocore::contracts::tools::TOOL_OUTPUT_UNTRUSTED_METADATA_KEY;
    use protocore::contracts::types::ToolCall;
    let call = obj.getattr("tool_call")?;
    let mut tool_call = ToolCall::new(call.getattr("name")?.extract::<String>()?, Map::new());
    tool_call.id = call.getattr("id")?.extract()?;
    let mut outcome = protocore::runtime::tool_dispatch::DispatchOutcome::new(
        tool_call,
        obj.getattr("success")?.is_truthy()?,
        obj.getattr("content")?.extract::<String>()?,
        obj.getattr("is_error")?.is_truthy()?,
    );
    outcome.approval_required = obj.getattr("approval_required")?.is_truthy()?;
    outcome.ask_user_required = obj.getattr("ask_user_required")?.is_truthy()?;
    outcome.external_call_required = obj.getattr("external_call_required")?.is_truthy()?;
    outcome.canonical_content = obj.getattr("canonical_content")?.extract()?;
    outcome.canonical_ref = obj.getattr("canonical_ref")?.extract()?;
    let metadata = obj.getattr("metadata")?;
    if metadata.is_truthy()? {
        let mark = metadata.call_method1("get", (TOOL_OUTPUT_UNTRUSTED_METADATA_KEY,))?;
        let mut map = Map::new();
        if mark.is(pyo3::types::PyBool::new(obj.py(), true)) {
            map.insert(TOOL_OUTPUT_UNTRUSTED_METADATA_KEY.into(), Value::Bool(true));
        }
        outcome.metadata = Some(map);
    }
    Ok(outcome)
}

/// `dataclasses.replace(obj, **changes)`.
pub(super) fn replace<'py>(
    obj: &Bound<'py, PyAny>,
    changes: &Bound<'py, PyDict>,
) -> PyResult<Bound<'py, PyAny>> {
    obj.py()
        .import("dataclasses")?
        .getattr("replace")?
        .call((obj,), Some(changes))
}

/// A Python awaitable a native coroutine body is waiting on: the iterator
/// its `__await__` gave, resumed with what the task hands the body.
pub(super) struct Awaiting(Py<PyAny>);

impl crate::gc::Trace for Awaiting {
    fn trace(&self, visit: &pyo3::PyVisit<'_>) -> Result<(), pyo3::PyTraverseError> {
        crate::gc::Trace::trace(&self.0, visit)
    }
}

/// What resuming an [`Awaiting`] did.
pub(super) enum Resumed {
    /// It suspended: hand this to the task.
    Yield(Py<PyAny>),
    /// It finished with this value.
    Done(Py<PyAny>),
}

impl Awaiting {
    /// Start awaiting `awaitable` and run it to its first suspension.
    pub(super) fn start(awaitable: &Bound<'_, PyAny>) -> PyResult<(Self, Resumed)> {
        let py = awaitable.py();
        let this = Self(awaitable.call_method0("__await__")?.unbind());
        let first = this.resume(
            py,
            crate::bind::leaves::coro::Input::Send(py.None().into_bound(py)),
        )?;
        Ok((this, first))
    }

    /// Resume it with the task's value or exception.
    pub(super) fn resume(
        &self,
        py: Python<'_>,
        input: crate::bind::leaves::coro::Input<'_>,
    ) -> PyResult<Resumed> {
        use crate::bind::leaves::coro::Input;
        let it = self.0.bind(py);
        let step = match input {
            Input::Send(value) => it.call_method1("send", (value,)),
            Input::Throw(error) => it.call_method1("throw", (error.value(py),)),
        };
        match step {
            Ok(value) => Ok(Resumed::Yield(value.unbind())),
            Err(error) if error.is_instance_of::<pyo3::exceptions::PyStopIteration>(py) => {
                Ok(Resumed::Done(error.value(py).getattr("value")?.unbind()))
            }
            Err(error) => Err(error),
        }
    }

    /// Close it (the coroutine waiting on it was closed).
    pub(super) fn close(&self, py: Python<'_>) -> PyResult<()> {
        let it = self.0.bind(py);
        if it.hasattr("close")? {
            it.call_method0("close")?;
        }
        Ok(())
    }
}
