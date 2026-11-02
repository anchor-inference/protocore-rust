// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Hooks the host registers, from a published set.
//!
//! Nothing a tenant writes runs here: a hook is a callable the host itself
//! registered against one of the names below, so there is no evaluation of
//! anything that arrived over the wire inside the loop.
//!
//! One handler can end the dispatch and one can only amend it. A refusal or a
//! request for approval is final and returns at once; a rewrite is carried and
//! may be superseded by a later handler's.

use indexmap::IndexMap;
use serde_json::Value;

/// Every hook name the host may register against.
pub const PUBLISHED_HOOKS: [&str; 6] = [
    "before_run",
    "before_tool",
    "after_tool",
    "transform_context",
    "before_compact",
    "after_compact",
];

/// What a hook decided.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HookOutcome {
    pub decision: String,
    pub reason: String,
    pub rewrite: Option<IndexMap<String, Value>>,
    pub approval_token: Option<String>,
}

impl HookOutcome {
    /// The verdict a dispatch starts from and falls back to.
    pub fn allow() -> Self {
        Self {
            decision: "allow".to_string(),
            reason: String::new(),
            rewrite: None,
            approval_token: None,
        }
    }

    pub fn to_map(&self) -> IndexMap<String, Value> {
        let mut out: IndexMap<String, Value> = IndexMap::new();
        out.insert("decision".to_string(), Value::from(self.decision.clone()));
        out.insert("reason".to_string(), Value::from(self.reason.clone()));
        out.insert(
            "rewrite".to_string(),
            match &self.rewrite {
                None => Value::Null,
                Some(map) => {
                    Value::Object(map.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
                }
            },
        );
        out.insert(
            "approval_token".to_string(),
            match &self.approval_token {
                None => Value::Null,
                Some(token) => Value::from(token.clone()),
            },
        );
        out
    }

    /// Whether this verdict ends the dispatch where it stands.
    pub fn is_final(&self) -> bool {
        self.decision == "deny" || self.decision == "require_approval"
    }

    /// Whether this verdict amends the dispatch rather than ending it.
    pub fn is_rewrite(&self) -> bool {
        self.decision == "rewrite"
    }
}

/// Whether this name is one the host may register against.
pub fn is_published(name: &str) -> bool {
    PUBLISHED_HOOKS.contains(&name)
}

/// Refuse to work with typed hooks while they are switched off.
pub fn refuse_hooks_when_disabled(enabled: bool) -> Result<(), String> {
    if enabled {
        return Ok(());
    }
    Err("typed_hooks_disabled".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_starting_verdict_allows() {
        let outcome = HookOutcome::allow();
        assert_eq!(outcome.decision, "allow");
        assert!(!outcome.is_final());
        assert!(!outcome.is_rewrite());
    }

    #[test]
    fn a_refusal_and_an_approval_request_both_end_the_dispatch() {
        for decision in ["deny", "require_approval"] {
            let outcome = HookOutcome {
                decision: decision.to_string(),
                ..HookOutcome::allow()
            };
            assert!(outcome.is_final());
        }
    }

    #[test]
    fn a_rewrite_amends_rather_than_ends() {
        let outcome = HookOutcome {
            decision: "rewrite".to_string(),
            ..HookOutcome::allow()
        };
        assert!(!outcome.is_final());
        assert!(outcome.is_rewrite());
    }

    #[test]
    fn the_map_writes_an_absent_field_as_nothing() {
        let map = HookOutcome::allow().to_map();
        assert_eq!(map["rewrite"], Value::Null);
        assert_eq!(map["approval_token"], Value::Null);
        assert_eq!(map["decision"], Value::from("allow"));
    }

    #[test]
    fn only_a_published_name_is_registrable() {
        assert!(is_published("before_tool"));
        assert!(!is_published("whatever"));
    }

    #[test]
    fn disabled_hooks_refuse_by_name() {
        assert_eq!(
            refuse_hooks_when_disabled(false).unwrap_err(),
            "typed_hooks_disabled"
        );
        assert!(refuse_hooks_when_disabled(true).is_ok());
    }
}
