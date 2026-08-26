// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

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
    MessageRole, Run, RunState, RunStatus, Session, SkillManifest, StopReason, SubagentDef,
    SubagentResult, SubagentTask, TextBlock, ThinkingBlock, Todo, TodoStatus, ToolCall,
    ToolCallRecord, ToolPrecondition, ToolResult, ToolResultBlock, ToolUseBlock,
    TypeValidationError, PARTIAL_ASSISTANT_ATTEMPT_METADATA_KEY,
};

use crate::compat::{
    dump_json, dump_value, forbid_extra, json_from_py, json_to_py, load_json, load_value,
    pydantic_validation_error,
};

fn ve(py: Python<'_>, title: &str, err: TypeValidationError) -> PyErr {
    pydantic_validation_error(py, title, &err.to_string())
}

fn ve_msg(py: Python<'_>, title: &str, msg: &str) -> PyErr {
    pydantic_validation_error(py, title, msg)
}

macro_rules! intern_enum {
    ($py:ident, $m:ident, $cls:ty, $pairs:expr) => {{
        let ty = $m.getattr(stringify!($cls))?;
        for (attr, obj) in $pairs {
            ty.setattr(attr, obj)?;
        }
    }};
}

#[pyclass(frozen, name = "MessageRole", module = "protocore.contracts.types")]
#[derive(Clone, Copy)]
struct PyMessageRole {
    inner: MessageRole,
}

impl PyMessageRole {
    fn wire(self) -> &'static str {
        match self.inner {
            MessageRole::System => "system",
            MessageRole::User => "user",
            MessageRole::Assistant => "assistant",
            MessageRole::Tool => "tool",
        }
    }
}

#[pymethods]
impl PyMessageRole {
    #[new]
    fn new(py: Python<'_>, value: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        intern_enum_member(py, "MessageRole", value)
    }
    fn __str__(&self) -> &'static str {
        self.wire()
    }
    fn __repr__(&self) -> String {
        format!("<MessageRole.{v}: '{v}'>", v = self.wire())
    }
    fn __hash__(&self) -> isize {
        self.wire().len() as isize
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        if let Ok(o) = other.cast::<Self>() {
            return Ok(self.inner == o.get().inner);
        }
        if let Ok(s) = other.extract::<String>() {
            return Ok(self.wire() == s);
        }
        Ok(false)
    }
    #[getter]
    fn value(&self) -> &'static str {
        self.wire()
    }
}

#[pyclass(frozen, name = "RunStatus", module = "protocore.contracts.types")]
#[derive(Clone, Copy)]
struct PyRunStatus {
    inner: RunStatus,
}

impl PyRunStatus {
    fn wire(self) -> &'static str {
        match self.inner {
            RunStatus::Queued => "queued",
            RunStatus::Running => "running",
            RunStatus::Completed => "completed",
            RunStatus::Partial => "partial",
            RunStatus::Error => "error",
            RunStatus::Cancelled => "cancelled",
            RunStatus::Incomplete => "incomplete",
            RunStatus::Paused => "paused",
        }
    }
}

#[pymethods]
impl PyRunStatus {
    #[new]
    fn new(py: Python<'_>, value: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        intern_enum_member(py, "RunStatus", value)
    }
    fn __str__(&self) -> &'static str {
        self.wire()
    }
    fn __repr__(&self) -> String {
        format!("<RunStatus.{v}: '{v}'>", v = self.wire())
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        if let Ok(o) = other.cast::<Self>() {
            return Ok(self.inner == o.get().inner);
        }
        if let Ok(s) = other.extract::<String>() {
            return Ok(self.wire() == s);
        }
        Ok(false)
    }
    #[getter]
    fn value(&self) -> &'static str {
        self.wire()
    }
}

#[pyclass(frozen, name = "ContentBlockKind", module = "protocore.contracts.types")]
#[derive(Clone, Copy)]
struct PyContentBlockKind {
    inner: ContentBlockKind,
}

impl PyContentBlockKind {
    fn wire(self) -> &'static str {
        match self.inner {
            ContentBlockKind::Text => "text",
            ContentBlockKind::ToolUse => "tool_use",
            ContentBlockKind::ToolResult => "tool_result",
            ContentBlockKind::Thinking => "thinking",
            ContentBlockKind::ImageRef => "image_ref",
        }
    }
}

#[pymethods]
impl PyContentBlockKind {
    #[new]
    fn new(py: Python<'_>, value: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        intern_enum_member(py, "ContentBlockKind", value)
    }
    fn __str__(&self) -> &'static str {
        self.wire()
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        if let Ok(o) = other.cast::<Self>() {
            return Ok(self.inner == o.get().inner);
        }
        if let Ok(s) = other.extract::<String>() {
            return Ok(self.wire() == s);
        }
        Ok(false)
    }
    #[getter]
    fn value(&self) -> &'static str {
        self.wire()
    }
}

#[pyclass(frozen, name = "BlockVisibility", module = "protocore.contracts.types")]
#[derive(Clone, Copy)]
struct PyBlockVisibility {
    inner: BlockVisibility,
}

impl PyBlockVisibility {
    fn wire(self) -> &'static str {
        match self.inner {
            BlockVisibility::Public => "public",
            BlockVisibility::Collapsed => "collapsed",
            BlockVisibility::Hidden => "hidden",
            BlockVisibility::Debug => "debug",
        }
    }
}

#[pymethods]
impl PyBlockVisibility {
    #[new]
    fn new(py: Python<'_>, value: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        intern_enum_member(py, "BlockVisibility", value)
    }
    fn __str__(&self) -> &'static str {
        self.wire()
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        if let Ok(o) = other.cast::<Self>() {
            return Ok(self.inner == o.get().inner);
        }
        if let Ok(s) = other.extract::<String>() {
            return Ok(self.wire() == s);
        }
        Ok(false)
    }
    #[getter]
    fn value(&self) -> &'static str {
        self.wire()
    }
}

#[pyclass(frozen, name = "EnvelopeKind", module = "protocore.contracts.types")]
#[derive(Clone, Copy)]
struct PyEnvelopeKind {
    inner: EnvelopeKind,
}

impl PyEnvelopeKind {
    fn wire(self) -> &'static str {
        match self.inner {
            EnvelopeKind::Task => "task",
            EnvelopeKind::Control => "control",
            EnvelopeKind::Result => "result",
            EnvelopeKind::Error => "error",
        }
    }
}

#[pymethods]
impl PyEnvelopeKind {
    #[new]
    fn new(py: Python<'_>, value: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        intern_enum_member(py, "EnvelopeKind", value)
    }
    fn __str__(&self) -> &'static str {
        self.wire()
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        if let Ok(o) = other.cast::<Self>() {
            return Ok(self.inner == o.get().inner);
        }
        if let Ok(s) = other.extract::<String>() {
            return Ok(self.wire() == s);
        }
        Ok(false)
    }
}

#[pyclass(frozen, name = "TextBlock", module = "protocore.contracts.types")]
#[derive(Clone)]
struct PyTextBlock {
    inner: TextBlock,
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
        forbid_extra(py, "TextBlock", kwargs, &["text", "visibility", "kind"])?;
        let _ = kind;
        let vis = match visibility {
            None => BlockVisibility::Public,
            Some(v) => extract_visibility(&v)?,
        };
        Ok(Self {
            inner: TextBlock::new(text, vis),
        })
    }

    #[getter]
    fn kind(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        intern_kind(py, self.inner.kind).map(|v| v.into_any())
    }
    #[getter]
    fn text(&self) -> String {
        self.inner.text.clone()
    }
    #[getter]
    fn visibility(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        intern_vis(py, self.inner.visibility).map(|v| v.into_any())
    }

    #[pyo3(signature = (mode=None, **_kwargs))]
    fn model_dump(
        &self,
        py: Python<'_>,
        mode: Option<&str>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let _ = mode;
        json_to_py(py, &dump_value(&self.inner)?)
    }
    fn model_dump_json(&self) -> PyResult<String> {
        dump_json(&self.inner)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let value = json_from_py(&obj)?;
        let inner: TextBlock = load_value(value).map_err(|e| ve_msg(cls.py(), "TextBlock", &e))?;
        Ok(Py::new(cls.py(), Self { inner })?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: TextBlock = load_json(text).map_err(|e| ve_msg(cls.py(), "TextBlock", &e))?;
        Ok(Py::new(cls.py(), Self { inner })?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other.cast::<Self>().map(|o| self.inner == o.get().inner).unwrap_or(false))
    }
}

fn extract_visibility(v: &Bound<'_, PyAny>) -> PyResult<BlockVisibility> {
    if let Ok(own) = v.cast::<PyBlockVisibility>() {
        return Ok(own.get().inner);
    }
    let s: String = v.extract()?;
    Ok(match s.as_str() {
        "collapsed" => BlockVisibility::Collapsed,
        "hidden" => BlockVisibility::Hidden,
        "debug" => BlockVisibility::Debug,
        _ => BlockVisibility::Public,
    })
}

fn intern_enum_member<T>(
    py: Python<'_>,
    class_name: &str,
    value: Bound<'_, PyAny>,
) -> PyResult<Py<T>>
where
    T: pyo3::PyClass,
{
    if let Ok(own) = value.cast::<T>() {
        return Ok(own.clone().unbind());
    }
    let s: String = value.extract()?;
    let attr = match (class_name, s.as_str()) {
        ("BlockVisibility", "public") => "PUBLIC",
        ("BlockVisibility", "collapsed") => "COLLAPSED",
        ("BlockVisibility", "hidden") => "HIDDEN",
        ("BlockVisibility", "debug") => "DEBUG",
        ("BlockVisibility", other) => other,
        (_, other) => other,
    };
    let types = py.import("protocore._native.contracts.types")?;
    let cls = types.getattr(class_name)?;
    Ok(cls.getattr(attr)?.cast::<T>()?.clone().unbind())
}

fn intern_kind(py: Python<'_>, kind: ContentBlockKind) -> PyResult<Py<PyContentBlockKind>> {
    let types = py.import("protocore._native.contracts.types")?;
    let cls = types.getattr("ContentBlockKind")?;
    let name = match kind {
        ContentBlockKind::Text => "text",
        ContentBlockKind::ToolUse => "tool_use",
        ContentBlockKind::ToolResult => "tool_result",
        ContentBlockKind::Thinking => "thinking",
        ContentBlockKind::ImageRef => "image_ref",
    };
    Ok(cls.getattr(name)?.cast::<PyContentBlockKind>()?.clone().unbind())
}

fn intern_vis(py: Python<'_>, vis: BlockVisibility) -> PyResult<Py<PyBlockVisibility>> {
    let types = py.import("protocore._native.contracts.types")?;
    let cls = types.getattr("BlockVisibility")?;
    let name = match vis {
        BlockVisibility::Public => "PUBLIC",
        BlockVisibility::Collapsed => "COLLAPSED",
        BlockVisibility::Hidden => "HIDDEN",
        BlockVisibility::Debug => "DEBUG",
    };
    Ok(cls.getattr(name)?.cast::<PyBlockVisibility>()?.clone().unbind())
}

fn intern_role(py: Python<'_>, role: MessageRole) -> PyResult<Py<PyMessageRole>> {
    let types = py.import("protocore._native.contracts.types")?;
    let cls = types.getattr("MessageRole")?;
    let name = match role {
        MessageRole::System => "system",
        MessageRole::User => "user",
        MessageRole::Assistant => "assistant",
        MessageRole::Tool => "tool",
    };
    Ok(cls.getattr(name)?.cast::<PyMessageRole>()?.clone().unbind())
}

fn intern_run_status(py: Python<'_>, status: RunStatus) -> PyResult<Py<PyAny>> {
    let types = py.import("protocore._native.contracts.types")?;
    let cls = types.getattr("RunStatus")?;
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
    Ok(cls.getattr(name)?.cast::<PyRunStatus>()?.clone().unbind().into_any())
}

fn intern_stop_reason(py: Python<'_>, reason: StopReason) -> PyResult<Py<PyAny>> {
    let types = py.import("protocore._native.contracts.types")?;
    let cls = types.getattr("StopReason")?;
    let name = match reason {
        StopReason::EndTurn => "end_turn",
        StopReason::ToolUse => "tool_use",
        StopReason::MaxTokens => "max_tokens",
        StopReason::MaxTurns => "max_turns",
        StopReason::StopSequence => "stop_sequence",
        StopReason::Error => "error",
        StopReason::Cancelled => "cancelled",
    };
    Ok(cls.getattr(name)?.cast::<PyStopReason>()?.clone().unbind().into_any())
}

fn intern_todo_status(py: Python<'_>, status: TodoStatus) -> PyResult<Py<PyAny>> {
    let types = py.import("protocore._native.contracts.types")?;
    let cls = types.getattr("TodoStatus")?;
    let name = match status {
        TodoStatus::Pending => "pending",
        TodoStatus::InProgress => "in_progress",
        TodoStatus::Completed => "completed",
        TodoStatus::Blocked => "blocked",
    };
    Ok(cls.getattr(name)?.cast::<PyTodoStatus>()?.clone().unbind().into_any())
}

fn intern_hook_event(py: Python<'_>, event: HookEvent) -> PyResult<Py<PyAny>> {
    let types = py.import("protocore._native.contracts.types")?;
    let cls = types.getattr("HookEvent")?;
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
    Ok(cls.getattr(name)?.cast::<PyHookEvent>()?.clone().unbind().into_any())
}

fn extract_run_status(v: &Bound<'_, PyAny>) -> PyResult<RunStatus> {
    if let Ok(own) = v.cast::<PyRunStatus>() {
        return Ok(own.get().inner);
    }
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
    if let Ok(own) = v.cast::<PyStopReason>() {
        return Ok(own.get().inner);
    }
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
    if let Ok(own) = v.cast::<PyTodoStatus>() {
        return Ok(own.get().inner);
    }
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
                chrono::NaiveDateTime::parse_from_str(&s, "%Y-%m-%dT%H:%M:%S")
                    .map(|n| n.and_utc())
            })
            .map_err(|e| ve_msg(v.py(), "datetime", &e.to_string()));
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

fn extract_metadata(v: &Bound<'_, PyAny>) -> PyResult<HashMap<String, Value>> {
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

#[pyclass(frozen, name = "ThinkingBlock", module = "protocore.contracts.types")]
#[derive(Clone)]
struct PyThinkingBlock {
    inner: ThinkingBlock,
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
        forbid_extra(py, "ThinkingBlock", kwargs, &["text", "kind"])?;
        let _ = kind;
        Ok(Self {
            inner: ThinkingBlock {
                kind: ContentBlockKind::Thinking,
                text,
            },
        })
    }
    #[getter]
    fn text(&self) -> String {
        self.inner.text.clone()
    }
    #[getter]
    fn kind(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        intern_kind(py, self.inner.kind).map(|v| v.into_any())
    }
    #[pyo3(signature = (mode=None, **_kwargs))]
    fn model_dump(
        &self,
        py: Python<'_>,
        mode: Option<&str>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let _ = mode;
        json_to_py(py, &dump_value(&self.inner)?)
    }
    fn model_dump_json(&self) -> PyResult<String> {
        dump_json(&self.inner)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: ThinkingBlock =
            load_value(json_from_py(&obj)?).map_err(|e| ve_msg(cls.py(), "ThinkingBlock", &e))?;
        Ok(Py::new(cls.py(), Self { inner })?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: ThinkingBlock =
            load_json(text).map_err(|e| ve_msg(cls.py(), "ThinkingBlock", &e))?;
        Ok(Py::new(cls.py(), Self { inner })?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other.cast::<Self>().map(|o| self.inner == o.get().inner).unwrap_or(false))
    }
}

#[pyclass(frozen, name = "ToolUseBlock", module = "protocore.contracts.types")]
#[derive(Clone)]
struct PyToolUseBlock {
    inner: ToolUseBlock,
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
        forbid_extra(
            py,
            "ToolUseBlock",
            kwargs,
            &["tool_call_id", "name", "arguments_json", "kind"],
        )?;
        let _ = kind;
        ToolUseBlock::new(tool_call_id, name, arguments_json)
            .map(|inner| Self { inner })
            .map_err(|e| ve(py, "ToolUseBlock", e))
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
    #[pyo3(signature = (mode=None, **_kwargs))]
    fn model_dump(
        &self,
        py: Python<'_>,
        mode: Option<&str>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let _ = mode;
        json_to_py(py, &dump_value(&self.inner)?)
    }
    fn model_dump_json(&self) -> PyResult<String> {
        dump_json(&self.inner)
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
        Ok(Py::new(cls.py(), Self { inner })?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        Self::model_validate(cls, pyo3::types::PyString::new(cls.py(), text).into_any())
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other.cast::<Self>().map(|o| self.inner == o.get().inner).unwrap_or(false))
    }
}

#[pyclass(frozen, name = "ToolResultBlock", module = "protocore.contracts.types")]
#[derive(Clone)]
struct PyToolResultBlock {
    inner: ToolResultBlock,
}

#[pymethods]
impl PyToolResultBlock {
    #[new]
    #[pyo3(signature = (tool_call_id, content, is_error=false, metadata=None, kind=None, **kwargs))]
    fn new(
        py: Python<'_>,
        tool_call_id: String,
        content: String,
        is_error: bool,
        metadata: Option<Bound<'_, PyAny>>,
        kind: Option<Bound<'_, PyAny>>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        forbid_extra(
            py,
            "ToolResultBlock",
            kwargs,
            &["tool_call_id", "content", "is_error", "metadata", "kind"],
        )?;
        let _ = kind;
        let metadata = match metadata {
            Some(m) => load_value(json_from_py(&m)?).map_err(|e| ve_msg(py, "ToolResultBlock", &e))?,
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
            created_at: chrono::Utc::now(),
            metadata: inner.metadata.clone(),
        }
        .validate()
        .map_err(|e| ve(py, "ToolResultBlock", e))?;
        Ok(Self { inner })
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
    #[pyo3(signature = (mode=None, **_kwargs))]
    fn model_dump(
        &self,
        py: Python<'_>,
        mode: Option<&str>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let _ = mode;
        json_to_py(py, &dump_value(&self.inner)?)
    }
    fn model_dump_json(&self) -> PyResult<String> {
        dump_json(&self.inner)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: ToolResultBlock =
            load_value(json_from_py(&obj)?).map_err(|e| ve_msg(cls.py(), "ToolResultBlock", &e))?;
        Ok(Py::new(cls.py(), Self { inner })?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other.cast::<Self>().map(|o| self.inner == o.get().inner).unwrap_or(false))
    }
}

#[pyclass(frozen, name = "ImageRefBlock", module = "protocore.contracts.types")]
#[derive(Clone)]
struct PyImageRefBlock {
    inner: ImageRefBlock,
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
        forbid_extra(py, "ImageRefBlock", kwargs, &["blob_ref", "mime_type", "kind"])?;
        let _ = kind;
        Ok(Self {
            inner: ImageRefBlock {
                kind: ContentBlockKind::ImageRef,
                blob_ref,
                mime_type: mime_type.unwrap_or_else(|| "image/png".into()),
            },
        })
    }
    #[getter]
    fn kind(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        intern_kind(py, self.inner.kind).map(|v| v.into_any())
    }
    #[getter]
    fn blob_ref(&self) -> String {
        self.inner.blob_ref.clone()
    }
    #[getter]
    fn mime_type(&self) -> String {
        self.inner.mime_type.clone()
    }
    #[pyo3(signature = (mode=None, **_kwargs))]
    fn model_dump(
        &self,
        py: Python<'_>,
        mode: Option<&str>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        dump_mode(py, &self.inner, mode)
    }
    fn model_dump_json(&self) -> PyResult<String> {
        dump_json(&self.inner)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: ImageRefBlock =
            load_value(json_from_py(&obj)?).map_err(|e| ve_msg(cls.py(), "ImageRefBlock", &e))?;
        Ok(Py::new(cls.py(), Self { inner })?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: ImageRefBlock =
            load_json(text).map_err(|e| ve_msg(cls.py(), "ImageRefBlock", &e))?;
        Ok(Py::new(cls.py(), Self { inner })?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other.cast::<Self>().map(|o| self.inner == o.get().inner).unwrap_or(false))
    }
}

fn extract_role(v: &Bound<'_, PyAny>) -> PyResult<MessageRole> {
    if let Ok(own) = v.cast::<PyMessageRole>() {
        return Ok(own.get().inner);
    }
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

fn block_from_py(obj: &Bound<'_, PyAny>) -> PyResult<protocore::contracts::types::ContentBlock> {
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

fn block_to_py(py: Python<'_>, block: &protocore::contracts::types::ContentBlock) -> PyResult<Py<PyAny>> {
    use protocore::contracts::types::ContentBlock;
    match block {
        ContentBlock::Text { text, visibility } => Ok(Py::new(
            py,
            PyTextBlock {
                inner: TextBlock::new(text.clone(), *visibility),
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
            },
        )?
        .into_any()),
        ContentBlock::ImageRef { blob_ref, mime_type } => Ok(Py::new(
            py,
            PyImageRefBlock {
                inner: ImageRefBlock {
                    kind: ContentBlockKind::ImageRef,
                    blob_ref: blob_ref.clone(),
                    mime_type: mime_type.clone(),
                },
            },
        )?
        .into_any()),
    }
}

#[pyclass(frozen, name = "Message", module = "protocore.contracts.types")]
#[derive(Clone)]
struct PyMessage {
    inner: Message,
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
            Some(m) => load_value(json_from_py(&m)?).map_err(|e| ve_msg(py, "Message", &e))?,
            None => Default::default(),
        };
        let created_at = match created_at {
            Some(dt) => load_value(json_from_py(&dt)?).unwrap_or_else(|_| chrono::Utc::now()),
            None => chrono::Utc::now(),
        };
        let inner = Message {
            role,
            content_blocks: blocks,
            reasoning_content,
            created_at,
            metadata,
        };
        inner.validate().map_err(|e| ve(py, "Message", e))?;
        Ok(Self { inner })
    }

    #[getter]
    fn role(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        intern_role(py, self.inner.role).map(|v| v.into_any())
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
        json_to_py(py, &dump_value(&self.inner.metadata)?)
    }
    #[getter]
    fn created_at(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        datetime_to_py(py, self.inner.created_at)
    }
    #[getter]
    fn text(&self) -> String {
        self.inner.text()
    }

    #[pyo3(signature = (mode=None, **_kwargs))]
    fn model_dump(
        &self,
        py: Python<'_>,
        mode: Option<&str>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let _ = mode;
        json_to_py(py, &dump_value(&self.inner)?)
    }
    fn model_dump_json(&self) -> PyResult<String> {
        dump_json(&self.inner)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let value = json_from_py(&obj)?;
        let inner = Message::model_validate(value).map_err(|e| ve(cls.py(), "Message", e))?;
        Ok(Py::new(cls.py(), Self { inner })?)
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
        Ok(Py::new(cls.py(), Self { inner })?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other.cast::<Self>().map(|o| {
            self.inner.role == o.get().inner.role
                && self.inner.content_blocks == o.get().inner.content_blocks
                && self.inner.reasoning_content == o.get().inner.reasoning_content
                && self.inner.metadata == o.get().inner.metadata
        }).unwrap_or(false))
    }
}

#[pyclass(frozen, name = "ToolCall", module = "protocore.contracts.types")]
#[derive(Clone)]
struct PyToolCall {
    inner: ToolCall,
}

#[pymethods]
impl PyToolCall {
    #[new]
    #[pyo3(signature = (name, arguments=None, id=None, truncated_by_output_cap=false, args_partial_truncated=false, **kwargs))]
    fn new(
        py: Python<'_>,
        name: String,
        arguments: Option<Bound<'_, PyAny>>,
        id: Option<String>,
        truncated_by_output_cap: bool,
        args_partial_truncated: bool,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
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
        let arguments = match arguments {
            Some(a) => load_value(json_from_py(&a)?).map_err(|e| ve_msg(py, "ToolCall", &e))?,
            None => Default::default(),
        };
        Ok(Self {
            inner: ToolCall {
                id: id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
                name,
                arguments,
                truncated_by_output_cap,
                args_partial_truncated,
            },
        })
    }
    #[getter]
    fn name(&self) -> String {
        self.inner.name.clone()
    }
    #[getter]
    fn arguments(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        json_to_py(py, &dump_value(&self.inner.arguments)?)
    }
    #[getter]
    fn id(&self) -> String {
        self.inner.id.clone()
    }
    fn model_dump_json(&self) -> PyResult<String> {
        dump_json(&self.inner)
    }
    #[pyo3(signature = (mode=None, **_kwargs))]
    fn model_dump(
        &self,
        py: Python<'_>,
        mode: Option<&str>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let _ = mode;
        json_to_py(py, &dump_value(&self.inner)?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: ToolCall = load_json(text).map_err(|e| ve_msg(cls.py(), "ToolCall", &e))?;
        Ok(Py::new(cls.py(), Self { inner })?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other.cast::<Self>().map(|o| self.inner == o.get().inner).unwrap_or(false))
    }
}

#[pyclass(frozen, name = "ToolResult", module = "protocore.contracts.types")]
#[derive(Clone)]
struct PyToolResult {
    inner: ToolResult,
}

#[pymethods]
impl PyToolResult {
    #[new]
    #[pyo3(signature = (tool_call_id, content, is_error=false, metadata=None, evidence_records=None, **kwargs))]
    fn new(
        py: Python<'_>,
        tool_call_id: String,
        content: String,
        is_error: bool,
        metadata: Option<Bound<'_, PyAny>>,
        evidence_records: Option<Bound<'_, PyAny>>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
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
        let metadata = match metadata {
            Some(m) => load_value(json_from_py(&m)?).map_err(|e| ve_msg(py, "ToolResult", &e))?,
            None => Default::default(),
        };
        let evidence_records = match evidence_records {
            Some(e) => load_value(json_from_py(&e)?).unwrap_or_default(),
            None => Vec::new(),
        };
        Ok(Self {
            inner: ToolResult {
                tool_call_id,
                content,
                is_error,
                metadata,
                evidence_records,
            },
        })
    }
    #[getter]
    fn tool_call_id(&self) -> String {
        self.inner.tool_call_id.clone()
    }
    #[getter]
    fn content(&self) -> String {
        self.inner.content.clone()
    }
    fn model_dump_json(&self) -> PyResult<String> {
        dump_json(&self.inner)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: ToolResult = load_json(text).map_err(|e| ve_msg(cls.py(), "ToolResult", &e))?;
        Ok(Py::new(cls.py(), Self { inner })?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other.cast::<Self>().map(|o| self.inner == o.get().inner).unwrap_or(false))
    }
}

#[pyclass(frozen, name = "Event", module = "protocore.contracts.types")]
#[derive(Clone)]
struct PyEvent {
    inner: Event,
}

#[pymethods]
impl PyEvent {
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
        forbid_extra(py, "Event", kwargs, &["run_id", "name", "payload", "id", "created_at"])?;
        let payload = match payload {
            Some(p) => load_value(json_from_py(&p)?).map_err(|e| ve_msg(py, "Event", &e))?,
            None => Default::default(),
        };
        let inner = Event {
            id: id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
            run_id,
            name,
            payload,
            created_at: created_at
                .and_then(|d| load_value(json_from_py(&d).ok()?).ok())
                .unwrap_or_else(chrono::Utc::now),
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
        Ok(Self { inner })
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
    #[pyo3(signature = (mode=None, **_kwargs))]
    fn model_dump(
        &self,
        py: Python<'_>,
        mode: Option<&str>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        dump_mode(py, &self.inner, mode)
    }
    fn model_dump_json(&self) -> PyResult<String> {
        dump_json(&self.inner)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: Event = load_json(text).map_err(|e| ve_msg(cls.py(), "Event", &e))?;
        Ok(Py::new(cls.py(), Self { inner })?)
    }
}

#[pyclass(frozen, name = "AgentEnvelope", module = "protocore.contracts.types")]
#[derive(Clone)]
struct PyAgentEnvelope {
    inner: AgentEnvelope,
}

#[pymethods]
impl PyAgentEnvelope {
    #[new]
    #[pyo3(signature = (kind, payload, **kwargs))]
    fn new(
        py: Python<'_>,
        kind: Bound<'_, PyAny>,
        payload: String,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        forbid_extra(py, "AgentEnvelope", kwargs, &["kind", "payload", "id", "created_at", "metadata"])?;
        let kind = if let Ok(k) = kind.cast::<PyEnvelopeKind>() {
            k.get().inner
        } else {
            match kind.extract::<String>()?.as_str() {
                "task" => EnvelopeKind::Task,
                "control" => EnvelopeKind::Control,
                "result" => EnvelopeKind::Result,
                _ => EnvelopeKind::Error,
            }
        };
        AgentEnvelope::new(kind, payload)
            .map(|inner| Self { inner })
            .map_err(|e| ve(py, "AgentEnvelope", e))
    }
}

#[pyclass(frozen, name = "ToolDefinition", module = "protocore.contracts.types")]
#[derive(Clone)]
pub(crate) struct PyToolDefinition {
    inner: protocore::contracts::types::ToolDefinition,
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
        forbid_extra(
            py,
            "ToolDefinition",
            kwargs,
            &["name", "description", "parameters", "preconditions", "path_fields"],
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
            },
        )
    }
    #[pyo3(signature = (mode=None, **_kwargs))]
    fn model_dump(
        &self,
        py: Python<'_>,
        mode: Option<&str>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let _ = mode;
        json_to_py(py, &dump_value(&self.inner)?)
    }
    fn model_dump_json(&self) -> PyResult<String> {
        dump_json(&self.inner)
    }
}

#[pyclass(frozen, name = "ToolParameterSchema", module = "protocore.contracts.types")]
#[derive(Clone)]
struct PyToolParameterSchema {
    inner: protocore::contracts::types::ToolParameterSchema,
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
            Some(p) => load_value(json_from_py(&p)?).map_err(|e| ve_msg(py, "ToolParameterSchema", &e))?,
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
    #[pyo3(signature = (mode=None, **_kwargs))]
    fn model_dump(
        &self,
        py: Python<'_>,
        mode: Option<&str>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let _ = mode;
        json_to_py(py, &dump_value(&self.inner)?)
    }
}

#[pyclass(frozen, name = "StopReason", module = "protocore.contracts.types")]
#[derive(Clone, Copy)]
struct PyStopReason {
    inner: StopReason,
}

impl PyStopReason {
    fn wire(self) -> &'static str {
        match self.inner {
            StopReason::EndTurn => "end_turn",
            StopReason::ToolUse => "tool_use",
            StopReason::MaxTokens => "max_tokens",
            StopReason::MaxTurns => "max_turns",
            StopReason::StopSequence => "stop_sequence",
            StopReason::Error => "error",
            StopReason::Cancelled => "cancelled",
        }
    }
}

#[pymethods]
impl PyStopReason {
    #[new]
    fn new(value: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = value.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let s: String = value.extract()?;
        let cls = value.py().import("protocore._native.contracts.types")?.getattr("StopReason")?;
        Ok(cls.getattr(s.as_str())?.cast::<Self>()?.clone().unbind())
    }
    fn __str__(&self) -> &'static str {
        self.wire()
    }
    fn __repr__(&self) -> String {
        format!("<StopReason.{v}: '{v}'>", v = self.wire())
    }
    fn __hash__(&self) -> isize {
        self.wire().len() as isize
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        if let Ok(o) = other.cast::<Self>() {
            return Ok(self.inner == o.get().inner);
        }
        if let Ok(s) = other.extract::<String>() {
            return Ok(self.wire() == s);
        }
        Ok(false)
    }
    #[getter]
    fn value(&self) -> &'static str {
        self.wire()
    }
}

#[pyclass(frozen, name = "TodoStatus", module = "protocore.contracts.types")]
#[derive(Clone, Copy)]
struct PyTodoStatus {
    inner: TodoStatus,
}

impl PyTodoStatus {
    fn wire(self) -> &'static str {
        match self.inner {
            TodoStatus::Pending => "pending",
            TodoStatus::InProgress => "in_progress",
            TodoStatus::Completed => "completed",
            TodoStatus::Blocked => "blocked",
        }
    }
}

#[pymethods]
impl PyTodoStatus {
    #[new]
    fn new(value: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = value.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let s: String = value.extract()?;
        let cls = value.py().import("protocore._native.contracts.types")?.getattr("TodoStatus")?;
        Ok(cls.getattr(s.as_str())?.cast::<Self>()?.clone().unbind())
    }
    fn __str__(&self) -> &'static str {
        self.wire()
    }
    fn __repr__(&self) -> String {
        format!("<TodoStatus.{v}: '{v}'>", v = self.wire())
    }
    fn __hash__(&self) -> isize {
        self.wire().len() as isize
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        if let Ok(o) = other.cast::<Self>() {
            return Ok(self.inner == o.get().inner);
        }
        if let Ok(s) = other.extract::<String>() {
            return Ok(self.wire() == s);
        }
        Ok(false)
    }
    #[getter]
    fn value(&self) -> &'static str {
        self.wire()
    }
}

#[pyclass(frozen, name = "HookEvent", module = "protocore.contracts.types")]
#[derive(Clone, Copy)]
struct PyHookEvent {
    inner: HookEvent,
}

impl PyHookEvent {
    fn wire(self) -> &'static str {
        match self.inner {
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
        }
    }
}

#[pymethods]
impl PyHookEvent {
    #[new]
    fn new(value: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = value.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let s: String = value.extract()?;
        let cls = value.py().import("protocore._native.contracts.types")?.getattr("HookEvent")?;
        Ok(cls.getattr(s.as_str())?.cast::<Self>()?.clone().unbind())
    }
    fn __str__(&self) -> &'static str {
        self.wire()
    }
    fn __repr__(&self) -> String {
        format!("<HookEvent.{v}: '{v}'>", v = self.wire())
    }
    fn __hash__(&self) -> isize {
        self.wire().len() as isize
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        if let Ok(o) = other.cast::<Self>() {
            return Ok(self.inner == o.get().inner);
        }
        if let Ok(s) = other.extract::<String>() {
            return Ok(self.wire() == s);
        }
        Ok(false)
    }
    #[getter]
    fn value(&self) -> &'static str {
        self.wire()
    }
}

#[pyclass(frozen, name = "Run", module = "protocore.contracts.types")]
#[derive(Clone)]
struct PyRun {
    inner: Run,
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
                    None => Utc::now(),
                },
                updated_at: match updated_at {
                    Some(dt) => extract_datetime(&dt)?,
                    None => Utc::now(),
                },
                detail_blob_ref,
            },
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
        Py::new(py, Self { inner })
    }
    #[pyo3(signature = (mode=None, **_kwargs))]
    fn model_dump(
        &self,
        py: Python<'_>,
        mode: Option<&str>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        dump_mode(py, &self.inner, mode)
    }
    fn model_dump_json(&self) -> PyResult<String> {
        dump_json(&self.inner)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: Run =
            load_value(json_from_py(&obj)?).map_err(|e| ve_msg(cls.py(), "Run", &e))?;
        Ok(Py::new(cls.py(), Self { inner })?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: Run = load_json(text).map_err(|e| ve_msg(cls.py(), "Run", &e))?;
        Ok(Py::new(cls.py(), Self { inner })?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other.cast::<Self>().map(|o| self.inner == o.get().inner).unwrap_or(false))
    }
}

#[pyclass(name = "RunState", module = "protocore.contracts.types")]
#[derive(Clone)]
struct PyRunState {
    inner: RunState,
}

#[pymethods]
impl PyRunState {
    #[new]
    #[pyo3(signature = (run_id, tenant_id, status, current_turn=0, total_tokens_in=0, total_tokens_out=0, last_event_id=None, started_at=None, **kwargs))]
    fn new(
        py: Python<'_>,
        run_id: String,
        tenant_id: String,
        status: Bound<'_, PyAny>,
        current_turn: i64,
        total_tokens_in: i64,
        total_tokens_out: i64,
        last_event_id: Option<String>,
        started_at: Option<Bound<'_, PyAny>>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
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
                    None => Utc::now(),
                },
            },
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
    #[pyo3(signature = (mode=None, **_kwargs))]
    fn model_dump(
        &self,
        py: Python<'_>,
        mode: Option<&str>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        dump_mode(py, &self.inner, mode)
    }
    fn model_dump_json(&self) -> PyResult<String> {
        dump_json(&self.inner)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: RunState =
            load_value(json_from_py(&obj)?).map_err(|e| ve_msg(cls.py(), "RunState", &e))?;
        Ok(Py::new(cls.py(), Self { inner })?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: RunState = load_json(text).map_err(|e| ve_msg(cls.py(), "RunState", &e))?;
        Ok(Py::new(cls.py(), Self { inner })?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other
            .cast::<Self>()
            .map(|o| self.inner == o.borrow().inner)
            .unwrap_or(false))
    }
}

#[pyclass(frozen, name = "Session", module = "protocore.contracts.types")]
#[derive(Clone)]
struct PySession {
    inner: Session,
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
                    None => Utc::now(),
                },
                last_message_at: match last_message_at {
                    Some(dt) => extract_datetime(&dt)?,
                    None => Utc::now(),
                },
                metadata: match metadata {
                    Some(m) => extract_metadata(&m)?,
                    None => HashMap::new(),
                },
            },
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
    #[pyo3(signature = (mode=None, **_kwargs))]
    fn model_dump(
        &self,
        py: Python<'_>,
        mode: Option<&str>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        dump_mode(py, &self.inner, mode)
    }
    fn model_dump_json(&self) -> PyResult<String> {
        dump_json(&self.inner)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: Session =
            load_value(json_from_py(&obj)?).map_err(|e| ve_msg(cls.py(), "Session", &e))?;
        Ok(Py::new(cls.py(), Self { inner })?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: Session = load_json(text).map_err(|e| ve_msg(cls.py(), "Session", &e))?;
        Ok(Py::new(cls.py(), Self { inner })?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other.cast::<Self>().map(|o| self.inner == o.get().inner).unwrap_or(false))
    }
}

#[pyclass(frozen, name = "Todo", module = "protocore.contracts.types")]
#[derive(Clone)]
struct PyTodo {
    inner: Todo,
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
        forbid_extra(py, "Todo", kwargs, &["content", "id", "status", "created_at"])?;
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
                    None => Utc::now(),
                },
            },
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
    #[pyo3(signature = (mode=None, **_kwargs))]
    fn model_dump(
        &self,
        py: Python<'_>,
        mode: Option<&str>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        dump_mode(py, &self.inner, mode)
    }
    fn model_dump_json(&self) -> PyResult<String> {
        dump_json(&self.inner)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: Todo =
            load_value(json_from_py(&obj)?).map_err(|e| ve_msg(cls.py(), "Todo", &e))?;
        Ok(Py::new(cls.py(), Self { inner })?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: Todo = load_json(text).map_err(|e| ve_msg(cls.py(), "Todo", &e))?;
        Ok(Py::new(cls.py(), Self { inner })?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other.cast::<Self>().map(|o| self.inner == o.get().inner).unwrap_or(false))
    }
}

#[pyclass(frozen, name = "SkillManifest", module = "protocore.contracts.types")]
#[derive(Clone)]
struct PySkillManifest {
    inner: SkillManifest,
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
    #[pyo3(signature = (mode=None, **_kwargs))]
    fn model_dump(
        &self,
        py: Python<'_>,
        mode: Option<&str>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        dump_mode(py, &self.inner, mode)
    }
    fn model_dump_json(&self) -> PyResult<String> {
        dump_json(&self.inner)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: SkillManifest =
            load_value(json_from_py(&obj)?).map_err(|e| ve_msg(cls.py(), "SkillManifest", &e))?;
        Ok(Py::new(cls.py(), Self { inner })?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: SkillManifest =
            load_json(text).map_err(|e| ve_msg(cls.py(), "SkillManifest", &e))?;
        Ok(Py::new(cls.py(), Self { inner })?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other.cast::<Self>().map(|o| self.inner == o.get().inner).unwrap_or(false))
    }
}

#[pyclass(frozen, name = "SubagentDef", module = "protocore.contracts.types")]
#[derive(Clone)]
struct PySubagentDef {
    inner: SubagentDef,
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
                    Some(v) => load_value(json_from_py(&v)?)
                        .map_err(|e| ve_msg(py, "SubagentDef", &e))?,
                    None => HashMap::new(),
                },
                skill_whitelist: match skill_whitelist {
                    Some(v) => extract_string_vec(&v)?,
                    None => Vec::new(),
                },
            },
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
    #[pyo3(signature = (mode=None, **_kwargs))]
    fn model_dump(
        &self,
        py: Python<'_>,
        mode: Option<&str>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        dump_mode(py, &self.inner, mode)
    }
    fn model_dump_json(&self) -> PyResult<String> {
        dump_json(&self.inner)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: SubagentDef =
            load_value(json_from_py(&obj)?).map_err(|e| ve_msg(cls.py(), "SubagentDef", &e))?;
        Ok(Py::new(cls.py(), Self { inner })?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: SubagentDef =
            load_json(text).map_err(|e| ve_msg(cls.py(), "SubagentDef", &e))?;
        Ok(Py::new(cls.py(), Self { inner })?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other.cast::<Self>().map(|o| self.inner == o.get().inner).unwrap_or(false))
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
            .unwrap_or_else(Utc::now),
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
    if let Ok(dumped) = obj.call_method0("model_dump_json") {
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

#[pyclass(frozen, name = "SubagentResult", module = "protocore.contracts.types")]
#[derive(Clone)]
struct PySubagentResult {
    inner: SubagentResult,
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
                    None => HashMap::new(),
                },
                declared_deliverables: declared,
            },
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
    #[pyo3(signature = (mode=None, **_kwargs))]
    fn model_dump(
        &self,
        py: Python<'_>,
        mode: Option<&str>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        dump_mode(py, &self.inner, mode)
    }
    fn model_dump_json(&self) -> PyResult<String> {
        dump_json(&self.inner)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: SubagentResult =
            load_value(json_from_py(&obj)?).map_err(|e| ve_msg(cls.py(), "SubagentResult", &e))?;
        Ok(Py::new(cls.py(), Self { inner })?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: SubagentResult =
            load_json(text).map_err(|e| ve_msg(cls.py(), "SubagentResult", &e))?;
        Ok(Py::new(cls.py(), Self { inner })?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other.cast::<Self>().map(|o| self.inner == o.get().inner).unwrap_or(false))
    }
}

#[pyclass(frozen, name = "SubagentTask", module = "protocore.contracts.types")]
#[derive(Clone)]
struct PySubagentTask {
    inner: SubagentTask,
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
        forbid_extra(
            py,
            "SubagentTask",
            kwargs,
            &["subagent_id", "parent_run_id", "task_prompt"],
        )?;
        SubagentTask::new(subagent_id, parent_run_id, task_prompt)
            .map(|inner| Self { inner })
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
    #[pyo3(signature = (mode=None, **_kwargs))]
    fn model_dump(
        &self,
        py: Python<'_>,
        mode: Option<&str>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        dump_mode(py, &self.inner, mode)
    }
    fn model_dump_json(&self) -> PyResult<String> {
        dump_json(&self.inner)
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
        Ok(Py::new(cls.py(), Self { inner })?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        Self::model_validate(cls, pyo3::types::PyString::new(cls.py(), text).into_any())
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other.cast::<Self>().map(|o| self.inner == o.get().inner).unwrap_or(false))
    }
}

#[pyclass(frozen, name = "BlobMetadata", module = "protocore.contracts.types")]
#[derive(Clone)]
struct PyBlobMetadata {
    inner: BlobMetadata,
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
                _ => Utc::now(),
            },
        };
        let metadata = match get_kw("metadata")? {
            Some(v) if !v.is_none() => extract_metadata(&v)?,
            _ => match arg(6)? {
                Some(v) if !v.is_none() => extract_metadata(&v)?,
                _ => HashMap::new(),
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
    #[pyo3(signature = (mode=None, **_kwargs))]
    fn model_dump(
        &self,
        py: Python<'_>,
        mode: Option<&str>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        dump_mode(py, &self.inner, mode)
    }
    fn model_dump_json(&self) -> PyResult<String> {
        dump_json(&self.inner)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: BlobMetadata =
            load_value(json_from_py(&obj)?).map_err(|e| ve_msg(cls.py(), "BlobMetadata", &e))?;
        Ok(Py::new(cls.py(), Self { inner })?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: BlobMetadata =
            load_json(text).map_err(|e| ve_msg(cls.py(), "BlobMetadata", &e))?;
        Ok(Py::new(cls.py(), Self { inner })?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other.cast::<Self>().map(|o| self.inner == o.get().inner).unwrap_or(false))
    }
}

#[pyclass(frozen, name = "ToolPrecondition", module = "protocore.contracts.types")]
#[derive(Clone)]
struct PyToolPrecondition {
    inner: ToolPrecondition,
}

#[pymethods]
impl PyToolPrecondition {
    #[new]
    #[pyo3(signature = (tool, calls=1, **kwargs))]
    fn new(
        py: Python<'_>,
        tool: String,
        calls: i64,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        forbid_extra(py, "ToolPrecondition", kwargs, &["tool", "calls"])?;
        if calls < 1 {
            return Err(ve_msg(py, "ToolPrecondition", "calls must be >= 1"));
        }
        Ok(Self {
            inner: ToolPrecondition { tool, calls },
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
    #[pyo3(signature = (mode=None, **_kwargs))]
    fn model_dump(
        &self,
        py: Python<'_>,
        mode: Option<&str>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        dump_mode(py, &self.inner, mode)
    }
    fn model_dump_json(&self) -> PyResult<String> {
        dump_json(&self.inner)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: ToolPrecondition =
            load_value(json_from_py(&obj)?).map_err(|e| ve_msg(cls.py(), "ToolPrecondition", &e))?;
        if inner.calls < 1 {
            return Err(ve_msg(cls.py(), "ToolPrecondition", "calls must be >= 1"));
        }
        Ok(Py::new(cls.py(), Self { inner })?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        Self::model_validate(cls, pyo3::types::PyString::new(cls.py(), text).into_any())
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other.cast::<Self>().map(|o| self.inner == o.get().inner).unwrap_or(false))
    }
}

#[pyclass(frozen, name = "CompactionSourceRef", module = "protocore.contracts.types")]
#[derive(Clone)]
struct PyCompactionSourceRef {
    inner: CompactionSourceRef,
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
    #[pyo3(signature = (mode=None, **_kwargs))]
    fn model_dump(
        &self,
        py: Python<'_>,
        mode: Option<&str>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        dump_mode(py, &self.inner, mode)
    }
    fn model_dump_json(&self) -> PyResult<String> {
        dump_json(&self.inner)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: CompactionSourceRef = load_value(json_from_py(&obj)?)
            .map_err(|e| ve_msg(cls.py(), "CompactionSourceRef", &e))?;
        Ok(Py::new(cls.py(), Self { inner })?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: CompactionSourceRef =
            load_json(text).map_err(|e| ve_msg(cls.py(), "CompactionSourceRef", &e))?;
        Ok(Py::new(cls.py(), Self { inner })?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other.cast::<Self>().map(|o| self.inner == o.get().inner).unwrap_or(false))
    }
}

#[pyclass(frozen, name = "LLMCallRecord", module = "protocore.contracts.types")]
#[derive(Clone)]
struct PyLLMCallRecord {
    inner: LLMCallRecord,
}

#[pymethods]
impl PyLLMCallRecord {
    #[new]
    #[pyo3(signature = (model, call_id=None, input_tokens=0, output_tokens=0, duration_ms=0, stop_reason=None, error=None, **kwargs))]
    fn new(
        py: Python<'_>,
        model: String,
        call_id: Option<String>,
        input_tokens: i64,
        output_tokens: i64,
        duration_ms: i64,
        stop_reason: Option<Bound<'_, PyAny>>,
        error: Option<String>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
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
    #[pyo3(signature = (mode=None, **_kwargs))]
    fn model_dump(
        &self,
        py: Python<'_>,
        mode: Option<&str>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        dump_mode(py, &self.inner, mode)
    }
    fn model_dump_json(&self) -> PyResult<String> {
        dump_json(&self.inner)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: LLMCallRecord =
            load_value(json_from_py(&obj)?).map_err(|e| ve_msg(cls.py(), "LLMCallRecord", &e))?;
        Ok(Py::new(cls.py(), Self { inner })?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: LLMCallRecord =
            load_json(text).map_err(|e| ve_msg(cls.py(), "LLMCallRecord", &e))?;
        Ok(Py::new(cls.py(), Self { inner })?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other.cast::<Self>().map(|o| self.inner == o.get().inner).unwrap_or(false))
    }
}

#[pyclass(frozen, name = "ToolCallRecord", module = "protocore.contracts.types")]
#[derive(Clone)]
struct PyToolCallRecord {
    inner: ToolCallRecord,
}

#[pymethods]
impl PyToolCallRecord {
    #[new]
    #[pyo3(signature = (tool_call_id, name, arguments_json, success, duration_ms=0, error=None, **kwargs))]
    fn new(
        py: Python<'_>,
        tool_call_id: String,
        name: String,
        arguments_json: String,
        success: bool,
        duration_ms: i64,
        error: Option<String>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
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
                &format!(
                    "tool-call record arguments exceed {MAX_TOOL_CALL_ARGUMENT_BYTES} bytes"
                ),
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
    #[pyo3(signature = (mode=None, **_kwargs))]
    fn model_dump(
        &self,
        py: Python<'_>,
        mode: Option<&str>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        dump_mode(py, &self.inner, mode)
    }
    fn model_dump_json(&self) -> PyResult<String> {
        dump_json(&self.inner)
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
                &format!(
                    "tool-call record arguments exceed {MAX_TOOL_CALL_ARGUMENT_BYTES} bytes"
                ),
            ));
        }
        Ok(Py::new(cls.py(), Self { inner })?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        Self::model_validate(cls, pyo3::types::PyString::new(cls.py(), text).into_any())
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other.cast::<Self>().map(|o| self.inner == o.get().inner).unwrap_or(false))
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

#[pyclass(frozen, name = "ExecutionReport", module = "protocore.contracts.types")]
#[derive(Clone)]
struct PyExecutionReport {
    inner: ExecutionReport,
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
        Ok(Self { inner })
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
                Py::new(py, PyEvent { inner: e.clone() })?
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
                    PyToolCallRecord { inner: r.clone() },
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
                Py::new(py, PyLLMCallRecord { inner: r.clone() })?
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
                Py::new(py, PySubagentResult { inner: r.clone() })?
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
    #[pyo3(signature = (mode=None, **_kwargs))]
    fn model_dump(
        &self,
        py: Python<'_>,
        mode: Option<&str>,
        _kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        dump_mode(py, &self.inner, mode)
    }
    fn model_dump_json(&self) -> PyResult<String> {
        dump_json(&self.inner)
    }
    #[classmethod]
    fn model_validate(cls: &Bound<'_, PyType>, obj: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        if let Ok(own) = obj.cast::<Self>() {
            return Ok(own.clone().unbind());
        }
        let inner: ExecutionReport =
            load_value(json_from_py(&obj)?).map_err(|e| ve_msg(cls.py(), "ExecutionReport", &e))?;
        validate_execution_report(cls.py(), &inner)?;
        Ok(Py::new(cls.py(), Self { inner })?)
    }
    #[classmethod]
    fn model_validate_json(cls: &Bound<'_, PyType>, text: &str) -> PyResult<Py<Self>> {
        let inner: ExecutionReport =
            load_json(text).map_err(|e| ve_msg(cls.py(), "ExecutionReport", &e))?;
        validate_execution_report(cls.py(), &inner)?;
        Ok(Py::new(cls.py(), Self { inner })?)
    }
    fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(other.cast::<Self>().map(|o| self.inner == o.get().inner).unwrap_or(false))
    }
}

pub(crate) fn wrap_tool_definition(
    py: Python<'_>,
    def: protocore::contracts::types::ToolDefinition,
) -> PyResult<Py<PyToolDefinition>> {
    Py::new(py, PyToolDefinition { inner: def })
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = parent.py();
    let m = crate::compat::register_submodule(parent, "types", "protocore._native.contracts.types")?;
    m.add_class::<PyMessageRole>()?;
    m.add_class::<PyRunStatus>()?;
    m.add_class::<PyContentBlockKind>()?;
    m.add_class::<PyBlockVisibility>()?;
    m.add_class::<PyEnvelopeKind>()?;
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
    m.add_class::<PyStopReason>()?;
    m.add_class::<PyHookEvent>()?;
    m.add_class::<PyRun>()?;
    m.add_class::<PyRunState>()?;
    m.add_class::<PySession>()?;
    m.add_class::<PyTodoStatus>()?;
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

    let role = m.getattr("MessageRole")?;
    for (name, inner) in [
        ("system", MessageRole::System),
        ("user", MessageRole::User),
        ("assistant", MessageRole::Assistant),
        ("tool", MessageRole::Tool),
    ] {
        role.setattr(name, Py::new(py, PyMessageRole { inner })?)?;
    }
    let status = m.getattr("RunStatus")?;
    for (name, inner) in [
        ("queued", RunStatus::Queued),
        ("running", RunStatus::Running),
        ("completed", RunStatus::Completed),
        ("partial", RunStatus::Partial),
        ("error", RunStatus::Error),
        ("cancelled", RunStatus::Cancelled),
        ("incomplete", RunStatus::Incomplete),
        ("paused", RunStatus::Paused),
    ] {
        status.setattr(name, Py::new(py, PyRunStatus { inner })?)?;
    }
    let kind = m.getattr("ContentBlockKind")?;
    for (name, inner) in [
        ("text", ContentBlockKind::Text),
        ("tool_use", ContentBlockKind::ToolUse),
        ("tool_result", ContentBlockKind::ToolResult),
        ("thinking", ContentBlockKind::Thinking),
        ("image_ref", ContentBlockKind::ImageRef),
    ] {
        kind.setattr(name, Py::new(py, PyContentBlockKind { inner })?)?;
    }
    let vis = m.getattr("BlockVisibility")?;
    vis.setattr("PUBLIC", Py::new(py, PyBlockVisibility { inner: BlockVisibility::Public })?)?;
    vis.setattr("COLLAPSED", Py::new(py, PyBlockVisibility { inner: BlockVisibility::Collapsed })?)?;
    vis.setattr("HIDDEN", Py::new(py, PyBlockVisibility { inner: BlockVisibility::Hidden })?)?;
    vis.setattr("DEBUG", Py::new(py, PyBlockVisibility { inner: BlockVisibility::Debug })?)?;
    let env = m.getattr("EnvelopeKind")?;
    for (name, inner) in [
        ("task", EnvelopeKind::Task),
        ("control", EnvelopeKind::Control),
        ("result", EnvelopeKind::Result),
        ("error", EnvelopeKind::Error),
    ] {
        env.setattr(name, Py::new(py, PyEnvelopeKind { inner })?)?;
    }
    let stop = m.getattr("StopReason")?;
    for (name, inner) in [
        ("end_turn", StopReason::EndTurn),
        ("tool_use", StopReason::ToolUse),
        ("max_tokens", StopReason::MaxTokens),
        ("max_turns", StopReason::MaxTurns),
        ("stop_sequence", StopReason::StopSequence),
        ("error", StopReason::Error),
        ("cancelled", StopReason::Cancelled),
    ] {
        stop.setattr(name, Py::new(py, PyStopReason { inner })?)?;
    }
    let todo_status = m.getattr("TodoStatus")?;
    for (name, inner) in [
        ("pending", TodoStatus::Pending),
        ("in_progress", TodoStatus::InProgress),
        ("completed", TodoStatus::Completed),
        ("blocked", TodoStatus::Blocked),
    ] {
        todo_status.setattr(name, Py::new(py, PyTodoStatus { inner })?)?;
    }
    let hook = m.getattr("HookEvent")?;
    for (name, inner) in [
        ("pre_tool_use", HookEvent::PreToolUse),
        ("post_tool_use", HookEvent::PostToolUse),
        ("user_prompt_submit", HookEvent::UserPromptSubmit),
        ("session_start", HookEvent::SessionStart),
        ("session_end", HookEvent::SessionEnd),
        ("pre_compact", HookEvent::PreCompact),
        ("post_compact", HookEvent::PostCompact),
        ("file_changed", HookEvent::FileChanged),
        ("subagent_start", HookEvent::SubagentStart),
        ("subagent_stop", HookEvent::SubagentStop),
    ] {
        hook.setattr(name, Py::new(py, PyHookEvent { inner })?)?;
    }
    Ok(())
}
