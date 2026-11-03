// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the area's coroutines share: reading a history of the host, the
//! summariser model of a drive, and the context of a drive's port calls.
//!
//! A summariser call the crate makes for the host runs as the compaction
//! tiers' do (`bind/context/tiers.rs`, `docs/native/bridge.md`): the model's
//! timer is the loop's (`PyLoopTimer`), so the deadline from
//! `LoopConstants` runs on the host's clock, and the calls of one batch are
//! branches of one `gather`, each a host task of its own.

use std::collections::HashMap;
use std::sync::Arc;

use arc_swap::ArcSwap;
use futures::future::BoxFuture;
use pyo3::exceptions::{PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::PyDict;

use protocore::contracts::llm::{LLMObservabilityContext, LLMRequest};
use protocore::contracts::types::{ContractModel, Message};
use protocore::exec::cancel::Detach;
use protocore::ports::drive::DriveScope;
use protocore::ports::llm::LlmProvider;
use protocore::ports::prompts::PromptTemplateProvider;
use protocore::ports::stores::BlobStore;
use protocore::ports::{CallCx, PortError, PortFuture, Ports};
use protocore::runtime::context::compaction::{CompactionModel, DeadlineFor, RequestRecorder};

use crate::compat::detect;
use crate::compat::host::drive_of;
use crate::rt::drive::Drive;
use crate::rt::host_error::port_error_from_py;
use crate::rt::py_clock::PyLoopTimer;
use crate::types::contracts::types::shared_message;
use crate::types::pydantic::py_to_value;

/// `obj.model_dump(mode="json")` as a JSON value.
pub(crate) fn dump(obj: &Bound<'_, PyAny>) -> PyResult<serde_json::Value> {
    let kwargs = PyDict::new(obj.py());
    kwargs.set_item("mode", "json")?;
    py_to_value(&obj.call_method("model_dump", (), Some(&kwargs))?)
}

/// The crate's message behind a host's message object: the native object's
/// own allocation (no copy), or the dump of any other model.
pub(crate) fn message_of(obj: &Bound<'_, PyAny>) -> PyResult<Arc<Message>> {
    if let Some(shared) = shared_message(obj) {
        return Ok(shared);
    }
    if !obj.hasattr("model_dump")? {
        return Err(PyTypeError::new_err(format!(
            "expected a Message, got {}",
            obj.get_type().name()?
        )));
    }
    Message::from_json(dump(obj)?)
        .map(Arc::new)
        .map_err(|e| PyTypeError::new_err(format!("not a Message: {e}")))
}

/// A history of the host: the crate's messages beside the caller's objects.
pub(crate) struct HostHistory {
    pub messages: Vec<Arc<Message>>,
    pub objects: Vec<Py<PyAny>>,
}

impl HostHistory {
    pub(crate) fn read(history: &Bound<'_, PyAny>) -> PyResult<Self> {
        let mut messages = Vec::new();
        let mut objects = Vec::new();
        for item in history.try_iter()? {
            let item = item?;
            messages.push(message_of(&item)?);
            objects.push(item.unbind());
        }
        Ok(Self { messages, objects })
    }

    /// The caller's object for a message the crate left alone, a new one for
    /// the rest.
    pub(crate) fn answer(&self, py: Python<'_>, view: &[Arc<Message>]) -> PyResult<Vec<Py<PyAny>>> {
        let at: HashMap<*const Message, usize> = self
            .messages
            .iter()
            .enumerate()
            .map(|(i, m)| (Arc::as_ptr(m), i))
            .collect();
        view.iter()
            .map(|m| match at.get(&Arc::as_ptr(m)) {
                Some(i) => Ok(self.objects[*i].clone_ref(py)),
                None => message_to_py(py, m),
            })
            .collect()
    }

    /// Whether `view` is not this history, message for message.
    pub(crate) fn changed(&self, view: &[Arc<Message>]) -> bool {
        view.len() != self.messages.len()
            || view
                .iter()
                .zip(&self.messages)
                .any(|(a, b)| !Arc::ptr_eq(a, b))
    }
}

/// Messages of the host as the crate's, without the objects.
pub(crate) fn messages_of(history: &Bound<'_, PyAny>) -> PyResult<Vec<Arc<Message>>> {
    let mut out = Vec::new();
    for item in history.try_iter()? {
        out.push(message_of(&item?)?);
    }
    Ok(out)
}

/// A native `Message` holding the crate's value.
pub(crate) fn message_to_py(py: Python<'_>, message: &Arc<Message>) -> PyResult<Py<PyAny>> {
    let json = serde_json::to_value(message.as_ref())
        .map_err(|e| PyTypeError::new_err(format!("Message does not serialise: {e}")))?;
    let class = crate::bind::leaves::facade_attr(py, "protocore.contracts.types", "Message")?;
    Ok(class
        .call_method1(
            "model_validate",
            (crate::types::pydantic::json_to_py(py, &json)?,),
        )?
        .unbind())
}

/// `LLMObservabilityContext` of the host, `None` for `None`.
pub(crate) fn observability_of(
    obj: Option<&Bound<'_, PyAny>>,
) -> PyResult<Option<LLMObservabilityContext>> {
    match obj {
        Some(o) if !o.is_none() => Ok(Some(
            serde_json::from_value(dump(o)?).map_err(|e| PyValueError::new_err(e.to_string()))?,
        )),
        _ => Ok(None),
    }
}

/// The ports a drive's context carries; a coroutine of this area calls
/// none but the ones it is given.
pub(crate) fn ports_with(
    py: Python<'_>,
    llm: Arc<dyn LlmProvider>,
    blobs: Arc<dyn BlobStore>,
) -> Ports {
    let none = py.None().into_bound(py);
    Ports::new(
        llm,
        detect::tool_registry(&none),
        detect::event_stream(&none),
        detect::hook_manager(&none),
        detect::skill_store(&none),
        blobs,
    )
}

/// The context of the port calls a drive makes.
pub(crate) fn cx_of(drive: &Drive, ports: Ports, tenant: &str) -> CallCx {
    let scope: Arc<dyn DriveScope> = drive.clone();
    CallCx::new(
        scope,
        Arc::new(ArcSwap::from_pointee(ports)),
        drive.id(),
        "",
        tenant,
    )
}

/// The host's `record_request` as the crate's recorder.
pub(crate) fn recorder(callable: Arc<Py<PyAny>>) -> RequestRecorder {
    Arc::new(
        move |cx: &CallCx, request: LLMRequest| -> PortFuture<'static, ()> {
            let Some(drive) = drive_of(cx) else {
                return protocore::ports::ready(Err(PortError::exception(
                    [
                        "builtins.RuntimeError",
                        "builtins.Exception",
                        "builtins.BaseException",
                    ],
                    "record_request is awaited only in a drive of the binding",
                )));
            };
            let callable = callable.clone();
            Box::pin(drive.inline(
                move |py| {
                    let request = crate::bind::context_manager::common::py_request(py, &request)?;
                    Ok(callable.bind(py).call1((request,))?.unbind())
                },
                |_py, _value| Ok(()),
            ))
        },
    )
}

/// The facade's `LLMRequest` of the crate's.
pub(crate) fn py_request(py: Python<'_>, request: &LLMRequest) -> PyResult<Py<PyAny>> {
    let json = serde_json::to_value(request)
        .map_err(|e| PyTypeError::new_err(format!("LLMRequest does not serialise: {e}")))?;
    let class = crate::bind::leaves::facade_attr(py, "protocore.contracts.llm", "LLMRequest")?;
    Ok(class
        .call_method1(
            "model_validate",
            (crate::types::pydantic::json_to_py(py, &json)?,),
        )?
        .unbind())
}

/// `compaction_llm.deadline_for(seconds)`, a sync call into the host.
pub(crate) fn deadline_for(method: Arc<Py<PyAny>>, drive: Drive) -> DeadlineFor {
    Arc::new(move |seconds: f64| {
        let method = method.clone();
        drive.inline_blocking(
            move |py| Ok(method.bind(py).call1((seconds,))?.unbind()),
            |py, value| {
                py.import("builtins")
                    .and_then(|b| b.getattr("float"))
                    .and_then(|float| float.call1((value,)))
                    .and_then(|v| v.extract::<f64>())
                    .map_err(|e| port_error_from_py(py, e))
            },
        )
    })
}

/// Where the calls of a batch go when one of them raised: on the runtime,
/// to their end.
pub(crate) struct OnRuntime;

impl Detach for OnRuntime {
    fn detach(&self, work: BoxFuture<'static, ()>) {
        let _ = crate::rt::runtime::spawn(work);
    }
}

/// What a summariser of the host is, read on the loop's thread: the port,
/// its `deadline_for` when it has one, and what each call carries.
pub(crate) struct HostModel {
    pub llm: Arc<dyn LlmProvider>,
    pub deadline: Option<Arc<Py<PyAny>>>,
    pub recorder: Option<Arc<Py<PyAny>>>,
    pub observability: Option<LLMObservabilityContext>,
    pub prompts: Option<Arc<dyn PromptTemplateProvider>>,
    pub model_name: String,
}

impl HostModel {
    pub(crate) fn read(
        llm: &Bound<'_, PyAny>,
        record_request: Option<&Bound<'_, PyAny>>,
        observability: Option<&Bound<'_, PyAny>>,
        prompts: Option<Arc<dyn PromptTemplateProvider>>,
        model_name: String,
    ) -> PyResult<Self> {
        let deadline = match llm.getattr("deadline_for") {
            Ok(method) if method.is_callable() => Some(Arc::new(method.unbind())),
            _ => None,
        };
        Ok(Self {
            llm: detect::llm_provider(llm),
            deadline,
            recorder: record_request
                .filter(|r| !r.is_none())
                .map(|r| Arc::new(r.clone().unbind())),
            observability: observability_of(observability)?,
            prompts,
            model_name,
        })
    }

    /// The crate's model for one drive: its deadline on the loop's timer.
    pub(crate) fn for_drive(&self, drive: &Drive) -> CompactionModel {
        CompactionModel {
            llm: self.llm.clone(),
            deadline_for: self
                .deadline
                .clone()
                .map(|m| deadline_for(m, drive.clone())),
            model_name: self.model_name.clone(),
            observability: self.observability.clone(),
            record_request: self.recorder.clone().map(recorder),
            prompts: self.prompts.clone(),
            timer: Arc::new(PyLoopTimer::new(drive.clone())),
            detach: Arc::new(OnRuntime),
        }
    }
}

/// `==` of two objects of one class by a tuple of their fields, as a
/// dataclass's generated `__eq__` compares them; `NotImplemented` for another
/// class.
pub(crate) fn fields_richcmp<T: pyo3::PyClass>(
    slf: &Bound<'_, T>,
    other: &Bound<'_, PyAny>,
    op: pyo3::pyclass::CompareOp,
    fields: impl Fn(&T, Python<'_>) -> Vec<Py<PyAny>>,
) -> PyResult<Py<PyAny>> {
    use pyo3::pyclass::CompareOp;
    let py = slf.py();
    if !matches!(op, CompareOp::Eq | CompareOp::Ne) || !other.get_type().is(slf.as_any().get_type())
    {
        return Ok(py.NotImplemented());
    }
    let Ok(other) = other.cast::<T>() else {
        return Ok(py.NotImplemented());
    };
    let mine = pyo3::types::PyTuple::new(py, fields(&slf.borrow(), py))?;
    let theirs = pyo3::types::PyTuple::new(py, fields(&other.borrow(), py))?;
    let equal = mine.eq(theirs)?;
    let answer = if matches!(op, CompareOp::Eq) {
        equal
    } else {
        !equal
    };
    Ok(pyo3::types::PyBool::new(py, answer)
        .to_owned()
        .into_any()
        .unbind())
}

/// `Name(a=..., b=...)`, the repr a dataclass generates.
pub(crate) fn fields_repr(
    py: Python<'_>,
    class: &str,
    names: &[&str],
    values: &[Py<PyAny>],
) -> PyResult<String> {
    let parts = names
        .iter()
        .zip(values)
        .map(|(n, v)| Ok(format!("{n}={}", v.bind(py).repr()?)))
        .collect::<PyResult<Vec<_>>>()?;
    Ok(format!("{class}({})", parts.join(", ")))
}
