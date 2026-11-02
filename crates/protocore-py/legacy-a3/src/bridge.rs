// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Reaching a host's collaborators from the native runtime.
//!
//! A host hands over a blob store and a provider as Python objects. The native
//! runtime talks to them through the same traits it uses for its own
//! collaborators, so nothing above this file knows which side an object came
//! from. Each call goes out through [`crate::coroutine::await_py`], which keeps
//! the host's event loop in charge of the suspension.
//!
//! A Python call that raises loses its type on the way through the trait, so
//! the original error is parked here and the entry point that returns to Python
//! re-raises it unchanged.

use indexmap::IndexMap;
use std::sync::{Arc, Mutex};

use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict};
use serde_json::Value;

use protocore::contracts::blob::{BlobNotFoundError, BlobStoreError, IBlobStore};
use protocore::contracts::llm::{ILLMProvider, LLMError, LLMRequest, LLMResponse};
use protocore::contracts::types::BlobMetadata;

use crate::compat::{json_to_py, load_value, py_to_value};
use crate::contracts::llm::{request_to_py, response_from_py};
use crate::coroutine::{Shared, await_py};

/// The error a host's object raised, kept so it can be re-raised unchanged.
#[derive(Clone, Default)]
pub(crate) struct RaisedError(Arc<Mutex<Option<PyErr>>>);

impl RaisedError {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    fn park(&self, err: PyErr) -> String {
        let described = Python::attach(|py| err.value(py).to_string());
        *self.0.lock().expect("parked error") = Some(err);
        described
    }

    /// Re-raise the parked error, or the given fallback when there is none.
    pub(crate) fn take_or(&self, fallback: PyErr) -> PyErr {
        self.0
            .lock()
            .expect("parked error")
            .take()
            .unwrap_or(fallback)
    }
}

fn metadata_to_py<'py>(
    py: Python<'py>,
    metadata: Option<IndexMap<String, Value>>,
) -> PyResult<Bound<'py, PyAny>> {
    match metadata {
        None => Ok(py.None().into_bound(py)),
        Some(map) => {
            let value = Value::Object(map.into_iter().collect());
            Ok(json_to_py(py, &value)?.into_bound(py))
        }
    }
}

/// A blob store a host owns, reached through the contract the runtime uses.
pub(crate) struct PyBlobStore {
    object: Py<PyAny>,
    shared: Shared,
    raised: RaisedError,
}

impl PyBlobStore {
    pub(crate) fn new(object: Py<PyAny>, shared: Shared, raised: RaisedError) -> Self {
        Self {
            object,
            shared,
            raised,
        }
    }

    /// Start a call on the host object and hand back what it returned.
    fn begin(
        &self,
        name: &str,
        build: impl FnOnce(Python<'_>, &Bound<'_, PyDict>) -> PyResult<()>,
    ) -> PyResult<Py<PyAny>> {
        Python::attach(|py| {
            let kwargs = PyDict::new(py);
            build(py, &kwargs)?;
            Ok(self
                .object
                .bind(py)
                .call_method(name, (), Some(&kwargs))?
                .unbind())
        })
    }

    async fn call(
        &self,
        name: &str,
        build: impl FnOnce(Python<'_>, &Bound<'_, PyDict>) -> PyResult<()>,
    ) -> Result<Py<PyAny>, String> {
        let awaitable = self.begin(name, build).map_err(|e| self.raised.park(e))?;
        await_py(&self.shared, awaitable)
            .await
            .map_err(|e| self.raised.park(e))
    }
}

#[async_trait::async_trait]
impl IBlobStore for PyBlobStore {
    async fn put(
        &self,
        tenant_id: &str,
        content: Vec<u8>,
        content_type: &str,
        metadata: Option<IndexMap<String, Value>>,
    ) -> Result<BlobMetadata, BlobStoreError> {
        let tenant_id = tenant_id.to_string();
        let content_type = content_type.to_string();
        let stored = self
            .call("put", move |py, kwargs| {
                kwargs.set_item("tenant_id", tenant_id)?;
                kwargs.set_item("content", PyBytes::new(py, &content))?;
                kwargs.set_item("content_type", content_type)?;
                kwargs.set_item("metadata", metadata_to_py(py, metadata)?)?;
                Ok(())
            })
            .await
            .map_err(BlobStoreError::Message)?;
        Python::attach(|py| {
            let value =
                py_to_value(stored.bind(py)).map_err(|e| BlobStoreError::Message(e.to_string()))?;
            load_value(value).map_err(BlobStoreError::Message)
        })
    }

    async fn get(&self, tenant_id: &str, r#ref: &str) -> Result<Vec<u8>, BlobNotFoundError> {
        let tenant_id = tenant_id.to_string();
        let blob_ref = r#ref.to_string();
        let missing = r#ref.to_string();
        let stored = self
            .call("get", move |_py, kwargs| {
                kwargs.set_item("tenant_id", tenant_id)?;
                kwargs.set_item("ref", blob_ref)?;
                Ok(())
            })
            .await
            .map_err(|_| BlobNotFoundError(missing.clone()))?;
        Python::attach(|py| {
            stored
                .bind(py)
                .extract::<Vec<u8>>()
                .map_err(|_| BlobNotFoundError(missing))
        })
    }

    async fn head(&self, tenant_id: &str, r#ref: &str) -> Result<BlobMetadata, BlobNotFoundError> {
        let tenant_id = tenant_id.to_string();
        let blob_ref = r#ref.to_string();
        let missing = r#ref.to_string();
        let stored = self
            .call("head", move |_py, kwargs| {
                kwargs.set_item("tenant_id", tenant_id)?;
                kwargs.set_item("ref", blob_ref)?;
                Ok(())
            })
            .await
            .map_err(|_| BlobNotFoundError(missing.clone()))?;
        Python::attach(|py| {
            py_to_value(stored.bind(py))
                .ok()
                .and_then(|value| load_value(value).ok())
                .ok_or(BlobNotFoundError(missing))
        })
    }

    async fn exists(&self, tenant_id: &str, r#ref: &str) -> Result<bool, BlobStoreError> {
        let tenant_id = tenant_id.to_string();
        let blob_ref = r#ref.to_string();
        let stored = self
            .call("exists", move |_py, kwargs| {
                kwargs.set_item("tenant_id", tenant_id)?;
                kwargs.set_item("ref", blob_ref)?;
                Ok(())
            })
            .await
            .map_err(BlobStoreError::Message)?;
        Python::attach(|py| {
            stored
                .bind(py)
                .extract::<bool>()
                .map_err(|e| BlobStoreError::Message(e.to_string()))
        })
    }

    async fn delete(&self, tenant_id: &str, r#ref: &str) -> Result<bool, BlobStoreError> {
        let tenant_id = tenant_id.to_string();
        let blob_ref = r#ref.to_string();
        let stored = self
            .call("delete", move |_py, kwargs| {
                kwargs.set_item("tenant_id", tenant_id)?;
                kwargs.set_item("ref", blob_ref)?;
                Ok(())
            })
            .await
            .map_err(BlobStoreError::Message)?;
        Python::attach(|py| {
            stored
                .bind(py)
                .extract::<bool>()
                .map_err(|e| BlobStoreError::Message(e.to_string()))
        })
    }

    async fn list_prefix(
        &self,
        tenant_id: &str,
        prefix: &str,
        limit: i64,
    ) -> Result<Vec<BlobMetadata>, BlobStoreError> {
        let tenant_id = tenant_id.to_string();
        let prefix = prefix.to_string();
        let stored = self
            .call("list_prefix", move |_py, kwargs| {
                kwargs.set_item("tenant_id", tenant_id)?;
                kwargs.set_item("prefix", prefix)?;
                kwargs.set_item("limit", limit)?;
                Ok(())
            })
            .await
            .map_err(BlobStoreError::Message)?;
        Python::attach(|py| {
            let mut out = Vec::new();
            for item in stored
                .bind(py)
                .try_iter()
                .map_err(|e| BlobStoreError::Message(e.to_string()))?
            {
                let item = item.map_err(|e| BlobStoreError::Message(e.to_string()))?;
                let value =
                    py_to_value(&item).map_err(|e| BlobStoreError::Message(e.to_string()))?;
                out.push(load_value(value).map_err(BlobStoreError::Message)?);
            }
            Ok(out)
        })
    }
}

/// A provider a host owns, reached through the contract the runtime uses.
pub(crate) struct PyLLMProvider {
    object: Py<PyAny>,
    shared: Shared,
    raised: RaisedError,
}

impl PyLLMProvider {
    pub(crate) fn new(object: Py<PyAny>, shared: Shared, raised: RaisedError) -> Self {
        Self {
            object,
            shared,
            raised,
        }
    }

    async fn complete(
        &self,
        name: &str,
        request: LLMRequest,
        schema: Option<Value>,
    ) -> Result<LLMResponse, LLMError> {
        let awaitable = Python::attach(|py| -> PyResult<Py<PyAny>> {
            let request = request_to_py(py, request)?;
            let bound = self.object.bind(py);
            let returned = match schema {
                Some(schema) => bound.call_method1(name, (request, json_to_py(py, &schema)?))?,
                None => bound.call_method1(name, (request,))?,
            };
            Ok(returned.unbind())
        })
        .map_err(|e| LLMError::Message(self.raised.park(e)))?;
        let response = await_py(&self.shared, awaitable)
            .await
            .map_err(|e| LLMError::Message(self.raised.park(e)))?;
        Python::attach(|py| {
            response_from_py(response.bind(py)).map_err(|e| LLMError::Message(self.raised.park(e)))
        })
    }
}

#[async_trait::async_trait]
impl ILLMProvider for PyLLMProvider {
    async fn complete_structured(
        &self,
        request: LLMRequest,
        response_schema: Value,
    ) -> Result<LLMResponse, LLMError> {
        self.complete("complete_structured", request, Some(response_schema))
            .await
    }

    async fn complete_text(&self, request: LLMRequest) -> Result<LLMResponse, LLMError> {
        self.complete("complete_text", request, None).await
    }

    fn count_tokens(&self, text: &str, model: Option<&str>) -> i64 {
        Python::attach(|py| {
            self.object
                .bind(py)
                .call_method1("count_tokens", (text, model))
                .and_then(|v| v.extract::<i64>())
                .unwrap_or(0)
        })
    }
}
