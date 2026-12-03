// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/contracts/runtime_constants.py @ ea08fcd.
//!
//! `LoopConstants` is the frozen snapshot of every runtime-tunable threshold,
//! the only configuration surface between the core and the host. Its fields,
//! defaults and per-field constraints are generated from the pin
//! (`fields.rs`, `export/scripts/gen_runtime_constants.py`); the rules
//! relating fields (the reference's model validator) are here.
//!
//! A snapshot is shared, never copied: it is not `Clone`, and the turn holds
//! it as `Arc<LoopConstants>` ([`SharedLoopConstants`]). A value exists only
//! through [`LoopConstants::default`], [`LoopConstants::from_document`]
//! (validated, as a Pydantic constructor), [`LoopConstants::read_document`]
//! (the types only, as `model_copy(update=...)`), or serde, which validates:
//! deserialising an invalid snapshot is an error, never a value that panics
//! later where a constraint was relied on (`longfile_plateau_min_mutations`
//! must be > 0, for one).

mod document;
mod fields;

use std::sync::{Arc, LazyLock};

use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value};

pub use document::{FieldError, LoopConstantsError};
pub use fields::{
    DECLARED_CONSTRAINTS, DECLARED_EXTRAS, FIELD_NAMES, LoopConstants, MemoryScope, QueueDrainMode,
    ToolDeferralMode, WorkspaceTrust, long_run_loop_guard,
};

/// A snapshot as the runtime passes it around.
pub type SharedLoopConstants = Arc<LoopConstants>;

/// `override_text(rc, name)`: the model-facing text constant `name` of `rc`,
/// its default when blank.
///
/// A text the host overrides to the empty string, or to whitespace only,
/// means "the default", not "say nothing": a refusal the model reads must say
/// something.
pub fn override_text(rc: &LoopConstants, name: &str) -> String {
    text_or_default(rc.text_field(name), name)
}

/// The defaults of every field, built once: the text a blank override falls
/// back to is read off this, one field, never off a rendered document.
static DEFAULTS: LazyLock<LoopConstants> = LazyLock::new(LoopConstants::default);

/// [`override_text`] over a value read from a duck-typed constants object:
/// `value` when it is a string with something in it, else the default of
/// `name` (an empty string for a name that has no text default).
pub fn text_or_default(value: Option<&str>, name: &str) -> String {
    if let Some(value) = value
        && !value
            .chars()
            .all(crate::runtime::text_analysis::pystr::is_space)
    {
        return value.to_owned();
    }
    DEFAULTS.text_field(name).unwrap_or_default().to_owned()
}

/// The provider the host implements: the latest snapshot for a tenant.
#[async_trait::async_trait]
pub trait RuntimeConstantsProvider: Send + Sync {
    /// Return the latest snapshot for `tenant_id`.
    async fn get(&self, tenant_id: &str) -> SharedLoopConstants;
}

impl LoopConstants {
    /// Read `document` as a snapshot and validate it, as the reference's
    /// constructor and `model_validate` do: a missing field takes its
    /// default, an undeclared name is refused, every field is checked, then
    /// the relationships between fields.
    pub fn from_document(document: Map<String, Value>) -> Result<Self, LoopConstantsError> {
        let value = Self::read_document(document)?;
        value.validate()?;
        Ok(value)
    }

    /// Read `document` as a snapshot without checking constraints, as
    /// `model_copy(update=...)` writes values: only what the field types
    /// need (lax coercion, unknown names refused) is enforced.
    pub fn read_document(document: Map<String, Value>) -> Result<Self, LoopConstantsError> {
        let mut reader = document::Reader::new(document);
        let value = Self::read_fields(&mut reader);
        let errors = reader.finish();
        if errors.is_empty() {
            Ok(value)
        } else {
            Err(LoopConstantsError(errors))
        }
    }

    /// [`Self::read_document`] of a document given as its entries in order,
    /// each name once (a mapping read field by field, with no map built
    /// over it).
    pub fn read_entries(
        entries: Vec<(std::borrow::Cow<'static, str>, Value)>,
    ) -> Result<Self, LoopConstantsError> {
        let mut reader = document::Reader::from_entries(entries);
        let value = Self::read_fields(&mut reader);
        let errors = reader.finish();
        if errors.is_empty() {
            Ok(value)
        } else {
            Err(LoopConstantsError(errors))
        }
    }

    /// The snapshot as a document: every field, in declaration order.
    pub fn to_document(&self) -> Map<String, Value> {
        match serde_json::to_value(self) {
            Ok(Value::Object(map)) => map,
            // Every field is a number, a bool, text, a list of text or an
            // enumeration member written as text: the serialisation of the
            // struct is always an object.
            _ => Map::new(),
        }
    }

    /// This snapshot with `update` written over it, unchecked, as
    /// `model_copy(update=...)` does.
    ///
    /// Only the updated fields are read; every other one is this snapshot's.
    pub fn with_update(&self, update: Map<String, Value>) -> Result<Self, LoopConstantsError> {
        let mut reader = document::Reader::new(update);
        let value = Self::read_fields_over(&mut reader, self);
        let errors = reader.finish();
        if errors.is_empty() {
            Ok(value)
        } else {
            Err(LoopConstantsError(errors))
        }
    }

    /// Whether every field `update` names takes the value it gives (its type
    /// only, as [`Self::with_update`] reads it), without building a snapshot.
    pub fn check_update(update: &Map<String, Value>) -> Result<(), LoopConstantsError> {
        let mut reader = document::Reader::new(update.clone());
        // In declaration order, as the whole document would report them.
        let mut named: Vec<&str> = update.keys().map(String::as_str).collect();
        named.sort_by_key(|name| FIELD_NAMES.iter().position(|field| field == name));
        for name in named {
            Self::read_type_of(&mut reader, name);
        }
        let errors = reader.finish();
        if errors.is_empty() {
            Ok(())
        } else {
            Err(LoopConstantsError(errors))
        }
    }

    /// Constants for runs of hundreds of turns: [`long_run_loop_guard`]
    /// over the defaults, `overrides` over both.
    pub fn long_run(overrides: Map<String, Value>) -> Result<Self, LoopConstantsError> {
        let mut document = long_run_loop_guard();
        document.extend(overrides);
        Self::from_document(document)
    }

    /// Share this snapshot.
    pub fn shared(self) -> SharedLoopConstants {
        Arc::new(self)
    }

    /// Every constraint a field declares, then (only when every field holds)
    /// the relationships between fields, the first broken one reported, in
    /// the order the reference checks them.
    pub fn validate(&self) -> Result<(), LoopConstantsError> {
        let mut errors = Vec::new();
        self.check_fields(&mut errors);
        if !errors.is_empty() {
            return Err(LoopConstantsError(errors));
        }
        match self.broken_relationship() {
            Some(message) => Err(LoopConstantsError(vec![FieldError::relation(message)])),
            None => Ok(()),
        }
    }

    /// The reference's `_validate_relationships`, rule by rule.
    fn broken_relationship(&self) -> Option<&'static str> {
        if self.request_context_safety_tokens >= self.model_context_window {
            return Some("request_context_safety_tokens must be < model_context_window");
        }
        // The routine trigger sits strictly below the emergency cliff.
        if self.compaction_trigger_ratio >= self.compaction_emergency_ratio {
            return Some("compaction_trigger_ratio must be < compaction_emergency_ratio");
        }
        // The effective trigger sits below the output reserve (where the
        // provider keeps one inside the window) and a turn's headroom.
        let output_reserve_ratio = if self.provider_reserves_output_in_context_window {
            self.llm_output_max_tokens_ratio
        } else {
            0.0
        };
        // The fold planner's target sits below its trigger (the hysteresis).
        if self.session_seed_fold_target_ratio >= self.session_seed_fold_trigger_ratio {
            return Some(
                "session_seed_fold_target_ratio must be < session_seed_fold_trigger_ratio",
            );
        }
        // A fold's output bound fits the summary cap it is merged under.
        if self.session_memory_running_summary_token_cap > 0
            && self.session_memory_fold_max_output_tokens
                > self.session_memory_running_summary_token_cap
        {
            return Some(
                "session_memory_fold_max_output_tokens must be <= \
                 session_memory_running_summary_token_cap when the cap is set",
            );
        }
        if self.compaction_ledger_min_tokens > self.compaction_ledger_max_tokens {
            return Some("compaction_ledger_min_tokens must be <= compaction_ledger_max_tokens");
        }
        if output_reserve_ratio + self.compaction_trigger_turn_headroom_ratio >= 1.0 {
            return Some(
                "llm_output_max_tokens_ratio + compaction_trigger_turn_headroom_ratio \
                 must be < 1.0 while provider_reserves_output_in_context_window is set",
            );
        }
        // The overhead budgets leave room for history; summed in the
        // reference's order, so a sum on the edge rounds the same way.
        let fixed_overhead = self.system_prompt_max_ratio
            + self.skill_index_budget_ratio
            + self.loaded_skills_ratio
            + self.tool_definitions_ratio
            + self.user_context_ratio;
        if fixed_overhead >= 1.0 {
            return Some("system + skill + tool + user budgets must sum to < 1.0");
        }
        // A stall warning that is not below the idle abort is no warning.
        if self.llm_stream_stall_threshold_seconds >= self.llm_stream_idle_timeout_seconds {
            return Some(
                "llm_stream_stall_threshold_seconds must be < llm_stream_idle_timeout_seconds",
            );
        }
        // The reasoning-aware idle timeout only widens the watchdog window.
        if self.llm_stream_reasoning_idle_timeout_seconds < self.llm_stream_idle_timeout_seconds {
            return Some(
                "llm_stream_reasoning_idle_timeout_seconds must be >= \
                 llm_stream_idle_timeout_seconds",
            );
        }
        // The backoff ceiling is not below its base while backoff is on.
        if self.resilience_backoff_base_seconds > 0.0
            && self.resilience_backoff_max_seconds > 0.0
            && self.resilience_backoff_max_seconds < self.resilience_backoff_base_seconds
        {
            return Some(
                "resilience_backoff_max_seconds must be >= \
                 resilience_backoff_base_seconds when backoff is enabled",
            );
        }
        None
    }
}

/// Deserialising validates: a snapshot read off the wire or a store holds
/// every constraint, or is an error.
impl<'de> Deserialize<'de> for LoopConstants {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let document = Map::<String, Value>::deserialize(deserializer)?;
        Self::from_document(document).map_err(serde::de::Error::custom)
    }
}
