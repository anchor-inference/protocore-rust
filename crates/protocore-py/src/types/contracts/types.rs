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
    mirror = ["metadata"],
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
    mirror = ["metadata"],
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
    hooks = MessageHooks,
    mirror = ["content_blocks", "metadata"],
);

/// `Message`'s own answers beyond the model base.
struct MessageHooks;

impl crate::types::model::ModelHooks<PyMessage> for MessageHooks {
    /// A message built out of block instances (the commonest way a history is
    /// put together): the blocks' Rust values are taken as they are, rather
    /// than written out as documents and read back. Anything else - a block
    /// given as data, a stamp, reasoning items, a keyword the model does not
    /// declare - is the shared reading's, which says what is wrong with it.
    fn build(
        py: Python<'_>,
        kwargs: &Bound<'_, pyo3::types::PyDict>,
    ) -> Option<PyResult<PyMessage>> {
        use pyo3::types::{PyList, PyString, PyTuple};
        let mut role = None;
        let mut blocks: Option<Bound<'_, PyAny>> = None;
        let mut reasoning_content = None;
        let mut metadata = None;
        for (key, value) in kwargs.iter() {
            match key.cast::<PyString>().ok()?.to_str().ok()? {
                "role" => role = Some(value),
                "content_blocks" => blocks = Some(value),
                "reasoning_content" => reasoning_content = Some(value),
                "metadata" => metadata = Some(value),
                _ => return None,
            }
        }
        let role = role?;
        let role: core::MessageRole = serde_json::from_value(serde_json::Value::String(
            role.cast::<PyString>().ok()?.to_str().ok()?.to_string(),
        ))
        .ok()?;
        let reasoning_content = match reasoning_content {
            None => None,
            Some(text) if text.is_none() => None,
            Some(text) => Some(text.cast::<PyString>().ok()?.to_str().ok()?.to_string()),
        };
        let items: Vec<Bound<'_, PyAny>> = match &blocks {
            None => Vec::new(),
            Some(given) => match given.cast::<PyList>() {
                Ok(list) => list.iter().collect(),
                Err(_) => given.cast::<PyTuple>().ok()?.iter().collect(),
            },
        };
        let mut content_blocks = Vec::with_capacity(items.len());
        for item in &items {
            content_blocks.push(native_block(item)?);
        }
        // A mapping of text keys is a `dict[str, Any]`: the field holds a
        // copy of it with the caller's objects, the Rust value its data. A
        // value that is not data is the shared reading's (`lenient_mirrors`).
        let read_metadata = match &metadata {
            Some(given) if given.is_instance_of::<pyo3::types::PyDict>() => {
                let mapping = given.cast::<pyo3::types::PyDict>().ok()?;
                // The field's type is judged first, then its floats.
                if let Err(err) = crate::types::pydantic::reject_non_finite_in(
                    py,
                    "Message",
                    "metadata",
                    kwargs.as_any(),
                ) {
                    return Some(Err(err));
                }
                let read = py_to_value(given).ok()?;
                Some((read, mapping.copy().ok()?.into_any()))
            }
            // Not a mapping: the shared reading judges it.
            Some(_) => return None,
            None => None,
        };
        let built = (|| -> PyResult<PyMessage> {
            let (metadata, held_metadata) = match (&metadata, read_metadata) {
                (None, _) => (serde_json::Map::new(), None),
                (Some(_), Some((serde_json::Value::Object(map), held))) => (map, Some(held)),
                (Some(given), _) => match py_to_value(given)? {
                    serde_json::Value::Object(map) => (map, None),
                    _ => {
                        return Err(crate::types::pydantic::pydantic_validation_error(
                            py,
                            "Message",
                            "metadata: Input should be a valid dictionary",
                        ));
                    }
                },
            };
            let message = core::Message {
                role,
                content_blocks,
                reasoning_content,
                reasoning_items: None,
                created_at: core::Timestamp::now_utc(),
                metadata,
            };
            message.validate().map_err(|e| {
                crate::types::pydantic::pydantic_validation_error(py, "Message", &e)
            })?;
            let mut held = match blocks {
                Some(_) => vec![(
                    "content_blocks".to_string(),
                    PyTuple::new(py, &items)?.into_any(),
                )],
                None => Vec::new(),
            };
            if let Some(mapping) = held_metadata {
                held.push(("metadata".to_string(), mapping));
            }
            Ok(PyMessage {
                inner: std::sync::Arc::new(message),
                given: crate::types::pydantic::GivenFields::from_kwargs(Some(kwargs))?,
                host: crate::types::model::HostFields::default().with(py, held),
                pristine: false,
                assigned: Default::default(),
                private: Default::default(),
            })
        })();
        Some(built)
    }
}

/// The Rust value of a block instance of this package's own classes (not a
/// Python subclass of one), as it stands now; nothing for anything else.
fn native_block(item: &Bound<'_, PyAny>) -> Option<core::ContentBlock> {
    macro_rules! taken {
        ($class:ty, $variant:ident) => {
            if let Ok(block) = item.cast_exact::<$class>() {
                let value = <$class>::current(block).ok()?;
                if !value.host.names().is_empty() {
                    return None;
                }
                return Some(core::ContentBlock::$variant((*value.inner).clone()));
            }
        };
    }
    taken!(PyTextBlock, Text);
    taken!(PyToolUseBlock, ToolUse);
    taken!(PyToolResultBlock, ToolResult);
    taken!(PyThinkingBlock, Thinking);
    taken!(PyImageRefBlock, ImageRef);
    None
}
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
    mirror = ["arguments"],
);
crate::model_class_meta!(PyToolCall, "ToolCall");
crate::model_pydantic_schema!(PyToolCall);

frozen_py_model!(
    PyToolResult,
    "ToolResult",
    "protocore.contracts.types",
    core::ToolResult,
    interned = [],
    // `tuple[Any, ...]` of `EvidenceRecord` instances: the caller's objects
    // are held as given (no dump carries a record's identity).
    host = ["evidence_records"],
    validate = checked,
    hooks = ToolResultHooks,
    mirror = ["ui_payload"],
);

struct ToolResultHooks;

impl crate::types::model::ModelHooks<PyToolResult> for ToolResultHooks {
    /// `_validate_evidence_records` (`contracts/types.py:1422`): an error
    /// result carries no records, and a record is an `EvidenceRecord`
    /// instance. The records themselves are the host field; everything else
    /// is read the shared way.
    fn build(
        py: Python<'_>,
        kwargs: &Bound<'_, pyo3::types::PyDict>,
    ) -> Option<PyResult<PyToolResult>> {
        let records = kwargs.get_item("evidence_records").ok().flatten()?;
        let check = || -> PyResult<()> {
            if !records.is_truthy()? {
                return Ok(());
            }
            let is_error = match kwargs.get_item("is_error")? {
                Some(flag) => flag.is_truthy()?,
                None => false,
            };
            if is_error {
                return Err(crate::types::pydantic::pydantic_validation_error(
                    py,
                    "ToolResult",
                    "an error ToolResult must not contain evidence records",
                ));
            }
            let class = py
                .import("protocore.contracts.evidence")?
                .getattr("EvidenceRecord")?;
            for item in records.try_iter()? {
                if !item?.is_instance(&class)? {
                    return Err(crate::types::pydantic::pydantic_validation_error(
                        py,
                        "ToolResult",
                        "ToolResult evidence_records must contain EvidenceRecord values",
                    ));
                }
            }
            Ok(())
        };
        match check() {
            Ok(()) => None,
            Err(err) => Some(Err(err)),
        }
    }

    /// JSON text carries no `EvidenceRecord` instance: a non-empty
    /// `evidence_records` read from it is refused as the reference refuses
    /// a record that is not an instance (an error result first).
    fn check_json(py: Python<'_>, mapping: &Bound<'_, PyAny>) -> PyResult<()> {
        let Ok(mapping) = mapping.cast::<pyo3::types::PyDict>() else {
            return Ok(());
        };
        let Some(records) = mapping.get_item("evidence_records")? else {
            return Ok(());
        };
        if !records.is_truthy()? {
            return Ok(());
        }
        let is_error = match mapping.get_item("is_error")? {
            Some(flag) => flag.is_truthy()?,
            None => false,
        };
        let message = if is_error {
            "an error ToolResult must not contain evidence records"
        } else {
            "ToolResult evidence_records must contain EvidenceRecord values"
        };
        Err(crate::types::pydantic::pydantic_validation_error(
            py,
            "ToolResult",
            message,
        ))
    }
}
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
    mirror = ["payload"],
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
    /// Whose message this is: the conversation's, compaction's, or the loop's own scaffolding.
    ///
    /// Derived from the tags compaction puts on every record it writes
    /// (:data:`COMPACTION_SUMMARY_METADATA_KEY` on turn and fold summaries and
    /// on the floor digest, :data:`COMPACTION_LEDGER_METADATA_KEY` on the
    /// ledger), then from :data:`ORIGIN_METADATA_KEY`, then from the
    /// :data:`SYNTHETIC_RECOVERY_METADATA_KEY` every injection site of the loop
    /// sets (see :func:`synthetic_recovery_origin`), so it cannot drift from
    /// them and a history saved before the field existed reads the same. Serialised with the message — a snapshot's
    /// history carries ``"origin"`` on every entry — and ignored on the way
    /// back in. Never sent to a provider.
    ///
    /// It cannot be set: ``Message(origin=...)`` validates with the argument
    /// silently ignored. To mark a message as compaction's, set the tag
    /// (:data:`COMPACTION_SUMMARY_METADATA_KEY` ``= True``) in its
    /// ``metadata`` instead.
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
impl PyToolResult {
    /// The text the transcript should carry for this result: the
    /// projection when there is one, the canonical value when there is not.
    #[getter]
    fn model_content(&self) -> String {
        self.inner.model_content().to_owned()
    }
}

#[pymethods]
impl PyToolResultImage {
    /// What an event says about this image: never its bytes.
    fn event_entry(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        json_to_py(py, &serde_json::Value::Object(self.inner.event_entry()))
    }
}

/// The record a native `Message` keeps of what its caller supplied, shared
/// (`PyMessage::own_given`); `None` when a reader of its record has to ask
/// the object.
pub(crate) fn message_given(
    message: &Bound<'_, PyAny>,
) -> Option<crate::types::pydantic::GivenFields> {
    PyMessage::own_given(message)
}

/// A `Message` over the allocation `message`, without a copy: the native
/// value as the extension's object, `given` its record of supplied fields.
pub(crate) fn message_over(
    py: Python<'_>,
    message: std::sync::Arc<core::Message>,
    kwargs: &Bound<'_, pyo3::types::PyDict>,
    given: crate::types::pydantic::GivenFields,
) -> PyResult<Py<PyAny>> {
    Ok(PyMessage::from_native(py, message, kwargs, given, false)?.into_any())
}

/// An `Event` over `event` itself, as native code built it: the payload
/// reads back the dict of `kwargs`, `given` is its record of supplied
/// fields.
pub(crate) fn event_over(
    py: Python<'_>,
    event: std::sync::Arc<core::Event>,
    kwargs: &Bound<'_, pyo3::types::PyDict>,
    given: crate::types::pydantic::GivenFields,
) -> PyResult<Py<PyAny>> {
    Ok(PyEvent::from_native(py, event, kwargs, given, false)?.into_any())
}

/// Whether `class` is the extension's own `Event`.
pub(crate) fn is_event_class(class: &Bound<'_, PyAny>) -> bool {
    class.is(class.py().get_type::<PyEvent>())
}

/// A `ToolDefinition` as the extension's object.
pub(crate) fn tool_definition_to_py(
    py: Python<'_>,
    definition: core::ToolDefinition,
) -> PyResult<Py<PyAny>> {
    Ok(PyToolDefinition::wrap(py, definition)?.into_any())
}

/// The crate's value of the extension's own `ToolDefinition` (exactly that
/// class) as it stands now, read without its dump; `None` for any other
/// object, a subclass's included, which is read back from its dump.
pub(crate) fn tool_definition_of(
    definition: &Bound<'_, PyAny>,
) -> PyResult<Option<core::ToolDefinition>> {
    let Ok(native) = definition.cast_exact::<PyToolDefinition>() else {
        return Ok(None);
    };
    Ok(Some((*PyToolDefinition::current(native)?.inner).clone()))
}

/// The crate's own allocation behind a native `Message` as it stands now
/// (shared, not copied); `None` for any other object. Its address is the
/// message's identity for as long as the object, or anything sharing the
/// allocation, lives. A message whose fields have handed Python a container
/// that has since been changed in place (`m.metadata[k] = v`) is read back
/// from there into a new allocation, as its dump would be.
pub(crate) fn shared_message(message: &Bound<'_, PyAny>) -> Option<std::sync::Arc<core::Message>> {
    let native = message.cast::<PyMessage>().ok()?;
    Some(current_message(native).unwrap_or_else(|_| native.get().inner.clone()))
}

/// The Rust value of a native message as it stands now: its own allocation
/// unless a field handed out has been changed in place.
fn current_message(native: &Bound<'_, PyMessage>) -> PyResult<std::sync::Arc<core::Message>> {
    static OFFSET: pyo3::sync::PyOnceLock<isize> = pyo3::sync::PyOnceLock::new();
    let Some(dict) =
        crate::types::model::existing_instance_dict::<PyMessage>(native.as_any(), &OFFSET)?
    else {
        return Ok(native.get().inner.clone());
    };
    if dict.is_empty() {
        return Ok(native.get().inner.clone());
    }
    // What a history reader meets most: the fields read and nothing changed.
    // Only three fields can hold a change: the metadata, compared with the
    // Rust value's in place; the blocks, by whether one can change at all;
    // the reasoning items. The rest are text, a member of an enumeration, a
    // moment. A dictionary holding more than the six fields (a Python
    // subclass's own) is read back the full way.
    let inner = &native.get().inner;
    let py = native.py();
    let mut unchanged = dict.len() <= 6;
    if unchanged && let Some(held) = dict.get_item(pyo3::intern!(py, "metadata"))? {
        unchanged = held
            .cast_exact::<pyo3::types::PyDict>()
            .is_ok_and(|held| crate::types::model::holds_map_exactly(held, &inner.metadata));
    }
    if unchanged && let Some(held) = dict.get_item(pyo3::intern!(py, "content_blocks"))? {
        unchanged = match held.cast::<pyo3::types::PyTuple>() {
            Ok(blocks) => {
                let mut same = true;
                for block in blocks.iter() {
                    if !holds_only_text(&block) && crate::types::model::may_have_changed(&block, 0)?
                    {
                        same = false;
                        break;
                    }
                }
                same
            }
            Err(_) => false,
        };
    }
    if unchanged && let Some(held) = dict.get_item(pyo3::intern!(py, "reasoning_items"))? {
        unchanged = !crate::types::model::may_have_changed(&held, 0)?;
    }
    if unchanged {
        return Ok(inner.clone());
    }
    Ok(PyMessage::current(native)?.inner)
}

/// Whether `object` is a value nothing changes in place: `None`, or exactly
/// a `str`, an `int`, a `bool` or a `float`.
///
/// # Safety
/// `object` is a live object and the GIL is held.
unsafe fn is_leaf(object: *mut pyo3::ffi::PyObject) -> bool {
    use pyo3::ffi;
    // SAFETY: the caller's; the type objects are the interpreter's statics.
    unsafe {
        let kind = ffi::Py_TYPE(object);
        object == ffi::Py_None()
            || kind == std::ptr::addr_of_mut!(ffi::PyUnicode_Type)
            || kind == std::ptr::addr_of_mut!(ffi::PyLong_Type)
            || kind == std::ptr::addr_of_mut!(ffi::PyBool_Type)
            || kind == std::ptr::addr_of_mut!(ffi::PyFloat_Type)
    }
}

/// Whether every container under `object` (exactly a `dict` with `str`
/// keys, a `list` or a `tuple`, down to values nothing changes in place) is
/// held by the container it sits in and by nothing else, so that nothing
/// but `object` reaches it. Anything else under it is a `false`: a type it
/// does not know, a container held twice, one deeper than it looks.
///
/// # Safety
/// `object` is a live object and the GIL is held; the references read are
/// borrowed and no Python code runs while they are read.
unsafe fn reached_through_alone(object: *mut pyo3::ffi::PyObject, depth: usize) -> bool {
    use pyo3::ffi;
    const DEEPEST: usize = 32;
    // SAFETY: the caller's; every item read is a borrowed reference of a
    // live container, read under the GIL with no Python code in between.
    unsafe {
        if depth > DEEPEST {
            return false;
        }
        let child_alone = |child: *mut ffi::PyObject| {
            is_leaf(child)
                || (ffi::Py_REFCNT(child) == 1 && reached_through_alone(child, depth + 1))
        };
        let kind = ffi::Py_TYPE(object);
        if kind == std::ptr::addr_of_mut!(ffi::PyDict_Type) {
            let mut at: ffi::Py_ssize_t = 0;
            let mut key = std::ptr::null_mut();
            let mut value = std::ptr::null_mut();
            while ffi::PyDict_Next(object, &mut at, &mut key, &mut value) != 0 {
                if ffi::Py_TYPE(key) != std::ptr::addr_of_mut!(ffi::PyUnicode_Type)
                    || !child_alone(value)
                {
                    return false;
                }
            }
            return true;
        }
        if kind == std::ptr::addr_of_mut!(ffi::PyList_Type) {
            for at in 0..ffi::PyList_Size(object) {
                if !child_alone(ffi::PyList_GetItem(object, at)) {
                    return false;
                }
            }
            return true;
        }
        if kind == std::ptr::addr_of_mut!(ffi::PyTuple_Type) {
            for at in 0..ffi::PyTuple_Size(object) {
                if !child_alone(ffi::PyTuple_GetItem(object, at)) {
                    return false;
                }
            }
            return true;
        }
        false
    }
}

/// Whether nothing but the tuple `blocks` reaches its blocks, and no block
/// holds what changes in place: each block is held by the tuple alone, and
/// is a block of text (nothing of it changes) or a `ToolResultBlock` that
/// has handed nothing out. Any other block is a `false`.
fn blocks_reached_through_alone(blocks: &Bound<'_, PyAny>) -> PyResult<bool> {
    static OFFSET: pyo3::sync::PyOnceLock<isize> = pyo3::sync::PyOnceLock::new();
    let Ok(blocks) = blocks.cast_exact::<pyo3::types::PyTuple>() else {
        return Ok(false);
    };
    for at in 0..blocks.len() {
        // A borrowed item: its count is read before any reference to it is
        // taken here.
        let held = crate::rt::pyobj::refcnt(&blocks.get_borrowed_item(at)?.to_owned()) - 1;
        if held != 1 {
            return Ok(false);
        }
        let block = blocks.get_item(at)?;
        if holds_only_text(&block) {
            continue;
        }
        if !block.is_exact_instance_of::<PyToolResultBlock>() {
            return Ok(false);
        }
        let read =
            crate::types::model::existing_instance_dict::<PyToolResultBlock>(&block, &OFFSET)?;
        if read.is_some_and(|dict| !dict.is_empty()) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Take back what a native message handed out, when nothing but the
/// message itself holds it: then nothing can change it in place, and the
/// message stands for its Rust value until it hands those fields out again
/// (a read of `metadata`, `content_blocks` or `reasoning_items` finds them
/// held back, hands them out, and tells it, as a first read does:
/// [`crate::types::model::on_handed_out`]). `true` when it did so.
///
/// Proved, not estimated, and a doubt keeps what was handed out where it
/// is. Every reference to the instance dictionary and to each of those
/// fields is counted: the dictionary is held by the object's slot alone; a
/// field by the dictionary and by the model's own set of host objects
/// ([`crate::types::model::HostFields::refs_to`], exact, and only while no
/// clone shares that set); every container under a field by the container
/// it sits in alone, down to values nothing changes in place. An object of
/// a subclass, a key of the dictionary that is not a declared field, a type
/// under a field it does not know: the message keeps what it handed out.
///
/// The caller has just found that the message stands for `known`, its
/// Rust value ([`message_standing`]); nothing of the host runs in between.
pub(crate) fn rest_message(message: &Bound<'_, PyAny>) -> PyResult<bool> {
    let Some((dict, taken)) = held_alone(message)? else {
        return Ok(false);
    };
    if taken.is_empty() {
        return Ok(false);
    }
    for name in taken {
        dict.del_item(name)?;
    }
    Ok(true)
}

/// Whether nothing but `message` itself reaches what it handed out, proved
/// as [`rest_message`] proves it, without taking anything back: a holder that
/// also knows nothing of the host holds `message` itself can then tell that
/// nothing changes it in place until it hands `message` out again.
pub(crate) fn message_held_alone(message: &Bound<'_, PyAny>) -> PyResult<bool> {
    Ok(held_alone(message)?.is_some())
}

/// What [`held_alone`] found: the instance dictionary and the names of the
/// fields it holds that nothing else reaches.
type HeldAlone<'py> = Option<(
    Bound<'py, pyo3::types::PyDict>,
    Vec<&'py Bound<'py, pyo3::types::PyString>>,
)>;

/// The proof of [`rest_message`]: the instance dictionary and the fields it
/// would take back, when nothing but the message reaches any of them.
fn held_alone<'py>(message: &Bound<'py, PyAny>) -> PyResult<HeldAlone<'py>> {
    static OFFSET: pyo3::sync::PyOnceLock<isize> = pyo3::sync::PyOnceLock::new();
    if !message.is_exact_instance_of::<PyMessage>() {
        return Ok(None);
    }
    let native = message.cast::<PyMessage>()?;
    let Some(dict) = crate::types::model::existing_instance_dict::<PyMessage>(message, &OFFSET)?
    else {
        return Ok(None);
    };
    let py = message.py();
    // The object's slot and `dict` here.
    if crate::rt::pyobj::refcnt(dict.as_any()) != 2 {
        return Ok(None);
    }
    let host = &native.get().host;
    let mut taken = Vec::new();
    for name in [
        pyo3::intern!(py, "metadata"),
        pyo3::intern!(py, "content_blocks"),
        pyo3::intern!(py, "reasoning_items"),
    ] {
        // SAFETY: a borrowed reference of a live dictionary, read under the
        // GIL; its count is read before any reference to it is taken here.
        let (field, held) = unsafe {
            let field = pyo3::ffi::PyDict_GetItemWithError(dict.as_ptr(), name.as_ptr());
            if field.is_null() {
                if let Some(err) = PyErr::take(py) {
                    return Err(err);
                }
                continue;
            }
            // A value nothing changes in place (`None` for no reasoning
            // items, an empty tuple of blocks) needs no taking back; such
            // objects are often immortal, their counts say nothing.
            if is_leaf(field)
                || (pyo3::ffi::Py_TYPE(field) == std::ptr::addr_of_mut!(pyo3::ffi::PyTuple_Type)
                    && pyo3::ffi::PyTuple_Size(field) == 0)
            {
                continue;
            }
            (field, pyo3::ffi::Py_REFCNT(field))
        };
        let Some(own) = host.refs_to(field) else {
            return Ok(None);
        };
        if usize::try_from(held).ok() != Some(1 + own) {
            return Ok(None);
        }
        let alone = if name.to_str()? == "content_blocks" {
            // SAFETY: `field` is held by `dict` for the whole call.
            blocks_reached_through_alone(&unsafe { Bound::from_borrowed_ptr(py, field) })?
        } else {
            // SAFETY: as above; nothing runs Python code meanwhile.
            unsafe { reached_through_alone(field, 0) }
        };
        if !alone {
            return Ok(None);
        }
        taken.push(name);
    }
    // Last, as the dearest: a key that is not a declared field (a write
    // past the model) may hold anything.
    static DECLARED: pyo3::sync::PyOnceLock<&'static crate::types::model_fields::Layout> =
        pyo3::sync::PyOnceLock::new();
    let layout = DECLARED.get_or_init(py, || crate::types::model_fields::layout(py, "Message"));
    // SAFETY: a borrowed walk of a live dictionary under the GIL, no Python
    // code runs; the declared names are interned, so a key the dictionary
    // holds under one is that very object.
    unsafe {
        let mut at: pyo3::ffi::Py_ssize_t = 0;
        let mut key = std::ptr::null_mut();
        let mut value = std::ptr::null_mut();
        while pyo3::ffi::PyDict_Next(dict.as_ptr(), &mut at, &mut key, &mut value) != 0 {
            if layout.keys.iter().any(|declared| declared.as_ptr() == key) {
                continue;
            }
            let key = Bound::from_borrowed_ptr(py, key);
            let Ok(key) = key.cast_exact::<pyo3::types::PyString>() else {
                return Ok(None);
            };
            if !layout.names.contains(&key.to_str()?) {
                return Ok(None);
            }
        }
    }
    Ok(Some((dict, taken)))
}

/// Whether no weak reference names `message`, read from the object's list of
/// them without a call; `None` for an object that is not exactly a native
/// `Message`, which the caller asks the interpreter's way.
pub(crate) fn has_no_weakrefs(message: &Bound<'_, PyAny>) -> PyResult<Option<bool>> {
    static OFFSET: pyo3::sync::PyOnceLock<isize> = pyo3::sync::PyOnceLock::new();
    if !message.is_exact_instance_of::<PyMessage>() {
        return Ok(None);
    }
    let py = message.py();
    let offset = *OFFSET.get_or_try_init(py, || -> PyResult<isize> {
        py.get_type::<PyMessage>()
            .getattr(pyo3::intern!(py, "__weakrefoffset__"))?
            .extract::<isize>()
    })?;
    if offset <= 0 {
        return Ok(None);
    }
    // SAFETY: `message` is an instance of `PyMessage` itself, whose layout
    // carries the list of its weak references at the positive offset the
    // class publishes; the slot is null or the list's head.
    let head = unsafe {
        *message
            .as_ptr()
            .cast::<u8>()
            .offset(offset)
            .cast::<*mut pyo3::ffi::PyObject>()
    };
    Ok(Some(head.is_null()))
}

/// The allocation a native message was made over, whatever Python has done
/// to what it handed out since; `None` for any other object.
pub(crate) fn message_allocation(
    message: &Bound<'_, PyAny>,
) -> Option<std::sync::Arc<core::Message>> {
    Some(message.cast::<PyMessage>().ok()?.get().inner.clone())
}

/// How a native message stands against `known`, the value a holder of the
/// message took it for when it last looked.
pub(crate) enum Standing {
    /// Nothing the message has handed to Python can be changed in place
    /// (or the object is not a native message): it stands for `known`
    /// until it hands something out ([`crate::types::model::on_handed_out`]).
    Fixed,
    /// It has handed out what can change, and still stands for `known`.
    Same,
    /// It stands for this value now.
    Changed(std::sync::Arc<core::Message>),
}

/// See [`Standing`]. The common answers cost a few dictionary reads: the
/// metadata is compared with `known`'s in place, the blocks and the
/// reasoning items by whether one can have changed at all.
pub(crate) fn message_standing(
    message: &Bound<'_, PyAny>,
    known: &std::sync::Arc<core::Message>,
) -> PyResult<Standing> {
    message_standing_printed(message, known, &mut None, &mut None)
}

/// Whether two messages that are equal state the keys of every dictionary in
/// their blocks (a tool result's metadata and its images') and reasoning items
/// in the same order: `==` of the crate's values takes two maps as equal in any
/// order, and a dump lists the keys as the host's dictionary holds them.
fn same_rest_in_order(a: &core::Message, b: &core::Message) -> bool {
    let of = |message: &core::Message| {
        protocore::exec::stack::deep(|| {
            (
                serde_json::to_value(&message.content_blocks),
                serde_json::to_value(&message.reasoning_items),
            )
        })
    };
    match (of(a), of(b)) {
        ((Ok(blocks_a), Ok(items_a)), (Ok(blocks_b), Ok(items_b))) => {
            crate::types::model::same_in_order(&blocks_a, &blocks_b)
                && crate::types::model::same_in_order(&items_a, &items_b)
        }
        _ => false,
    }
}

/// How many times [`message_standing_printed`] compared a message's blocks
/// and reasoning items with its own allocation's, for the binding's tests.
#[cfg(feature = "rt-testing")]
static REST_COMPARES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// See [`REST_COMPARES`].
#[cfg(feature = "rt-testing")]
pub(crate) fn rest_compares() -> u64 {
    REST_COMPARES.load(std::sync::atomic::Ordering::Relaxed)
}

/// How many times a look found a message's metadata equal to what its holder
/// knew by the print of its shape, and how many times by comparing the values.
#[cfg(feature = "rt-testing")]
static PRINT_HITS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(feature = "rt-testing")]
static VALUE_COMPARES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// See [`PRINT_HITS`]: `(by print, by values)`.
#[cfg(feature = "rt-testing")]
pub(crate) fn metadata_compares() -> (u64, u64) {
    use std::sync::atomic::Ordering::Relaxed;
    (PRINT_HITS.load(Relaxed), VALUE_COMPARES.load(Relaxed))
}

/// [`message_standing`] for a holder that asks again and again about the
/// same message against the same `known`: `rest_known` keeps whether
/// `known`'s blocks and reasoning items are the Rust value's, which the
/// first answer that needs it compares and every later one reads. The
/// holder empties it when it takes another `known` for the message (a
/// message's own Rust value never changes).
///
/// `print` is the shape of the metadata dictionary when it was last found
/// equal to `known`'s metadata: a dictionary with that shape and those leaf
/// objects holds the same data, and is passed without a comparison. The
/// holder empties it together with `rest_known`.
pub(crate) fn message_standing_printed(
    message: &Bound<'_, PyAny>,
    known: &std::sync::Arc<core::Message>,
    rest_known: &mut Option<bool>,
    print: &mut Option<std::sync::Arc<crate::types::model::DataPrint>>,
) -> PyResult<Standing> {
    static OFFSET: pyo3::sync::PyOnceLock<isize> = pyo3::sync::PyOnceLock::new();
    let Ok(native) = message.cast::<PyMessage>() else {
        return Ok(Standing::Fixed);
    };
    let inner = &native.get().inner;
    let against = |now: std::sync::Arc<core::Message>| {
        // `==` of two messages takes their metadata maps as equal in any
        // order; a dump lists the keys in the order the dictionary held them.
        if std::sync::Arc::ptr_eq(&now, known)
            || (*now == **known
                && crate::types::model::same_map_in_order(&now.metadata, &known.metadata)
                && same_rest_in_order(&now, known))
        {
            Standing::Same
        } else {
            Standing::Changed(now)
        }
    };
    let dict = crate::types::model::existing_instance_dict::<PyMessage>(native.as_any(), &OFFSET)?;
    let Some(dict) = dict.filter(|dict| !dict.is_empty()) else {
        // Nothing handed out: the message is its own allocation.
        return Ok(if std::sync::Arc::ptr_eq(inner, known) {
            Standing::Fixed
        } else {
            against(inner.clone())
        });
    };
    let py = native.py();
    let metadata = dict.get_item(pyo3::intern!(py, "metadata"))?;
    let blocks = dict.get_item(pyo3::intern!(py, "content_blocks"))?;
    let reasoning = dict.get_item(pyo3::intern!(py, "reasoning_items"))?;
    // Whether the blocks and the reasoning items are the Rust value's
    // still, and whether one of them could stop being so.
    let mut fixed = dict.len() <= 6 && metadata.is_none();
    let mut rest_unchanged = dict.len() <= 6;
    if let Some(held) = &blocks {
        match held.cast::<pyo3::types::PyTuple>() {
            Ok(blocks) => {
                for block in blocks.iter() {
                    if holds_only_text(&block) {
                        continue;
                    }
                    fixed = false;
                    if crate::types::model::may_have_changed(&block, 0)? {
                        rest_unchanged = false;
                        break;
                    }
                }
            }
            Err(_) => {
                fixed = false;
                rest_unchanged = false;
            }
        }
    }
    if let Some(held) = &reasoning
        && !held.is_none()
    {
        fixed = false;
        if crate::types::model::may_have_changed(held, 0)? {
            rest_unchanged = false;
        }
    }
    if fixed {
        return Ok(if std::sync::Arc::ptr_eq(inner, known) {
            Standing::Fixed
        } else {
            against(inner.clone())
        });
    }
    if rest_unchanged {
        // The message is its Rust value with the metadata Python holds.
        let metadata_of = |value: &core::Message| match &metadata {
            Some(held) => held
                .cast_exact::<pyo3::types::PyDict>()
                .is_ok_and(|held| crate::types::model::holds_map_exactly(held, &value.metadata)),
            None => value.metadata == inner.metadata,
        };
        // The same against `known`, by the print when the dictionary has the
        // shape it was found equal in.
        let metadata_of_known =
            |print: &mut Option<std::sync::Arc<crate::types::model::DataPrint>>| match &metadata {
                Some(held) => held.cast_exact::<pyo3::types::PyDict>().is_ok_and(|held| {
                    if print.as_ref().is_some_and(|print| print.matches(held)) {
                        #[cfg(feature = "rt-testing")]
                        PRINT_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        return true;
                    }
                    #[cfg(feature = "rt-testing")]
                    VALUE_COMPARES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let equal = crate::types::model::holds_map_exactly(held, &known.metadata);
                    if equal {
                        *print = crate::types::model::DataPrint::of(held).map(std::sync::Arc::new);
                    }
                    equal
                }),
                None => known.metadata == inner.metadata,
            };
        // `known` differs from the Rust value only where an earlier look
        // found a change: its blocks and reasoning items are compared only
        // then.
        let rest_is_known = std::sync::Arc::ptr_eq(inner, known)
            || *rest_known.get_or_insert_with(|| {
                #[cfg(feature = "rt-testing")]
                REST_COMPARES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                known.content_blocks == inner.content_blocks
                    && known.reasoning_items == inner.reasoning_items
                    && same_rest_in_order(known, inner)
            });
        if rest_is_known && metadata_of_known(print) {
            return Ok(Standing::Same);
        }
        if metadata_of(inner) {
            return Ok(against(inner.clone()));
        }
    }
    Ok(against(PyMessage::current(native)?.inner))
}

/// A block of one of this package's own classes whose every field is text or
/// a member of an enumeration: nothing it hands out can change in place.
fn holds_only_text(block: &Bound<'_, PyAny>) -> bool {
    block.is_exact_instance_of::<PyTextBlock>()
        || block.is_exact_instance_of::<PyToolUseBlock>()
        || block.is_exact_instance_of::<PyThinkingBlock>()
        || block.is_exact_instance_of::<PyImageRefBlock>()
}

/// The crate's message behind a native `Message`, as it stands now.
fn message_of(message: &Bound<'_, PyAny>) -> PyResult<std::sync::Arc<core::Message>> {
    match message.cast::<PyMessage>() {
        Ok(native) => current_message(native),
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
    let refs = core::message_image_refs(&*message_of(message)?);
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
    let images = core::message_tool_images(&*message_of(message)?);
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

/// `_reject_non_finite_floats(value, *, field)`: refuse a non-finite float
/// or runaway nesting anywhere under `value`; `value` itself otherwise.
#[pyfunction]
#[pyo3(signature = (value, *, field))]
fn _reject_non_finite_floats<'py>(
    value: Bound<'py, PyAny>,
    field: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let field = field.str()?.to_string();
    crate::types::pydantic::scan_for_non_finite(&value, &field, &field)?;
    Ok(value)
}

/// `_scan_for_non_finite(value, *, field, path)`.
#[pyfunction]
#[pyo3(signature = (value, *, field, path))]
fn _scan_for_non_finite(
    value: &Bound<'_, PyAny>,
    field: &Bound<'_, PyAny>,
    path: &Bound<'_, PyAny>,
) -> PyResult<()> {
    crate::types::pydantic::scan_for_non_finite(
        value,
        &field.str()?.to_string(),
        &path.str()?.to_string(),
    )
}

/// `_cap_tool_images(value, *, field)`: the images as a tuple, refused past
/// the crate's cap.
#[pyfunction]
#[pyo3(signature = (value, *, field))]
fn _cap_tool_images<'py>(
    value: &Bound<'py, PyAny>,
    field: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, pyo3::types::PyTuple>> {
    let py = value.py();
    let count = value.len()?;
    core::cap_tool_image_count(count, &field.str()?.to_string())
        .map_err(pyo3::exceptions::PyValueError::new_err)?;
    py.get_type::<pyo3::types::PyTuple>()
        .call1((value,))?
        .cast_into::<pyo3::types::PyTuple>()
        .map_err(Into::into)
}

/// The module's names built on first access: the ones that hold members of
/// `MessageOrigin`, a class of the facade module.
fn lazy(py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
    let origin = || facade_attr(py, MODULE, "MessageOrigin");
    Ok(match name {
        "_ORIGIN_BY_RECOVERY_KIND" => {
            let origin = origin()?;
            let table = pyo3::types::PyDict::new(py);
            for (kind, member) in core::ORIGIN_BY_RECOVERY_KIND {
                table.set_item(kind, origin.call1((member.as_str(),))?)?;
            }
            Some(table.into_any().unbind())
        }
        "_ORIGIN_VALUES" => Some(
            pyo3::types::PyFrozenSet::new(
                py,
                core::MessageOrigin::ALL
                    .iter()
                    .map(|member| member.as_str()),
            )?
            .into_any()
            .unbind(),
        ),
        _ => None,
    })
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
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(_reject_non_finite_floats, &ns)?,
    )?;
    add_function(&ns, MODULE, wrap_pyfunction!(_scan_for_non_finite, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(_cap_tool_images, &ns)?)?;
    crate::bind::leaves::publish_lazy(m, MODULE, lazy)?;
    Ok(())
}
