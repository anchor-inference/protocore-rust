// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `InMemoryRequestManifestSink` and `ReplayLLMProvider`
//! (`tests_support/adapters.py:2244-2455`).
//!
//! The sink keeps every manifest in call order and puts the bodies too
//! large to inline into a blob store; the replay provider serves a recorded
//! run's events back in order and refuses a request whose digest is not the
//! one recorded for that position. Manifests, digests (`request_digest`),
//! events and responses are the contract's - the types area's; the order,
//! the matching and the folding of a stream into a response are here.

use protocore::exec::lock::{Level, LevelLock};
use pyo3::exceptions::{PyKeyError, PyStopAsyncIteration, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict, PyList, PyTuple, PyType};

use super::asyncdef::{AsyncMethod, Kind};
use super::llm::{MODULE, ready};
use super::then::{Next, coroutine};

/// The tenant of blob puts for a manifest without a correlation identity.
pub(crate) const REPLAY_TENANT: &str = "replay";
/// The characters of a digest a refusal quotes.
const DIGEST_SHOWN: usize = 16;

fn arg<'py>(a: &Bound<'py, PyDict>, name: &str) -> PyResult<Bound<'py, PyAny>> {
    a.get_item(name)?
        .ok_or_else(|| PyTypeError::new_err(format!("missing argument {name:?}")))
}

/// `manifest.identity.get("tenant_id") or _REPLAY_TENANT`.
fn tenant_of(manifest: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let py = manifest.py();
    let tenant = manifest
        .getattr("identity")?
        .call_method1("get", ("tenant_id",))?;
    Ok(if tenant.is_truthy()? {
        tenant.unbind()
    } else {
        REPLAY_TENANT.into_pyobject(py)?.into_any().unbind()
    })
}

// Sink ----------------------------------------------------------------------

#[derive(Default)]
struct Recorded {
    manifests: Vec<Py<PyAny>>,
    by_id: indexmap::IndexMap<String, Py<PyAny>>,
}

crate::gc::trace_fields!(Recorded { manifests, by_id });

/// `InMemoryRequestManifestSink(blobs=None)`.
#[pyclass(
    module = "protocore.tests_support.adapters",
    name = "InMemoryRequestManifestSink",
    subclass,
    dict,
    weakref,
    frozen
)]
pub(crate) struct PyInMemoryRequestManifestSink {
    blobs: LevelLock<Py<PyAny>>,
    recorded: LevelLock<Recorded>,
}

crate::gc::gc_class!(PyInMemoryRequestManifestSink {
    traverse: [blobs, recorded],
    clear_shared: [recorded]
});

#[pymethods]
impl PyInMemoryRequestManifestSink {
    /// The object before `__init__`: the arguments are `__init__`'s, as a
    /// Python class with only `__init__` takes them, so a subclass may give
    /// its own and pass the sink's through `super().__init__(blobs)`.
    #[new]
    #[pyo3(signature = (*_args, **_kwargs))]
    fn new(
        py: Python<'_>,
        _args: &Bound<'_, PyTuple>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> Self {
        Self {
            blobs: LevelLock::new(Level::Cell, py.None()),
            recorded: LevelLock::new(Level::Cell, Recorded::default()),
        }
    }

    /// `__init__(self, blobs=None)`: the store the oversized bodies go to (a
    /// fresh `InMemoryBlobStore` when none is given), and nothing recorded.
    #[pyo3(signature = (blobs = None))]
    fn __init__(&self, py: Python<'_>, blobs: Option<Py<PyAny>>) -> PyResult<()> {
        let blobs = match blobs {
            Some(blobs) if !blobs.is_none(py) => blobs,
            _ => py
                .import(MODULE)?
                .getattr("InMemoryBlobStore")?
                .call0()?
                .unbind(),
        };
        self.blobs.with(|b| *b = blobs);
        self.recorded.with(|r| *r = Recorded::default());
        Ok(())
    }

    #[getter]
    fn blobs(&self, py: Python<'_>) -> Py<PyAny> {
        self.blobs.with(|b| b.clone_ref(py))
    }

    #[setter]
    fn set_blobs(&self, blobs: Py<PyAny>) {
        self.blobs.with(|b| *b = blobs);
    }

    #[getter]
    fn manifests<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(
            py,
            self.recorded.with(|r| {
                r.manifests
                    .iter()
                    .map(|m| m.clone_ref(py))
                    .collect::<Vec<_>>()
            }),
        )
    }

    #[getter]
    fn request_digests<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        let manifests = self.recorded.with(|r| {
            r.manifests
                .iter()
                .map(|m| m.clone_ref(py))
                .collect::<Vec<_>>()
        });
        let digests = manifests
            .iter()
            .map(|m| m.bind(py).getattr("request_sha256"))
            .collect::<PyResult<Vec<_>>>()?;
        PyTuple::new(py, digests)
    }

    fn get(&self, py: Python<'_>, manifest_id: &str) -> PyResult<Py<PyAny>> {
        self.recorded
            .with(|r| r.by_id.get(manifest_id).map(|m| m.clone_ref(py)))
            .ok_or_else(|| PyKeyError::new_err(manifest_id.to_owned()))
    }
}

fn sink_of(i: &Bound<'_, PyAny>) -> PyResult<Py<PyInMemoryRequestManifestSink>> {
    Ok(i.cast::<PyInMemoryRequestManifestSink>()?.clone().unbind())
}

fn sink_body_of(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let sink = sink_of(i)?;
    let manifest = arg(a, "manifest")?.unbind();
    let slot: String = arg(a, "slot")?.extract()?;
    coroutine(i.py(), "InMemoryRequestManifestSink.body_of", move |py| {
        let manifest = manifest.bind(py);
        let value = manifest.getattr(slot.as_str())?;
        let inline = value.getattr("inline")?;
        if !inline.is_none() {
            let text: String = inline.extract()?;
            return Next::done(PyBytes::new(py, text.as_bytes()).into_any().unbind());
        }
        let blob_ref = value.getattr("blob_ref")?;
        if blob_ref.is_none() {
            return Err(PyKeyError::new_err(format!(
                "{slot} is neither inline nor stored"
            )));
        }
        let blobs = sink.get().blobs.with(|b| b.clone_ref(py));
        let reading = blobs
            .bind(py)
            .call_method1("get", (tenant_of(manifest)?, blob_ref))?;
        Ok(Next::then(reading, |_py, outcome| Next::done(outcome?)))
    })
}

/// The rest of `record_request_manifest`: put each body in turn, then keep
/// the manifest with the refs.
fn put_each(
    py: Python<'_>,
    sink: Py<PyInMemoryRequestManifestSink>,
    manifest: Py<PyAny>,
    manifest_id: String,
    tenant: Py<PyAny>,
    mut pending: std::vec::IntoIter<(Py<PyAny>, Py<PyAny>)>,
    refs: Py<PyDict>,
) -> PyResult<Next> {
    if let Some((slot, body)) = pending.next() {
        let blobs = sink.get().blobs.with(|b| b.clone_ref(py));
        let kwargs = PyDict::new(py);
        kwargs.set_item("content_type", "application/json")?;
        let putting = blobs
            .bind(py)
            .call_method("put", (tenant.bind(py), body), Some(&kwargs))?;
        return Ok(Next::then(putting, move |py, stored| {
            refs.bind(py)
                .set_item(slot, stored?.bind(py).getattr("ref")?)?;
            put_each(py, sink, manifest, manifest_id, tenant, pending, refs)
        }));
    }
    let kept = if refs.bind(py).is_truthy()? {
        manifest
            .bind(py)
            .call_method1("with_blob_refs", (refs.bind(py),))?
    } else {
        manifest.bind(py).clone()
    };
    let kept_id: String = kept.getattr("manifest_id")?.extract()?;
    if kept_id != manifest_id {
        return Err(PyValueError::new_err(format!(
            "storing the bodies moved the manifest id from {manifest_id} to {kept_id}"
        )));
    }
    let kept = kept.unbind();
    sink.get().recorded.with(|r| {
        r.manifests.push(kept.clone_ref(py));
        r.by_id.insert(manifest_id, kept);
    });
    Next::done(py.None())
}

fn sink_record(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let sink = sink_of(i)?;
    let manifest = arg(a, "manifest")?.unbind();
    let manifest_id: String = arg(a, "manifest_id")?.extract()?;
    let bodies = arg(a, "bodies")?.unbind();
    coroutine(
        i.py(),
        "InMemoryRequestManifestSink.record_request_manifest",
        move |py| {
            let tenant = tenant_of(manifest.bind(py))?;
            let mut items = Vec::new();
            for item in bodies.bind(py).call_method0("items")?.try_iter()? {
                let (slot, body): (Bound<'_, PyAny>, Bound<'_, PyAny>) = item?.extract()?;
                items.push((slot.unbind(), body.unbind()));
            }
            put_each(
                py,
                sink,
                manifest,
                manifest_id,
                tenant,
                items.into_iter(),
                PyDict::new(py).unbind(),
            )
        },
    )
}

// Replay ----------------------------------------------------------------------

#[derive(Default)]
struct Replay {
    recording: Vec<(String, Py<PyAny>)>,
    position: usize,
    calls: Vec<Py<PyAny>>,
}

crate::gc::trace_fields!(Replay { recording, calls });

/// `ReplayLLMProvider(recording)`.
#[pyclass(
    module = "protocore.tests_support.adapters",
    name = "ReplayLLMProvider",
    subclass,
    dict,
    weakref,
    frozen
)]
pub(crate) struct PyReplayLLMProvider {
    state: LevelLock<Replay>,
}

crate::gc::gc_class!(PyReplayLLMProvider {
    traverse: [state],
    clear_shared: [state]
});

fn mismatch(py: Python<'_>, message: String) -> PyErr {
    match py
        .import(MODULE)
        .and_then(|m| m.getattr("ReplayMismatchError"))
        .and_then(|c| c.call1((message,)))
    {
        Ok(error) => PyErr::from_value(error),
        Err(error) => error,
    }
}

fn shown(digest: &str) -> &str {
    let end = digest
        .char_indices()
        .nth(DIGEST_SHOWN)
        .map_or(digest.len(), |(i, _)| i);
    &digest[..end]
}

impl PyReplayLLMProvider {
    /// `_next(request)`: the recorded events for this position, or a
    /// mismatch.
    fn next_events(&self, py: Python<'_>, request: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let digest: String = py
            .import("protocore.contracts.observability")?
            .getattr("request_digest")?
            .call1((request,))?
            .extract()?;
        let found = self.state.with(|s| {
            if s.position >= s.recording.len() {
                return Err(s.recording.len());
            }
            let (expected, events) = &s.recording[s.position];
            Ok((s.position, expected.clone(), events.clone_ref(py)))
        });
        let (position, expected, events) = match found {
            Err(len) => {
                return Err(mismatch(
                    py,
                    format!(
                        "the recording holds {len} call(s) and the run is making another one (digest {})",
                        shown(&digest)
                    ),
                ));
            }
            Ok(found) => found,
        };
        if digest != expected {
            return Err(mismatch(
                py,
                format!(
                    "call {position} of the recording was made with request {} and this run is making {}: the request assembly has changed, so the recorded answer is an answer to a different question",
                    shown(&expected),
                    shown(&digest)
                ),
            ));
        }
        let request = request.clone().unbind();
        self.state.with(|s| {
            s.position += 1;
            s.calls.push(request);
        });
        Ok(events)
    }
}

#[pymethods]
impl PyReplayLLMProvider {
    #[new]
    fn new(recording: &Bound<'_, PyAny>) -> PyResult<Self> {
        let mut rows = Vec::new();
        for item in recording.try_iter()? {
            let (digest, events): (String, Bound<'_, PyAny>) = item?.extract()?;
            rows.push((digest, events.unbind()));
        }
        Ok(Self {
            state: LevelLock::new(
                Level::Cell,
                Replay {
                    recording: rows,
                    ..Replay::default()
                },
            ),
        })
    }

    #[classmethod]
    fn from_recording<'py>(
        cls: &Bound<'py, PyType>,
        recording: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        cls.call1((recording,))
    }

    #[classmethod]
    fn from_sink<'py>(
        cls: &Bound<'py, PyType>,
        sink: &Bound<'py, PyAny>,
        streams: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = cls.py();
        let manifests = sink.getattr("manifests")?.len()?;
        let streams: Vec<Bound<'_, PyAny>> = streams.try_iter()?.collect::<PyResult<_>>()?;
        if streams.len() != manifests {
            return Err(PyValueError::new_err(format!(
                "{manifests} manifest(s) recorded but {} stream(s) supplied; a replay needs one answer per request",
                streams.len()
            )));
        }
        let digests: Vec<Bound<'_, PyAny>> = sink
            .getattr("request_digests")?
            .try_iter()?
            .collect::<PyResult<_>>()?;
        let pairs = digests
            .into_iter()
            .zip(streams)
            .map(|(d, s)| PyTuple::new(py, [d, s]))
            .collect::<PyResult<Vec<_>>>()?;
        cls.call1((PyList::new(py, pairs)?,))
    }

    #[getter]
    fn calls<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(
            py,
            self.state
                .with(|s| s.calls.iter().map(|c| c.clone_ref(py)).collect::<Vec<_>>()),
        )
    }

    #[getter]
    fn exhausted(&self) -> bool {
        self.state.with(|s| s.position >= s.recording.len())
    }

    #[pyo3(signature = (text, model = None))]
    fn count_tokens(&self, text: &str, model: Option<Bound<'_, PyAny>>) -> i64 {
        let _ = model;
        protocore::tests_support::adapters::InMemoryLLMProvider::count_tokens(text)
    }
}

/// `_response_from_events(events)`: the text deltas joined, the last stop
/// reason, as one response.
#[pyfunction]
fn _response_from_events<'py>(events: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let py = events.py();
    let types = py.import("protocore.contracts.types")?;
    let mut text = String::new();
    let mut stop_reason = types.getattr("StopReason")?.getattr("end_turn")?;
    for event in events.try_iter()? {
        let event = event?;
        let name: String = event.getattr("name")?.extract()?;
        let payload = event.getattr("payload")?;
        if name == "content_block_delta" {
            let piece = payload.call_method1("get", ("text",))?;
            if let Ok(piece) = piece.cast::<pyo3::types::PyString>() {
                text.push_str(piece.to_str()?);
            }
        } else if name == "message_stop" {
            let raw = payload.call_method1("get", ("stop_reason",))?;
            if raw.is_instance_of::<pyo3::types::PyString>() {
                stop_reason = types.getattr("StopReason")?.call1((raw,))?;
            }
        }
    }
    let blocks = PyList::empty(py);
    if !text.is_empty() {
        let kwargs = PyDict::new(py);
        kwargs.set_item("text", &text)?;
        blocks.append(types.getattr("TextBlock")?.call((), Some(&kwargs))?)?;
    }
    let kwargs = PyDict::new(py);
    kwargs.set_item("role", types.getattr("MessageRole")?.getattr("assistant")?)?;
    kwargs.set_item("content_blocks", blocks)?;
    let message = types.getattr("Message")?.call((), Some(&kwargs))?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("message", message)?;
    kwargs.set_item("stop_reason", stop_reason)?;
    py.import("protocore.contracts.llm")?
        .getattr("LLMResponse")?
        .call((), Some(&kwargs))
}

fn replay_of(i: &Bound<'_, PyAny>) -> PyResult<Py<PyReplayLLMProvider>> {
    Ok(i.cast::<PyReplayLLMProvider>()?.clone().unbind())
}

fn replay_complete(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let me = replay_of(i)?;
    let request = arg(a, "request")?.unbind();
    ready(i.py(), "ReplayLLMProvider.complete", move |py| {
        let events = me.get().next_events(py, request.bind(py))?;
        Ok(_response_from_events(events.bind(py))?.unbind())
    })
}

/// The async generator of `stream_with_tools`: the request is matched at
/// the first `__anext__`.
#[pyclass(module = "protocore._rs", name = "async_generator")]
struct ReplayStream {
    provider: Py<PyReplayLLMProvider>,
    request: Option<Py<PyAny>>,
    events: std::collections::VecDeque<Py<PyAny>>,
    finished: bool,
}

crate::gc::gc_class!(ReplayStream {
    traverse: [provider, request, events],
    clear: [request, events]
});

#[pymethods]
impl ReplayStream {
    fn __aiter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    fn __anext__(slf: Py<Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        ready(py, "ReplayLLMProvider.stream_with_tools", move |py| {
            let mut me = slf.borrow_mut(py);
            if me.finished {
                return Err(PyStopAsyncIteration::new_err(()));
            }
            if let Some(request) = me.request.take() {
                let events = me.provider.get().next_events(py, request.bind(py));
                match events {
                    Ok(events) => {
                        me.events = events
                            .bind(py)
                            .try_iter()?
                            .map(|e| e.map(Bound::unbind))
                            .collect::<PyResult<_>>()?;
                    }
                    Err(error) => {
                        me.finished = true;
                        return Err(error);
                    }
                }
            }
            match me.events.pop_front() {
                Some(event) => Ok(event),
                None => {
                    me.finished = true;
                    Err(PyStopAsyncIteration::new_err(()))
                }
            }
        })
    }

    fn aclose(slf: Py<Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        ready(
            py,
            "ReplayLLMProvider.stream_with_tools.aclose",
            move |py| {
                let mut me = slf.borrow_mut(py);
                me.finished = true;
                me.request = None;
                me.events.clear();
                Ok(py.None())
            },
        )
    }
}

fn replay_stream(i: &Bound<'_, PyAny>, a: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let stream = ReplayStream {
        provider: replay_of(i)?,
        request: Some(arg(a, "request")?.unbind()),
        events: Default::default(),
        finished: false,
    };
    Ok(Py::new(i.py(), stream)?.into_any())
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let co = Kind::Coroutine;
    let sink = py.get_type::<PyInMemoryRequestManifestSink>();
    AsyncMethod::install(&sink, "body_of", "self, manifest, slot", co, sink_body_of)?;
    AsyncMethod::install(
        &sink,
        "record_request_manifest",
        "self, *, manifest, manifest_id, bodies",
        co,
        sink_record,
    )?;
    let replay = py.get_type::<PyReplayLLMProvider>();
    AsyncMethod::install(
        &replay,
        "stream_with_tools",
        "self, request",
        Kind::AsyncGenerator,
        replay_stream,
    )?;
    AsyncMethod::install(
        &replay,
        "complete_structured",
        "self, request, response_schema",
        co,
        replay_complete,
    )?;
    AsyncMethod::install(
        &replay,
        "complete_text",
        "self, request",
        co,
        replay_complete,
    )?;
    let publish = |name: &str, value: Bound<'_, PyAny>| {
        crate::surface::namespace::publish(m, MODULE, name, value)
    };
    publish("InMemoryRequestManifestSink", sink.into_any())?;
    publish("ReplayLLMProvider", replay.into_any())?;
    publish(
        "_REPLAY_TENANT",
        REPLAY_TENANT.into_pyobject(py)?.into_any(),
    )?;
    publish(
        "_response_from_events",
        wrap_pyfunction!(_response_from_events, m)?.into_any(),
    )?;
    Ok(())
}
