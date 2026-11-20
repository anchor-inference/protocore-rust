// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/providers/openai_compat/failures.py @ 0e80b0c:
//! reading a refusal, from status, body and headers to the core's verdict.
//!
//! Everything here is a pure function of the response.

use std::collections::BTreeMap;
use std::sync::LazyLock;
use std::time::{Duration, SystemTime};

use protocore::contracts::llm::{
    LlmError, LlmErrorKind, ProviderFailure, ProviderFailureReason as R,
};
use protocore::providers::text_tool_calls::py_strip;
use protocore::runtime::text_analysis::pyre::{self, Captures, Regex};
use serde_json::{Map, Value};

use crate::util::{as_int, head, json_loads, py_str, truthy};

/// The longest wait a server's header is believed for.
pub const MAX_STATED_WAIT_SECONDS: f64 = 86_400.0;

const CONTEXT_MARKERS: &[&str] = &[
    "context length",
    "context_length",
    "maximum context",
    "context window",
    "exceeds the available context size",
    "exceed_context_size",
    "prompt is too long",
    "too many tokens",
    "reduce the length",
    "exceeds the model",
];

const BILLING_CODES: &[&str] = &[
    "insufficient_quota",
    "billing_hard_limit_reached",
    "billing_not_active",
    "billing_error",
];
const RATE_CODES: &[&str] = &[
    "rate_limit_error",
    "rate_limit_exceeded",
    "requests_limit_exceeded",
    "tokens_limit_exceeded",
];
const OVERLOAD_CODES: &[&str] = &["overloaded_error", "capacity_exceeded", "server_overloaded"];
const AUTH_CODES: &[&str] = &[
    "authentication_error",
    "permission_error",
    "invalid_api_key",
];
const POLICY_CODES: &[&str] = &["content_policy_violation", "content_filter"];

const MODEL_MARKERS: &[&str] = &[
    "model_not_found",
    "does not support this model",
    "model does not exist",
    "no such model",
    "unknown model",
];

/// `ErrorBody`: what an error body says. Empty strings for what it does not
/// say.
#[derive(Clone, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct ErrorBody {
    /// The error's `type` field.
    pub r#type: String,
    /// The error's `code` field (a string, or a number read as one).
    pub code: String,
    /// The human-readable `message`.
    pub message: String,
    /// The rest of the error object, when the body carries one.
    pub fields: Option<Map<String, Value>>,
}

/// `read_error_body`: parse an error body; an unreadable one says nothing
/// beyond its text.
pub fn read_error_body(text: &str) -> ErrorBody {
    let Some(data) = json_loads(text) else {
        return ErrorBody {
            message: head(py_strip(text), 500).to_owned(),
            ..ErrorBody::default()
        };
    };
    let Value::Object(map) = data else {
        return ErrorBody::default();
    };
    let error = match map.get("error") {
        Some(inner) => inner.clone(),
        None => Value::Object(map),
    };
    match error {
        Value::String(message) => ErrorBody {
            message,
            ..ErrorBody::default()
        },
        Value::Object(fields) => {
            let spoken = |key: &str| {
                fields
                    .get(key)
                    .filter(|value| truthy(value))
                    .map(py_str)
                    .unwrap_or_default()
            };
            ErrorBody {
                r#type: spoken("type"),
                code: match fields.get("code") {
                    None | Some(Value::Null) => String::new(),
                    Some(code) => py_str(code),
                },
                message: spoken("message"),
                fields: Some(fields),
            }
        }
        _ => ErrorBody::default(),
    }
}

/// `is_context_overflow`: whether a refusal says the prompt did not fit.
pub fn is_context_overflow(status: i64, text: &str) -> bool {
    if !matches!(status, 400 | 413 | 422 | 500) {
        return false;
    }
    let lowered = text.to_lowercase();
    CONTEXT_MARKERS
        .iter()
        .any(|marker| lowered.contains(marker))
}

fn ci(pattern: &str) -> Regex {
    // `re.compile(pattern, re.IGNORECASE)`, read as `re` reads it (`pyre`).
    pyre::compile(pattern, true).expect("the pattern is a literal of this file")
}

/// `pattern.search(text)`: a pattern that fails at run time (a backtrack
/// limit) finds nothing.
fn search<'t>(pattern: &Regex, text: &'t str) -> Option<Captures<'t>> {
    pattern.captures(text)
}

static WINDOW: LazyLock<Regex> = LazyLock::new(|| ci(r"maximum context length is (\d+) tokens"));
static SPLIT: LazyLock<Regex> = LazyLock::new(|| {
    ci(r"\((\d+) (?:tokens )?in the messages, (\d+) (?:tokens )?in the completion\)")
});
static MESSAGES_RESULTED: LazyLock<Regex> =
    LazyLock::new(|| ci(r"your messages resulted in (\d+) tokens"));
static OUTPUT_AND_PROMPT: LazyLock<Regex> = LazyLock::new(|| {
    ci(r"you requested (\d+) output tokens and your prompt contains at least (\d+) input tokens")
});
static ANTHROPIC: LazyLock<Regex> =
    LazyLock::new(|| ci(r"prompt is too long: (\d+) tokens > (\d+) maximum"));
static LLAMA_CPP: LazyLock<Regex> = LazyLock::new(|| {
    ci(r"request \((\d+) tokens\) exceeds the available context size \((\d+) tokens\)")
});

fn number(captures: &Captures<'_>, group: usize) -> i64 {
    captures[group].parse().unwrap_or(i64::MAX)
}

/// The sizes a context refusal states, under the keyword names of
/// `LLMContextWindowExceeded`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct OverflowSizes {
    /// The model's context window, in tokens, when the refusal states it.
    pub context_window: Option<i64>,
    /// The prompt's size in tokens, when the refusal states it.
    pub input_tokens: Option<i64>,
    /// The output the request asked for, in tokens, when the refusal states it.
    pub requested_output_tokens: Option<i64>,
}

/// `context_overflow_sizes`.
pub fn context_overflow_sizes(text: &str) -> OverflowSizes {
    let mut sizes = OverflowSizes::default();
    let body = read_error_body(text);
    if let Some(fields) = &body.fields {
        let positive = |key: &str| {
            fields
                .get(key)
                .filter(|value| !value.is_boolean())
                .and_then(as_int)
                .filter(|n| *n > 0)
        };
        if let Some(window) = positive("n_ctx") {
            sizes.context_window = Some(window);
        }
        if let Some(prompt) = positive("n_prompt_tokens") {
            sizes.input_tokens = Some(prompt);
        }
    }
    if let Some(m) = search(&WINDOW, text) {
        sizes.context_window = Some(number(&m, 1));
    }
    if let Some(m) = search(&SPLIT, text) {
        sizes.input_tokens = Some(number(&m, 1));
        sizes.requested_output_tokens = Some(number(&m, 2));
    } else if let Some(m) = search(&OUTPUT_AND_PROMPT, text) {
        sizes.requested_output_tokens = Some(number(&m, 1));
        sizes.input_tokens = Some(number(&m, 2));
    } else if let Some(m) = search(&MESSAGES_RESULTED, text) {
        sizes.input_tokens = Some(number(&m, 1));
    }
    if let Some(m) = search(&ANTHROPIC, text) {
        sizes.input_tokens = Some(number(&m, 1));
        sizes.context_window = Some(number(&m, 2));
    }
    if let Some(m) = search(&LLAMA_CPP, text) {
        sizes.input_tokens = Some(number(&m, 1));
        sizes.context_window = Some(number(&m, 2));
    }
    sizes
}

static DURATION: LazyLock<Regex> = LazyLock::new(|| {
    pyre::compile(
        r"^(?:(\d+(?:\.\d+)?)h)?(?:(\d+(?:\.\d+)?)m(?!s))?(?:(\d+(?:\.\d+)?)s)?(?:(\d+(?:\.\d+)?)ms)?$",
        false,
    )
    .expect("the pattern is a literal of this file")
});

/// `_duration_seconds`: a Go-style duration (`6m0s`, `1.5s`, `20ms`).
fn duration_seconds(value: &str) -> Option<f64> {
    let captures = DURATION.captures(py_strip(value))?;
    let mut parts = [0.0f64; 4];
    let mut any = false;
    for (slot, part) in parts.iter_mut().zip(1..=4) {
        if let Some(found) = captures.get(part) {
            any = true;
            *slot = found.as_str().parse().ok()?;
        }
    }
    any.then(|| parts[0] * 3600.0 + parts[1] * 60.0 + parts[2] + parts[3] / 1000.0)
}

fn bounded(seconds: Option<f64>) -> Option<f64> {
    seconds.filter(|s| !(*s <= 0.0 || *s > MAX_STATED_WAIT_SECONDS))
}

/// `float(text)` of Python for the shapes a header carries.
fn python_float(text: &str) -> Option<f64> {
    let trimmed = py_strip(text);
    if trimmed.contains('_') {
        // `1_0` reads as 10; underscores only between digits.
        let valid = !trimmed.starts_with('_')
            && !trimmed.ends_with('_')
            && !trimmed.contains("__")
            && trimmed
                .chars()
                .all(|c| c.is_ascii_digit() || matches!(c, '_' | '.' | 'e' | 'E' | '+' | '-'));
        if !valid {
            return None;
        }
        return trimmed.replace('_', "").parse().ok();
    }
    trimmed.parse().ok()
}

/// `retry_after_seconds`: the wait the server asked for, in seconds from
/// `now`, or `None`. `headers` carry any case.
pub fn retry_after_seconds(
    headers: &BTreeMap<String, String>,
    status: i64,
    now: SystemTime,
) -> Option<f64> {
    let lowered: BTreeMap<String, &str> = headers
        .iter()
        .map(|(key, value)| (key.to_lowercase(), py_strip(value)))
        .collect();
    if let Some(stated) = lowered.get("retry-after-ms")
        && let Some(waited) = bounded(python_float(stated).map(|ms| ms / 1000.0))
    {
        return Some(waited);
    }
    if let Some(stated) = lowered
        .get("retry-after")
        .filter(|stated| !stated.is_empty())
    {
        if let Some(seconds) = python_float(stated) {
            return bounded(Some(seconds));
        }
        if let Ok(instant) = httpdate::parse_http_date(stated) {
            let delta = match instant.duration_since(now) {
                Ok(ahead) => ahead.as_secs_f64(),
                Err(behind) => -behind.duration().as_secs_f64(),
            };
            return bounded(Some(delta));
        }
    }
    if status != 429 {
        return None;
    }
    let known: Vec<f64> = ["x-ratelimit-reset-requests", "x-ratelimit-reset-tokens"]
        .iter()
        .filter_map(|key| lowered.get(*key))
        .filter_map(|value| duration_seconds(value))
        .collect();
    bounded(known.into_iter().reduce(f64::max))
}

/// Whether `names` shares an element with `codes`.
fn names_any(names: &[&str; 2], codes: &[&str]) -> bool {
    names.iter().any(|name| codes.contains(name))
}

/// `classify_failure`: the verdict on a request the endpoint answered with
/// `status` and `text`. `constrained` says the request carried a
/// structured-output constraint.
pub fn classify_failure(
    status: i64,
    text: &str,
    headers: &BTreeMap<String, String>,
    constrained: bool,
) -> ProviderFailure {
    let body = read_error_body(text);
    let kind = body.r#type.to_lowercase();
    let code = body.code.to_lowercase();
    let names = [kind.as_str(), code.as_str()];
    let lowered = format!("{code} {kind} {}", body.message).to_lowercase();
    let message = if body.message.is_empty() {
        head(py_strip(text), 500).to_owned()
    } else {
        body.message.clone()
    };
    let wait = retry_after_seconds(headers, status, SystemTime::now());

    let verdict =
        |reason: R, retryable: bool| ProviderFailure::new(reason, retryable, message.clone());
    let waiting = |reason: R| ProviderFailure {
        retry_after_seconds: wait,
        ..verdict(reason, true)
    };

    if status == 402 || names_any(&names, BILLING_CODES) {
        return verdict(R::Billing, false);
    }
    if matches!(status, 401 | 403) || names_any(&names, AUTH_CODES) {
        return verdict(R::Auth, false);
    }
    if names_any(&names, POLICY_CODES) {
        return verdict(R::ProviderPolicyBlocked, false);
    }
    if status == 429 || names_any(&names, RATE_CODES) {
        return waiting(R::RateLimit);
    }
    if matches!(status, 408 | 504) {
        return waiting(R::Timeout);
    }
    if matches!(status, 503 | 529) || names_any(&names, OVERLOAD_CODES) {
        return waiting(R::Overloaded);
    }
    if status == 404 || MODEL_MARKERS.iter().any(|marker| lowered.contains(marker)) {
        return verdict(R::ModelNotFound, false);
    }
    if is_context_overflow(status, text) {
        return verdict(R::ContextOverflow, false);
    }
    if status == 413 {
        return verdict(R::PayloadTooLarge, false);
    }
    if (400..500).contains(&status) {
        return ProviderFailure {
            should_fallback: constrained,
            ..verdict(R::FormatError, false)
        };
    }
    waiting(R::ServerError)
}

/// `stream_error_status`: the status an error reported inside a stream
/// stands for.
pub fn stream_error_status(chunk_error: &Value) -> i64 {
    if let Value::Object(map) = chunk_error
        && let Some(code) = map
            .get("code")
            .filter(|code| !code.is_boolean())
            .and_then(as_int)
        && (400..=599).contains(&code)
    {
        return code;
    }
    500
}

/// `error_for_response`: the error to raise for a refused request, verdict
/// attached.
pub fn error_for_response(
    endpoint_name: &str,
    status: i64,
    text: &str,
    headers: &BTreeMap<String, String>,
    constrained: bool,
) -> LlmError {
    if is_context_overflow(status, text) {
        let body = read_error_body(text);
        let said = if body.message.is_empty() {
            head(text, 300).to_owned()
        } else {
            body.message
        };
        let sizes = context_overflow_sizes(text);
        return LlmError::context_window_exceeded(
            format!("{endpoint_name}: HTTP {status}: {said}"),
            sizes.context_window,
            sizes.input_tokens,
            sizes.requested_output_tokens,
        );
    }
    let failure = classify_failure(status, text, headers, constrained);
    let mut said = format!(
        "{endpoint_name}: HTTP {status}: {}",
        head(&failure.provider_message, 500)
    );
    let body = read_error_body(text);
    // A numeric code repeats the status; a named one is what to search for.
    if !body.code.is_empty() && !body.code.chars().all(char::is_numeric) {
        said = format!("{said} ({})", body.code);
    }
    let kind = match failure.reason {
        R::RateLimit => LlmErrorKind::RateLimit,
        R::Timeout => LlmErrorKind::Timeout,
        _ => LlmErrorKind::Provider,
    };
    LlmError::new(kind, said, None, Some(failure))
}

/// The longest wait expressed as a `Duration`, for callers that sleep.
pub fn as_duration(seconds: f64) -> Duration {
    // `clamp` keeps a NaN, which `from_secs_f64` refuses with a panic.
    if seconds.is_nan() {
        return Duration::ZERO;
    }
    Duration::from_secs_f64(seconds.clamp(0.0, MAX_STATED_WAIT_SECONDS))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn retry_after_prefers_ms_then_seconds_then_date() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let h = headers(&[("Retry-After-Ms", "1500"), ("Retry-After", "9")]);
        assert_eq!(retry_after_seconds(&h, 429, now), Some(1.5));
        let h = headers(&[("retry-after", "7")]);
        assert_eq!(retry_after_seconds(&h, 503, now), Some(7.0));
        let date = httpdate::fmt_http_date(now + Duration::from_secs(30));
        let h = headers(&[("retry-after", &date)]);
        assert_eq!(retry_after_seconds(&h, 503, now), Some(30.0));
        let h = headers(&[("retry-after", "100000")]);
        assert_eq!(retry_after_seconds(&h, 503, now), None);
    }

    #[test]
    fn rate_window_headers_only_on_429() {
        let now = SystemTime::now();
        let h = headers(&[
            ("x-ratelimit-reset-requests", "1s"),
            ("x-ratelimit-reset-tokens", "6m0s"),
        ]);
        assert_eq!(retry_after_seconds(&h, 429, now), Some(360.0));
        assert_eq!(retry_after_seconds(&h, 500, now), None);
        assert_eq!(duration_seconds("20ms"), Some(0.02));
        assert_eq!(duration_seconds("1.5s"), Some(1.5));
        assert_eq!(duration_seconds("nonsense"), None);
    }

    #[test]
    fn statuses_classify() {
        let none = BTreeMap::new();
        let f = classify_failure(429, "{}", &none, false);
        assert_eq!((f.reason, f.retryable), (R::RateLimit, true));
        let f = classify_failure(400, "{\"error\":{\"message\":\"bad\"}}", &none, true);
        assert_eq!(
            (f.reason, f.retryable, f.should_fallback),
            (R::FormatError, false, true)
        );
        let f = classify_failure(500, "boom", &none, false);
        assert_eq!(
            (f.reason, f.retryable, f.provider_message.as_str()),
            (R::ServerError, true, "boom")
        );
        let f = classify_failure(
            429,
            "{\"error\":{\"code\":\"insufficient_quota\"}}",
            &none,
            false,
        );
        assert_eq!(f.reason, R::Billing);
    }

    #[test]
    fn context_overflow_raises_the_window_error() {
        let text = "{\"error\":{\"message\":\"maximum context length is 32768 tokens. However, you requested 33000 tokens (30000 in the messages, 3000 in the completion)\"}}";
        let error = error_for_response("ep", 400, text, &BTreeMap::new(), false);
        assert_eq!(error.kind, LlmErrorKind::ContextWindowExceeded);
        assert_eq!(
            (
                error.context_window(),
                error.input_tokens(),
                error.requested_output_tokens()
            ),
            (Some(32768), Some(30000), Some(3000))
        );
    }

    #[test]
    fn named_codes_are_appended() {
        let text = "{\"error\":{\"code\":\"rate_limit_exceeded\",\"message\":\"slow down\"}}";
        let error = error_for_response("ep", 429, text, &BTreeMap::new(), false);
        assert_eq!(error.kind, LlmErrorKind::RateLimit);
        assert_eq!(
            error.message,
            "ep: HTTP 429: slow down (rate_limit_exceeded)"
        );
    }

    #[test]
    fn stream_error_codes() {
        assert_eq!(stream_error_status(&serde_json::json!({"code": 429})), 429);
        assert_eq!(stream_error_status(&serde_json::json!({"code": "x"})), 500);
        assert_eq!(stream_error_status(&serde_json::json!("x")), 500);
    }
}
