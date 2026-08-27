// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use indexmap::IndexMap;

use std::sync::Mutex;

use pyo3::exceptions::PyKeyError;
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict, PyList, PyModule, PyTuple};
use serde_json::Value;

use protocore::contracts::blob::IBlobStore;
use protocore::contracts::tool_registry::ToolVisibilityPolicy;
use protocore::contracts::llm::{ILLMProvider, LLMRequest};
use protocore::contracts::types::StopReason;
use protocore::tests_support::adapters::{
    BLOB_STREAM_CHUNK_SIZE, InMemoryBlobStore, InMemoryLLMProvider,
};

use crate::compat::{load_value, py_to_value, register_submodule};
use crate::contracts::tool_registry::policy_from_py;
use crate::runtime::tool_registry::{Catalogue, Snapshot, selected, string_sequence, tool_name};
use protocore::runtime::tool_dispatch::slice_end;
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
        let metadata: Option<IndexMap<String, Value>> = match metadata {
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


/// A hook manager that records every call and can be scripted per event.
///
/// A queued result is consumed by the next invocation of that event, so a test
/// scripts one verdict at a time; anything unscripted allows.
#[pyclass(
    frozen,
    subclass,
    name = "InMemoryHookManager",
    module = "protocore.tests_support.adapters"
)]
pub(crate) struct PyInMemoryHookManager {
    specs: Mutex<IndexMap<String, Py<PyAny>>>,
    next_action: Mutex<IndexMap<String, Py<PyAny>>>,
    invocations: Py<PyList>,
}

/// The wire value of a hook event, however the caller spelled it.
fn hook_event_value(event: &Bound<'_, PyAny>) -> PyResult<String> {
    match event.getattr("value").and_then(|v| v.extract::<String>()) {
        Ok(value) => Ok(value),
        Err(_) => event.extract::<String>(),
    }
}

/// The default verdict: allow, with nothing modified.
fn allow_result(py: Python<'_>) -> PyResult<Py<PyAny>> {
    let kwargs = PyDict::new(py);
    kwargs.set_item("action", protocore::contracts::hooks::HOOK_ACTION_ALLOW)?;
    Ok(py
        .import("protocore.contracts.hooks")?
        .getattr("HookResult")?
        .call((), Some(&kwargs))?
        .unbind())
}

#[pymethods]
impl PyInMemoryHookManager {
    #[new]
    fn new(py: Python<'_>) -> PyResult<Self> {
        Ok(Self {
            specs: Mutex::new(IndexMap::new()),
            next_action: Mutex::new(IndexMap::new()),
            invocations: PyList::empty(py).unbind(),
        })
    }

    /// Every invocation so far, as `(event, payload, tenant_id)`.
    #[getter]
    fn invocations(&self, py: Python<'_>) -> Py<PyList> {
        self.invocations.clone_ref(py)
    }

    /// Script the verdict the next invocation of `event` returns.
    fn queue_action(&self, event: Bound<'_, PyAny>, result: Bound<'_, PyAny>) -> PyResult<()> {
        self.next_action
            .lock()
            .expect("scripted hook verdicts")
            .insert(hook_event_value(&event)?, result.unbind());
        Ok(())
    }

    fn invoke(
        &self,
        py: Python<'_>,
        event: Bound<'_, PyAny>,
        payload: Bound<'_, PyAny>,
        tenant_id: String,
    ) -> PyResult<Py<Settled>> {
        let key = hook_event_value(&event)?;
        let record = PyTuple::new(
            py,
            [
                event.clone().unbind(),
                payload.unbind(),
                tenant_id.into_pyobject(py)?.into_any().unbind(),
            ],
        )?;
        self.invocations.bind(py).append(record)?;
        let scripted = self
            .next_action
            .lock()
            .expect("scripted hook verdicts")
            .shift_remove(&key);
        let result = match scripted {
            Some(result) => result,
            None => allow_result(py)?,
        };
        Settled::value(py, result)
    }

    fn register(&self, py: Python<'_>, spec: Bound<'_, PyAny>) -> PyResult<Py<Settled>> {
        let id: String = spec.getattr("id")?.extract()?;
        self.specs
            .lock()
            .expect("registered hook specs")
            .insert(id, spec.unbind());
        Settled::value(py, py.None())
    }

    fn unregister(
        &self,
        py: Python<'_>,
        hook_id: String,
        tenant_id: String,
    ) -> PyResult<Py<Settled>> {
        let mut specs = self.specs.lock().expect("registered hook specs");
        let matches = match specs.get(&hook_id) {
            Some(spec) => spec.bind(py).getattr("tenant_id")?.extract::<String>()? == tenant_id,
            None => false,
        };
        if matches {
            specs.shift_remove(&hook_id);
        }
        drop(specs);
        Settled::value(py, py.None())
    }

    #[pyo3(signature = (tenant_id, *, event=None))]
    fn list(
        &self,
        py: Python<'_>,
        tenant_id: String,
        event: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Py<Settled>> {
        let wanted = match event {
            None => None,
            Some(obj) if obj.is_none() => None,
            Some(obj) => Some(hook_event_value(&obj)?),
        };
        let specs = self.specs.lock().expect("registered hook specs");
        let mut items: Vec<Py<PyAny>> = Vec::new();
        for spec in specs.values() {
            let bound = spec.bind(py);
            if bound.getattr("tenant_id")?.extract::<String>()? != tenant_id {
                continue;
            }
            if let Some(wanted) = wanted.as_ref() {
                if &hook_event_value(&bound.getattr("event")?)? != wanted {
                    continue;
                }
            }
            items.push(spec.clone_ref(py));
        }
        drop(specs);
        Settled::value(py, PyList::new(py, items)?.into_any().unbind())
    }
}

/// The in-memory registry a test wires up.
///
/// Its surface computation is deliberately the plain one: the policy-filtered
/// set in registration order, with no retrieval. A test that wants ranking uses
/// the real catalogue.
#[pyclass(
    frozen,
    subclass,
    name = "InMemoryToolRegistry",
    module = "protocore.tests_support.adapters"
)]
pub(crate) struct PyInMemoryToolRegistry {
    tools: Mutex<Catalogue>,
}

impl PyInMemoryToolRegistry {
    /// A copy of the catalogue, taken under the lock and used without it, so
    /// nothing a tool's own property does can reach back into the lock.
    fn snapshot(&self, py: Python<'_>) -> Snapshot {
        self.tools
            .lock()
            .expect("tool catalogue")
            .iter()
            .map(|(name, tool)| (name.clone(), tool.clone_ref(py)))
            .collect()
    }

    fn visible(&self, py: Python<'_>, policy: &ToolVisibilityPolicy) -> (Snapshot, Vec<usize>) {
        let tools = self.snapshot(py);
        let selection = (0..tools.len())
            .filter(|index| {
                let name = &tools[*index].0;
                if !policy.visible.is_empty() && !policy.visible.contains(name) {
                    return false;
                }
                !policy.blocked.contains(name)
            })
            .collect();
        (tools, selection)
    }
}

#[pymethods]
impl PyInMemoryToolRegistry {
    #[new]
    fn new() -> Self {
        Self {
            tools: Mutex::new(IndexMap::new()),
        }
    }

    fn register(&self, tool: Bound<'_, PyAny>) -> PyResult<()> {
        let name = tool_name(&tool)?;
        self.tools
            .lock()
            .expect("tool catalogue")
            .insert(name, tool.unbind());
        Ok(())
    }

    fn unregister(&self, name: &str) {
        self.tools.lock().expect("tool catalogue").shift_remove(name);
    }

    fn get(&self, py: Python<'_>, name: &str) -> Option<Py<PyAny>> {
        self.tools
            .lock()
            .expect("tool catalogue")
            .get(name)
            .map(|tool| tool.clone_ref(py))
    }

    fn list_all(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let tools = self.snapshot(py);
        let mut selection: Vec<usize> = (0..tools.len()).collect();
        selection.sort_by(|a, b| tools[*a].0.cmp(&tools[*b].0));
        selected(py, &tools, selection)
    }

    fn list_for_tenant(
        &self,
        py: Python<'_>,
        tenant_id: &str,
        policy: Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let _ = tenant_id;
        let policy = policy_from_py(&policy)?;
        let (tools, selection) = self.visible(py, &policy);
        selected(py, &tools, selection)
    }

    fn filter_by_whitelist(&self, py: Python<'_>, names: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let names = string_sequence(Some(&names))?.unwrap_or_default();
        let tools = self.snapshot(py);
        let mut selection: Vec<usize> = names
            .iter()
            .filter_map(|name| tools.iter().position(|(known, _)| known == name))
            .collect();
        selection.sort_by(|a, b| tools[*a].0.cmp(&tools[*b].0));
        selected(py, &tools, selection)
    }

    /// Substring rank over the description; ties break by name.
    #[pyo3(signature = (query, *, top_k, tenant_id="".to_string(), whitelist=None, policy=None))]
    fn search(
        &self,
        py: Python<'_>,
        query: &str,
        top_k: i64,
        tenant_id: String,
        whitelist: Option<Bound<'_, PyAny>>,
        policy: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        let _ = tenant_id;
        let whitelist = string_sequence(whitelist.as_ref())?;
        let policy: Option<ToolVisibilityPolicy> = match policy {
            None => None,
            Some(obj) if obj.is_none() => None,
            Some(obj) => Some(policy_from_py(&obj)?),
        };
        let tools = self.snapshot(py);
        let mut pool: Vec<usize> = (0..tools.len()).collect();
        if let Some(whitelist) = whitelist.as_ref() {
            pool.retain(|index| whitelist.iter().any(|allowed| *allowed == tools[*index].0));
        }
        if let Some(policy) = policy.as_ref() {
            pool.retain(|index| {
                protocore::contracts::tool_registry::policy_admits(Some(policy), &tools[*index].0)
            });
        }
        let normalized = query.to_lowercase();
        let normalized = normalized.trim();
        if normalized.is_empty() {
            pool.sort_by(|a, b| tools[*a].0.cmp(&tools[*b].0));
            pool.truncate(slice_end(pool.len(), top_k));
            return selected(py, &tools, pool);
        }
        let mut scored: Vec<(i64, String, usize)> = Vec::with_capacity(pool.len());
        for index in pool {
            let (name, tool) = &tools[index];
            let description = tool
                .bind(py)
                .getattr("definition")?
                .getattr("description")?
                .extract::<String>()
                .unwrap_or_default();
            let hit = i64::from(description.to_lowercase().contains(normalized));
            scored.push((hit, name.clone(), index));
        }
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        scored.truncate(slice_end(scored.len(), top_k));
        selected(py, &tools, scored.into_iter().map(|s| s.2).collect())
    }

    #[pyo3(signature = (tenant_id, policy, *, query="".to_string(), top_k=None))]
    fn compute_effective_surface(
        &self,
        py: Python<'_>,
        tenant_id: &str,
        policy: Bound<'_, PyAny>,
        query: String,
        top_k: Option<i64>,
    ) -> PyResult<Py<PyAny>> {
        let _ = (tenant_id, query);
        let policy = policy_from_py(&policy)?;
        let (tools, selection) = self.visible(py, &policy);
        let mut definitions: Vec<Py<PyAny>> = Vec::with_capacity(selection.len());
        for index in selection {
            definitions.push(tools[index].1.bind(py).getattr("definition")?.unbind());
        }
        if let Some(top_k) = top_k {
            definitions.truncate(slice_end(definitions.len(), top_k));
        }
        Ok(PyList::new(py, definitions)?.into_any().unbind())
    }
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "adapters",
        "protocore._native.tests_support.adapters",
    )?;
    m.add_class::<PyInMemoryBlobStore>()?;
    m.add_class::<PyInMemoryHookManager>()?;
    m.add_class::<PyInMemoryLLMProvider>()?;
    m.add_class::<PyInMemoryToolRegistry>()?;
    Ok(())
}
