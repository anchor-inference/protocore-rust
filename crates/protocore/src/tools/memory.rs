// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/tools/memory.py @ 0e80b0c.
//!
//! The agent-facing memory tools' contract: the tool names, the metadata
//! keys the host dispatcher fills, the bounds, the three input models with
//! the reference's checks (`kind` stripped and coalesced to the default kind
//! on the way in), and the pure parts of the tools: the allow-list a
//! tenant's metadata gives, which strings of a host's extra fields are
//! scanned, the line a landed write is described with.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The name of the tool that writes a memory.
pub const REMEMBER_TOOL_NAME: &str = "Remember";
/// The name of the tool that recalls memories.
pub const RECALL_TOOL_NAME: &str = "Recall";
/// The name of the tool that forgets one.
pub const FORGET_TOOL_NAME: &str = "Forget";
/// `MEMORY_TOOL_NAMES`.
pub const MEMORY_TOOL_NAMES: [&str; 3] = [REMEMBER_TOOL_NAME, RECALL_TOOL_NAME, FORGET_TOOL_NAME];

/// The context key of the default scope.
pub const MEMORY_SCOPE_CONTEXT_KEY: &str = "memory_default_scope";
/// The context key of the default scope's key.
pub const MEMORY_SCOPE_KEY_CONTEXT_KEY: &str = "memory_default_scope_key";
/// The context key of the scopes the tools may use.
pub const MEMORY_ALLOWED_SCOPES_CONTEXT_KEY: &str = "memory_allowed_scopes";
/// Per-call resolved scope-key map the host dispatcher injects for the non-session scopes
/// (user/project/agent/custom) so recall/remember can address the tenant's own bucket without the
/// model supplying the key. Value shape: `{scope_value: scope_key}` (a plain dict;
/// `MemoryScope` keys are serialised to their string value by the resolver).
pub const MEMORY_SCOPE_KEYS_CONTEXT_KEY: &str = "memory_scope_keys";
/// Defense-in-depth gate: the host dispatcher injects the resolved `memory_enabled` bool. When
/// present AND explicitly `False` the memory tools refuse with a corrective tool error even if a
/// stale visibility policy let the tool through. Absence is treated as "no opinion" (the tools run)
/// so pure-core unit tests and any non-RC caller are unaffected.
pub const MEMORY_ENABLED_CONTEXT_KEY: &str = "memory_enabled";
/// Per-call resolved store-tuning RCs: the dispatcher injects the per-tenant
/// `memory_write_similarity_threshold` / `memory_max_records_per_scope` so a pod-wide store
/// honours per-tenant config (the store's own dataclass default is only the static fallback).
/// Absent → the tool passes `None` and the store falls back to its field.
pub const MEMORY_WRITE_SIMILARITY_THRESHOLD_CONTEXT_KEY: &str = "memory_write_similarity_threshold";
/// The context key of the per-scope record cap.
pub const MEMORY_MAX_RECORDS_PER_SCOPE_CONTEXT_KEY: &str = "memory_max_records_per_scope";
/// The id the dispatcher stamps on the bag so a result can name the call it answers. Read here
/// rather than spelled inline: every key core reads off the bag is a declared one.
pub const TOOL_CALL_ID_CONTEXT_KEY: &str = "tool_call_id";

/// Defensive caps so a single tool call cannot wedge the store / blow a row.
pub const REMEMBER_TEXT_MAX_LENGTH: usize = 8000;
/// The longest recall query, in characters.
pub const RECALL_QUERY_MAX_LENGTH: usize = 2000;
/// How many memories a recall returns by default.
pub const RECALL_DEFAULT_LIMIT: i64 = 10;
/// The most a recall may return.
pub const RECALL_MAX_LIMIT: i64 = 50;
/// The kind a blank or absent `kind` becomes.
pub const DEFAULT_MEMORY_KIND: &str = "fact";
/// The longest `kind` either input takes.
pub const MEMORY_KIND_MAX_LENGTH: usize = 64;
/// The longest `memory_id` `Forget` takes.
pub const FORGET_MEMORY_ID_MAX_LENGTH: usize = 128;
/// The scope a present but empty allow-list collapses to.
pub const EMPTY_ALLOWLIST_FALLBACK: &str = "session";

/// `_normalise_kind(value)`: `None` stays `None`; a string is stripped, and a
/// blank one becomes [`DEFAULT_MEMORY_KIND`].
pub fn normalise_kind(value: Option<&str>) -> Option<String> {
    let value = value?;
    let stripped = value.trim_matches(crate::runtime::text_analysis::pystr::is_space);
    Some(if stripped.is_empty() {
        DEFAULT_MEMORY_KIND.to_owned()
    } else {
        stripped.to_owned()
    })
}

fn default_kind() -> String {
    DEFAULT_MEMORY_KIND.to_owned()
}

fn default_limit() -> i64 {
    RECALL_DEFAULT_LIMIT
}

/// `RememberInput`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct RememberInput {
    /// The fact / note / decision to remember, as a single self-contained sentence or short
    /// paragraph. Write durable, reusable knowledge (e.g. a discovered schema, an ID mapping, a
    /// convention, a lesson) — NOT raw transcript or a large data dump.
    pub text: String,
    /// Optional typed category: one of profile, preference, fact, decision, entity, reflection,
    /// skill, observation, other. Defaults to 'fact'.
    #[serde(default = "default_kind")]
    pub kind: String,
    /// Optional scope override: global, user, project, session, agent, or custom. Omit to use the
    /// tenant default (usually session). May be restricted by tenant policy.
    #[serde(default)]
    pub scope: Option<String>,
    /// Optional key for the chosen scope (e.g. a project id). Omit to use the ambient key. Ignored
    /// for the 'global' scope.
    #[serde(default)]
    pub scope_key: Option<String>,
}

/// `RecallInput`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct RecallInput {
    /// Search text. Lexical/keyword ranked — use exact tokens (SKUs, IDs, table names, paths) when
    /// you have them. Empty query returns your most recent memories in scope.
    #[serde(default)]
    pub query: String,
    /// Optional single-scope filter (global, user, project, session, agent, custom). Omit to search
    /// the tenant's default scope set.
    #[serde(default)]
    pub scope: Option<String>,
    /// Optional key for the chosen scope. Omit to use the ambient key.
    #[serde(default)]
    pub scope_key: Option<String>,
    /// Optional filter by memory kind (e.g. 'decision').
    #[serde(default)]
    pub kind: Option<String>,
    /// At most this many memories.
    #[serde(default = "default_limit")]
    pub limit: i64,
}

/// `ForgetInput`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct ForgetInput {
    /// The id of the memory to delete. Copy the 'id=' value shown for the entry in a prior recall
    /// result (or the id a remember result returned).
    pub memory_id: String,
}

fn chars(value: &str) -> usize {
    value.chars().count()
}

fn kind_bound(kind: &str) -> Result<(), String> {
    if chars(kind) > MEMORY_KIND_MAX_LENGTH {
        return Err(format!(
            "kind: String should have at most {MEMORY_KIND_MAX_LENGTH} characters"
        ));
    }
    Ok(())
}

/// Read a `RememberInput`: the field types, the bound on `kind` as given,
/// then `kind` coalesced (the reference's after-validator).
pub fn load_remember(document: Value) -> Result<RememberInput, String> {
    let mut input: RememberInput = serde_json::from_value(document).map_err(|e| e.to_string())?;
    kind_bound(&input.kind)?;
    input.kind = normalise_kind(Some(&input.kind)).unwrap_or_else(default_kind);
    Ok(input)
}

/// The field checks of `RememberInput` (`text`: 1 to 8000 characters).
pub fn check_remember(input: &RememberInput) -> Result<(), String> {
    let length = chars(&input.text);
    if length < 1 {
        return Err("text: String should have at least 1 character".to_owned());
    }
    if length > REMEMBER_TEXT_MAX_LENGTH {
        return Err(format!(
            "text: String should have at most {REMEMBER_TEXT_MAX_LENGTH} characters"
        ));
    }
    Ok(())
}

/// Pydantic's lax reading of an `int` field: a bool, an integral float and
/// a string of an integer are that integer.
fn lax_int(value: &mut Value) {
    let read = match value {
        Value::Bool(flag) => Some(i64::from(*flag)),
        Value::Number(number) if number.is_f64() => number
            .as_f64()
            .filter(|float| float.fract() == 0.0 && float.abs() < 9.0e15)
            .map(|float| float as i64),
        Value::String(text) => text
            .trim_matches(crate::runtime::text_analysis::pystr::is_space)
            .replace('_', "")
            .parse::<i64>()
            .ok(),
        _ => None,
    };
    if let Some(read) = read {
        *value = Value::from(read);
    }
}

/// Read a `RecallInput`: the field types (`limit` read as Pydantic's lax
/// `int`), the bound on `kind` as given, then `kind` coalesced.
pub fn load_recall(mut document: Value) -> Result<RecallInput, String> {
    if let Some(limit) = document.get_mut("limit") {
        lax_int(limit);
    }
    let mut input: RecallInput = serde_json::from_value(document).map_err(|e| e.to_string())?;
    if let Some(kind) = &input.kind {
        kind_bound(kind)?;
    }
    input.kind = normalise_kind(input.kind.as_deref());
    Ok(input)
}

/// The field checks of `RecallInput`.
pub fn check_recall(input: &RecallInput) -> Result<(), String> {
    if chars(&input.query) > RECALL_QUERY_MAX_LENGTH {
        return Err(format!(
            "query: String should have at most {RECALL_QUERY_MAX_LENGTH} characters"
        ));
    }
    if input.limit < 1 {
        return Err("limit: Input should be greater than or equal to 1".to_owned());
    }
    if input.limit > RECALL_MAX_LIMIT {
        return Err(format!(
            "limit: Input should be less than or equal to {RECALL_MAX_LIMIT}"
        ));
    }
    Ok(())
}

/// The field checks of `ForgetInput`.
pub fn check_forget(input: &ForgetInput) -> Result<(), String> {
    let length = chars(&input.memory_id);
    if length < 1 {
        return Err("memory_id: String should have at least 1 character".to_owned());
    }
    if length > FORGET_MEMORY_ID_MAX_LENGTH {
        return Err(format!(
            "memory_id: String should have at most {FORGET_MEMORY_ID_MAX_LENGTH} characters"
        ));
    }
    Ok(())
}

/// What the metadata holds under the allow-list key, as the reference tells
/// the shapes apart.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum AllowlistValue {
    /// The key is absent (or `None`).
    Absent,
    /// A string: comma-separated scope values.
    Text(String),
    /// A list, tuple or set: each element's `str()`.
    Items(Vec<String>),
    /// Anything else.
    Other,
}

/// `_allowed_scope_values(context)`: `None` for no restriction; otherwise
/// the allowed scope values, the session-only fallback when the list is
/// present but empty or of a type the reference does not read.
pub fn allowed_scope_values(raw: &AllowlistValue) -> Option<BTreeSet<String>> {
    let strip = |part: &str| {
        part.trim_matches(crate::runtime::text_analysis::pystr::is_space)
            .to_owned()
    };
    let values: BTreeSet<String> = match raw {
        AllowlistValue::Absent => return None,
        AllowlistValue::Text(text) => text
            .split(',')
            .map(strip)
            .filter(|part| !part.is_empty())
            .collect(),
        AllowlistValue::Items(items) => items
            .iter()
            .map(|item| strip(item))
            .filter(|part| !part.is_empty())
            .collect(),
        AllowlistValue::Other => BTreeSet::new(),
    };
    if values.is_empty() {
        return Some(BTreeSet::from([EMPTY_ALLOWLIST_FALLBACK.to_owned()]));
    }
    Some(values)
}

/// `_scannable_strings(values)`: the strings among a host's extra fields,
/// plain ones and the strings inside lists, in field order.
pub fn scannable_strings(values: &Map<String, Value>) -> Vec<String> {
    let mut found = Vec::new();
    for value in values.values() {
        match value {
            Value::String(text) => found.push(text.clone()),
            Value::Array(items) => {
                found.extend(items.iter().filter_map(Value::as_str).map(str::to_owned))
            }
            _ => {}
        }
    }
    found
}

/// `RememberTool.description_`.
pub const REMEMBER_DESCRIPTION: &str = "Save a durable fact, decision, or lesson to long-term memory so you can recall it later (this turn or a future one). Idempotent: re-saving the same fact merges or skips, never duplicates. Use for reusable knowledge (schemas, ID mappings, conventions, things that failed), not raw data dumps.";
/// `RememberTool.search_hint`.
pub const REMEMBER_SEARCH_HINT: &str = "memory remember save store fact note persist long-term память запомнить запомни сохранить заметка факт";
/// `RecallTool.description_`.
pub const RECALL_DESCRIPTION: &str = "Search your long-term memory and return the most relevant saved facts, ranked. Keyword/lexical search: pass exact tokens (SKUs, order IDs, table/column names, file paths) for precise recall. Use this before re-deriving something you may already know or before re-querying a flaky data source.";
/// `RecallTool.search_hint`.
pub const RECALL_SEARCH_HINT: &str = "memory recall search retrieve lookup saved facts память вспомнить вспомни найти поиск сохранённые факты";
/// `ForgetTool.description_`.
pub const FORGET_DESCRIPTION: &str = "Delete a saved memory by its id (idempotent \u{2014} already-gone is fine). Use to remove a fact that is now wrong or no longer useful.";
/// `ForgetTool.search_hint`.
pub const FORGET_SEARCH_HINT: &str =
    "memory forget delete remove erase память забыть забудь удалить стереть";

/// What a tool says when memory is off for the tenant
/// (`_memory_disabled_error`).
pub const MEMORY_DISABLED_TEXT: &str = "memory is disabled for this tenant; the Remember/Recall/Forget tools are unavailable. Do not call them again.";

/// What a tool says when no memory matched.
pub const NO_MATCHING_MEMORIES_TEXT: &str = "No matching memories.";

/// `_blocked_write_error`: the text of a write the scanner refused.
pub fn blocked_write_text(threat: &str) -> String {
    format!(
        "memory write blocked: the text matched a content-safety pattern ({threat}). Rewrite it as a plain factual note without instruction-like or exfiltration content, then retry."
    )
}

/// `_resolve_scope`: the scope the model named is not one there is.
pub fn unknown_scope_text(scope_repr: &str, valid: &[String]) -> String {
    format!(
        "unknown memory scope {scope_repr}; valid: {}",
        valid.join(", ")
    )
}

/// `_resolve_scope`: the tenant's allow-list refuses the scope.
pub fn scope_not_permitted_text(scope: &str, allowed: &BTreeSet<String>) -> String {
    let allowed: Vec<&str> = allowed.iter().map(String::as_str).collect();
    format!(
        "memory scope '{scope}' not permitted for this tenant; allowed: {}",
        allowed.join(", ")
    )
}

/// `_resolve_scope`: a scope that needs a key has none.
pub fn scope_key_required_text(scope: &str) -> String {
    format!(
        "scope_key required for memory scope '{scope}': no key was supplied and none is resolvable for this scope. Pass an explicit 'scope_key', or use the 'session' / 'global' scope."
    )
}

/// `RememberTool.describe_write(result, scope)`.
pub fn describe_write(decision: &str, memory_id: &str, scope: &str, kind: &str) -> String {
    format!("{decision} memory {memory_id} (scope={scope}; kind={kind})")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn kind_is_stripped_and_coalesced() {
        assert_eq!(normalise_kind(None), None);
        assert_eq!(normalise_kind(Some("  ")).as_deref(), Some("fact"));
        assert_eq!(
            normalise_kind(Some(" decision ")).as_deref(),
            Some("decision")
        );
        let input = load_remember(json!({"text": "t", "kind": ""})).unwrap();
        assert_eq!(input.kind, "fact");
        let input = load_recall(json!({"kind": " "})).unwrap();
        assert_eq!(input.kind.as_deref(), Some("fact"));
        assert!(load_remember(json!({"text": "t", "kind": "k".repeat(65)})).is_err());
    }

    #[test]
    fn an_empty_allowlist_locks_to_session() {
        assert_eq!(allowed_scope_values(&AllowlistValue::Absent), None);
        let session = Some(BTreeSet::from(["session".to_owned()]));
        assert_eq!(
            allowed_scope_values(&AllowlistValue::Text(" , ,".into())),
            session
        );
        assert_eq!(
            allowed_scope_values(&AllowlistValue::Items(vec![])),
            session
        );
        assert_eq!(allowed_scope_values(&AllowlistValue::Other), session);
        assert_eq!(
            allowed_scope_values(&AllowlistValue::Text("user, session".into())),
            Some(BTreeSet::from(["session".to_owned(), "user".to_owned()]))
        );
    }

    #[test]
    fn the_texts_the_model_reads_are_the_references() {
        let allowed = BTreeSet::from(["session".to_owned(), "user".to_owned()]);
        assert_eq!(
            scope_not_permitted_text("global", &allowed),
            "memory scope 'global' not permitted for this tenant; allowed: session, user"
        );
        assert_eq!(
            unknown_scope_text("'x'", &["global".into(), "user".into()]),
            "unknown memory scope 'x'; valid: global, user"
        );
        assert!(
            scope_key_required_text("user")
                .starts_with("scope_key required for memory scope 'user':")
        );
        assert!(blocked_write_text("p1").contains("(p1). Rewrite it"));
    }

    #[test]
    fn extra_strings_are_found_in_lists_too() {
        let extra = json!({"tags": ["a", 1, "b"], "source": "s", "n": 3});
        assert_eq!(
            scannable_strings(extra.as_object().unwrap()),
            vec!["a", "b", "s"]
        );
    }
}
