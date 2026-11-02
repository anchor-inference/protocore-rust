// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the dispatcher decides, separated from how it calls a tool.
//!
//! Executing a tool is the host's business: its own coroutine, its own event
//! loop, its own timeout. What is not the host's business is the judgement
//! around it — how an error is named, when a repeated failure stops being worth
//! retrying, which budget one invocation gets, and what the model is told when
//! any of that fires. All of that lives here as data in and data out.
//!
//! The streaks are the reason this is worth separating. A leader that keeps
//! re-issuing the same failing call is the failure mode these caps exist for,
//! and the state they run on is three small cells the caller keeps for the life
//! of one run. Passing those cells in and getting the next ones back makes the
//! rules testable without a run.

use std::sync::LazyLock;

use indexmap::IndexMap;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::constants::MAX_DATA_NESTING_DEPTH;

/// Metadata keys a failed dispatch stamps so a replay can name the failure.
pub const DISPATCH_REPLAY_ERROR_KIND_METADATA_KEY: &str = "tool_dispatch.replay_error_kind";
pub const DISPATCH_REPLAY_ERROR_MESSAGE_METADATA_KEY: &str = "tool_dispatch.replay_error_message";
pub const DISPATCH_POST_TOOL_OUTPUT_MODIFIED_METADATA_KEY: &str =
    "tool_dispatch.post_tool_output_modified";

/// The slot a tool's machine-readable give-up signal travels in, and the
/// sub-key the loop reads to decide whether to nudge the model to finish.
pub const DISPATCH_STRUCTURED_ERROR_METADATA_KEY: &str = "structured_error";
pub const STRUCTURED_ERROR_FINALIZATION_RECOMMENDED_KEY: &str = "finalization_recommended";
pub const STRUCTURED_ERROR_REASON_KEY: &str = "reason";

/// Helper-bag key for the per-run cancel event a host sets on a user cancel.
pub const HELPER_RUN_CANCEL_EVENT_KEY: &str = "cancel_event";
/// Helper-bag key for the concurrency budget one fan-out subtree shares.
pub const HELPER_SUBAGENT_TREE_BUDGET_KEY: &str = "subagent_tree_budget";
/// Helper-bag key for the tree slot one child holds.
pub const HELPER_SUBAGENT_TREE_PERMIT_KEY: &str = "subagent_tree_permit";
/// Helper-bag key for the cumulative work ledger the whole tree counts into.
///
/// Re-exported from the module that owns the ledger, so there is one
/// declaration of the name the bag is keyed by.
pub use crate::runtime::run_work_budget::RUN_WORK_LEDGER_HELPER_KEY as HELPER_RUN_WORK_LEDGER_KEY;

/// Optional per-tool call soft caps a host injects for a child run.
pub const TOOL_CALL_SOFT_CAPS_HELPER_KEY: &str = "subagent_tool_call_soft_caps";
pub const TOOL_CALL_SOFT_CAP_STATE_HELPER_KEY: &str = "subagent_tool_call_soft_cap_state";
pub const TOOL_CALL_SOFT_CAP_METADATA_KEY: &str = "tool_call_soft_cap";
pub const TOOL_CALL_SOFT_CAP_WARNINGS_METADATA_KEY: &str = "tool_call_soft_cap_warnings";

pub const TOOL_SHARED_STATE_LOCK_HELPER_KEY: &str = "tool_shared_state_lock";
pub const TOOL_CALL_SOFT_CAP_COUNTS_KEY: &str = "counts";
pub const TOOL_CALL_SOFT_CAP_WARNINGS_KEY: &str = "warnings";
pub const TOOL_CALL_SOFT_CAP_LOCK_KEY: &str = "lock";

/// The streak cells this module keeps for the life of one run.
pub const CONSECUTIVE_ERROR_STATE_KEY: &str = "tool_dispatch.consecutive_error_state";
pub const SANDBOX_DOWN_STREAK_STATE_KEY: &str = "tool_dispatch.sandbox_down_streak";
pub const SANDBOX_DOWN_INJECTION_PENDING_KEY: &str = "tool_dispatch.sandbox_down_injection_pending";
pub const STRING_TYPE_STREAK_STATE_KEY: &str = "tool_dispatch.string_type_streak";

pub const SANDBOX_DOWN_CANONICAL_SUFFIX: &str = ":SANDBOX_DOWN";

/// Fallbacks for a bag with no constants snapshot in it.
pub const DEFAULT_CONSECUTIVE_ERROR_CAP: i64 = 4;
pub const DEFAULT_SANDBOX_DOWN_THRESHOLD: i64 = 3;
pub const DEFAULT_STRING_TYPE_TERMINAL_CAP: i64 = 3;
/// The drain a cancelled in-flight tool task gets when no snapshot says otherwise.
pub const TOOL_CANCEL_DRAIN_FALLBACK_SECONDS: f64 = 2.0;

/// Everything in the bag this module owns for one run.
///
/// A re-armed engine clears exactly these: the streaks whose caps are counted
/// per run, and the one-shot signal that goes with them. Everything else in the
/// bag belongs to the host.
pub const RUN_SCOPED_HELPER_KEYS: &[&str] = &[
    CONSECUTIVE_ERROR_STATE_KEY,
    SANDBOX_DOWN_STREAK_STATE_KEY,
    SANDBOX_DOWN_INJECTION_PENDING_KEY,
    STRING_TYPE_STREAK_STATE_KEY,
    TOOL_CALL_SOFT_CAP_STATE_HELPER_KEY,
];

/// How a dispatch failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DispatchErrorKind {
    Validation,
    Permission,
    Execution,
    Timeout,
    RateLimit,
    UnknownTool,
    ConsecutiveErrorCap,
}

impl DispatchErrorKind {
    pub const ALL: [Self; 7] = [
        Self::Validation,
        Self::Permission,
        Self::Execution,
        Self::Timeout,
        Self::RateLimit,
        Self::UnknownTool,
        Self::ConsecutiveErrorCap,
    ];

    /// Wire value, which upstream also uses as the member name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Validation => "validation",
            Self::Permission => "permission",
            Self::Execution => "execution",
            Self::Timeout => "timeout",
            Self::RateLimit => "rate_limit",
            Self::UnknownTool => "unknown_tool",
            Self::ConsecutiveErrorCap => "consecutive_error_cap",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|v| v.as_str() == value)
    }
}

// Normalisation patterns. A retry of the same logical failure has to collapse
// to the same signature, so everything that varies between two attempts of one
// call — a fresh id, an absolute path, a quoted needle, a rotating address, a
// number — is replaced before the text is hashed.
/// The patterns the normaliser replaces with, each stated once so both sides
/// compile the same text.
pub const UUID_PATTERN: &str =
    r"\b[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\b";
pub const HEX_TOKEN_PATTERN: &str = r"\b[0-9a-fA-F]{16,}\b";
pub const NUMBER_PATTERN: &str = r"\b\d+\b";
pub const TIMEOUT_DURATION_PATTERN: &str = r"timed out after \d+s";
pub const QUOTED_PATTERN: &str = r#"'[^']*'|\"[^\"]*\"|`[^`]*`"#;
pub const FILE_PATH_PATTERN: &str = r"(?:/[a-zA-Z0-9_.-]+)+";

static UUID_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(UUID_PATTERN).expect("identifier pattern compiles"));
static HEX_TOKEN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(HEX_TOKEN_PATTERN).expect("hex pattern compiles"));
static NUMBER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(NUMBER_PATTERN).expect("number pattern compiles"));
static TIMEOUT_DURATION_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(TIMEOUT_DURATION_PATTERN).expect("timeout pattern compiles"));
static QUOTED_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(QUOTED_PATTERN).expect("quoted pattern compiles"));
static FILE_PATH_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(FILE_PATH_PATTERN).expect("path pattern compiles"));
/// The rotating supervisor address, as one pattern both sides compile.
///
/// Deliberately narrow: only a private address with a port, so a public
/// hostname is never mistaken for one and collapsed with it. Matched case
/// insensitively.
pub const SUPERVISOR_URL_PATTERN: &str = r"https?://10\.\d+\.\d+\.\d+:\d+";

static SUPERVISOR_URL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!("(?i){SUPERVISOR_URL_PATTERN}"))
        .expect("supervisor address pattern compiles")
});
static WHITESPACE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\s+").expect("whitespace pattern compiles"));

/// A sandbox that is not answering, in every wording the stack produces.
///
/// A canonical match takes precedence over hashing, because a leader varies its
/// command text on every retry against a dead sandbox and the streak would
/// never build if each variation hashed differently.
pub const SANDBOX_DOWN_PATTERN: &str = concat!(
    r"\b(",
    r"SandboxUnreachable",
    r"|supervisor\s+(?:/\w+\s+)?returned\s+5\d\d",
    r"|supervisor\s+(?:/\w+\s+)?unexpected\s+\d{3}",
    r"|supervisor\s+(?:/\w+\s+)?timed\s+out",
    r"|supervisor\s+(?:at\s+\S+\s+)?unreachable",
    r"|supervisor\s+auth\s+failed",
    r"|supervisor\s+rejected",
    r"|supervisor\s+5\d\d",
    r"|sandbox\s+(?:provision|readiness|registration|cache\s+update|dispatch)\s+failed",
    r"|tenant\s+namespace\s+provision\s+failed",
    r"|sandbox\s+session\s+not\s+active",
    r"|exec\s+failed:\s*(?:connection\s+refused|pod\s+not\s+ready)",
    r"|capacity\s+exhausted",
    r"|sandbox\s+(?:temporarily\s+)?unavailable",
    r")\b",
);

static SANDBOX_DOWN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!("(?i){SANDBOX_DOWN_PATTERN}")).expect("sandbox-down pattern compiles")
});

pub const BASH_CMD_MISSING_PATTERN: &str = r"command not found";

static BASH_CMD_MISSING_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!("(?i){BASH_CMD_MISSING_PATTERN}"))
        .expect("missing-command pattern compiles")
});

/// The shape-error family, by the name the validator reports it under.
pub const STRING_TYPE_CANONICAL_MARKER: &str = "string_type";

/// An argument that is the wrong shape, or a required one that is absent.
///
/// Both are "retrying this call will not succeed" failures, so they share one
/// streak and one terminal message.
pub const STRING_TYPE_VALIDATION_PATTERN: &str = r"'type'\s*:\s*'(?:string_type|missing)'";

static STRING_TYPE_VALIDATION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(STRING_TYPE_VALIDATION_PATTERN).expect("schema-error pattern compiles")
});

/// A tool name the model made up out of an XML contract block.
pub const CONTRACT_HALLUCINATION_PATTERN: &str = r"^[a-z_]+_contract$";

static CONTRACT_HALLUCINATION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(CONTRACT_HALLUCINATION_PATTERN).expect("contract-name pattern compiles")
});

/// Whether a name is an XML contract block the model misemitted as a tool.
pub fn is_contract_hallucination(tool_name: &str) -> bool {
    CONTRACT_HALLUCINATION_RE.is_match(tool_name)
}

/// The nudge for a name that is a contract block rather than a tool.
///
/// A tenant whose finalize is a real tool must not be steered back to the prose
/// block that tool exists to retire; every other shape keeps the inline nudge.
pub fn contract_hallucination_hint(tool_name: &str, finalize_terminal: bool) -> String {
    if finalize_terminal && tool_name == "finalization_contract" {
        return format!(
            "'{tool_name}' is not a tool. To finish, call the `Finalize` tool \
with declared_deliverables and answer — do NOT write a \
<finalization_contract> text block."
        );
    }
    format!(
        "'{tool_name}' is not a tool — it appears to be an XML contract \
block. Inline it directly in your assistant text as \
<{tool_name}>...</{tool_name}> (especially the \
<finalization_contract> block per the leader persona spec)."
    )
}

/// The wall-clock budget one invocation gets.
///
/// A tool that runs its own long-lived unit with its own classified timeout —
/// and says so by deferring and declaring a budget — is given that budget
/// outright, with no ceiling from the flat one: capping it would cancel the
/// unit before its own timeout could ever fire. Every other tool gets the flat
/// budget.
pub fn resolve_tool_timeout_seconds(
    should_defer: bool,
    default_timeout_ms: Option<i64>,
    flat_timeout_seconds: i64,
) -> f64 {
    if !should_defer {
        return flat_timeout_seconds as f64;
    }
    match default_timeout_ms {
        Some(ms) if ms > 0 => ms as f64 / 1000.0,
        _ => flat_timeout_seconds as f64,
    }
}

/// Quote a string the way the reference language's `repr` quotes one.
///
/// Single quotes unless the text contains one and no double quote, which is
/// the rule the reference follows. These strings reach the model and, through
/// the signature, the streaks, so a difference of one byte is a difference in
/// which errors count as the same error.
pub fn quoted(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(text.len() + 2);
    out.push(quote);
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// Where a slice of `len` items ends, given the reference language's rules.
///
/// A negative bound counts from the end, which is why a caller asking for a
/// negative count gets everything but the last few rather than nothing.
pub fn slice_end(len: usize, bound: i64) -> usize {
    if bound < 0 {
        let from_end = len as i64 + bound;
        if from_end < 0 { 0 } else { from_end as usize }
    } else {
        (bound as usize).min(len)
    }
}

/// A non-negative integer, or nothing — a bool is not an integer here.
pub fn coerce_non_negative_int(value: &Value) -> Option<i64> {
    match value {
        Value::Bool(_) => None,
        Value::Number(number) => {
            let coerced = number
                .as_i64()
                .or_else(|| number.as_f64().map(|f| f as i64))?;
            if coerced < 0 { None } else { Some(coerced) }
        }
        Value::String(text) => {
            let coerced: i64 = text.trim().parse().ok()?;
            if coerced < 0 { None } else { Some(coerced) }
        }
        _ => None,
    }
}

/// Read a strict-boolean flag out of a result's metadata bag.
///
/// Only an actual boolean overrides the default, so a hook that put something
/// truthy in the bag cannot silently reclassify a tool's error.
pub fn metadata_flag(metadata: &IndexMap<String, Value>, key: &str, default: bool) -> bool {
    match metadata.get(key) {
        Some(Value::Bool(flag)) => *flag,
        _ => default,
    }
}

/// Whether a value nests containers deeper than `max_depth`.
///
/// Walked on an explicit stack, so measuring a pathological structure is not
/// itself what exhausts the stack.
pub fn nesting_exceeds(value: &Value, max_depth: usize) -> bool {
    let mut stack: Vec<(&Value, usize)> = vec![(value, 0)];
    while let Some((item, depth)) = stack.pop() {
        let children: Vec<&Value> = match item {
            Value::Object(map) => map.values().collect(),
            Value::Array(items) => items.iter().collect(),
            _ => continue,
        };
        if depth >= max_depth {
            return true;
        }
        for child in children {
            stack.push((child, depth + 1));
        }
    }
    false
}

/// The message for arguments that nest too deep to serialise.
pub fn nesting_refusal() -> String {
    format!(
        "tool arguments nest deeper than {MAX_DATA_NESTING_DEPTH} levels — re-issue the call with a flatter payload"
    )
}

/// Collapse everything that varies between two attempts at the same call.
///
/// The order matters: a rotating address goes first, because it survives the
/// later passes; quoted text and paths next, because they carry the needle a
/// retry changes; then identifiers, the dispatcher's own timeout wording, and
/// bare numbers; whitespace last, so cosmetic spacing does not reach the hash.
pub fn normalize_error_text(message: &str) -> String {
    let normalized = SUPERVISOR_URL_RE.replace_all(message, "<SUPERVISOR_URL>");
    let normalized = QUOTED_RE.replace_all(&normalized, "<quoted>");
    let normalized = FILE_PATH_RE.replace_all(&normalized, "<path>");
    let normalized = UUID_RE.replace_all(&normalized, "<uuid>");
    let normalized = HEX_TOKEN_RE.replace_all(&normalized, "<hex>");
    let normalized = TIMEOUT_DURATION_RE.replace_all(&normalized, "timed out after <n>s");
    let normalized = NUMBER_RE.replace_all(&normalized, "<n>");
    WHITESPACE_RE
        .replace_all(&normalized, " ")
        .trim()
        .to_string()
}

/// The signature one error contributes to a streak.
///
/// A canonical match wins: a sandbox that is down and a shell that cannot find
/// its command each collapse to one signature per tool, whatever the
/// surrounding text says. Anything else is the hash of the kind and the
/// normalised message, which is stable across retries of one failure and
/// distinct across different ones.
pub fn error_signature(kind: DispatchErrorKind, message: &str, tool_name: Option<&str>) -> String {
    if SANDBOX_DOWN_RE.is_match(message) {
        // A tool with no name and a tool named nothing land in the same
        // namespace, the way the reference reads an empty name as absent.
        let namespace = match tool_name {
            Some(name) if !name.is_empty() => name,
            _ => "unknown",
        };
        return format!("{namespace}{SANDBOX_DOWN_CANONICAL_SUFFIX}");
    }
    if tool_name == Some("Bash") && BASH_CMD_MISSING_RE.is_match(message) {
        return "Bash:BASH_CMD_MISSING".to_string();
    }
    let payload = format!("{}|{}", kind.as_str(), normalize_error_text(message));
    let digest = Sha256::digest(payload.as_bytes());
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    hex[..16].to_string()
}

/// Whether the message carries an argument-shape validation error.
pub fn is_string_type_error(message: &str) -> bool {
    if message.is_empty() {
        return false;
    }
    STRING_TYPE_VALIDATION_RE.is_match(message)
}

/// The consecutive-error cell: the last call that failed and how often in a row.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConsecutiveErrorState {
    pub tool_name: Option<String>,
    pub signature: Option<String>,
    pub count: i64,
}

/// The sandbox-down cell, counted separately so it can fire earlier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxDownState {
    pub signature: String,
    pub count: i64,
}

/// The argument-shape cell, counted per tool.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StringTypeState {
    pub tool_name: Option<String>,
    pub count: i64,
}

/// The three cells as they stood before this error.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StreakSnapshot {
    pub consecutive: Option<ConsecutiveErrorState>,
    pub sandbox_down: Option<SandboxDownState>,
    pub string_type: Option<StringTypeState>,
}

/// The caps in force, read from the run's constants snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CapConfig {
    pub consecutive_error_cap: i64,
    pub sandbox_down_threshold: i64,
    pub string_type_terminal_cap: i64,
}

impl Default for CapConfig {
    fn default() -> Self {
        Self {
            consecutive_error_cap: DEFAULT_CONSECUTIVE_ERROR_CAP,
            sandbox_down_threshold: DEFAULT_SANDBOX_DOWN_THRESHOLD,
            string_type_terminal_cap: DEFAULT_STRING_TYPE_TERMINAL_CAP,
        }
    }
}

/// The three cells as they stand after it, and what to surface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapUpdate {
    pub signature: String,
    pub consecutive: ConsecutiveErrorState,
    /// `None` clears the cell: a failure that is not sandbox-down breaks that
    /// streak outright.
    pub sandbox_down: Option<SandboxDownState>,
    /// True exactly once per streak, at the threshold crossing.
    pub arm_sandbox_injection: bool,
    /// `None` clears the cell, the same way.
    pub string_type: Option<StringTypeState>,
    pub kind: DispatchErrorKind,
    pub message: String,
    /// True when the surfaced error was rewritten because a cap fired.
    pub capped: bool,
    /// The streak length the cap fired on, which is not always the consecutive
    /// one: the shape-error cap counts its own.
    pub capped_count: i64,
}

/// Advance the sandbox-down streak alone, from a signature already in hand.
///
/// `None` clears the cell: any failure that is not a sandbox that is down
/// breaks that streak outright. The second value is true exactly once per
/// streak, at the threshold crossing, so the nudge it arms is sent once rather
/// than on every failure after it.
pub fn advance_sandbox_down_streak(
    prior: &StreakSnapshot,
    signature: &str,
    threshold: i64,
) -> (Option<SandboxDownState>, bool) {
    if !signature.ends_with(SANDBOX_DOWN_CANONICAL_SUFFIX) {
        return (None, false);
    }
    let count = prior.sandbox_down.as_ref().map(|s| s.count).unwrap_or(0) + 1;
    (
        Some(SandboxDownState {
            signature: signature.to_string(),
            count,
        }),
        count == threshold,
    )
}

/// Advance every streak this error touches and decide what the model is told.
///
/// The argument-shape cap is checked before the generic one, because it can say
/// something specific about what to change; the generic cap can only say that
/// repeating this is not working.
pub fn apply_consecutive_error_cap(
    prior: &StreakSnapshot,
    tool_name: &str,
    kind: DispatchErrorKind,
    message: &str,
    caps: &CapConfig,
) -> CapUpdate {
    let signature = error_signature(kind, message, Some(tool_name));

    let previous = prior.consecutive.clone().unwrap_or_default();
    let count = if previous.tool_name.as_deref() == Some(tool_name)
        && previous.signature.as_deref() == Some(signature.as_str())
    {
        previous.count + 1
    } else {
        1
    };
    let consecutive = ConsecutiveErrorState {
        tool_name: Some(tool_name.to_string()),
        signature: Some(signature.clone()),
        count,
    };

    let (sandbox_down, arm_sandbox_injection) =
        advance_sandbox_down_streak(prior, &signature, caps.sandbox_down_threshold);

    let is_shape_error = is_string_type_error(message);
    let string_type = if is_shape_error {
        let previous = prior.string_type.clone().unwrap_or_default();
        let new_count = if previous.tool_name.as_deref() == Some(tool_name) {
            previous.count + 1
        } else {
            1
        };
        Some(StringTypeState {
            tool_name: Some(tool_name.to_string()),
            count: new_count,
        })
    } else {
        None
    };

    if let Some(state) = string_type.as_ref() {
        if state.count >= caps.string_type_terminal_cap {
            return CapUpdate {
                signature,
                consecutive,
                sandbox_down,
                arm_sandbox_injection,
                message: string_type_terminal_message(tool_name, state.count, message),
                string_type: string_type.clone(),
                kind: DispatchErrorKind::ConsecutiveErrorCap,
                capped: true,
                capped_count: state.count,
            };
        }
    }

    if count >= caps.consecutive_error_cap {
        return CapUpdate {
            signature,
            consecutive,
            sandbox_down,
            arm_sandbox_injection,
            message: consecutive_cap_message(count, message),
            string_type,
            kind: DispatchErrorKind::ConsecutiveErrorCap,
            capped: true,
            capped_count: count,
        };
    }

    CapUpdate {
        signature,
        consecutive,
        sandbox_down,
        arm_sandbox_injection,
        string_type,
        kind,
        message: message.to_string(),
        capped: false,
        capped_count: 0,
    }
}

/// What the model is told once one call keeps failing the same way.
pub fn consecutive_cap_message(count: i64, message: &str) -> String {
    format!(
        "This tool+error combination repeated {count} consecutive \
times. Try a different tool or argument shape. {message}"
    )
}

/// What the model is told once one call keeps arriving the wrong shape.
pub fn string_type_terminal_message(tool_name: &str, count: i64, message: &str) -> String {
    let name = quoted(tool_name);
    format!(
        "TERMINAL: {name} rejected {count} consecutive \
calls with the same schema error (wrong-shape or \
missing-required-field). The argument is the wrong shape or a \
required field is absent — retrying the same call will not \
succeed. STOP and change the call: include EVERY required \
field, pass `content`/`command` as a single JSON string (use \
embedded `\\n` for newlines), and if a file's `content` is too \
large to fit in one call, write it in chunks \
(`Write` header -> `AppendFile` chunks -> `FinalizeFile`) \
instead of repeating the same oversized call. \
Original error: {message}"
    )
}

/// An advisory warning once a per-tool call soft cap is reached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SoftCapWarning {
    pub tool_name: String,
    pub limit: i64,
    pub count: i64,
    pub status: String,
    pub message: String,
}

impl SoftCapWarning {
    /// The warning as the mapping the result metadata carries.
    pub fn to_value(&self) -> IndexMap<String, Value> {
        let mut out = IndexMap::new();
        out.insert("tool_name".to_string(), Value::from(self.tool_name.clone()));
        out.insert("limit".to_string(), Value::from(self.limit));
        out.insert("count".to_string(), Value::from(self.count));
        out.insert("status".to_string(), Value::from(self.status.clone()));
        out.insert("message".to_string(), Value::from(self.message.clone()));
        out
    }
}

/// The warning for one call, given the count that call took the tool to.
///
/// Advisory only: the tool already ran, and nothing here changes whether the
/// dispatch succeeded.
pub fn soft_cap_warning(tool_name: &str, limit: i64, count: i64) -> Option<SoftCapWarning> {
    if limit <= 0 || count < limit {
        return None;
    }
    let (status, message) = if count == limit {
        (
            "reached",
            format!(
                "Warning: {tool_name} call soft cap {limit} reached \
(call {count}). Continue only if necessary; expected work \
quality may decline after this point."
            ),
        )
    } else {
        (
            "exceeded",
            format!(
                "Warning: {tool_name} call soft cap {limit} exceeded \
(call {count}). The tool still ran; expected work quality \
may decline."
            ),
        )
    };
    Some(SoftCapWarning {
        tool_name: tool_name.to_string(),
        limit,
        count,
        status: status.to_string(),
        message,
    })
}

/// Append a soft-cap warning to a result's text.
pub fn append_soft_cap_warning_to_content(content: &str, message: &str) -> String {
    let message = message.trim();
    if message.is_empty() {
        return content.to_string();
    }
    let separator = if content.is_empty() { "" } else { "\n\n" };
    format!("{content}{separator}[Tool call soft-cap warning]\n{message}")
}

/// The metadata a failed dispatch stamps so a replay can name the failure.
pub fn dispatch_replay_metadata(
    kind: DispatchErrorKind,
    message: &str,
    extra: Option<IndexMap<String, Value>>,
) -> IndexMap<String, Value> {
    let mut metadata = extra.unwrap_or_default();
    metadata.insert(
        DISPATCH_REPLAY_ERROR_KIND_METADATA_KEY.to_string(),
        Value::from(kind.as_str()),
    );
    metadata.insert(
        DISPATCH_REPLAY_ERROR_MESSAGE_METADATA_KEY.to_string(),
        Value::from(message),
    );
    metadata
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caps() -> CapConfig {
        CapConfig::default()
    }

    #[test]
    fn error_kinds_keep_their_wire_values() {
        assert_eq!(DispatchErrorKind::UnknownTool.as_str(), "unknown_tool");
        assert_eq!(
            DispatchErrorKind::ConsecutiveErrorCap.as_str(),
            "consecutive_error_cap"
        );
        assert_eq!(
            DispatchErrorKind::parse("rate_limit"),
            Some(DispatchErrorKind::RateLimit)
        );
    }

    #[test]
    fn a_deferring_tool_gets_the_budget_it_declares() {
        assert_eq!(resolve_tool_timeout_seconds(false, Some(600_000), 90), 90.0);
        assert_eq!(resolve_tool_timeout_seconds(true, Some(600_000), 90), 600.0);
        assert_eq!(resolve_tool_timeout_seconds(true, None, 90), 90.0);
        assert_eq!(resolve_tool_timeout_seconds(true, Some(0), 90), 90.0);
        assert_eq!(resolve_tool_timeout_seconds(true, Some(-5), 90), 90.0);
    }

    #[test]
    fn a_bool_is_not_a_count() {
        assert_eq!(coerce_non_negative_int(&Value::Bool(true)), None);
        assert_eq!(coerce_non_negative_int(&Value::from(3)), Some(3));
        assert_eq!(coerce_non_negative_int(&Value::from(-1)), None);
        assert_eq!(coerce_non_negative_int(&Value::from("7")), Some(7));
        assert_eq!(coerce_non_negative_int(&Value::Null), None);
    }

    #[test]
    fn only_a_real_boolean_overrides_a_metadata_flag() {
        let mut metadata = IndexMap::new();
        metadata.insert("a".to_string(), Value::from("yes"));
        metadata.insert("b".to_string(), Value::Bool(false));
        assert!(metadata_flag(&metadata, "a", true));
        assert!(!metadata_flag(&metadata, "b", true));
        assert!(metadata_flag(&metadata, "missing", true));
    }

    #[test]
    fn a_deep_payload_is_refused_before_it_is_serialised() {
        let mut value = Value::from(1);
        for _ in 0..(MAX_DATA_NESTING_DEPTH + 2) {
            value = Value::Array(vec![value]);
        }
        assert!(nesting_exceeds(&value, MAX_DATA_NESTING_DEPTH));
        assert!(!nesting_exceeds(
            &serde_json::json!({"a": [1, 2]}),
            MAX_DATA_NESTING_DEPTH
        ));
    }

    #[test]
    fn normalisation_collapses_everything_a_retry_varies() {
        let normalized = normalize_error_text(
            "tool 'Write' failed at /home/user/file.py after 12s, id \
550e8400-e29b-41d4-a716-446655440000",
        );
        assert!(!normalized.contains("Write"));
        assert!(!normalized.contains("/home/user/file.py"));
        assert!(!normalized.contains("550e8400"));
        assert!(normalized.contains("<quoted>"));
        assert!(normalized.contains("<path>"));
        assert!(normalized.contains("<uuid>"));
        assert_eq!(
            normalize_error_text("attempt 12 of 30"),
            "attempt <n> of <n>"
        );
    }

    #[test]
    fn only_a_private_address_reads_as_a_supervisor() {
        assert!(SUPERVISOR_URL_RE.is_match("supervisor at http://10.0.0.1:9292 is slow"));
        assert!(!SUPERVISOR_URL_RE.is_match("fetch http://example.com:80/x failed"));
        assert!(!SUPERVISOR_URL_RE.is_match("fetch http://api.local:443/y failed"));
    }

    #[test]
    fn a_rotating_supervisor_address_collapses_before_the_hash() {
        let first = normalize_error_text("supervisor at http://10.0.0.1:9292 is slow");
        let second = normalize_error_text("supervisor at http://10.0.0.7:9292 is slow");
        assert_eq!(first, second);
        assert!(first.contains("<SUPERVISOR_URL>"));
    }

    #[test]
    fn the_timeout_wording_normalises_to_one_shape() {
        assert_eq!(
            normalize_error_text("timed out after 90s"),
            normalize_error_text("timed out after 600s")
        );
    }

    #[test]
    fn a_sandbox_that_is_down_collapses_to_one_signature() {
        for message in [
            "sandbox dispatch failed: supervisor /exec returned 502",
            "Sandbox temporarily unavailable, will retry. Reason: capacity exhausted (dimension=cpu)",
            "supervisor at http://10.0.0.4:9292 unreachable: timeout",
            "sandbox provision failed: quota",
        ] {
            assert_eq!(
                error_signature(DispatchErrorKind::Execution, message, Some("Bash")),
                "Bash:SANDBOX_DOWN",
                "{message}"
            );
        }
    }

    #[test]
    fn a_missing_command_collapses_only_for_the_shell() {
        assert_eq!(
            error_signature(
                DispatchErrorKind::Execution,
                "sh: qq: command not found",
                Some("Bash")
            ),
            "Bash:BASH_CMD_MISSING"
        );
        assert_ne!(
            error_signature(
                DispatchErrorKind::Execution,
                "sh: qq: command not found",
                Some("Read")
            ),
            "Read:BASH_CMD_MISSING"
        );
    }

    #[test]
    fn a_signature_without_a_tool_falls_back_to_one_namespace() {
        assert_eq!(
            error_signature(DispatchErrorKind::Execution, "SandboxUnreachable", None),
            "unknown:SANDBOX_DOWN"
        );
        assert_eq!(
            error_signature(DispatchErrorKind::Execution, "SandboxUnreachable", Some("")),
            "unknown:SANDBOX_DOWN"
        );
    }

    #[test]
    fn the_hash_is_stable_across_cosmetic_variation_and_distinct_across_kinds() {
        let first = error_signature(
            DispatchErrorKind::Execution,
            "cannot read 'alpha.txt' at /a/b/alpha.txt",
            Some("Read"),
        );
        let second = error_signature(
            DispatchErrorKind::Execution,
            "cannot read  'beta.txt'  at /c/d/beta.txt",
            Some("Read"),
        );
        assert_eq!(first, second);
        assert_eq!(first.len(), 16);
        let other_kind = error_signature(
            DispatchErrorKind::Validation,
            "cannot read 'alpha.txt' at /a/b/alpha.txt",
            Some("Read"),
        );
        assert_ne!(first, other_kind);
    }

    #[test]
    fn a_schema_error_is_recognised_in_either_wording() {
        assert!(is_string_type_error(
            "invalid arguments: [{'type': 'string_type'}]"
        ));
        assert!(is_string_type_error(
            "[{'type': 'missing', 'loc': ('content',)}]"
        ));
        assert!(!is_string_type_error("[{'type': 'int_parsing'}]"));
        assert!(!is_string_type_error(""));
    }

    #[test]
    fn the_streak_advances_only_while_the_call_repeats() {
        let mut snapshot = StreakSnapshot::default();
        let mut counts = Vec::new();
        for _ in 0..3 {
            let update = apply_consecutive_error_cap(
                &snapshot,
                "Write",
                DispatchErrorKind::Execution,
                "disk is full",
                &caps(),
            );
            counts.push(update.consecutive.count);
            snapshot.consecutive = Some(update.consecutive);
        }
        assert_eq!(counts, vec![1, 2, 3]);

        let switched = apply_consecutive_error_cap(
            &snapshot,
            "Read",
            DispatchErrorKind::Execution,
            "disk is full",
            &caps(),
        );
        assert_eq!(switched.consecutive.count, 1);
    }

    #[test]
    fn the_generic_cap_rewrites_the_error_at_its_threshold() {
        let mut snapshot = StreakSnapshot::default();
        let mut last = None;
        for _ in 0..4 {
            let update = apply_consecutive_error_cap(
                &snapshot,
                "Write",
                DispatchErrorKind::Execution,
                "disk is full",
                &caps(),
            );
            snapshot.consecutive = Some(update.consecutive.clone());
            last = Some(update);
        }
        let last = last.expect("four attempts");
        assert_eq!(last.kind, DispatchErrorKind::ConsecutiveErrorCap);
        assert!(
            last.message
                .starts_with("This tool+error combination repeated 4 consecutive")
        );
        assert!(last.message.ends_with("disk is full"));
        assert!(last.capped);
    }

    #[test]
    fn a_sandbox_streak_arms_the_nudge_once_and_only_at_the_threshold() {
        let mut snapshot = StreakSnapshot::default();
        let mut armed = Vec::new();
        for _ in 0..5 {
            let update = apply_consecutive_error_cap(
                &snapshot,
                "Bash",
                DispatchErrorKind::Execution,
                "sandbox dispatch failed: supervisor returned 502",
                &caps(),
            );
            armed.push(update.arm_sandbox_injection);
            snapshot.consecutive = Some(update.consecutive.clone());
            snapshot.sandbox_down = update.sandbox_down.clone();
        }
        assert_eq!(armed, vec![false, false, true, false, false]);
    }

    #[test]
    fn a_different_failure_breaks_the_sandbox_streak() {
        let mut snapshot = StreakSnapshot::default();
        let update = apply_consecutive_error_cap(
            &snapshot,
            "Bash",
            DispatchErrorKind::Execution,
            "SandboxUnreachable",
            &caps(),
        );
        assert!(update.sandbox_down.is_some());
        snapshot.sandbox_down = update.sandbox_down;
        snapshot.consecutive = Some(update.consecutive);
        let broken = apply_consecutive_error_cap(
            &snapshot,
            "Bash",
            DispatchErrorKind::Execution,
            "ordinary failure",
            &caps(),
        );
        assert!(broken.sandbox_down.is_none());
        assert!(!broken.arm_sandbox_injection);
    }

    #[test]
    fn the_shape_cap_fires_before_the_generic_one() {
        let message = "tool 'Write': invalid arguments: [{'type': 'string_type'}]";
        let mut snapshot = StreakSnapshot::default();
        let mut last = None;
        for _ in 0..3 {
            let update = apply_consecutive_error_cap(
                &snapshot,
                "Write",
                DispatchErrorKind::Validation,
                message,
                &caps(),
            );
            snapshot.consecutive = Some(update.consecutive.clone());
            snapshot.string_type = update.string_type.clone();
            last = Some(update);
        }
        let last = last.expect("three attempts");
        assert_eq!(last.kind, DispatchErrorKind::ConsecutiveErrorCap);
        assert!(
            last.message
                .starts_with("TERMINAL: 'Write' rejected 3 consecutive")
        );
        assert!(last.message.contains("Original error:"));
    }

    #[test]
    fn switching_tool_restarts_the_shape_streak() {
        let message = "invalid arguments: [{'type': 'missing'}]";
        let mut snapshot = StreakSnapshot::default();
        let first = apply_consecutive_error_cap(
            &snapshot,
            "Write",
            DispatchErrorKind::Validation,
            message,
            &caps(),
        );
        snapshot.string_type = first.string_type;
        snapshot.consecutive = Some(first.consecutive);
        let switched = apply_consecutive_error_cap(
            &snapshot,
            "Edit",
            DispatchErrorKind::Validation,
            message,
            &caps(),
        );
        assert_eq!(switched.string_type.expect("a fresh streak").count, 1);
    }

    #[test]
    fn a_failure_of_another_shape_clears_the_shape_streak() {
        let mut snapshot = StreakSnapshot::default();
        snapshot.string_type = Some(StringTypeState {
            tool_name: Some("Write".to_string()),
            count: 2,
        });
        let update = apply_consecutive_error_cap(
            &snapshot,
            "Write",
            DispatchErrorKind::Execution,
            "disk is full",
            &caps(),
        );
        assert!(update.string_type.is_none());
    }

    #[test]
    fn a_soft_cap_says_reached_once_and_exceeded_after() {
        assert!(soft_cap_warning("Bash", 3, 2).is_none());
        let reached = soft_cap_warning("Bash", 3, 3).expect("at the cap");
        assert_eq!(reached.status, "reached");
        assert!(reached.message.contains("soft cap 3 reached (call 3)"));
        let exceeded = soft_cap_warning("Bash", 3, 4).expect("past the cap");
        assert_eq!(exceeded.status, "exceeded");
        assert!(exceeded.message.contains("The tool still ran"));
        assert!(soft_cap_warning("Bash", 0, 9).is_none());
    }

    #[test]
    fn a_warning_is_appended_below_the_result_text() {
        assert_eq!(
            append_soft_cap_warning_to_content("done", "careful"),
            "done\n\n[Tool call soft-cap warning]\ncareful"
        );
        assert_eq!(
            append_soft_cap_warning_to_content("", "careful"),
            "[Tool call soft-cap warning]\ncareful"
        );
        assert_eq!(append_soft_cap_warning_to_content("done", "  "), "done");
    }

    #[test]
    fn replay_metadata_names_the_original_failure() {
        let mut extra = IndexMap::new();
        extra.insert("stage".to_string(), Value::from("hook"));
        let metadata =
            dispatch_replay_metadata(DispatchErrorKind::Permission, "blocked", Some(extra));
        assert_eq!(metadata["stage"], Value::from("hook"));
        assert_eq!(
            metadata[DISPATCH_REPLAY_ERROR_KIND_METADATA_KEY],
            Value::from("permission")
        );
        assert_eq!(
            metadata[DISPATCH_REPLAY_ERROR_MESSAGE_METADATA_KEY],
            Value::from("blocked")
        );
    }

    #[test]
    fn a_contract_block_is_recognised_and_nudged() {
        assert!(is_contract_hallucination("finalization_contract"));
        assert!(is_contract_hallucination("subagent_contract"));
        assert!(!is_contract_hallucination("FinalizationContract"));
        assert!(!is_contract_hallucination("contract"));
        let inline = contract_hallucination_hint("subagent_contract", false);
        assert!(inline.contains("<subagent_contract>...</subagent_contract>"));
        let typed = contract_hallucination_hint("finalization_contract", true);
        assert!(typed.contains("call the `Finalize` tool"));
        let untyped = contract_hallucination_hint("finalization_contract", false);
        assert!(untyped.contains("Inline it directly"));
    }
}
