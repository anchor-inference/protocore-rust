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

use crate::runtime::text_analysis::pyre::Regex;
use futures::future::BoxFuture;
use serde_json::{Map, Value, json};

use super::near_names::get_close_matches;
use super::outcome::{DispatchErrorKind, DispatchOutcome};
use crate::contracts::evidence::{EvidenceProducerBinding, EvidenceRecord};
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
use crate::ports::stores::{BlobStore, RunToolErrorCounter};
use crate::ports::tools::{Tool, ToolRegistry};
use crate::prompts::str_repr;
use crate::runtime::events::envelope::TurnEvent;
use crate::runtime::events::types::EventType;
use crate::runtime::query_engine::TurnError;
use crate::runtime::tool_permission::{
    CheckArgs, DisabledRefusalTexts, DisabledWording, PermissionStage, ToolPermissionDecision,
    ToolPermissionGate,
};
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

/// `STRUCTURED_ERROR_FINALIZATION_RECOMMENDED_KEY`.
pub const STRUCTURED_ERROR_FINALIZATION_RECOMMENDED_KEY: &str = "finalization_recommended";
/// `STRUCTURED_ERROR_REASON_KEY`.
pub const STRUCTURED_ERROR_REASON_KEY: &str = "reason";
/// `TOOL_CALL_SOFT_CAP_METADATA_KEY`.
pub const TOOL_CALL_SOFT_CAP_METADATA_KEY: &str = "tool_call_soft_cap";
/// `TOOL_CALL_SOFT_CAP_WARNINGS_METADATA_KEY`.
pub const TOOL_CALL_SOFT_CAP_WARNINGS_METADATA_KEY: &str = "tool_call_soft_cap_warnings";

/// `_DEFAULT_CONSECUTIVE_ERROR_CAP`.
pub const DEFAULT_CONSECUTIVE_ERROR_CAP: i64 = 4;
/// `_TRANSPORT_DOWN_CANONICAL_SUFFIX`.
pub const TRANSPORT_DOWN_CANONICAL_SUFFIX: &str = ":TRANSPORT_DOWN";
/// `_DEFAULT_TRANSPORT_DOWN_THRESHOLD`.
pub const DEFAULT_TRANSPORT_DOWN_THRESHOLD: i64 = 3;
/// `_STRING_TYPE_CANONICAL_MARKER`.
pub const STRING_TYPE_CANONICAL_MARKER: &str = "string_type";
/// `_DEFAULT_STRING_TYPE_TERMINAL_CAP`.
pub const DEFAULT_STRING_TYPE_TERMINAL_CAP: i64 = 3;
/// `_UNKNOWN_TOOL_SUGGESTIONS`.
pub const UNKNOWN_TOOL_SUGGESTIONS: usize = 3;
/// The class a host's tool raises in the port for a value that is not a
/// `ToolResult`, its message the value's type name.
pub const NON_TOOL_RESULT_CLASS: &str = "protocore._rs.NonToolResultShape";
const NEAR_NAME_CUTOFF: f64 = 0.6;
const MAX_DATA_NESTING_DEPTH_FALLBACK: i64 = crate::constants::MAX_DATA_NESTING_DEPTH as i64;

/// One normalisation pattern of the module: its name in the reference,
/// the pattern text as the reference compiles it, and whether it is
/// compiled with `re.IGNORECASE`. The crate compiles the same text (with
/// `(?i)` for the flag); the binding hands the host `re.compile` of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ModulePattern {
    /// The pattern's name in the reference.
    pub name: &'static str,
    /// The pattern, as the reference writes it.
    pub pattern: &'static str,
    /// Whether it is compiled case-insensitively.
    pub ignore_case: bool,
}

impl ModulePattern {
    const fn new(name: &'static str, pattern: &'static str, ignore_case: bool) -> Self {
        Self {
            name,
            pattern,
            ignore_case,
        }
    }

    /// The pattern as Python's `re` matches it (`pyre`: its `\s` and its
    /// case folding).
    fn compile(&self) -> Regex {
        crate::runtime::text_analysis::pyre::compile(self.pattern, self.ignore_case)
            .expect("a pattern of the module")
    }
}

/// A UUID.
pub const UUID_PATTERN: ModulePattern = ModulePattern::new(
    "_UUID_RE",
    r"\b[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\b",
    false,
);
/// A run of 16 or more hex digits.
pub const HEX_TOKEN_PATTERN: ModulePattern =
    ModulePattern::new("_HEX_TOKEN_RE", r"\b[0-9a-fA-F]{16,}\b", false);
/// A whole number.
pub const NUMBER_PATTERN: ModulePattern = ModulePattern::new("_NUMBER_RE", r"\b\d+\b", false);
/// A timeout's duration in an error message.
pub const TIMEOUT_DURATION_PATTERN: ModulePattern =
    ModulePattern::new("_TIMEOUT_DURATION_RE", r"timed out after \d+s", false);
/// A shell's "command not found".
pub const SHELL_CMD_MISSING_PATTERN: ModulePattern =
    ModulePattern::new("_SHELL_CMD_MISSING_PATTERNS", r"command not found", true);
/// A string-type validation error of an argument.
pub const STRING_TYPE_VALIDATION_PATTERN: ModulePattern = ModulePattern::new(
    "_STRING_TYPE_VALIDATION_PATTERN",
    r"'type'\s*:\s*'(?:string_type|missing)'",
    false,
);
/// A quoted string.
pub const QUOTED_PATTERN: ModulePattern =
    ModulePattern::new("_QUOTED_REGEX", r#"'[^']*'|\"[^\"]*\"|`[^`]*`"#, false);
/// A file path.
pub const FILE_PATH_PATTERN: ModulePattern =
    ModulePattern::new("_FILE_PATH_REGEX", r"(?:/[a-zA-Z0-9_.-]+)+", false);
/// A URL. The match stops at a quote character: a URL inside a quoted value
/// must leave the closing quote in place, or the quote pairing of the text
/// after it shifts and a later value is no longer recognised as quoted.
pub const ERROR_URL_PATTERN: ModulePattern = ModulePattern::new(
    "_ERROR_URL_PATTERN",
    r#"\b[a-z][a-z0-9+.-]*://[^\s'\"`]+"#,
    true,
);
/// A made-up `*_contract` name.
pub const CONTRACT_HALLUCINATION_PATTERN: ModulePattern =
    ModulePattern::new("_CONTRACT_HALLUCINATION", r"^[a-z_]+_contract$", false);

/// Every pattern the module binds at its top level, in the reference's order.
pub const MODULE_PATTERNS: [ModulePattern; 10] = [
    UUID_PATTERN,
    HEX_TOKEN_PATTERN,
    NUMBER_PATTERN,
    TIMEOUT_DURATION_PATTERN,
    SHELL_CMD_MISSING_PATTERN,
    STRING_TYPE_VALIDATION_PATTERN,
    QUOTED_PATTERN,
    FILE_PATH_PATTERN,
    ERROR_URL_PATTERN,
    CONTRACT_HALLUCINATION_PATTERN,
];

static UUID_RE: LazyLock<Regex> = LazyLock::new(|| UUID_PATTERN.compile());
static HEX_TOKEN_RE: LazyLock<Regex> = LazyLock::new(|| HEX_TOKEN_PATTERN.compile());
static NUMBER_RE: LazyLock<Regex> = LazyLock::new(|| NUMBER_PATTERN.compile());
static TIMEOUT_DURATION_RE: LazyLock<Regex> = LazyLock::new(|| TIMEOUT_DURATION_PATTERN.compile());
static SHELL_CMD_MISSING_RE: LazyLock<Regex> =
    LazyLock::new(|| SHELL_CMD_MISSING_PATTERN.compile());
static STRING_TYPE_RE: LazyLock<Regex> = LazyLock::new(|| STRING_TYPE_VALIDATION_PATTERN.compile());
static QUOTED_RE: LazyLock<Regex> = LazyLock::new(|| QUOTED_PATTERN.compile());
static FILE_PATH_RE: LazyLock<Regex> = LazyLock::new(|| FILE_PATH_PATTERN.compile());
static ERROR_URL_RE: LazyLock<Regex> = LazyLock::new(|| ERROR_URL_PATTERN.compile());
static WHITESPACE_RE: LazyLock<Regex> =
    LazyLock::new(|| crate::runtime::text_analysis::pyre::compile(r"\s+", false).expect("ws"));
static CONTRACT_HALLUCINATION_RE: LazyLock<Regex> =
    LazyLock::new(|| CONTRACT_HALLUCINATION_PATTERN.compile());

/// The wheel's `UnbuiltError`: never isolated as a failure of the host.
/// `asyncio.wait_for(tool.invoke(ctx, final_args), timeout=...)`, timed
/// once. A host's tool is timed by the host's loop
/// ([`Tool::invoke_within`]): its `wait_for` cancels the call once at the
/// deadline and waits for it to wind down, and a second, native timer on
/// the same deadline would deliver a second cancellation into that wind-down.
/// Any other tool is timed natively.
fn timed_invocation<'a>(
    timer: &dyn Timer,
    tool: &'a dyn Tool,
    cx: &CallCx,
    ctx: &ToolContext,
    final_args: &Map<String, Value>,
    effective_timeout: f64,
) -> TimedInvocation<'a> {
    match tool.invoke_within(cx, ctx.clone(), final_args.clone(), effective_timeout) {
        Some(host_timed) => TimedInvocation::Host(host_timed),
        None => TimedInvocation::Native(timeout_task(
            timer,
            crate::exec::clock::seconds(effective_timeout),
            tool.invoke(cx, ctx.clone(), final_args.clone()),
        )),
    }
}

/// The invocation [`timed_invocation`] made.
enum TimedInvocation<'a> {
    Host(crate::ports::PortFuture<'a, crate::contracts::types::ToolResult>),
    Native(
        crate::exec::timeout::TimeoutTask<
            crate::ports::PortFuture<'a, crate::contracts::types::ToolResult>,
        >,
    ),
}

impl std::future::Future for TimedInvocation<'_> {
    type Output = Timed<Result<crate::contracts::types::ToolResult, PortError>>;

    fn poll(
        self: std::pin::Pin<&mut Self>,
        task: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        match self.get_mut() {
            TimedInvocation::Host(call) => call.as_mut().poll(task).map(Timed::Done),
            TimedInvocation::Native(timed) => std::pin::Pin::new(timed).poll(task),
        }
    }
}

impl crate::exec::cancel::Interruptible for TimedInvocation<'_> {
    fn interrupt(self: std::pin::Pin<&mut Self>) {
        match self.get_mut() {
            TimedInvocation::Host(call) => call.as_mut().interrupt(),
            TimedInvocation::Native(timed) => std::pin::Pin::new(timed).interrupt(),
        }
    }
}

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

/// `_invoke_tool_raced_with_cancel(*, tool, ctx, final_args,
/// effective_timeout, cancel_event)`: the timed invocation against the run's
/// cancel event. The event first: the invocation is interrupted, drained for
/// at most `drain_seconds` (`_tool_cancel_drain_seconds(ctx)`), and the call
/// raises `ToolDispatchCancelled`; an event already set never starts the
/// tool.
#[allow(
    clippy::too_many_arguments,
    reason = "the reference's keyword arguments"
)]
pub async fn invoke_tool_raced_with_cancel(
    timer: &dyn Timer,
    cx: &CallCx,
    tool: &dyn Tool,
    tool_name: &str,
    ctx: &ToolContext,
    final_args: &Map<String, Value>,
    effective_timeout: f64,
    cancel: &dyn crate::ports::drive::CancelEventPort,
    drain_seconds: f64,
) -> Result<Timed<Result<crate::contracts::types::ToolResult, PortError>>, TurnError> {
    use crate::exec::cancel::Interruptible;
    use std::future::Future;
    use std::task::Poll;

    if cancel.is_set(cx)? {
        tracing::warn!(
            target: LOGGER,
            "DIAG tool_dispatch.cancelled_before_invoke tool={tool_name} run={} — cancel already set; not starting the tool",
            ctx.run_id
        );
        return Err(tool_dispatch_cancelled(&ctx.run_id).into());
    }
    if effective_timeout <= 0.0 {
        return Ok(Timed::Elapsed);
    }
    // `tool_task = asyncio.ensure_future(...)`: the tool runs as a task
    // of its own, so the race below sees the cancel event while it runs.
    let mut timed = std::pin::pin!(crate::exec::join::Branch::task(timed_invocation(
        timer,
        tool,
        cx,
        ctx,
        final_args,
        effective_timeout,
    )));
    let mut waiter = cancel.wait(cx);
    // `asyncio.wait({tool_task, cancel_task}, FIRST_COMPLETED)`: the
    // tool's result wins a tie.
    let first = std::future::poll_fn(|task_cx| {
        if let Poll::Ready(out) = timed.as_mut().poll(task_cx) {
            return Poll::Ready(Some(out));
        }
        match waiter.as_mut().poll(task_cx) {
            Poll::Ready(_) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    })
    .await;
    if let Some(out) = first {
        // The watcher is cancelled and awaited (`cancel_task.cancel()`,
        // then `await cancel_task` with its `CancelledError`
        // suppressed): a call into the host is never left behind
        // half-way.
        waiter.as_mut().interrupt();
        let _ = waiter.as_mut().await;
        return Ok(out);
    }
    drop(waiter);
    if !cancel.is_set(cx)? {
        // A watcher that ended without the event set: the tool goes on.
        return Ok(timed.await);
    }
    timed.as_mut().interrupt();
    let drain = crate::exec::clock::sleep(timer, crate::exec::clock::seconds(drain_seconds));
    let mut drain = std::pin::pin!(drain);
    std::future::poll_fn(|task_cx| {
        if timed.as_mut().poll(task_cx).is_ready() || drain.as_mut().poll(task_cx).is_ready() {
            return Poll::Ready(());
        }
        Poll::Pending
    })
    .await;
    tracing::warn!(
        target: LOGGER,
        "DIAG tool_dispatch.cancelled_in_flight tool={tool_name} run={} — run cancel raced the in-flight tool task; raising cancelled",
        ctx.run_id
    );
    Err(tool_dispatch_cancelled(&ctx.run_id).into())
}

/// What `_unseen_tool_signature` appends to a failure for a tool whose
/// line (`tool_line(tool.definition)`) the model was never shown.
pub fn unseen_tool_text(line: &str) -> String {
    format!(
        "\nThis tool was not in your tool list, so it was called without its parameters; it is \
         loaded now. It takes: {line}"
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

/// `_TOOL_CANCEL_DRAIN_FALLBACK_SECONDS`.
pub const TOOL_CANCEL_DRAIN_FALLBACK_SECONDS: f64 = 2.0;

/// What `_run_constants(ctx)` holds for the dispatcher, read the way each
/// `_resolve_*` helper reads it: `None` is a field the constants do not
/// carry (or one `int()` / `float()` refuses).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RawDispatchConstants {
    /// `bool(getattr(rc, "agent_finalize_tool_as_terminal", False))`.
    pub agent_finalize_tool_as_terminal: bool,
    /// `max_data_nesting_depth` when it is an `int` and not a `bool`.
    pub max_data_nesting_depth: Option<i64>,
    /// `int(rc.tool_dispatch_consecutive_error_cap)`.
    pub tool_dispatch_consecutive_error_cap: Option<i64>,
    /// `int(rc.sandbox_down_system_message_threshold)`.
    pub sandbox_down_system_message_threshold: Option<i64>,
    /// `int(rc.tool_dispatch_string_type_terminal_cap)`.
    pub tool_dispatch_string_type_terminal_cap: Option<i64>,
    /// `bool(getattr(rc, "tool_preconditions_enabled", True))`.
    pub tool_preconditions_enabled: bool,
    /// `tool_cancel_drain_seconds` when it is an `int` or a `float`.
    pub tool_cancel_drain_seconds: Option<f64>,
}

/// The run constants one dispatch reads (`_run_constants(ctx)` and the
/// `_resolve_*` helpers over it), resolved once per call.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct DispatchConstants {
    /// Whether the finalize tool ends the run.
    pub agent_finalize_tool_as_terminal: bool,
    /// The deepest nesting of arguments accepted.
    pub max_data_nesting_depth: i64,
    /// How many errors in a row of one tool trip its circuit breaker.
    pub consecutive_error_cap: i64,
    /// How many transport failures in a row count as the transport being down.
    pub transport_down_threshold: i64,
    /// How many string-type argument errors in a row end the calls of a tool.
    pub string_type_terminal_cap: i64,
    /// Whether tool preconditions are checked.
    pub tool_preconditions_enabled: bool,
    /// How long a cancelled call is given to finish, in seconds.
    pub tool_cancel_drain_seconds: f64,
}

impl DispatchConstants {
    /// A run that carries no constants: every helper's own fallback.
    pub fn without_run_constants() -> Self {
        Self {
            agent_finalize_tool_as_terminal: false,
            max_data_nesting_depth: MAX_DATA_NESTING_DEPTH_FALLBACK,
            consecutive_error_cap: DEFAULT_CONSECUTIVE_ERROR_CAP,
            transport_down_threshold: DEFAULT_TRANSPORT_DOWN_THRESHOLD,
            string_type_terminal_cap: DEFAULT_STRING_TYPE_TERMINAL_CAP,
            tool_preconditions_enabled: true,
            tool_cancel_drain_seconds: TOOL_CANCEL_DRAIN_FALLBACK_SECONDS,
        }
    }

    /// The helpers over constants the run carries.
    pub fn resolve(raw: RawDispatchConstants) -> Self {
        let at_least = |value: Option<i64>, floor: i64, default: i64| match value {
            Some(v) if v >= floor => v,
            _ => default,
        };
        Self {
            agent_finalize_tool_as_terminal: raw.agent_finalize_tool_as_terminal,
            max_data_nesting_depth: match raw.max_data_nesting_depth {
                Some(v) if v > 0 => v,
                _ => MAX_DATA_NESTING_DEPTH_FALLBACK,
            },
            consecutive_error_cap: at_least(
                raw.tool_dispatch_consecutive_error_cap,
                2,
                DEFAULT_CONSECUTIVE_ERROR_CAP,
            ),
            transport_down_threshold: at_least(
                raw.sandbox_down_system_message_threshold,
                1,
                DEFAULT_TRANSPORT_DOWN_THRESHOLD,
            ),
            string_type_terminal_cap: at_least(
                raw.tool_dispatch_string_type_terminal_cap,
                2,
                DEFAULT_STRING_TYPE_TERMINAL_CAP,
            ),
            tool_preconditions_enabled: raw.tool_preconditions_enabled,
            tool_cancel_drain_seconds: match raw.tool_cancel_drain_seconds {
                Some(v) if v > 0.0 => v,
                _ => TOOL_CANCEL_DRAIN_FALLBACK_SECONDS,
            },
        }
    }

    /// The crate's own constants as the run's.
    pub fn of(rc: &LoopConstants) -> Self {
        Self::resolve(RawDispatchConstants {
            agent_finalize_tool_as_terminal: rc.agent_finalize_tool_as_terminal,
            max_data_nesting_depth: Some(rc.max_data_nesting_depth),
            tool_dispatch_consecutive_error_cap: Some(rc.tool_dispatch_consecutive_error_cap),
            sandbox_down_system_message_threshold: Some(rc.sandbox_down_system_message_threshold),
            tool_dispatch_string_type_terminal_cap: Some(rc.tool_dispatch_string_type_terminal_cap),
            tool_preconditions_enabled: rc.tool_preconditions_enabled,
            tool_cancel_drain_seconds: Some(rc.tool_cancel_drain_seconds),
        })
    }
}

/// `ToolDispatchCancelled`: the run's cancel event stopped a dispatch.
pub fn tool_dispatch_cancelled(run_id: &str) -> PortError {
    PortError::Cancelled(crate::ports::Raised::new(
        [
            "protocore.runtime.tool_dispatch.ToolDispatchCancelled",
            "asyncio.exceptions.CancelledError",
            "builtins.BaseException",
        ],
        format!("tool dispatch cancelled for run {}", str_repr(run_id)),
    ))
}

/// What the dispatcher reads off an exception a tool raised: attributes of
/// the host's own object, which only the host can read.
pub trait RaisedReader: Send + Sync {
    /// `getattr(exc, "structured_error", None)` when it is a `dict`.
    fn structured_error(&self, raised: &crate::ports::Raised) -> Option<Map<String, Value>>;
    /// `pause.payload.model_dump()` of an `AskUserPauseRequested`.
    fn ask_user_payload(
        &self,
        raised: &crate::ports::Raised,
    ) -> Result<Option<Map<String, Value>>, PortError>;
    /// `dict(pause.payload)` of an `ExternalCallPauseRequested`.
    fn external_call_payload(
        &self,
        raised: &crate::ports::Raised,
    ) -> Result<Option<Map<String, Value>>, PortError>;
}

static RAISED_READER: std::sync::OnceLock<Arc<dyn RaisedReader>> = std::sync::OnceLock::new();

/// The class a tool raises when the executor it handed the call to went
/// away (`protocore.contracts.tools.ExternalCallPauseRequested`).
pub const EXTERNAL_CALL_PAUSE_CLASS: &str = "protocore.contracts.tools.ExternalCallPauseRequested";

/// The host's reader of raised exceptions, installed once by the host.
pub fn install_raised_reader(reader: Arc<dyn RaisedReader>) {
    let _ = RAISED_READER.set(reader);
}

fn raised_reader() -> Option<&'static Arc<dyn RaisedReader>> {
    RAISED_READER.get()
}

/// The dispatcher's `tool_error_counter`.
#[derive(Clone)]
#[non_exhaustive]
pub enum ErrorCounter {
    /// The turn's dispatcher: the counter of the run's state
    /// (`tool_error_counter=engine.run_state.tool_error_counter`).
    OfRunState,
    /// The counter the dispatcher was built with.
    Given(Option<Arc<dyn RunToolErrorCounter>>),
}

/// What `self._gate.check(...)` is to the dispatcher: the crate's gate, or
/// the object a host handed in.
pub trait DispatchGate: Send + Sync {
    /// The permission decision on calling `tool` with `arguments`.
    fn check<'a>(
        &'a self,
        cx: &'a CallCx,
        tool: &'a Arc<dyn Tool>,
        arguments: &'a Map<String, Value>,
        ctx: &'a ToolContext,
        args: CheckArgs<'a>,
    ) -> BoxFuture<'a, Result<ToolPermissionDecision, PortError>>;
}

impl DispatchGate for ToolPermissionGate {
    fn check<'a>(
        &'a self,
        cx: &'a CallCx,
        tool: &'a Arc<dyn Tool>,
        arguments: &'a Map<String, Value>,
        ctx: &'a ToolContext,
        args: CheckArgs<'a>,
    ) -> BoxFuture<'a, Result<ToolPermissionDecision, PortError>> {
        Box::pin(ToolPermissionGate::check(
            self, cx, tool, arguments, ctx, args,
        ))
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

/// `ToolDispatcher._is_transport_down(message, tool_name, classifier)`.
pub fn is_transport_down(
    cx: &CallCx,
    message: &str,
    tool_name: Option<&str>,
    classifier: Option<&dyn ResilienceClassifier>,
) -> Result<bool, PortError> {
    let Some(classifier) = classifier else {
        return Ok(false);
    };
    match classifier.classify_error_text(cx, message, tool_name) {
        Ok(Some(verdict)) => Ok(TRANSPORT_DOWN_ERROR_CLASSES.contains(&verdict)),
        Ok(None) => Ok(false),
        Err(err) if is_unbuilt(&err) || !matches!(err, PortError::Exception(_)) => Err(err),
        Err(_) => {
            tracing::warn!(
                target: LOGGER,
                "resilience classifier raised on a dispatch error for tool={}; treating the failure as unclassified",
                tool_name.unwrap_or("<unknown>")
            );
            Ok(false)
        }
    }
}

/// `ToolDispatcher._error_signature(kind, message, tool_name=None,
/// roles=EMPTY_TOOL_ROLE_MAP, classifier=None)`.
pub fn error_signature(
    cx: &CallCx,
    kind: DispatchErrorKind,
    message: &str,
    tool_name: Option<&str>,
    roles: &ToolRoleMap,
    classifier: Option<&dyn ResilienceClassifier>,
) -> Result<String, PortError> {
    if is_transport_down(cx, message, tool_name, classifier)? {
        return Ok(format!(
            "{}{TRANSPORT_DOWN_CANONICAL_SUFFIX}",
            tool_name.unwrap_or("unknown")
        ));
    }
    if let Some(name) = tool_name
        && roles.has_role(Some(name), ToolRole::RunsShell)
        && SHELL_CMD_MISSING_RE.is_match(message)
    {
        return Ok(format!("{name}:SHELL_CMD_MISSING"));
    }
    let payload = format!("{}|{}", kind.as_str(), normalize_error_text(message));
    let digest = <sha2::Sha256 as sha2::Digest>::digest(payload.as_bytes());
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    Ok(hex[..16].to_owned())
}

/// The run-scoped answer to "how was this call started": what
/// `ToolDispatcher.dispatch` takes besides the call.
pub struct DispatchArgs<'a> {
    /// Which tools the run may see.
    pub visibility_policy: &'a ToolVisibilityPolicy,
    /// The tool's timeout, in seconds.
    pub timeout_seconds: i64,
    /// The only tools a subagent may use, for a child run.
    pub subagent_whitelist: Option<&'a [String]>,
    /// Whether the call is made by a child run.
    pub child_run: bool,
    /// The call a person already approved, when this is it.
    pub preapproved_tool_call_id: Option<&'a str>,
    /// `on_dispatch_start`, awaited once past every gate, just before the
    /// tool is invoked; a future is lazy, so one never reached never runs.
    pub on_dispatch_start: Option<BoxFuture<'a, Result<(), TurnError>>>,
    /// The run's constants as `ctx.run_state.rc` states them, when the
    /// caller read them there; `None` is the dispatcher's own.
    pub constants: Option<DispatchConstants>,
    /// The wording of the refusal of a tool the run disabled, as
    /// `ctx.run_state.rc` states it, when the caller read it there; `None`
    /// is the dispatcher's own constants'.
    pub disabled_texts: Option<DisabledRefusalTexts>,
    /// Arguments the caller could not hand over as JSON: step 2 refuses
    /// the call with them.
    pub argument_refusal: Option<ArgumentRefusal>,
    /// The caller's own object of `visibility_policy`, which the context
    /// carries to the tool as it was given.
    pub visibility_policy_object: Option<crate::ports::HostValue>,
    /// `admit_evidence(records, producer)`: the private channel into the
    /// run's evidence ledger. `None`: the caller gave none, and a call that
    /// must admit its records now is refused.
    pub admit_evidence: Option<&'a EvidenceAdmitter<'a>>,
}

/// The ledger admission a caller hands the dispatcher.
pub type EvidenceAdmitter<'f> = dyn Fn(&[EvidenceRecord], &EvidenceProducerBinding) -> Result<(), EvidenceRefusal>
    + Send
    + Sync
    + 'f;

/// Why an admission did not take the records.
#[derive(Debug)]
#[non_exhaustive]
pub enum EvidenceRefusal {
    /// `ValueError(message)`: the ledger refused the batch; the call fails
    /// with the message.
    Rejected(String),
    /// Anything else stops the dispatch.
    Turn(TurnError),
}

/// What one invocation of a tool came to: its result or its error, or the
/// time ran out.
type InvokeAnswer = Timed<Result<crate::contracts::types::ToolResult, PortError>>;

/// `_admission_deferred(ctx)` (`tool_dispatch.py:131`): a parallel replay,
/// not this dispatch, admits the call's evidence.
fn admission_deferred(ctx: &ToolContext) -> bool {
    ctx.evidence
        .as_ref()
        .is_some_and(|evidence| evidence.admission_deferred)
}

/// Why a call's arguments never reached the crate.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ArgumentRefusal {
    /// Nested deeper than the run's ceiling.
    TooDeep,
    /// `json.dumps` refused them: its message.
    NotJson(String),
}

/// `ToolDispatcher(registry=..., permission_gate=..., hook_manager=...,
/// tool_error_counter=..., roles=..., resilience_classifier=...,
/// blob_store=...)` over the crate's ports.
pub struct ToolDispatcher {
    /// The tools.
    pub registry: Arc<dyn ToolRegistry>,
    /// The permission gate.
    pub gate: Arc<dyn DispatchGate>,
    /// The hooks, when the host has them.
    pub hooks: Option<Arc<dyn HookManager>>,
    /// The counter of errors per tool.
    pub tool_error_counter: ErrorCounter,
    /// What the host's tools do.
    pub roles: Arc<ToolRoleMap>,
    /// The classifier of transport failures, when the host gives one.
    pub classifier: Option<Arc<dyn ResilienceClassifier>>,
    /// Where large results are stored, when the host gives a store.
    pub blob_store: Option<Arc<dyn BlobStore>>,
    /// The lifecycle middleware, when the host gives one.
    pub lifecycle: Option<Arc<dyn LifecycleRegistry>>,
    /// The run's constants.
    pub rc: Arc<LoopConstants>,
    /// The timer of call timeouts.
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

    /// `_error_signature(kind, message, tool_name, roles, classifier)`.
    pub fn error_signature(
        &self,
        cx: &CallCx,
        kind: DispatchErrorKind,
        message: &str,
        tool_name: &str,
    ) -> Result<String, PortError> {
        error_signature(
            cx,
            kind,
            message,
            Some(tool_name),
            &self.roles,
            self.classifier.as_deref(),
        )
    }

    /// `_apply_consecutive_error_cap(ctx, tool_name, kind, message)`.
    #[allow(
        clippy::too_many_arguments,
        reason = "the reference's arguments and the run's constants"
    )]
    pub fn apply_consecutive_error_cap(
        &self,
        cx: &CallCx,
        constants: &DispatchConstants,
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
        let rc = constants;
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
                if new_count == rc.transport_down_threshold {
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
                rc.transport_down_threshold
            );
        }
        if let Some(new_count) = st_count {
            let cap = rc.string_type_terminal_cap;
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
        let cap = rc.consecutive_error_cap;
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

    /// `_record_tool_error(ctx)`: best effort; a counter that raises is
    /// logged and the dispatch goes on.
    async fn record_tool_error(&self, cx: &CallCx, ctx: &ToolContext) -> Result<(), TurnError> {
        let counter = match &self.tool_error_counter {
            ErrorCounter::Given(counter) => counter.clone(),
            ErrorCounter::OfRunState => ctx
                .run_state
                .as_ref()
                .and_then(|s| s.with(|d| d.tool_error_counter.clone())),
        };
        let Some(counter) = counter else {
            return Ok(());
        };
        // `_resolve_error_attribution_run_id(ctx)`.
        let target = ctx
            .run_state
            .as_ref()
            .and_then(|s| s.with(|d| d.root_run_id.clone()))
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| ctx.run_id.clone());
        match counter.increment_tool_errors_count(cx, &target, 1).await {
            Ok(()) => Ok(()),
            Err(PortError::Exception(raised))
                if !raised.is_instance("protocore._rs.UnbuiltError") =>
            {
                tracing::warn!(
                    target: LOGGER,
                    "tool_error_counter increment failed run_id={target}"
                );
                Ok(())
            }
            Err(other) => Err(other.into()),
        }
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
        k: &DispatchConstants,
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
            k,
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
        self.record_tool_error(cx, ctx).await?;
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
        Ok(unseen_tool_text(&tool_line(&tool.definition(cx)?)))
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
        let k = args
            .constants
            .unwrap_or_else(|| DispatchConstants::of(&self.rc));
        let mut metadata = copy_metadata(&ctx);
        metadata
            .entry("tool_call_id".into())
            .or_insert_with(|| MetaValue::Json(Value::from(tool_call.id.clone())));
        // The live policy, as JSON; the binding hands it to a host's tool as
        // the policy model.
        let policy = match &args.visibility_policy_object {
            Some(object) => MetaValue::Host(object.clone()),
            None => {
                MetaValue::Json(serde_json::to_value(args.visibility_policy).unwrap_or(Value::Null))
            }
        };
        metadata.insert(TOOL_VISIBILITY_POLICY_METADATA_KEY.into(), policy);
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
                contract_hallucination_hint(&tool_call.name, k.agent_finalize_tool_as_terminal)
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
                    &k,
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

        // The binding is runtime execution metadata: taken from the
        // registered tool after lookup, frozen in the context, never read
        // from a model-visible result payload.
        let binding = tool.evidence_producer(cx)?;
        let ctx = ToolContext {
            evidence: Some(
                ctx.evidence
                    .clone()
                    .unwrap_or_default()
                    .with_producer_binding(binding),
            ),
            ..ctx
        };

        let unseen_signature = self.unseen_tool_signature(
            cx,
            &ctx,
            tool.as_ref(),
            &tool_call.name,
            args.visibility_policy,
            allowlist.as_ref(),
        )?;

        // ── Step 2: the argument checks.
        let depth_ceiling = k.max_data_nesting_depth;
        if args.argument_refusal == Some(ArgumentRefusal::TooDeep)
            || nesting_exceeds(&Value::Object(tool_call.arguments.clone()), depth_ceiling)
        {
            let msg = format!(
                "tool arguments nest deeper than {depth_ceiling} levels — re-issue the call with a flatter payload{unseen_signature}"
            );
            return self
                .fail(
                    cx,
                    &k,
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

        // `json.dumps(tool_call.arguments, ensure_ascii=False)`: arguments
        // that are not JSON never reach the crate; the caller says so.
        if let Some(ArgumentRefusal::NotJson(exc)) = &args.argument_refusal {
            let msg = format!("tool arguments not JSON-serialisable: {exc}{unseen_signature}");
            return self
                .fail(
                    cx,
                    &k,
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
                    disabled_wording: match args.disabled_texts.as_ref() {
                        Some(texts) => DisabledWording::Given(texts),
                        None => DisabledWording::Of(&self.rc),
                    },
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
                    &k,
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
        let preconditions = if k.tool_preconditions_enabled {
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
                        &k,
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
        if let Some(cancel) = &cancel_event
            && cancel.is_set(cx)?
        {
            tracing::warn!(
                target: LOGGER,
                "DIAG tool_dispatch.cancelled_pre_dispatch tool={} run={} — cancel set before invoke; not starting the tool",
                tool_call.name,
                ctx.run_id
            );
            return Err(tool_dispatch_cancelled(&ctx.run_id).into());
        }
        if let Some(on_start) = args.on_dispatch_start {
            on_start.await?;
        }
        let started = self.timer.now();
        let run_tool = || async {
            match &cancel_event {
                None => Ok(self
                    .invoke_timed(cx, tool.as_ref(), &ctx, &final_args, effective_timeout)
                    .await),
                Some(cancel) => {
                    self.invoke_raced_with_cancel(
                        cx,
                        tool.as_ref(),
                        &tool_call.name,
                        &ctx,
                        &final_args,
                        effective_timeout,
                        cancel.as_ref(),
                        k.tool_cancel_drain_seconds,
                    )
                    .await
                }
            }
        };
        let timed = match &self.lifecycle {
            Some(lifecycle)
                if !lifecycle
                    .registrations(cx, Some(&HookEvent::ToolExecute))?
                    .is_empty() =>
            {
                self.invoke_around(
                    cx,
                    lifecycle.as_ref(),
                    tool_call,
                    &ctx,
                    &final_args,
                    run_tool,
                )
                .await?
            }
            _ => run_tool().await?,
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
                if err.is_instance(NON_TOOL_RESULT_CLASS) {
                    let msg = format!(
                        "tool {} returned non-ToolResult shape: {}",
                        str_repr(&tool_call.name),
                        err.raised().message()
                    );
                    return self
                        .fail(
                            cx,
                            &k,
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
                            &k,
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
                    let payload = match raised_reader() {
                        Some(reader) => reader.ask_user_payload(err.raised())?,
                        None => None,
                    };
                    let Some(payload) = payload else {
                        return Err(TurnError::unbuilt(
                            AREA,
                            "the payload of an AskUserPauseRequested no host reader can read",
                        ));
                    };
                    events.push(event(
                        EventType::ToolCallPending,
                        &ctx.run_id,
                        json!({
                            "tool_call_id": tool_call.id,
                            "tool_name": tool_call.name,
                            "tool_input": Value::Object(tool_call.arguments.clone()),
                            "requires_approval": false,
                            "ask_user": true,
                            "kind": "ask_user",
                            "ask_user_payload": Value::Object(payload.clone()),
                        }),
                    ));
                    let mut outcome = DispatchOutcome::new(tool_call.clone(), false, "", false);
                    outcome.ask_user_required = true;
                    outcome.ask_user_payload = Some(payload);
                    outcome.duration_ms = duration_ms;
                    return Ok(outcome);
                }
                if err.is_instance(EXTERNAL_CALL_PAUSE_CLASS) {
                    // The executor the call was handed to is out of reach.
                    // Announced with the `tool_call_pending` envelope of the
                    // other pauses, tagged with its own kind so the loop
                    // parks it as an external call; no result is emitted,
                    // because the call may still be running over there.
                    let payload = match raised_reader() {
                        Some(reader) => reader.external_call_payload(err.raised())?,
                        None => None,
                    };
                    let Some(payload) = payload else {
                        return Err(TurnError::unbuilt(
                            AREA,
                            "the payload of an ExternalCallPauseRequested no host reader can read",
                        ));
                    };
                    events.push(event(
                        EventType::ToolCallPending,
                        &ctx.run_id,
                        json!({
                            "tool_call_id": tool_call.id,
                            "tool_name": tool_call.name,
                            "tool_input": Value::Object(tool_call.arguments.clone()),
                            "requires_approval": false,
                            "kind": "external_call",
                            "external_call_payload": Value::Object(payload.clone()),
                        }),
                    ));
                    let mut outcome = DispatchOutcome::new(tool_call.clone(), false, "", false);
                    outcome.external_call_required = true;
                    outcome.external_call_payload = Some(payload);
                    outcome.duration_ms = duration_ms;
                    return Ok(outcome);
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
                // `exc_info=True`: the tool's exception rides on the record.
                tracing::warn!(
                    target: LOGGER,
                    exc_info = &err as &(dyn std::error::Error + 'static),
                    "tool dispatch raised for tool={} call_id={}",
                    tool_call.name,
                    tool_call.id
                );
                // `getattr(exc, "structured_error", None)`, forwarded when a dict.
                let structured_error_extra = raised_reader()
                    .and_then(|reader| reader.structured_error(err.raised()))
                    .map(|structured| {
                        let mut extra = Map::new();
                        extra.insert(
                            DISPATCH_STRUCTURED_ERROR_METADATA_KEY.into(),
                            Value::Object(structured),
                        );
                        extra
                    });
                return self
                    .fail(
                        cx,
                        &k,
                        tool_call,
                        &ctx,
                        Failure {
                            kind: DispatchErrorKind::Execution,
                            message: msg,
                            duration_ms,
                            replay_extra: structured_error_extra,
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
                    &k,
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

        if tool_result.evidence_given > 0 {
            return Err(TurnError::unbuilt(
                AREA,
                "typed evidence records a tool returned in its ToolResult",
            ));
        }
        let mut success = !tool_result.is_error;
        let mut canonical_content = tool_result.content.clone();
        let mut content = tool_result.model_content().to_owned();
        let mut replay_message = tool_result.content.clone();
        let mut ui_payload = tool_result.ui_payload.clone();
        let mut images: Vec<ToolResultImage> = tool_result.images.clone();
        let mut canonical_ref = tool_result.canonical_ref.clone();
        let result_path = tool_result.path.clone();
        let result_metadata = tool_result.metadata.clone();
        let mut evidence_records = tool_result.evidence_records.clone();
        let mut evidence_producer: Option<EvidenceProducerBinding> = None;
        if success && !evidence_records.is_empty() {
            let mut refusal: Option<String> = None;
            match ctx
                .evidence
                .as_ref()
                .and_then(|e| e.producer_binding.clone())
            {
                None => {
                    refusal = Some(
                        "tool evidence rejected: registered tool has no evidence producer binding"
                            .to_owned(),
                    );
                }
                Some(producer) => match ctx.evidence.as_ref().and_then(|e| e.origin.clone()) {
                    None => {
                        refusal = Some(
                            "tool evidence rejected: dispatch context has no evidence origin"
                                .to_owned(),
                        );
                    }
                    Some(origin) => {
                        evidence_records = evidence_records
                            .into_iter()
                            .map(|mut record| {
                                record.origin = origin.clone();
                                record.producer_id = producer.producer_id.clone();
                                record.producer_revision = producer.producer_revision.clone();
                                record
                            })
                            .collect();
                        if admission_deferred(&ctx) {
                            evidence_producer = Some(producer);
                        } else {
                            match args.admit_evidence {
                                None => {
                                    refusal = Some(
                                        "tool evidence rejected: dispatcher has no private ledger \
                                         admission channel"
                                            .to_owned(),
                                    );
                                }
                                Some(admit) => match admit(&evidence_records, &producer) {
                                    Ok(()) => evidence_producer = Some(producer),
                                    Err(EvidenceRefusal::Rejected(message)) => {
                                        tracing::warn!(
                                            target: LOGGER,
                                            "tool evidence rejected run={} call_id={} error={}",
                                            ctx.run_id,
                                            tool_call.id,
                                            "ValueError"
                                        );
                                        refusal =
                                            Some(format!("tool evidence rejected: {message}"));
                                    }
                                    Err(EvidenceRefusal::Turn(error)) => return Err(error),
                                },
                            }
                        }
                    }
                },
            }
            if let Some(message) = refusal {
                success = false;
                content = message;
                canonical_content = content.clone();
                ui_payload = None;
                images = Vec::new();
                canonical_ref = None;
                evidence_records = Vec::new();
                evidence_producer = None;
            }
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
                self.record_tool_error(cx, &ctx).await?;
            }
            if cap_eligible {
                let (kind, msg) = self.apply_consecutive_error_cap(
                    cx,
                    &k,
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
        } else if admission_deferred(&ctx) {
            // A gathered call is replayed in transcript order, where its
            // deferred evidence is admitted first; its success writes wait
            // for that replay.
            None
        } else {
            Self::reset_consecutive_error_streak(ctx.run_state.as_ref());
            // `_record_precondition_satisfaction`.
            if k.tool_preconditions_enabled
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
        outcome.evidence_records = evidence_records;
        outcome.evidence_producer = evidence_producer;
        Ok(outcome)
    }

    /// `asyncio.wait_for(tool.invoke(ctx, final_args), timeout=...)`.
    /// `_invoke_with_lifecycle` (`tool_dispatch.py:1498`) with a chain at
    /// `tool_execute`: the registry's `around` is handed a `next` that runs
    /// the tool. The tool's own failure comes back as itself after the chain
    /// unwound; a chain that did not allow the call, or that skipped its
    /// `next`, refuses it as `ToolPolicyDenied`.
    ///
    /// `next` is `'static`, so it asks this future to run the tool through a
    /// channel and waits for the answer; the tool runs here, with everything
    /// it borrows, while the chain waits on it.
    async fn invoke_around<F, Fut>(
        &self,
        cx: &CallCx,
        lifecycle: &dyn LifecycleRegistry,
        tool_call: &ToolCall,
        ctx: &ToolContext,
        final_args: &Map<String, Value>,
        run_tool: F,
    ) -> Result<InvokeAnswer, TurnError>
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = Result<InvokeAnswer, TurnError>>,
    {
        use crate::contracts::middleware::{
            LifecycleContext, LifecycleFailure, LifecycleVerdict, RegistrationKind,
        };
        use crate::hooks::manager::raise_through_next;
        use crate::ports::hooks::AroundNext;
        use futures::channel::{mpsc, oneshot};
        use futures::{FutureExt, StreamExt};

        type Reply = oneshot::Sender<Result<Value, LifecycleFailure>>;
        let (requests, mut asked) = mpsc::unbounded::<Reply>();
        // On a turn the host's bridge drives a host handler is a call of
        // the turn, and its `next` waits here for the turn to run the tool:
        // the drive makes that call while its consumer is still inside the
        // handler, nested in the handler's await.
        let next: AroundNext = Arc::new(move |_context: LifecycleContext| {
            let requests = requests.clone();
            Box::pin(async move {
                let gone = || LifecycleFailure {
                    owner: String::new(),
                    point: HookEvent::ToolExecute,
                    kind: RegistrationKind::Around,
                    error: "the tool's dispatch is no longer running".to_owned(),
                    isolated: false,
                };
                let (reply, answer) = oneshot::channel();
                if requests.unbounded_send(reply).is_err() {
                    return Err(gone());
                }
                answer.await.unwrap_or_else(|_| Err(gone()))
            })
        });
        let mut payload = Map::new();
        payload.insert("tool_name".into(), Value::from(tool_call.name.clone()));
        payload.insert("tool_call_id".into(), Value::from(tool_call.id.clone()));
        payload.insert("arguments".into(), Value::Object(final_args.clone()));
        let context = LifecycleContext {
            point: HookEvent::ToolExecute,
            run_id: ctx.run_id.clone(),
            session_id: ctx.session_id.clone(),
            tenant_id: ctx.tenant_id.clone(),
            payload,
        };
        let mut produced: Option<crate::contracts::types::ToolResult> = None;
        let mut raised: Option<InvokeAnswer> = None;
        let around = lifecycle.around(cx, context, next).fuse();
        futures::pin_mut!(around);
        let outcome = loop {
            futures::select! {
                outcome = around => break outcome?,
                reply = asked.next() => {
                    let Some(reply) = reply else { continue };
                    // `produced.append(await _run_tool())`; an exception is
                    // kept and raised through `next`, a cancellation stops
                    // the dispatch.
                    let answer = match run_tool().await? {
                        Timed::Done(Ok(result)) => {
                            produced.get_or_insert(result);
                            Ok(Value::Null)
                        }
                        Timed::Done(Err(err)) => {
                            if matches!(err, PortError::Cancelled(_) | PortError::Base(_))
                                || is_unbuilt(&err)
                            {
                                return Err(err.into());
                            }
                            let failure = raise_through_next(HookEvent::ToolExecute, err.clone());
                            raised.get_or_insert(Timed::Done(Err(err)));
                            Err(failure)
                        }
                        Timed::Elapsed => {
                            let err = PortError::exception(
                                ["builtins.TimeoutError", "builtins.OSError", "builtins.Exception"],
                                "",
                            );
                            raised.get_or_insert(Timed::Elapsed);
                            Err(raise_through_next(HookEvent::ToolExecute, err))
                        }
                    };
                    let _ = reply.send(answer);
                }
            }
        };
        if let Some(first) = raised {
            return Ok(first);
        }
        let denied = |message: String| {
            Timed::Done(Err(PortError::exception(
                [
                    "protocore.contracts.tools.ToolPolicyDenied",
                    "protocore.contracts.tools.ToolError",
                    "builtins.Exception",
                ],
                message,
            )))
        };
        if outcome.verdict != LifecycleVerdict::Allow {
            let reason = if outcome.reason.is_empty() {
                format!(
                    "tool execution refused at {}",
                    HookEvent::ToolExecute.as_str()
                )
            } else {
                outcome.reason
            };
            return Ok(denied(reason));
        }
        match produced {
            Some(result) => Ok(Timed::Done(Ok(result))),
            None => {
                let by = if outcome.decided_by.is_empty() {
                    "a lifecycle handler".to_owned()
                } else {
                    outcome.decided_by
                };
                Ok(denied(format!(
                    "{by} skipped the invocation of {}",
                    str_repr(&tool_call.name)
                )))
            }
        }
    }

    async fn invoke_timed(
        &self,
        cx: &CallCx,
        tool: &dyn Tool,
        ctx: &ToolContext,
        final_args: &Map<String, Value>,
        effective_timeout: f64,
    ) -> Timed<Result<crate::contracts::types::ToolResult, PortError>> {
        if effective_timeout <= 0.0 {
            return Timed::Elapsed;
        }
        timed_invocation(
            self.timer.as_ref().as_ref(),
            tool,
            cx,
            ctx,
            final_args,
            effective_timeout,
        )
        .await
    }

    /// `_invoke_tool_raced_with_cancel(...)` with this dispatcher's clock
    /// ([`invoke_tool_raced_with_cancel`]).
    #[allow(
        clippy::too_many_arguments,
        reason = "the reference's keyword arguments"
    )]
    async fn invoke_raced_with_cancel(
        &self,
        cx: &CallCx,
        tool: &dyn Tool,
        tool_name: &str,
        ctx: &ToolContext,
        final_args: &Map<String, Value>,
        effective_timeout: f64,
        cancel: &dyn crate::ports::drive::CancelEventPort,
        drain_seconds: f64,
    ) -> Result<Timed<Result<crate::contracts::types::ToolResult, PortError>>, TurnError> {
        invoke_tool_raced_with_cancel(
            self.timer.as_ref().as_ref(),
            cx,
            tool,
            tool_name,
            ctx,
            final_args,
            effective_timeout,
            cancel,
            drain_seconds,
        )
        .await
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
                .put_positional(cx, &ctx.tenant_id, data, &image.mime_type, Some(metadata))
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
    fn a_quoted_url_leaves_its_closing_quote_to_the_quoted_span() {
        // The URL ends at the quote, so the pairing of the quotes after it
        // holds and the later value is still read as quoted.
        for (text, normal) in [
            (
                "failed to fetch 'https://a.example/x' and 'b'",
                "failed to fetch <quoted> and <quoted>",
            ),
            (
                "cannot read \"http://h/p?q=1\" nor `ftp://x/y`",
                "cannot read <quoted> nor <quoted>",
            ),
            ("see https://x.example/y.", "see <url>"),
            (
                "file 'a' at https://x/y' then 'c'",
                "file <quoted> at <url><quoted>c'",
            ),
            ("GET https://h/a?b=\"c\" failed", "GET <url><quoted> failed"),
        ] {
            assert_eq!(normalize_error_text(text), normal, "{text}");
        }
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
