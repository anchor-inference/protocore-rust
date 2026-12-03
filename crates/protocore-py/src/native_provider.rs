// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Python names of the native OpenAI-compatible provider
//! (`crates/protocore-openai`).
//!
//! Two classes in `protocore._rs.native`: `_OpenAICompat` (a provider built
//! from an endpoint document and the callbacks of the Python adapter;
//! `python/protocore/native/openai.py` subclasses it as
//! `NativeOpenAICompatibleProvider`) and `_OpenAIStream` (the async iterator
//! of one request). Every call returns a native awaitable
//! ([`host_awaitable`]): the HTTP client lives on the bridge's runtime, the
//! loop's thread only gets the result when it is awaited.
//!
//! **As a port.** `_OpenAICompat` is registered as a native class of
//! `ILLMProvider` ([`NATIVE_CLASS`]): an engine given an instance takes the
//! crate's provider and calls it without the GIL; a Python subclass that
//! overrides a port method (`complete_text`, ...) gets that method routed to
//! the host and the rest stay native.
//!
//! **Callbacks.** `image_loader`, `on_usage`, `on_failure`, `admission` and
//! `pricing` are awaited by the task that awaits the provider (see
//! [`callbacks`]). A cancellation of that task is not a drop of the request:
//! it is counted by the call, which consumes it at its next wait - on the
//! network or inside a callback - and then runs its `finally` part, the
//! release of a reservation with its callback, before it ends with
//! `CancelledError`.

mod callbacks;
#[cfg(feature = "rt-testing")]
mod testing;

use std::sync::Arc;

use futures::future::BoxFuture;
use protocore::contracts::llm::{LLMRequest, LlmError, LlmErrorKind, StreamCutNotice};
use protocore::exec::cancel::{IsCancelled, cancellable_task};
use protocore::exec::lock::{Level, LevelLock};
use protocore::ports::PortError;
use protocore::ports::drive::DriveScope;
use protocore::ports::llm::{LlmProvider, StreamItem};
use protocore_openai::host::{self, Host};
use protocore_openai::provider::{OpenAiStream, ProviderError};
use protocore_openai::{EndpointSpec, OpenAiCompatProvider};
use pyo3::exceptions::{PyStopAsyncIteration, PyValueError};
use pyo3::prelude::*;
use pyo3::types::PyDict;
use serde::Serialize;
use serde_json::{Map, Value};

use self::callbacks::Callbacks;
use crate::compat::native::{LLM_METHODS, NativeClass, register_native};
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

/// The answer of a close: `None`, after what the provider settled for a
/// stream cut was written on the notice the host's loop made.
struct Recorded {
    notice: Option<Py<PyAny>>,
    recorded: StreamCutNotice,
}

impl IntoPy for Recorded {
    fn into_py(self: Box<Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        if let Some(notice) = &self.notice
            && let Some(usage) = &self.recorded.usage
        {
            let notice = notice.bind(py);
            notice.setattr("usage", json_to_py(py, &Value::Object(usage.clone()))?)?;
            notice.setattr("estimated", self.recorded.estimated)?;
        }
        Ok(py.None())
    }
}

/// The exception the reference raises for `error`, verdict attached.
pub(crate) fn llm_error_to_py(py: Python<'_>, error: &LlmError) -> PyErr {
    let build = || -> PyResult<PyErr> {
        let llm = py.import(LLM_MODULE)?;
        let class = llm.getattr(error.kind.class_name())?;
        let kwargs = PyDict::new(py);
        if error.kind == LlmErrorKind::ContextWindowExceeded {
            kwargs.set_item("context_window", error.context_window())?;
            kwargs.set_item("input_tokens", error.input_tokens())?;
            kwargs.set_item("requested_output_tokens", error.requested_output_tokens())?;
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

/// What a call ends with when it did not end with a value: the turn's own
/// failure, which the call's cancellation is read from.
struct Failed(TurnFailure);

impl IsCancelled for Failed {
    fn is_cancelled(&self) -> bool {
        match &self.0 {
            TurnFailure::Cancelled => true,
            TurnFailure::Port(error) => error.is_cancelled(),
            _ => false,
        }
    }
}

impl From<ProviderError> for Failed {
    fn from(error: ProviderError) -> Self {
        Failed(failure_of(error))
    }
}

impl From<PortError> for Failed {
    fn from(error: PortError) -> Self {
        Failed(failure_of(ProviderError::Host(error)))
    }
}

/// An error of the provider as the failure of the awaiting call: an
/// `LLMError` raised as the reference's class, a host's exception as it was.
fn failure_of(error: ProviderError) -> TurnFailure {
    match error {
        ProviderError::Llm(llm) => llm_failure(llm),
        ProviderError::Host(port) => match protocore_openai::provider::llm_error_of(&port) {
            Some(llm) => llm_failure(llm.clone()),
            None if port.is_cancelled() => TurnFailure::Cancelled,
            None => TurnFailure::Port(port),
        },
    }
}

/// What a body does on the runtime, in the [`Host`] of the call.
type Work =
    Box<dyn FnOnce(Host) -> BoxFuture<'static, Result<Option<Box<dyn IntoPy>>, Failed>> + Send>;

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
            // The consumer's cancellation reaches the work as a request: it
            // is consumed at the next wait of the call (a request on the
            // network is dropped, a callback of the host gets a
            // `CancelledError`), and the call then runs what the reference
            // runs in its `finally` before it ends.
            let scope: Arc<dyn DriveScope> = drive.clone();
            let call = host::call(Some(scope), work);
            match cancellable_task(drive.cancel(), call).await {
                Ok(Ok(outcome)) => Ok(outcome),
                Ok(Err(Failed(failure))) => Err(failure),
                Err(_) => Err(TurnFailure::Cancelled),
            }
        })
    }
}

fn awaitable(py: Python<'_>, work: Work) -> PyResult<Py<PyAny>> {
    Ok(host_awaitable(py, Box::new(Call { work: Some(work) }))?.into_any())
}

/// A body that makes one model of the contracts out of its answer.
fn model_work<T, F, Fut>(class: &'static str, run: F) -> Work
where
    T: Serialize + Send + 'static,
    F: FnOnce(Host) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Result<T, ProviderError>> + Send + 'static,
{
    Box::new(move |host| {
        Box::pin(async move {
            let value = run(host).await?;
            Ok(Some(Box::new(Model { value, class }) as Box<dyn IntoPy>))
        })
    })
}

/// `OpenAICompatibleProvider` over `reqwest`, built from an endpoint document
/// and the callbacks of the Python adapter.
#[pyclass(module = "protocore.native", name = "_OpenAICompat", frozen, subclass)]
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
    #[pyo3(signature = (spec, *, image_loader = None, on_usage = None, on_failure = None, admission = None, pricing = None, client = None))]
    fn new(
        spec: &Bound<'_, pyo3::types::PyString>,
        image_loader: Option<Py<PyAny>>,
        on_usage: Option<Py<PyAny>>,
        on_failure: Option<Py<PyAny>>,
        admission: Option<Py<PyAny>>,
        pricing: Option<Py<PyAny>>,
        client: Option<Py<PyAny>>,
    ) -> PyResult<Self> {
        // `extra_body` is the host's mapping, and an integer past 64 bits in
        // it is the integer on the wire, as the Python adapter sends it
        // (serde would read it as a float): the document is read as the
        // models read JSON text (`pydantic::document_of_text`).
        let document = crate::types::pydantic::document_of_text(spec.py(), spec.to_str()?)?;
        let spec: EndpointSpec = crate::types::pydantic::read_value(document)
            .map_err(|e| PyValueError::new_err(e.to_string()))?;
        let callbacks = Callbacks {
            image_loader,
            on_usage,
            on_failure,
            admission,
            pricing,
            client,
        };
        let provider = OpenAiCompatProvider::new(spec, callbacks.options())
            .map_err(|e| PyValueError::new_err(e.to_string()))?;
        Ok(Self { provider })
    }

    /// `await complete_text(request)`.
    fn complete_text(&self, py: Python<'_>, request: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let request = request_of(request)?;
        let provider = self.provider.clone();
        awaitable(
            py,
            model_work("LLMResponse", move |host| async move {
                provider.complete_text_in(&host, &request).await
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
            model_work("LLMResponse", move |host| async move {
                provider
                    .complete_structured_in(&host, &request, &schema)
                    .await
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
            Box::new(move |host| {
                Box::pin(async move {
                    let count = provider.count_request_tokens_in(&host, &request).await?;
                    Ok(Some(Box::new(Plain(match count {
                        Some(n) => Value::from(n),
                        None => Value::Null,
                    })) as Box<dyn IntoPy>))
                })
            }),
        )
    }

    /// `count_tokens(text, model=None)`: the core's estimate.
    #[pyo3(signature = (text, model = None))]
    fn count_tokens(&self, text: &str, model: Option<&str>) -> i64 {
        let _ = model;
        self.provider.count_text_tokens(text)
    }

    /// `vision_support(model=None)`: what the endpoint does with images.
    #[pyo3(signature = (model = None))]
    fn vision_support(&self, py: Python<'_>, model: Option<&str>) -> PyResult<Py<PyAny>> {
        let _ = model;
        wrap_model(py, LLM_MODULE, "VisionSupport", &self.provider.vision())
    }

    /// `await build_body(request, stream=False)`.
    #[pyo3(signature = (request, *, stream = false))]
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
            Box::new(move |host| {
                Box::pin(async move {
                    let body = provider.build_body(&host, &request, stream).await?;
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

    /// `stream_with_tools(request)`: an async iterator, lazy until first
    /// awaited.
    fn stream_with_tools(&self, request: &Bound<'_, PyAny>) -> PyResult<PyOpenAiStream> {
        let request = request_of(request)?;
        Ok(PyOpenAiStream {
            slot: Arc::new(LevelLock::new(
                Level::Cell,
                Some(self.provider.stream(request)),
            )),
        })
    }
}

/// The async iterator of one request. A `__anext__` cancelled while it waits
/// takes the stream with it: the generator is over, as when `asyncio` throws
/// into an async generator - after its `finally` part ran.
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
            Box::new(move |host| {
                Box::pin(async move {
                    // The stream is taken out for the await: no lock is held
                    // across it.
                    let Some(mut stream) = slot.with(Option::take) else {
                        return Err(stop());
                    };
                    let item = stream.next_item(&host).await;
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
                            Err(Failed(TurnFailure::Raise(Box::new(|_| {
                                pyo3::exceptions::PyRuntimeError::new_err(
                                    "a provider stream yielded an event",
                                )
                            }))))
                        }
                        Ok(None) => Err(stop()),
                        Err(error) => Err(Failed::from(error)),
                    }
                })
            }),
        )
    }

    /// `await aclose()`: close the response, release what was not settled;
    /// nothing follows.
    ///
    /// Under `closing_as_stream_cut(notice)` - the task that calls this is the
    /// one the notice is bound to - the call the model had written to is
    /// settled, and what was settled is recorded on `notice`.
    fn aclose(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let slot = self.slot.clone();
        let notice = crate::bind::contracts_core::stream_cut::current_notice(py)?;
        let finish_reason: Option<String> = match &notice {
            Some(notice) => notice.getattr("finish_reason")?.extract()?,
            None => None,
        };
        let notice = notice.map(Bound::unbind);
        awaitable(
            py,
            Box::new(move |host| {
                Box::pin(async move {
                    let mut recorded = StreamCutNotice {
                        finish_reason: finish_reason.clone(),
                        ..StreamCutNotice::default()
                    };
                    if let Some(mut stream) = slot.with(Option::take) {
                        if notice.is_some() {
                            stream.close_cut(&host, &mut recorded).await?;
                        } else {
                            stream.close(&host).await?;
                        }
                    }
                    Ok(Some(
                        Box::new(Recorded { notice, recorded }) as Box<dyn IntoPy>
                    ))
                })
            }),
        )
    }
}

fn stop() -> Failed {
    Failed(TurnFailure::Raise(Box::new(|_| {
        PyStopAsyncIteration::new_err(())
    })))
}

/// The class a native provider is an instance of, and the one whose methods
/// a subclass is compared with: the facade's `NativeOpenAICompatibleProvider`
/// (its `complete_text`, ... are coroutine functions, as the contract declares
/// them, and call the extension's), once the module is imported; an object of
/// the extension's own class before that.
fn provider_class(py: Python<'_>) -> Bound<'_, pyo3::types::PyType> {
    py.import("sys")
        .and_then(|sys| sys.getattr("modules"))
        .and_then(|modules| modules.get_item("protocore.native.openai"))
        .and_then(|module| module.getattr("NativeOpenAICompatibleProvider"))
        .and_then(|class| Ok(class.cast_into::<pyo3::types::PyType>()?))
        .unwrap_or_else(|_| py.get_type::<PyOpenAiCompat>())
}

/// The provider as an `ILLMProvider` implementation of the extension.
static NATIVE_CLASS: NativeClass = NativeClass {
    protocol: "protocore.contracts.llm.ILLMProvider",
    class: provider_class,
    methods: LLM_METHODS,
    native: |obj| {
        let this = obj.cast::<PyOpenAiCompat>().ok()?;
        let port: Arc<dyn LlmProvider> = Arc::new(this.get().provider.clone());
        Some(Box::new(port))
    },
    // Frozen, without a `__dict__` of its own: a Python subclass's overrides
    // are read when it becomes a port.
    watch: |_| None,
};

/// The proxy the environment `env` gives requests to `base_url`
/// (`None`: direct) and the error `httpx` raises for it: what the binding's
/// tests compare with `httpx.AsyncClient()`.
#[cfg(feature = "rt-testing")]
#[pyfunction]
fn _proxy_for(base_url: &str, env: Vec<(String, String)>) -> PyResult<Option<String>> {
    protocore_openai::proxy::proxy_for(base_url, &env)
        .map_err(|e| PyValueError::new_err(e.to_string()))
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    register_native(&NATIVE_CLASS);
    #[cfg(feature = "rt-testing")]
    {
        let native = module(m, "protocore.native")?;
        native.add_function(wrap_pyfunction!(_proxy_for, &native)?)?;
        testing::register(&native)?;
    }
    let native = module(m, "protocore.native")?;
    native.add_class::<PyOpenAiCompat>()?;
    native.add_class::<PyOpenAiStream>()?;
    Ok(())
}
