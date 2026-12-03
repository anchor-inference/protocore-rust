// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Values crossing between a port call and a host object.
//!
//! [`ToHost`] makes a Rust value the Python object a host method receives;
//! [`FromHost`] reads what the host returned. Both run on the thread of the
//! host's loop with the GIL held, never under a native lock.
//!
//! * plain values (`str`, `int`, `float`, `bool`, `bytes`, `None`, lists,
//!   dicts of JSON) map to their Python kind;
//! * a model of the contracts (a Pydantic model, a dataclass, a `StrEnum` of
//!   the pin) is made through the class the facade binds under the pin's
//!   qualified name, read **at the time of the call** (`model!`, `str_enum!`,
//!   `wire_enum!` below): a Rust value goes in through its serde form, which
//!   is the pin's `model_dump_json()`, and comes back through the host
//!   object's own `model_dump_json()`. While the facade still binds a stand-in
//!   for the class, the stand-in raises `UnbuiltError` naming it - the call
//!   fails loudly instead of handing the host a dict that only looks like
//!   the model. When the types area builds the class natively, a downcast to
//!   the native class goes in front of these paths;
//! * a type the crate keeps without a serde form (`waits!`) cannot cross yet
//!   and raises `UnbuiltError` naming the class.

use std::collections::BTreeMap;
use std::sync::Arc;

use protocore::ports::HostValue;
use protocore::ports::contract as c;
use pyo3::IntoPyObjectExt;
use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyBytes, PyDict, PyList, PyString, PyTuple};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use crate::surface::unbuilt::UnbuiltError;
use crate::types::pydantic::json_to_py;

/// A Python object of the host carried as a [`HostValue`].
pub(crate) struct PyHost(pub(crate) Arc<Py<PyAny>>);

/// The object behind a host value, if it is a Python one.
pub(crate) fn host_object<'py>(py: Python<'py>, value: &HostValue) -> Option<Bound<'py, PyAny>> {
    value
        .downcast_ref::<PyHost>()
        .map(|h| h.0.bind(py).clone())
        .or_else(|| {
            value
                .downcast_ref::<crate::rt::host_error::PyOrigin>()
                .map(|h| h.0.bind(py).clone())
        })
        .or_else(|| {
            // A tree permit the crate minted for a child it dispatches: the
            // host's object over the same shared permit.
            value
                .downcast_ref::<std::sync::Arc<protocore::runtime::subagent_budget::SharedSubagentTreePermit>>()
                .and_then(|permit| crate::bind::leaves::budgets::permit_object(py, permit).ok())
        })
}

/// A Rust value as the Python object a host method takes.
pub(crate) trait ToHost: Send + 'static {
    fn to_host(self, py: Python<'_>) -> PyResult<Py<PyAny>>;
}

/// What a host method returned, as a Rust value.
pub(crate) trait FromHost: Sized + Send + 'static {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self>;
}

fn into_any<'py, T>(v: T, py: Python<'py>) -> PyResult<Py<PyAny>>
where
    T: IntoPyObject<'py>,
    PyErr: From<T::Error>,
{
    Ok(v.into_bound_py_any(py)?.unbind())
}

macro_rules! plain {
    ($($t:ty),*) => {$(
        impl ToHost for $t {
            fn to_host(self, py: Python<'_>) -> PyResult<Py<PyAny>> {
                into_any(self, py)
            }
        }
        impl FromHost for $t {
            fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
                value.extract()
            }
        }
    )*};
}

plain!(bool, i64, f64, String);

impl ToHost for () {
    fn to_host(self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(py.None())
    }
}

/// A method whose value the reference ignores: whatever comes back is fine.
impl FromHost for () {
    fn from_host(_value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(())
    }
}

impl ToHost for Vec<u8> {
    fn to_host(self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(PyBytes::new(py, &self).into_any().unbind())
    }
}

impl FromHost for Vec<u8> {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        if let Ok(b) = value.cast::<PyBytes>() {
            return Ok(b.as_bytes().to_vec());
        }
        if value.is_instance_of::<PyString>() {
            return Err(PyTypeError::new_err(
                "a host method returned str where the contract says bytes",
            ));
        }
        // bytearray, memoryview: what `bytes(x)` accepts.
        let builtins = value.py().import("builtins")?;
        let made = builtins.getattr("bytes")?.call1((value,))?;
        Ok(made.cast::<PyBytes>()?.as_bytes().to_vec())
    }
}

impl<T: ToHost> ToHost for Option<T> {
    fn to_host(self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        match self {
            Some(v) => v.to_host(py),
            None => Ok(py.None()),
        }
    }
}

impl<T: FromHost> FromHost for Option<T> {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        if value.is_none() {
            Ok(None)
        } else {
            T::from_host(value).map(Some)
        }
    }
}

impl<T: ToHost> ToHost for Vec<T> {
    fn to_host(self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let items = self
            .into_iter()
            .map(|v| v.to_host(py))
            .collect::<PyResult<Vec<_>>>()?;
        Ok(PyList::new(py, items)?.into_any().unbind())
    }
}

/// Any iterable the host returns (`Sequence[...]`).
impl<T: FromHost> FromHost for Vec<T> {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        if value.is_instance_of::<PyString>() {
            return Err(PyTypeError::new_err(
                "a host method returned str where the contract says a sequence",
            ));
        }
        value.try_iter()?.map(|item| T::from_host(&item?)).collect()
    }
}

/// A `dict[str, str]` the host returns, in its order.
impl FromHost for indexmap::IndexMap<String, String> {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        let dict = value.cast::<PyDict>().map_err(|_| {
            PyTypeError::new_err(
                "a host method returned something else where the contract says a dict",
            )
        })?;
        dict.iter()
            .map(|(key, entry)| Ok((key.extract::<String>()?, entry.extract::<String>()?)))
            .collect()
    }
}

impl FromHost for (String, String) {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        value.extract()
    }
}

impl ToHost for BTreeMap<String, String> {
    fn to_host(self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        into_any(self, py)
    }
}

impl ToHost for BTreeMap<String, Vec<u8>> {
    fn to_host(self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let out = PyDict::new(py);
        for (k, v) in self {
            out.set_item(k, PyBytes::new(py, &v))?;
        }
        Ok(out.into_any().unbind())
    }
}

/// JSON values: `dict`/`list`/`str`/`int`/`float`/`bool`/`None`.
impl ToHost for Value {
    fn to_host(self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(crate::rt::snapshot_py::json_to_host(py, &self)?.unbind())
    }
}

impl FromHost for Value {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        crate::types::pydantic::depythonize(value).map_err(|e| PyValueError::new_err(e.to_string()))
    }
}

impl ToHost for Map<String, Value> {
    fn to_host(self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Value::Object(self).to_host(py)
    }
}

impl FromHost for Map<String, Value> {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        match Value::from_host(value)? {
            Value::Object(m) => Ok(m),
            other => Err(PyTypeError::new_err(format!(
                "a host method returned {} where the contract says a dict",
                json_kind(&other)
            ))),
        }
    }
}

fn json_kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "None",
        Value::Bool(_) => "bool",
        Value::Number(_) => "a number",
        Value::String(_) => "str",
        Value::Array(_) => "a list",
        Value::Object(_) => "a dict",
    }
}

/// The host's own object, untouched.
impl ToHost for HostValue {
    fn to_host(self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        match host_object(py, &self) {
            Some(obj) => Ok(obj.unbind()),
            None => Err(PyTypeError::new_err(
                "a native value of the crate cannot be handed to the host as an object",
            )),
        }
    }
}

impl FromHost for HostValue {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(HostValue::new(PyHost(Arc::new(value.clone().unbind()))))
    }
}

/// A `datetime` of the contracts, aware with its offset (to the second) as a
/// fixed `datetime.timezone`, or naive as it is.
impl ToHost for protocore::contracts::types::Timestamp {
    fn to_host(self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        crate::types::model_datetime::stamp_to_py_fixed(py, &self)
    }
}

/// The Python object a host value of the contracts' boxed kinds holds.
pub(crate) struct Raw(pub(crate) Py<PyAny>);

impl FromHost for Raw {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(Raw(value.clone().unbind()))
    }
}

impl ToHost for Raw {
    fn to_host(self, _py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(self.0)
    }
}

// ------------------------------------------------------------------ classes

/// The class the facade binds under `qualname`, read now (a test that
/// replaces it is seen by the next call).
pub(crate) fn facade_class<'py>(py: Python<'py>, qualname: &str) -> PyResult<Bound<'py, PyAny>> {
    let (module, name) = qualname
        .rsplit_once('.')
        .ok_or_else(|| PyValueError::new_err(format!("{qualname} is not a qualified name")))?;
    py.import(module)?.getattr(name)
}

static TYPE_ADAPTERS: PyOnceLock<Py<PyDict>> = PyOnceLock::new();

/// `pydantic.TypeAdapter(cls)`, one per class.
fn type_adapter<'py>(cls: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let py = cls.py();
    let cache = TYPE_ADAPTERS
        .get_or_init(py, || PyDict::new(py).unbind())
        .bind(py);
    if let Some(found) = cache.get_item(cls)? {
        return Ok(found);
    }
    let made = py
        .import("pydantic")?
        .getattr("TypeAdapter")?
        .call1((cls,))?;
    cache.set_item(cls, &made)?;
    Ok(made)
}

/// A serde value as an instance of the facade's class `qualname`.
pub(crate) fn model_to_host<T: Serialize>(
    py: Python<'_>,
    qualname: &str,
    value: &T,
) -> PyResult<Py<PyAny>> {
    let cls = facade_class(py, qualname)?;
    // An integer past 64 bits stands in the document as an object
    // (`protocore::json_utils::marker`): the text carries the number.
    let text = protocore::json_utils::marker::to_string(value)
        .map_err(|e| PyValueError::new_err(e.to_string()))?;
    if cls.hasattr("model_validate_json")? {
        return crate::types::pydantic::reading_own_text(|| {
            Ok(cls.call_method1("model_validate_json", (text,))?.unbind())
        });
    }
    Ok(type_adapter(&cls)?
        .call_method1("validate_json", (text,))?
        .unbind())
}

/// An instance of the facade's class `qualname` (or anything with the same
/// `model_dump_json()`) as a serde value.
pub(crate) fn model_from_host<T: DeserializeOwned>(
    value: &Bound<'_, PyAny>,
    qualname: &str,
) -> PyResult<T> {
    let py = value.py();
    let text: String = if value.hasattr("model_dump_json")? {
        value.call_method0("model_dump_json")?.extract()?
    } else {
        let cls = facade_class(py, qualname)?;
        let dumped = type_adapter(&cls)?.call_method1("dump_json", (value,))?;
        String::from_utf8_lossy(dumped.cast::<PyBytes>()?.as_bytes()).into_owned()
    };
    let read = if crate::types::model_bigint::may_hold(&text) {
        // A number past 64 bits is read whole by Python's reader, and stands
        // in the document (`types::model_bigint`); serde reads it as a float.
        crate::types::model_bigint::loads(py, &text)
            .and_then(|loaded| crate::types::pydantic::py_to_value(&loaded))
            .map_err(|e| e.to_string())
            .and_then(|document| crate::types::pydantic::load_value(document))
    } else {
        crate::types::pydantic::load_json(&text)
    };
    read.map_err(|e| {
        PyValueError::new_err(format!(
            "the host's {qualname} does not read as the contract's: {e}"
        ))
    })
}

/// The member of the facade's enumeration `qualname` whose value is `value`.
pub(crate) fn enum_to_host(py: Python<'_>, qualname: &str, value: &str) -> PyResult<Py<PyAny>> {
    Ok(facade_class(py, qualname)?.call1((value,))?.unbind())
}

/// The value of an enumeration member (or of the plain string the host gave).
pub(crate) fn enum_value(value: &Bound<'_, PyAny>) -> PyResult<String> {
    if let Ok(s) = value.cast::<PyString>() {
        // A `StrEnum` member is a `str` whose value is itself.
        return Ok(s.to_str()?.to_owned());
    }
    value.getattr("value")?.extract()
}

/// What a type of the crate that cannot cross yet raises.
pub(crate) fn waits_for_types(qualname: &str) -> PyErr {
    UnbuiltError::new_err(format!(
        "{qualname} is not built yet: the binding cannot hand it to the host or read it back \
         until the types area builds it natively"
    ))
}

/// A model of the contracts crossing through the facade's class.
macro_rules! model {
    ($($t:ty => $q:literal),* $(,)?) => {$(
        impl ToHost for $t {
            fn to_host(self, py: Python<'_>) -> PyResult<Py<PyAny>> {
                model_to_host(py, $q, &self)
            }
        }
        impl FromHost for $t {
            fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
                model_from_host(value, $q)
            }
        }
    )*};
}

/// `LLMRequest`: the model, with the placement hints of
/// `extra["cache_breakpoints"]` as the `CacheBreakpoint` dataclasses the
/// reference puts there (`query.py:1757`), not the dicts they serialise to.
impl ToHost for c::LLMRequest {
    fn to_host(self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        llm_request_to_host(py, Arc::new(self), &|_, _| Ok(None))
    }
}

/// The Python object a caller already has for a message of a request
/// (`engine.history`'s own), `None` for one to make.
pub(crate) type KnownMessage<'f> =
    dyn Fn(Python<'_>, &Arc<c::Message>) -> PyResult<Option<Py<PyAny>>> + 'f;

/// An `LLMRequest` as the host's model over the crate's value, nothing of it
/// dumped and parsed again: the request is the extension's `LLMRequest` over
/// `request` itself, its messages the objects `known` has for them or new
/// `Message` objects over the same allocations, its tools the extension's
/// `ToolDefinition` objects, its `cache_breakpoints` hints `CacheBreakpoint`
/// dataclasses. What the model records as supplied is what a request read
/// back from its dump records (every field of the request and of each
/// message the dump writes), as the conversion through JSON recorded it.
pub(crate) fn llm_request_to_host(
    py: Python<'_>,
    request: Arc<c::LLMRequest>,
    known: &KnownMessage<'_>,
) -> PyResult<Py<PyAny>> {
    use crate::types::contracts::{llm, types};
    use crate::types::pydantic::GivenFields;
    use std::borrow::Cow;
    // The facade's class read at each call, as the other models are: a class
    // the host put in its place is made from the request's dump.
    let class = facade_class(py, "protocore.contracts.llm.LLMRequest")?;
    if !llm::is_llm_request_class(&class) {
        return llm_request_from_dump(py, &request);
    }
    let empty = PyDict::new(py);
    let messages = PyList::empty(py);
    for message in &request.messages {
        match known(py, message)? {
            Some(object) => messages.append(object)?,
            None => {
                let mut names: Vec<Cow<'static, str>> =
                    MESSAGE_DUMPED.iter().map(|n| Cow::Borrowed(*n)).collect();
                if message.reasoning_items.is_some() {
                    names.push(Cow::Borrowed("reasoning_items"));
                }
                messages.append(types::message_over(
                    py,
                    message.clone(),
                    &empty,
                    GivenFields::flat(names),
                )?)?;
            }
        }
    }
    let tools = PyList::empty(py);
    for tool in &request.tools {
        tools.append(types::tool_definition_to_py(py, tool.clone())?)?;
    }
    let extra = PyDict::new(py);
    for (key, value) in &request.extra {
        let value = match (key.as_str(), value) {
            ("cache_breakpoints", Value::Array(hints)) => {
                let class = py
                    .import("protocore.contracts.llm")?
                    .getattr("CacheBreakpoint")?;
                let mut built = Vec::with_capacity(hints.len());
                for hint in hints {
                    let kwargs = json_to_py(py, hint)?;
                    built.push(class.call((), Some(kwargs.bind(py).cast::<PyDict>()?))?);
                }
                PyList::new(py, built)?.into_any().unbind()
            }
            _ => json_to_py(py, value)?,
        };
        extra.set_item(key, value)?;
    }
    let kwargs = PyDict::new(py);
    kwargs.set_item("messages", messages)?;
    kwargs.set_item("tools", tools)?;
    kwargs.set_item("extra", extra)?;
    let given = GivenFields::flat(REQUEST_DUMPED.iter().map(|n| Cow::Borrowed(*n)).collect());
    llm::llm_request_over(py, request, &kwargs, given)
}

/// An `LLMRequest` of a class the host put in the facade's place: made from
/// the request's dump, its `cache_breakpoints` hints as `CacheBreakpoint`
/// dataclasses.
fn llm_request_from_dump(py: Python<'_>, request: &c::LLMRequest) -> PyResult<Py<PyAny>> {
    let request = model_to_host(py, "protocore.contracts.llm.LLMRequest", request)?;
    let extra = request.bind(py).getattr("extra")?;
    if let Ok(extra) = extra.cast::<PyDict>()
        && let Some(hints) = extra.get_item("cache_breakpoints")?
        && let Ok(hints) = hints.cast::<PyList>()
    {
        let class = py
            .import("protocore.contracts.llm")?
            .getattr("CacheBreakpoint")?;
        let mut built = Vec::with_capacity(hints.len());
        for hint in hints.iter() {
            let kwargs = hint.cast::<PyDict>()?;
            built.push(class.call((), Some(kwargs))?);
        }
        extra.set_item("cache_breakpoints", PyList::new(py, built)?)?;
    }
    Ok(request)
}

/// The fields an `LLMRequest`'s dump writes: all of them.
const REQUEST_DUMPED: [&str; 8] = [
    "model",
    "messages",
    "tools",
    "max_tokens",
    "temperature",
    "extra",
    "observability",
    "close_finished_tool_calls_after",
];

/// The fields a `Message`'s dump writes; `reasoning_items` only when it
/// holds some.
const MESSAGE_DUMPED: [&str; 5] = [
    "role",
    "content_blocks",
    "reasoning_content",
    "created_at",
    "metadata",
];

impl FromHost for c::LLMRequest {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        model_from_host(value, "protocore.contracts.llm.LLMRequest")
    }
}

/// A model the crate keeps without a serde reader: it goes to the host,
/// and coming back it waits for the types area.
macro_rules! model_out {
    ($($t:ty => $q:literal),* $(,)?) => {$(
        impl ToHost for $t {
            fn to_host(self, py: Python<'_>) -> PyResult<Py<PyAny>> {
                model_to_host(py, $q, &self)
            }
        }
        impl FromHost for $t {
            fn from_host(_value: &Bound<'_, PyAny>) -> PyResult<Self> {
                Err(waits_for_types($q))
            }
        }
    )*};
}

/// A type the crate keeps without a serde form.
macro_rules! waits {
    ($($t:ty => $q:literal),* $(,)?) => {$(
        impl ToHost for $t {
            fn to_host(self, _py: Python<'_>) -> PyResult<Py<PyAny>> {
                Err(waits_for_types($q))
            }
        }
        impl FromHost for $t {
            fn from_host(_value: &Bound<'_, PyAny>) -> PyResult<Self> {
                Err(waits_for_types($q))
            }
        }
    )*};
}

/// A `StrEnum` of the pin that the crate translates with `str_enum!`.
macro_rules! str_enum {
    ($($t:ty => $q:literal),* $(,)?) => {$(
        impl ToHost for $t {
            fn to_host(self, py: Python<'_>) -> PyResult<Py<PyAny>> {
                enum_to_host(py, $q, self.as_str())
            }
        }
        impl FromHost for $t {
            fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
                enum_value(value)?.parse().map_err(PyValueError::new_err)
            }
        }
    )*};
}

/// A `StrEnum` of the pin that the crate translates as a `WireEnum`.
macro_rules! wire_enum {
    ($($t:ty => $q:literal),* $(,)?) => {$(
        impl ToHost for $t {
            fn to_host(self, py: Python<'_>) -> PyResult<Py<PyAny>> {
                use protocore::contracts::types::lax::document::WireEnum;
                enum_to_host(py, $q, self.value())
            }
        }
        impl FromHost for $t {
            fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
                use protocore::contracts::types::lax::document::WireEnum;
                let text = enum_value(value)?;
                <$t>::from_value(&text).ok_or_else(|| {
                    PyValueError::new_err(format!("{text:?} is not a valid {}", $q))
                })
            }
        }
    )*};
}

/// `Event`: the extension's own model over the crate's value, its payload a
/// dict made once, without a dump and a parse of the whole envelope (a
/// snapshot event carries the run's history); a class the host put in the
/// facade's place is made from the dump.
impl ToHost for c::Event {
    fn to_host(self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        use crate::types::contracts::types;
        use std::borrow::Cow;
        let class = facade_class(py, EVENT)?;
        let event = crate::rt::snapshot_py::event_in_set_order(py, Cow::Owned(self))?;
        let this = event.into_owned();
        if !types::is_event_class(&class) {
            return model_to_host(py, EVENT, &this);
        }
        let kwargs = PyDict::new(py);
        kwargs.set_item(
            "payload",
            crate::rt::snapshot_py::json_object_to_host(py, &this.payload)?,
        )?;
        // What a dump of every field read back records as supplied.
        let given = crate::types::pydantic::GivenFields::flat(
            EVENT_DUMPED.iter().map(|n| Cow::Borrowed(*n)).collect(),
        );
        types::event_over(py, Arc::new(this), &kwargs, given)
    }
}

impl FromHost for c::Event {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        model_from_host(value, EVENT)
    }
}

const EVENT: &str = "protocore.contracts.types.Event";
/// The fields an `Event`'s dump writes.
const EVENT_DUMPED: [&str; 5] = ["id", "run_id", "name", "payload", "created_at"];

model! {
    c::EvidenceProducerBinding => "protocore.contracts.evidence.EvidenceProducerBinding",
    c::HookResult => "protocore.contracts.hooks.HookResult",
    c::HookSpec => "protocore.contracts.hooks.HookSpec",
    c::LLMResponse => "protocore.contracts.llm.LLMResponse",
    c::LLMStreamEvent => "protocore.contracts.llm.LLMStreamEvent",
    c::ProviderDelta => "protocore.contracts.llm.ProviderDelta",
    c::VisionSupport => "protocore.contracts.llm.VisionSupport",
    c::MemoryHit => "protocore.contracts.memory.MemoryHit",
    c::MemoryProvenance => "protocore.contracts.memory.MemoryProvenance",
    c::MemoryRecord => "protocore.contracts.memory.MemoryRecord",
    c::MemoryWriteRequest => "protocore.contracts.memory.MemoryWriteRequest",
    c::MemoryWriteResult => "protocore.contracts.memory.MemoryWriteResult",
    c::MemoryWriteVerdict => "protocore.contracts.memory.MemoryWriteVerdict",
    c::LifecycleContext => "protocore.contracts.middleware.LifecycleContext",
    c::LifecycleOutcome => "protocore.contracts.middleware.LifecycleOutcome",
    c::LifecycleScope => "protocore.contracts.middleware.LifecycleScope",
    c::RequestManifest => "protocore.contracts.observability.RequestManifest",
    c::TransportCallSpec => "protocore.contracts.resilience.TransportCallSpec",
    c::Hit => "protocore.contracts.search.Hit",
    c::IndexDoc => "protocore.contracts.search.IndexDoc",
    c::SkillBundle => "protocore.contracts.skills.SkillBundle",
    c::SkillFileRef => "protocore.contracts.skills.SkillFileRef",
    c::SkillIndexEntry => "protocore.contracts.skills.SkillIndexEntry",
    c::SkillUpsertInput => "protocore.contracts.skills.SkillUpsertInput",
    c::ToolInvocationRecord => "protocore.contracts.tool_outcome.ToolInvocationRecord",
    c::ToolGroup => "protocore.contracts.tool_registry.ToolGroup",
    c::ToolVisibilityPolicy => "protocore.contracts.tool_registry.ToolVisibilityPolicy",
    c::BlobMetadata => "protocore.contracts.types.BlobMetadata",
    c::Message => "protocore.contracts.types.Message",
    c::Run => "protocore.contracts.types.Run",
    c::Session => "protocore.contracts.types.Session",
    c::SkillManifest => "protocore.contracts.types.SkillManifest",
    c::SubagentDef => "protocore.contracts.types.SubagentDef",
    c::SubagentTask => "protocore.contracts.types.SubagentTask",
    c::Todo => "protocore.contracts.types.Todo",
    c::ToolDefinition => "protocore.contracts.types.ToolDefinition",
    c::WorkspaceHit => "protocore.contracts.workspace.WorkspaceHit",
    c::WorkspaceUnit => "protocore.contracts.workspace.WorkspaceUnit",
    c::WorkspaceWriteOutcome => "protocore.contracts.workspace.WorkspaceWriteOutcome",
}

model_out! {
    c::WorkSpec => "protocore.contracts.background.WorkSpec",
}

impl ToHost for c::TaskRecord {
    fn to_host(self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        model_to_host(py, "protocore.contracts.background.TaskRecord", &self)
    }
}

/// A `TaskRecord` (a dataclass) read field by field, the way the reference
/// reads one; a field the object lacks takes the dataclass default.
impl FromHost for c::TaskRecord {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        fn opt<'py, T: FromHost>(v: &Bound<'py, PyAny>, name: &str) -> PyResult<Option<T>> {
            match v.getattr(name) {
                Ok(x) => Option::<T>::from_host(&x),
                Err(_) => Ok(None),
            }
        }
        let id: String = value.getattr("id")?.extract()?;
        let session_id: String = value.getattr("session_id")?.extract()?;
        let mut record = c::TaskRecord::new(id, session_id);
        if let Some(kind) = opt::<Raw>(value, "kind")? {
            let text = enum_value(kind.0.bind(value.py()))?;
            record.kind = protocore::contracts::background::TaskKind::from_value(&text)
                .ok_or_else(|| PyValueError::new_err(format!("{text:?} is not a task kind")))?;
        }
        record.owner_scope = opt(value, "owner_scope")?.unwrap_or_default();
        if let Some(status) = opt::<Raw>(value, "status")? {
            record.status = enum_value(status.0.bind(value.py()))?;
        }
        record.label = opt(value, "label")?.unwrap_or_default();
        record.started_at = opt(value, "started_at")?;
        record.finished_at = opt(value, "finished_at")?;
        record.exit_code = opt(value, "exit_code")?;
        record.error = opt(value, "error")?.unwrap_or_default();
        record.timeout_seconds = opt(value, "timeout_seconds")?;
        record.expected_seconds = opt(value, "expected_seconds")?;
        record.notify_on_finish = opt(value, "notify_on_finish")?.unwrap_or_default();
        record.tool_call_id = opt(value, "tool_call_id")?.unwrap_or_default();
        record.agent = opt::<c::AgentRef>(value, "agent")?;
        Ok(record)
    }
}

impl FromHost for c::AgentRef {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(c::AgentRef {
            name: value.getattr("name")?.extract()?,
            child_run_id: value
                .getattr("child_run_id")
                .ok()
                .map(|v| v.extract())
                .transpose()?
                .unwrap_or_default(),
        })
    }
}

/// `LoopConstants` of the host: a native one hands over its own snapshot,
/// any other object is read field by field (`types::runtime_constants`).
impl FromHost for c::SharedLoopConstants {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        crate::types::runtime_constants::snapshot_of(value)
    }
}

impl ToHost for c::SharedLoopConstants {
    fn to_host(self, _py: Python<'_>) -> PyResult<Py<PyAny>> {
        Err(waits_for_types(
            "protocore.contracts.runtime_constants.LoopConstants (a native snapshot as a Python object)",
        ))
    }
}

/// `RetrievalSettings` (`contracts/tool_retrieval.py:36`), a frozen
/// dataclass of numbers: built with the facade's class from the fields, and
/// read back attribute by attribute.
const RETRIEVAL_SETTINGS: &str = "protocore.contracts.tool_retrieval.RetrievalSettings";

impl ToHost for c::RetrievalSettings {
    fn to_host(self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let kwargs = PyDict::new(py);
        kwargs.set_item("name_weight", self.name_weight)?;
        kwargs.set_item("search_hint_weight", self.search_hint_weight)?;
        kwargs.set_item("summary_weight", self.summary_weight)?;
        kwargs.set_item("description_weight", self.description_weight)?;
        kwargs.set_item("parameters_weight", self.parameters_weight)?;
        kwargs.set_item("bm25_k1", self.bm25_k1)?;
        kwargs.set_item("bm25_b", self.bm25_b)?;
        kwargs.set_item("lexicon_weight", self.lexicon_weight)?;
        kwargs.set_item("fusion_rank_constant", self.fusion_rank_constant)?;
        Ok(facade_class(py, RETRIEVAL_SETTINGS)?
            .call((), Some(&kwargs))?
            .unbind())
    }
}

impl FromHost for c::RetrievalSettings {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        let float = |name: &str| -> PyResult<f64> { value.getattr(name)?.extract() };
        Ok(Self {
            name_weight: float("name_weight")?,
            search_hint_weight: float("search_hint_weight")?,
            summary_weight: float("summary_weight")?,
            description_weight: float("description_weight")?,
            parameters_weight: float("parameters_weight")?,
            bm25_k1: float("bm25_k1")?,
            bm25_b: float("bm25_b")?,
            lexicon_weight: float("lexicon_weight")?,
            fusion_rank_constant: value.getattr("fusion_rank_constant")?.extract()?,
        })
    }
}

/// `dict[<enum>, str]` keyed by the enumeration's members.
pub(crate) struct EnumKeyed(pub(crate) &'static str, pub(crate) BTreeMap<String, String>);

impl ToHost for EnumKeyed {
    fn to_host(self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let out = PyDict::new(py);
        for (k, v) in self.1 {
            out.set_item(enum_to_host(py, self.0, &k)?, v)?;
        }
        Ok(out.into_any().unbind())
    }
}

waits! {
    c::PendingInterrupt => "protocore.contracts.interrupt.PendingInterrupt",
    c::ToolDocument => "protocore.contracts.tool_retrieval.ToolDocument",
    c::ContextBundle => "protocore.runtime.context.manager.ContextBundle",
    c::LifecycleFailure => "protocore.contracts.middleware.LifecycleFailure",
}

const PERMISSION_MODULE: &str = "protocore.runtime.tool_permission";

/// `ToolPermissionDecision` (`runtime/tool_permission.py:136`): the facade's
/// frozen dataclass, built from its five fields and read back attribute by
/// attribute. `modified_input` is the hook's dict and crosses as JSON data (a
/// value JSON cannot carry is a `TypeError`, as for every map of the port).
impl ToHost for c::ToolPermissionDecision {
    fn to_host(self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let kwargs = PyDict::new(py);
        let outcome = format!("{PERMISSION_MODULE}.ToolPermissionOutcome");
        let stage = format!("{PERMISSION_MODULE}.PermissionStage");
        kwargs.set_item(
            "outcome",
            enum_to_host(py, &outcome, self.outcome.as_str())?,
        )?;
        kwargs.set_item("reason", self.reason)?;
        kwargs.set_item("stage", enum_to_host(py, &stage, self.stage.as_str())?)?;
        kwargs.set_item("modified_input", self.modified_input.to_host(py)?)?;
        kwargs.set_item("approval_token", self.approval_token)?;
        Ok(
            facade_class(py, &format!("{PERMISSION_MODULE}.ToolPermissionDecision"))?
                .call((), Some(&kwargs))?
                .unbind(),
        )
    }
}

impl FromHost for c::ToolPermissionDecision {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        let outcome = enum_value(&value.getattr("outcome")?)?;
        let stage = enum_value(&value.getattr("stage")?)?;
        // The reason is the policy's own object when it is not text: it is
        // read as the text it formats as.
        let reason = value.getattr("reason")?;
        Ok(Self {
            outcome: protocore::runtime::tool_permission::ToolPermissionOutcome::from_value(
                &outcome,
            )
            .ok_or_else(|| {
                PyValueError::new_err(format!("{outcome:?} is not a ToolPermissionOutcome"))
            })?,
            reason: reason.str()?.to_string_lossy().into_owned(),
            stage: protocore::runtime::tool_permission::PermissionStage::from_value(&stage)
                .ok_or_else(|| {
                    PyValueError::new_err(format!("{stage:?} is not a PermissionStage"))
                })?,
            modified_input: Option::<Map<String, Value>>::from_host(
                &value.getattr("modified_input")?,
            )?,
            approval_token: Option::<String>::from_host(&value.getattr("approval_token")?)?,
        })
    }
}

/// `LifecycleRegistration` (`contracts/middleware.py`): read from the
/// object's fields by the hook area's reader (the handler becomes a call of
/// the host's own callable). Handing the crate's registration to the host
/// would need the host callable back, which a native handler no longer is.
impl ToHost for c::LifecycleRegistration {
    fn to_host(self, _py: Python<'_>) -> PyResult<Py<PyAny>> {
        Err(waits_for_types(
            "protocore.contracts.middleware.LifecycleRegistration.handler (a native handler as a Python callable)",
        ))
    }
}

impl FromHost for c::LifecycleRegistration {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        crate::bind::hooks::registration_from_host(value)
    }
}

/// A tool's result: what is not a `ToolResult` (`isinstance`) is refused
/// with the class the dispatcher answers as a non-`ToolResult` shape.
impl ToHost for c::ToolResult {
    fn to_host(self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        model_to_host(py, "protocore.contracts.types.ToolResult", &self)
    }
}

impl FromHost for c::ToolResult {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        let py = value.py();
        let class = facade_class(py, "protocore.contracts.types.ToolResult")?;
        if !value.is_instance(&class)? {
            return Err(crate::bind::dispatch::NonToolResultShape::new_err(
                value.get_type().name()?.to_string(),
            ));
        }
        let mut result: c::ToolResult =
            model_from_host(value, "protocore.contracts.types.ToolResult")?;
        // `evidence_records` holds `EvidenceRecord` instances only (the
        // model refuses anything else) and no dump carries them: each is
        // read off the object into the crate's record.
        let held = value.getattr("evidence_records")?;
        if held.is_truthy()? {
            let record_class = facade_class(py, "protocore.contracts.evidence.EvidenceRecord")?;
            let mut records = Vec::new();
            for item in held.try_iter()? {
                let item = item?;
                if !item.is_instance(&record_class)? {
                    // Not a record: the count stands and the dispatcher
                    // refuses the result loudly.
                    result.evidence_given = result.evidence_given.max(1);
                    return Ok(result);
                }
                records.push(model_from_host::<
                    protocore::contracts::evidence::EvidenceRecord,
                >(
                    &item, "protocore.contracts.evidence.EvidenceRecord"
                )?);
            }
            result.evidence_records = records;
            result.evidence_given = 0;
        }
        Ok(result)
    }
}

/// A `TurnEvent` the host made (a policy's event source) is read into the
/// crate's envelope; the crate hands its own to the host through the drive,
/// never through this conversion.
impl ToHost for c::TurnEvent {
    fn to_host(self, _py: Python<'_>) -> PyResult<Py<PyAny>> {
        Err(waits_for_types(
            "protocore.runtime.events.envelope.TurnEvent",
        ))
    }
}

impl FromHost for c::TurnEvent {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        crate::rt::callable::turn_event_from_py(value)
    }
}

/// `TokenUsage` (`runtime/usage.py`): the facade's dataclass of the eight
/// counters, built from them and read back attribute by attribute.
const TOKEN_USAGE: &str = "protocore.runtime.usage.TokenUsage";
const TOKEN_USAGE_FIELDS: [&str; 8] = [
    "input_tokens",
    "output_tokens",
    "cache_read_tokens",
    "cache_creation_tokens",
    "this_turn_input",
    "this_turn_output",
    "this_turn_cache_read",
    "this_turn_cache_creation",
];

impl ToHost for c::TokenUsage {
    fn to_host(self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let kwargs = PyDict::new(py);
        let values = [
            self.input_tokens,
            self.output_tokens,
            self.cache_read_tokens,
            self.cache_creation_tokens,
            self.this_turn_input,
            self.this_turn_output,
            self.this_turn_cache_read,
            self.this_turn_cache_creation,
        ];
        for (name, value) in TOKEN_USAGE_FIELDS.iter().zip(values) {
            kwargs.set_item(name, value)?;
        }
        Ok(facade_class(py, TOKEN_USAGE)?
            .call((), Some(&kwargs))?
            .unbind())
    }
}

impl FromHost for c::TokenUsage {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        let mut read = [0i64; 8];
        for (slot, name) in read.iter_mut().zip(TOKEN_USAGE_FIELDS) {
            *slot = value.getattr(name)?.extract()?;
        }
        Ok(Self {
            input_tokens: read[0],
            output_tokens: read[1],
            cache_read_tokens: read[2],
            cache_creation_tokens: read[3],
            this_turn_input: read[4],
            this_turn_output: read[5],
            this_turn_cache_read: read[6],
            this_turn_cache_creation: read[7],
        })
    }
}

/// `EffortRequest(tenant_id, run_id, session_id, turn_id, model, message,
/// base_effort)` (`contracts/reasoning_effort.py:34`), the facade's frozen
/// dataclass built from the fields; read back attribute by attribute.
const EFFORT_REQUEST: &str = "protocore.contracts.reasoning_effort.EffortRequest";

impl ToHost for c::EffortRequest {
    fn to_host(self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let kwargs = PyDict::new(py);
        kwargs.set_item("tenant_id", self.tenant_id)?;
        kwargs.set_item("run_id", self.run_id)?;
        kwargs.set_item("session_id", self.session_id)?;
        kwargs.set_item("turn_id", self.turn_id)?;
        kwargs.set_item("model", self.model)?;
        match self.message {
            Some(message) => kwargs.set_item("message", message.to_host(py)?)?,
            None => kwargs.set_item("message", py.None())?,
        }
        kwargs.set_item("base_effort", self.base_effort)?;
        Ok(facade_class(py, EFFORT_REQUEST)?
            .call((), Some(&kwargs))?
            .unbind())
    }
}

impl FromHost for c::EffortRequest {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        let message = value.getattr("message")?;
        Ok(Self {
            tenant_id: value.getattr("tenant_id")?.extract()?,
            run_id: value.getattr("run_id")?.extract()?,
            session_id: value.getattr("session_id")?.extract()?,
            turn_id: value.getattr("turn_id")?.extract()?,
            model: value.getattr("model")?.extract()?,
            message: if message.is_none() {
                None
            } else {
                Some(c::Message::from_host(&message)?)
            },
            base_effort: value.getattr("base_effort")?.extract()?,
        })
    }
}

/// `TurnContextRequest(tenant_id, run_id, session_id, turn_id, model)`
/// (`contracts/turn_context.py:30`), built and read the same way.
const TURN_CONTEXT_REQUEST: &str = "protocore.contracts.turn_context.TurnContextRequest";

impl ToHost for c::TurnContextRequest {
    fn to_host(self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let kwargs = PyDict::new(py);
        kwargs.set_item("tenant_id", self.tenant_id)?;
        kwargs.set_item("run_id", self.run_id)?;
        kwargs.set_item("session_id", self.session_id)?;
        kwargs.set_item("turn_id", self.turn_id)?;
        kwargs.set_item("model", self.model)?;
        Ok(facade_class(py, TURN_CONTEXT_REQUEST)?
            .call((), Some(&kwargs))?
            .unbind())
    }
}

impl FromHost for c::TurnContextRequest {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(Self {
            tenant_id: value.getattr("tenant_id")?.extract()?,
            run_id: value.getattr("run_id")?.extract()?,
            session_id: value.getattr("session_id")?.extract()?,
            turn_id: value.getattr("turn_id")?.extract()?,
            model: value.getattr("model")?.extract()?,
        })
    }
}

/// `ToolContext(tenant_id=, run_id=, session_id=, work_scope=, evidence=,
/// run_state=, metadata=)`: the run state is the host's own object for the
/// crate's handle, written first with what the crate's dispatch changed.
/// `ToolContext.metadata` as the host reads it: the names the crate states as
/// lists are the pin's frozensets, and the live policy is the pin's model.
pub(crate) fn meta_map_to_host<'py>(
    py: Python<'py>,
    map: protocore::contracts::tools::MetaMap,
) -> PyResult<Bound<'py, PyDict>> {
    const SETS: [&str; 4] = [
        "protocore.tool_allowlist",
        "protocore.advertised_tools",
        "protocore.tools_loaded_this_step",
        "protocore.tool_group_rules_given",
    ];
    let metadata = PyDict::new(py);
    for (key, value) in map {
        let value = match value {
            protocore::contracts::tools::MetaValue::Json(Value::Array(items))
                if SETS.contains(&key.as_str()) =>
            {
                let items = Value::Array(items).to_host(py)?;
                pyo3::types::PyFrozenSet::new(py, items.bind(py).try_iter()?.flatten())?
                    .into_any()
                    .unbind()
            }
            protocore::contracts::tools::MetaValue::Json(v)
                if key == "protocore.tool_visibility_policy" && v.is_object() =>
            {
                model_to_host(
                    py,
                    "protocore.contracts.tool_registry.ToolVisibilityPolicy",
                    &v,
                )?
            }
            protocore::contracts::tools::MetaValue::Json(v) => v.to_host(py)?,
            protocore::contracts::tools::MetaValue::Host(h) => h.to_host(py)?,
        };
        metadata.set_item(key, value)?;
    }
    Ok(metadata)
}

impl ToHost for c::ToolContext {
    fn to_host(self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        use crate::bind::contracts_core::run_state::{host_state, push_native_writes};
        let kwargs = PyDict::new(py);
        kwargs.set_item("tenant_id", self.tenant_id)?;
        kwargs.set_item("run_id", self.run_id)?;
        kwargs.set_item("session_id", self.session_id)?;
        kwargs.set_item("work_scope", self.work_scope)?;
        match &self.evidence {
            Some(evidence) => kwargs.set_item(
                "evidence",
                model_to_host(
                    py,
                    "protocore.contracts.evidence.ToolEvidenceContext",
                    evidence,
                )?,
            )?,
            None => kwargs.set_item("evidence", py.None())?,
        }
        match &self.run_state {
            Some(handle) => {
                let Some(state) = host_state(py, handle) else {
                    return Err(UnbuiltError::new_err(
                        "protocore.contracts.tools.ToolContext is not built yet: a run state the \
                         crate made itself has no Python object to hand to the host",
                    ));
                };
                push_native_writes(&state, handle)?;
                kwargs.set_item("run_state", state)?;
            }
            None => kwargs.set_item("run_state", py.None())?,
        }
        let metadata = meta_map_to_host(py, self.metadata)?;
        kwargs.set_item("metadata", metadata)?;
        Ok(facade_class(py, "protocore.contracts.tools.ToolContext")?
            .call((), Some(&kwargs))?
            .unbind())
    }
}

impl FromHost for c::ToolContext {
    fn from_host(_value: &Bound<'_, PyAny>) -> PyResult<Self> {
        Err(waits_for_types("protocore.contracts.tools.ToolContext"))
    }
}

str_enum! {
    c::HookEvent => "protocore.contracts.types.HookEvent",
    c::RunStatus => "protocore.contracts.types.RunStatus",
    c::RegistrationKind => "protocore.contracts.middleware.RegistrationKind",
    c::ResilienceErrorClass => "protocore.contracts.resilience.ResilienceErrorClass",
    c::TurnCoordinate => "protocore.contracts.turn_policy.TurnCoordinate",
}

wire_enum! {
    c::MemoryScope => "protocore.contracts.memory.MemoryScope",
    c::WorkspaceScope => "protocore.contracts.workspace.WorkspaceScope",
    c::WorkspaceLifecycle => "protocore.contracts.workspace.WorkspaceLifecycle",
}

impl ToHost for c::LoopState {
    fn to_host(self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let value = serde_json::to_value(self).map_err(|e| PyValueError::new_err(e.to_string()))?;
        let Value::String(text) = value else {
            return Err(PyValueError::new_err("LoopState has no string value"));
        };
        enum_to_host(py, "protocore.runtime.loop_state.LoopState", &text)
    }
}

impl FromHost for c::LoopState {
    fn from_host(value: &Bound<'_, PyAny>) -> PyResult<Self> {
        serde_json::from_value(Value::String(enum_value(value)?))
            .map_err(|e| PyValueError::new_err(e.to_string()))
    }
}

/// Positional and keyword arguments of one host call, made into Python
/// objects on the loop's thread.
#[derive(Default)]
pub(crate) struct Args {
    pos: Vec<Box<dyn ArgValue>>,
    kw: Vec<(&'static str, Box<dyn ArgValue>)>,
}

/// One argument, boxed so a call can carry values of different types.
pub(crate) trait ArgValue: Send {
    fn make(self: Box<Self>, py: Python<'_>) -> PyResult<Py<PyAny>>;
}

impl<T: ToHost> ArgValue for T {
    fn make(self: Box<Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        (*self).to_host(py)
    }
}

impl Args {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// A positional argument.
    pub(crate) fn pos(mut self, value: impl ToHost) -> Self {
        self.pos.push(Box::new(value));
        self
    }

    /// A positional argument made on the loop's thread by `value`.
    pub(crate) fn pos_with(mut self, value: impl ArgValue + 'static) -> Self {
        self.pos.push(Box::new(value));
        self
    }

    /// A keyword argument.
    pub(crate) fn kw(mut self, name: &'static str, value: impl ToHost) -> Self {
        self.kw.push((name, Box::new(value)));
        self
    }

    /// A keyword argument passed only when it is not the Protocol's default
    /// `None`: a host whose method does not take it still answers.
    pub(crate) fn kw_opt<T: ToHost>(self, name: &'static str, value: Option<T>) -> Self {
        match value {
            Some(v) => self.kw(name, v),
            None => self,
        }
    }

    /// The tuple and the dict of the call.
    pub(crate) fn build<'py>(
        self,
        py: Python<'py>,
    ) -> PyResult<(Bound<'py, PyTuple>, Option<Bound<'py, PyDict>>)> {
        let pos = self
            .pos
            .into_iter()
            .map(|a| a.make(py))
            .collect::<PyResult<Vec<_>>>()?;
        let tuple = PyTuple::new(py, pos)?;
        if self.kw.is_empty() {
            return Ok((tuple, None));
        }
        let kwargs = PyDict::new(py);
        for (name, value) in self.kw {
            kwargs.set_item(name, value.make(py)?)?;
        }
        Ok((tuple, Some(kwargs)))
    }
}
