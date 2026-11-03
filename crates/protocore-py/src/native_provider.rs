// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Python names of the native OpenAI-compatible provider
//! (`crates/protocore-openai`).
//!
//! Two classes in `protocore._rs.native`, wrapped by
//! `python/protocore/native/openai.py`: `_OpenAICompat` (a provider built from
//! an endpoint document) and `_OpenAIStream` (the async iterator of one
//! request). Every call returns a native awaitable ([`host_awaitable`]): the
//! HTTP client lives on the bridge's runtime, the loop's thread only gets the
//! result when it is awaited, and an `asyncio` cancellation drops the request
//! with its connection. Nothing here blocks the loop.
//!
//! The callbacks of the Python adapter (`image_loader`, `on_usage`,
//! `on_failure`, `admission`, `pricing`) are not taken by this class; the
//! facade wrapper refuses them with a `ValueError`.

use std::sync::Arc;

use futures::future::BoxFuture;
use protocore::contracts::llm::{LLMRequest, LlmError, LlmErrorKind};
use protocore::exec::cancel::{Native, Settled, cancellable_task};
use protocore::exec::lock::{Level, LevelLock};
use protocore::ports::drive::DriveScope;
use protocore::ports::llm::StreamItem;
use protocore_openai::provider::{OpenAiStream, llm_error_of};
use protocore_openai::{EndpointSpec, OpenAiCompatProvider, ProviderOptions};
use pyo3::exceptions::{PyStopAsyncIteration, PyValueError};
use pyo3::prelude::*;
use pyo3::types::PyDict;
use serde::Serialize;
use serde_json::{Map, Value};

use crate::rt::drive::{Drive, DriveResult, EventToPy, IntoPy, TurnBody, TurnFailure};
use crate::rt::host_awaitable::host_awaitable;
use crate::surface::namespace::module;
use crate::types::pydantic::{json_to_py, read_model, wrap_model};

const LLM_MODULE: &str = "protocore.contracts.llm";

/// A contract value made the facade's model on the loop's thread.
struct Model<T> {
    value: T,
    class: &'static str,
}

impl<T: Serialize + Send> IntoPy for Model<T> {
    fn into_py(self: Box<Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        wrap_model(py, LLM_MODULE, self.class, &self.value)
    }
}

/// A plain JSON value made a Python object on the loop's thread.
struct Plain(Value);

impl IntoPy for Plain {
    fn into_py(self: Box<Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        json_to_py(py, &self.0)
    }
}

/// The exception the reference raises for `error`, verdict attached.
pub(crate) fn llm_error_to_py(py: Python<'_>, error: &LlmError) -> PyErr {
    let build = || -> PyResult<PyErr> {
        let llm = py.import(LLM_MODULE)?;
        let class = llm.getattr(error.kind.class_name())?;
        let kwargs = PyDict::new(py);
        if error.kind == LlmErrorKind::ContextWindowExceeded {
            kwargs.set_item("context_window", error.context_window)?;
            kwargs.set_item("input_tokens", error.input_tokens)?;
            kwargs.set_item("requested_output_tokens", error.requested_output_tokens)?;
        } else {
            if let Some(failure) = &error.classified {
                let classified = wrap_model(py, LLM_MODULE, "ProviderFailure", failure)?;
                kwargs.set_item("classified", classified)?;
            }
            kwargs.set_item("retryable", error.retryable)?;
        }
        Ok(PyErr::from_value(
            class.call((error.message.clone(),), Some(&kwargs))?,
        ))
    };
    build().unwrap_or_else(|e| e)
}

fn llm_failure(error: LlmError) -> TurnFailure {
    TurnFailure::Raise(Box::new(move |py| llm_error_to_py(py, &error)))
}

/// What a body does on the runtime.
type Work =
    Box<dyn FnOnce() -> BoxFuture<'static, Result<Option<Box<dyn IntoPy>>, TurnFailure>> + Send>;

/// A native coroutine over one piece of async work.
struct Call {
    work: Option<Work>,
}

fn no_events(
    _py: Python<'_>,
    _event: protocore::ports::contract::TurnEvent,
) -> PyResult<Py<PyAny>> {
    Err(pyo3::exceptions::PyRuntimeError::new_err(
        "a provider call emits no events",
    ))
}

impl TurnBody for Call {
    fn events(&self) -> EventToPy {
        no_events
    }

    fn is_turn(&self) -> bool {
        false
    }

    fn run(mut self: Box<Self>, drive: Drive) -> BoxFuture<'static, DriveResult> {
        let work = self.work.take();
        Box::pin(async move {
            let Some(work) = work else {
                return Ok(None);
            };
            // An `asyncio` cancellation of the awaiting task drops the work
            // here: the request and its connection go with it.
            match cancellable_task(drive.cancel(), Native::new(work())).await {
                Ok(Settled::Done(outcome)) => outcome,
                Ok(Settled::Cancelled) | Err(_) => Err(TurnFailure::Cancelled),
            }
        })
    }
}

fn awaitable(py: Python<'_>, work: Work) -> PyResult<Py<PyAny>> {
    Ok(host_awaitable(py, Box::new(Call { work: Some(work) }))?.into_any())
}

/// `OpenAICompatibleProvider` over `reqwest`, built from an endpoint document.
#[pyclass(module = "protocore.native", name = "_OpenAICompat", frozen)]
pub(crate) struct PyOpenAiCompat {
    provider: OpenAiCompatProvider,
}

fn request_of(request: &Bound<'_, PyAny>) -> PyResult<LLMRequest> {
    read_model(request, "LLMRequest")
}

#[pymethods]
impl PyOpenAiCompat {
    /// `spec` is the endpoint as a JSON document (the facade wrapper writes
    /// it from the Python `EndpointSpec`).
    #[new]
    fn new(spec: &str) -> PyResult<Self> {
        let spec: EndpointSpec =
            serde_json::from_str(spec).map_err(|e| PyValueError::new_err(e.to_string()))?;
        let provider = OpenAiCompatProvider::new(spec, ProviderOptions::default())
            .map_err(|e| PyValueError::new_err(e.to_string()))?;
        Ok(Self { provider })
    }

    /// `await complete_text(request)`.
    fn complete_text(&self, py: Python<'_>, request: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let request = request_of(request)?;
        let provider = self.provider.clone();
        awaitable(
            py,
            Box::new(move || {
                Box::pin(async move {
                    let response = provider
                        .complete_text_async(&request)
                        .await
                        .map_err(llm_failure)?;
                    Ok(Some(Box::new(Model {
                        value: response,
                        class: "LLMResponse",
                    }) as Box<dyn IntoPy>))
                })
            }),
        )
    }

    /// `await complete_structured(request, response_schema)`.
    fn complete_structured(
        &self,
        py: Python<'_>,
        request: &Bound<'_, PyAny>,
        response_schema: &Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let request = request_of(request)?;
        let schema: Map<String, Value> = read_model(response_schema, "response_schema")?;
        let provider = self.provider.clone();
        awaitable(
            py,
            Box::new(move || {
                Box::pin(async move {
                    let response = provider
                        .complete_structured_async(&request, &schema)
                        .await
                        .map_err(llm_failure)?;
                    Ok(Some(Box::new(Model {
                        value: response,
                        class: "LLMResponse",
                    }) as Box<dyn IntoPy>))
                })
            }),
        )
    }

    /// `await count_request_tokens(request)`: the exact count or `None`.
    fn count_request_tokens(
        &self,
        py: Python<'_>,
        request: &Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let request = request_of(request)?;
        let provider = self.provider.clone();
        awaitable(
            py,
            Box::new(move || {
                Box::pin(async move {
                    let count = provider
                        .count_request_tokens_async(&request)
                        .await
                        .map_err(llm_failure)?;
                    Ok(Some(Box::new(Plain(match count {
                        Some(n) => Value::from(n),
                        None => Value::Null,
                    })) as Box<dyn IntoPy>))
                })
            }),
        )
    }

    /// `await build_body(request, stream=False)`.
    #[pyo3(signature = (request, stream = false))]
    fn build_body(
        &self,
        py: Python<'_>,
        request: &Bound<'_, PyAny>,
        stream: bool,
    ) -> PyResult<Py<PyAny>> {
        let request = request_of(request)?;
        let provider = self.provider.clone();
        awaitable(
            py,
            Box::new(move || {
                Box::pin(async move {
                    let body = provider.build_body(&request, stream).await;
                    Ok(Some(Box::new(Plain(Value::Object(body))) as Box<dyn IntoPy>))
                })
            }),
        )
    }

    /// `request_headers(request)`.
    #[pyo3(signature = (request = None))]
    fn request_headers(
        &self,
        py: Python<'_>,
        request: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        let request = match request {
            Some(r) if !r.is_none() => Some(request_of(r)?),
            _ => None,
        };
        let out = PyDict::new(py);
        for (name, value) in self.provider.request_headers(request.as_ref()) {
            out.set_item(name, value)?;
        }
        Ok(out.into_any().unbind())
    }

    /// The stream of `request`: an async iterator, lazy until first awaited.
    fn stream(&self, request: &Bound<'_, PyAny>) -> PyResult<PyOpenAiStream> {
        let request = request_of(request)?;
        Ok(PyOpenAiStream {
            slot: Arc::new(LevelLock::new(
                Level::Cell,
                Some(self.provider.stream(request)),
            )),
        })
    }
}

/// The async iterator of one request. A `__anext__` dropped by a
/// cancellation takes the stream with it: the generator is over, as when
/// `asyncio` throws into an async generator.
#[pyclass(module = "protocore.native", name = "_OpenAIStream", frozen)]
pub(crate) struct PyOpenAiStream {
    slot: Arc<LevelLock<Option<OpenAiStream>>>,
}

#[pymethods]
impl PyOpenAiStream {
    fn __aiter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __anext__(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let slot = self.slot.clone();
        awaitable(
            py,
            Box::new(move || {
                Box::pin(async move {
                    // The stream is taken out for the await: no lock is held
                    // across it.
                    let Some(mut stream) = slot.with(Option::take) else {
                        return Err(stop());
                    };
                    let item = stream.next_item().await;
                    match item {
                        Ok(Some(StreamItem::Delta(delta))) => {
                            slot.with(|s| *s = Some(stream));
                            Ok(Some(Box::new(Model {
                                value: delta,
                                class: "ProviderDelta",
                            }) as Box<dyn IntoPy>))
                        }
                        Ok(Some(StreamItem::Event(_))) => {
                            slot.with(|s| *s = Some(stream));
                            Err(TurnFailure::Raise(Box::new(|_| {
                                pyo3::exceptions::PyRuntimeError::new_err(
                                    "a provider stream yielded an event",
                                )
                            })))
                        }
                        Ok(None) => Err(stop()),
                        Err(error) => Err(match llm_error_of(&error) {
                            Some(llm) => llm_failure(llm.clone()),
                            None => TurnFailure::Port(error),
                        }),
                    }
                })
            }),
        )
    }

    /// `await aclose()`: close the response; nothing follows.
    fn aclose(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let slot = self.slot.clone();
        awaitable(
            py,
            Box::new(move || {
                Box::pin(async move {
                    if let Some(mut stream) = slot.with(Option::take) {
                        stream.close().await;
                    }
                    Ok(Some(Box::new(Plain(Value::Null)) as Box<dyn IntoPy>))
                })
            }),
        )
    }
}

fn stop() -> TurnFailure {
    TurnFailure::Raise(Box::new(|_| PyStopAsyncIteration::new_err(())))
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let native = module(m, "protocore.native")?;
    native.add_class::<PyOpenAiCompat>()?;
    native.add_class::<PyOpenAiStream>()?;
    Ok(())
}
