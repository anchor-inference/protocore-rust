// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use indexmap::IndexMap;
use std::collections::HashMap;

use chrono::{DateTime, Datelike, Timelike, Utc};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyModule, PyTuple, PyType};
use serde_json::Value;

use protocore::constants::{
    MAX_ARTIFACTS, MAX_DELEGATE_TASK_CHARS, MAX_LLM_CALL_DETAILS, MAX_REPORT_EVENTS,
    MAX_SUBAGENT_RUNS, MAX_TOOL_CALL_ARGUMENT_BYTES, MAX_TOOL_CALL_DETAILS, MAX_WARNINGS,
};
use protocore::contracts::attempt_ledger::{AttemptLedger, DeliverableDeclaration};
use protocore::contracts::types::{
    AgentEnvelope, BlobMetadata, BlockVisibility, CompactionSourceRef, ContentBlockKind,
    EnvelopeKind, Event, ExecutionReport, HookEvent, ImageRefBlock, LLMCallRecord, Message,
    MessageRole, PARTIAL_ASSISTANT_ATTEMPT_METADATA_KEY, Run, RunState, RunStatus,
    SYNTHETIC_RECOVERY_CIRCUIT_BREAKER, SYNTHETIC_RECOVERY_GUARANTEED_TERMINAL,
    SYNTHETIC_RECOVERY_LONGFILE_CONTINUE, SYNTHETIC_RECOVERY_LONGFILE_SALVAGE,
    SYNTHETIC_RECOVERY_LONGFILE_TERMINAL_SEAL, SYNTHETIC_RECOVERY_MAX_OUTPUT_CONTINUE,
    SYNTHETIC_RECOVERY_POST_TOOL_EMPTY_NUDGE, SYNTHETIC_RECOVERY_PRE_DISPATCH_TERMINAL_VERIFY,
    SYNTHETIC_RECOVERY_PRE_TERMINAL_SELF_VERIFY, SYNTHETIC_RECOVERY_PROSE_GATE_REPAIR,
    SYNTHETIC_RECOVERY_SANDBOX_DOWN_NUDGE, SYNTHETIC_RECOVERY_TERMINAL_REPAIR,
    SYNTHETIC_RECOVERY_TERMINAL_TOOL_NUDGE, SYNTHETIC_RECOVERY_THINKING_CONTINUE,
    SYNTHETIC_RECOVERY_TRUNCATION_CONTINUE, Session, SkillManifest, StopReason, SubagentDef,
    SubagentResult, SubagentTask, TextBlock, ThinkingBlock, Todo, TodoStatus, ToolCall,
    ToolCallRecord, ToolPrecondition, ToolResult, ToolResultBlock, ToolUseBlock,
    TypeValidationError,
};

use crate::compat::{
    GivenFields, dump_value, forbid_extra, json_from_py, json_to_py, load_json, load_value,
    merge_args_kwargs, py_to_value, pydantic_validation_error, require_field,
};

fn ve(py: Python<'_>, title: &str, err: TypeValidationError) -> PyErr {
    pydantic_validation_error(py, title, &err.to_string())
}

fn ve_msg(py: Python<'_>, title: &str, msg: &str) -> PyErr {
    pydantic_validation_error(py, title, msg)
}

#[pyclass(
    frozen,
    subclass,
    name = "TextBlock",
    module = "protocore.contracts.types"
)]
#[derive(Clone)]
struct PyTextBlock {
    inner: TextBlock,
    given: GivenFields,
}

#[pymethods]
impl PyTextBlock {
    #[new]
    #[pyo3(signature = (text, visibility=None, kind=None, **kwargs))]
    fn new(
        py: Python<'_>,
        text: String,
        visibility: Option<Bound<'_, PyAny>>,
        kind: Option<Bound<'_, PyAny>>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let given = crate::compat::given_fields(
            &[
                ("text", &text),
                ("visibility", &visibility),
                ("kind", &kind),
            ],
            kwargs,
        )?;

        forbid_extra(py, "TextBlock", kwargs, &["text", "visibility", "kind"])?;
        let _ = kind;
        let vis = match visibility {
            None => BlockVisibility::Public,
            Some(v) => extract_visibility(&v)?,
        };
        Ok(Self {
            inner: TextBlock::new(text, vis),
            given,
        })
    }

    #[getter]
    fn kind(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        intern_kind(py, self.inner.kind)
    }
    #[getter]
    fn text(&self) -> String {
        self.inner.text.clone()
    }
    #[getter]
    fn visibility(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        intern_vis(py, self.inner.visibility)
    }

    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump(
            py,
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_dump(py, slf, dumped)
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let py = slf.py();
        let dumped = crate::compat::model_dump_json(
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_document(py, slf, dumped)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let value = json_from_py(&obj)?;
        let inner: TextBlock = load_value(value).map_err(|e| ve_msg(cls.py(), "TextBlock", &e))?;
        Ok(Py::new(
            cls.py(),
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: TextBlock = load_json(text).map_err(|e| ve_msg(cls.py(), "TextBlock", &e))?;
        let given =
            GivenFields::from_value(&serde_json::from_str(text).unwrap_or(serde_json::Value::Null));
        Ok(Py::new(cls.py(), Self { inner, given })?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false))
    }

    /// Leave ``visibility`` out of the dump when it is the default.
    ///
    /// The blocks with something to say about where they belong are the rare
    /// ones; every ordinary text block ever written carries ``PUBLIC``, which
    /// is what a reader assumes when the key is absent. This block's own dump
    /// already leaves it out natively — stated here as the same rule over
    /// whatever mapping the handler produced, so a caller that wraps its own
    /// serialisation around a block gets the same omission.
    #[pyo3(name = "_omit_default_visibility")]
    fn omit_default_visibility(
        slf: PyRef<'_, Self>,
        handler: &Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let data = handler.call1((slf,))?;
        let public = intern_vis(py, BlockVisibility::Public)?;
        if let Ok(mapping) = data.cast::<PyDict>()
            && let Some(current) = mapping.get_item("visibility")?
            && current.eq(public.bind(py))?
        {
            mapping.del_item("visibility")?;
        }
        Ok(data.unbind())
    }
}

fn extract_visibility(v: &Bound<'_, PyAny>) -> PyResult<BlockVisibility> {
    let s: String = v.extract()?;
    Ok(match s.as_str() {
        "collapsed" => BlockVisibility::Collapsed,
        "hidden" => BlockVisibility::Hidden,
        "debug" => BlockVisibility::Debug,
        _ => BlockVisibility::Public,
    })
}

/// Resolve an interned member of one of the facade's ``StrEnum`` classes.
///
/// The facade is imported at call time rather than at module load: the native
/// module is built first and the facade is what imports it.
fn facade_enum_member(py: Python<'_>, class_name: &str, member: &str) -> PyResult<Py<PyAny>> {
    let types = py.import("protocore.contracts.types")?;
    Ok(types.getattr(class_name)?.getattr(member)?.unbind())
}

fn intern_kind(py: Python<'_>, kind: ContentBlockKind) -> PyResult<Py<PyAny>> {
    let name = match kind {
        ContentBlockKind::Text => "text",
        ContentBlockKind::ToolUse => "tool_use",
        ContentBlockKind::ToolResult => "tool_result",
        ContentBlockKind::Thinking => "thinking",
        ContentBlockKind::ImageRef => "image_ref",
    };
    facade_enum_member(py, "ContentBlockKind", name)
}

fn intern_vis(py: Python<'_>, vis: BlockVisibility) -> PyResult<Py<PyAny>> {
    let name = match vis {
        BlockVisibility::Public => "PUBLIC",
        BlockVisibility::Collapsed => "COLLAPSED",
        BlockVisibility::Hidden => "HIDDEN",
        BlockVisibility::Debug => "DEBUG",
    };
    facade_enum_member(py, "BlockVisibility", name)
}

fn intern_role(py: Python<'_>, role: MessageRole) -> PyResult<Py<PyAny>> {
    let name = match role {
        MessageRole::System => "system",
        MessageRole::User => "user",
        MessageRole::Assistant => "assistant",
        MessageRole::Tool => "tool",
    };
    facade_enum_member(py, "MessageRole", name)
}

fn intern_run_status(py: Python<'_>, status: RunStatus) -> PyResult<Py<PyAny>> {
    let name = match status {
        RunStatus::Queued => "queued",
        RunStatus::Running => "running",
        RunStatus::Completed => "completed",
        RunStatus::Partial => "partial",
        RunStatus::Error => "error",
        RunStatus::Cancelled => "cancelled",
        RunStatus::Incomplete => "incomplete",
        RunStatus::Paused => "paused",
    };
    facade_enum_member(py, "RunStatus", name)
}

pub(crate) fn intern_stop_reason(py: Python<'_>, reason: StopReason) -> PyResult<Py<PyAny>> {
    let name = match reason {
        StopReason::EndTurn => "end_turn",
        StopReason::ToolUse => "tool_use",
        StopReason::MaxTokens => "max_tokens",
        StopReason::MaxTurns => "max_turns",
        StopReason::StopSequence => "stop_sequence",
        StopReason::Error => "error",
        StopReason::Cancelled => "cancelled",
    };
    facade_enum_member(py, "StopReason", name)
}

fn intern_todo_status(py: Python<'_>, status: TodoStatus) -> PyResult<Py<PyAny>> {
    let name = match status {
        TodoStatus::Pending => "pending",
        TodoStatus::InProgress => "in_progress",
        TodoStatus::Completed => "completed",
        TodoStatus::Blocked => "blocked",
    };
    facade_enum_member(py, "TodoStatus", name)
}

fn intern_hook_event(py: Python<'_>, event: HookEvent) -> PyResult<Py<PyAny>> {
    let name = match event {
        HookEvent::PreToolUse => "pre_tool_use",
        HookEvent::PostToolUse => "post_tool_use",
        HookEvent::UserPromptSubmit => "user_prompt_submit",
        HookEvent::SessionStart => "session_start",
        HookEvent::SessionEnd => "session_end",
        HookEvent::PreCompact => "pre_compact",
        HookEvent::PostCompact => "post_compact",
        HookEvent::FileChanged => "file_changed",
        HookEvent::SubagentStart => "subagent_start",
        HookEvent::SubagentStop => "subagent_stop",
    };
    facade_enum_member(py, "HookEvent", name)
}

fn extract_run_status(v: &Bound<'_, PyAny>) -> PyResult<RunStatus> {
    let s: String = v.extract()?;
    Ok(match s.as_str() {
        "queued" => RunStatus::Queued,
        "running" => RunStatus::Running,
        "completed" => RunStatus::Completed,
        "partial" => RunStatus::Partial,
        "error" => RunStatus::Error,
        "cancelled" => RunStatus::Cancelled,
        "incomplete" => RunStatus::Incomplete,
        "paused" => RunStatus::Paused,
        other => {
            return Err(ve_msg(
                v.py(),
                "RunStatus",
                &format!("invalid RunStatus {other}"),
            ));
        }
    })
}

fn extract_stop_reason(v: &Bound<'_, PyAny>) -> PyResult<StopReason> {
    let s: String = v.extract()?;
    Ok(match s.as_str() {
        "end_turn" => StopReason::EndTurn,
        "tool_use" => StopReason::ToolUse,
        "max_tokens" => StopReason::MaxTokens,
        "max_turns" => StopReason::MaxTurns,
        "stop_sequence" => StopReason::StopSequence,
        "error" => StopReason::Error,
        "cancelled" => StopReason::Cancelled,
        other => {
            return Err(ve_msg(
                v.py(),
                "StopReason",
                &format!("invalid StopReason {other}"),
            ));
        }
    })
}

fn extract_todo_status(v: &Bound<'_, PyAny>) -> PyResult<TodoStatus> {
    let s: String = v.extract()?;
    Ok(match s.as_str() {
        "pending" => TodoStatus::Pending,
        "in_progress" => TodoStatus::InProgress,
        "completed" => TodoStatus::Completed,
        "blocked" => TodoStatus::Blocked,
        other => {
            return Err(ve_msg(
                v.py(),
                "TodoStatus",
                &format!("invalid TodoStatus {other}"),
            ));
        }
    })
}

fn datetime_to_py(py: Python<'_>, dt: DateTime<Utc>) -> PyResult<Py<PyAny>> {
    let datetime = py.import("datetime")?;
    let utc = datetime.getattr("UTC")?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("tzinfo", utc)?;
    Ok(datetime
        .getattr("datetime")?
        .call(
            (
                dt.year(),
                dt.month(),
                dt.day(),
                dt.hour(),
                dt.minute(),
                dt.second(),
                i32::try_from(dt.timestamp_subsec_micros()).unwrap_or(0),
            ),
            Some(&kwargs),
        )?
        .unbind())
}

fn extract_datetime(v: &Bound<'_, PyAny>) -> PyResult<DateTime<Utc>> {
    if let Ok(s) = v.extract::<String>() {
        return DateTime::parse_from_rfc3339(&s)
            .map(|d| d.with_timezone(&Utc))
            .or_else(|_| {
                chrono::NaiveDateTime::parse_from_str(&s, "%Y-%m-%dT%H:%M:%S%.f")
                    .map(|n| n.and_utc())
            })
            .or_else(|_| {
                chrono::NaiveDateTime::parse_from_str(&s, "%Y-%m-%dT%H:%M:%S").map(|n| n.and_utc())
            })
            .map_err(|e| ve_msg(v.py(), "datetime", &e.to_string()));
    }
    // A real moment states itself exactly; a number of seconds cannot, so the
    // text form is read first and the float path is left for a caller that
    // hands over a bare timestamp.
    if let Ok(stated) = v.call_method0("isoformat")
        && let Ok(iso) = stated.extract::<String>()
        && let Ok(moment) = crate::compat::parse_datetime(&iso)
    {
        return Ok(moment);
    }
    if let Ok(ts) = v.call_method0("timestamp") {
        let ts: f64 = ts.extract()?;
        let secs = ts.trunc() as i64;
        let nsecs = ((ts.fract().abs() * 1_000_000_000.0) as u32).min(999_999_999);
        return DateTime::<Utc>::from_timestamp(secs, nsecs)
            .ok_or_else(|| ve_msg(v.py(), "datetime", "invalid timestamp"));
    }
    load_value(json_from_py(v)?).map_err(|e| ve_msg(v.py(), "datetime", &e))
}

fn extract_metadata(v: &Bound<'_, PyAny>) -> PyResult<IndexMap<String, Value>> {
    load_value(json_from_py(v)?).map_err(|e| ve_msg(v.py(), "metadata", &e))
}

fn extract_string_vec(v: &Bound<'_, PyAny>) -> PyResult<Vec<String>> {
    let mut out = Vec::new();
    for item in v.try_iter()? {
        out.push(item?.extract()?);
    }
    Ok(out)
}

fn dump_mode<T: serde::Serialize>(
    py: Python<'_>,
    inner: &T,
    mode: Option<&str>,
) -> PyResult<Py<PyAny>> {
    let _ = mode;
    json_to_py(py, &dump_value(inner)?)
}

#[pyclass(
    frozen,
    subclass,
    name = "ThinkingBlock",
    module = "protocore.contracts.types"
)]
#[derive(Clone)]
struct PyThinkingBlock {
    inner: ThinkingBlock,
    given: GivenFields,
}

#[pymethods]
impl PyThinkingBlock {
    #[new]
    #[pyo3(signature = (text, kind=None, **kwargs))]
    fn new(
        py: Python<'_>,
        text: String,
        kind: Option<Bound<'_, PyAny>>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let given = crate::compat::given_fields(&[("text", &text), ("kind", &kind)], kwargs)?;

        forbid_extra(py, "ThinkingBlock", kwargs, &["text", "kind"])?;
        let _ = kind;
        Ok(Self {
            inner: ThinkingBlock {
                kind: ContentBlockKind::Thinking,
                text,
            },
            given,
        })
    }
    #[getter]
    fn text(&self) -> String {
        self.inner.text.clone()
    }
    #[getter]
    fn kind(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        intern_kind(py, self.inner.kind)
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump(
            py,
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_dump(py, slf, dumped)
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let py = slf.py();
        let dumped = crate::compat::model_dump_json(
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_document(py, slf, dumped)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: ThinkingBlock =
            load_value(json_from_py(&obj)?).map_err(|e| ve_msg(cls.py(), "ThinkingBlock", &e))?;
        Ok(Py::new(
            cls.py(),
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: ThinkingBlock =
            load_json(text).map_err(|e| ve_msg(cls.py(), "ThinkingBlock", &e))?;
        let given =
            GivenFields::from_value(&serde_json::from_str(text).unwrap_or(serde_json::Value::Null));
        Ok(Py::new(cls.py(), Self { inner, given })?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false))
    }
}

#[pyclass(
    frozen,
    subclass,
    name = "ToolUseBlock",
    module = "protocore.contracts.types"
)]
#[derive(Clone)]
struct PyToolUseBlock {
    inner: ToolUseBlock,
    given: GivenFields,
}

#[pymethods]
impl PyToolUseBlock {
    #[new]
    #[pyo3(signature = (tool_call_id, name, arguments_json, kind=None, **kwargs))]
    fn new(
        py: Python<'_>,
        tool_call_id: String,
        name: String,
        arguments_json: String,
        kind: Option<Bound<'_, PyAny>>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let given = crate::compat::given_fields(
            &[
                ("tool_call_id", &tool_call_id),
                ("name", &name),
                ("arguments_json", &arguments_json),
                ("kind", &kind),
            ],
            kwargs,
        )?;

        forbid_extra(
            py,
            "ToolUseBlock",
            kwargs,
            &["tool_call_id", "name", "arguments_json", "kind"],
        )?;
        let _ = kind;
        ToolUseBlock::new(tool_call_id, name, arguments_json)
            .map(|inner| Self { inner, given })
            .map_err(|e| ve(py, "ToolUseBlock", e))
    }
    #[getter]
    fn kind(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        intern_kind(py, self.inner.kind)
    }
    #[getter]
    fn tool_call_id(&self) -> String {
        self.inner.tool_call_id.clone()
    }
    #[getter]
    fn name(&self) -> String {
        self.inner.name.clone()
    }
    #[getter]
    fn arguments_json(&self) -> String {
        self.inner.arguments_json.clone()
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump(
            py,
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_dump(py, slf, dumped)
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let py = slf.py();
        let dumped = crate::compat::model_dump_json(
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_document(py, slf, dumped)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: ToolUseBlock =
            load_value(json_from_py(&obj)?).map_err(|e| ve_msg(cls.py(), "ToolUseBlock", &e))?;
        if inner.arguments_json.len() > MAX_TOOL_CALL_ARGUMENT_BYTES {
            return Err(ve_msg(
                cls.py(),
                "ToolUseBlock",
                &format!("tool-call arguments exceed {MAX_TOOL_CALL_ARGUMENT_BYTES} bytes"),
            ));
        }
        Ok(Py::new(
            cls.py(),
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let py = cls.py();
        let document = crate::compat::json_text_to_py(py, "ToolUseBlock", text)?;
        Self::model_validate(cls, document.into_bound(py))
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false))
    }
}

#[pyclass(
    frozen,
    subclass,
    name = "ToolResultBlock",
    module = "protocore.contracts.types"
)]
#[derive(Clone)]
struct PyToolResultBlock {
    inner: ToolResultBlock,
    given: GivenFields,
}

#[pymethods]
impl PyToolResultBlock {
    #[new]
    #[pyo3(signature = (tool_call_id, content, is_error=None, metadata=None, kind=None, **kwargs))]
    fn new(
        py: Python<'_>,
        tool_call_id: String,
        content: String,
        is_error: Option<bool>,
        metadata: Option<Bound<'_, PyAny>>,
        kind: Option<Bound<'_, PyAny>>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let given = crate::compat::given_fields(
            &[
                ("tool_call_id", &tool_call_id),
                ("content", &content),
                ("is_error", &is_error),
                ("metadata", &metadata),
                ("kind", &kind),
            ],
            kwargs,
        )?;
        let is_error = is_error.unwrap_or(false);

        forbid_extra(
            py,
            "ToolResultBlock",
            kwargs,
            &["tool_call_id", "content", "is_error", "metadata", "kind"],
        )?;
        let _ = kind;
        let metadata = match metadata {
            Some(m) => {
                crate::compat::reject_non_finite(py, "ToolResultBlock", "metadata", &m)?;
                load_value(json_from_py(&m)?).map_err(|e| ve_msg(py, "ToolResultBlock", &e))?
            }
            None => Default::default(),
        };
        let inner = ToolResultBlock {
            kind: ContentBlockKind::ToolResult,
            tool_call_id,
            content,
            is_error,
            metadata,
        };
        Message {
            role: MessageRole::Assistant,
            content_blocks: vec![],
            reasoning_content: None,
            created_at: protocore::contracts::types::utc_now(),
            metadata: inner.metadata.clone(),
        }
        .validate()
        .map_err(|e| ve(py, "ToolResultBlock", e))?;
        Ok(Self { inner, given })
    }
    #[getter]
    fn kind(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        intern_kind(py, self.inner.kind)
    }
    #[getter]
    fn tool_call_id(&self) -> String {
        self.inner.tool_call_id.clone()
    }
    #[getter]
    fn content(&self) -> String {
        self.inner.content.clone()
    }
    #[getter]
    fn is_error(&self) -> bool {
        self.inner.is_error
    }
    #[getter]
    fn metadata(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        json_to_py(py, &dump_value(&self.inner.metadata)?)
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump(
            py,
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_dump(py, slf, dumped)
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let py = slf.py();
        let dumped = crate::compat::model_dump_json(
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_document(py, slf, dumped)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        crate::compat::reject_non_finite_in(cls.py(), "ToolResultBlock", "metadata", &obj)?;
        let inner: ToolResultBlock =
            load_value(json_from_py(&obj)?).map_err(|e| ve_msg(cls.py(), "ToolResultBlock", &e))?;
        Ok(Py::new(
            cls.py(),
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false))
    }
}

#[pyclass(
    frozen,
    subclass,
    name = "ImageRefBlock",
    module = "protocore.contracts.types"
)]
#[derive(Clone)]
struct PyImageRefBlock {
    inner: ImageRefBlock,
    given: GivenFields,
}

#[pymethods]
impl PyImageRefBlock {
    #[new]
    #[pyo3(signature = (blob_ref, mime_type=None, kind=None, **kwargs))]
    fn new(
        py: Python<'_>,
        blob_ref: String,
        mime_type: Option<String>,
        kind: Option<Bound<'_, PyAny>>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let given = crate::compat::given_fields(
            &[
                ("blob_ref", &blob_ref),
                ("mime_type", &mime_type),
                ("kind", &kind),
            ],
            kwargs,
        )?;

        forbid_extra(
            py,
            "ImageRefBlock",
            kwargs,
            &["blob_ref", "mime_type", "kind"],
        )?;
        let _ = kind;
        Ok(Self {
            inner: ImageRefBlock {
                kind: ContentBlockKind::ImageRef,
                blob_ref,
                mime_type: mime_type.unwrap_or_else(|| "image/png".into()),
            },
            given,
        })
    }
    #[getter]
    fn kind(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        intern_kind(py, self.inner.kind)
    }
    #[getter]
    fn blob_ref(&self) -> String {
        self.inner.blob_ref.clone()
    }
    #[getter]
    fn mime_type(&self) -> String {
        self.inner.mime_type.clone()
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump(
            py,
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_dump(py, slf, dumped)
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let py = slf.py();
        let dumped = crate::compat::model_dump_json(
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_document(py, slf, dumped)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: ImageRefBlock =
            load_value(json_from_py(&obj)?).map_err(|e| ve_msg(cls.py(), "ImageRefBlock", &e))?;
        Ok(Py::new(
            cls.py(),
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: ImageRefBlock =
            load_json(text).map_err(|e| ve_msg(cls.py(), "ImageRefBlock", &e))?;
        let given =
            GivenFields::from_value(&serde_json::from_str(text).unwrap_or(serde_json::Value::Null));
        Ok(Py::new(cls.py(), Self { inner, given })?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false))
    }
}

fn extract_role(v: &Bound<'_, PyAny>) -> PyResult<MessageRole> {
    let s: String = v.extract()?;
    Ok(match s.as_str() {
        "system" => MessageRole::System,
        "user" => MessageRole::User,
        "assistant" => MessageRole::Assistant,
        "tool" => MessageRole::Tool,
        other => {
            return Err(ve_msg(v.py(), "Message", &format!("invalid role {other}")));
        }
    })
}

pub(crate) fn block_from_py(
    obj: &Bound<'_, PyAny>,
) -> PyResult<protocore::contracts::types::ContentBlock> {
    use protocore::contracts::types::ContentBlock;
    if let Ok(b) = obj.cast::<PyTextBlock>() {
        return Ok(ContentBlock::Text {
            text: b.get().inner.text.clone(),
            visibility: b.get().inner.visibility,
        });
    }
    if let Ok(b) = obj.cast::<PyThinkingBlock>() {
        return Ok(ContentBlock::Thinking {
            text: b.get().inner.text.clone(),
        });
    }
    if let Ok(b) = obj.cast::<PyToolUseBlock>() {
        return Ok(ContentBlock::ToolUse {
            tool_call_id: b.get().inner.tool_call_id.clone(),
            name: b.get().inner.name.clone(),
            arguments_json: b.get().inner.arguments_json.clone(),
        });
    }
    if let Ok(b) = obj.cast::<PyToolResultBlock>() {
        return Ok(ContentBlock::ToolResult {
            tool_call_id: b.get().inner.tool_call_id.clone(),
            content: b.get().inner.content.clone(),
            is_error: b.get().inner.is_error,
            metadata: b.get().inner.metadata.clone(),
        });
    }
    if let Ok(b) = obj.cast::<PyImageRefBlock>() {
        return Ok(ContentBlock::ImageRef {
            blob_ref: b.get().inner.blob_ref.clone(),
            mime_type: b.get().inner.mime_type.clone(),
        });
    }
    let value = json_from_py(obj)?;
    load_value(value).map_err(|e| ve_msg(obj.py(), "ContentBlock", &e))
}

pub(crate) fn block_to_py(
    py: Python<'_>,
    block: &protocore::contracts::types::ContentBlock,
) -> PyResult<Py<PyAny>> {
    use protocore::contracts::types::ContentBlock;
    match block {
        ContentBlock::Text { text, visibility } => Ok(Py::new(
            py,
            PyTextBlock {
                inner: TextBlock::new(text.clone(), *visibility),
                given: GivenFields::unrecorded(),
            },
        )?
        .into_any()),
        ContentBlock::Thinking { text } => Ok(Py::new(
            py,
            PyThinkingBlock {
                inner: ThinkingBlock {
                    kind: ContentBlockKind::Thinking,
                    text: text.clone(),
                },
                given: GivenFields::unrecorded(),
            },
        )?
        .into_any()),
        ContentBlock::ToolUse {
            tool_call_id,
            name,
            arguments_json,
        } => Ok(Py::new(
            py,
            PyToolUseBlock {
                inner: ToolUseBlock {
                    kind: ContentBlockKind::ToolUse,
                    tool_call_id: tool_call_id.clone(),
                    name: name.clone(),
                    arguments_json: arguments_json.clone(),
                },
                given: GivenFields::unrecorded(),
            },
        )?
        .into_any()),
        ContentBlock::ToolResult {
            tool_call_id,
            content,
            is_error,
            metadata,
        } => Ok(Py::new(
            py,
            PyToolResultBlock {
                inner: ToolResultBlock {
                    kind: ContentBlockKind::ToolResult,
                    tool_call_id: tool_call_id.clone(),
                    content: content.clone(),
                    is_error: *is_error,
                    metadata: metadata.clone(),
                },
                given: GivenFields::unrecorded(),
            },
        )?
        .into_any()),
        ContentBlock::ImageRef {
            blob_ref,
            mime_type,
        } => Ok(Py::new(
            py,
            PyImageRefBlock {
                inner: ImageRefBlock {
                    kind: ContentBlockKind::ImageRef,
                    blob_ref: blob_ref.clone(),
                    mime_type: mime_type.clone(),
                },
                given: GivenFields::unrecorded(),
            },
        )?
        .into_any()),
    }
}

#[pyclass(
    frozen,
    subclass,
    name = "Message",
    module = "protocore.contracts.types"
)]
struct PyMessage {
    inner: Message,
    given: GivenFields,
    /// The metadata as the live mapping a caller holds.
    ///
    /// A caller that reaches for a turn's metadata and edits it in place is
    /// editing that turn — dropping a marker a prior run left on it, say — so
    /// the mapping has to be the one the message actually carries rather than
    /// a rendering of it that a write disappears into.
    metadata: Py<PyDict>,
}

impl Clone for PyMessage {
    fn clone(&self) -> Self {
        Python::attach(|py| Self {
            inner: self.inner.clone(),
            metadata: self.metadata.clone_ref(py),
            given: self.given.clone(),
        })
    }
}

impl PyMessage {
    /// This message with whatever its metadata now holds.
    fn message(&self, py: Python<'_>) -> PyResult<Message> {
        let mut out = self.inner.clone();
        out.metadata = match py_to_value(self.metadata.bind(py).as_any())? {
            Value::Object(map) => map.into_iter().collect(),
            _ => Default::default(),
        };
        Ok(out)
    }
}

#[pymethods]
impl PyMessage {
    #[new]
    #[pyo3(signature = (role, content_blocks=None, reasoning_content=None, created_at=None, metadata=None, **kwargs))]
    fn new(
        py: Python<'_>,
        role: Bound<'_, PyAny>,
        content_blocks: Option<Bound<'_, PyAny>>,
        reasoning_content: Option<String>,
        created_at: Option<Bound<'_, PyAny>>,
        metadata: Option<Bound<'_, PyAny>>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let given = crate::compat::given_fields(
            &[
                ("role", &role),
                ("content_blocks", &content_blocks),
                ("reasoning_content", &reasoning_content),
                ("created_at", &created_at),
                ("metadata", &metadata),
            ],
            kwargs,
        )?;

        forbid_extra(
            py,
            "Message",
            kwargs,
            &[
                "role",
                "content_blocks",
                "reasoning_content",
                "created_at",
                "metadata",
            ],
        )?;
        let role = extract_role(&role)?;
        let mut blocks = Vec::new();
        if let Some(seq) = content_blocks {
            for item in seq.try_iter()? {
                blocks.push(block_from_py(&item?)?);
            }
        }
        let metadata = match metadata {
            Some(m) => {
                crate::compat::reject_non_finite(py, "Message", "metadata", &m)?;
                load_value(json_from_py(&m)?).map_err(|e| ve_msg(py, "Message", &e))?
            }
            None => Default::default(),
        };
        // A caller may stamp the turn itself, and it hands over a real
        // datetime as often as it hands over a string.
        let created_at = match created_at {
            Some(dt) if !dt.is_none() => crate::compat::extract_datetime(py, "Message", &dt)?,
            _ => protocore::contracts::types::utc_now(),
        };
        let inner = Message {
            role,
            content_blocks: blocks,
            reasoning_content,
            created_at,
            metadata,
        };
        inner.validate().map_err(|e| ve(py, "Message", e))?;
        let held = json_to_py(py, &dump_value(&inner.metadata)?)?;
        Ok(Self {
            metadata: held.bind(py).cast::<PyDict>()?.clone().unbind(),
            inner,
            given,
        })
    }

    #[getter]
    fn role(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        intern_role(py, self.inner.role)
    }
    #[getter]
    fn content_blocks(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let mut items = Vec::new();
        for b in &self.inner.content_blocks {
            items.push(block_to_py(py, b)?);
        }
        Ok(PyList::new(py, items)?.unbind().into_any())
    }
    #[getter]
    fn reasoning_content(&self) -> Option<String> {
        self.inner.reasoning_content.clone()
    }
    #[getter]
    fn metadata(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(self.metadata.bind(py).clone().into_any().unbind())
    }
    #[getter]
    fn created_at(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        datetime_to_py(py, self.inner.created_at)
    }
    #[getter]
    fn text(&self) -> String {
        self.inner.text()
    }

    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let subject = slf.message(py)?;
        let dumped = crate::compat::model_dump_with(
            py,
            &subject,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
            |py, mode| {
                let dumped = json_to_py(py, &dump_value(&subject)?)?;
                if mode == Some("json") {
                    return Ok(dumped);
                }
                // Outside the document form the metadata is what the turn carries,
                // copied rather than rendered — so a value JSON has no way to
                // write comes back as itslf.
                let dumped = dumped.bind(py).cast::<PyDict>()?.clone();
                dumped.set_item(
                    "metadata",
                    crate::compat::copied_containers(py, slf.metadata.bind(py).as_any())?,
                )?;
                Ok(dumped.into_any().unbind())
            },
        )?;
        crate::compat::respelled_dump(py, slf, dumped)
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let py = slf.py();
        let subject = slf.message(py)?;
        let dumped = crate::compat::model_dump_json_with(
            &subject,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
            || dump_value(&subject),
        )?;
        crate::compat::respelled_document(py, slf, dumped)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.get().clone().into_pyobject(cls.py())?.unbind());
        }
        let value = json_from_py(&obj)?;
        crate::compat::reject_non_finite_in(cls.py(), "Message", "metadata", &obj)?;
        let inner = Message::model_validate(value).map_err(|e| ve(cls.py(), "Message", e))?;
        let mut holder = message_holder(cls.py(), inner)?;
        holder.given = GivenFields::from_py(&obj)?;
        Ok(Py::new(cls.py(), holder)?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        if text.contains("Infinity") || text.contains("NaN") {
            return Err(ve_msg(
                cls.py(),
                "Message",
                "metadata may not contain non-finite floats (nan/inf/-inf)",
            ));
        }
        let inner = Message::model_validate_json(text).map_err(|e| ve(cls.py(), "Message", e))?;
        let mut holder = message_holder(cls.py(), inner)?;
        holder.given =
            GivenFields::from_value(&serde_json::from_str(text).unwrap_or(serde_json::Value::Null));
        Ok(Py::new(cls.py(), holder)?)
    }
    fn __eq__(&self, py: Python<'_>, other: Bound<'_, PyAny>) -> PyResult<bool> {
        let Ok(other) = other.cast::<Self>() else {
            return Ok(false);
        };
        let mine = self.message(py)?;
        let theirs = other.get().message(py)?;
        Ok(mine.role == theirs.role
            && mine.content_blocks == theirs.content_blocks
            && mine.reasoning_content == theirs.reasoning_content
            && mine.metadata == theirs.metadata)
    }

    /// A message with named fields replaced.
    ///
    /// The metadata an update supplies becomes the message's own live mapping
    /// rather than a rendering of it, so the caller that built the mapping and
    /// the message that now carries it are looking at the same object — which
    /// is what makes tagging a turn and then reading the tag back work.
    ///
    /// The update is validated on the way in, where the reference writes it
    /// straight into the instance. A value of the wrong shape is refused here
    /// and accepted there; a value of the right shape reads back the same.
    #[pyo3(signature = (*, update=None, deep=false))]
    fn model_copy(
        &self,
        py: Python<'_>,
        update: Option<&Bound<'_, PyDict>>,
        deep: bool,
    ) -> PyResult<Py<Self>> {
        let _ = deep;
        let mut payload = dump_value(&self.message(py)?)?;
        let mut metadata: Option<Py<PyDict>> = None;
        if let Some(update) = update {
            let map = payload
                .as_object_mut()
                .ok_or_else(|| ve_msg(py, "Message", "message is not an object"))?;
            for (key, value) in update.iter() {
                let name: String = key.extract()?;
                if name == "metadata"
                    && let Ok(mapping) = value.cast::<PyDict>()
                {
                    metadata = Some(mapping.clone().unbind());
                }
                map.insert(name, json_from_py(&value)?);
            }
        }
        let inner = Message::model_validate(payload).map_err(|e| ve(py, "Message", e))?;
        let mut holder = message_holder(py, inner)?;
        holder.given = self.given.with(update)?;
        if let Some(metadata) = metadata {
            holder.metadata = metadata;
        }
        Py::new(py, holder)
    }

    /// Hand back a message carrying the same content.
    ///
    /// A shallow copy shares the metadata mapping, which is what a caller
    /// asking for one expects: an edit through either reaches the other.
    fn __copy__(&self, py: Python<'_>) -> PyResult<Py<Self>> {
        Py::new(py, self.clone())
    }

    /// Hand back a message that shares nothing with this one.
    #[pyo3(signature = (memo=None))]
    fn __deepcopy__(&self, py: Python<'_>, memo: Option<Bound<'_, PyAny>>) -> PyResult<Py<Self>> {
        let _ = memo;
        Py::new(py, message_holder(py, self.message(py)?)?)
    }
}

/// An LLM-emitted tool invocation.
///
/// `arguments` is kept as the live mapping the caller handed over rather than
/// as data: a model's arguments are whatever the wire carried, and a host may
/// hand a call arguments holding an object that is not serialisable at all. The
/// dispatcher is the place that refuses one, and it can only refuse what
/// reached it intact.
#[pyclass(
    frozen,
    subclass,
    name = "ToolCall",
    module = "protocore.contracts.types"
)]
struct PyToolCall {
    inner: ToolCall,
    given: GivenFields,
    arguments: Py<PyDict>,
}

impl Clone for PyToolCall {
    fn clone(&self) -> Self {
        Python::attach(|py| Self {
            inner: self.inner.clone(),
            arguments: self.arguments.clone_ref(py),
            given: self.given.clone(),
        })
    }
}

impl PyToolCall {
    /// The arguments as JSON, for a dump that has to be serialisable.
    fn arguments_value(&self, py: Python<'_>) -> PyResult<Value> {
        py_to_value(self.arguments.bind(py).as_any())
    }

    /// The call as it is written out, for a dump to be measured against.
    ///
    /// The arguments live as the mapping a caller holds rather than beside the
    /// rest of the fields, so a dump measured against the rest alone would read
    /// an empty mapping and call a full one a field at its default.
    fn subject(&self, py: Python<'_>) -> ToolCall {
        match self
            .dumped(py)
            .and_then(|value| load_value(value).map_err(|e| ve_msg(py, "ToolCall", &e)))
        {
            Ok(subject) => subject,
            Err(_) => self.inner.clone(),
        }
    }

    fn dumped(&self, py: Python<'_>) -> PyResult<Value> {
        let mut value = dump_value(&self.inner)?;
        if let Value::Object(map) = &mut value {
            map.insert("arguments".to_string(), self.arguments_value(py)?);
        }
        Ok(value)
    }
}

#[pymethods]
impl PyToolCall {
    #[new]
    #[pyo3(signature = (name, arguments=None, id=None, truncated_by_output_cap=None, args_partial_truncated=None, **kwargs))]
    fn new(
        py: Python<'_>,
        name: String,
        arguments: Option<Bound<'_, PyAny>>,
        id: Option<String>,
        truncated_by_output_cap: Option<bool>,
        args_partial_truncated: Option<bool>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let given = crate::compat::given_fields(
            &[
                ("name", &name),
                ("arguments", &arguments),
                ("id", &id),
                ("truncated_by_output_cap", &truncated_by_output_cap),
                ("args_partial_truncated", &args_partial_truncated),
            ],
            kwargs,
        )?;
        let truncated_by_output_cap = truncated_by_output_cap.unwrap_or(false);
        let args_partial_truncated = args_partial_truncated.unwrap_or(false);

        forbid_extra(
            py,
            "ToolCall",
            kwargs,
            &[
                "name",
                "arguments",
                "id",
                "truncated_by_output_cap",
                "args_partial_truncated",
            ],
        )?;
        let bag = PyDict::new(py);
        if let Some(a) = arguments {
            if !a.is_none() {
                let mapping = a
                    .cast::<PyDict>()
                    .map_err(|_| ve_msg(py, "ToolCall", "arguments must be a mapping"))?;
                bag.update(mapping.as_mapping())?;
            }
        }
        Ok(Self {
            inner: ToolCall {
                id: id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
                name,
                arguments: Default::default(),
                truncated_by_output_cap,
                args_partial_truncated,
            },
            arguments: bag.unbind(),
            given,
        })
    }
    #[getter]
    fn name(&self) -> String {
        self.inner.name.clone()
    }
    #[getter]
    fn arguments(&self, py: Python<'_>) -> Py<PyAny> {
        self.arguments.clone_ref(py).into_any()
    }
    #[getter]
    fn id(&self) -> String {
        self.inner.id.clone()
    }
    #[getter]
    fn truncated_by_output_cap(&self) -> bool {
        self.inner.truncated_by_output_cap
    }
    #[getter]
    fn args_partial_truncated(&self) -> bool {
        self.inner.args_partial_truncated
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let py = slf.py();
        let subject = slf.subject(py);
        let dumped = crate::compat::model_dump_json_with(
            &subject,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
            || slf.dumped(py),
        )?;
        crate::compat::respelled_document(py, slf, dumped)
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let subject = slf.subject(py);
        let dumped = crate::compat::model_dump_with(
            py,
            &subject,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
            |py, mode| {
                let _ = mode;
                json_to_py(py, &slf.dumped(py)?)
            },
        )?;
        crate::compat::respelled_dump(py, slf, dumped)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        let py = cls.py();
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.get().clone().into_pyobject(py)?.unbind());
        }
        if let Ok(fields) = obj.cast::<PyDict>() {
            let bag = PyDict::new(py);
            if let Some(raw) = fields.get_item("arguments")? {
                if !raw.is_none() {
                    bag.update(
                        raw.cast::<PyDict>()
                            .map_err(|_| ve_msg(py, "ToolCall", "arguments must be a mapping"))?
                            .as_mapping(),
                    )?;
                }
            }
            // The arguments are taken as they are, so they never have to
            // survive being read as data; only the scalars are validated.
            let scalars = PyDict::new(py);
            for (key, value) in fields.iter() {
                if key.extract::<String>().ok().as_deref() == Some("arguments") {
                    continue;
                }
                scalars.set_item(key, value)?;
            }
            let inner: ToolCall = load_value(json_from_py(scalars.as_any())?)
                .map_err(|e| ve_msg(py, "ToolCall", &e))?;
            return Py::new(
                py,
                Self {
                    inner,
                    arguments: bag.unbind(),
                    given: GivenFields::from_py(&obj)?,
                },
            );
        }
        let inner: ToolCall =
            load_value(json_from_py(&obj)?).map_err(|e| ve_msg(py, "ToolCall", &e))?;
        Self::from_inner(py, inner)
    }
    /// A call with named fields replaced.
    ///
    /// The arguments an update supplies become the call's own live mapping
    /// rather than a rendering of it, so the caller that built the mapping and
    /// the call that now carries it are looking at the same object — which is
    /// what a caller reaching back into the arguments is relying on.
    #[pyo3(signature = (*, update=None, deep=false))]
    fn model_copy(
        &self,
        py: Python<'_>,
        update: Option<&Bound<'_, PyDict>>,
        deep: bool,
    ) -> PyResult<Py<Self>> {
        let _ = deep;
        let mut payload = self.dumped(py)?;
        let mut supplied: Option<Py<PyDict>> = None;
        if let Some(update) = update {
            let map = payload
                .as_object_mut()
                .ok_or_else(|| ve_msg(py, "ToolCall", "model is not an object"))?;
            for (key, value) in update.iter() {
                let name: String = key.extract()?;
                if name == "arguments"
                    && let Ok(mapping) = value.cast::<PyDict>()
                {
                    supplied = Some(mapping.clone().unbind());
                }
                map.insert(name, json_from_py(&value)?);
            }
        }
        let mut inner: ToolCall = load_value(payload).map_err(|e| ve_msg(py, "ToolCall", &e))?;
        let arguments = match supplied {
            Some(mapping) => mapping,
            None => {
                let rendered = json_to_py(py, &dump_value(&inner.arguments)?)?;
                rendered.bind(py).cast::<PyDict>()?.clone().unbind()
            }
        };
        inner.arguments = Default::default();
        Py::new(
            py,
            Self {
                inner,
                arguments,
                given: self.given.with(update)?,
            },
        )
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let py = cls.py();
        let document = crate::compat::json_text_to_py(py, "ToolCall", text)?;
        Self::model_validate(cls, document.into_bound(py))
    }
    fn __eq__(&self, py: Python<'_>, other: Bound<'_, PyAny>) -> PyResult<bool> {
        let Ok(other) = other.cast::<Self>() else {
            return Ok(false);
        };
        if self.inner != other.get().inner {
            return Ok(false);
        }
        self.arguments.bind(py).eq(other.get().arguments.bind(py))
    }
}

impl PyToolCall {
    /// Rebuild from data, moving the arguments back into a live mapping.
    fn from_inner(py: Python<'_>, inner: ToolCall) -> PyResult<Py<Self>> {
        let arguments = json_to_py(py, &dump_value(&inner.arguments)?)?;
        let arguments = arguments.bind(py).cast::<PyDict>()?.clone().unbind();
        let mut inner = inner;
        inner.arguments = Default::default();
        Py::new(
            py,
            Self {
                inner,
                arguments,
                given: GivenFields::unrecorded(),
            },
        )
    }
}

/// Read the typed evidence a tool attached to its result.
///
/// The records are a trusted runtime side channel: only the immutable
/// ``EvidenceRecord`` model is accepted, so a raw mapping, a string or an
/// arbitrary object is refused at the tool boundary. The class is resolved at
/// call time, which keeps the conversation types free of an import-time
/// dependency on the verification contracts that build on them.
fn extract_evidence_records(
    py: Python<'_>,
    value: &Bound<'_, PyAny>,
) -> PyResult<(Vec<Py<PyAny>>, Vec<Value>)> {
    if value.is_none() {
        return Ok((Vec::new(), Vec::new()));
    }
    let record_cls = py
        .import("protocore.contracts.verification")?
        .getattr("EvidenceRecord")?;
    let mut records = Vec::new();
    let mut dumped = Vec::new();
    for item in value.try_iter()? {
        let item = item?;
        if !item.is_instance(&record_cls)? {
            return Err(ve_msg(
                py,
                "ToolResult",
                "ToolResult evidence_records must contain EvidenceRecord values",
            ));
        }
        dumped.push(py_to_value(&item)?);
        records.push(item.unbind());
    }
    Ok((records, dumped))
}

#[pyclass(
    frozen,
    subclass,
    name = "ToolResult",
    module = "protocore.contracts.types"
)]
struct PyToolResult {
    inner: ToolResult,
    given: GivenFields,
    /// The records exactly as the tool handed them over, so a reader gets the
    /// typed model back rather than the JSON the result serialises to.
    records: Vec<Py<PyAny>>,
}

impl Clone for PyToolResult {
    fn clone(&self) -> Self {
        Python::attach(|py| Self {
            inner: self.inner.clone(),
            records: self.records.iter().map(|r| r.clone_ref(py)).collect(),
            given: self.given.clone(),
        })
    }
}

impl PyToolResult {
    fn build(
        py: Python<'_>,
        tool_call_id: String,
        content: String,
        is_error: bool,
        metadata: Option<Bound<'_, PyAny>>,
        evidence_records: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let metadata = match metadata {
            Some(m) if !m.is_none() => {
                load_value(json_from_py(&m)?).map_err(|e| ve_msg(py, "ToolResult", &e))?
            }
            _ => Default::default(),
        };
        let (records, dumped) = match evidence_records {
            Some(e) => extract_evidence_records(py, &e)?,
            None => (Vec::new(), Vec::new()),
        };
        if is_error && !records.is_empty() {
            return Err(ve_msg(
                py,
                "ToolResult",
                "an error ToolResult must not contain evidence records",
            ));
        }
        Ok(Self {
            inner: ToolResult {
                tool_call_id,
                content,
                is_error,
                metadata,
                evidence_records: dumped,
            },
            records,
            given: GivenFields::unrecorded(),
        })
    }

    /// Rebuild from a decoded result. JSON carries no typed record, so a blob
    /// that claims evidence is refused rather than silently downgraded.
    fn from_inner(py: Python<'_>, inner: ToolResult) -> PyResult<Self> {
        if !inner.evidence_records.is_empty() {
            return Err(ve_msg(
                py,
                "ToolResult",
                "ToolResult evidence_records must contain EvidenceRecord values",
            ));
        }
        Ok(Self {
            inner,
            records: Vec::new(),
            given: GivenFields::unrecorded(),
        })
    }
}

#[pymethods]
impl PyToolResult {
    #[new]
    #[pyo3(signature = (tool_call_id, content, is_error=None, metadata=None, evidence_records=None, **kwargs))]
    fn new(
        py: Python<'_>,
        tool_call_id: String,
        content: String,
        is_error: Option<bool>,
        metadata: Option<Bound<'_, PyAny>>,
        evidence_records: Option<Bound<'_, PyAny>>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let given = crate::compat::given_fields(
            &[
                ("tool_call_id", &tool_call_id),
                ("content", &content),
                ("is_error", &is_error),
                ("metadata", &metadata),
                ("evidence_records", &evidence_records),
            ],
            kwargs,
        )?;
        let is_error = is_error.unwrap_or(false);
        forbid_extra(
            py,
            "ToolResult",
            kwargs,
            &[
                "tool_call_id",
                "content",
                "is_error",
                "metadata",
                "evidence_records",
            ],
        )?;
        let mut built = Self::build(
            py,
            tool_call_id,
            content,
            is_error,
            metadata,
            evidence_records,
        )?;
        built.given = given;
        Ok(built)
    }
    #[getter]
    fn tool_call_id(&self) -> String {
        self.inner.tool_call_id.clone()
    }
    #[getter]
    fn content(&self) -> String {
        self.inner.content.clone()
    }
    #[getter]
    fn is_error(&self) -> bool {
        self.inner.is_error
    }
    #[getter]
    fn metadata(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        json_to_py(py, &dump_value(&self.inner.metadata)?)
    }
    #[getter]
    fn evidence_records(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let items: Vec<Py<PyAny>> = self.records.iter().map(|r| r.clone_ref(py)).collect();
        Ok(PyTuple::new(py, items)?.unbind().into_any())
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump(
            py,
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_dump(py, slf, dumped)
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let py = slf.py();
        let dumped = crate::compat::model_dump_json(
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_document(py, slf, dumped)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        let py = cls.py();
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        if let Ok(fields) = obj.cast::<PyDict>() {
            forbid_extra(
                py,
                "ToolResult",
                Some(fields),
                &[
                    "tool_call_id",
                    "content",
                    "is_error",
                    "metadata",
                    "evidence_records",
                ],
            )?;
            let tool_call_id: String =
                require_field(py, "ToolResult", fields, "tool_call_id")?.extract()?;
            let content: String = require_field(py, "ToolResult", fields, "content")?.extract()?;
            let is_error = match fields.get_item("is_error")? {
                Some(v) if !v.is_none() => v.extract()?,
                _ => false,
            };
            let built = Self::build(
                py,
                tool_call_id,
                content,
                is_error,
                fields.get_item("metadata")?,
                fields.get_item("evidence_records")?,
            )?;
            let mut built = built;
            built.given = GivenFields::from_py(fields.as_any())?;
            return Ok(Py::new(py, built)?);
        }
        let inner: ToolResult =
            load_value(json_from_py(&obj)?).map_err(|e| ve_msg(py, "ToolResult", &e))?;
        let mut built = Self::from_inner(py, inner)?;
        built.given = GivenFields::from_py(&obj)?;
        Ok(Py::new(py, built)?)
    }
    /// A result with named fields replaced.
    ///
    /// Evidence goes through the same reader the constructor uses, so what a
    /// caller reads back is the typed record it attached rather than a
    /// rendering of it.
    #[pyo3(signature = (*, update=None, deep=false))]
    fn model_copy(
        &self,
        py: Python<'_>,
        update: Option<&Bound<'_, PyDict>>,
        deep: bool,
    ) -> PyResult<Py<Self>> {
        let _ = deep;
        let mut payload = dump_value(&self.inner)?;
        let mut records: Vec<Py<PyAny>> = self.records.iter().map(|r| r.clone_ref(py)).collect();
        if let Some(update) = update {
            let map = payload
                .as_object_mut()
                .ok_or_else(|| ve_msg(py, "ToolResult", "model is not an object"))?;
            for (key, value) in update.iter() {
                let name: String = key.extract()?;
                if name == "evidence_records" {
                    let (held, dumped) = extract_evidence_records(py, &value)?;
                    records = held;
                    map.insert(name, Value::Array(dumped));
                    continue;
                }
                map.insert(name, json_from_py(&value)?);
            }
        }
        let inner: ToolResult = load_value(payload).map_err(|e| ve_msg(py, "ToolResult", &e))?;
        Py::new(
            py,
            Self {
                inner,
                records,
                given: self.given.with(update)?,
            },
        )
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: ToolResult = load_json(text).map_err(|e| ve_msg(cls.py(), "ToolResult", &e))?;
        let mut built = Self::from_inner(cls.py(), inner)?;
        built.given =
            GivenFields::from_value(&serde_json::from_str(text).unwrap_or(serde_json::Value::Null));
        Ok(Py::new(cls.py(), built)?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false))
    }
}

#[pyclass(frozen, subclass, name = "Event", module = "protocore.contracts.types")]
#[derive(Clone)]
struct PyEvent {
    inner: Event,
    given: GivenFields,
}

#[pymethods]
impl PyEvent {
    /// Two events are equal when their content is, the way the reference
    /// compares a record rather than an address — which is what lets a caller
    /// recognise the event it already handled.
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        let Ok(own) = other.cast::<Self>() else {
            return Ok(false);
        };
        Ok(dump_value(&self.inner)? == dump_value(&own.get().inner)?)
    }

    #[new]
    #[pyo3(signature = (run_id, name, payload=None, id=None, created_at=None, **kwargs))]
    fn new(
        py: Python<'_>,
        run_id: String,
        name: String,
        payload: Option<Bound<'_, PyAny>>,
        id: Option<String>,
        created_at: Option<Bound<'_, PyAny>>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let given = crate::compat::given_fields(
            &[
                ("run_id", &run_id),
                ("name", &name),
                ("payload", &payload),
                ("id", &id),
                ("created_at", &created_at),
            ],
            kwargs,
        )?;

        forbid_extra(
            py,
            "Event",
            kwargs,
            &["run_id", "name", "payload", "id", "created_at"],
        )?;
        let payload = match payload {
            Some(p) => {
                crate::compat::reject_non_finite(py, "Event", "payload", &p)?;
                load_value(json_from_py(&p)?).map_err(|e| ve_msg(py, "Event", &e))?
            }
            None => Default::default(),
        };
        let inner = Event {
            id: id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
            run_id,
            name,
            payload,
            created_at: created_at
                .and_then(|d| load_value(json_from_py(&d).ok()?).ok())
                .unwrap_or_else(protocore::contracts::types::utc_now),
        };
        Message {
            role: MessageRole::Assistant,
            content_blocks: vec![],
            reasoning_content: None,
            created_at: inner.created_at,
            metadata: inner.payload.clone(),
        }
        .validate()
        .map_err(|e| ve(py, "Event", e))?;
        Ok(Self { inner, given })
    }
    #[getter]
    fn id(&self) -> String {
        self.inner.id.clone()
    }
    #[getter]
    fn run_id(&self) -> String {
        self.inner.run_id.clone()
    }
    #[getter]
    fn name(&self) -> String {
        self.inner.name.clone()
    }
    #[getter]
    fn payload(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        json_to_py(py, &dump_value(&self.inner.payload)?)
    }
    #[getter]
    fn created_at(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        datetime_to_py(py, self.inner.created_at)
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump(
            py,
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_dump(py, slf, dumped)
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let py = slf.py();
        let dumped = crate::compat::model_dump_json(
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_document(py, slf, dumped)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        crate::compat::reject_non_finite_in(cls.py(), "Event", "payload", &obj)?;
        let inner: Event =
            load_value(json_from_py(&obj)?).map_err(|e| ve_msg(cls.py(), "Event", &e))?;
        Ok(Py::new(
            cls.py(),
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: Event = load_json(text).map_err(|e| ve_msg(cls.py(), "Event", &e))?;
        let given =
            GivenFields::from_value(&serde_json::from_str(text).unwrap_or(serde_json::Value::Null));
        Ok(Py::new(cls.py(), Self { inner, given })?)
    }
}

fn intern_envelope_kind(py: Python<'_>, kind: EnvelopeKind) -> PyResult<Py<PyAny>> {
    facade_enum_member(py, "EnvelopeKind", kind.as_str())
}

fn extract_envelope_kind(py: Python<'_>, value: &Bound<'_, PyAny>) -> PyResult<EnvelopeKind> {
    let name: String = value.extract()?;
    EnvelopeKind::parse(&name).map_err(|e| ve(py, "AgentEnvelope", e))
}

#[pyclass(
    frozen,
    subclass,
    name = "AgentEnvelope",
    module = "protocore.contracts.types"
)]
#[derive(Clone)]
pub(crate) struct PyAgentEnvelope {
    pub(crate) inner: AgentEnvelope,
    given: GivenFields,
}

/// Read an envelope back out of whatever a caller passed: the native class
/// itself, or anything that dumps to the same field names.
pub(crate) fn agent_envelope_from_py(obj: &Bound<'_, PyAny>) -> PyResult<AgentEnvelope> {
    if let Ok(own) = obj.cast::<PyAgentEnvelope>() {
        return Ok(own.get().inner.clone());
    }
    let value = if obj.hasattr("model_dump")? {
        py_to_value(&crate::compat::read_document(obj)?)?
    } else {
        py_to_value(obj)?
    };
    let inner: AgentEnvelope =
        load_value(value).map_err(|e| ve_msg(obj.py(), "AgentEnvelope", &e))?;
    inner
        .validate()
        .map_err(|e| ve(obj.py(), "AgentEnvelope", e))?;
    Ok(inner)
}

/// Hand an envelope back to Python as the native class.
pub(crate) fn agent_envelope_to_py(py: Python<'_>, inner: AgentEnvelope) -> PyResult<Py<PyAny>> {
    Ok(Py::new(
        py,
        PyAgentEnvelope {
            inner,
            given: GivenFields::unrecorded(),
        },
    )?
    .into_any())
}

const ENVELOPE_FIELDS: &[&str] = &["id", "kind", "payload", "created_at", "metadata"];

impl PyAgentEnvelope {
    fn from_fields(py: Python<'_>, fields: &Bound<'_, PyDict>) -> PyResult<Self> {
        let kind = extract_envelope_kind(py, &require_field(py, "AgentEnvelope", fields, "kind")?)?;
        let payload: String = require_field(py, "AgentEnvelope", fields, "payload")?.extract()?;
        let id = match fields.get_item("id")? {
            Some(v) if !v.is_none() => v.extract()?,
            _ => uuid::Uuid::new_v4().to_string(),
        };
        let created_at = match fields.get_item("created_at")? {
            Some(v) if !v.is_none() => extract_datetime(&v)?,
            _ => protocore::contracts::types::utc_now(),
        };
        let metadata = match fields.get_item("metadata")? {
            Some(v) if !v.is_none() => {
                load_value(json_from_py(&v)?).map_err(|e| ve_msg(py, "AgentEnvelope", &e))?
            }
            _ => Default::default(),
        };
        let inner = AgentEnvelope {
            id,
            kind,
            payload,
            created_at,
            metadata,
        };
        inner.validate().map_err(|e| ve(py, "AgentEnvelope", e))?;
        Ok(Self {
            inner,
            given: GivenFields::unrecorded(),
        })
    }
}

#[pymethods]
impl PyAgentEnvelope {
    #[new]
    #[pyo3(signature = (*args, **kwargs))]
    fn new(
        py: Python<'_>,
        args: &Bound<'_, PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let fields = merge_args_kwargs(py, "AgentEnvelope", ENVELOPE_FIELDS, args, kwargs)?;
        let mut built = Self::from_fields(py, &fields)?;
        built.given = GivenFields::from_py(fields.as_any())?;
        Ok(built)
    }

    #[getter]
    fn id(&self) -> String {
        self.inner.id.clone()
    }
    #[getter]
    fn kind(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        intern_envelope_kind(py, self.inner.kind)
    }
    #[getter]
    fn payload(&self) -> String {
        self.inner.payload.clone()
    }
    #[getter]
    fn created_at(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        datetime_to_py(py, self.inner.created_at)
    }
    #[getter]
    fn metadata(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        json_to_py(py, &dump_value(&self.inner.metadata)?)
    }

    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump(
            py,
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_dump(py, slf, dumped)
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let py = slf.py();
        let dumped = crate::compat::model_dump_json(
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_document(py, slf, dumped)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        let py = cls.py();
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        if let Ok(fields) = obj.cast::<PyDict>() {
            forbid_extra(py, "AgentEnvelope", Some(fields), ENVELOPE_FIELDS)?;
            let mut built = Self::from_fields(py, fields)?;
            built.given = GivenFields::from_py(fields.as_any())?;
            return Ok(Py::new(py, built)?);
        }
        let inner: AgentEnvelope =
            load_value(json_from_py(&obj)?).map_err(|e| ve_msg(py, "AgentEnvelope", &e))?;
        inner.validate().map_err(|e| ve(py, "AgentEnvelope", e))?;
        Ok(Py::new(
            py,
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let py = cls.py();
        let inner: AgentEnvelope = load_json(text).map_err(|e| ve_msg(py, "AgentEnvelope", &e))?;
        inner.validate().map_err(|e| ve(py, "AgentEnvelope", e))?;
        let given =
            GivenFields::from_value(&serde_json::from_str(text).unwrap_or(serde_json::Value::Null));
        Ok(Py::new(py, Self { inner, given })?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false))
    }
}

#[pyclass(
    frozen,
    subclass,
    name = "ToolDefinition",
    module = "protocore.contracts.types"
)]
#[derive(Clone)]
pub(crate) struct PyToolDefinition {
    inner: protocore::contracts::types::ToolDefinition,
    given: GivenFields,
}

#[pymethods]
impl PyToolDefinition {
    #[new]
    #[pyo3(signature = (name, description, parameters, preconditions=None, path_fields=None, **kwargs))]
    fn new(
        py: Python<'_>,
        name: String,
        description: String,
        parameters: Bound<'_, PyAny>,
        preconditions: Option<Vec<String>>,
        path_fields: Option<Vec<String>>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let given = crate::compat::given_fields(
            &[
                ("name", &name),
                ("description", &description),
                ("parameters", &parameters),
                ("preconditions", &preconditions),
                ("path_fields", &path_fields),
            ],
            kwargs,
        )?;

        forbid_extra(
            py,
            "ToolDefinition",
            kwargs,
            &[
                "name",
                "description",
                "parameters",
                "preconditions",
                "path_fields",
            ],
        )?;
        let parameters = if let Ok(own) = parameters.cast::<PyToolParameterSchema>() {
            own.get().inner.clone()
        } else {
            load_value(json_from_py(&parameters)?).map_err(|e| ve_msg(py, "ToolDefinition", &e))?
        };
        Ok(Self {
            inner: protocore::contracts::types::ToolDefinition {
                name,
                description,
                parameters,
                preconditions,
                path_fields,
            },
            given,
        })
    }
    #[getter]
    fn name(&self) -> String {
        self.inner.name.clone()
    }
    #[getter]
    fn description(&self) -> String {
        self.inner.description.clone()
    }
    #[getter]
    fn parameters(&self, py: Python<'_>) -> PyResult<Py<PyToolParameterSchema>> {
        Py::new(
            py,
            PyToolParameterSchema {
                inner: self.inner.parameters.clone(),
                given: GivenFields::unrecorded(),
            },
        )
    }
    #[getter]
    fn preconditions(&self) -> Option<Vec<String>> {
        self.inner.preconditions.clone()
    }
    #[getter]
    fn path_fields(&self) -> Option<Vec<String>> {
        self.inner.path_fields.clone()
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump(
            py,
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_dump(py, slf, dumped)
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let py = slf.py();
        let dumped = crate::compat::model_dump_json(
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_document(py, slf, dumped)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        let py = cls.py();
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: protocore::contracts::types::ToolDefinition =
            load_value(py_to_value(&obj)?).map_err(|e| ve_msg(py, "ToolDefinition", &e))?;
        Ok(Py::new(
            py,
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: protocore::contracts::types::ToolDefinition =
            load_json(text).map_err(|e| ve_msg(cls.py(), "ToolDefinition", &e))?;
        let given =
            GivenFields::from_value(&serde_json::from_str(text).unwrap_or(serde_json::Value::Null));
        Ok(Py::new(cls.py(), Self { inner, given })?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false))
    }
}

#[pyclass(
    frozen,
    subclass,
    name = "ToolParameterSchema",
    module = "protocore.contracts.types"
)]
#[derive(Clone)]
struct PyToolParameterSchema {
    inner: protocore::contracts::types::ToolParameterSchema,
    given: GivenFields,
}

#[pymethods]
impl PyToolParameterSchema {
    #[new]
    #[pyo3(signature = (properties=None, required=None, r#type=None, additional_properties=None, chunkable_content_mutation=None, **kwargs))]
    fn new(
        py: Python<'_>,
        properties: Option<Bound<'_, PyAny>>,
        required: Option<Vec<String>>,
        r#type: Option<String>,
        additional_properties: Option<bool>,
        chunkable_content_mutation: Option<bool>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let given = crate::compat::given_fields(
            &[
                ("properties", &properties),
                ("required", &required),
                ("type", &r#type),
                ("additional_properties", &additional_properties),
                ("chunkable_content_mutation", &chunkable_content_mutation),
            ],
            kwargs,
        )?;

        forbid_extra(
            py,
            "ToolParameterSchema",
            kwargs,
            &[
                "properties",
                "required",
                "type",
                "additional_properties",
                "chunkable_content_mutation",
            ],
        )?;
        let properties = match properties {
            Some(p) => {
                load_value(json_from_py(&p)?).map_err(|e| ve_msg(py, "ToolParameterSchema", &e))?
            }
            None => Default::default(),
        };
        Ok(Self {
            inner: protocore::contracts::types::ToolParameterSchema {
                r#type: r#type.unwrap_or_else(|| "object".into()),
                properties,
                required: required.unwrap_or_default(),
                additional_properties,
                chunkable_content_mutation,
            },
            given,
        })
    }
    #[getter]
    #[pyo3(name = "type")]
    fn schema_type(&self) -> String {
        self.inner.r#type.clone()
    }
    #[getter]
    fn properties(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        json_to_py(py, &dump_value(&self.inner.properties)?)
    }
    #[getter]
    fn required(&self) -> Vec<String> {
        self.inner.required.clone()
    }
    #[getter]
    fn additional_properties(&self) -> Option<bool> {
        self.inner.additional_properties
    }
    #[getter]
    fn chunkable_content_mutation(&self) -> Option<bool> {
        self.inner.chunkable_content_mutation
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump(
            py,
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_dump(py, slf, dumped)
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let py = slf.py();
        let dumped = crate::compat::model_dump_json(
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_document(py, slf, dumped)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        let py = cls.py();
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: protocore::contracts::types::ToolParameterSchema =
            load_value(py_to_value(&obj)?).map_err(|e| ve_msg(py, "ToolParameterSchema", &e))?;
        Ok(Py::new(
            py,
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: protocore::contracts::types::ToolParameterSchema =
            load_json(text).map_err(|e| ve_msg(cls.py(), "ToolParameterSchema", &e))?;
        let given =
            GivenFields::from_value(&serde_json::from_str(text).unwrap_or(serde_json::Value::Null));
        Ok(Py::new(cls.py(), Self { inner, given })?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false))
    }
}

#[pyclass(frozen, subclass, name = "Run", module = "protocore.contracts.types")]
#[derive(Clone)]
struct PyRun {
    inner: Run,
    given: GivenFields,
}

#[pymethods]
impl PyRun {
    #[new]
    #[pyo3(signature = (id, tenant_id, session_id, status=None, created_at=None, updated_at=None, detail_blob_ref=None, **kwargs))]
    fn new(
        py: Python<'_>,
        id: String,
        tenant_id: String,
        session_id: String,
        status: Option<Bound<'_, PyAny>>,
        created_at: Option<Bound<'_, PyAny>>,
        updated_at: Option<Bound<'_, PyAny>>,
        detail_blob_ref: Option<String>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let given = crate::compat::given_fields(
            &[
                ("id", &id),
                ("tenant_id", &tenant_id),
                ("session_id", &session_id),
                ("status", &status),
                ("created_at", &created_at),
                ("updated_at", &updated_at),
                ("detail_blob_ref", &detail_blob_ref),
            ],
            kwargs,
        )?;

        forbid_extra(
            py,
            "Run",
            kwargs,
            &[
                "id",
                "tenant_id",
                "session_id",
                "status",
                "created_at",
                "updated_at",
                "detail_blob_ref",
            ],
        )?;
        let status = match status {
            Some(v) => extract_run_status(&v)?,
            None => RunStatus::Queued,
        };
        Ok(Self {
            inner: Run {
                id,
                tenant_id,
                session_id,
                status,
                created_at: match created_at {
                    Some(dt) => extract_datetime(&dt)?,
                    None => protocore::contracts::types::utc_now(),
                },
                updated_at: match updated_at {
                    Some(dt) => extract_datetime(&dt)?,
                    None => protocore::contracts::types::utc_now(),
                },
                detail_blob_ref,
            },
            given,
        })
    }
    #[getter]
    fn id(&self) -> String {
        self.inner.id.clone()
    }
    #[getter]
    fn tenant_id(&self) -> String {
        self.inner.tenant_id.clone()
    }
    #[getter]
    fn session_id(&self) -> String {
        self.inner.session_id.clone()
    }
    #[getter]
    fn status(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        intern_run_status(py, self.inner.status)
    }
    #[getter]
    fn created_at(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        datetime_to_py(py, self.inner.created_at)
    }
    #[getter]
    fn updated_at(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        datetime_to_py(py, self.inner.updated_at)
    }
    #[getter]
    fn detail_blob_ref(&self) -> Option<String> {
        self.inner.detail_blob_ref.clone()
    }
    #[pyo3(signature = (*, update=None, deep=false))]
    fn model_copy(
        &self,
        py: Python<'_>,
        update: Option<&Bound<'_, PyDict>>,
        deep: bool,
    ) -> PyResult<Py<Self>> {
        let _ = deep;
        let mut inner = self.inner.clone();
        if let Some(upd) = update {
            if let Ok(Some(v)) = upd.get_item("id") {
                inner.id = v.extract()?;
            }
            if let Ok(Some(v)) = upd.get_item("tenant_id") {
                inner.tenant_id = v.extract()?;
            }
            if let Ok(Some(v)) = upd.get_item("session_id") {
                inner.session_id = v.extract()?;
            }
            if let Ok(Some(v)) = upd.get_item("status") {
                inner.status = extract_run_status(&v)?;
            }
            if let Ok(Some(v)) = upd.get_item("created_at") {
                inner.created_at = extract_datetime(&v)?;
            }
            if let Ok(Some(v)) = upd.get_item("updated_at") {
                inner.updated_at = extract_datetime(&v)?;
            }
            if let Ok(Some(v)) = upd.get_item("detail_blob_ref") {
                inner.detail_blob_ref = if v.is_none() {
                    None
                } else {
                    Some(v.extract()?)
                };
            }
        }
        Py::new(
            py,
            Self {
                inner,
                given: self.given.with(update)?,
            },
        )
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump(
            py,
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_dump(py, slf, dumped)
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let py = slf.py();
        let dumped = crate::compat::model_dump_json(
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_document(py, slf, dumped)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: Run =
            load_value(json_from_py(&obj)?).map_err(|e| ve_msg(cls.py(), "Run", &e))?;
        Ok(Py::new(
            cls.py(),
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: Run = load_json(text).map_err(|e| ve_msg(cls.py(), "Run", &e))?;
        let given =
            GivenFields::from_value(&serde_json::from_str(text).unwrap_or(serde_json::Value::Null));
        Ok(Py::new(cls.py(), Self { inner, given })?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false))
    }
}

#[pyclass(subclass, name = "RunState", module = "protocore.contracts.types")]
#[derive(Clone)]
struct PyRunState {
    inner: RunState,
    given: GivenFields,
}

#[pymethods]
impl PyRunState {
    #[new]
    #[pyo3(signature = (run_id, tenant_id, status, current_turn=None, total_tokens_in=None, total_tokens_out=None, last_event_id=None, started_at=None, **kwargs))]
    fn new(
        py: Python<'_>,
        run_id: String,
        tenant_id: String,
        status: Bound<'_, PyAny>,
        current_turn: Option<i64>,
        total_tokens_in: Option<i64>,
        total_tokens_out: Option<i64>,
        last_event_id: Option<String>,
        started_at: Option<Bound<'_, PyAny>>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let given = crate::compat::given_fields(
            &[
                ("run_id", &run_id),
                ("tenant_id", &tenant_id),
                ("status", &status),
                ("current_turn", &current_turn),
                ("total_tokens_in", &total_tokens_in),
                ("total_tokens_out", &total_tokens_out),
                ("last_event_id", &last_event_id),
                ("started_at", &started_at),
            ],
            kwargs,
        )?;
        let current_turn = current_turn.unwrap_or(0);
        let total_tokens_in = total_tokens_in.unwrap_or(0);
        let total_tokens_out = total_tokens_out.unwrap_or(0);

        forbid_extra(
            py,
            "RunState",
            kwargs,
            &[
                "run_id",
                "tenant_id",
                "status",
                "current_turn",
                "total_tokens_in",
                "total_tokens_out",
                "last_event_id",
                "started_at",
            ],
        )?;
        Ok(Self {
            inner: RunState {
                run_id,
                tenant_id,
                status: extract_run_status(&status)?,
                current_turn,
                total_tokens_in,
                total_tokens_out,
                last_event_id,
                started_at: match started_at {
                    Some(dt) => extract_datetime(&dt)?,
                    None => protocore::contracts::types::utc_now(),
                },
            },
            given,
        })
    }
    #[getter]
    fn run_id(&self) -> String {
        self.inner.run_id.clone()
    }
    #[setter]
    fn set_run_id(&mut self, value: String) {
        self.inner.run_id = value;
    }
    #[getter]
    fn tenant_id(&self) -> String {
        self.inner.tenant_id.clone()
    }
    #[setter]
    fn set_tenant_id(&mut self, value: String) {
        self.inner.tenant_id = value;
    }
    #[getter]
    fn status(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        intern_run_status(py, self.inner.status)
    }
    #[setter]
    fn set_status(&mut self, value: Bound<'_, PyAny>) -> PyResult<()> {
        self.inner.status = extract_run_status(&value)?;
        Ok(())
    }
    #[getter]
    fn current_turn(&self) -> i64 {
        self.inner.current_turn
    }
    #[setter]
    fn set_current_turn(&mut self, value: i64) {
        self.inner.current_turn = value;
    }
    #[getter]
    fn total_tokens_in(&self) -> i64 {
        self.inner.total_tokens_in
    }
    #[setter]
    fn set_total_tokens_in(&mut self, value: i64) {
        self.inner.total_tokens_in = value;
    }
    #[getter]
    fn total_tokens_out(&self) -> i64 {
        self.inner.total_tokens_out
    }
    #[setter]
    fn set_total_tokens_out(&mut self, value: i64) {
        self.inner.total_tokens_out = value;
    }
    #[getter]
    fn last_event_id(&self) -> Option<String> {
        self.inner.last_event_id.clone()
    }
    #[setter]
    fn set_last_event_id(&mut self, value: Option<String>) {
        self.inner.last_event_id = value;
    }
    #[getter]
    fn started_at(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        datetime_to_py(py, self.inner.started_at)
    }
    #[setter]
    fn set_started_at(&mut self, value: Bound<'_, PyAny>) -> PyResult<()> {
        self.inner.started_at = extract_datetime(&value)?;
        Ok(())
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump(
            py,
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_dump(py, slf, dumped)
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let py = slf.py();
        let dumped = crate::compat::model_dump_json(
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_document(py, slf, dumped)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: RunState =
            load_value(json_from_py(&obj)?).map_err(|e| ve_msg(cls.py(), "RunState", &e))?;
        Ok(Py::new(
            cls.py(),
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: RunState = load_json(text).map_err(|e| ve_msg(cls.py(), "RunState", &e))?;
        let given =
            GivenFields::from_value(&serde_json::from_str(text).unwrap_or(serde_json::Value::Null));
        Ok(Py::new(cls.py(), Self { inner, given })?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.borrow().inner)
            .unwrap_or(false))
    }
}

#[pyclass(
    frozen,
    subclass,
    name = "Session",
    module = "protocore.contracts.types"
)]
#[derive(Clone)]
struct PySession {
    inner: Session,
    given: GivenFields,
}

#[pymethods]
impl PySession {
    #[new]
    #[pyo3(signature = (id, tenant_id, title=None, created_at=None, last_message_at=None, metadata=None, **kwargs))]
    fn new(
        py: Python<'_>,
        id: String,
        tenant_id: String,
        title: Option<String>,
        created_at: Option<Bound<'_, PyAny>>,
        last_message_at: Option<Bound<'_, PyAny>>,
        metadata: Option<Bound<'_, PyAny>>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let given = crate::compat::given_fields(
            &[
                ("id", &id),
                ("tenant_id", &tenant_id),
                ("title", &title),
                ("created_at", &created_at),
                ("last_message_at", &last_message_at),
                ("metadata", &metadata),
            ],
            kwargs,
        )?;

        forbid_extra(
            py,
            "Session",
            kwargs,
            &[
                "id",
                "tenant_id",
                "title",
                "created_at",
                "last_message_at",
                "metadata",
            ],
        )?;
        Ok(Self {
            inner: Session {
                id,
                tenant_id,
                title: title.unwrap_or_default(),
                created_at: match created_at {
                    Some(dt) => extract_datetime(&dt)?,
                    None => protocore::contracts::types::utc_now(),
                },
                last_message_at: match last_message_at {
                    Some(dt) => extract_datetime(&dt)?,
                    None => protocore::contracts::types::utc_now(),
                },
                metadata: match metadata {
                    Some(m) => extract_metadata(&m)?,
                    None => IndexMap::new(),
                },
            },
            given,
        })
    }
    #[getter]
    fn id(&self) -> String {
        self.inner.id.clone()
    }
    #[getter]
    fn tenant_id(&self) -> String {
        self.inner.tenant_id.clone()
    }
    #[getter]
    fn title(&self) -> String {
        self.inner.title.clone()
    }
    #[getter]
    fn created_at(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        datetime_to_py(py, self.inner.created_at)
    }
    #[getter]
    fn last_message_at(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        datetime_to_py(py, self.inner.last_message_at)
    }
    #[getter]
    fn metadata(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        json_to_py(py, &dump_value(&self.inner.metadata)?)
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump(
            py,
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_dump(py, slf, dumped)
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let py = slf.py();
        let dumped = crate::compat::model_dump_json(
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_document(py, slf, dumped)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: Session =
            load_value(json_from_py(&obj)?).map_err(|e| ve_msg(cls.py(), "Session", &e))?;
        Ok(Py::new(
            cls.py(),
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: Session = load_json(text).map_err(|e| ve_msg(cls.py(), "Session", &e))?;
        let given =
            GivenFields::from_value(&serde_json::from_str(text).unwrap_or(serde_json::Value::Null));
        Ok(Py::new(cls.py(), Self { inner, given })?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false))
    }
}

#[pyclass(frozen, subclass, name = "Todo", module = "protocore.contracts.types")]
#[derive(Clone)]
struct PyTodo {
    inner: Todo,
    given: GivenFields,
}

#[pymethods]
impl PyTodo {
    #[new]
    #[pyo3(signature = (content, id=None, status=None, created_at=None, **kwargs))]
    fn new(
        py: Python<'_>,
        content: String,
        id: Option<String>,
        status: Option<Bound<'_, PyAny>>,
        created_at: Option<Bound<'_, PyAny>>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let given = crate::compat::given_fields(
            &[
                ("content", &content),
                ("id", &id),
                ("status", &status),
                ("created_at", &created_at),
            ],
            kwargs,
        )?;

        forbid_extra(
            py,
            "Todo",
            kwargs,
            &["content", "id", "status", "created_at"],
        )?;
        Ok(Self {
            inner: Todo {
                id: id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
                content,
                status: match status {
                    Some(v) => extract_todo_status(&v)?,
                    None => TodoStatus::Pending,
                },
                created_at: match created_at {
                    Some(dt) => extract_datetime(&dt)?,
                    None => protocore::contracts::types::utc_now(),
                },
            },
            given,
        })
    }
    #[getter]
    fn id(&self) -> String {
        self.inner.id.clone()
    }
    #[getter]
    fn content(&self) -> String {
        self.inner.content.clone()
    }
    #[getter]
    fn status(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        intern_todo_status(py, self.inner.status)
    }
    #[getter]
    fn created_at(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        datetime_to_py(py, self.inner.created_at)
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump(
            py,
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_dump(py, slf, dumped)
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let py = slf.py();
        let dumped = crate::compat::model_dump_json(
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_document(py, slf, dumped)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: Todo =
            load_value(json_from_py(&obj)?).map_err(|e| ve_msg(cls.py(), "Todo", &e))?;
        Ok(Py::new(
            cls.py(),
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: Todo = load_json(text).map_err(|e| ve_msg(cls.py(), "Todo", &e))?;
        let given =
            GivenFields::from_value(&serde_json::from_str(text).unwrap_or(serde_json::Value::Null));
        Ok(Py::new(cls.py(), Self { inner, given })?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false))
    }
}

#[pyclass(
    frozen,
    subclass,
    name = "SkillManifest",
    module = "protocore.contracts.types"
)]
#[derive(Clone)]
struct PySkillManifest {
    inner: SkillManifest,
    given: GivenFields,
}

#[pymethods]
impl PySkillManifest {
    #[new]
    #[pyo3(signature = (id, name, description, tenant_id=None, bundle_ref=None, **kwargs))]
    fn new(
        py: Python<'_>,
        id: String,
        name: String,
        description: String,
        tenant_id: Option<String>,
        bundle_ref: Option<String>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let given = crate::compat::given_fields(
            &[
                ("id", &id),
                ("name", &name),
                ("description", &description),
                ("tenant_id", &tenant_id),
                ("bundle_ref", &bundle_ref),
            ],
            kwargs,
        )?;

        forbid_extra(
            py,
            "SkillManifest",
            kwargs,
            &["id", "name", "description", "tenant_id", "bundle_ref"],
        )?;
        Ok(Self {
            inner: SkillManifest {
                id,
                name,
                description,
                tenant_id,
                bundle_ref,
            },
            given,
        })
    }
    #[getter]
    fn id(&self) -> String {
        self.inner.id.clone()
    }
    #[getter]
    fn name(&self) -> String {
        self.inner.name.clone()
    }
    #[getter]
    fn description(&self) -> String {
        self.inner.description.clone()
    }
    #[getter]
    fn tenant_id(&self) -> Option<String> {
        self.inner.tenant_id.clone()
    }
    #[getter]
    fn bundle_ref(&self) -> Option<String> {
        self.inner.bundle_ref.clone()
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump(
            py,
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_dump(py, slf, dumped)
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let py = slf.py();
        let dumped = crate::compat::model_dump_json(
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_document(py, slf, dumped)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: SkillManifest =
            load_value(json_from_py(&obj)?).map_err(|e| ve_msg(cls.py(), "SkillManifest", &e))?;
        Ok(Py::new(
            cls.py(),
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: SkillManifest =
            load_json(text).map_err(|e| ve_msg(cls.py(), "SkillManifest", &e))?;
        let given =
            GivenFields::from_value(&serde_json::from_str(text).unwrap_or(serde_json::Value::Null));
        Ok(Py::new(cls.py(), Self { inner, given })?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false))
    }
}

#[pyclass(
    frozen,
    subclass,
    name = "SubagentDef",
    module = "protocore.contracts.types"
)]
#[derive(Clone)]
struct PySubagentDef {
    inner: SubagentDef,
    given: GivenFields,
}

#[pymethods]
impl PySubagentDef {
    #[new]
    #[pyo3(signature = (id, tenant_id, name, description, system_prompt, tool_whitelist=None, pinned_tools=None, blocked_tools=None, tool_call_soft_caps=None, skill_whitelist=None, **kwargs))]
    fn new(
        py: Python<'_>,
        id: String,
        tenant_id: String,
        name: String,
        description: String,
        system_prompt: String,
        tool_whitelist: Option<Bound<'_, PyAny>>,
        pinned_tools: Option<Bound<'_, PyAny>>,
        blocked_tools: Option<Bound<'_, PyAny>>,
        tool_call_soft_caps: Option<Bound<'_, PyAny>>,
        skill_whitelist: Option<Bound<'_, PyAny>>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let given = crate::compat::given_fields(
            &[
                ("id", &id),
                ("tenant_id", &tenant_id),
                ("name", &name),
                ("description", &description),
                ("system_prompt", &system_prompt),
                ("tool_whitelist", &tool_whitelist),
                ("pinned_tools", &pinned_tools),
                ("blocked_tools", &blocked_tools),
                ("tool_call_soft_caps", &tool_call_soft_caps),
                ("skill_whitelist", &skill_whitelist),
            ],
            kwargs,
        )?;

        forbid_extra(
            py,
            "SubagentDef",
            kwargs,
            &[
                "id",
                "tenant_id",
                "name",
                "description",
                "system_prompt",
                "tool_whitelist",
                "pinned_tools",
                "blocked_tools",
                "tool_call_soft_caps",
                "skill_whitelist",
            ],
        )?;
        Ok(Self {
            inner: SubagentDef {
                id,
                tenant_id,
                name,
                description,
                system_prompt,
                tool_whitelist: match tool_whitelist {
                    Some(v) => extract_string_vec(&v)?,
                    None => Vec::new(),
                },
                pinned_tools: match pinned_tools {
                    Some(v) => extract_string_vec(&v)?,
                    None => Vec::new(),
                },
                blocked_tools: match blocked_tools {
                    Some(v) => extract_string_vec(&v)?,
                    None => Vec::new(),
                },
                tool_call_soft_caps: match tool_call_soft_caps {
                    Some(v) => {
                        load_value(json_from_py(&v)?).map_err(|e| ve_msg(py, "SubagentDef", &e))?
                    }
                    None => HashMap::new(),
                },
                skill_whitelist: match skill_whitelist {
                    Some(v) => extract_string_vec(&v)?,
                    None => Vec::new(),
                },
            },
            given,
        })
    }
    #[getter]
    fn id(&self) -> String {
        self.inner.id.clone()
    }
    #[getter]
    fn tenant_id(&self) -> String {
        self.inner.tenant_id.clone()
    }
    #[getter]
    fn name(&self) -> String {
        self.inner.name.clone()
    }
    #[getter]
    fn description(&self) -> String {
        self.inner.description.clone()
    }
    #[getter]
    fn system_prompt(&self) -> String {
        self.inner.system_prompt.clone()
    }
    #[getter]
    fn tool_whitelist(&self) -> Vec<String> {
        self.inner.tool_whitelist.clone()
    }
    #[getter]
    fn pinned_tools(&self) -> Vec<String> {
        self.inner.pinned_tools.clone()
    }
    #[getter]
    fn blocked_tools(&self) -> Vec<String> {
        self.inner.blocked_tools.clone()
    }
    #[getter]
    fn tool_call_soft_caps(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        json_to_py(py, &dump_value(&self.inner.tool_call_soft_caps)?)
    }
    #[getter]
    fn skill_whitelist(&self) -> Vec<String> {
        self.inner.skill_whitelist.clone()
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump(
            py,
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_dump(py, slf, dumped)
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let py = slf.py();
        let dumped = crate::compat::model_dump_json(
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_document(py, slf, dumped)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: SubagentDef =
            load_value(json_from_py(&obj)?).map_err(|e| ve_msg(cls.py(), "SubagentDef", &e))?;
        Ok(Py::new(
            cls.py(),
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: SubagentDef =
            load_json(text).map_err(|e| ve_msg(cls.py(), "SubagentDef", &e))?;
        let given =
            GivenFields::from_value(&serde_json::from_str(text).unwrap_or(serde_json::Value::Null));
        Ok(Py::new(cls.py(), Self { inner, given })?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false))
    }
}

fn extract_deliverable(obj: &Bound<'_, PyAny>) -> PyResult<DeliverableDeclaration> {
    if let Ok(d) = load_value::<DeliverableDeclaration>(json_from_py(obj).unwrap_or(Value::Null)) {
        return Ok(d);
    }
    let path: String = obj.getattr("path")?.extract()?;
    let kind: String = obj
        .getattr("kind")
        .ok()
        .and_then(|v| v.extract().ok())
        .unwrap_or_else(|| "file".into());
    let required: bool = obj
        .getattr("required")
        .ok()
        .and_then(|v| v.extract().ok())
        .unwrap_or(true);
    let declared_by_agent: String = obj
        .getattr("declared_by_agent")
        .ok()
        .and_then(|v| v.extract().ok())
        .unwrap_or_default();
    Ok(DeliverableDeclaration {
        path,
        kind,
        required,
        min_size_bytes: obj
            .getattr("min_size_bytes")
            .ok()
            .and_then(|v| v.extract().ok()),
        sha256_expected: obj
            .getattr("sha256_expected")
            .ok()
            .and_then(|v| v.extract().ok()),
        declared_by_agent,
        declared_at: obj
            .getattr("declared_at")
            .ok()
            .and_then(|v| extract_datetime(&v).ok())
            .unwrap_or_else(protocore::contracts::types::utc_now),
        summary: obj.getattr("summary").ok().and_then(|v| v.extract().ok()),
    })
}

fn deliverable_to_py(py: Python<'_>, d: &DeliverableDeclaration) -> PyResult<Py<PyAny>> {
    let m = py.import("protocore._native.contracts.attempt_ledger")?;
    let cls = m.getattr("DeliverableDeclaration")?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("path", d.path.as_str())?;
    kwargs.set_item("kind", d.kind.as_str())?;
    kwargs.set_item("required", d.required)?;
    kwargs.set_item("declared_by_agent", d.declared_by_agent.as_str())?;
    if let Some(min) = d.min_size_bytes {
        kwargs.set_item("min_size_bytes", min)?;
    }
    if let Some(ref summary) = d.summary {
        kwargs.set_item("summary", summary.as_str())?;
    }
    Ok(cls.call((), Some(&kwargs))?.unbind())
}

fn extract_ledger(obj: &Bound<'_, PyAny>) -> PyResult<AttemptLedger> {
    if let Ok(dumped) = crate::compat::while_reading_back(|| obj.call_method0("model_dump_json")) {
        if let Ok(text) = dumped.extract::<String>() {
            return load_json(&text).map_err(|e| ve_msg(obj.py(), "AttemptLedger", &e));
        }
    }
    load_value(json_from_py(obj)?).map_err(|e| ve_msg(obj.py(), "AttemptLedger", &e))
}

fn ledger_to_py(py: Python<'_>, ledger: &AttemptLedger) -> PyResult<Py<PyAny>> {
    let m = py.import("protocore._native.contracts.attempt_ledger")?;
    let cls = m.getattr("AttemptLedger")?;
    let obj = json_to_py(py, &dump_value(ledger)?)?;
    Ok(cls.call_method1("model_validate", (obj,))?.unbind())
}

#[pyclass(
    frozen,
    subclass,
    name = "SubagentResult",
    module = "protocore.contracts.types"
)]
#[derive(Clone)]
struct PySubagentResult {
    inner: SubagentResult,
    given: GivenFields,
}

#[pymethods]
impl PySubagentResult {
    #[new]
    #[pyo3(signature = (subagent_id, parent_run_id, output, success, metadata=None, declared_deliverables=None, **kwargs))]
    fn new(
        py: Python<'_>,
        subagent_id: String,
        parent_run_id: String,
        output: String,
        success: bool,
        metadata: Option<Bound<'_, PyAny>>,
        declared_deliverables: Option<Bound<'_, PyAny>>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let given = crate::compat::given_fields(
            &[
                ("subagent_id", &subagent_id),
                ("parent_run_id", &parent_run_id),
                ("output", &output),
                ("success", &success),
                ("metadata", &metadata),
                ("declared_deliverables", &declared_deliverables),
            ],
            kwargs,
        )?;

        forbid_extra(
            py,
            "SubagentResult",
            kwargs,
            &[
                "subagent_id",
                "parent_run_id",
                "output",
                "success",
                "metadata",
                "declared_deliverables",
            ],
        )?;
        let mut declared = Vec::new();
        if let Some(seq) = declared_deliverables {
            for item in seq.try_iter()? {
                declared.push(extract_deliverable(&item?)?);
            }
        }
        Ok(Self {
            inner: SubagentResult {
                subagent_id,
                parent_run_id,
                output,
                success,
                metadata: match metadata {
                    Some(m) => extract_metadata(&m)?,
                    None => IndexMap::new(),
                },
                declared_deliverables: declared,
            },
            given,
        })
    }
    #[getter]
    fn subagent_id(&self) -> String {
        self.inner.subagent_id.clone()
    }
    #[getter]
    fn parent_run_id(&self) -> String {
        self.inner.parent_run_id.clone()
    }
    #[getter]
    fn output(&self) -> String {
        self.inner.output.clone()
    }
    #[getter]
    fn success(&self) -> bool {
        self.inner.success
    }
    #[getter]
    fn metadata(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        json_to_py(py, &dump_value(&self.inner.metadata)?)
    }
    #[getter]
    fn declared_deliverables(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let mut items = Vec::new();
        for d in &self.inner.declared_deliverables {
            items.push(deliverable_to_py(py, d)?);
        }
        Ok(PyList::new(py, items)?.unbind().into_any())
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump(
            py,
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_dump(py, slf, dumped)
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let py = slf.py();
        let dumped = crate::compat::model_dump_json(
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_document(py, slf, dumped)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: SubagentResult =
            load_value(json_from_py(&obj)?).map_err(|e| ve_msg(cls.py(), "SubagentResult", &e))?;
        Ok(Py::new(
            cls.py(),
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: SubagentResult =
            load_json(text).map_err(|e| ve_msg(cls.py(), "SubagentResult", &e))?;
        let given =
            GivenFields::from_value(&serde_json::from_str(text).unwrap_or(serde_json::Value::Null));
        Ok(Py::new(cls.py(), Self { inner, given })?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false))
    }
}

#[pyclass(
    frozen,
    subclass,
    name = "SubagentTask",
    module = "protocore.contracts.types"
)]
#[derive(Clone)]
struct PySubagentTask {
    inner: SubagentTask,
    given: GivenFields,
}

#[pymethods]
impl PySubagentTask {
    #[new]
    #[pyo3(signature = (subagent_id, parent_run_id, task_prompt, **kwargs))]
    fn new(
        py: Python<'_>,
        subagent_id: String,
        parent_run_id: String,
        task_prompt: String,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let given = crate::compat::given_fields(
            &[
                ("subagent_id", &subagent_id),
                ("parent_run_id", &parent_run_id),
                ("task_prompt", &task_prompt),
            ],
            kwargs,
        )?;

        forbid_extra(
            py,
            "SubagentTask",
            kwargs,
            &["subagent_id", "parent_run_id", "task_prompt"],
        )?;
        SubagentTask::new(subagent_id, parent_run_id, task_prompt)
            .map(|inner| Self { inner, given })
            .map_err(|e| ve(py, "SubagentTask", e))
    }
    #[getter]
    fn subagent_id(&self) -> String {
        self.inner.subagent_id.clone()
    }
    #[getter]
    fn parent_run_id(&self) -> String {
        self.inner.parent_run_id.clone()
    }
    #[getter]
    fn task_prompt(&self) -> String {
        self.inner.task_prompt.clone()
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump(
            py,
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_dump(py, slf, dumped)
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let py = slf.py();
        let dumped = crate::compat::model_dump_json(
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_document(py, slf, dumped)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: SubagentTask =
            load_value(json_from_py(&obj)?).map_err(|e| ve_msg(cls.py(), "SubagentTask", &e))?;
        if inner.task_prompt.chars().count() > MAX_DELEGATE_TASK_CHARS {
            return Err(ve_msg(
                cls.py(),
                "SubagentTask",
                &format!("task_prompt exceeds {MAX_DELEGATE_TASK_CHARS} chars"),
            ));
        }
        Ok(Py::new(
            cls.py(),
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let py = cls.py();
        let document = crate::compat::json_text_to_py(py, "SubagentTask", text)?;
        Self::model_validate(cls, document.into_bound(py))
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false))
    }
}

#[pyclass(
    frozen,
    subclass,
    name = "BlobMetadata",
    module = "protocore.contracts.types"
)]
#[derive(Clone)]
struct PyBlobMetadata {
    inner: BlobMetadata,
    given: GivenFields,
}

#[pymethods]
impl PyBlobMetadata {
    #[new]
    #[pyo3(signature = (*args, **kwargs))]
    fn new(
        py: Python<'_>,
        args: &Bound<'_, PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let given = crate::compat::given_positional(
            &[
                "ref",
                "tenant_id",
                "content_type",
                "size_bytes",
                "sha256",
                "created_at",
                "metadata",
            ],
            args,
            kwargs,
        )?;

        forbid_extra(
            py,
            "BlobMetadata",
            kwargs,
            &[
                "ref",
                "tenant_id",
                "content_type",
                "size_bytes",
                "sha256",
                "created_at",
                "metadata",
            ],
        )?;
        let get_kw = |name: &str| -> PyResult<Option<Bound<'_, PyAny>>> {
            match kwargs {
                Some(kw) => kw.get_item(name),
                None => Ok(None),
            }
        };
        let arg = |i: usize| -> PyResult<Option<Bound<'_, PyAny>>> {
            if i < args.len() {
                Ok(Some(args.get_item(i)?))
            } else {
                Ok(None)
            }
        };
        let blob_ref: String = match get_kw("ref")? {
            Some(v) => v.extract()?,
            None => match arg(0)? {
                Some(v) => v.extract()?,
                None => {
                    return Err(ve_msg(py, "BlobMetadata", "ref is required"));
                }
            },
        };
        let tenant_id: String = match get_kw("tenant_id")? {
            Some(v) => v.extract()?,
            None => match arg(1)? {
                Some(v) => v.extract()?,
                None => {
                    return Err(ve_msg(py, "BlobMetadata", "tenant_id is required"));
                }
            },
        };
        let content_type: String = match get_kw("content_type")? {
            Some(v) => v.extract()?,
            None => match arg(2)? {
                Some(v) => v.extract()?,
                None => {
                    return Err(ve_msg(py, "BlobMetadata", "content_type is required"));
                }
            },
        };
        let size_bytes: i64 = match get_kw("size_bytes")? {
            Some(v) => v.extract()?,
            None => match arg(3)? {
                Some(v) => v.extract()?,
                None => {
                    return Err(ve_msg(py, "BlobMetadata", "size_bytes is required"));
                }
            },
        };
        let sha256: String = match get_kw("sha256")? {
            Some(v) => v.extract()?,
            None => match arg(4)? {
                Some(v) => v.extract()?,
                None => {
                    return Err(ve_msg(py, "BlobMetadata", "sha256 is required"));
                }
            },
        };
        let created_at = match get_kw("created_at")? {
            Some(v) if !v.is_none() => extract_datetime(&v)?,
            _ => match arg(5)? {
                Some(v) if !v.is_none() => extract_datetime(&v)?,
                _ => protocore::contracts::types::utc_now(),
            },
        };
        let metadata = match get_kw("metadata")? {
            Some(v) if !v.is_none() => extract_metadata(&v)?,
            _ => match arg(6)? {
                Some(v) if !v.is_none() => extract_metadata(&v)?,
                _ => IndexMap::new(),
            },
        };
        Ok(Self {
            inner: BlobMetadata {
                blob_ref,
                tenant_id,
                content_type,
                size_bytes,
                sha256,
                created_at,
                metadata,
            },
            given,
        })
    }
    #[getter]
    #[pyo3(name = "ref")]
    fn blob_ref(&self) -> String {
        self.inner.blob_ref.clone()
    }
    #[getter]
    fn tenant_id(&self) -> String {
        self.inner.tenant_id.clone()
    }
    #[getter]
    fn content_type(&self) -> String {
        self.inner.content_type.clone()
    }
    #[getter]
    fn size_bytes(&self) -> i64 {
        self.inner.size_bytes
    }
    #[getter]
    fn sha256(&self) -> String {
        self.inner.sha256.clone()
    }
    #[getter]
    fn created_at(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        datetime_to_py(py, self.inner.created_at)
    }
    #[getter]
    fn metadata(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        json_to_py(py, &dump_value(&self.inner.metadata)?)
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump(
            py,
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_dump(py, slf, dumped)
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let py = slf.py();
        let dumped = crate::compat::model_dump_json(
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_document(py, slf, dumped)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: BlobMetadata =
            load_value(json_from_py(&obj)?).map_err(|e| ve_msg(cls.py(), "BlobMetadata", &e))?;
        Ok(Py::new(
            cls.py(),
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: BlobMetadata =
            load_json(text).map_err(|e| ve_msg(cls.py(), "BlobMetadata", &e))?;
        let given =
            GivenFields::from_value(&serde_json::from_str(text).unwrap_or(serde_json::Value::Null));
        Ok(Py::new(cls.py(), Self { inner, given })?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false))
    }
}

#[pyclass(
    frozen,
    subclass,
    name = "ToolPrecondition",
    module = "protocore.contracts.types"
)]
#[derive(Clone)]
struct PyToolPrecondition {
    inner: ToolPrecondition,
    given: GivenFields,
}

#[pymethods]
impl PyToolPrecondition {
    #[new]
    #[pyo3(signature = (tool, calls=None, **kwargs))]
    fn new(
        py: Python<'_>,
        tool: String,
        calls: Option<i64>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let given = crate::compat::given_fields(&[("tool", &tool), ("calls", &calls)], kwargs)?;
        let calls = calls.unwrap_or(1);

        forbid_extra(py, "ToolPrecondition", kwargs, &["tool", "calls"])?;
        if calls < 1 {
            return Err(ve_msg(py, "ToolPrecondition", "calls must be >= 1"));
        }
        Ok(Self {
            inner: ToolPrecondition { tool, calls },
            given,
        })
    }
    #[getter]
    fn tool(&self) -> String {
        self.inner.tool.clone()
    }
    #[getter]
    fn calls(&self) -> i64 {
        self.inner.calls
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump(
            py,
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_dump(py, slf, dumped)
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let py = slf.py();
        let dumped = crate::compat::model_dump_json(
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_document(py, slf, dumped)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: ToolPrecondition = load_value(json_from_py(&obj)?)
            .map_err(|e| ve_msg(cls.py(), "ToolPrecondition", &e))?;
        if inner.calls < 1 {
            return Err(ve_msg(cls.py(), "ToolPrecondition", "calls must be >= 1"));
        }
        Ok(Py::new(
            cls.py(),
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let py = cls.py();
        let document = crate::compat::json_text_to_py(py, "ToolPrecondition", text)?;
        Self::model_validate(cls, document.into_bound(py))
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false))
    }
}

#[pyclass(
    frozen,
    subclass,
    name = "CompactionSourceRef",
    module = "protocore.contracts.types"
)]
#[derive(Clone)]
pub(crate) struct PyCompactionSourceRef {
    pub(crate) inner: CompactionSourceRef,
    given: GivenFields,
}

/// Read a compaction source reference back out of whatever a caller passed.
pub(crate) fn compaction_source_ref_from_py(
    obj: &Bound<'_, PyAny>,
) -> PyResult<CompactionSourceRef> {
    if let Ok(own) = obj.cast::<PyCompactionSourceRef>() {
        return Ok(own.get().inner.clone());
    }
    let value = if obj.hasattr("model_dump")? {
        py_to_value(&crate::compat::read_document(obj)?)?
    } else {
        py_to_value(obj)?
    };
    load_value(value).map_err(|e| ve_msg(obj.py(), "CompactionSourceRef", &e))
}

/// Hand a compaction source reference back to Python as the native class.
pub(crate) fn compaction_source_ref_to_py(
    py: Python<'_>,
    inner: CompactionSourceRef,
) -> PyResult<Py<PyAny>> {
    Ok(Py::new(
        py,
        PyCompactionSourceRef {
            inner,
            given: GivenFields::unrecorded(),
        },
    )?
    .into_any())
}

#[pymethods]
impl PyCompactionSourceRef {
    #[new]
    #[pyo3(signature = (blob_ref, original_tokens, sha256, label=None, tool_name=None, preview=None, **kwargs))]
    fn new(
        py: Python<'_>,
        blob_ref: String,
        original_tokens: i64,
        sha256: String,
        label: Option<String>,
        tool_name: Option<String>,
        preview: Option<String>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let given = crate::compat::given_fields(
            &[
                ("blob_ref", &blob_ref),
                ("original_tokens", &original_tokens),
                ("sha256", &sha256),
                ("label", &label),
                ("tool_name", &tool_name),
                ("preview", &preview),
            ],
            kwargs,
        )?;

        forbid_extra(
            py,
            "CompactionSourceRef",
            kwargs,
            &[
                "blob_ref",
                "original_tokens",
                "sha256",
                "label",
                "tool_name",
                "preview",
            ],
        )?;
        Ok(Self {
            inner: CompactionSourceRef {
                blob_ref,
                original_tokens,
                sha256,
                label: label.unwrap_or_else(|| "tool_result".into()),
                tool_name: tool_name.unwrap_or_default(),
                preview: preview.unwrap_or_default(),
            },
            given,
        })
    }
    #[getter]
    fn blob_ref(&self) -> String {
        self.inner.blob_ref.clone()
    }
    #[getter]
    fn original_tokens(&self) -> i64 {
        self.inner.original_tokens
    }
    #[getter]
    fn sha256(&self) -> String {
        self.inner.sha256.clone()
    }
    #[getter]
    fn label(&self) -> String {
        self.inner.label.clone()
    }
    #[getter]
    fn tool_name(&self) -> String {
        self.inner.tool_name.clone()
    }
    #[getter]
    fn preview(&self) -> String {
        self.inner.preview.clone()
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump(
            py,
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_dump(py, slf, dumped)
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let py = slf.py();
        let dumped = crate::compat::model_dump_json(
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_document(py, slf, dumped)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: CompactionSourceRef = load_value(json_from_py(&obj)?)
            .map_err(|e| ve_msg(cls.py(), "CompactionSourceRef", &e))?;
        Ok(Py::new(
            cls.py(),
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: CompactionSourceRef =
            load_json(text).map_err(|e| ve_msg(cls.py(), "CompactionSourceRef", &e))?;
        let given =
            GivenFields::from_value(&serde_json::from_str(text).unwrap_or(serde_json::Value::Null));
        Ok(Py::new(cls.py(), Self { inner, given })?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false))
    }
}

#[pyclass(
    frozen,
    subclass,
    name = "LLMCallRecord",
    module = "protocore.contracts.types"
)]
#[derive(Clone)]
struct PyLLMCallRecord {
    inner: LLMCallRecord,
    given: GivenFields,
}

#[pymethods]
impl PyLLMCallRecord {
    #[new]
    #[pyo3(signature = (model, call_id=None, input_tokens=None, output_tokens=None, duration_ms=None, stop_reason=None, error=None, **kwargs))]
    fn new(
        py: Python<'_>,
        model: String,
        call_id: Option<String>,
        input_tokens: Option<i64>,
        output_tokens: Option<i64>,
        duration_ms: Option<i64>,
        stop_reason: Option<Bound<'_, PyAny>>,
        error: Option<String>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let given = crate::compat::given_fields(
            &[
                ("model", &model),
                ("call_id", &call_id),
                ("input_tokens", &input_tokens),
                ("output_tokens", &output_tokens),
                ("duration_ms", &duration_ms),
                ("stop_reason", &stop_reason),
                ("error", &error),
            ],
            kwargs,
        )?;
        let input_tokens = input_tokens.unwrap_or(0);
        let output_tokens = output_tokens.unwrap_or(0);
        let duration_ms = duration_ms.unwrap_or(0);

        forbid_extra(
            py,
            "LLMCallRecord",
            kwargs,
            &[
                "model",
                "call_id",
                "input_tokens",
                "output_tokens",
                "duration_ms",
                "stop_reason",
                "error",
            ],
        )?;
        let stop_reason = match stop_reason {
            Some(v) if !v.is_none() => Some(extract_stop_reason(&v)?),
            _ => None,
        };
        Ok(Self {
            inner: LLMCallRecord {
                call_id: call_id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
                model,
                input_tokens,
                output_tokens,
                duration_ms,
                stop_reason,
                error,
            },
            given,
        })
    }
    #[getter]
    fn call_id(&self) -> String {
        self.inner.call_id.clone()
    }
    #[getter]
    fn model(&self) -> String {
        self.inner.model.clone()
    }
    #[getter]
    fn input_tokens(&self) -> i64 {
        self.inner.input_tokens
    }
    #[getter]
    fn output_tokens(&self) -> i64 {
        self.inner.output_tokens
    }
    #[getter]
    fn duration_ms(&self) -> i64 {
        self.inner.duration_ms
    }
    #[getter]
    fn stop_reason(&self, py: Python<'_>) -> PyResult<Option<Py<PyAny>>> {
        match self.inner.stop_reason {
            Some(r) => intern_stop_reason(py, r).map(Some),
            None => Ok(None),
        }
    }
    #[getter]
    fn error(&self) -> Option<String> {
        self.inner.error.clone()
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump(
            py,
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_dump(py, slf, dumped)
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let py = slf.py();
        let dumped = crate::compat::model_dump_json(
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_document(py, slf, dumped)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: LLMCallRecord =
            load_value(json_from_py(&obj)?).map_err(|e| ve_msg(cls.py(), "LLMCallRecord", &e))?;
        Ok(Py::new(
            cls.py(),
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: LLMCallRecord =
            load_json(text).map_err(|e| ve_msg(cls.py(), "LLMCallRecord", &e))?;
        let given =
            GivenFields::from_value(&serde_json::from_str(text).unwrap_or(serde_json::Value::Null));
        Ok(Py::new(cls.py(), Self { inner, given })?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false))
    }
}

#[pyclass(
    frozen,
    subclass,
    name = "ToolCallRecord",
    module = "protocore.contracts.types"
)]
#[derive(Clone)]
struct PyToolCallRecord {
    inner: ToolCallRecord,
    given: GivenFields,
}

#[pymethods]
impl PyToolCallRecord {
    #[new]
    #[pyo3(signature = (tool_call_id, name, arguments_json, success, duration_ms=None, error=None, **kwargs))]
    fn new(
        py: Python<'_>,
        tool_call_id: String,
        name: String,
        arguments_json: String,
        success: bool,
        duration_ms: Option<i64>,
        error: Option<String>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let given = crate::compat::given_fields(
            &[
                ("tool_call_id", &tool_call_id),
                ("name", &name),
                ("arguments_json", &arguments_json),
                ("success", &success),
                ("duration_ms", &duration_ms),
                ("error", &error),
            ],
            kwargs,
        )?;
        let duration_ms = duration_ms.unwrap_or(0);

        forbid_extra(
            py,
            "ToolCallRecord",
            kwargs,
            &[
                "tool_call_id",
                "name",
                "arguments_json",
                "success",
                "duration_ms",
                "error",
            ],
        )?;
        if arguments_json.len() > MAX_TOOL_CALL_ARGUMENT_BYTES {
            return Err(ve_msg(
                py,
                "ToolCallRecord",
                &format!("tool-call record arguments exceed {MAX_TOOL_CALL_ARGUMENT_BYTES} bytes"),
            ));
        }
        Ok(Self {
            inner: ToolCallRecord {
                tool_call_id,
                name,
                arguments_json,
                success,
                duration_ms,
                error,
            },
            given,
        })
    }
    #[getter]
    fn tool_call_id(&self) -> String {
        self.inner.tool_call_id.clone()
    }
    #[getter]
    fn name(&self) -> String {
        self.inner.name.clone()
    }
    #[getter]
    fn arguments_json(&self) -> String {
        self.inner.arguments_json.clone()
    }
    #[getter]
    fn success(&self) -> bool {
        self.inner.success
    }
    #[getter]
    fn duration_ms(&self) -> i64 {
        self.inner.duration_ms
    }
    #[getter]
    fn error(&self) -> Option<String> {
        self.inner.error.clone()
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump(
            py,
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_dump(py, slf, dumped)
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let py = slf.py();
        let dumped = crate::compat::model_dump_json(
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_document(py, slf, dumped)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: ToolCallRecord =
            load_value(json_from_py(&obj)?).map_err(|e| ve_msg(cls.py(), "ToolCallRecord", &e))?;
        if inner.arguments_json.len() > MAX_TOOL_CALL_ARGUMENT_BYTES {
            return Err(ve_msg(
                cls.py(),
                "ToolCallRecord",
                &format!("tool-call record arguments exceed {MAX_TOOL_CALL_ARGUMENT_BYTES} bytes"),
            ));
        }
        Ok(Py::new(
            cls.py(),
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let py = cls.py();
        let document = crate::compat::json_text_to_py(py, "ToolCallRecord", text)?;
        Self::model_validate(cls, document.into_bound(py))
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false))
    }
}

fn extract_event(obj: &Bound<'_, PyAny>) -> PyResult<Event> {
    if let Ok(e) = obj.cast::<PyEvent>() {
        return Ok(e.get().inner.clone());
    }
    load_value(json_from_py(obj)?).map_err(|e| ve_msg(obj.py(), "Event", &e))
}

fn extract_tool_call_record(obj: &Bound<'_, PyAny>) -> PyResult<ToolCallRecord> {
    if let Ok(r) = obj.cast::<PyToolCallRecord>() {
        return Ok(r.get().inner.clone());
    }
    load_value(json_from_py(obj)?).map_err(|e| ve_msg(obj.py(), "ToolCallRecord", &e))
}

fn extract_llm_call_record(obj: &Bound<'_, PyAny>) -> PyResult<LLMCallRecord> {
    if let Ok(r) = obj.cast::<PyLLMCallRecord>() {
        return Ok(r.get().inner.clone());
    }
    load_value(json_from_py(obj)?).map_err(|e| ve_msg(obj.py(), "LLMCallRecord", &e))
}

fn extract_subagent_result(obj: &Bound<'_, PyAny>) -> PyResult<SubagentResult> {
    if let Ok(r) = obj.cast::<PySubagentResult>() {
        return Ok(r.get().inner.clone());
    }
    load_value(json_from_py(obj)?).map_err(|e| ve_msg(obj.py(), "SubagentResult", &e))
}

fn validate_execution_report(py: Python<'_>, report: &ExecutionReport) -> PyResult<()> {
    if report.events.len() > MAX_REPORT_EVENTS {
        return Err(ve_msg(
            py,
            "ExecutionReport",
            &format!("events exceed {MAX_REPORT_EVENTS}"),
        ));
    }
    if report.tool_calls.len() > MAX_TOOL_CALL_DETAILS {
        return Err(ve_msg(
            py,
            "ExecutionReport",
            &format!("tool_calls exceed {MAX_TOOL_CALL_DETAILS}"),
        ));
    }
    if report.llm_calls.len() > MAX_LLM_CALL_DETAILS {
        return Err(ve_msg(
            py,
            "ExecutionReport",
            &format!("llm_calls exceed {MAX_LLM_CALL_DETAILS}"),
        ));
    }
    if report.warnings.len() > MAX_WARNINGS {
        return Err(ve_msg(
            py,
            "ExecutionReport",
            &format!("warnings exceed {MAX_WARNINGS}"),
        ));
    }
    if report.subagent_runs.len() > MAX_SUBAGENT_RUNS {
        return Err(ve_msg(
            py,
            "ExecutionReport",
            &format!("subagent_runs exceed {MAX_SUBAGENT_RUNS}"),
        ));
    }
    if report.artifacts.len() > MAX_ARTIFACTS {
        return Err(ve_msg(
            py,
            "ExecutionReport",
            &format!("artifacts exceed {MAX_ARTIFACTS}"),
        ));
    }
    Ok(())
}

#[pyclass(
    frozen,
    subclass,
    name = "ExecutionReport",
    module = "protocore.contracts.types"
)]
#[derive(Clone)]
struct PyExecutionReport {
    inner: ExecutionReport,
    given: GivenFields,
}

#[pymethods]
impl PyExecutionReport {
    #[new]
    #[pyo3(signature = (run_id, status, events=None, tool_calls=None, llm_calls=None, warnings=None, subagent_runs=None, artifacts=None, attempt_ledger=None, **kwargs))]
    fn new(
        py: Python<'_>,
        run_id: String,
        status: Bound<'_, PyAny>,
        events: Option<Bound<'_, PyAny>>,
        tool_calls: Option<Bound<'_, PyAny>>,
        llm_calls: Option<Bound<'_, PyAny>>,
        warnings: Option<Bound<'_, PyAny>>,
        subagent_runs: Option<Bound<'_, PyAny>>,
        artifacts: Option<Bound<'_, PyAny>>,
        attempt_ledger: Option<Bound<'_, PyAny>>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        let given = crate::compat::given_fields(
            &[
                ("run_id", &run_id),
                ("status", &status),
                ("events", &events),
                ("tool_calls", &tool_calls),
                ("llm_calls", &llm_calls),
                ("warnings", &warnings),
                ("subagent_runs", &subagent_runs),
                ("artifacts", &artifacts),
                ("attempt_ledger", &attempt_ledger),
            ],
            kwargs,
        )?;

        forbid_extra(
            py,
            "ExecutionReport",
            kwargs,
            &[
                "run_id",
                "status",
                "events",
                "tool_calls",
                "llm_calls",
                "warnings",
                "subagent_runs",
                "artifacts",
                "attempt_ledger",
            ],
        )?;
        let mut event_vec = Vec::new();
        if let Some(seq) = events {
            for item in seq.try_iter()? {
                event_vec.push(extract_event(&item?)?);
            }
        }
        let mut tool_vec = Vec::new();
        if let Some(seq) = tool_calls {
            for item in seq.try_iter()? {
                tool_vec.push(extract_tool_call_record(&item?)?);
            }
        }
        let mut llm_vec = Vec::new();
        if let Some(seq) = llm_calls {
            for item in seq.try_iter()? {
                llm_vec.push(extract_llm_call_record(&item?)?);
            }
        }
        let mut sub_vec = Vec::new();
        if let Some(seq) = subagent_runs {
            for item in seq.try_iter()? {
                sub_vec.push(extract_subagent_result(&item?)?);
            }
        }
        let inner = ExecutionReport {
            run_id,
            status: extract_run_status(&status)?,
            events: event_vec,
            tool_calls: tool_vec,
            llm_calls: llm_vec,
            warnings: match warnings {
                Some(v) => extract_string_vec(&v)?,
                None => Vec::new(),
            },
            subagent_runs: sub_vec,
            artifacts: match artifacts {
                Some(v) => extract_string_vec(&v)?,
                None => Vec::new(),
            },
            attempt_ledger: match attempt_ledger {
                Some(v) if !v.is_none() => Some(extract_ledger(&v)?),
                _ => None,
            },
        };
        validate_execution_report(py, &inner)?;
        Ok(Self { inner, given })
    }
    #[getter]
    fn run_id(&self) -> String {
        self.inner.run_id.clone()
    }
    #[getter]
    fn status(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        intern_run_status(py, self.inner.status)
    }
    #[getter]
    fn events(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let mut items = Vec::new();
        for e in &self.inner.events {
            items.push(
                Py::new(
                    py,
                    PyEvent {
                        inner: e.clone(),
                        given: GivenFields::unrecorded(),
                    },
                )?
                .into_any(),
            );
        }
        Ok(PyList::new(py, items)?.unbind().into_any())
    }
    #[getter]
    fn tool_calls(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let mut items = Vec::new();
        for r in &self.inner.tool_calls {
            items.push(
                Py::new(
                    py,
                    PyToolCallRecord {
                        inner: r.clone(),
                        given: GivenFields::unrecorded(),
                    },
                )?
                .into_any(),
            );
        }
        Ok(PyList::new(py, items)?.unbind().into_any())
    }
    #[getter]
    fn llm_calls(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let mut items = Vec::new();
        for r in &self.inner.llm_calls {
            items.push(
                Py::new(
                    py,
                    PyLLMCallRecord {
                        inner: r.clone(),
                        given: GivenFields::unrecorded(),
                    },
                )?
                .into_any(),
            );
        }
        Ok(PyList::new(py, items)?.unbind().into_any())
    }
    #[getter]
    fn warnings(&self) -> Vec<String> {
        self.inner.warnings.clone()
    }
    #[getter]
    fn subagent_runs(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let mut items = Vec::new();
        for r in &self.inner.subagent_runs {
            items.push(
                Py::new(
                    py,
                    PySubagentResult {
                        inner: r.clone(),
                        given: GivenFields::unrecorded(),
                    },
                )?
                .into_any(),
            );
        }
        Ok(PyList::new(py, items)?.unbind().into_any())
    }
    #[getter]
    fn artifacts(&self) -> Vec<String> {
        self.inner.artifacts.clone()
    }
    #[getter]
    fn attempt_ledger(&self, py: Python<'_>) -> PyResult<Option<Py<PyAny>>> {
        match &self.inner.attempt_ledger {
            Some(l) => ledger_to_py(py, l).map(Some),
            None => Ok(None),
        }
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        let dumped = crate::compat::model_dump(
            py,
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_dump(py, slf, dumped)
    }
    #[pyo3(signature = (*args, **kwargs))]
    fn model_dump_json(
        slf: PyRef<'_, Self>,
        args: &Bound<'_, pyo3::types::PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let py = slf.py();
        let dumped = crate::compat::model_dump_json(
            &slf.inner,
            &slf.given,
            crate::compat::written_in_python(&slf),
            args,
            kwargs,
        )?;
        crate::compat::respelled_document(py, slf, dumped)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: ExecutionReport =
            load_value(json_from_py(&obj)?).map_err(|e| ve_msg(cls.py(), "ExecutionReport", &e))?;
        validate_execution_report(cls.py(), &inner)?;
        Ok(Py::new(
            cls.py(),
            Self {
                inner,
                given: GivenFields::from_py(&obj)?,
            },
        )?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: ExecutionReport =
            load_json(text).map_err(|e| ve_msg(cls.py(), "ExecutionReport", &e))?;
        validate_execution_report(cls.py(), &inner)?;
        let given =
            GivenFields::from_value(&serde_json::from_str(text).unwrap_or(serde_json::Value::Null));
        Ok(Py::new(cls.py(), Self { inner, given })?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false))
    }
}

pub(crate) fn wrap_tool_definition(
    py: Python<'_>,
    def: protocore::contracts::types::ToolDefinition,
) -> PyResult<Py<PyToolDefinition>> {
    Py::new(
        py,
        PyToolDefinition {
            inner: def,
            given: GivenFields::unrecorded(),
        },
    )
}

/// Read a conversation message off whatever the caller passed.
///
/// The native class is taken as-is; anything else is validated the way
/// `model_validate` would validate it, so a host mapping still works.
/// Read a tool precondition off the native class or off plain data.
pub(crate) fn tool_precondition_from_py(
    obj: &Bound<'_, PyAny>,
) -> PyResult<protocore::contracts::types::ToolPrecondition> {
    if let Ok(own) = obj.cast::<PyToolPrecondition>() {
        return Ok(own.get().inner.clone());
    }
    load_value(py_to_value(obj)?).map_err(|e| ve_msg(obj.py(), "ToolPrecondition", &e))
}

/// Hand a tool precondition back as the native class.
pub(crate) fn wrap_tool_precondition(
    py: Python<'_>,
    inner: protocore::contracts::types::ToolPrecondition,
) -> PyResult<Py<PyAny>> {
    Ok(Py::new(
        py,
        PyToolPrecondition {
            inner,
            given: GivenFields::unrecorded(),
        },
    )?
    .into_any())
}

pub(crate) fn message_from_py(obj: &Bound<'_, PyAny>) -> PyResult<Message> {
    if let Ok(own) = obj.cast::<PyMessage>() {
        return own.get().message(obj.py());
    }
    // A transcript entry is read for the fields a message has, not for the
    // class it happens to be. A caller standing something else in a message's
    // place — a focused fixture, a host wrapper — is answering the same
    // questions, so the fields are read by name when the object itself cannot
    // be serialised whole.
    match py_to_value(obj) {
        Ok(value) => load_value(value).map_err(|e| ve_msg(obj.py(), "Message", &e)),
        Err(refused) => {
            let py = obj.py();
            let mut fields = serde_json::Map::new();
            for name in [
                "role",
                "content_blocks",
                "reasoning_content",
                "created_at",
                "metadata",
            ] {
                let Ok(value) = obj.getattr(name) else {
                    continue;
                };
                fields.insert(name.to_string(), py_to_value(&value)?);
            }
            if !fields.contains_key("role") || !fields.contains_key("content_blocks") {
                return Err(refused);
            }
            load_value(serde_json::Value::Object(fields)).map_err(|e| ve_msg(py, "Message", &e))
        }
    }
}

/// Hand a conversation message back as the native class.
pub(crate) fn message_to_py(py: Python<'_>, message: Message) -> PyResult<Py<PyAny>> {
    Ok(Py::new(py, message_holder(py, message)?)?.into_any())
}

/// Build the holder, with the metadata as a mapping the caller can edit.
/// Hand a message back carrying a metadata mapping the caller supplied.
///
/// The mapping IS the message's metadata rather than a copy of it, so a caller
/// that hands over a live view gets a message whose metadata edits reach
/// wherever that view writes.
pub(crate) fn message_to_py_with_metadata(
    py: Python<'_>,
    message: Message,
    metadata: Py<PyDict>,
) -> PyResult<Py<PyAny>> {
    Ok(Py::new(
        py,
        PyMessage {
            metadata,
            inner: message,
            given: GivenFields::unrecorded(),
        },
    )?
    .into_any())
}

fn message_holder(py: Python<'_>, message: Message) -> PyResult<PyMessage> {
    let held = json_to_py(py, &dump_value(&message.metadata)?)?;
    Ok(PyMessage {
        metadata: held.bind(py).cast::<PyDict>()?.clone().unbind(),
        inner: message,
        given: GivenFields::unrecorded(),
    })
}

/// Hand blob metadata back as the native class.
pub(crate) fn wrap_blob_metadata(
    py: Python<'_>,
    inner: protocore::contracts::types::BlobMetadata,
) -> PyResult<Py<PyAny>> {
    Ok(Py::new(
        py,
        PyBlobMetadata {
            inner,
            given: GivenFields::unrecorded(),
        },
    )?
    .into_any())
}

/// Read a tool definition off whatever the caller passed.
pub(crate) fn tool_definition_from_py(
    obj: &Bound<'_, PyAny>,
) -> PyResult<protocore::contracts::types::ToolDefinition> {
    if let Ok(own) = obj.cast::<PyToolDefinition>() {
        return Ok(own.get().inner.clone());
    }
    load_value(py_to_value(obj)?).map_err(|e| ve_msg(obj.py(), "ToolDefinition", &e))
}

/// The moment a stamp defaults to.
#[pyfunction]
#[pyo3(name = "_utcnow")]
fn utcnow_py(py: Python<'_>) -> PyResult<Py<PyAny>> {
    crate::compat::datetime_to_py(py, protocore::contracts::types::utc_now())
}

/// Walk a value depth-first, refusing a non-finite float or runaway nesting.
///
/// Walked on an explicit stack and bounded by depth: this runs over a
/// structure a model supplied, on every streamed event, and a recursive walk
/// over a pathological one would exhaust the interpreter rather than say what
/// was wrong with it.
#[pyfunction]
#[pyo3(name = "_scan_for_non_finite", signature = (value, *, field, path))]
fn scan_for_non_finite_py(value: &Bound<'_, PyAny>, field: &str, path: &str) -> PyResult<()> {
    match crate::compat::walk_non_finite(value, field, path, 0)? {
        Some(message) => Err(pyo3::exceptions::PyValueError::new_err(message)),
        None => Ok(()),
    }
}

/// Refuse a non-finite float anywhere inside a field's own structure.
///
/// JSON writes one out as `null`, so a value that cannot survive the round
/// trip is refused where it is supplied rather than being quietly nulled on
/// the way out.
#[pyfunction]
#[pyo3(name = "_reject_non_finite_floats", signature = (value, *, field))]
fn reject_non_finite_floats_py(value: Bound<'_, PyAny>, field: &str) -> PyResult<Py<PyAny>> {
    scan_for_non_finite_py(&value, field, field)?;
    Ok(value.unbind())
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m =
        crate::compat::register_submodule(parent, "types", "protocore._native.contracts.types")?;
    // The recovery names a message's metadata carries. Declared on the crate,
    // because every predicate that asks whether the model answered has to tell
    // the runtime's own scaffolding from something the model said.
    for (name, value) in [
        (
            "SYNTHETIC_RECOVERY_POST_TOOL_EMPTY_NUDGE",
            SYNTHETIC_RECOVERY_POST_TOOL_EMPTY_NUDGE,
        ),
        (
            "SYNTHETIC_RECOVERY_TRUNCATION_CONTINUE",
            SYNTHETIC_RECOVERY_TRUNCATION_CONTINUE,
        ),
        (
            "SYNTHETIC_RECOVERY_MAX_OUTPUT_CONTINUE",
            SYNTHETIC_RECOVERY_MAX_OUTPUT_CONTINUE,
        ),
        (
            "SYNTHETIC_RECOVERY_THINKING_CONTINUE",
            SYNTHETIC_RECOVERY_THINKING_CONTINUE,
        ),
        (
            "SYNTHETIC_RECOVERY_PRE_TERMINAL_SELF_VERIFY",
            SYNTHETIC_RECOVERY_PRE_TERMINAL_SELF_VERIFY,
        ),
        (
            "SYNTHETIC_RECOVERY_LONGFILE_CONTINUE",
            SYNTHETIC_RECOVERY_LONGFILE_CONTINUE,
        ),
        (
            "SYNTHETIC_RECOVERY_TERMINAL_REPAIR",
            SYNTHETIC_RECOVERY_TERMINAL_REPAIR,
        ),
        (
            "SYNTHETIC_RECOVERY_PROSE_GATE_REPAIR",
            SYNTHETIC_RECOVERY_PROSE_GATE_REPAIR,
        ),
        (
            "SYNTHETIC_RECOVERY_PRE_DISPATCH_TERMINAL_VERIFY",
            SYNTHETIC_RECOVERY_PRE_DISPATCH_TERMINAL_VERIFY,
        ),
        (
            "SYNTHETIC_RECOVERY_CIRCUIT_BREAKER",
            SYNTHETIC_RECOVERY_CIRCUIT_BREAKER,
        ),
        (
            "SYNTHETIC_RECOVERY_SANDBOX_DOWN_NUDGE",
            SYNTHETIC_RECOVERY_SANDBOX_DOWN_NUDGE,
        ),
        (
            "SYNTHETIC_RECOVERY_GUARANTEED_TERMINAL",
            SYNTHETIC_RECOVERY_GUARANTEED_TERMINAL,
        ),
        (
            "SYNTHETIC_RECOVERY_TERMINAL_TOOL_NUDGE",
            SYNTHETIC_RECOVERY_TERMINAL_TOOL_NUDGE,
        ),
        (
            "SYNTHETIC_RECOVERY_LONGFILE_SALVAGE",
            SYNTHETIC_RECOVERY_LONGFILE_SALVAGE,
        ),
        (
            "SYNTHETIC_RECOVERY_LONGFILE_TERMINAL_SEAL",
            SYNTHETIC_RECOVERY_LONGFILE_TERMINAL_SEAL,
        ),
    ] {
        m.add(name, value)?;
    }

    m.add_class::<PyTextBlock>()?;
    m.add_class::<PyThinkingBlock>()?;
    m.add_class::<PyImageRefBlock>()?;
    m.add_class::<PyToolUseBlock>()?;
    m.add_class::<PyToolResultBlock>()?;
    m.add_class::<PyMessage>()?;
    m.add_class::<PyToolCall>()?;
    m.add_class::<PyToolResult>()?;
    m.add_class::<PyEvent>()?;
    m.add_class::<PyAgentEnvelope>()?;
    m.add_class::<PyToolDefinition>()?;
    m.add_class::<PyToolParameterSchema>()?;
    m.add_class::<PyRun>()?;
    m.add_class::<PyRunState>()?;
    m.add_class::<PySession>()?;
    m.add_class::<PyTodo>()?;
    m.add_class::<PySkillManifest>()?;
    m.add_class::<PySubagentDef>()?;
    m.add_class::<PySubagentResult>()?;
    m.add_class::<PySubagentTask>()?;
    m.add_class::<PyBlobMetadata>()?;
    m.add_class::<PyToolPrecondition>()?;
    m.add_class::<PyCompactionSourceRef>()?;
    m.add_class::<PyLLMCallRecord>()?;
    m.add_class::<PyToolCallRecord>()?;
    m.add_class::<PyExecutionReport>()?;
    m.add(
        "PARTIAL_ASSISTANT_ATTEMPT_METADATA_KEY",
        PARTIAL_ASSISTANT_ATTEMPT_METADATA_KEY,
    )?;
    m.add_function(wrap_pyfunction!(utcnow_py, &m)?)?;
    m.add_function(wrap_pyfunction!(scan_for_non_finite_py, &m)?)?;
    m.add_function(wrap_pyfunction!(reject_non_finite_floats_py, &m)?)?;
    Ok(())
}

// Every model here answers what it declares and what a document of it looks
// like, from the declarations generated into `crate::model_catalog`.
crate::model_class_meta!(PyAgentEnvelope, "AgentEnvelope");
crate::model_class_copy!(PyAgentEnvelope, "AgentEnvelope", AgentEnvelope);
crate::model_class_meta!(PyBlobMetadata, "BlobMetadata");
crate::model_class_copy!(PyBlobMetadata, "BlobMetadata", BlobMetadata);
crate::model_class_meta!(PyCompactionSourceRef, "CompactionSourceRef");
crate::model_class_copy!(
    PyCompactionSourceRef,
    "CompactionSourceRef",
    CompactionSourceRef
);
crate::model_class_meta!(PyEvent, "Event");
crate::model_class_copy!(PyEvent, "Event", Event);
crate::model_class_meta!(PyExecutionReport, "ExecutionReport");
crate::model_class_copy!(PyExecutionReport, "ExecutionReport", ExecutionReport);
crate::model_class_meta!(PyImageRefBlock, "ImageRefBlock");
crate::model_class_copy!(PyImageRefBlock, "ImageRefBlock", ImageRefBlock);
crate::model_class_meta!(PyLLMCallRecord, "LLMCallRecord");
crate::model_class_copy!(PyLLMCallRecord, "LLMCallRecord", LLMCallRecord);
crate::model_class_meta!(PyMessage, "Message");
crate::model_class_meta!(PyRun, "Run");
crate::model_class_meta!(PyRunState, "RunState");
crate::model_class_copy!(PyRunState, "RunState", RunState);
crate::model_class_meta!(PySession, "Session");
crate::model_class_copy!(PySession, "Session", Session);
crate::model_class_meta!(PySkillManifest, "SkillManifest");
crate::model_class_copy!(PySkillManifest, "SkillManifest", SkillManifest);
crate::model_class_meta!(PySubagentDef, "SubagentDef");
crate::model_class_copy!(PySubagentDef, "SubagentDef", SubagentDef);
crate::model_class_meta!(PySubagentResult, "SubagentResult");
crate::model_class_copy!(PySubagentResult, "SubagentResult", SubagentResult);
crate::model_class_meta!(PySubagentTask, "SubagentTask");
crate::model_class_copy!(PySubagentTask, "SubagentTask", SubagentTask);
crate::model_class_meta!(PyTextBlock, "TextBlock");
crate::model_class_copy!(PyTextBlock, "TextBlock", TextBlock);
crate::model_class_meta!(PyThinkingBlock, "ThinkingBlock");
crate::model_class_copy!(PyThinkingBlock, "ThinkingBlock", ThinkingBlock);
crate::model_class_meta!(PyTodo, "Todo");
crate::model_class_copy!(PyTodo, "Todo", Todo);
crate::model_class_meta!(PyToolCall, "ToolCall");
crate::model_class_meta!(PyToolCallRecord, "ToolCallRecord");
crate::model_class_copy!(PyToolCallRecord, "ToolCallRecord", ToolCallRecord);
crate::model_class_meta!(PyToolDefinition, "ToolDefinition");
crate::model_class_copy!(
    PyToolDefinition,
    "ToolDefinition",
    protocore::contracts::types::ToolDefinition
);
crate::model_class_meta!(PyToolParameterSchema, "ToolParameterSchema");
crate::model_class_copy!(
    PyToolParameterSchema,
    "ToolParameterSchema",
    protocore::contracts::types::ToolParameterSchema
);
crate::model_class_meta!(PyToolPrecondition, "ToolPrecondition");
crate::model_class_copy!(PyToolPrecondition, "ToolPrecondition", ToolPrecondition);
crate::model_class_meta!(PyToolResult, "ToolResult");
crate::model_class_meta!(PyToolResultBlock, "ToolResultBlock");
crate::model_class_copy!(PyToolResultBlock, "ToolResultBlock", ToolResultBlock);
crate::model_class_validate_json!(PyToolResultBlock, "ToolResultBlock", ToolResultBlock);
crate::model_class_meta!(PyToolUseBlock, "ToolUseBlock");
crate::model_class_copy!(PyToolUseBlock, "ToolUseBlock", ToolUseBlock);
