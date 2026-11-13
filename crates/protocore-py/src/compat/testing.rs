// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The adapters' own test aids (feature `rt-testing`), none of them in a
//! release wheel:
//!
//! * `_TestEngine` - a stub engine: its ports in an `ArcSwap<Ports>`, a
//!   property per port whose setter classifies the object again and swaps
//!   it in, and a scripted turn that calls the ports through a `CallCx`
//!   read at each call, as the engine's turn will;
//! * `_TestNativeTransport` - a native class implementing a port
//!   (`McpTransport`), registered with the lane detector, that a Python
//!   subclass or a monkeypatch can override method by method.

use std::collections::VecDeque;
use std::sync::Arc;

use protocore::exec::lock::{Level, LevelLock};

use arc_swap::ArcSwap;
use futures::future::BoxFuture;
use protocore::exec::cancel::cancellable_task;
use protocore::ports::background::BackgroundTaskPool;
use protocore::ports::contract::{LLMRequest, LifecycleContext};
use protocore::ports::drive::{CallCx, DriveScope, PortStream};
use protocore::ports::hooks::LifecycleRegistry;
use protocore::ports::llm::{LlmProvider, StreamItem, UniformStream};
use protocore::ports::mcp::McpTransport;
use protocore::ports::policy::ResilienceClassifier;
use protocore::ports::prompts::PromptTemplateProvider;
use protocore::ports::stores::MemoryContentScanner;
use protocore::ports::{PortError, PortFuture, Ports, native};
use pyo3::exceptions::{PyRuntimeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyTuple};
use serde_json::{Map, Value, json};

use super::convert::ToHost;
use super::detect::{self, Lane, NativeClass, OverrideWatch};
use crate::rt::drive::{Drive, DriveResult, EventToPy, IntoPy, TurnBody, TurnFailure};
use crate::rt::turn_stream::TurnStream;

// ------------------------------------------------------- the native port

/// What the native transport did, in order.
struct NativeTransport {
    log: LevelLock<Vec<String>>,
    inbox: LevelLock<VecDeque<Map<String, Value>>>,
}

impl Default for NativeTransport {
    fn default() -> Self {
        Self {
            log: LevelLock::new(Level::Cell, Vec::new()),
            inbox: LevelLock::new(Level::Cell, VecDeque::new()),
        }
    }
}

impl NativeTransport {
    fn note(&self, what: String) {
        self.log.with(|log| log.push(what));
    }
}

impl McpTransport for NativeTransport {
    fn open<'a>(&'a self, _cx: &CallCx) -> PortFuture<'a, ()> {
        native(async move {
            self.note("open".into());
            Ok(())
        })
    }
    fn send<'a>(&'a self, _cx: &CallCx, message: Map<String, Value>) -> PortFuture<'a, ()> {
        native(async move {
            self.note(format!("send:{}", Value::Object(message.clone())));
            self.inbox.with(|inbox| inbox.push_back(message));
            Ok(())
        })
    }
    fn receive<'a>(&'a self, _cx: &CallCx) -> PortFuture<'a, Map<String, Value>> {
        native(async move {
            self.note("receive".into());
            Ok(self.inbox.with(VecDeque::pop_front).unwrap_or_default())
        })
    }
    fn negotiated(&self, _cx: &CallCx, protocol_version: &str) -> Result<(), PortError> {
        self.note(format!("negotiated:{protocol_version}"));
        Ok(())
    }
    fn close<'a>(&'a self, _cx: &CallCx) -> PortFuture<'a, ()> {
        native(async move {
            self.note("close".into());
            Ok(())
        })
    }
}

/// A native `McpTransport` (test aid).
#[pyclass(
    module = "protocore.native",
    name = "_TestNativeTransport",
    subclass,
    dict
)]
pub(crate) struct TestNativeTransport {
    inner: Arc<NativeTransport>,
    watch: Arc<OverrideWatch>,
}

#[pymethods]
impl TestNativeTransport {
    #[new]
    #[pyo3(signature = (*_args, **_kwargs))]
    fn new(_args: &Bound<'_, PyTuple>, _kwargs: Option<&Bound<'_, PyDict>>) -> Self {
        Self {
            inner: Arc::new(NativeTransport::default()),
            watch: Arc::new(OverrideWatch::default()),
        }
    }

    /// What the native implementation was asked, in order.
    fn native_log(&self) -> Vec<String> {
        self.inner.log.with(|l| l.clone())
    }

    // The port's methods as Python sees them: the descriptors the override
    // detector compares a subclass's against. Calling them from Python is
    // not what the tests do; they answer like the native port, synchronously.
    fn open(&self) {
        self.inner.note("open".into());
    }
    fn send(&self, message: Bound<'_, PyAny>) -> PyResult<()> {
        let m: Map<String, Value> = super::convert::FromHost::from_host(&message)?;
        self.inner.note(format!("send:{}", Value::Object(m)));
        Ok(())
    }
    fn receive(&self) {}
    fn negotiated(&self, protocol_version: &str) {
        self.inner.note(format!("negotiated:{protocol_version}"));
    }
    fn close(&self) {
        self.inner.note("close".into());
    }

    fn __setattr__(
        slf: &Bound<'_, Self>,
        name: &Bound<'_, PyAny>,
        value: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        generic_setattr(slf.as_any(), name, Some(value))?;
        slf.borrow().watch.touched();
        Ok(())
    }

    fn __delattr__(slf: &Bound<'_, Self>, name: &Bound<'_, PyAny>) -> PyResult<()> {
        generic_setattr(slf.as_any(), name, None)?;
        slf.borrow().watch.touched();
        Ok(())
    }
}

/// `object.__setattr__` / `object.__delattr__` (`value` `None`), which
/// Python refuses to apply to a class that defines its own `__setattr__`.
fn generic_setattr(
    obj: &Bound<'_, PyAny>,
    name: &Bound<'_, PyAny>,
    value: Option<&Bound<'_, PyAny>>,
) -> PyResult<()> {
    let value = value.map_or(std::ptr::null_mut(), Bound::as_ptr);
    // SAFETY: both pointers are live objects (or NULL for a deletion) held
    // by the caller for the duration of the call, with the GIL held.
    let rc = unsafe { pyo3::ffi::PyObject_GenericSetAttr(obj.as_ptr(), name.as_ptr(), value) };
    if rc == 0 {
        Ok(())
    } else {
        Err(PyErr::fetch(obj.py()))
    }
}

static TRANSPORT_CLASS: NativeClass = NativeClass {
    protocol: "protocore.mcp.session.McpTransport",
    class: |py| py.get_type::<TestNativeTransport>(),
    methods: detect::MCP_METHODS,
    native: |obj| {
        let this = obj.cast::<TestNativeTransport>().ok()?;
        let port: Arc<dyn McpTransport> = this.borrow().inner.clone();
        Some(Box::new(port))
    },
    watch: |obj| {
        let this = obj.cast::<TestNativeTransport>().ok()?;
        Some(this.borrow().watch.clone())
    },
};

// ---------------------------------------------------------- the stub engine

/// Ports the stub keeps outside `Ports`.
#[derive(Clone, Default)]
struct Extras {
    mcp: Option<Arc<dyn McpTransport>>,
    prompts: Option<Arc<dyn PromptTemplateProvider>>,
    scanner: Option<Arc<dyn MemoryContentScanner>>,
    resilience: Option<Arc<dyn ResilienceClassifier>>,
    pool: Option<Arc<dyn BackgroundTaskPool>>,
    lifecycle: Option<Arc<dyn LifecycleRegistry>>,
}

/// A stub engine over an `ArcSwap<Ports>` (test aid).
#[pyclass(module = "protocore.native", name = "_TestEngine")]
pub(crate) struct TestEngine {
    ports: Arc<ArcSwap<Ports>>,
    extras: Arc<ArcSwap<Extras>>,
    /// The Python object behind each slot, and the lane it took.
    objects: Py<PyDict>,
    lanes: Py<PyDict>,
}

const SLOTS: &[&str] = &[
    "llm",
    "tools",
    "events",
    "hooks",
    "skills",
    "blobs",
    "mcp",
    "prompts",
    "scanner",
    "resilience",
    "pool",
    "lifecycle",
];

impl TestEngine {
    fn put(&self, py: Python<'_>, slot: &str, obj: &Bound<'_, PyAny>) -> PyResult<()> {
        let lane = match slot {
            "llm" => {
                let p: Arc<dyn LlmProvider> = detect::llm_provider(obj);
                self.ports.rcu(|cur| Arc::new(cur.with_llm(p.clone())));
                Lane::Compat
            }
            "tools" => {
                let p = detect::tool_registry(obj);
                self.ports.rcu(|cur| {
                    let mut n = (**cur).clone();
                    n.tools = p.clone();
                    n
                });
                Lane::Compat
            }
            "events" => {
                let p = detect::event_stream(obj);
                self.ports.rcu(|cur| {
                    let mut n = (**cur).clone();
                    n.events = p.clone();
                    n
                });
                Lane::Compat
            }
            "hooks" => {
                let p = detect::hook_manager(obj);
                self.ports.rcu(|cur| {
                    let mut n = (**cur).clone();
                    n.hooks = p.clone();
                    n
                });
                Lane::Compat
            }
            "skills" => {
                let p = detect::skill_store(obj);
                self.ports.rcu(|cur| {
                    let mut n = (**cur).clone();
                    n.skills = p.clone();
                    n
                });
                Lane::Compat
            }
            "blobs" => {
                let p = detect::blob_store(obj);
                self.ports.rcu(|cur| {
                    let mut n = (**cur).clone();
                    n.blobs = p.clone();
                    n
                });
                Lane::Compat
            }
            "mcp" => {
                let (p, lane) = detect::mcp_transport(obj);
                self.extras.rcu(|cur| {
                    let mut n = (**cur).clone();
                    n.mcp = Some(p.clone());
                    n
                });
                lane
            }
            "lifecycle" => {
                let p = detect::lifecycle_registry(obj);
                self.extras.rcu(|cur| {
                    let mut n = (**cur).clone();
                    n.lifecycle = Some(p.clone());
                    n
                });
                Lane::Compat
            }
            "prompts" => {
                let (p, lane) = detect::prompt_provider(obj);
                self.extras.rcu(|cur| {
                    let mut n = (**cur).clone();
                    n.prompts = Some(p.clone());
                    n
                });
                lane
            }
            "scanner" => {
                let p = detect::memory_content_scanner(obj);
                self.extras.rcu(|cur| {
                    let mut n = (**cur).clone();
                    n.scanner = Some(p.clone());
                    n
                });
                Lane::Compat
            }
            "resilience" => {
                let p = detect::resilience_classifier(obj);
                self.extras.rcu(|cur| {
                    let mut n = (**cur).clone();
                    n.resilience = Some(p.clone());
                    n
                });
                Lane::Compat
            }
            "pool" => {
                let p = detect::background_pool(obj);
                self.extras.rcu(|cur| {
                    let mut n = (**cur).clone();
                    n.pool = Some(p.clone());
                    n
                });
                Lane::Compat
            }
            other => return Err(PyValueError::new_err(format!("no port {other}"))),
        };
        self.objects.bind(py).set_item(slot, obj)?;
        self.lanes.bind(py).set_item(slot, lane.as_str())?;
        Ok(())
    }
}

#[pymethods]
impl TestEngine {
    #[new]
    fn new(
        py: Python<'_>,
        llm: Bound<'_, PyAny>,
        tools: Bound<'_, PyAny>,
        events: Bound<'_, PyAny>,
        hooks: Bound<'_, PyAny>,
        skills: Bound<'_, PyAny>,
        blobs: Bound<'_, PyAny>,
    ) -> PyResult<Self> {
        let ports = Ports::new(
            detect::llm_provider(&llm),
            detect::tool_registry(&tools),
            detect::event_stream(&events),
            detect::hook_manager(&hooks),
            detect::skill_store(&skills),
            detect::blob_store(&blobs),
        );
        let objects = PyDict::new(py);
        let lanes = PyDict::new(py);
        for (k, v) in [
            ("llm", &llm),
            ("tools", &tools),
            ("events", &events),
            ("hooks", &hooks),
            ("skills", &skills),
            ("blobs", &blobs),
        ] {
            objects.set_item(k, v)?;
            lanes.set_item(k, "compat")?;
        }
        Ok(Self {
            ports: Arc::new(ArcSwap::from_pointee(ports)),
            extras: Arc::new(ArcSwap::from_pointee(Extras::default())),
            objects: objects.unbind(),
            lanes: lanes.unbind(),
        })
    }

    /// The object behind `slot` - the one that was put there.
    fn get(&self, py: Python<'_>, slot: &str) -> PyResult<Py<PyAny>> {
        Ok(self
            .objects
            .bind(py)
            .get_item(slot)?
            .map(Bound::unbind)
            .unwrap_or_else(|| py.None()))
    }

    /// Assign `obj` to `slot` (`engine.<slot> = obj`): classified again and
    /// swapped in; a running turn sees it at its next call.
    fn set(&self, py: Python<'_>, slot: &str, obj: Bound<'_, PyAny>) -> PyResult<()> {
        self.put(py, slot, &obj)
    }

    /// The lane `slot` took.
    fn lane(&self, py: Python<'_>, slot: &str) -> PyResult<Py<PyAny>> {
        Ok(self
            .lanes
            .bind(py)
            .get_item(slot)?
            .map(Bound::unbind)
            .unwrap_or_else(|| py.None()))
    }

    #[classattr]
    fn slots() -> Vec<&'static str> {
        SLOTS.to_vec()
    }

    /// A native turn running `script` against the ports.
    fn open_turn(&self, py: Python<'_>, script: Bound<'_, PyAny>) -> PyResult<TurnStream> {
        let ops = parse(py, &script)?;
        Ok(TurnStream::new(Box::new(EngineTurn {
            ports: self.ports.clone(),
            extras: self.extras.clone(),
            ops,
        })))
    }
}

// ---------------------------------------------------------- the stub turn

enum Op {
    Emit(Value),
    Exists(String),
    CountTokens(String),
    Render(String),
    Scan(String),
    Mcp(String, Value),
    BlobStream {
        reference: String,
        take: Option<usize>,
    },
    LlmStream {
        take: Option<usize>,
    },
    Classify(String),
    Pool(String, String),
    /// `registry.registrations(point)`: each registration as a list.
    Registrations(Option<String>),
    /// `registry.around(context, next_)` at `run_start` with this payload,
    /// over a native `next_` that counts its calls and marks `ran` in the
    /// payload it was given; the answer is the outcome and the count.
    Around(Map<String, Value>),
}

fn parse(_py: Python<'_>, script: &Bound<'_, PyAny>) -> PyResult<Vec<Op>> {
    let mut ops = Vec::new();
    for item in script.try_iter()? {
        let item = item?;
        let tuple = item.cast::<PyTuple>()?;
        let name: String = tuple.get_item(0)?.extract()?;
        let arg = |i: usize| -> PyResult<Bound<'_, PyAny>> { tuple.get_item(i) };
        let take_text = |i: usize| -> PyResult<Option<String>> {
            if tuple.len() > i {
                arg(i)?.extract()
            } else {
                Ok(None)
            }
        };
        let take = |i: usize| -> PyResult<Option<usize>> {
            if tuple.len() > i {
                arg(i)?.extract()
            } else {
                Ok(None)
            }
        };
        ops.push(match name.as_str() {
            "emit" => Op::Emit(super::convert::FromHost::from_host(&arg(1)?)?),
            "exists" => Op::Exists(arg(1)?.extract()?),
            "count_tokens" => Op::CountTokens(arg(1)?.extract()?),
            "render" => Op::Render(arg(1)?.extract()?),
            "scan" => Op::Scan(arg(1)?.extract()?),
            "mcp" => Op::Mcp(
                arg(1)?.extract()?,
                if tuple.len() > 2 {
                    super::convert::FromHost::from_host(&arg(2)?)?
                } else {
                    Value::Null
                },
            ),
            "blob_stream" => Op::BlobStream {
                reference: arg(1)?.extract()?,
                take: take(2)?,
            },
            "llm_stream" => Op::LlmStream { take: take(1)? },
            "classify" => Op::Classify(arg(1)?.extract()?),
            "pool" => Op::Pool(arg(1)?.extract()?, arg(2)?.extract()?),
            "registrations" => Op::Registrations(take_text(1)?),
            "around" => Op::Around(super::convert::FromHost::from_host(&arg(1)?)?),
            other => return Err(PyValueError::new_err(format!("unknown op {other}"))),
        });
    }
    Ok(ops)
}

/// A JSON value handed to the consumer as an event.
struct Out(Value);

impl IntoPy for Out {
    fn into_py(self: Box<Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.0.to_host(py)
    }
}

/// Bytes handed to the consumer as an event.
struct OutBytes(Vec<u8>);

impl IntoPy for OutBytes {
    fn into_py(self: Box<Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.0.to_host(py)
    }
}

struct EngineTurn {
    ports: Arc<ArcSwap<Ports>>,
    extras: Arc<ArcSwap<Extras>>,
    ops: Vec<Op>,
}

fn emit_failure(drive: &Drive) -> TurnFailure {
    if drive
        .refuse_events
        .load(std::sync::atomic::Ordering::Acquire)
    {
        TurnFailure::Cancelled
    } else {
        TurnFailure::Closed
    }
}

async fn emit(drive: &Drive, value: Box<dyn IntoPy>) -> Result<(), TurnFailure> {
    drive
        .emit_value(value)
        .await
        .map_err(|_| emit_failure(drive))
}

async fn wait<T>(cx: &CallCx, fut: PortFuture<'_, T>) -> Result<T, TurnFailure> {
    match cancellable_task(cx.cancel(), fut).await {
        Ok(out) => out.map_err(TurnFailure::from),
        Err(_) => Err(TurnFailure::Cancelled),
    }
}

fn missing(what: &'static str) -> TurnFailure {
    TurnFailure::Raise(Box::new(move |_py| {
        PyRuntimeError::new_err(format!("the stub engine has no {what}"))
    }))
}

/// `async for` over a stream, `aclose()` in its `finally`.
async fn drain<T, S: PortStream<T> + ?Sized>(
    cx: &CallCx,
    drive: &Drive,
    stream: &mut S,
    take: Option<usize>,
    out: fn(T) -> Box<dyn IntoPy>,
) -> Result<(), TurnFailure> {
    let mut n = 0usize;
    let mut result = Ok(());
    while take.is_none_or(|t| n < t) {
        match wait(cx, stream.next(cx)).await {
            Ok(Some(item)) => {
                if let Err(e) = emit(drive, out(item)).await {
                    result = Err(e);
                    break;
                }
                n += 1;
            }
            Ok(None) => break,
            Err(e) => {
                result = Err(e);
                break;
            }
        }
    }
    let closed = wait(cx, stream.aclose(cx)).await;
    result?;
    closed?;
    emit(drive, Box::new(Out(json!("closed")))).await
}

async fn run_op(cx: &CallCx, drive: &Drive, op: &Op, extras: &Extras) -> Result<(), TurnFailure> {
    match op {
        Op::Emit(v) => emit(drive, Box::new(Out(v.clone()))).await,
        Op::Exists(reference) => {
            let blobs = cx.ports().blobs.clone();
            let v = wait(cx, blobs.exists(cx, cx.tenant_id(), reference)).await?;
            emit(drive, Box::new(Out(json!(v)))).await
        }
        Op::CountTokens(text) => {
            let llm = cx.ports().llm.clone();
            let v = llm.count_tokens(cx, text, None)?;
            emit(drive, Box::new(Out(json!(v)))).await
        }
        Op::Render(name) => {
            let p = extras.prompts.clone().ok_or_else(|| missing("prompts"))?;
            let v = p.render(cx, name, None)?;
            emit(drive, Box::new(Out(json!(v)))).await
        }
        Op::Scan(text) => {
            let p = extras.scanner.clone().ok_or_else(|| missing("scanner"))?;
            let v = p.scan(cx, text)?;
            emit(drive, Box::new(Out(json!(v)))).await
        }
        Op::Mcp(method, arg) => {
            let p = extras.mcp.clone().ok_or_else(|| missing("mcp"))?;
            let v = match method.as_str() {
                "open" => wait(cx, p.open(cx)).await.map(|()| Value::Null)?,
                "close" => wait(cx, p.close(cx)).await.map(|()| Value::Null)?,
                "receive" => Value::Object(wait(cx, p.receive(cx)).await?),
                "send" => {
                    let m = arg.as_object().cloned().unwrap_or_default();
                    wait(cx, p.send(cx, m)).await.map(|()| Value::Null)?
                }
                "negotiated" => p
                    .negotiated(cx, arg.as_str().unwrap_or(""))
                    .map(|()| Value::Null)?,
                _ => return Err(missing("such mcp method")),
            };
            emit(drive, Box::new(Out(v))).await
        }
        Op::Classify(message) => {
            let p = extras
                .resilience
                .clone()
                .ok_or_else(|| missing("resilience"))?;
            let v = p.classify_error_text(cx, message, None)?;
            emit(drive, Box::new(Out(json!(v.map(|c| c.as_str()))))).await
        }
        Op::Pool(method, session) => {
            let p = extras.pool.clone().ok_or_else(|| missing("pool"))?;
            let v = match method.as_str() {
                "mark" => p.mark_session_attached(cx, session).map(|()| Value::Null)?,
                "ensure" => json!(wait(cx, p.ensure_session_attached(cx, session)).await?),
                "drain" => json!(p.drain_wakes(cx, session)?),
                "list" => {
                    let views = p.list(cx, session)?;
                    json!(
                        views
                            .iter()
                            .map(|v| json!([v.id(), v.status(), v.kind(), v.label()]))
                            .collect::<Vec<_>>()
                    )
                }
                _ => return Err(missing("such pool method")),
            };
            emit(drive, Box::new(Out(v))).await
        }
        Op::Registrations(point) => {
            let p = extras
                .lifecycle
                .clone()
                .ok_or_else(|| missing("lifecycle"))?;
            let point = point.as_deref().and_then(|text| text.parse().ok());
            let found = p.registrations(cx, point.as_ref())?;
            let rows: Vec<Value> = found
                .iter()
                .map(|r| {
                    json!([
                        r.owner,
                        r.kind.as_str(),
                        r.point.as_str(),
                        r.priority,
                        r.seq,
                        r.timeout_s,
                        r.scope.run_id,
                    ])
                })
                .collect();
            emit(drive, Box::new(Out(Value::Array(rows)))).await
        }
        Op::Around(payload) => {
            let p = extras
                .lifecycle
                .clone()
                .ok_or_else(|| missing("lifecycle"))?;
            let mut context =
                LifecycleContext::new(protocore::ports::contract::HookEvent::RunStart);
            context.payload = payload.clone();
            let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let counted = calls.clone();
            let next: protocore::ports::hooks::AroundNext =
                Arc::new(move |ctx: LifecycleContext| {
                    counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Box::pin(async move {
                        let mut seen = ctx.payload.clone();
                        seen.insert("ran".into(), Value::Bool(true));
                        let outcome = protocore::ports::contract::LifecycleOutcome {
                            payload: seen,
                            ..Default::default()
                        };
                        Ok(serde_json::to_value(outcome).unwrap_or(Value::Null))
                    })
                });
            let outcome = wait(cx, p.around(cx, context, next)).await?;
            let answer = json!({
                "outcome": serde_json::to_value(outcome).unwrap_or(Value::Null),
                "next_calls": calls.load(std::sync::atomic::Ordering::SeqCst),
            });
            emit(drive, Box::new(Out(answer))).await
        }
        Op::BlobStream { reference, take } => {
            let blobs = cx.ports().blobs.clone();
            let mut stream = blobs.get_stream(cx, cx.tenant_id(), reference)?;
            drain(cx, drive, &mut *stream, *take, |b| Box::new(OutBytes(b))).await
        }
        Op::LlmStream { take } => {
            let llm = cx.ports().llm.clone();
            let request = LLMRequest::new("stub-model", Vec::new());
            let stream = wait(cx, llm.stream_with_tools(cx, request)).await?;
            let mut uniform = UniformStream::new(stream);
            let mut n = 0usize;
            let mut result = Ok(());
            while take.is_none_or(|t| n < t) {
                match uniform.next(cx).await {
                    Ok(Some(item)) => {
                        let v = match item {
                            StreamItem::Delta(d) => {
                                json!(["delta", serde_json::to_value(d).unwrap_or(Value::Null)])
                            }
                            StreamItem::Event(e) => {
                                json!(["event", serde_json::to_value(e).unwrap_or(Value::Null)])
                            }
                        };
                        if let Err(e) = emit(drive, Box::new(Out(v))).await {
                            result = Err(e);
                            break;
                        }
                        n += 1;
                    }
                    Ok(None) => break,
                    Err(e) => {
                        result = Err(TurnFailure::from(e));
                        break;
                    }
                }
            }
            let closed = uniform.aclose(cx).await;
            result?;
            closed?;
            emit(drive, Box::new(Out(json!("closed")))).await
        }
    }
}

impl TurnBody for EngineTurn {
    fn events(&self) -> EventToPy {
        |_py, _ev| {
            Err(PyRuntimeError::new_err(
                "the stub engine emits no TurnEvent",
            ))
        }
    }

    fn run(self: Box<Self>, drive: Drive) -> BoxFuture<'static, DriveResult> {
        let this = *self;
        Box::pin(async move {
            let scope: Arc<dyn DriveScope> = drive.clone();
            let cx = CallCx::new(
                scope,
                this.ports.clone(),
                drive.id(),
                "run-stub",
                "tenant-stub",
            );
            for op in &this.ops {
                // Read at each op, as the engine reads its attributes.
                let extras = this.extras.load_full();
                run_op(&cx, &drive, op, &extras).await?;
            }
            Ok(None)
        })
    }
}

/// Make `obj` the port of `protocol` and say which lane it took.
#[pyfunction]
fn _classify(protocol: &str, obj: Bound<'_, PyAny>) -> PyResult<&'static str> {
    detect::classify(protocol, &obj)
        .map(|(_, lane)| lane.as_str())
        .ok_or_else(|| PyValueError::new_err(format!("{protocol} is not a port")))
}

/// The crate's `ToolPermissionDecision` read off `decision` and handed back
/// as the facade's class (what a host policy's answer goes through).
#[pyfunction]
fn _permission_decision_roundtrip(
    py: Python<'_>,
    decision: Bound<'_, PyAny>,
) -> PyResult<Py<PyAny>> {
    use super::convert::FromHost;
    let read = protocore::ports::contract::ToolPermissionDecision::from_host(&decision)?;
    read.to_host(py)
}

pub(crate) fn register(ns: &Bound<'_, PyModule>) -> PyResult<()> {
    ns.add_function(wrap_pyfunction!(_classify, ns)?)?;
    ns.add_function(wrap_pyfunction!(_permission_decision_roundtrip, ns)?)?;
    ns.add_class::<TestEngine>()?;
    ns.add_class::<TestNativeTransport>()?;
    detect::register_native(&TRANSPORT_CLASS);
    Ok(())
}
