// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The Python callbacks of `OpenAICompatibleProvider` (`image_loader`,
//! `on_usage`, `on_failure`, `admission`, `pricing`) as the crate's options.
//!
//! Each is awaited where the reference awaits it: by the task that awaits
//! the provider. The crate asks for the call through the [`Host`] of the
//! request it serves; here that is the drive's trampoline
//! ([`DriveShared::inline`]): the consuming task makes the call on the
//! loop's thread, in its own context, and steps the coroutine; a
//! cancellation of that task is thrown into the callback's own `await`. A
//! worker never takes the GIL and no lock is held across a callback.
//!
//! * A callback that returns something not awaitable fails with the
//!   `TypeError` of `await`, as it does in the reference.
//! * What a callback raises comes back as the host's exception
//!   ([`PortError`]); the crate decides, call by call, what the reference
//!   does with an `Exception` (logs it, turns the image into a note, lets it
//!   through) and what it does with `CancelledError` (always lets it through).
//! * `pricing` is called as a plain function, once for the estimate and once
//!   for the usage; its answer is a [`ModelPricing`] (the arithmetic runs in
//!   the crate) or any object with `estimate` and `cost`.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use protocore::contracts::llm::{LLMObservabilityContext, ProviderFailure};
use protocore::exec::cancel::Interruptible;
use protocore::exec::lock::{Level, LevelLock};
use protocore::ports::{PortError, PortFuture, ready};
use protocore::providers::spend::{ModelPricing, SpendEnd, SpendEstimate, SpendSettlement};
use protocore_openai::provider::{
    CallbackFuture, FailureObservation, Price, ProviderOptions, ReserveError, SpendAdmission,
    UsageObservation,
};
use protocore_openai::transport::{HostBody, HostLine, Opened, Posted, ReadLimits, Transport};
use protocore_openai::{Bytes, Host};
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyCFunction, PyDict, PyTuple};
use serde_json::{Map, Value};

use super::llm_error_to_py;
use crate::compat::convert::FromHost;
use crate::rt::drive::{DriveShared, WATCHDOG};
use crate::rt::handoff;
use crate::rt::host_error::{HostError, port_error_from_py};
use crate::rt::loop_queue::LoopJob;
use crate::types::pydantic::{json_to_py, wrap_model};

const LLM_MODULE: &str = "protocore.contracts.llm";
const SPEND_MODULE: &str = "protocore.providers.spend";
const PROVIDER_MODULE: &str = "protocore.providers.openai_compat.provider";
const ADMISSION_HELPER: &str = "protocore.native.openai_admission";
const TRANSPORT_HELPER: &str = "protocore.native.openai_transport";

/// The callbacks a provider was built with.
#[derive(Default)]
pub(crate) struct Callbacks {
    pub(crate) image_loader: Option<Py<PyAny>>,
    pub(crate) on_usage: Option<Py<PyAny>>,
    pub(crate) on_failure: Option<Py<PyAny>>,
    pub(crate) admission: Option<Py<PyAny>>,
    pub(crate) pricing: Option<Py<PyAny>>,
    pub(crate) client: Option<Py<PyAny>>,
}

impl Callbacks {
    pub(crate) fn options(self) -> ProviderOptions {
        let mut options = ProviderOptions::default();
        if let Some(loader) = self.image_loader {
            let loader = Arc::new(loader);
            options.image_loader = Some(Arc::new(move |host, blob_ref| {
                let loader = loader.clone();
                awaited::<Loaded>(&host, "image_loader", move |py| {
                    loader.bind(py).call1((blob_ref,))
                })
                .map_ok(|loaded| (loaded.0, loaded.1))
            }));
        }
        if let Some(observer) = self.on_usage {
            let observer = Arc::new(observer);
            options.on_usage = Some(Arc::new(move |host, observation| {
                let observer = observer.clone();
                awaited::<()>(&host, "on_usage", move |py| {
                    observer
                        .bind(py)
                        .call1((usage_observation(py, &observation)?,))
                })
            }));
        }
        if let Some(observer) = self.on_failure {
            let observer = Arc::new(observer);
            options.on_failure = Some(Arc::new(move |host, observation| {
                let observer = observer.clone();
                awaited::<()>(&host, "on_failure", move |py| {
                    observer
                        .bind(py)
                        .call1((failure_observation(py, &observation)?,))
                })
            }));
        }
        if let Some(admission) = self.admission {
            options.admission = Some(Arc::new(PyAdmission(Arc::new(admission))));
        }
        if let Some(client) = self.client {
            options.transport = Some(Arc::new(HostTransport(Arc::new(client))));
        }
        if let Some(lookup) = self.pricing {
            let lookup = Arc::new(lookup);
            options.pricing = Some(Arc::new(move |host, model| {
                let lookup = lookup.clone();
                let model = model.to_owned();
                // A plain function: its answer is the value, not an awaitable.
                called::<Priced>(host, "pricing", move |py| lookup.bind(py).call1((model,)))
                    .map_ok(|priced| priced.0)
            }));
        }
        options
    }
}

// The trampoline -------------------------------------------------------------

fn drive_of(host: &Host) -> Option<&DriveShared> {
    host.scope()?.host()?.downcast_ref::<DriveShared>()
}

fn no_drive(what: &str) -> PortError {
    PortError::exception(
        [
            "builtins.RuntimeError",
            "builtins.Exception",
            "builtins.BaseException",
        ],
        format!("the {what} of a Python object is awaited only in a drive of the binding"),
    )
}

fn convert<T: FromHost>(py: Python<'_>, value: Bound<'_, PyAny>) -> Result<T, PortError> {
    T::from_host(&value).map_err(|err| port_error_from_py(py, err))
}

/// `await make()`: the object `make` returns must be awaitable, or the call
/// fails with the `TypeError` of `await` on it.
fn awaited<T: FromHost>(
    host: &Host,
    what: &'static str,
    make: impl FnOnce(Python<'_>) -> PyResult<Bound<'_, PyAny>> + Send + 'static,
) -> PortFuture<'static, T> {
    let Some(drive) = drive_of(host) else {
        return ready(Err(no_drive(what)));
    };
    Box::pin(drive.inline(
        move |py| {
            let made = make(py)?;
            if !made.hasattr("__await__")? {
                return Err(crate::types::interpreter::await_error(&made));
            }
            Ok(made.unbind())
        },
        convert::<T>,
    ))
}

/// `make()` called as a plain function, in the consuming task.
fn called<T: FromHost>(
    host: &Host,
    what: &'static str,
    make: impl FnOnce(Python<'_>) -> PyResult<Bound<'_, PyAny>> + Send + 'static,
) -> PortFuture<'static, T> {
    let Some(drive) = drive_of(host) else {
        return ready(Err(no_drive(what)));
    };
    Box::pin(drive.inline(move |py| Ok(make(py)?.unbind()), convert::<T>))
}

/// A call of the host that no call in flight owns: the release of a stream
/// that was dropped without `aclose`. The drive of the call it belonged to may
/// be over, and nobody consumes it any more, so the call is a job of the
/// loop's queue (no GIL on the worker): the loop's thread makes it and starts
/// it as a task of its own, as `asyncio` does for the `aclose` of an
/// abandoned generator. The future ends with the task. A loop that is gone
/// is a loud failure.
fn detached<T: FromHost>(
    host: &Host,
    what: &'static str,
    make: impl FnOnce(Python<'_>) -> PyResult<Bound<'_, PyAny>> + Send + 'static,
) -> PortFuture<'static, T> {
    let Some(drive) = drive_of(host) else {
        return ready(Err(no_drive(what)));
    };
    let queue = drive.queue.clone();
    if queue.loop_gone() {
        return ready(Err(HostError::LoopClosed.into_port()));
    }
    let (tx, mut rx) = handoff::channel::<Result<T, PortError>>();
    let answer = Arc::new(LevelLock::new(Level::Cell, Some(tx)));
    let job_answer = answer.clone();
    queue.push(LoopJob::Run(Box::new(move |py| {
        let started = (|| -> PyResult<()> {
            let made = make(py)?;
            if !made.hasattr("__await__")? {
                return Err(crate::types::interpreter::await_error(&made));
            }
            let task = py
                .import("asyncio")?
                .call_method1("ensure_future", (made,))?;
            let finished = job_answer.clone();
            let done = PyCFunction::new_closure(
                py,
                Some(c"_detached_call_done"),
                None,
                move |args: &Bound<'_, PyTuple>, _kw: Option<&Bound<'_, PyDict>>| {
                    let py = args.py();
                    let Some(tx) = finished.with(Option::take) else {
                        return;
                    };
                    let out = match args.get_item(0).and_then(|t| t.call_method0("result")) {
                        Ok(value) => convert::<T>(py, value),
                        Err(err) => Err(port_error_from_py(py, err)),
                    };
                    let _ = tx.send(out);
                },
            )?;
            task.call_method1("add_done_callback", (done,))?;
            Ok(())
        })();
        if let Err(err) = started
            && let Some(tx) = job_answer.with(Option::take)
        {
            let _ = tx.send(Err(port_error_from_py(py, err)));
        }
    })));
    Box::pin(Detached(Box::pin(async move {
        loop {
            tokio::select! {
                answer = &mut rx => {
                    return answer.unwrap_or_else(|_| Err(HostError::LoopClosed.into_port()));
                }
                () = tokio::time::sleep(WATCHDOG) => {
                    if queue.loop_gone() {
                        return Err(HostError::LoopClosed.into_port());
                    }
                }
            }
        }
    })))
}

/// The wait for a task of the host that nothing can interrupt: its host has no
/// call to cancel, and the task is the loop's.
struct Detached<T>(Pin<Box<dyn Future<Output = Result<T, PortError>> + Send>>);

impl<T> Future for Detached<T> {
    type Output = Result<T, PortError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        self.0.as_mut().poll(cx)
    }
}

impl<T> Interruptible for Detached<T> {
    fn interrupt(self: Pin<&mut Self>) {}
}

/// A call whose answer is mapped on its way out.
trait MapOk<T: Send + 'static> {
    fn map_ok<U: Send + 'static>(
        self,
        f: impl FnOnce(T) -> U + Send + 'static,
    ) -> PortFuture<'static, U>;
}

impl<T: Send + 'static> MapOk<T> for PortFuture<'static, T> {
    fn map_ok<U: Send + 'static>(
        self,
        f: impl FnOnce(T) -> U + Send + 'static,
    ) -> PortFuture<'static, U> {
        Box::pin(Mapped {
            inner: self,
            map: Some(Box::new(f)),
        })
    }
}

struct Mapped<T, U> {
    inner: PortFuture<'static, T>,
    map: Option<Box<dyn FnOnce(T) -> U + Send>>,
}

impl<T, U> Future for Mapped<T, U> {
    type Output = Result<U, PortError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        match self.inner.as_mut().poll(cx) {
            Poll::Ready(out) => {
                let map = self.map.take().expect("polled after it was ready");
                Poll::Ready(out.map(map))
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

impl<T, U> Interruptible for Mapped<T, U> {
    fn interrupt(mut self: Pin<&mut Self>) {
        self.inner.as_mut().interrupt();
    }
}

// What the callbacks return --------------------------------------------------

/// `(bytes, mime)` of an image loader. A mime that is `None` is empty: the
/// reference falls back to the image's own on any falsy one.
struct Loaded(Vec<u8>, String);

impl FromHost for Loaded {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        let (data, mime): (Bound<'_, PyAny>, Bound<'_, PyAny>) = value.extract()?;
        let data = if let Ok(bytes) = data.cast::<PyBytes>() {
            bytes.as_bytes().to_vec()
        } else {
            data.extract::<Vec<u8>>()
                .map_err(|_| PyTypeError::new_err("a bytes-like object is required"))?
        };
        let mime = if mime.is_truthy()? {
            mime.extract::<String>()?
        } else {
            String::new()
        };
        Ok(Self(data, mime))
    }
}

/// What `pricing(model)` answered.
struct Priced(Option<Arc<dyn Price>>);

impl FromHost for Priced {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        if value.is_none() {
            return Ok(Self(None));
        }
        let spend = value.py().import(SPEND_MODULE)?;
        if value.is_instance(&spend.getattr("ModelPricing")?)? {
            let price = |name: &str| -> PyResult<Option<f64>> {
                let found = value.getattr(name)?;
                if found.is_none() {
                    Ok(None)
                } else {
                    found.extract().map(Some)
                }
            };
            let table = ModelPricing {
                input: price("input")?.unwrap_or_default(),
                output: price("output")?.unwrap_or_default(),
                cached_input: price("cached_input")?,
                cache_write: price("cache_write")?,
                reasoning: price("reasoning")?,
            };
            return Ok(Self(Some(Arc::new(table))));
        }
        Ok(Self(Some(Arc::new(HostPrice(Arc::new(
            value.clone().unbind(),
        ))))))
    }
}

/// A price of the host that is not the core's table: its own `estimate` and
/// `cost`.
struct HostPrice(Arc<Py<PyAny>>);

struct Number(f64);

impl FromHost for Number {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        value.extract().map(Self)
    }
}

impl Price for HostPrice {
    fn estimate(
        &self,
        host: &Host,
        prompt_tokens: i64,
        max_output_tokens: i64,
    ) -> PortFuture<'static, f64> {
        let obj = self.0.clone();
        called::<Number>(host, "pricing.estimate", move |py| {
            let kwargs = PyDict::new(py);
            kwargs.set_item("prompt_tokens", prompt_tokens)?;
            kwargs.set_item("max_output_tokens", max_output_tokens)?;
            obj.bind(py).call_method("estimate", (), Some(&kwargs))
        })
        .map_ok(|n| n.0)
    }

    fn cost(&self, host: &Host, usage: &Map<String, Value>) -> PortFuture<'static, f64> {
        let obj = self.0.clone();
        let usage = usage.clone();
        called::<Number>(host, "pricing.cost", move |py| {
            let usage = json_to_py(py, &Value::Object(usage))?;
            obj.bind(py).call_method1("cost", (usage,))
        })
        .map_ok(|n| n.0)
    }
}

// The spend admission --------------------------------------------------------

struct PyAdmission(Arc<Py<PyAny>>);

/// What the helper of [`ADMISSION_HELPER`] answered.
enum Reserved {
    Id(Option<String>),
    Refused(String, Option<f64>),
}

impl FromHost for Reserved {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        let tuple = value.cast::<PyTuple>()?;
        let tag: String = tuple.get_item(0)?.extract()?;
        if tag == "refused" {
            let message = tuple.get_item(1)?.str()?.to_string();
            let retry = tuple.get_item(2)?;
            let retry = if retry.is_none() {
                None
            } else {
                Some(retry.extract()?)
            };
            return Ok(Self::Refused(message, retry));
        }
        let id = tuple.get_item(1)?;
        Ok(Self::Id(if id.is_none() {
            None
        } else {
            Some(id.extract()?)
        }))
    }
}

/// A reserve call as the crate reads it: the host's exception as
/// `ReserveError::Failed`, a `SpendRefused` as `Refused`.
struct ReserveCall(PortFuture<'static, Reserved>);

impl Future for ReserveCall {
    type Output = Result<Option<String>, ReserveError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        match self.0.as_mut().poll(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Ok(Reserved::Id(id))) => Poll::Ready(Ok(id)),
            Poll::Ready(Ok(Reserved::Refused(message, retry))) => {
                Poll::Ready(Err(ReserveError::Refused(
                    protocore::providers::spend::SpendRefused::new(message, retry),
                )))
            }
            Poll::Ready(Err(error)) => Poll::Ready(Err(ReserveError::Failed(error))),
        }
    }
}

impl Interruptible for ReserveCall {
    fn interrupt(mut self: Pin<&mut Self>) {
        self.0.as_mut().interrupt();
    }
}

impl SpendAdmission for PyAdmission {
    fn reserve(
        &self,
        host: Host,
        estimate: SpendEstimate,
    ) -> CallbackFuture<'static, Option<String>, ReserveError> {
        let admission = self.0.clone();
        Box::pin(ReserveCall(awaited::<Reserved>(
            &host,
            "admission.reserve",
            move |py| {
                let estimate = spend_estimate(py, &estimate)?;
                let helper = py.import(ADMISSION_HELPER)?.getattr("reserve")?;
                helper.call1((admission.clone_ref(py), estimate))
            },
        )))
    }

    fn settle(
        &self,
        host: Host,
        reservation: String,
        settlement: SpendSettlement,
    ) -> PortFuture<'static, ()> {
        let admission = self.0.clone();
        awaited::<()>(&host, "admission.settle", move |py| {
            let settlement = spend_settlement(py, &settlement)?;
            admission
                .bind(py)
                .call_method1("settle", (reservation, settlement))
        })
    }

    fn release(
        &self,
        host: Host,
        reservation: String,
        outcome: SpendEnd,
        detail: String,
    ) -> PortFuture<'static, ()> {
        let admission = self.0.clone();
        // The release of a dropped stream is nobody's call in flight.
        if host.is_detached() {
            return detached::<()>(&host, "admission.release", move |py| {
                release_call(py, &admission, reservation, outcome, detail)
            });
        }
        awaited::<()>(&host, "admission.release", move |py| {
            release_call(py, &admission, reservation, outcome, detail)
        })
    }
}

/// `admission.release(reservation, outcome=..., detail=...)`.
fn release_call<'py>(
    py: Python<'py>,
    admission: &Py<PyAny>,
    reservation: String,
    outcome: SpendEnd,
    detail: String,
) -> PyResult<Bound<'py, PyAny>> {
    let end = py.import(SPEND_MODULE)?.getattr("SpendEnd")?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("outcome", end.call1((outcome.as_str(),))?)?;
    kwargs.set_item("detail", detail)?;
    admission
        .bind(py)
        .call_method("release", (reservation,), Some(&kwargs))
}

// The objects the callbacks are given ----------------------------------------

fn context(py: Python<'_>, context: &Option<LLMObservabilityContext>) -> PyResult<Py<PyAny>> {
    match context {
        Some(context) => wrap_model(py, LLM_MODULE, "LLMObservabilityContext", context),
        None => Ok(py.None()),
    }
}

fn map(py: Python<'_>, map: &Map<String, Value>) -> PyResult<Py<PyAny>> {
    json_to_py(py, &Value::Object(map.clone()))
}

fn spend_estimate<'py>(py: Python<'py>, e: &SpendEstimate) -> PyResult<Bound<'py, PyAny>> {
    let kwargs = PyDict::new(py);
    kwargs.set_item("endpoint", &e.endpoint)?;
    kwargs.set_item("model", &e.model)?;
    kwargs.set_item("purpose", &e.purpose)?;
    kwargs.set_item("prompt_tokens", e.prompt_tokens)?;
    kwargs.set_item("max_output_tokens", e.max_output_tokens)?;
    kwargs.set_item("cost_usd", e.cost_usd)?;
    kwargs.set_item("observability", context(py, &e.observability)?)?;
    py.import(SPEND_MODULE)?
        .getattr("SpendEstimate")?
        .call((), Some(&kwargs))
}

fn spend_settlement<'py>(py: Python<'py>, s: &SpendSettlement) -> PyResult<Bound<'py, PyAny>> {
    let kwargs = PyDict::new(py);
    kwargs.set_item("usage", map(py, &s.usage)?)?;
    kwargs.set_item("raw", map(py, &s.raw)?)?;
    kwargs.set_item("cost_usd", s.cost_usd)?;
    kwargs.set_item("complete", s.complete)?;
    kwargs.set_item("estimated", s.estimated)?;
    kwargs.set_item("finish_reason", s.finish_reason.as_deref())?;
    py.import(SPEND_MODULE)?
        .getattr("SpendSettlement")?
        .call((), Some(&kwargs))
}

fn usage_observation<'py>(py: Python<'py>, o: &UsageObservation) -> PyResult<Bound<'py, PyAny>> {
    let kwargs = PyDict::new(py);
    kwargs.set_item("endpoint", &o.endpoint)?;
    kwargs.set_item("model", &o.model)?;
    kwargs.set_item("purpose", o.purpose.as_str())?;
    kwargs.set_item("raw", map(py, &o.raw)?)?;
    kwargs.set_item("normalized", map(py, &o.normalized)?)?;
    kwargs.set_item("duration_seconds", o.duration_seconds)?;
    kwargs.set_item("observability", context(py, &o.observability)?)?;
    kwargs.set_item("estimated", o.estimated)?;
    py.import(PROVIDER_MODULE)?
        .getattr("UsageObservation")?
        .call((), Some(&kwargs))
}

fn failure_observation<'py>(
    py: Python<'py>,
    o: &FailureObservation,
) -> PyResult<Bound<'py, PyAny>> {
    let kwargs = PyDict::new(py);
    kwargs.set_item("endpoint", &o.endpoint)?;
    kwargs.set_item("model", &o.model)?;
    kwargs.set_item("status", o.status)?;
    let failure = match &o.failure {
        Some(failure) => wrap_model::<ProviderFailure>(py, LLM_MODULE, "ProviderFailure", failure)?,
        None => py.None(),
    };
    kwargs.set_item("failure", failure)?;
    kwargs.set_item("error", llm_error_to_py(py, &o.error).value(py))?;
    kwargs.set_item("body", &o.body)?;
    kwargs.set_item("headers", &o.headers)?;
    kwargs.set_item("observability", context(py, &o.observability)?)?;
    py.import(PROVIDER_MODULE)?
        .getattr("FailureObservation")?
        .call((), Some(&kwargs))
}

// The host's HTTP client ---------------------------------------------------------

/// `client=`: an `httpx.AsyncClient` of the caller's.
struct HostTransport(Arc<Py<PyAny>>);

fn pairs_of(py: Python<'_>, headers: &[(String, String)]) -> PyResult<Py<PyAny>> {
    Ok(
        pyo3::types::PyList::new(py, headers.iter().map(|(k, v)| (k.as_str(), v.as_str())))?
            .into_any()
            .unbind(),
    )
}

fn header_pairs(value: &Bound<'_, PyAny>) -> PyResult<Vec<(String, String)>> {
    value.extract()
}

impl Transport for HostTransport {
    fn post(
        &self,
        host: &Host,
        url: &str,
        body: Bytes,
        headers: &[(String, String)],
        limits: ReadLimits,
    ) -> PortFuture<'static, Posted> {
        let client = self.0.clone();
        let (url, headers) = (url.to_owned(), headers.to_vec());
        awaited::<PostedReply>(host, "client.post", move |py| {
            let helper = py.import(TRANSPORT_HELPER)?.getattr("post")?;
            helper.call1((
                client.clone_ref(py),
                url,
                PyBytes::new(py, &body),
                pairs_of(py, &headers)?,
                limits.response,
                limits.refusal,
            ))
        })
        .map_ok(|reply| reply.0)
    }

    fn open(
        &self,
        host: &Host,
        url: &str,
        body: Bytes,
        headers: &[(String, String)],
        limits: ReadLimits,
    ) -> PortFuture<'static, Box<dyn Opened>> {
        let client = self.0.clone();
        let (url, headers) = (url.to_owned(), headers.to_vec());
        awaited::<OpenedReply>(host, "client.send", move |py| {
            let helper = py.import(TRANSPORT_HELPER)?.getattr("open_stream")?;
            helper.call1((
                client.clone_ref(py),
                url,
                PyBytes::new(py, &body),
                pairs_of(py, &headers)?,
                limits.line,
                limits.refusal,
            ))
        })
        .map_ok(|reply| Box::new(reply.0) as Box<dyn Opened>)
    }
}

struct PostedReply(Posted);

impl FromHost for PostedReply {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        let (status, headers, body): (u16, Bound<'_, PyAny>, Bound<'_, PyAny>) = value.extract()?;
        Ok(Self(Posted {
            status,
            headers: header_pairs(&headers)?,
            body: Body::from_host(&body)?.0,
        }))
    }
}

/// A `Reply` of the helper module.
struct PyOpened {
    obj: Arc<Py<PyAny>>,
    status: u16,
    headers: Vec<(String, String)>,
}

struct OpenedReply(PyOpened);

impl FromHost for OpenedReply {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(Self(PyOpened {
            obj: Arc::new(value.clone().unbind()),
            status: value.getattr("status")?.extract()?,
            headers: header_pairs(&value.getattr("headers")?)?,
        }))
    }
}

/// A line of the helper's `Reply.line()`: the text, `None` at the end, or
/// `False` when the line passed its limit and the rest was not read.
struct Line(HostLine);

impl FromHost for Line {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(Self(if value.is_none() {
            HostLine::End
        } else if value.is_instance_of::<pyo3::types::PyBool>() {
            HostLine::PastLimit
        } else {
            HostLine::Line(value.extract()?)
        }))
    }
}

/// A body of the helper: the bytes, or `False` when it passed its limit.
struct Body(HostBody);

impl FromHost for Body {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        if value.is_instance_of::<pyo3::types::PyBool>() {
            return Ok(Self(HostBody::PastLimit));
        }
        Ok(Self(HostBody::Read(Bytes::from(
            value.cast::<PyBytes>()?.as_bytes().to_vec(),
        ))))
    }
}

impl Opened for PyOpened {
    fn status(&self) -> u16 {
        self.status
    }

    fn headers(&self) -> Vec<(String, String)> {
        self.headers.clone()
    }

    fn line(&self, host: &Host) -> PortFuture<'static, HostLine> {
        let obj = self.obj.clone();
        awaited::<Line>(host, "response.aiter_lines", move |py| {
            obj.bind(py).call_method0("line")
        })
        .map_ok(|line| line.0)
    }

    fn read(&self, host: &Host) -> PortFuture<'static, HostBody> {
        let obj = self.obj.clone();
        awaited::<Body>(host, "response.aread", move |py| {
            obj.bind(py).call_method0("read")
        })
        .map_ok(|body| body.0)
    }

    fn close(&self, host: &Host) -> PortFuture<'static, ()> {
        let obj = self.obj.clone();
        awaited::<()>(host, "response.aclose", move |py| {
            obj.bind(py).call_method0("close")
        })
    }
}
