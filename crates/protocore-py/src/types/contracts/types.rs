// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.contracts.types`: the conversation primitives as Python objects.
//!
//! Every model of the module is the crate's type (`protocore::contracts::types`)
//! under the model base: the crate's lax reading and checks, the catalog's
//! declarations, nested models read back as the extension's own classes. The
//! enumerations stay the facade's Python classes.

use protocore::contracts::types::{self as core, ContractModel};
use pyo3::prelude::*;

use crate::bind::leaves::{add_function, facade_attr};
use crate::frozen_py_model;
use crate::types::pydantic::{json_to_py, py_to_value};

const MODULE: &str = "protocore.contracts.types";

fn checked<T: ContractModel>(value: &T) -> Result<(), String> {
    value.validate()
}

frozen_py_model!(
    PyTextBlock,
    "TextBlock",
    "protocore.contracts.types",
    core::TextBlock,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyTextBlock, "TextBlock");
crate::model_pydantic_schema!(PyTextBlock);

frozen_py_model!(
    PyThinkingBlock,
    "ThinkingBlock",
    "protocore.contracts.types",
    core::ThinkingBlock,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyThinkingBlock, "ThinkingBlock");
crate::model_pydantic_schema!(PyThinkingBlock);

frozen_py_model!(
    PyImageRefBlock,
    "ImageRefBlock",
    "protocore.contracts.types",
    core::ImageRefBlock,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyImageRefBlock, "ImageRefBlock");
crate::model_pydantic_schema!(PyImageRefBlock);

frozen_py_model!(
    PyToolResultImage,
    "ToolResultImage",
    "protocore.contracts.types",
    core::ToolResultImage,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyToolResultImage, "ToolResultImage");
crate::model_pydantic_schema!(PyToolResultImage);

frozen_py_model!(
    PyToolUseBlock,
    "ToolUseBlock",
    "protocore.contracts.types",
    core::ToolUseBlock,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyToolUseBlock, "ToolUseBlock");
crate::model_pydantic_schema!(PyToolUseBlock);

frozen_py_model!(
    PyToolResultBlock,
    "ToolResultBlock",
    "protocore.contracts.types",
    core::ToolResultBlock,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyToolResultBlock, "ToolResultBlock");
crate::model_pydantic_schema!(PyToolResultBlock);

frozen_py_model!(
    PyMessage,
    "Message",
    "protocore.contracts.types",
    core::Message,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyMessage, "Message");
crate::model_pydantic_schema!(PyMessage);

frozen_py_model!(
    PyToolCall,
    "ToolCall",
    "protocore.contracts.types",
    core::ToolCall,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyToolCall, "ToolCall");
crate::model_pydantic_schema!(PyToolCall);

frozen_py_model!(
    PyToolResult,
    "ToolResult",
    "protocore.contracts.types",
    core::ToolResult,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyToolResult, "ToolResult");
crate::model_pydantic_schema!(PyToolResult);

frozen_py_model!(
    PyToolPrecondition,
    "ToolPrecondition",
    "protocore.contracts.types",
    core::ToolPrecondition,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyToolPrecondition, "ToolPrecondition");
crate::model_pydantic_schema!(PyToolPrecondition);

frozen_py_model!(
    PyEvent,
    "Event",
    "protocore.contracts.types",
    core::Event,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyEvent, "Event");
crate::model_pydantic_schema!(PyEvent);

frozen_py_model!(
    PyRun,
    "Run",
    "protocore.contracts.types",
    core::Run,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyRun, "Run");
crate::model_pydantic_schema!(PyRun);

frozen_py_model!(
    PyRunState,
    "RunState",
    "protocore.contracts.types",
    core::RunState,
    interned = [],
    host = [],
    validate = checked,
    mutable = true,
);
crate::model_class_meta!(PyRunState, "RunState");
crate::model_pydantic_schema!(PyRunState);

frozen_py_model!(
    PySession,
    "Session",
    "protocore.contracts.types",
    core::Session,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PySession, "Session");
crate::model_pydantic_schema!(PySession);

frozen_py_model!(
    PyTodo,
    "Todo",
    "protocore.contracts.types",
    core::Todo,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyTodo, "Todo");
crate::model_pydantic_schema!(PyTodo);

frozen_py_model!(
    PySkillManifest,
    "SkillManifest",
    "protocore.contracts.types",
    core::SkillManifest,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PySkillManifest, "SkillManifest");
crate::model_pydantic_schema!(PySkillManifest);

frozen_py_model!(
    PySubagentDef,
    "SubagentDef",
    "protocore.contracts.types",
    core::SubagentDef,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PySubagentDef, "SubagentDef");
crate::model_pydantic_schema!(PySubagentDef);

frozen_py_model!(
    PySubagentResult,
    "SubagentResult",
    "protocore.contracts.types",
    core::SubagentResult,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PySubagentResult, "SubagentResult");
crate::model_pydantic_schema!(PySubagentResult);

frozen_py_model!(
    PyBlobMetadata,
    "BlobMetadata",
    "protocore.contracts.types",
    core::BlobMetadata,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyBlobMetadata, "BlobMetadata");
crate::model_pydantic_schema!(PyBlobMetadata);

frozen_py_model!(
    PyAgentEnvelope,
    "AgentEnvelope",
    "protocore.contracts.types",
    core::AgentEnvelope,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyAgentEnvelope, "AgentEnvelope");
crate::model_pydantic_schema!(PyAgentEnvelope);

frozen_py_model!(
    PyLLMCallRecord,
    "LLMCallRecord",
    "protocore.contracts.types",
    core::LLMCallRecord,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyLLMCallRecord, "LLMCallRecord");
crate::model_pydantic_schema!(PyLLMCallRecord);

frozen_py_model!(
    PyToolCallRecord,
    "ToolCallRecord",
    "protocore.contracts.types",
    core::ToolCallRecord,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyToolCallRecord, "ToolCallRecord");
crate::model_pydantic_schema!(PyToolCallRecord);

frozen_py_model!(
    PyExecutionReport,
    "ExecutionReport",
    "protocore.contracts.types",
    core::ExecutionReport,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyExecutionReport, "ExecutionReport");
crate::model_pydantic_schema!(PyExecutionReport);

frozen_py_model!(
    PyCompactionSourceRef,
    "CompactionSourceRef",
    "protocore.contracts.types",
    core::CompactionSourceRef,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyCompactionSourceRef, "CompactionSourceRef");
crate::model_pydantic_schema!(PyCompactionSourceRef);

frozen_py_model!(
    PyToolParameterSchema,
    "ToolParameterSchema",
    "protocore.contracts.types",
    core::ToolParameterSchema,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyToolParameterSchema, "ToolParameterSchema");
crate::model_pydantic_schema!(PyToolParameterSchema);

frozen_py_model!(
    PyToolDefinition,
    "ToolDefinition",
    "protocore.contracts.types",
    core::ToolDefinition,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyToolDefinition, "ToolDefinition");
crate::model_pydantic_schema!(PyToolDefinition);

frozen_py_model!(
    PySubagentTask,
    "SubagentTask",
    "protocore.contracts.types",
    core::SubagentTask,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PySubagentTask, "SubagentTask");
crate::model_pydantic_schema!(PySubagentTask);

#[pymethods]
impl PyMessage {
    /// Where this message came from, derived from its tags.
    #[getter]
    fn origin<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        facade_attr(py, MODULE, "MessageOrigin")?.call1((self.inner.origin().as_str(),))
    }

    /// The text blocks joined.
    #[getter]
    fn text(&self) -> String {
        self.inner.text()
    }
}

#[pymethods]
impl PyToolResultImage {
    /// What an event says about this image: never its bytes.
    fn event_entry(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        json_to_py(py, &serde_json::Value::Object(self.inner.event_entry()))
    }
}

/// The crate's own allocation behind a native `Message` (shared, not
/// copied); `None` for any other object. Its address is the message's
/// identity for as long as the object, or anything sharing the allocation,
/// lives.
pub(crate) fn shared_message(message: &Bound<'_, PyAny>) -> Option<std::sync::Arc<core::Message>> {
    message
        .cast::<PyMessage>()
        .ok()
        .map(|native| native.get().inner.clone())
}

/// The crate's message behind a native `Message`.
fn message_of(message: &Bound<'_, PyAny>) -> PyResult<core::Message> {
    match message.cast::<PyMessage>() {
        Ok(native) => Ok((*native.get().inner).clone()),
        Err(_) => Err(pyo3::exceptions::PyTypeError::new_err(format!(
            "expected a Message, got {}",
            message.get_type().name()?
        ))),
    }
}

/// The image references a message's metadata carries, in order.
#[pyfunction]
fn message_image_refs<'py>(
    message: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, pyo3::types::PyTuple>> {
    let py = message.py();
    let refs = core::message_image_refs(&message_of(message)?);
    let made: Vec<Py<PyImageRefBlock>> = refs
        .into_iter()
        .map(|r| PyImageRefBlock::wrap(py, r))
        .collect::<PyResult<_>>()?;
    pyo3::types::PyTuple::new(py, made)
}

/// The images of every tool result a message carries, in order.
#[pyfunction]
fn message_tool_images<'py>(
    message: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, pyo3::types::PyTuple>> {
    let py = message.py();
    let images = core::message_tool_images(&message_of(message)?);
    let made: Vec<Py<PyToolResultImage>> = images
        .into_iter()
        .map(|i| PyToolResultImage::wrap(py, i))
        .collect::<PyResult<_>>()?;
    pyo3::types::PyTuple::new(py, made)
}

/// Now, in UTC: the default of every timestamp field of the module.
#[pyfunction]
fn _utcnow(py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
    let datetime = py.import("datetime")?;
    datetime
        .getattr("datetime")?
        .call_method1("now", (datetime.getattr("UTC")?,))
}

/// The origin a recovery kind stands for.
#[pyfunction]
fn synthetic_recovery_origin<'py>(kind: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let py = kind.py();
    // Only a truthy text names a kind; any other truthy value is recovery.
    let value = match kind.is_instance_of::<pyo3::types::PyString>() {
        true => Some(py_to_value(kind)?),
        false if kind.is_truthy()? => Some(serde_json::Value::Bool(true)),
        false => None,
    };
    let origin = core::synthetic_recovery_origin(value.as_ref());
    facade_attr(py, MODULE, "MessageOrigin")?.call1((origin.as_str(),))
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;

    ns.add_class::<PyTextBlock>()?;
    ns.add_class::<PyThinkingBlock>()?;
    ns.add_class::<PyImageRefBlock>()?;
    ns.add_class::<PyToolResultImage>()?;
    ns.add_class::<PyToolUseBlock>()?;
    ns.add_class::<PyToolResultBlock>()?;
    ns.add_class::<PyMessage>()?;
    ns.add_class::<PyToolCall>()?;
    ns.add_class::<PyToolResult>()?;
    ns.add_class::<PyToolPrecondition>()?;
    ns.add_class::<PyEvent>()?;
    ns.add_class::<PyRun>()?;
    ns.add_class::<PyRunState>()?;
    ns.add_class::<PySession>()?;
    ns.add_class::<PyTodo>()?;
    ns.add_class::<PySkillManifest>()?;
    ns.add_class::<PySubagentDef>()?;
    ns.add_class::<PySubagentResult>()?;
    ns.add_class::<PyBlobMetadata>()?;
    ns.add_class::<PyAgentEnvelope>()?;
    ns.add_class::<PyLLMCallRecord>()?;
    ns.add_class::<PyToolCallRecord>()?;
    ns.add_class::<PyExecutionReport>()?;
    ns.add_class::<PyCompactionSourceRef>()?;
    ns.add_class::<PyToolParameterSchema>()?;
    ns.add_class::<PyToolDefinition>()?;
    ns.add_class::<PySubagentTask>()?;
    add_function(&ns, MODULE, wrap_pyfunction!(_utcnow, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(message_image_refs, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(message_tool_images, &ns)?)?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(synthetic_recovery_origin, &ns)?,
    )?;
    Ok(())
}
