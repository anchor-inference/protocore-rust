// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.contracts.observability` under the model base, over the crate's
//! (`protocore::contracts::observability`).

use protocore::contracts::observability::{ManifestValue, RequestManifest};
use protocore::contracts::types::ContractModel;
use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyFrozenSet, PyInt, PyList, PyTuple};

use crate::bind::leaves::{add_function, facade_attr};

use crate::frozen_py_model;

const MODULE: &str = "protocore.contracts.observability";

fn checked<T: ContractModel>(value: &T) -> Result<(), String> {
    value.validate()
}

frozen_py_model!(
    PyManifestValue,
    "ManifestValue",
    "protocore.contracts.observability",
    ManifestValue,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyManifestValue, "ManifestValue");
crate::model_pydantic_schema!(PyManifestValue);

frozen_py_model!(
    PyRequestManifest,
    "RequestManifest",
    "protocore.contracts.observability",
    RequestManifest,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyRequestManifest, "RequestManifest");
crate::model_pydantic_schema!(PyRequestManifest);

const SLOTS: [&str; 4] = ["system_prompt", "messages", "tools", "extra"];
const MODEL_VISIBLE: [&str; 4] = [
    "role",
    "content_blocks",
    "reasoning_content",
    "reasoning_items",
];
const SCHEMA_KEY: &str = "manifest_schema_version";
const SCHEMA_VERSION: i64 = 1;

#[pymethods]
impl PyManifestValue {
    #[getter]
    fn is_inline(slf: &Bound<'_, Self>) -> PyResult<bool> {
        Ok(!slf.getattr("inline")?.is_none())
    }
}

fn slots_exclude(py: Python<'_>) -> PyResult<Bound<'_, PyDict>> {
    let exclude = PyDict::new(py);
    for slot in SLOTS {
        exclude.set_item(slot, pyo3::types::PySet::new(py, ["blob_ref"])?)?;
    }
    Ok(exclude)
}

#[pymethods]
impl PyRequestManifest {
    /// SHA-256 of this manifest's canonical serialisation, as hex.
    #[getter]
    fn manifest_id(slf: &Bound<'_, Self>) -> PyResult<String> {
        let py = slf.py();
        let bytes = slf.call_method0("identity_bytes")?;
        py.import("hashlib")?
            .call_method1("sha256", (bytes,))?
            .call_method0("hexdigest")?
            .extract()
    }

    /// The bytes `manifest_id` is taken over.
    fn identity_bytes<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        let kwargs = PyDict::new(py);
        kwargs.set_item("mode", "json")?;
        kwargs.set_item("exclude", slots_exclude(py)?)?;
        let dumped = slf.call_method("model_dump", (), Some(&kwargs))?;
        canonical_bytes(&dumped)
    }

    /// A copy naming where the host stored each oversized body.
    fn with_blob_refs<'py>(
        slf: &Bound<'py, Self>,
        refs: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        let mut unknown: Vec<Bound<'py, PyAny>> = Vec::new();
        for key in refs.try_iter()? {
            let key = key?;
            if !SLOTS.iter().any(|slot| key.eq(slot).unwrap_or(false)) {
                unknown.push(key);
            }
        }
        if !unknown.is_empty() {
            let list = PyList::new(py, unknown)?;
            let sorted = py.import("builtins")?.getattr("sorted")?.call1((list,))?;
            return Err(PyValueError::new_err(format!(
                "not manifest value slots: {}",
                sorted.repr()?
            )));
        }
        let updates = PyDict::new(py);
        for pair in refs.call_method0("items")?.try_iter()? {
            let (slot, reference): (Bound<'py, PyAny>, Bound<'py, PyAny>) = pair?.extract()?;
            let value = slf.getattr(slot.str()?.to_str()?)?;
            let change = PyDict::new(py);
            change.set_item("blob_ref", reference)?;
            let kwargs = PyDict::new(py);
            kwargs.set_item("update", change)?;
            updates.set_item(slot, value.call_method("model_copy", (), Some(&kwargs))?)?;
        }
        let kwargs = PyDict::new(py);
        kwargs.set_item("update", updates)?;
        slf.call_method("model_copy", (), Some(&kwargs))
    }
}

/// `json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=False, default=_json_default)`, UTF-8.
fn canonical_bytes<'py>(value: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let py = value.py();
    let kwargs = PyDict::new(py);
    kwargs.set_item("sort_keys", true)?;
    kwargs.set_item("separators", (",", ":"))?;
    kwargs.set_item("ensure_ascii", false)?;
    kwargs.set_item(
        "default",
        py.import("protocore._rs.contracts.observability")?
            .getattr("_json_default")?,
    )?;
    let text = py
        .import("json")?
        .call_method("dumps", (value,), Some(&kwargs))?;
    text.call_method1("encode", ("utf-8",))
}

/// The one serialisation every digest in this module is taken over.
#[pyfunction(name = "canonical_bytes")]
fn canonical_bytes_py<'py>(value: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    canonical_bytes(value)
}

/// What `json.dumps` is told to do with a value it cannot write itself.
#[pyfunction]
fn _json_default<'py>(value: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let py = value.py();
    let base = py.import("pydantic")?.getattr("BaseModel")?;
    if value.is_instance(&base)? {
        let kwargs = PyDict::new(py);
        kwargs.set_item("mode", "json")?;
        return value.call_method("model_dump", (), Some(&kwargs));
    }
    let dataclasses = py.import("dataclasses")?;
    if dataclasses
        .call_method1("is_dataclass", (value,))?
        .is_truthy()?
        && !value.is_instance_of::<pyo3::types::PyType>()
    {
        return dataclasses.call_method1("asdict", (value,));
    }
    let builtins = py.import("builtins")?;
    let sets = PyTuple::new(
        py,
        [builtins.getattr("set")?, builtins.getattr("frozenset")?],
    )?;
    if value.is_instance(&sets)? {
        let kwargs = PyDict::new(py);
        kwargs.set_item("key", builtins.getattr("repr")?)?;
        return builtins.getattr("sorted")?.call((value,), Some(&kwargs));
    }
    let sequence = py.import("collections.abc")?.getattr("Sequence")?;
    let texts = PyTuple::new(py, [builtins.getattr("str")?, builtins.getattr("bytes")?])?;
    if value.is_instance(&sequence)? && !value.is_instance(&texts)? {
        return builtins.getattr("list")?.call1((value,));
    }
    Err(PyTypeError::new_err(format!(
        "{} has no canonical serialisation, so a digest over it would depend on its repr \u{2014} and a repr can carry a memory address, which differs between two processes building the same request. Give the value a JSON form before it reaches a manifest.",
        value.get_type().name()?
    )))
}

fn sha256_hex<'py>(py: Python<'py>, bytes: &Bound<'py, PyAny>) -> PyResult<String> {
    py.import("hashlib")?
        .call_method1("sha256", (bytes,))?
        .call_method0("hexdigest")?
        .extract()
}

/// SHA-256 of `canonical_bytes`, as hex.
#[pyfunction]
fn digest_of(value: &Bound<'_, PyAny>) -> PyResult<String> {
    sha256_hex(value.py(), &canonical_bytes(value)?)
}

/// The digest of the constants a request was assembled under.
#[pyfunction]
fn constants_digest(constants: &Bound<'_, PyAny>) -> PyResult<String> {
    let kwargs = PyDict::new(constants.py());
    kwargs.set_item("mode", "json")?;
    digest_of(&constants.call_method("model_dump", (), Some(&kwargs))?)
}

/// `message` reduced to what a provider is actually shown.
#[pyfunction]
fn model_visible<'py>(message: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let py = message.py();
    let kwargs = PyDict::new(py);
    kwargs.set_item("mode", "json")?;
    kwargs.set_item(
        "include",
        py.import("protocore._rs.contracts.observability")?
            .getattr("_MODEL_VISIBLE_MESSAGE_FIELDS")?
            .call_method0("copy")?,
    )?;
    message.call_method("model_dump", (), Some(&kwargs))
}

/// The leading system messages, which are the rendered system prompt.
#[pyfunction]
fn _system_prompt_payload<'py>(messages: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyList>> {
    let py = messages.py();
    let system = facade_attr(py, "protocore.contracts.types", "MessageRole")?.getattr("system")?;
    let out = PyList::empty(py);
    for message in messages.try_iter()? {
        let message = message?;
        if !message.getattr("role")?.is(&system) {
            break;
        }
        out.append(model_visible(&message)?)?;
    }
    Ok(out)
}

/// The digest of a request's content, ignoring who made it.
#[pyfunction]
fn request_digest(request: &Bound<'_, PyAny>) -> PyResult<String> {
    let py = request.py();
    let content = PyDict::new(py);
    content.set_item("model", request.getattr("model")?)?;
    let messages = PyList::empty(py);
    for item in request.getattr("messages")?.try_iter()? {
        messages.append(model_visible(&item?)?)?;
    }
    content.set_item("messages", messages)?;
    let tools = PyList::empty(py);
    let kwargs = PyDict::new(py);
    kwargs.set_item("mode", "json")?;
    for item in request.getattr("tools")?.try_iter()? {
        tools.append(item?.call_method("model_dump", (), Some(&kwargs))?)?;
    }
    content.set_item("tools", tools)?;
    content.set_item("max_tokens", request.getattr("max_tokens")?)?;
    content.set_item("temperature", request.getattr("temperature")?)?;
    content.set_item("extra", request.getattr("extra")?)?;
    digest_of(&content)
}

/// One part of a request as a manifest value, plus the body to store.
#[pyfunction]
#[pyo3(signature = (payload, *, inline_max_bytes))]
fn _manifest_value<'py>(
    payload: &Bound<'py, PyAny>,
    inline_max_bytes: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyTuple>> {
    let py = payload.py();
    let body = canonical_bytes(payload)?;
    let sha = sha256_hex(py, &body)?;
    let length = body.len()?;
    let class = facade_attr(py, "protocore.contracts.observability", "ManifestValue")?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("sha256", sha)?;
    kwargs.set_item("byte_length", length)?;
    if length.into_pyobject(py)?.le(inline_max_bytes)? {
        kwargs.set_item("inline", body.call_method1("decode", ("utf-8",))?)?;
        return PyTuple::new(
            py,
            [class.call((), Some(&kwargs))?, py.None().into_bound(py)],
        );
    }
    PyTuple::new(py, [class.call((), Some(&kwargs))?, body])
}

fn json_type(value: &Bound<'_, PyAny>) -> PyResult<String> {
    Ok(value.get_type().name()?.to_string())
}

/// The manifest schema version `reference` declares, or raise.
#[pyfunction]
fn read_manifest_schema_version<'py>(reference: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let py = reference.py();
    let error = |text: String| -> PyErr {
        match facade_attr(
            py,
            "protocore.contracts.observability",
            "ManifestSchemaError",
        )
        .and_then(|class| class.call1((text,)))
        {
            Ok(made) => PyErr::from_value(made),
            Err(failed) => failed,
        }
    };
    let mapping = py.import("collections.abc")?.getattr("Mapping")?;
    if !reference.is_instance(&mapping)? {
        return Err(error(format!(
            "manifest reference must be a mapping, got {}",
            json_type(reference)?
        )));
    }
    if !reference.contains(SCHEMA_KEY)? {
        return Err(error(format!(
            "manifest reference states no '{SCHEMA_KEY}'; a reference has carried one since the first version that wrote any"
        )));
    }
    let version = reference.get_item(SCHEMA_KEY)?;
    if version.is_instance_of::<PyBool>() || !version.is_instance_of::<PyInt>() {
        return Err(error(format!(
            "manifest '{SCHEMA_KEY}' must be an integer, got {}",
            json_type(&version)?
        )));
    }
    if version.lt(1)? || version.gt(SCHEMA_VERSION)? {
        return Err(error(format!(
            "manifest schema version {} is not one this build reads (1..{SCHEMA_VERSION}); no upcaster brings it forward",
            version.str()?
        )));
    }
    Ok(version)
}

/// The manifest of `request`, and the oversized bodies a host must store.
#[pyfunction]
#[pyo3(signature = (*, request, attempt_scope, constants_sha256, inline_value_max_bytes, provider_chain_position=None, provider_chain_model=None))]
fn build_request_manifest<'py>(
    request: &Bound<'py, PyAny>,
    attempt_scope: &Bound<'py, PyAny>,
    constants_sha256: &Bound<'py, PyAny>,
    inline_value_max_bytes: &Bound<'py, PyAny>,
    provider_chain_position: Option<Bound<'py, PyAny>>,
    provider_chain_model: Option<Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyTuple>> {
    let py = request.py();
    if inline_value_max_bytes.lt(0)? {
        return Err(PyValueError::new_err(
            "inline_value_max_bytes cannot be negative",
        ));
    }
    let bodies = PyDict::new(py);
    let values = PyDict::new(py);
    let payloads = PyDict::new(py);
    payloads.set_item(
        "system_prompt",
        _system_prompt_payload(&request.getattr("messages")?)?,
    )?;
    let messages = PyList::empty(py);
    for item in request.getattr("messages")?.try_iter()? {
        messages.append(model_visible(&item?)?)?;
    }
    payloads.set_item("messages", messages)?;
    let tools = PyList::empty(py);
    let dump = PyDict::new(py);
    dump.set_item("mode", "json")?;
    for item in request.getattr("tools")?.try_iter()? {
        tools.append(item?.call_method("model_dump", (), Some(&dump))?)?;
    }
    payloads.set_item("tools", tools)?;
    payloads.set_item("extra", request.getattr("extra")?)?;
    for slot in SLOTS {
        let payload = payloads.get_item(slot)?.expect("set above");
        let made = _manifest_value(&payload, inline_value_max_bytes)?;
        let value = made.get_item(0)?;
        let body = made.get_item(1)?;
        values.set_item(slot, value)?;
        if !body.is_none() {
            bodies.set_item(slot, body)?;
        }
    }
    let digest = request_digest(request)?;
    let observability = request.getattr("observability")?;
    let identity = PyDict::new(py);
    if !observability.is_none() {
        let dump = PyDict::new(py);
        dump.set_item("mode", "json")?;
        let dumped = observability.call_method("model_dump", (), Some(&dump))?;
        for (key, value) in dumped.cast::<PyDict>()?.iter() {
            if !value.is_none() {
                identity.set_item(key, value)?;
            }
        }
    }
    let kwargs = PyDict::new(py);
    kwargs.set_item(
        "attempt_id",
        format!("{}/{}", attempt_scope.str()?, &digest[..16]),
    )?;
    kwargs.set_item("model", request.getattr("model")?)?;
    kwargs.set_item(
        "provider_chain_position",
        provider_chain_position.unwrap_or_else(|| 0_i64.into_pyobject(py).expect("int").into_any()),
    )?;
    kwargs.set_item(
        "provider_chain_model",
        provider_chain_model.unwrap_or_else(|| py.None().into_bound(py)),
    )?;
    kwargs.set_item("max_tokens", request.getattr("max_tokens")?)?;
    kwargs.set_item("temperature", request.getattr("temperature")?)?;
    kwargs.set_item("tool_count", request.getattr("tools")?.len()?)?;
    kwargs.set_item("message_count", request.getattr("messages")?.len()?)?;
    kwargs.set_item("constants_sha256", constants_sha256)?;
    kwargs.set_item("request_sha256", digest)?;
    kwargs.set_item("identity", identity)?;
    for slot in SLOTS {
        kwargs.set_item(slot, values.get_item(slot)?)?;
    }
    let manifest = facade_attr(py, "protocore.contracts.observability", "RequestManifest")?
        .call((), Some(&kwargs))?;
    PyTuple::new(py, [manifest, bodies.into_any()])
}

fn lazy(py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
    Ok(match name {
        "MANIFEST_VALUE_SLOTS" => Some(PyTuple::new(py, SLOTS)?.into_any().unbind()),
        "_MODEL_VISIBLE_MESSAGE_FIELDS" => {
            Some(PyFrozenSet::new(py, MODEL_VISIBLE)?.into_any().unbind())
        }
        _ => None,
    })
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_class::<PyManifestValue>()?;
    ns.add_class::<PyRequestManifest>()?;
    add_function(
        &ns,
        MODULE,
        pyo3::wrap_pyfunction!(canonical_bytes_py, &ns)?,
    )?;
    add_function(&ns, MODULE, pyo3::wrap_pyfunction!(_json_default, &ns)?)?;
    add_function(&ns, MODULE, pyo3::wrap_pyfunction!(digest_of, &ns)?)?;
    add_function(&ns, MODULE, pyo3::wrap_pyfunction!(constants_digest, &ns)?)?;
    add_function(&ns, MODULE, pyo3::wrap_pyfunction!(model_visible, &ns)?)?;
    add_function(
        &ns,
        MODULE,
        pyo3::wrap_pyfunction!(_system_prompt_payload, &ns)?,
    )?;
    add_function(&ns, MODULE, pyo3::wrap_pyfunction!(request_digest, &ns)?)?;
    add_function(&ns, MODULE, pyo3::wrap_pyfunction!(_manifest_value, &ns)?)?;
    add_function(
        &ns,
        MODULE,
        pyo3::wrap_pyfunction!(read_manifest_schema_version, &ns)?,
    )?;
    add_function(
        &ns,
        MODULE,
        pyo3::wrap_pyfunction!(build_request_manifest, &ns)?,
    )?;
    crate::bind::contracts_core::support::chain_lazy(m, MODULE, lazy)?;
    Ok(())
}
