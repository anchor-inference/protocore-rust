// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.request_budget` for a host: the estimate, the fit,
//! the exact count and its cache.
//!
//! The native turn sizes its requests with the crate's
//! (`protocore::runtime::request_budget`). The names here answer a host that
//! calls the module itself, with its own objects: they read them as the
//! reference reads them, and they look up the module's other names (the
//! estimate, the fit, the count, `time`, `asyncio`, `_logger`) in the
//! module's namespace at the call, as the reference's functions read their
//! globals - so a host that replaces one of them is heard. The output cap
//! (`fit_max_tokens`) and the counting margin are the crate's; the two
//! coroutines run in the awaiting task ([`super::driven`]) and suspend only
//! inside `asyncio.wait_for(counter(request), ...)`.

use protocore::runtime::request_budget as rb;
use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyFloat, PyFrozenSet, PyInt, PyList, PyTuple};

use super::driven::{Machine, Next, coroutine};
use crate::bind::leaves::coro::NativeCoroutine;
use crate::bind::leaves::{add_function, facade_attr};
use crate::native_dataclass;
use crate::surface::namespace;

const MODULE: &str = "protocore.runtime.request_budget";
const LLM: &str = "protocore.contracts.llm";

/// The module's global `name`, read at the call.
fn global<'py>(py: Python<'py>, name: &str) -> PyResult<Bound<'py, PyAny>> {
    facade_attr(py, MODULE, name)
}

fn exceeded(py: Python<'_>, message: String) -> PyResult<PyErr> {
    Ok(PyErr::from_value(
        facade_attr(py, LLM, "LLMContextWindowExceeded")?.call1((message,))?,
    ))
}

// --- the estimate and the fit --------------------------------------------------

/// `estimate_request_prompt_tokens_uncalibrated(request, rc)`.
#[pyfunction]
fn estimate_request_prompt_tokens_uncalibrated<'py>(
    request: &Bound<'py, PyAny>,
    rc: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = request.py();
    let surface = global(py, "read_tool_surface")?.call1((request.getattr("tools")?,))?;
    let messages = PyList::new(
        py,
        request
            .getattr("messages")?
            .try_iter()?
            .collect::<PyResult<Vec<_>>>()?,
    )?;
    let raw = global(py, "estimate_history_tokens_uncalibrated")?.call1((messages, rc))?;
    raw.add(global(py, "tool_surface_tokens")?.call1((surface, rc))?)
}

/// `estimate_request_overhead_tokens_uncalibrated(request, rc)`.
#[pyfunction]
fn estimate_request_overhead_tokens_uncalibrated<'py>(
    request: &Bound<'py, PyAny>,
    rc: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = request.py();
    let system_role =
        facade_attr(py, "protocore.contracts.types", "MessageRole")?.getattr("system")?;
    let system = PyList::empty(py);
    for message in request.getattr("messages")?.try_iter()? {
        let message = message?;
        if message.getattr("role")?.is(&system_role) {
            system.append(message)?;
        }
    }
    let history = global(py, "estimate_history_tokens_uncalibrated")?.call1((system, rc))?;
    let surface = global(py, "read_tool_surface")?.call1((request.getattr("tools")?,))?;
    history.add(global(py, "tool_surface_tokens")?.call1((surface, rc))?)
}

/// `fit_max_tokens(*, prompt_tokens, requested_max_tokens, context_window,
/// safety_tokens=0)`: the crate's cap, refused with the facade's
/// `LLMContextWindowExceeded`.
#[pyfunction]
#[pyo3(signature = (*, prompt_tokens, requested_max_tokens, context_window, safety_tokens=0))]
fn fit_max_tokens(
    py: Python<'_>,
    prompt_tokens: i64,
    requested_max_tokens: i64,
    context_window: i64,
    safety_tokens: i64,
) -> PyResult<i64> {
    rb::fit_max_tokens(
        prompt_tokens,
        requested_max_tokens,
        context_window,
        safety_tokens,
    )
    .map_err(|e| exceeded(py, e.to_string()).unwrap_or_else(|e| e))
}

/// `estimate_request_prompt_tokens(request, rc)`:
/// `round(uncalibrated * rc.token_estimate_calibration)`.
#[pyfunction]
fn estimate_request_prompt_tokens<'py>(
    request: &Bound<'py, PyAny>,
    rc: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = request.py();
    let raw = global(py, "estimate_request_prompt_tokens_uncalibrated")?.call1((request, rc))?;
    let scaled = raw.mul(rc.getattr("token_estimate_calibration")?)?;
    py.import("builtins")?.getattr("round")?.call1((scaled,))
}

/// `fit_request_to_context(request, rc)`.
#[pyfunction]
fn fit_request_to_context<'py>(
    request: &Bound<'py, PyAny>,
    rc: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = request.py();
    let prompt_tokens = global(py, "estimate_request_prompt_tokens")?.call1((request, rc))?;
    global(py, "_fit_to_prompt_tokens")?.call1((request, rc, prompt_tokens))
}

/// `_fit_to_prompt_tokens(request, rc, prompt_tokens)`: the request itself
/// when its cap stands, a copy with the clipped cap otherwise.
#[pyfunction]
fn _fit_to_prompt_tokens<'py>(
    request: &Bound<'py, PyAny>,
    rc: &Bound<'py, PyAny>,
    prompt_tokens: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = request.py();
    let kwargs = PyDict::new(py);
    kwargs.set_item("prompt_tokens", prompt_tokens)?;
    kwargs.set_item("requested_max_tokens", request.getattr("max_tokens")?)?;
    kwargs.set_item("context_window", rc.getattr("model_context_window")?)?;
    kwargs.set_item(
        "safety_tokens",
        rc.getattr("request_context_safety_tokens")?,
    )?;
    let max_tokens = global(py, "fit_max_tokens")?.call((), Some(&kwargs))?;
    if max_tokens.eq(request.getattr("max_tokens")?)? {
        return Ok(request.clone());
    }
    let update = PyDict::new(py);
    update.set_item("max_tokens", max_tokens)?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("update", update)?;
    request.call_method("model_copy", (), Some(&kwargs))
}

/// `request_token_counter(provider)`: looked up on the provider's class, so
/// a mock that answers every attribute is no counter.
#[pyfunction]
fn request_token_counter<'py>(provider: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let py = provider.py();
    let on_class = match provider.get_type().getattr("count_request_tokens") {
        Ok(v) => v,
        Err(e) if e.is_instance_of::<pyo3::exceptions::PyAttributeError>(py) => {
            return Ok(py.None().into_bound(py));
        }
        Err(e) => return Err(e),
    };
    if on_class.is_none() {
        return Ok(py.None().into_bound(py));
    }
    provider.getattr("count_request_tokens")
}

// --- digests, the anchor, the cache ------------------------------------------------

native_dataclass!(
    PyCountAnchor,
    "CountAnchor",
    "protocore.runtime.request_budget"
);
native_dataclass!(
    PyRequestDigests,
    "RequestDigests",
    "protocore.runtime.request_budget"
);
native_dataclass!(
    PyFittedRequest,
    "FittedRequest",
    "protocore.runtime.request_budget"
);

#[pymethods]
impl PyRequestDigests {
    /// `_sha256("\n".join((*self.messages, self.frame)))`.
    #[getter]
    fn key<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let parts = PyList::empty(py);
        for digest in self.field(py, "messages").try_iter()? {
            parts.append(digest?)?;
        }
        parts.append(self.field(py, "frame"))?;
        let joined = pyo3::types::PyString::new(py, "\n").call_method1("join", (parts,))?;
        global(py, "_sha256")?.call1((joined,))
    }
}

/// `_sha256(text)`: `hashlib.sha256(text.encode("utf-8")).hexdigest()`.
#[pyfunction]
fn _sha256<'py>(text: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let py = text.py();
    global(py, "hashlib")?
        .call_method1("sha256", (text.call_method1("encode", ("utf-8",))?,))?
        .call_method0("hexdigest")
}

/// `message_digest(message)`: what it renders to, its creation time left out.
#[pyfunction]
fn message_digest<'py>(message: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let py = message.py();
    let kwargs = PyDict::new(py);
    kwargs.set_item("exclude", pyo3::types::PySet::new(py, ["created_at"])?)?;
    let dumped = message.call_method("model_dump_json", (), Some(&kwargs))?;
    global(py, "_sha256")?.call1((dumped,))
}

/// `request_digests(request)`.
#[pyfunction]
fn request_digests<'py>(request: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let py = request.py();
    let exclude = PyDict::new(py);
    exclude.set_item("messages", true)?;
    for field in global(py, "_SIZE_INDEPENDENT_FIELDS")?.try_iter()? {
        exclude.set_item(field?, true)?;
    }
    let extra = PyDict::new(py);
    for key in global(py, "_RENDER_NEUTRAL_EXTRA_KEYS")?.try_iter()? {
        extra.set_item(key?, true)?;
    }
    exclude.set_item("extra", extra)?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("exclude", exclude)?;
    let frame = request.call_method("model_dump_json", (), Some(&kwargs))?;
    let digest = global(py, "message_digest")?;
    let messages = request
        .getattr("messages")?
        .try_iter()?
        .map(|m| digest.call1((m?,)))
        .collect::<PyResult<Vec<_>>>()?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("messages", PyTuple::new(py, messages)?)?;
    kwargs.set_item("frame", global(py, "_sha256")?.call1((frame,))?)?;
    global(py, "RequestDigests")?.call((), Some(&kwargs))
}

/// `request_content_key(request)`.
#[pyfunction]
fn request_content_key<'py>(request: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    global(request.py(), "request_digests")?
        .call1((request,))?
        .getattr("key")
}

/// `ExactTokenCountCache`: the counts by request content (oldest first),
/// the anchor, and the monotonic instant before which counting waits.
#[pyclass(
    name = "ExactTokenCountCache",
    module = "protocore.runtime.request_budget",
    subclass
)]
pub(crate) struct PyExactTokenCountCache {
    #[pyo3(get, set, name = "_entries")]
    entries: Py<PyAny>,
    #[pyo3(get, set)]
    anchor: Py<PyAny>,
    #[pyo3(get, set)]
    backoff_until: Py<PyAny>,
}

#[pymethods]
impl PyExactTokenCountCache {
    #[new]
    fn new(py: Python<'_>) -> PyResult<Self> {
        Ok(Self {
            entries: py
                .import("collections")?
                .getattr("OrderedDict")?
                .call0()?
                .unbind(),
            anchor: py.None(),
            backoff_until: PyFloat::new(py, 0.0).into_any().unbind(),
        })
    }

    #[classattr]
    fn __slots__() -> (&'static str, &'static str, &'static str) {
        ("_entries", "anchor", "backoff_until")
    }

    fn get<'py>(&self, py: Python<'py>, key: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
        let entries = self.entries.bind(py);
        let count = entries.call_method1("get", (key,))?;
        if !count.is_none() {
            entries.call_method1("move_to_end", (key,))?;
        }
        Ok(count)
    }

    #[pyo3(signature = (key, count, *, max_entries))]
    fn put(
        &self,
        py: Python<'_>,
        key: &Bound<'_, PyAny>,
        count: &Bound<'_, PyAny>,
        max_entries: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let entries = self.entries.bind(py);
        entries.set_item(key, count)?;
        entries.call_method1("move_to_end", (key,))?;
        let kwargs = PyDict::new(py);
        kwargs.set_item("last", false)?;
        while entries.len()?.into_pyobject(py)?.gt(max_entries)? {
            entries.call_method("popitem", (), Some(&kwargs))?;
        }
        Ok(())
    }

    fn __len__(&self, py: Python<'_>) -> PyResult<usize> {
        self.entries.bind(py).len()
    }
}

/// `unmeasured_raw_tokens(request, digests, anchor, rc)`.
#[pyfunction]
fn unmeasured_raw_tokens<'py>(
    request: &Bound<'py, PyAny>,
    digests: &Bound<'py, PyAny>,
    anchor: &Bound<'py, PyAny>,
    rc: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = request.py();
    let kwargs = PyDict::new(py);
    kwargs.set_item("strict", true)?;
    let pairs = py.import("builtins")?.getattr("zip")?.call(
        (request.getattr("messages")?, digests.getattr("messages")?),
        Some(&kwargs),
    )?;
    let counted = anchor.getattr("message_digests")?;
    let unseen = PyList::empty(py);
    for pair in pairs.try_iter()? {
        let pair = pair?;
        let (message, digest): (Bound<'py, PyAny>, Bound<'py, PyAny>) = pair.extract()?;
        if !counted.contains(&digest)? {
            unseen.append(message)?;
        }
    }
    let mut added = if unseen.is_empty() {
        PyInt::new(py, 0).into_any()
    } else {
        global(py, "estimate_history_tokens_uncalibrated")?.call1((unseen, rc))?
    };
    if digests
        .getattr("frame")?
        .ne(anchor.getattr("frame_digest")?)?
    {
        let surface = global(py, "read_tool_surface")?.call1((request.getattr("tools")?,))?;
        added = added.add(global(py, "tool_surface_tokens")?.call1((surface, rc))?)?;
    }
    Ok(added)
}

/// `_count_warranted(request, digests, estimate, limit, rc, cache)`.
#[pyfunction]
fn _count_warranted(
    request: &Bound<'_, PyAny>,
    digests: &Bound<'_, PyAny>,
    estimate: &Bound<'_, PyAny>,
    limit: &Bound<'_, PyAny>,
    rc: &Bound<'_, PyAny>,
    cache: &Bound<'_, PyAny>,
) -> PyResult<bool> {
    let _ = estimate;
    let py = request.py();
    let anchor = if cache.is_none() {
        py.None().into_bound(py)
    } else {
        cache.getattr("anchor")?
    };
    if anchor.is_none() || anchor.getattr("model")?.ne(request.getattr("model")?)? {
        return Ok(true);
    }
    let added = global(py, "unmeasured_raw_tokens")?.call1((request, digests, &anchor, rc))?;
    let measured = anchor.getattr("measured")?;
    if added.eq(0)? {
        return measured.ge(limit);
    }
    let ratio = global(py, "worst_case_ratio")?.call1((rc,))?;
    measured.add(added.mul(ratio)?)?.ge(limit)
}

// --- the exact count ---------------------------------------------------------------

enum CountState {
    Start,
    Counting { key: Option<Py<PyAny>> },
    Done,
}

/// `count_request_tokens_exactly(request, provider, rc, *, cache, estimate, digests)`.
struct Count {
    request: Py<PyAny>,
    provider: Py<PyAny>,
    rc: Py<PyAny>,
    cache: Py<PyAny>,
    estimate: Py<PyAny>,
    digests: Py<PyAny>,
    state: CountState,
}

impl Count {
    fn none(py: Python<'_>) -> PyResult<Next> {
        Ok(Next::Return(py.None()))
    }

    fn begin(&mut self, py: Python<'_>) -> PyResult<Next> {
        let rc = self.rc.bind(py);
        let request = self.request.bind(py);
        let cache = self.cache.bind(py);
        if !rc.getattr("exact_token_count_enabled")?.is_truthy()? {
            return Self::none(py);
        }
        let counter = global(py, "request_token_counter")?.call1((self.provider.bind(py),))?;
        if counter.is_none() {
            return Self::none(py);
        }
        if !cache.is_none()
            && global(py, "time")?
                .call_method0("monotonic")?
                .lt(cache.getattr("backoff_until")?)?
        {
            return Self::none(py);
        }
        let digests = self.digests.bind(py);
        let key = (|| -> PyResult<Bound<'_, PyAny>> {
            let digests = if digests.is_truthy()? {
                digests.clone()
            } else {
                global(py, "request_digests")?.call1((request,))?
            };
            digests.getattr("key")
        })();
        let key = match key {
            Ok(k) => Some(k),
            Err(e)
                if e.is_instance_of::<PyTypeError>(py) || e.is_instance_of::<PyValueError>(py) =>
            {
                None
            }
            Err(e) => return Err(e),
        };
        if let Some(key) = &key
            && !cache.is_none()
        {
            let cached = cache.call_method1("get", (key,))?;
            if !cached.is_none() {
                return Ok(Next::Return(cached.unbind()));
            }
        }
        self.state = CountState::Counting {
            key: key.map(Bound::unbind),
        };
        // `asyncio.wait_for(counter(request), timeout=...)` is inside the
        // reference's `try`: a raise of either call is a failed count.
        let made = counter.call1((request,)).and_then(|awaitable| {
            let kwargs = PyDict::new(py);
            kwargs.set_item("timeout", rc.getattr("exact_token_count_timeout_seconds")?)?;
            global(py, "asyncio")?
                .getattr("wait_for")?
                .call((awaitable,), Some(&kwargs))
        });
        match made {
            Ok(awaitable) => Ok(Next::Await(awaitable.unbind())),
            Err(error) => self.counted(py, Err(error)),
        }
    }

    fn counted(&mut self, py: Python<'_>, result: PyResult<Py<PyAny>>) -> PyResult<Next> {
        let CountState::Counting { key } = std::mem::replace(&mut self.state, CountState::Done)
        else {
            return Err(pyo3::exceptions::PyRuntimeError::new_err(
                "cannot reuse already awaited coroutine",
            ));
        };
        let rc = self.rc.bind(py);
        let request = self.request.bind(py);
        let cache = self.cache.bind(py);
        let logger = || global(py, "_logger");
        let measured = match result {
            Ok(measured) => measured.into_bound(py),
            Err(error) => {
                if !crate::surface::unbuilt::caught_by_except_exception(py, &error) {
                    return Err(error);
                }
                let backoff = rc.getattr("exact_token_count_failure_backoff_seconds")?;
                if !cache.is_none() {
                    let now = global(py, "time")?.call_method0("monotonic")?;
                    cache.setattr("backoff_until", now.add(&backoff)?)?;
                }
                logger()?.call_method1(
                    "warning",
                    (
                        "exact request token count failed for model=%s; using the estimate, \
                         and not counting again for %.0fs (err=%r)",
                        request.getattr("model")?,
                        backoff,
                        error.value(py),
                    ),
                )?;
                return Self::none(py);
            }
        };
        if measured.is_none() {
            return Self::none(py);
        }
        if measured.is_instance_of::<PyBool>()
            || !measured.is_instance_of::<PyInt>()
            || measured.le(0)?
        {
            logger()?.call_method1(
                "warning",
                (
                    "exact request token count for model=%s returned %r; using the estimate",
                    request.getattr("model")?,
                    &measured,
                ),
            )?;
            return Self::none(py);
        }
        if let Some(key) = key
            && !cache.is_none()
        {
            let kwargs = PyDict::new(py);
            kwargs.set_item(
                "max_entries",
                rc.getattr("exact_token_count_cache_max_entries")?,
            )?;
            cache.call_method("put", (key, &measured), Some(&kwargs))?;
        }
        let estimate = self.estimate.bind(py);
        if !estimate.is_none() {
            let drift = if estimate.gt(0)? {
                measured.div(estimate)?
            } else {
                PyFloat::new(py, 0.0).into_any()
            };
            logger()?.call_method1(
                "warning",
                (
                    "DIAG request_budget.exact_count model=%s estimate=%d measured=%d \
                     drift_ratio=%.3f",
                    request.getattr("model")?,
                    estimate,
                    &measured,
                    drift,
                ),
            )?;
        }
        Ok(Next::Return(measured.unbind()))
    }
}

impl Machine for Count {
    fn start(&mut self, py: Python<'_>) -> PyResult<Next> {
        self.begin(py)
    }

    fn resume(&mut self, py: Python<'_>, result: PyResult<Py<PyAny>>) -> PyResult<Next> {
        self.counted(py, result)
    }
}

#[pyfunction]
#[pyo3(signature = (request, provider, rc, *, cache=None, estimate=None, digests=None))]
fn count_request_tokens_exactly(
    py: Python<'_>,
    request: Py<PyAny>,
    provider: Py<PyAny>,
    rc: Py<PyAny>,
    cache: Option<Py<PyAny>>,
    estimate: Option<Py<PyAny>>,
    digests: Option<Py<PyAny>>,
) -> PyResult<Py<NativeCoroutine>> {
    coroutine(
        py,
        "count_request_tokens_exactly",
        Count {
            request,
            provider,
            rc,
            cache: cache.unwrap_or_else(|| py.None()),
            estimate: estimate.unwrap_or_else(|| py.None()),
            digests: digests.unwrap_or_else(|| py.None()),
            state: CountState::Start,
        },
    )
}

// --- the measured fit ----------------------------------------------------------------

/// What the fit computed before it asked for a count.
struct Sized {
    estimate: Py<PyAny>,
    raw: Py<PyAny>,
    digests: Py<PyAny>,
}

/// `fit_request_to_context_measured(request, rc, provider, *, cache, on_measured)`.
struct Fit {
    request: Py<PyAny>,
    rc: Py<PyAny>,
    provider: Py<PyAny>,
    cache: Py<PyAny>,
    on_measured: Py<PyAny>,
    sized: Option<Sized>,
}

impl Fit {
    fn finish(&self, py: Python<'_>, sized: &Sized, measured: Bound<'_, PyAny>) -> PyResult<Next> {
        let request = self.request.bind(py);
        let rc = self.rc.bind(py);
        let fit = global(py, "_fit_to_prompt_tokens")?;
        let fitted = if measured.is_none() {
            fit.call1((request, rc, sized.estimate.bind(py)))?
        } else {
            let on_measured = self.on_measured.bind(py);
            if !on_measured.is_none() {
                on_measured.call1((&measured,))?;
            }
            match fit.call1((request, rc, &measured)) {
                Ok(fitted) => fitted,
                Err(error) => {
                    let class = facade_attr(py, LLM, "LLMContextWindowExceeded")?;
                    if !error.is_instance(py, &class) {
                        return Err(error);
                    }
                    let message = format!(
                        "counted prompt fills the usable model context window ({} tokens; \
                         context={}, safety={})",
                        measured.str()?,
                        rc.getattr("model_context_window")?.str()?,
                        rc.getattr("request_context_safety_tokens")?.str()?,
                    );
                    let raised = class.call1((message,))?;
                    raised.setattr("__cause__", error.value(py))?;
                    raised.setattr("__context__", error.value(py))?;
                    return Err(PyErr::from_value(raised));
                }
            }
        };
        let kwargs = PyDict::new(py);
        kwargs.set_item("request", fitted)?;
        kwargs.set_item("raw_estimate", sized.raw.bind(py))?;
        kwargs.set_item("estimate", sized.estimate.bind(py))?;
        kwargs.set_item("measured", measured)?;
        Ok(Next::Return(
            global(py, "FittedRequest")?
                .call((), Some(&kwargs))?
                .unbind(),
        ))
    }
}

impl Machine for Fit {
    fn start(&mut self, py: Python<'_>) -> PyResult<Next> {
        let request = self.request.bind(py);
        let rc = self.rc.bind(py);
        let cache = self.cache.bind(py);
        let estimate = global(py, "estimate_request_prompt_tokens")?.call1((request, rc))?;
        let raw = py
            .import("builtins")?
            .getattr("round")?
            .call1((estimate.div(rc.getattr("token_estimate_calibration")?)?,))?;
        let clip_limit = rc
            .getattr("model_context_window")?
            .sub(rc.getattr("request_context_safety_tokens")?)?
            .sub(request.getattr("max_tokens")?)?;
        let mut sized = Sized {
            estimate: estimate.clone().unbind(),
            raw: raw.unbind(),
            digests: py.None(),
        };
        if global(py, "near_limit")?
            .call1((&estimate, &clip_limit, rc))?
            .is_truthy()?
        {
            let digests = global(py, "request_digests")?.call1((request,))?;
            sized.digests = digests.clone().unbind();
            if global(py, "_count_warranted")?
                .call1((request, &digests, &estimate, &clip_limit, rc, cache))?
                .is_truthy()?
            {
                let kwargs = PyDict::new(py);
                kwargs.set_item("cache", cache)?;
                kwargs.set_item("estimate", &estimate)?;
                kwargs.set_item("digests", &digests)?;
                let awaitable = global(py, "count_request_tokens_exactly")?
                    .call((request, self.provider.bind(py), rc), Some(&kwargs))?;
                self.sized = Some(sized);
                return Ok(Next::Await(awaitable.unbind()));
            }
        }
        let measured = py.None().into_bound(py);
        self.finish(py, &sized, measured)
    }

    fn resume(&mut self, py: Python<'_>, result: PyResult<Py<PyAny>>) -> PyResult<Next> {
        let measured = result?.into_bound(py);
        let sized = self.sized.take().ok_or_else(|| {
            pyo3::exceptions::PyRuntimeError::new_err("cannot reuse already awaited coroutine")
        })?;
        let cache = self.cache.bind(py);
        if !measured.is_none() && !cache.is_none() {
            let digests = sized.digests.bind(py);
            let kwargs = PyDict::new(py);
            kwargs.set_item("model", self.request.bind(py).getattr("model")?)?;
            kwargs.set_item("measured", &measured)?;
            kwargs.set_item(
                "message_digests",
                PyFrozenSet::new(
                    py,
                    digests
                        .getattr("messages")?
                        .try_iter()?
                        .collect::<PyResult<Vec<_>>>()?,
                )?,
            )?;
            kwargs.set_item("frame_digest", digests.getattr("frame")?)?;
            cache.setattr(
                "anchor",
                global(py, "CountAnchor")?.call((), Some(&kwargs))?,
            )?;
        }
        self.finish(py, &sized, measured)
    }
}

#[pyfunction]
#[pyo3(signature = (request, rc, provider, *, cache=None, on_measured=None))]
fn fit_request_to_context_measured(
    py: Python<'_>,
    request: Py<PyAny>,
    rc: Py<PyAny>,
    provider: Py<PyAny>,
    cache: Option<Py<PyAny>>,
    on_measured: Option<Py<PyAny>>,
) -> PyResult<Py<NativeCoroutine>> {
    coroutine(
        py,
        "fit_request_to_context_measured",
        Fit {
            request,
            rc,
            provider,
            cache: cache.unwrap_or_else(|| py.None()),
            on_measured: on_measured.unwrap_or_else(|| py.None()),
            sized: None,
        },
    )
}

// --- registration ----------------------------------------------------------------------

/// `engine.config.rc` of the engine object behind a weak reference, read
/// when the call is made: the constants the turn runs on, its calibration
/// included.
struct EngineRc(std::sync::Arc<Py<PyAny>>);

impl crate::compat::convert::ToHost for EngineRc {
    fn to_host(self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let engine = self.0.bind(py).call0()?;
        if engine.is_none() {
            return Err(pyo3::exceptions::PyReferenceError::new_err(
                "the engine of this turn is gone",
            ));
        }
        Ok(engine.getattr("config")?.getattr("rc")?.unbind())
    }
}

/// The extension's own `estimate_request_prompt_tokens`, as registered.
static OWN_ESTIMATE: pyo3::sync::PyOnceLock<Py<PyAny>> = pyo3::sync::PyOnceLock::new();

/// Hand the native turn of `engine` the `estimate_request_prompt_tokens` a
/// host put in the module's place, called with `(request, rc)` from the
/// drive as the reference's fit calls the name; or take a former one back
/// when the module's own is in place. Read when a turn opens.
pub(crate) fn hand_over_replaced_prompt_estimator(
    py: Python<'_>,
    engine: &protocore::runtime::query_engine::QueryEngine,
    owner: &Py<PyAny>,
) -> PyResult<()> {
    use protocore::runtime::query::stream::{PromptEstimator, set_replaced_prompt_estimator};
    let held = facade_attr(py, MODULE, "estimate_request_prompt_tokens")?;
    let own = OWN_ESTIMATE.get(py).map(|own| held.is(own.bind(py)));
    if own != Some(false) {
        set_replaced_prompt_estimator(engine, None);
        return Ok(());
    }
    let replaced = crate::rt::callable::HostFn::new(&held);
    let owner = std::sync::Arc::new(owner.clone_ref(py));
    let estimator: PromptEstimator = std::sync::Arc::new(move |cx, request, _rc| {
        replaced.call_value::<i64>(
            Some(cx),
            crate::compat::convert::Args::new()
                .pos(request.clone())
                .pos(EngineRc(owner.clone())),
        )
    });
    set_replaced_prompt_estimator(engine, Some(estimator));
    Ok(())
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let ns = namespace::module(m, MODULE)?;
    ns.add(
        "_logger",
        facade_attr(py, "protocore.logging_utils", "get_logger")?.call1((MODULE,))?,
    )?;
    ns.add(
        "_SIZE_INDEPENDENT_FIELDS",
        PyFrozenSet::new(py, ["max_tokens", "temperature", "observability"])?,
    )?;
    ns.add(
        "_RENDER_NEUTRAL_EXTRA_KEYS",
        PyFrozenSet::new(
            py,
            [
                "cache_breakpoints",
                "forced_tool_choice",
                "tool_choice_required",
            ],
        )?,
    )?;
    ns.add_class::<PyCountAnchor>()?;
    ns.add_class::<PyRequestDigests>()?;
    ns.add_class::<PyFittedRequest>()?;
    ns.add_class::<PyExactTokenCountCache>()?;
    for function in [
        wrap_pyfunction!(estimate_request_prompt_tokens_uncalibrated, &ns)?,
        wrap_pyfunction!(estimate_request_overhead_tokens_uncalibrated, &ns)?,
        wrap_pyfunction!(fit_max_tokens, &ns)?,
        wrap_pyfunction!(estimate_request_prompt_tokens, &ns)?,
        wrap_pyfunction!(fit_request_to_context, &ns)?,
        wrap_pyfunction!(_fit_to_prompt_tokens, &ns)?,
        wrap_pyfunction!(request_token_counter, &ns)?,
        wrap_pyfunction!(_sha256, &ns)?,
        wrap_pyfunction!(message_digest, &ns)?,
        wrap_pyfunction!(request_digests, &ns)?,
        wrap_pyfunction!(request_content_key, &ns)?,
        wrap_pyfunction!(count_request_tokens_exactly, &ns)?,
        wrap_pyfunction!(unmeasured_raw_tokens, &ns)?,
        wrap_pyfunction!(_count_warranted, &ns)?,
        wrap_pyfunction!(fit_request_to_context_measured, &ns)?,
    ] {
        add_function(&ns, MODULE, function)?;
    }
    let own = ns.getattr("estimate_request_prompt_tokens")?.unbind();
    let _ = OWN_ESTIMATE.set(py, own);
    Ok(())
}
