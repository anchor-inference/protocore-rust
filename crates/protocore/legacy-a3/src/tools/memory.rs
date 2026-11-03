// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The agent-facing memory verbs: remember, recall, forget.
//!
//! Three verbs and no more. Recall doubles as search — it IS a ranked lexical
//! query — so a separate search verb would be surface without behaviour. The
//! complexity lives inside the subsystem rather than in the tool list.
//!
//! These live in core because the memory contract does: unlike a tool that
//! needs a queue and an event bus, a memory tool can hold its store directly
//! and keep all of its behaviour universal.
//!
//! **Scope resolution.** The tools are scope-aware and never hard-code a scope
//! policy. They read the ambient scope and its key from the call's helper bag,
//! which a host populates from the tenant's configuration, and fall back to
//! the session — the most isolated thing they can be sure of.
//!
//! **Untrusted content.** A memory's text is written by a model, possibly in
//! another session, and it re-enters context on recall. It is scanned on the
//! way in and on the way out: a flagged write is refused so poison never
//! reaches the store, and a flagged row is replaced by a placeholder rather
//! than rendered back into the prompt.
//!
//! **Nothing here aborts a run.** A store that is unavailable becomes an error
//! tool result the model can read and route around, not a dispatch failure.

use indexmap::{IndexMap, IndexSet};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::contracts::memory::{DEFAULT_RECALL_SCOPES, MemoryScope};

// ---- the names the model sees -------------------------------------------

pub const REMEMBER_TOOL_NAME: &str = "Remember";
pub const RECALL_TOOL_NAME: &str = "Recall";
pub const FORGET_TOOL_NAME: &str = "Forget";

pub const MEMORY_TOOL_NAMES: [&str; 3] = [REMEMBER_TOOL_NAME, RECALL_TOOL_NAME, FORGET_TOOL_NAME];

// ---- the helper-bag keys a host fills in --------------------------------
//
// Core reads them and never decides their values: what a tenant's default
// scope is, and which scopes it may reach, are configuration.

pub const MEMORY_SCOPE_CONTEXT_KEY: &str = "memory_default_scope";
pub const MEMORY_SCOPE_KEY_CONTEXT_KEY: &str = "memory_default_scope_key";
pub const MEMORY_ALLOWED_SCOPES_CONTEXT_KEY: &str = "memory_allowed_scopes";
/// The per-call resolved key for each non-session scope, so a recall can
/// address the tenant's own bucket without the model supplying the key.
pub const MEMORY_SCOPE_KEYS_CONTEXT_KEY: &str = "memory_scope_keys";
/// A gate of last resort. The advertisement policy is the primary control — a
/// tenant with memory off never sees these tools — and this catches a direct
/// call that got past it: a stale whitelist, a replayed transcript. Absence
/// means no opinion, so a caller that knows nothing about the flag still runs.
pub const MEMORY_ENABLED_CONTEXT_KEY: &str = "memory_enabled";
/// Per-call store tuning, so one process-wide store honours per-tenant
/// configuration rather than only its own static default.
pub const MEMORY_WRITE_SIMILARITY_THRESHOLD_CONTEXT_KEY: &str = "memory_write_similarity_threshold";
pub const MEMORY_MAX_RECORDS_PER_SCOPE_CONTEXT_KEY: &str = "memory_max_records_per_scope";

// ---- defensive caps ------------------------------------------------------

pub const REMEMBER_TEXT_MAX_LENGTH: i64 = 8000;
pub const RECALL_QUERY_MAX_LENGTH: i64 = 2000;
pub const RECALL_DEFAULT_LIMIT: i64 = 10;
pub const RECALL_MAX_LIMIT: i64 = 50;

/// What a blank kind means.
///
/// The idempotency bucket is keyed on the kind, so a blank one MUST land in
/// the same bucket the default produces. Otherwise the same fact saved once
/// with no kind and once with the default kind sits in two buckets, the
/// de-duplication silently stops working, and a recall filtered on the blank
/// kind can never reach either.
pub const DEFAULT_MEMORY_KIND: &str = "fact";

/// Strip a kind and read a blank one as the default.
///
/// Nothing stays nothing — that is the recall filter's "no filter" — but a
/// present blank becomes the default kind rather than the empty string.
pub fn normalise_kind(value: Option<&str>) -> Option<String> {
    let value = value?;
    let stripped = value.trim();
    Some(if stripped.is_empty() {
        DEFAULT_MEMORY_KIND.to_string()
    } else {
        stripped.to_string()
    })
}

/// The safe fallback when a tenant's allow-list is present but empty.
///
/// A blanked allow-list means "lock memory down", NOT "no restriction", so it
/// collapses to the single most isolated scope rather than being read as
/// allowing everything.
pub const EMPTY_ALLOWLIST_FALLBACK: &str = "session";

/// What a tenant's allow-list says, when it says anything.
///
/// Absent and present-but-empty are deliberately different answers: the first
/// is no restriction at all, the second is the tightest restriction there is.
/// Conflating them turns an operator locking memory down into an operator
/// opening every scope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AllowedScopes {
    Absent,
    Restricted(IndexSet<String>),
}

impl AllowedScopes {
    fn from_values(values: IndexSet<String>) -> Self {
        if values.is_empty() {
            let mut fallback = IndexSet::new();
            fallback.insert(EMPTY_ALLOWLIST_FALLBACK.to_string());
            return Self::Restricted(fallback);
        }
        Self::Restricted(values)
    }

    /// The comma-separated form, as a scope setting is written.
    pub fn from_text(raw: &str) -> Self {
        Self::from_values(
            raw.split(',')
                .map(str::trim)
                .filter(|part| !part.is_empty())
                .map(str::to_string)
                .collect(),
        )
    }

    /// The list form, as a dispatcher injects it.
    pub fn from_items(items: &[String]) -> Self {
        Self::from_values(
            items
                .iter()
                .map(|item| item.trim().to_string())
                .filter(|item| !item.is_empty())
                .collect(),
        )
    }

    /// A present allow-list of a shape nobody can read.
    ///
    /// Fails closed to the safe set rather than being read as allow-all.
    pub fn uninterpretable() -> Self {
        Self::from_values(IndexSet::new())
    }

    pub fn permits(&self, scope: &str) -> bool {
        match self {
            Self::Absent => true,
            Self::Restricted(values) => values.contains(scope),
        }
    }

    /// The permitted names in sorted order, for a message that lists them.
    pub fn sorted(&self) -> Vec<String> {
        match self {
            Self::Absent => Vec::new(),
            Self::Restricted(values) => {
                let mut out: Vec<String> = values.iter().cloned().collect();
                out.sort();
                out
            }
        }
    }
}

/// Everything the scope readers need out of the call's helper bag.
#[derive(Clone, Debug, Default)]
pub struct ScopeContext {
    pub default_scope: Option<String>,
    pub default_scope_key: Option<String>,
    pub injected_keys: IndexMap<String, String>,
    pub allowed: Option<AllowedScopes>,
    pub session_id: String,
}

impl ScopeContext {
    fn allow_list(&self) -> AllowedScopes {
        self.allowed.clone().unwrap_or(AllowedScopes::Absent)
    }
}

/// Resolve the scope and key one memory operation lands in.
///
/// The scope comes from the model's override, then the tenant's default, then
/// the session. Whichever it is, the allow-list applies to it: a default that
/// was configured outside the tenant's own allow-list is still outside it.
///
/// The key comes from the model's own, then the key a host resolved FOR THIS
/// SCOPE, then the tenant's default key — but that last one only when the
/// scope being asked for IS the scope that key was resolved for. A default key
/// is a user id; applying it to a project or an agent files the record under
/// an unrelated identity, and nothing about the record would ever say so.
///
/// A non-session, non-global scope with no key at all is an error the caller
/// can act on, never a silent rebind to the session: filing an agent's memory
/// under a session key mis-files it permanently.
pub fn resolve_scope(
    requested_scope: Option<&str>,
    requested_scope_key: Option<&str>,
    context: &ScopeContext,
) -> Result<(MemoryScope, String), String> {
    let scope_str = requested_scope
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or_else(|| {
            context
                .default_scope
                .clone()
                .filter(|value| !value.is_empty())
        })
        .unwrap_or_else(|| MemoryScope::Session.as_str().to_string());
    let Some(scope) = MemoryScope::ALL
        .into_iter()
        .find(|candidate| candidate.as_str() == scope_str)
    else {
        let valid: Vec<&str> = MemoryScope::ALL.iter().map(|s| s.as_str()).collect();
        return Err(format!(
            "unknown memory scope '{scope_str}'; valid: {}",
            valid.join(", ")
        ));
    };

    let allowed = context.allow_list();
    if !allowed.permits(scope.as_str()) {
        return Err(format!(
            "memory scope '{}' not permitted for this tenant; allowed: {}",
            scope.as_str(),
            allowed.sorted().join(", ")
        ));
    }

    if scope == MemoryScope::Global {
        return Ok((scope, String::new()));
    }

    let default_scope_key = match &context.default_scope {
        Some(default) if !default.is_empty() && default == scope.as_str() => {
            context.default_scope_key.clone()
        }
        _ => None,
    };

    let key = requested_scope_key
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .or_else(|| {
            context
                .injected_keys
                .get(scope.as_str())
                .filter(|value| !value.is_empty())
                .cloned()
        })
        .or_else(|| default_scope_key.filter(|value| !value.is_empty()))
        .or_else(|| {
            if scope == MemoryScope::Session {
                Some(context.session_id.clone()).filter(|value| !value.is_empty())
            } else {
                None
            }
        });

    let Some(key) = key.filter(|value| !value.is_empty()) else {
        return Err(format!(
            "scope_key required for memory scope '{}': no key was supplied and none \
is resolvable for this scope. Pass an explicit 'scope_key', or use the \
'session' / 'global' scope.",
            scope.as_str()
        ));
    };
    Ok((scope, key))
}

/// The best-effort key for every scope a default recall could reach.
///
/// The session key is always known. A host may have resolved others, and both
/// the per-scope map and the single default are folded in. A scope with no
/// resolvable key is simply left out — the store skips a non-global scope it
/// cannot address, so nothing can leak across keys.
pub fn ambient_scope_keys(context: &ScopeContext) -> IndexMap<MemoryScope, String> {
    let mut keys: IndexMap<MemoryScope, String> = IndexMap::new();
    keys.insert(MemoryScope::Session, context.session_id.clone());
    for (scope_value, scope_key) in &context.injected_keys {
        if scope_key.is_empty() {
            continue;
        }
        if let Some(scope) = MemoryScope::ALL
            .into_iter()
            .find(|candidate| candidate.as_str() == scope_value)
        {
            keys.insert(scope, scope_key.clone());
        }
    }
    if let (Some(scope_str), Some(scope_key)) = (&context.default_scope, &context.default_scope_key)
        && !scope_str.is_empty()
        && !scope_key.is_empty()
        && let Some(scope) = MemoryScope::ALL
            .into_iter()
            .find(|candidate| candidate.as_str() == scope_str)
    {
        keys.insert(scope, scope_key.clone());
    }
    keys
}

/// The default recall fan-out, clipped to what the tenant may reach.
///
/// Nothing means no allow-list, and the store uses its own defaults. An EMPTY
/// list means the allow-list permits no scope this call can address, and the
/// caller must skip the query entirely — handing an empty list to the store
/// would be read as "use the defaults", which is the opposite. A tenant whose
/// allow-list excludes the session must not have the session put back.
pub fn allowed_recall_scopes(context: &ScopeContext) -> Option<Vec<MemoryScope>> {
    let allowed = context.allowed.as_ref()?;
    let resolvable = ambient_scope_keys(context);
    let mut clipped = Vec::new();
    for scope in DEFAULT_RECALL_SCOPES {
        if !allowed.permits(scope.as_str()) {
            continue;
        }
        // Global is always addressable through its fixed empty key; any other
        // scope needs a concrete one, or the store cannot bucket it.
        if scope == MemoryScope::Global || resolvable.contains_key(&scope) {
            clipped.push(scope);
        }
    }
    Some(clipped)
}

// ---- what the model reads back ------------------------------------------

/// One line of a recall result.
///
/// The store id is written inline so the model can hand it straight to the
/// forget verb: a display index alone is not addressable. It is the same id
/// the remember verb already prints, so nothing new is exposed.
pub fn recall_line(index: usize, id: &str, scope: MemoryScope, kind: &str, text: &str) -> String {
    format!("[{}] id={id} ({}/{kind}) {text}", index + 1, scope.as_str())
}

pub fn remember_result_content(
    decision: &str,
    memory_id: &str,
    scope: MemoryScope,
    kind: &str,
) -> String {
    format!(
        "{decision} memory {memory_id} (scope={}; kind={kind})",
        scope.as_str()
    )
}

pub fn forget_result_content(memory_id: &str, removed: bool) -> String {
    if removed {
        format!("forgot memory {memory_id}")
    } else {
        format!("memory {memory_id} was already absent")
    }
}

pub const NO_MATCHING_MEMORIES: &str = "No matching memories.";

pub const MEMORY_DISABLED_CONTENT: &str = "memory is disabled for this tenant; the Remember/Recall/Forget tools are \
unavailable. Do not call them again.";

/// What the model is told when its text tripped the content scan.
///
/// The scanner's short descriptor goes in, never the text itself: echoing the
/// flagged text back would put the payload into the very context the refusal
/// exists to protect.
pub fn blocked_write_content(threat: &str) -> String {
    format!(
        "memory write blocked: the text matched a content-safety pattern \
({threat}). Rewrite it as a plain factual note without instruction-like or \
exfiltration content, then retry."
    )
}

// ---- the three inputs ----------------------------------------------------

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RememberInput {
    pub text: String,
    #[serde(default = "default_kind")]
    pub kind: String,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub scope_key: Option<String>,
}

fn default_kind() -> String {
    DEFAULT_MEMORY_KIND.to_string()
}

impl RememberInput {
    /// Read the kind the way the model's blank spelling of it means.
    pub fn normalised(mut self) -> Self {
        self.kind =
            normalise_kind(Some(&self.kind)).unwrap_or_else(|| DEFAULT_MEMORY_KIND.to_string());
        self
    }

    pub fn validate(&self) -> Result<(), String> {
        let length = self.text.chars().count() as i64;
        if length < 1 {
            return Err("text should have at least 1 character".into());
        }
        if length > REMEMBER_TEXT_MAX_LENGTH {
            return Err(format!(
                "text should have at most {REMEMBER_TEXT_MAX_LENGTH} characters"
            ));
        }
        if self.kind.chars().count() as i64 > 64 {
            return Err("kind should have at most 64 characters".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecallInput {
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub scope: Option<String>,
    #[serde(default)]
    pub scope_key: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default = "default_limit")]
    pub limit: i64,
}

fn default_limit() -> i64 {
    RECALL_DEFAULT_LIMIT
}

impl RecallInput {
    pub fn normalised(mut self) -> Self {
        self.kind = normalise_kind(self.kind.as_deref());
        self
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.query.chars().count() as i64 > RECALL_QUERY_MAX_LENGTH {
            return Err(format!(
                "query should have at most {RECALL_QUERY_MAX_LENGTH} characters"
            ));
        }
        if let Some(kind) = &self.kind
            && kind.chars().count() as i64 > 64
        {
            return Err("kind should have at most 64 characters".into());
        }
        if self.limit < 1 {
            return Err("limit should be greater than or equal to 1".into());
        }
        if self.limit > RECALL_MAX_LIMIT {
            return Err(format!(
                "limit should be less than or equal to {RECALL_MAX_LIMIT}"
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForgetInput {
    pub memory_id: String,
}

impl ForgetInput {
    /// Nothing here needs coaxing into shape; the method exists so every
    /// input model is read the same way.
    pub fn normalised(self) -> Self {
        self
    }

    pub fn validate(&self) -> Result<(), String> {
        let length = self.memory_id.chars().count() as i64;
        if length < 1 {
            return Err("memory_id should have at least 1 character".into());
        }
        if length > 128 {
            return Err("memory_id should have at most 128 characters".into());
        }
        Ok(())
    }
}

// ---- the schemas the model is shown --------------------------------------
//
// Written out rather than derived: what a tool advertises is a wire contract,
// and the reference builds these from its own model declarations. They are
// pinned against the reference's output rather than trusted to a derivation
// that happens to agree today.

pub fn remember_input_json_schema() -> Value {
    json!({
        "additionalProperties": false,
        "description": "``remember`` LLM-facing input.",
        "properties": {
            "text": {
                "description": "The fact / note / decision to remember, as a single self-contained sentence or short paragraph. Write durable, reusable knowledge (e.g. a discovered schema, an ID mapping, a convention, a lesson) — NOT raw transcript or a large data dump.",
                "maxLength": REMEMBER_TEXT_MAX_LENGTH,
                "minLength": 1,
                "title": "Text",
                "type": "string"
            },
            "kind": {
                "default": DEFAULT_MEMORY_KIND,
                "description": "Optional typed category: one of profile, preference, fact, decision, entity, reflection, skill, observation, other. Defaults to 'fact'.",
                "maxLength": 64,
                "title": "Kind",
                "type": "string"
            },
            "scope": {
                "anyOf": [{"type": "string"}, {"type": "null"}],
                "default": null,
                "description": "Optional scope override: global, user, project, session, agent, or custom. Omit to use the tenant default (usually session). May be restricted by tenant policy.",
                "title": "Scope"
            },
            "scope_key": {
                "anyOf": [{"type": "string"}, {"type": "null"}],
                "default": null,
                "description": "Optional key for the chosen scope (e.g. a project id). Omit to use the ambient key. Ignored for the 'global' scope.",
                "title": "Scope Key"
            }
        },
        "required": ["text"],
        "title": "RememberInput",
        "type": "object"
    })
}

pub fn recall_input_json_schema() -> Value {
    json!({
        "additionalProperties": false,
        "description": "``recall`` LLM-facing input.",
        "properties": {
            "query": {
                "default": "",
                "description": "Search text. Lexical/keyword ranked — use exact tokens (SKUs, IDs, table names, paths) when you have them. Empty query returns your most recent memories in scope.",
                "maxLength": RECALL_QUERY_MAX_LENGTH,
                "title": "Query",
                "type": "string"
            },
            "scope": {
                "anyOf": [{"type": "string"}, {"type": "null"}],
                "default": null,
                "description": "Optional single-scope filter (global, user, project, session, agent, custom). Omit to search the tenant's default scope set.",
                "title": "Scope"
            },
            "scope_key": {
                "anyOf": [{"type": "string"}, {"type": "null"}],
                "default": null,
                "description": "Optional key for the chosen scope. Omit to use the ambient key.",
                "title": "Scope Key"
            },
            "kind": {
                "anyOf": [{"maxLength": 64, "type": "string"}, {"type": "null"}],
                "default": null,
                "description": "Optional filter by memory kind (e.g. 'decision').",
                "title": "Kind"
            },
            "limit": {
                "default": RECALL_DEFAULT_LIMIT,
                "description": "Max results (1-50). Default 10.",
                "maximum": RECALL_MAX_LIMIT,
                "minimum": 1,
                "title": "Limit",
                "type": "integer"
            }
        },
        "title": "RecallInput",
        "type": "object"
    })
}

pub fn forget_input_json_schema() -> Value {
    json!({
        "additionalProperties": false,
        "description": "``forget`` LLM-facing input.",
        "properties": {
            "memory_id": {
                "description": "The id of the memory to delete. Copy the 'id=' value shown for the entry in a prior recall result (or the id a remember result returned).",
                "maxLength": 128,
                "minLength": 1,
                "title": "Memory Id",
                "type": "string"
            }
        },
        "required": ["memory_id"],
        "title": "ForgetInput",
        "type": "object"
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> ScopeContext {
        ScopeContext {
            session_id: "sess-1".to_string(),
            ..ScopeContext::default()
        }
    }

    #[test]
    fn a_blank_kind_lands_in_the_bucket_the_default_produces() {
        assert_eq!(normalise_kind(Some("")).as_deref(), Some("fact"));
        assert_eq!(normalise_kind(Some("  ")).as_deref(), Some("fact"));
        assert_eq!(
            normalise_kind(Some(" decision ")).as_deref(),
            Some("decision")
        );
        assert_eq!(normalise_kind(None), None);
    }

    #[test]
    fn an_allow_list_that_is_absent_and_one_that_is_blank_mean_opposite_things() {
        assert!(AllowedScopes::Absent.permits("global"));
        let blanked = AllowedScopes::from_text("  , ,");
        assert!(blanked.permits("session"));
        assert!(!blanked.permits("global"));
        let listed = AllowedScopes::from_items(&["user".into(), " project ".into()]);
        assert!(listed.permits("user"));
        assert!(listed.permits("project"));
        assert!(!listed.permits("session"));
        assert!(AllowedScopes::uninterpretable().permits("session"));
        assert!(!AllowedScopes::uninterpretable().permits("user"));
        assert_eq!(
            AllowedScopes::from_text("b,a").sorted(),
            vec!["a".to_string(), "b".to_string()]
        );
    }

    #[test]
    fn nothing_named_falls_back_to_the_session_and_its_own_key() {
        let (scope, key) = resolve_scope(None, None, &ctx()).expect("resolved");
        assert_eq!(scope, MemoryScope::Session);
        assert_eq!(key, "sess-1");
    }

    #[test]
    fn the_global_scope_is_keyed_by_nothing_at_all() {
        let (scope, key) = resolve_scope(Some("global"), Some("ignored"), &ctx()).expect("ok");
        assert_eq!(scope, MemoryScope::Global);
        assert_eq!(key, "");
    }

    #[test]
    fn a_scope_nobody_recognises_is_a_correctable_error() {
        let refused = resolve_scope(Some("planet"), None, &ctx()).expect_err("refused");
        assert!(refused.contains("unknown memory scope 'planet'"));
        assert!(refused.contains("global, user, project, session, agent, custom"));
    }

    #[test]
    fn the_allow_list_applies_to_the_tenants_own_default_too() {
        let context = ScopeContext {
            default_scope: Some("user".to_string()),
            default_scope_key: Some("u1".to_string()),
            allowed: Some(AllowedScopes::from_text("session")),
            ..ctx()
        };
        let refused = resolve_scope(None, None, &context).expect_err("refused");
        assert!(refused.contains("not permitted for this tenant"));
    }

    #[test]
    fn a_default_key_is_never_borrowed_for_another_scope() {
        let context = ScopeContext {
            default_scope: Some("user".to_string()),
            default_scope_key: Some("u1".to_string()),
            ..ctx()
        };
        // Its own scope: the default key applies.
        let (scope, key) = resolve_scope(Some("user"), None, &context).expect("ok");
        assert_eq!((scope, key.as_str()), (MemoryScope::User, "u1"));
        // A different scope: refused rather than filed under the user id.
        let refused = resolve_scope(Some("project"), None, &context).expect_err("refused");
        assert!(refused.contains("scope_key required for memory scope 'project'"));
    }

    #[test]
    fn a_host_resolved_key_addresses_the_tenants_own_bucket() {
        let mut injected = IndexMap::new();
        injected.insert("project".to_string(), "p9".to_string());
        let context = ScopeContext {
            injected_keys: injected,
            ..ctx()
        };
        let (scope, key) = resolve_scope(Some("project"), None, &context).expect("ok");
        assert_eq!((scope, key.as_str()), (MemoryScope::Project, "p9"));
        // The model's own key still wins.
        let (_, explicit) = resolve_scope(Some("project"), Some("mine"), &context).expect("ok");
        assert_eq!(explicit, "mine");
    }

    #[test]
    fn the_session_is_always_addressable_and_named_first() {
        let mut injected = IndexMap::new();
        injected.insert("user".to_string(), "u1".to_string());
        injected.insert("nonsense".to_string(), "x".to_string());
        injected.insert("agent".to_string(), String::new());
        let context = ScopeContext {
            injected_keys: injected,
            default_scope: Some("project".to_string()),
            default_scope_key: Some("p1".to_string()),
            ..ctx()
        };
        let keys = ambient_scope_keys(&context);
        assert_eq!(
            keys.keys().copied().collect::<Vec<_>>(),
            vec![
                MemoryScope::Session,
                MemoryScope::User,
                MemoryScope::Project
            ]
        );
        assert_eq!(keys[&MemoryScope::Session], "sess-1");
        assert_eq!(keys[&MemoryScope::Project], "p1");
    }

    #[test]
    fn no_allow_list_leaves_the_fan_out_to_the_store() {
        assert_eq!(allowed_recall_scopes(&ctx()), None);
    }

    #[test]
    fn the_fan_out_is_clipped_and_an_empty_clip_means_no_recall() {
        let session_only = ScopeContext {
            allowed: Some(AllowedScopes::from_text("session")),
            ..ctx()
        };
        assert_eq!(
            allowed_recall_scopes(&session_only),
            Some(vec![MemoryScope::Session])
        );

        // An allow-list of a scope this call cannot address clips to nothing,
        // which the caller must read as "do not query" rather than "defaults".
        let unaddressable = ScopeContext {
            allowed: Some(AllowedScopes::from_text("agent")),
            ..ctx()
        };
        assert_eq!(allowed_recall_scopes(&unaddressable), Some(Vec::new()));

        // Global needs no key.
        let global_only = ScopeContext {
            allowed: Some(AllowedScopes::from_text("global")),
            ..ctx()
        };
        assert_eq!(
            allowed_recall_scopes(&global_only),
            Some(vec![MemoryScope::Global])
        );
    }

    #[test]
    fn a_recall_line_carries_the_id_the_forget_verb_needs() {
        assert_eq!(
            recall_line(0, "m1", MemoryScope::Session, "fact", "the sky is blue"),
            "[1] id=m1 (session/fact) the sky is blue"
        );
    }

    #[test]
    fn the_results_say_which_branch_fired() {
        assert_eq!(
            remember_result_content("merged", "m1", MemoryScope::User, "fact"),
            "merged memory m1 (scope=user; kind=fact)"
        );
        assert_eq!(forget_result_content("m1", true), "forgot memory m1");
        assert_eq!(
            forget_result_content("m1", false),
            "memory m1 was already absent"
        );
        assert!(blocked_write_content("prompt_injection").contains("prompt_injection"));
    }

    #[test]
    fn an_input_is_checked_against_its_own_bounds() {
        let long = RememberInput {
            text: "x".repeat(9000),
            kind: "fact".into(),
            scope: None,
            scope_key: None,
        };
        assert!(long.validate().is_err());
        let empty = RememberInput {
            text: String::new(),
            kind: "fact".into(),
            scope: None,
            scope_key: None,
        };
        assert!(empty.validate().is_err());

        let over = RecallInput {
            query: String::new(),
            scope: None,
            scope_key: None,
            kind: None,
            limit: 999,
        };
        assert!(over.validate().is_err());
        let under = RecallInput {
            limit: 0,
            ..over.clone()
        };
        assert!(under.validate().is_err());
        let ok = RecallInput {
            limit: RECALL_DEFAULT_LIMIT,
            ..over.clone()
        };
        assert!(ok.validate().is_ok());

        assert!(
            ForgetInput {
                memory_id: String::new()
            }
            .validate()
            .is_err()
        );
        assert!(
            ForgetInput {
                memory_id: "m1".into()
            }
            .validate()
            .is_ok()
        );
    }

    #[test]
    fn the_advertised_schemas_name_what_is_required() {
        assert_eq!(remember_input_json_schema()["required"], json!(["text"]));
        assert_eq!(forget_input_json_schema()["required"], json!(["memory_id"]));
        assert!(recall_input_json_schema().get("required").is_none());
        assert_eq!(
            recall_input_json_schema()["properties"]["limit"]["default"],
            json!(10)
        );
    }
}
