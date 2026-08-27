// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::collections::HashMap;

use pyo3::exceptions::PyKeyError;
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyList, PyModule, PyTuple};
use serde_json::Value;

use protocore::contracts::blob::IBlobStore;
use protocore::contracts::llm::{ILLMProvider, LLMRequest};
use protocore::contracts::types::StopReason;
use protocore::tests_support::adapters::{
    BLOB_STREAM_CHUNK_SIZE, InMemoryBlobStore, InMemoryLLMProvider,
};

use crate::compat::{load_value, py_to_value, register_submodule};
use crate::contracts::llm::{request_from_py, request_to_py, response_to_py, stream_event_to_py};
use crate::contracts::types::wrap_blob_metadata;
use crate::coroutine::{Settled, SettledStream};

fn stop_reason_from_py(obj: Option<Bound<'_, PyAny>>) -> PyResult<StopReason> {
    let Some(obj) = obj else {
        return Ok(StopReason::EndTurn);
    };
    if obj.is_none() {
        return Ok(StopReason::EndTurn);
    }
    let text: String = match obj.getattr("value").and_then(|v| v.extract::<String>()) {
        Ok(text) => text,
        Err(_) => obj.extract()?,
    };
    load_value(Value::String(text))
        .map_err(|e| crate::compat::pydantic_validation_error(obj.py(), "StopReason", &e))
}

/// A blob store that keeps everything in a map, for tests.
#[pyclass(
    frozen,
    subclass,
    name = "InMemoryBlobStore",
    module = "protocore.tests_support.adapters"
)]
pub(crate) struct PyInMemoryBlobStore {
    inner: InMemoryBlobStore,
}

/// Run a future that is known not to suspend.
///
/// The in-memory adapters answer without any I/O, so their futures are ready on
/// the first poll and there is nothing for an executor to schedule.
fn settled<F: Future>(future: F) -> F::Output {
    use std::task::{Context, Poll, Waker};
    let mut future = Box::pin(future);
    let waker = Waker::noop().clone();
    let mut context = Context::from_waker(&waker);
    match future.as_mut().poll(&mut context) {
        Poll::Ready(value) => value,
        Poll::Pending => unreachable!("an in-memory adapter never suspends"),
    }
}

#[pymethods]
impl PyInMemoryBlobStore {
    #[new]
    fn new() -> Self {
        Self {
            inner: InMemoryBlobStore::new(),
        }
    }

    #[pyo3(signature = (tenant_id, content, *, content_type="application/octet-stream".to_string(), metadata=None))]
    fn put(
        &self,
        py: Python<'_>,
        tenant_id: String,
        content: Vec<u8>,
        content_type: String,
        metadata: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Py<Settled>> {
        let metadata: Option<HashMap<String, Value>> = match metadata {
            None => None,
            Some(obj) if obj.is_none() => None,
            Some(obj) => match py_to_value(&obj)? {
                Value::Object(map) => Some(map.into_iter().collect()),
                _ => None,
            },
        };
        let stored = settled(self.inner.put(&tenant_id, content, &content_type, metadata))
            .map_err(|e| PyErr::new::<pyo3::exceptions::PyRuntimeError, _>(e.to_string()))?;
        Settled::value(py, wrap_blob_metadata(py, stored)?)
    }

    fn get(&self, py: Python<'_>, tenant_id: String, r#ref: String) -> PyResult<Py<Settled>> {
        match settled(self.inner.get(&tenant_id, &r#ref)) {
            Ok(content) => Settled::value(py, PyBytes::new(py, &content).into_any().unbind()),
            Err(err) => Settled::error(py, blob_not_found(py, &err.0)),
        }
    }

    fn get_stream(
        &self,
        py: Python<'_>,
        tenant_id: String,
        r#ref: String,
    ) -> PyResult<Py<SettledStream>> {
        match self.inner.get_chunks(&tenant_id, &r#ref) {
            Ok(chunks) => SettledStream::new(
                py,
                chunks
                    .into_iter()
                    .map(|chunk| PyBytes::new(py, &chunk).into_any().unbind())
                    .collect(),
            ),
            Err(err) => Err(blob_not_found(py, &err.0)),
        }
    }

    fn head(&self, py: Python<'_>, tenant_id: String, r#ref: String) -> PyResult<Py<Settled>> {
        match settled(self.inner.head(&tenant_id, &r#ref)) {
            Ok(md) => Settled::value(py, wrap_blob_metadata(py, md)?),
            Err(err) => Settled::error(py, blob_not_found(py, &err.0)),
        }
    }

    fn exists(&self, py: Python<'_>, tenant_id: String, r#ref: String) -> PyResult<Py<Settled>> {
        let found = settled(self.inner.exists(&tenant_id, &r#ref)).unwrap_or(false);
        Settled::value(py, found.into_pyobject(py)?.to_owned().into_any().unbind())
    }

    fn delete(&self, py: Python<'_>, tenant_id: String, r#ref: String) -> PyResult<Py<Settled>> {
        let removed = settled(self.inner.delete(&tenant_id, &r#ref)).unwrap_or(false);
        Settled::value(py, removed.into_pyobject(py)?.to_owned().into_any().unbind())
    }

    #[pyo3(signature = (tenant_id, prefix, *, limit=1000))]
    fn list_prefix(
        &self,
        py: Python<'_>,
        tenant_id: String,
        prefix: String,
        limit: i64,
    ) -> PyResult<Py<Settled>> {
        let found = settled(self.inner.list_prefix(&tenant_id, &prefix, limit)).unwrap_or_default();
        let items: Vec<Py<PyAny>> = found
            .into_iter()
            .map(|md| wrap_blob_metadata(py, md))
            .collect::<PyResult<_>>()?;
        Settled::value(
            py,
            PyList::new(py, items)?.into_any().unbind(),
        )
    }

    /// The chunk size a streamed read yields.
    #[classattr]
    fn chunk_size() -> usize {
        BLOB_STREAM_CHUNK_SIZE
    }
}

fn blob_not_found(py: Python<'_>, r#ref: &str) -> PyErr {
    let built = || -> PyResult<PyErr> {
        let cls = py
            .import("protocore.contracts.blob")?
            .getattr("BlobNotFoundError")?;
        Ok(PyErr::from_value(cls.call1((r#ref,))?))
    };
    built().unwrap_or_else(|_| PyKeyError::new_err(r#ref.to_string()))
}

/// Scripted provider responses, for tests.
#[pyclass(
    frozen,
    subclass,
    name = "InMemoryLLMProvider",
    module = "protocore.tests_support.adapters"
)]
pub(crate) struct PyInMemoryLLMProvider {
    inner: InMemoryLLMProvider,
}

#[pymethods]
impl PyInMemoryLLMProvider {
    #[new]
    fn new() -> Self {
        Self {
            inner: InMemoryLLMProvider::new(),
        }
    }

    /// A read-only view of every request received, for assertions.
    #[getter]
    fn calls(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let recorded: Vec<Py<PyAny>> = self
            .inner
            .calls()
            .into_iter()
            .map(|request| request_to_py(py, request))
            .collect::<PyResult<_>>()?;
        Ok(PyTuple::new(py, recorded)?.into_any().unbind())
    }

    /// Enqueue a scripted response.
    #[pyo3(signature = (*, text="".to_string(), stop_reason=None, input_tokens=0, output_tokens=0))]
    fn queue_response(
        &self,
        text: String,
        stop_reason: Option<Bound<'_, PyAny>>,
        input_tokens: i64,
        output_tokens: i64,
    ) -> PyResult<()> {
        let stop_reason = stop_reason_from_py(stop_reason)?;
        self.inner
            .queue_response(&text, stop_reason, input_tokens, output_tokens);
        Ok(())
    }

    /// Enqueue a scripted tool-use stream.
    #[pyo3(signature = (*, tool_call_id, tool_name, tool_input=None, text_prefix="".to_string(), usage_input_tokens=0))]
    fn queue_tool_call_response(
        &self,
        tool_call_id: String,
        tool_name: String,
        tool_input: Option<Bound<'_, PyAny>>,
        text_prefix: String,
        usage_input_tokens: i64,
    ) -> PyResult<()> {
        let tool_input = match tool_input {
            None => None,
            Some(obj) if obj.is_none() => None,
            Some(obj) => Some(py_to_value(&obj)?),
        };
        self.inner.queue_tool_call_response(
            &tool_call_id,
            &tool_name,
            tool_input,
            &text_prefix,
            usage_input_tokens,
        );
        Ok(())
    }

    /// Configure a default tool-use stream returned without end.
    #[pyo3(signature = (*, tool_name, tool_input=None, tool_call_id_prefix="toolu_loop".to_string()))]
    fn set_default_tool_call(
        &self,
        tool_name: String,
        tool_input: Option<Bound<'_, PyAny>>,
        tool_call_id_prefix: String,
    ) -> PyResult<()> {
        let tool_input = match tool_input {
            None => None,
            Some(obj) if obj.is_none() => None,
            Some(obj) => Some(py_to_value(&obj)?),
        };
        self.inner
            .set_default_tool_call(&tool_name, tool_input, &tool_call_id_prefix);
        Ok(())
    }

    fn stream_with_tools(
        &self,
        py: Python<'_>,
        request: Bound<'_, PyAny>,
    ) -> PyResult<Py<SettledStream>> {
        let request: LLMRequest = request_from_py(&request)?;
        let events = self.inner.stream_with_tools(request);
        SettledStream::new(
            py,
            events
                .into_iter()
                .map(|event| stream_event_to_py(py, event))
                .collect::<PyResult<_>>()?,
        )
    }

    #[pyo3(signature = (request, response_schema=None))]
    fn complete_structured(
        &self,
        py: Python<'_>,
        request: Bound<'_, PyAny>,
        response_schema: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Py<Settled>> {
        let _ = response_schema;
        let request: LLMRequest = request_from_py(&request)?;
        let response = settled(self.inner.complete_structured(request, Value::Null))
            .map_err(|e| PyErr::new::<pyo3::exceptions::PyRuntimeError, _>(e.to_string()))?;
        Settled::value(py, response_to_py(py, response)?)
    }

    fn complete_text(&self, py: Python<'_>, request: Bound<'_, PyAny>) -> PyResult<Py<Settled>> {
        let request: LLMRequest = request_from_py(&request)?;
        let response = settled(self.inner.complete_text(request))
            .map_err(|e| PyErr::new::<pyo3::exceptions::PyRuntimeError, _>(e.to_string()))?;
        Settled::value(py, response_to_py(py, response)?)
    }

    #[pyo3(signature = (text, model=None))]
    fn count_tokens(&self, text: &str, model: Option<&str>) -> i64 {
        self.inner.count_tokens(text, model)
    }
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "adapters",
        "protocore._native.tests_support.adapters",
    )?;
    m.add_class::<PyInMemoryBlobStore>()?;
    m.add_class::<PyInMemoryLLMProvider>()?;
    Ok(())
}
