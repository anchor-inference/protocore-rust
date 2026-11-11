// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of `ToolDispatcher` (protocore/runtime/tool_dispatch.py @
//! 5e0f073): one call through the registry, the argument checks, the
//! permission gate, the preconditions, the timed invocation and the
//! `post_tool_use` hook, answered with a [`DispatchOutcome`] and the events
//! that go before it.
//!
//! The reference yields the events and then the outcome; every caller of the
//! serial path buffers the events until the outcome is known, so here they
//! are collected into the caller's list. What the dispatch cannot do
//! natively yet is [`TurnError::Unbuilt`].

use std::collections::{BTreeSet, HashSet};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use futures::future::BoxFuture;
use regex::Regex;
use serde_json::{Map, Value, json};

use super::near_names::get_close_matches;
use super::outcome::{DispatchErrorKind, DispatchOutcome};
use crate::contracts::hooks::HookAction;
use crate::contracts::resilience::TRANSPORT_DOWN_ERROR_CLASSES;
use crate::contracts::run_state::{
    ConsecutiveErrorStreak, RunScopedState, SignatureStreak, ToolStreak,
};
use crate::contracts::runtime_constants::LoopConstants;
use crate::contracts::tool_registry::{ToolVisibilityPolicy, policy_admits};
use crate::contracts::tool_roles::{ToolRole, ToolRoleMap};
use crate::contracts::tools::{
    MetaValue, TOOL_OUTPUT_UNTRUSTED_METADATA_KEY, ToolContext, copy_metadata, read_metadata,
    with_metadata,
};
use crate::contracts::types::{
    HookEvent, TOOL_RESULT_CONSECUTIVE_CAP_ELIGIBLE_METADATA_KEY,
    TOOL_RESULT_COUNT_AS_ERROR_METADATA_KEY, ToolCall, ToolResultImage,
};
use crate::exec::clock::Timer;
use crate::exec::timeout::{Timed, timeout_task};
use crate::ports::PortError;
use crate::ports::drive::CallCx;
use crate::ports::hooks::{HookManager, LifecycleRegistry};
use crate::ports::policy::ResilienceClassifier;
use crate::ports::stores::BlobStore;
use crate::ports::tools::{Tool, ToolRegistry};
use crate::prompts::str_repr;
use crate::runtime::events::envelope::TurnEvent;
use crate::runtime::events::types::EventType;
use crate::runtime::query_engine::TurnError;
use crate::runtime::tool_permission::{CheckArgs, PermissionStage, ToolPermissionGate};
use crate::runtime::tool_preconditions::{check_preconditions, record_satisfaction};
use crate::runtime::tool_retrieval::tool_line;

const AREA: &str = "dispatch";
const LOGGER: &str = "protocore.runtime.tool_dispatch";

/// `DISPATCH_REPLAY_ERROR_KIND_METADATA_KEY`.
pub const DISPATCH_REPLAY_ERROR_KIND_METADATA_KEY: &str = "tool_dispatch.replay_error_kind";
/// `DISPATCH_REPLAY_ERROR_MESSAGE_METADATA_KEY`.
pub const DISPATCH_REPLAY_ERROR_MESSAGE_METADATA_KEY: &str = "tool_dispatch.replay_error_message";
/// `DISPATCH_POST_TOOL_OUTPUT_MODIFIED_METADATA_KEY`.
pub const DISPATCH_POST_TOOL_OUTPUT_MODIFIED_METADATA_KEY: &str =
    "tool_dispatch.post_tool_output_modified";
/// `DISPATCH_STRUCTURED_ERROR_METADATA_KEY`.
pub const DISPATCH_STRUCTURED_ERROR_METADATA_KEY: &str = "structured_error";
/// `TOOL_VISIBILITY_POLICY_METADATA_KEY`.
pub const TOOL_VISIBILITY_POLICY_METADATA_KEY: &str = "protocore.tool_visibility_policy";
/// `TOOL_ALLOWLIST_METADATA_KEY`.
pub const TOOL_ALLOWLIST_METADATA_KEY: &str = "protocore.tool_allowlist";
/// `ADVERTISED_TOOLS_METADATA_KEY`.
pub const ADVERTISED_TOOLS_METADATA_KEY: &str = "protocore.advertised_tools";

const DEFAULT_CONSECUTIVE_ERROR_CAP: i64 = 4;
const TRANSPORT_DOWN_CANONICAL_SUFFIX: &str = ":TRANSPORT_DOWN";
const DEFAULT_TRANSPORT_DOWN_THRESHOLD: i64 = 3;
const DEFAULT_STRING_TYPE_TERMINAL_CAP: i64 = 3;
const UNKNOWN_TOOL_SUGGESTIONS: usize = 3;
const NEAR_NAME_CUTOFF: f64 = 0.6;
const MAX_DATA_NESTING_DEPTH_FALLBACK: i64 = crate::constants::MAX_DATA_NESTING_DEPTH as i64;

static UUID_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\b")
        .expect("uuid pattern")
});
static HEX_TOKEN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b[0-9a-fA-F]{16,}\b").expect("hex pattern"));
static NUMBER_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b\d+\b").expect("number"));
static TIMEOUT_DURATION_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"timed out after \d+s").expect("timeout pattern"));
static SHELL_CMD_MISSING_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)command not found").expect("shell pattern"));
static STRING_TYPE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"'type'\s*:\s*'(?:string_type|missing)'").expect("string_type pattern")
});
static QUOTED_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"'[^']*'|"[^"]*"|`[^`]*`"#).expect("quoted pattern"));
static FILE_PATH_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:/[a-zA-Z0-9_.-]+)+").expect("path pattern"));
static ERROR_URL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b[a-z][a-z0-9+.-]*://\S+").expect("url pattern"));
static WHITESPACE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").expect("ws"));
static CONTRACT_HALLUCINATION_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z_]+_contract$").expect("contract pattern"));

/// The wheel's `UnbuiltError`: never isolated as a failure of the host.
fn is_unbuilt(error: &PortError) -> bool {
    error.is_instance("protocore._rs.UnbuiltError")
}

/// `_contract_hallucination_hint(tool_name, *, finalize_terminal)`.
pub fn contract_hallucination_hint(tool_name: &str, finalize_terminal: bool) -> String {
    if finalize_terminal && tool_name == "finalization_contract" {
        return format!(
            "'{tool_name}' is not a tool. To finish, call the `Finalize` tool with \
             declared_deliverables and answer — do NOT write a <finalization_contract> text block."
        );
    }
    format!(
        "'{tool_name}' is not a tool — it appears to be an XML contract block. Inline it \
         directly in your assistant text as <{tool_name}>...</{tool_name}> (especially the \
         <finalization_contract> block per the leader persona spec)."
    )
}

/// `_nesting_exceeds(value, max_depth)`: containers nested deeper than
/// `max_depth`, measured on an explicit stack.
pub fn nesting_exceeds(value: &Value, max_depth: i64) -> bool {
    let mut stack: Vec<(&Value, i64)> = vec![(value, 0)];
    while let Some((item, depth)) = stack.pop() {
        let children: Vec<&Value> = match item {
            Value::Object(map) => map.values().collect(),
            Value::Array(items) => items.iter().collect(),
            _ => continue,
        };
        if depth >= max_depth {
            return true;
        }
        stack.extend(children.into_iter().map(|c| (c, depth + 1)));
    }
    false
}

/// `_normalize_error_text(message)`.
pub fn normalize_error_text(message: &str) -> String {
    let normalized = ERROR_URL_RE.replace_all(message, "<url>");
    let normalized = QUOTED_RE.replace_all(&normalized, "<quoted>");
    let normalized = FILE_PATH_RE.replace_all(&normalized, "<path>");
    let normalized = UUID_RE.replace_all(&normalized, "<uuid>");
    let normalized = HEX_TOKEN_RE.replace_all(&normalized, "<hex>");
    let normalized = TIMEOUT_DURATION_RE.replace_all(&normalized, "timed out after <n>s");
    let normalized = NUMBER_RE.replace_all(&normalized, "<n>");
    let normalized = WHITESPACE_RE.replace_all(&normalized, " ");
    // `str.strip()`: Unicode whitespace at both ends.
    normalized.trim().to_owned()
}

/// `_is_string_type_error(kind, message)`.
pub fn is_string_type_error(message: &str) -> bool {
    !message.is_empty() && STRING_TYPE_RE.is_match(message)
}

/// `_dispatch_replay_metadata(kind, message, extra)`.
pub fn dispatch_replay_metadata(
    kind: DispatchErrorKind,
    message: &str,
    extra: Option<Map<String, Value>>,
) -> Map<String, Value> {
    let mut metadata = extra.unwrap_or_default();
    metadata.insert(
        DISPATCH_REPLAY_ERROR_KIND_METADATA_KEY.into(),
        Value::from(kind.as_str()),
    );
    metadata.insert(
        DISPATCH_REPLAY_ERROR_MESSAGE_METADATA_KEY.into(),
        Value::from(message),
    );
    metadata
}

/// `_metadata_flag(metadata, key, default=...)`: only a real boolean
/// overrides the default.
pub fn metadata_flag(metadata: &Map<String, Value>, key: &str, default: bool) -> bool {
    match metadata.get(key) {
        Some(Value::Bool(b)) => *b,
        _ => default,
    }
}

/// `_coerce_non_negative_int(value)` over a JSON value: a bool is not a
/// count; `int()` of a float truncates, of a numeric string parses.
pub fn coerce_non_negative_int(value: Option<&Value>) -> Option<i64> {
    let coerced = match value? {
        Value::Bool(_) | Value::Null | Value::Array(_) | Value::Object(_) => return None,
        Value::Number(n) => match n.as_i64() {
            Some(i) => i,
            None => {
                let f = n.as_f64()?;
                if !f.is_finite() {
                    return None;
                }
                f.trunc() as i64
            }
        },
        Value::String(s) => s.trim().replace('_', "").parse::<i64>().ok()?,
    };
    (coerced >= 0).then_some(coerced)
}

/// The run's streak caps and thresholds, as the dispatcher resolves them.
fn consecutive_error_cap(rc: &LoopConstants) -> i64 {
    let value = rc.tool_dispatch_consecutive_error_cap;
    if value >= 2 {
        value
    } else {
        DEFAULT_CONSECUTIVE_ERROR_CAP
    }
}

fn transport_down_threshold(rc: &LoopConstants) -> i64 {
    let value = rc.sandbox_down_system_message_threshold;
    if value >= 1 {
        value
    } else {
        DEFAULT_TRANSPORT_DOWN_THRESHOLD
    }
}

fn string_type_terminal_cap(rc: &LoopConstants) -> i64 {
    let value = rc.tool_dispatch_string_type_terminal_cap;
    if value >= 2 {
        value
    } else {
        DEFAULT_STRING_TYPE_TERMINAL_CAP
    }
}

fn max_data_nesting_depth(rc: &LoopConstants) -> i64 {
    let raw = rc.max_data_nesting_depth;
    if raw <= 0 {
        MAX_DATA_NESTING_DEPTH_FALLBACK
    } else {
        raw
    }
}

/// `_resolve_tool_timeout_seconds(tool, flat_timeout_seconds=...)`.
pub fn resolve_tool_timeout_seconds(
    cx: &CallCx,
    tool: &dyn Tool,
    flat_timeout_seconds: i64,
) -> Result<f64, PortError> {
    if !tool.should_defer(cx)? {
        return Ok(flat_timeout_seconds as f64);
    }
    match coerce_non_negative_int(tool.default_timeout_ms(cx)?.as_ref()) {
        None | Some(0) => Ok(flat_timeout_seconds as f64),
        Some(ms) => Ok(ms as f64 / 1000.0),
    }
}

/// `timed out after {label}s`: an integral budget prints as an int.
fn timeout_label(seconds: f64) -> String {
    if seconds.fract() == 0.0 && seconds.abs() < 1e15 {
        format!("{}", seconds as i64)
    } else {
        crate::prompts::float_repr(seconds)
    }
}

/// What `_fail` is told about one failure.
struct Failure {
    kind: DispatchErrorKind,
    message: String,
    duration_ms: i64,
    replay_extra: Option<Map<String, Value>>,
}

/// The run-scoped answer to "how was this call started": what
/// `ToolDispatcher.dispatch` takes besides the call.
pub struct DispatchArgs<'a> {
    pub visibility_policy: &'a ToolVisibilityPolicy,
    pub timeout_seconds: i64,
    pub subagent_whitelist: Option<&'a [String]>,
    pub child_run: bool,
    pub preapproved_tool_call_id: Option<&'a str>,
    /// `on_dispatch_start`, awaited once past every gate, just before the
    /// tool is invoked; a future is lazy, so one never reached never runs.
    pub on_dispatch_start: Option<BoxFuture<'a, Result<(), TurnError>>>,
}

/// `ToolDispatcher(registry=..., permission_gate=..., hook_manager=...,
/// tool_error_counter=..., roles=..., resilience_classifier=...,
/// blob_store=...)` over the crate's ports.
pub struct ToolDispatcher {
    pub registry: Arc<dyn ToolRegistry>,
    pub gate: ToolPermissionGate,
    pub hooks: Option<Arc<dyn HookManager>>,
    pub roles: Arc<ToolRoleMap>,
    pub classifier: Option<Arc<dyn ResilienceClassifier>>,
    pub blob_store: Option<Arc<dyn BlobStore>>,
    pub lifecycle: Option<Arc<dyn LifecycleRegistry>>,
    pub rc: Arc<LoopConstants>,
    pub timer: Arc<Box<dyn Timer>>,
}

fn event(kind: EventType, run_id: &str, payload: Value) -> TurnEvent {
    let payload = match payload {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    TurnEvent::new(kind, run_id.to_owned(), payload)
}

impl ToolDispatcher {
    fn elapsed_ms(&self, started: Duration) -> i64 {
        self.timer.now().saturating_sub(started).as_millis() as i64
    }

    /// `_is_transport_down(message, tool_name, classifier)`.
    fn is_transport_down(
        &self,
        cx: &CallCx,
        message: &str,
        tool_name: &str,
    ) -> Result<bool, PortError> {
        let Some(classifier) = &self.classifier else {
            return Ok(false);
        };
        match classifier.classify_error_text(cx, message, Some(tool_name)) {
            Ok(Some(verdict)) => Ok(TRANSPORT_DOWN_ERROR_CLASSES.contains(&verdict)),
            Ok(None) => Ok(false),
            Err(err) if is_unbuilt(&err) || !matches!(err, PortError::Exception(_)) => Err(err),
            Err(_) => {
                tracing::warn!(
                    target: LOGGER,
                    "resilience classifier raised on a dispatch error for tool={tool_name}; treating the failure as unclassified"
                );
                Ok(false)
            }
        }
    }

    /// `_error_signature(kind, message, tool_name, roles, classifier)`.
    pub fn error_signature(
        &self,
        cx: &CallCx,
        kind: DispatchErrorKind,
        message: &str,
        tool_name: &str,
    ) -> Result<String, PortError> {
        if self.is_transport_down(cx, message, tool_name)? {
            return Ok(format!("{tool_name}{TRANSPORT_DOWN_CANONICAL_SUFFIX}"));
        }
        if self.roles.has_role(Some(tool_name), ToolRole::RunsShell)
            && SHELL_CMD_MISSING_RE.is_match(message)
        {
            return Ok(format!("{tool_name}:SHELL_CMD_MISSING"));
        }
        let payload = format!("{}|{}", kind.as_str(), normalize_error_text(message));
        let digest = <sha2::Sha256 as sha2::Digest>::digest(payload.as_bytes());
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        Ok(hex[..16].to_owned())
    }

    /// `_apply_consecutive_error_cap(ctx, tool_name, kind, message)`.
    pub fn apply_consecutive_error_cap(
        &self,
        cx: &CallCx,
        state: Option<&RunScopedState>,
        run_id: &str,
        tool_name: &str,
        kind: DispatchErrorKind,
        message: &str,
    ) -> Result<(DispatchErrorKind, String), PortError> {
        let Some(state) = state else {
            return Ok((kind, message.to_owned()));
        };
        let signature = self.error_signature(cx, kind, message, tool_name)?;
        let rc = &self.rc;
        let (count, td_armed, st_count) = state.with(|data| {
            let count = match &data.consecutive_error {
                Some(prior)
                    if prior.tool_name.as_deref() == Some(tool_name)
                        && prior.signature.as_deref() == Some(&signature) =>
                {
                    prior.count + 1
                }
                _ => 1,
            };
            data.consecutive_error = Some(ConsecutiveErrorStreak {
                tool_name: Some(tool_name.to_owned()),
                signature: Some(signature.clone()),
                count,
            });
            // `_track_transport_down_streak`.
            let mut td_armed = None;
            if signature.ends_with(TRANSPORT_DOWN_CANONICAL_SUFFIX) {
                let new_count = data.transport_down.as_ref().map_or(0, |p| p.count) + 1;
                data.transport_down = Some(SignatureStreak {
                    signature: Some(signature.clone()),
                    count: new_count,
                });
                if new_count == transport_down_threshold(rc) {
                    data.transport_down_injection_pending = true;
                    td_armed = Some(new_count);
                }
            } else {
                data.transport_down = None;
            }
            // `_track_string_type_streak`.
            let st_count = if is_string_type_error(message) {
                let new_count = match &data.string_type {
                    Some(prior) if prior.tool_name.as_deref() == Some(tool_name) => prior.count + 1,
                    _ => 1,
                };
                data.string_type = Some(ToolStreak {
                    tool_name: Some(tool_name.to_owned()),
                    count: new_count,
                });
                Some(new_count)
            } else {
                data.string_type = None;
                None
            };
            (count, td_armed, st_count)
        });
        if let Some(new_count) = td_armed {
            tracing::warn!(
                target: LOGGER,
                "DIAG tool_dispatch.transport_down_threshold_reached run={run_id} signature={signature} count={new_count} threshold={}",
                transport_down_threshold(rc)
            );
        }
        if let Some(new_count) = st_count {
            let cap = string_type_terminal_cap(rc);
            if new_count >= cap {
                tracing::warn!(
                    target: LOGGER,
                    "DIAG tool_dispatch.string_type_terminal_cap run={run_id} tool={tool_name} count={new_count} cap={cap}"
                );
                return Ok((
                    DispatchErrorKind::ConsecutiveErrorCap,
                    format!(
                        "TERMINAL: {} rejected {new_count} consecutive calls with the same schema error \
                         (wrong-shape or missing-required-field). The argument is the wrong shape or a \
                         required field is absent — retrying the same call will not succeed. STOP and \
                         change the call: include EVERY required field, pass `content`/`command` as a \
                         single JSON string (use embedded `\\n` for newlines), and if a file's `content` \
                         is too large to fit in one call, write it in chunks (`Write` header -> \
                         `AppendFile` chunks -> `FinalizeFile`) instead of repeating the same oversized \
                         call. Original error: {message}",
                        str_repr(tool_name)
                    ),
                ));
            }
        }
        let cap = consecutive_error_cap(rc);
        if count >= cap {
            tracing::warn!(
                target: LOGGER,
                "DIAG tool_dispatch.consecutive_error_cap run={run_id} tool={tool_name} count={count} cap={cap}"
            );
            return Ok((
                DispatchErrorKind::ConsecutiveErrorCap,
                format!(
                    "This tool+error combination repeated {count} consecutive times. Try a different \
                     tool or argument shape. {message}"
                ),
            ));
        }
        Ok((kind, message.to_owned()))
    }

    /// `_reset_consecutive_error_streak(ctx)`.
    fn reset_consecutive_error_streak(state: Option<&RunScopedState>) {
        if let Some(state) = state {
            state.with(|data| {
                data.consecutive_error = None;
                data.transport_down = None;
                data.transport_down_injection_pending = false;
                data.string_type = None;
            });
        }
    }

    /// `_record_tool_error(ctx)`: the run's error counter is a host object,
    /// which the native dispatch cannot call yet.
    fn record_tool_error(&self, ctx: &ToolContext) -> Result<(), TurnError> {
        let wired = ctx
            .run_state
            .as_ref()
            .is_some_and(|s| s.with(|d| d.tool_error_counter.is_some()));
        if wired {
            return Err(TurnError::unbuilt(
                AREA,
                "IRunToolErrorCounter.increment_tool_errors_count from the native dispatcher",
            ));
        }
        Ok(())
    }

    /// `_post_tool_use(tool_call, ctx, content=, error_kind=, duration_ms=)`:
    /// the text to surface, whether the hook rewrote it, the notice.
    async fn post_tool_use(
        &self,
        cx: &CallCx,
        tool_call: &ToolCall,
        ctx: &ToolContext,
        content: String,
        error_kind: Option<DispatchErrorKind>,
        duration_ms: i64,
    ) -> Result<(String, bool, Option<TurnEvent>), TurnError> {
        let Some(hooks) = &self.hooks else {
            return Ok((content, false, None));
        };
        let is_error = error_kind.is_some();
        let payload = json!({
            "run_id": ctx.run_id,
            "tenant_id": ctx.tenant_id,
            "tool_call_id": tool_call.id,
            "tool_name": tool_call.name,
            "tool_output": content,
            "success": !is_error,
            "is_error": is_error,
            "error_kind": error_kind.map(|k| k.as_str()),
            "duration_ms": duration_ms,
        });
        let Value::Object(payload) = payload else {
            unreachable!("a json! object")
        };
        let result = match hooks
            .invoke(cx, HookEvent::PostToolUse, payload, &ctx.tenant_id)
            .await
        {
            Ok(result) => result,
            Err(PortError::Exception(raised))
                if !raised.is_instance("protocore._rs.UnbuiltError") =>
            {
                tracing::warn!(
                    target: LOGGER,
                    "PostToolUse hook raised for tool={}; isolating",
                    tool_call.name
                );
                return Ok((content, false, None));
            }
            Err(other) => return Err(other.into()),
        };
        let modify = result.action == HookAction::Modify;
        let fired = event(
            EventType::HookFired,
            &ctx.run_id,
            json!({
                "hook_event": HookEvent::PostToolUse.as_str(),
                "outcome": if modify { "modify" } else { "success" },
                "tool_call_id": tool_call.id,
            }),
        );
        if modify && let Some(Value::String(modified)) = result.modifications.get("tool_output") {
            return Ok((modified.clone(), true, Some(fired)));
        }
        Ok((content, false, Some(fired)))
    }

    /// `_fail(tool_call, ctx, kind, message, *, duration_ms, replay_extra)`.
    async fn fail(
        &self,
        cx: &CallCx,
        tool_call: &ToolCall,
        ctx: &ToolContext,
        failure: Failure,
        events: &mut Vec<TurnEvent>,
    ) -> Result<DispatchOutcome, TurnError> {
        let Failure {
            kind,
            message,
            duration_ms,
            replay_extra,
        } = failure;
        let (final_kind, final_msg) = self.apply_consecutive_error_cap(
            cx,
            ctx.run_state.as_ref(),
            &ctx.run_id,
            &tool_call.name,
            kind,
            &message,
        )?;
        let (content, modified, fired) = self
            .post_tool_use(cx, tool_call, ctx, final_msg, Some(final_kind), duration_ms)
            .await?;
        events.extend(fired);
        // `_emit_failure`.
        self.record_tool_error(ctx)?;
        events.push(event(
            EventType::ToolResult,
            &ctx.run_id,
            json!({
                "tool_call_id": tool_call.id,
                "success": false,
                "is_error": true,
                "error": {"kind": final_kind.as_str(), "message": content},
                "content_blocks": [{"type": "text", "text": content}],
            }),
        ));
        let metadata = if modified {
            let mut extra = replay_extra.unwrap_or_default();
            extra.insert(
                DISPATCH_POST_TOOL_OUTPUT_MODIFIED_METADATA_KEY.into(),
                Value::Bool(true),
            );
            dispatch_replay_metadata(kind, &content, Some(extra))
        } else {
            dispatch_replay_metadata(kind, &message, replay_extra)
        };
        let mut outcome = DispatchOutcome::new(tool_call.clone(), false, content, true);
        outcome.error_kind = Some(final_kind);
        outcome.duration_ms = duration_ms;
        outcome.metadata = Some(metadata);
        outcome.replay_message = modified.then_some(message);
        Ok(outcome)
    }

    /// `_nearest_admitted_names(name, policy, allowlist)`.
    fn nearest_admitted_names(
        &self,
        cx: &CallCx,
        name: &str,
        policy: &ToolVisibilityPolicy,
        allowlist: Option<&BTreeSet<String>>,
    ) -> Result<Vec<String>, PortError> {
        let mut admitted: indexmap::IndexMap<String, String> = indexmap::IndexMap::new();
        for tool in self.registry.list_all(cx)? {
            let tool_name = tool.name(cx)?;
            if policy_admits(Some(policy), &tool_name)
                && allowlist.is_none_or(|a| a.contains(&tool_name))
            {
                admitted.insert(casefold(&tool_name), tool_name);
            }
        }
        let folded = casefold(name);
        Ok(get_close_matches(
            &folded,
            admitted.keys().map(String::as_str),
            UNKNOWN_TOOL_SUGGESTIONS,
            NEAR_NAME_CUTOFF,
        )
        .into_iter()
        .map(|k| admitted[k].clone())
        .collect())
    }

    /// `_unseen_tool_signature(ctx, tool, policy, allowlist)`.
    fn unseen_tool_signature(
        &self,
        cx: &CallCx,
        ctx: &ToolContext,
        tool: &dyn Tool,
        tool_name: &str,
        policy: &ToolVisibilityPolicy,
        allowlist: Option<&BTreeSet<String>>,
    ) -> Result<String, PortError> {
        let advertised = match read_metadata(ctx, ADVERTISED_TOOLS_METADATA_KEY) {
            Ok(Some(MetaValue::Json(Value::Array(items)))) => items,
            _ => return Ok(String::new()),
        };
        if advertised.iter().any(|v| v.as_str() == Some(tool_name)) {
            return Ok(String::new());
        }
        if !policy_admits(Some(policy), tool_name)
            || allowlist.is_some_and(|a| !a.contains(tool_name))
        {
            return Ok(String::new());
        }
        Ok(format!(
            "\nThis tool was not in your tool list, so it was called without its parameters; it \
             is loaded now. It takes: {}",
            tool_line(&tool.definition(cx)?)
        ))
    }

    /// `ToolDispatcher.dispatch(tool_call=..., ctx=..., ...)`: the events go
    /// to `events` in the order the reference yields them, and the outcome
    /// is returned.
    pub async fn dispatch<'a>(
        &self,
        cx: &'a CallCx,
        tool_call: &ToolCall,
        ctx: ToolContext,
        args: DispatchArgs<'a>,
        events: &mut Vec<TurnEvent>,
    ) -> Result<DispatchOutcome, TurnError> {
        let mut metadata = copy_metadata(&ctx);
        metadata
            .entry("tool_call_id".into())
            .or_insert_with(|| MetaValue::Json(Value::from(tool_call.id.clone())));
        // The live policy, as JSON; the binding hands it to a host's tool as
        // the policy model.
        metadata.insert(
            TOOL_VISIBILITY_POLICY_METADATA_KEY.into(),
            MetaValue::Json(serde_json::to_value(args.visibility_policy).unwrap_or(Value::Null)),
        );
        let allowlist: Option<BTreeSet<String>> = args
            .subagent_whitelist
            .map(|w| w.iter().cloned().collect::<BTreeSet<_>>())
            .filter(|a| !a.is_empty());
        match &allowlist {
            None => {
                metadata.shift_remove(TOOL_ALLOWLIST_METADATA_KEY);
            }
            Some(a) => {
                metadata.insert(
                    TOOL_ALLOWLIST_METADATA_KEY.into(),
                    MetaValue::Json(Value::from(a.iter().cloned().collect::<Vec<_>>())),
                );
            }
        }
        let ctx = with_metadata(&ctx, metadata);

        // ── Step 1: registry lookup.
        let Some(tool) = self.registry.get(cx, &tool_call.name)? else {
            let msg = if CONTRACT_HALLUCINATION_RE.is_match(&tool_call.name) {
                contract_hallucination_hint(
                    &tool_call.name,
                    self.rc.agent_finalize_tool_as_terminal,
                )
            } else {
                let mut msg = format!("unknown tool: {}", str_repr(&tool_call.name));
                let nearest = self.nearest_admitted_names(
                    cx,
                    &tool_call.name,
                    args.visibility_policy,
                    allowlist.as_ref(),
                )?;
                if !nearest.is_empty() {
                    msg.push_str(&format!(". Did you mean: {}?", nearest.join(", ")));
                }
                msg
            };
            return self
                .fail(
                    cx,
                    tool_call,
                    &ctx,
                    Failure {
                        kind: DispatchErrorKind::UnknownTool,
                        message: msg,
                        duration_ms: 0,
                        replay_extra: None,
                    },
                    events,
                )
                .await;
        };

        if tool.evidence_producer(cx)?.is_some() {
            return Err(TurnError::unbuilt(
                AREA,
                "a tool with an evidence producer binding through the native dispatcher",
            ));
        }

        let unseen_signature = self.unseen_tool_signature(
            cx,
            &ctx,
            tool.as_ref(),
            &tool_call.name,
            args.visibility_policy,
            allowlist.as_ref(),
        )?;

        // ── Step 2: the argument checks.
        let depth_ceiling = max_data_nesting_depth(&self.rc);
        if nesting_exceeds(&Value::Object(tool_call.arguments.clone()), depth_ceiling) {
            let msg = format!(
                "tool arguments nest deeper than {depth_ceiling} levels — re-issue the call with a flatter payload{unseen_signature}"
            );
            return self
                .fail(
                    cx,
                    tool_call,
                    &ctx,
                    Failure {
                        kind: DispatchErrorKind::Validation,
                        message: msg,
                        duration_ms: 0,
                        replay_extra: None,
                    },
                    events,
                )
                .await;
        }

        // ── Steps 3-4: the permission gate.
        let allow_vec: Option<Vec<String>> =
            allowlist.as_ref().map(|a| a.iter().cloned().collect());
        let declared_side_effect_class = tool.side_effect_class(cx)?;
        let decision = self
            .gate
            .check(
                cx,
                &tool,
                &tool_call.arguments,
                &ctx,
                CheckArgs {
                    visibility_policy: Some(args.visibility_policy),
                    subagent_whitelist: allow_vec.as_deref(),
                    child_run: args.child_run,
                    hook_manager: self.hooks.as_ref(),
                    skip_pre_tool_approval: args.preapproved_tool_call_id
                        == Some(tool_call.id.as_str()),
                    declared_side_effect_class: declared_side_effect_class.as_deref(),
                },
            )
            .await?;
        if self.hooks.is_some() && decision.stage == PermissionStage::Hook {
            events.push(event(
                EventType::HookFired,
                &ctx.run_id,
                json!({
                    "hook_event": HookEvent::PreToolUse.as_str(),
                    "outcome": decision.outcome.as_str(),
                    "stage": decision.stage.as_str(),
                    "tool_call_id": tool_call.id,
                }),
            ));
        }
        if decision.requires_approval() {
            events.push(event(
                EventType::ToolCallPending,
                &ctx.run_id,
                json!({
                    "tool_call_id": tool_call.id,
                    "tool_name": tool_call.name,
                    "tool_input": Value::Object(tool_call.arguments.clone()),
                    "requires_approval": true,
                    "approval_token": decision.approval_token,
                    "reason": decision.reason,
                }),
            ));
            let mut outcome = DispatchOutcome::new(tool_call.clone(), false, "", false);
            outcome.approval_required = true;
            outcome.approval_token = decision.approval_token.clone();
            return Ok(outcome);
        }
        if decision.denied() {
            let reason = if decision.reason.is_empty() {
                "blocked by policy".to_owned()
            } else {
                decision.reason.clone()
            };
            let mut extra = Map::new();
            extra.insert("stage".into(), Value::from(decision.stage.as_str()));
            return self
                .fail(
                    cx,
                    tool_call,
                    &ctx,
                    Failure {
                        kind: DispatchErrorKind::Permission,
                        message: reason,
                        duration_ms: 0,
                        replay_extra: Some(extra),
                    },
                    events,
                )
                .await;
        }
        let final_args = decision
            .modified_input
            .clone()
            .unwrap_or_else(|| tool_call.arguments.clone());

        // ── The tool's declared preconditions.
        let preconditions = if self.rc.tool_preconditions_enabled {
            tool.definition(cx).ok().and_then(|d| {
                d.preconditions
                    .filter(|p| !p.is_empty())
                    .map(|p| (p, d.path_fields))
            })
        } else {
            None
        };
        if let Some((list, _)) = &preconditions {
            let satisfied: HashSet<String> = ctx
                .run_state
                .as_ref()
                .map(|s| s.with(|d| d.satisfied_preconditions.iter().cloned().collect()))
                .unwrap_or_default();
            if let Some(reason) = check_preconditions(list, &final_args, &satisfied) {
                let mut extra = Map::new();
                extra.insert("precondition_denial".into(), Value::from(reason.clone()));
                return self
                    .fail(
                        cx,
                        tool_call,
                        &ctx,
                        Failure {
                            kind: DispatchErrorKind::Permission,
                            message: format!("[PRECONDITION NOT MET: {reason}]"),
                            duration_ms: 0,
                            replay_extra: Some(extra),
                        },
                        events,
                    )
                    .await;
            }
        }

        // ── Step 5: the timed invocation.
        let effective_timeout =
            resolve_tool_timeout_seconds(cx, tool.as_ref(), args.timeout_seconds)?;
        let cancel_event = ctx
            .run_state
            .as_ref()
            .and_then(|s| s.with(|d| d.cancel_event.clone()));
        if let Some(cancel) = &cancel_event {
            if cancel.is_set(cx)? {
                tracing::warn!(
                    target: LOGGER,
                    "DIAG tool_dispatch.cancelled_pre_dispatch tool={} run={} — cancel set before invoke; not starting the tool",
                    tool_call.name,
                    ctx.run_id
                );
                return Err(PortError::cancelled().into());
            }
            return Err(TurnError::unbuilt(
                AREA,
                "a tool invocation raced against the run's cancel event",
            ));
        }
        if let Some(on_start) = args.on_dispatch_start {
            on_start.await?;
        }
        if let Some(lifecycle) = &self.lifecycle
            && !lifecycle
                .registrations(cx, Some(&HookEvent::ToolExecute))?
                .is_empty()
        {
            return Err(TurnError::unbuilt(
                AREA,
                "the tool_execute around-chain of the lifecycle registry",
            ));
        }
        let started = self.timer.now();
        let invoke = tool.invoke(cx, ctx.clone(), final_args.clone());
        let timed = if effective_timeout > 0.0 {
            timeout_task(
                self.timer.as_ref().as_ref(),
                Duration::from_secs_f64(effective_timeout),
                invoke,
            )
            .await
        } else {
            Timed::Elapsed
        };
        let duration_ms = self.elapsed_ms(started);
        let raised_timeout =
            matches!(&timed, Timed::Done(Err(e)) if e.is_instance("builtins.TimeoutError"));
        let tool_result = match timed {
            Timed::Elapsed => None,
            Timed::Done(Ok(result)) => Some(result),
            Timed::Done(Err(_)) if raised_timeout => None,
            Timed::Done(Err(err)) => {
                if matches!(err, PortError::Cancelled(_) | PortError::Base(_)) || is_unbuilt(&err) {
                    return Err(err.into());
                }
                if err.is_instance("protocore.contracts.tools.ToolPolicyDenied") {
                    let message = err.raised().message();
                    let reason = if message.is_empty() {
                        "tool policy denied".to_owned()
                    } else {
                        message.to_owned()
                    };
                    return self
                        .fail(
                            cx,
                            tool_call,
                            &ctx,
                            Failure {
                                kind: DispatchErrorKind::Permission,
                                message: reason,
                                duration_ms,
                                replay_extra: None,
                            },
                            events,
                        )
                        .await;
                }
                if err.is_instance("protocore.tools.ask_user.AskUserPauseRequested") {
                    return Err(TurnError::unbuilt(
                        AREA,
                        "AskUserPauseRequested raised by a tool in the native dispatcher",
                    ));
                }
                let mut msg = format!(
                    "tool {} execution failed: {}",
                    str_repr(&tool_call.name),
                    err.raised().message()
                );
                if [
                    "builtins.TypeError",
                    "builtins.ValueError",
                    "builtins.KeyError",
                ]
                .iter()
                .any(|c| err.is_instance(c))
                {
                    msg.push_str(&unseen_signature);
                }
                tracing::warn!(
                    target: LOGGER,
                    "tool dispatch raised for tool={} call_id={}",
                    tool_call.name,
                    tool_call.id
                );
                return self
                    .fail(
                        cx,
                        tool_call,
                        &ctx,
                        Failure {
                            kind: DispatchErrorKind::Execution,
                            message: msg,
                            duration_ms,
                            replay_extra: None,
                        },
                        events,
                    )
                    .await;
            }
        };
        let Some(tool_result) = tool_result else {
            let msg = format!(
                "tool {} timed out after {}s",
                str_repr(&tool_call.name),
                timeout_label(effective_timeout)
            );
            return self
                .fail(
                    cx,
                    tool_call,
                    &ctx,
                    Failure {
                        kind: DispatchErrorKind::Timeout,
                        message: msg,
                        duration_ms,
                        replay_extra: None,
                    },
                    events,
                )
                .await;
        };

        let mut success = !tool_result.is_error;
        let mut canonical_content = tool_result.content.clone();
        let mut content = tool_result.model_content().to_owned();
        let mut replay_message = tool_result.content.clone();
        let mut ui_payload = tool_result.ui_payload.clone();
        let mut images: Vec<ToolResultImage> = tool_result.images.clone();
        let mut canonical_ref = tool_result.canonical_ref.clone();
        let result_path = tool_result.path.clone();
        let result_metadata = tool_result.metadata.clone();
        if success && !tool_result.evidence_records.is_empty() {
            // A tool with a producer binding is refused above, so the
            // records have no producer to be admitted under.
            success = false;
            content = "tool evidence rejected: registered tool has no evidence producer binding"
                .to_owned();
            canonical_content = content.clone();
            ui_payload = None;
            images = Vec::new();
            canonical_ref = None;
        }
        let soft_error_kind = if !success {
            let count_as_error = metadata_flag(
                &result_metadata,
                TOOL_RESULT_COUNT_AS_ERROR_METADATA_KEY,
                true,
            );
            let cap_eligible = metadata_flag(
                &result_metadata,
                TOOL_RESULT_CONSECUTIVE_CAP_ELIGIBLE_METADATA_KEY,
                true,
            );
            if count_as_error && !unseen_signature.is_empty() {
                content.push_str(&unseen_signature);
                replay_message.push_str(&unseen_signature);
            }
            if count_as_error {
                self.record_tool_error(&ctx)?;
            }
            if cap_eligible {
                let (kind, msg) = self.apply_consecutive_error_cap(
                    cx,
                    ctx.run_state.as_ref(),
                    &ctx.run_id,
                    &tool_call.name,
                    DispatchErrorKind::Execution,
                    &content,
                )?;
                content = msg;
                Some(kind)
            } else {
                Some(DispatchErrorKind::Execution)
            }
        } else {
            Self::reset_consecutive_error_streak(ctx.run_state.as_ref());
            // `_record_precondition_satisfaction`.
            if self.rc.tool_preconditions_enabled
                && let Some(state) = &ctx.run_state
            {
                let path_fields = tool.definition(cx).ok().and_then(|d| d.path_fields);
                state.with(|d| {
                    let mut satisfied: HashSet<String> =
                        d.satisfied_preconditions.iter().cloned().collect();
                    record_satisfaction(
                        &tool_call.name,
                        &final_args,
                        &mut satisfied,
                        path_fields.as_deref(),
                    );
                    d.satisfied_preconditions = satisfied.into_iter().collect();
                });
            }
            None
        };

        // ── Step 7: the PostToolUse hook.
        let (hooked, post_modified, fired) = self
            .post_tool_use(
                cx,
                tool_call,
                &ctx,
                content,
                if success { None } else { soft_error_kind },
                duration_ms,
            )
            .await?;
        content = hooked;
        events.extend(fired);
        if post_modified {
            canonical_content = content.clone();
            canonical_ref = None;
            ui_payload = None;
            images = Vec::new();
        }

        let mut outcome_metadata: Option<Map<String, Value>> =
            (!result_metadata.is_empty()).then(|| result_metadata.clone());
        if tool.untrusted(cx)? {
            let mut m = outcome_metadata.unwrap_or_default();
            m.insert(TOOL_OUTPUT_UNTRUSTED_METADATA_KEY.into(), Value::Bool(true));
            outcome_metadata = Some(m);
        }
        let mut outcome_replay_message = None;
        if !success {
            let extra = post_modified.then(|| {
                let mut e = Map::new();
                e.insert(
                    DISPATCH_POST_TOOL_OUTPUT_MODIFIED_METADATA_KEY.into(),
                    Value::Bool(true),
                );
                e
            });
            if post_modified {
                outcome_replay_message =
                    Some(std::mem::replace(&mut replay_message, content.clone()));
            }
            let mut m = result_metadata.clone();
            m.extend(dispatch_replay_metadata(
                DispatchErrorKind::Execution,
                &replay_message,
                extra,
            ));
            outcome_metadata = Some(m);
        }

        images = self.store_inline_images(cx, images, &ctx).await?;

        // ── Step 6: the result event.
        let mut payload = Map::new();
        payload.insert("tool_call_id".into(), Value::from(tool_call.id.clone()));
        payload.insert("success".into(), Value::Bool(success));
        payload.insert("is_error".into(), Value::Bool(!success));
        payload.insert("duration_ms".into(), Value::from(duration_ms));
        payload.insert(
            "content_blocks".into(),
            json!([{"type": "text", "text": content}]),
        );
        if let Some(ui) = ui_payload.as_ref().filter(|u| !u.is_empty()) {
            payload.insert("ui_payload".into(), Value::Object(ui.clone()));
        }
        if !images.is_empty() {
            payload.insert(
                "images".into(),
                Value::Array(
                    images
                        .iter()
                        .map(|i| Value::Object(i.event_entry()))
                        .collect(),
                ),
            );
        }
        if let Some(r) = canonical_ref.as_ref().filter(|r| !r.is_empty()) {
            payload.insert("canonical_ref".into(), Value::from(r.clone()));
        }
        if let Some(p) = result_path.as_ref().filter(|p| !p.is_empty()) {
            payload.insert("path".into(), Value::from(p.clone()));
        }
        if let Some(m) = outcome_metadata.as_ref().filter(|m| !m.is_empty()) {
            payload.insert("metadata".into(), Value::Object(m.clone()));
        }
        events.push(TurnEvent::new(
            EventType::ToolResult,
            ctx.run_id.clone(),
            payload,
        ));

        let mut outcome =
            DispatchOutcome::new(tool_call.clone(), success, content.clone(), !success);
        outcome.error_kind = if success { None } else { soft_error_kind };
        outcome.duration_ms = duration_ms;
        outcome.metadata = outcome_metadata;
        outcome.canonical_content = (canonical_content != content).then_some(canonical_content);
        outcome.ui_payload = ui_payload;
        outcome.canonical_ref = canonical_ref;
        outcome.path = result_path;
        outcome.images = images;
        outcome.replay_message = outcome_replay_message;
        Ok(outcome)
    }

    /// `_store_inline_images(images, ctx)`.
    async fn store_inline_images(
        &self,
        cx: &CallCx,
        images: Vec<ToolResultImage>,
        ctx: &ToolContext,
    ) -> Result<Vec<ToolResultImage>, TurnError> {
        let Some(store) = &self.blob_store else {
            return Ok(images);
        };
        if !images.iter().any(|i| i.data.is_some()) {
            return Ok(images);
        }
        let mut stored = Vec::with_capacity(images.len());
        for image in images {
            let Some(data) = image.data.clone() else {
                stored.push(image);
                continue;
            };
            let mut metadata = Map::new();
            metadata.insert("label".into(), Value::from("tool_result_image"));
            match store
                .put(cx, &ctx.tenant_id, data, &image.mime_type, Some(metadata))
                .await
            {
                Ok(blob) => {
                    let mut moved = image;
                    moved.blob_ref = Some(blob.reference);
                    moved.data = None;
                    stored.push(moved);
                }
                Err(PortError::Exception(raised))
                    if !raised.is_instance("protocore._rs.UnbuiltError") =>
                {
                    tracing::warn!(
                        target: LOGGER,
                        "tool image could not be stored run={} error={}",
                        ctx.run_id,
                        raised.classes().first().map(|c| c.rsplit('.').next().unwrap_or(c)).unwrap_or("Exception")
                    );
                    stored.push(image);
                }
                Err(other) => return Err(other.into()),
            }
        }
        Ok(stored)
    }
}

/// `str.casefold()` for the names a registry holds.
fn casefold(text: &str) -> String {
    text.chars()
        .flat_map(|c| match c {
            'ß' => "ss".chars().collect::<Vec<_>>(),
            c => c.to_lowercase().collect(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalisation_collapses_what_a_retry_varies() {
        assert_eq!(
            normalize_error_text("open '/tmp/a.txt' failed at https://x.example/y after 30  tries"),
            "open <quoted> failed at <url> after <n> tries"
        );
        assert_eq!(
            normalize_error_text("tool 'Read' timed out after 90s"),
            "tool <quoted> timed out after <n>s"
        );
    }

    #[test]
    fn nesting_is_measured_in_containers() {
        let shallow = json!({"a": [1, 2]});
        assert!(!nesting_exceeds(&shallow, 2));
        assert!(nesting_exceeds(&shallow, 1));
        assert!(!nesting_exceeds(&json!(3), 0));
    }

    #[test]
    fn only_a_real_count_coerces() {
        assert_eq!(coerce_non_negative_int(Some(&json!(true))), None);
        assert_eq!(coerce_non_negative_int(Some(&json!(1500))), Some(1500));
        assert_eq!(coerce_non_negative_int(Some(&json!(-1))), None);
        assert_eq!(coerce_non_negative_int(Some(&json!("12"))), Some(12));
        assert_eq!(coerce_non_negative_int(None), None);
    }

    #[test]
    fn replay_metadata_names_the_failure() {
        let m = dispatch_replay_metadata(DispatchErrorKind::Timeout, "slow", None);
        assert_eq!(m[DISPATCH_REPLAY_ERROR_KIND_METADATA_KEY], json!("timeout"));
        assert_eq!(m[DISPATCH_REPLAY_ERROR_MESSAGE_METADATA_KEY], json!("slow"));
    }

    #[test]
    fn the_schema_error_is_seen_in_either_wording() {
        assert!(is_string_type_error(
            "[{'type': 'string_type', 'loc': ('content',)}]"
        ));
        assert!(is_string_type_error("[{'type':'missing'}]"));
        assert!(!is_string_type_error(""));
    }

    #[test]
    fn a_contract_name_gets_the_inline_hint() {
        assert!(CONTRACT_HALLUCINATION_RE.is_match("finalization_contract"));
        assert!(!CONTRACT_HALLUCINATION_RE.is_match("Finalization_contract"));
        assert!(contract_hallucination_hint("finalization_contract", true).contains("`Finalize`"));
    }
}
