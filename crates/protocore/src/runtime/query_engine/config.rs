// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/query_engine.py @ 5e0f073: the engine's
//! configuration (`QueryEngineConfig`, `:405-905`).
//!
//! A frozen dataclass in the reference: every field is listed here in the
//! reference's order, with its default. Fields that hold an object of the
//! host (an observer, a classifier, a callable) are ports or
//! [`HostValue`]s; the crate never looks inside a `HostValue`, the binding
//! hands it back to the host as the same object.
//!
//! [`QueryEngineConfig::validate`] is `__post_init__` (`:813`): the same
//! checks in the same order with the same messages, and the same
//! normalisation (`root_run_id` defaults to `run_id`).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde_json::{Map, Value};

use crate::contracts::evidence::VerificationDelivery;
use crate::contracts::runtime_constants::{LoopConstants, SharedLoopConstants};
use crate::contracts::tool_registry::{TOOL_GROUP_LOADS, ToolVisibilityPolicy};
use crate::contracts::tool_roles::ToolRoleMap;
use crate::contracts::types::ToolPrecondition;
use crate::ports::HostValue;
use crate::ports::policy::{
    CacheObserver, ReasoningEffortClassifier, RequestManifestSink, ResilienceClassifier,
    TurnContextProvider,
};
use crate::ports::prompts::PromptTemplateProvider;

/// `RUN_MODES` (`query_engine.py:159`).
pub const RUN_MODES: &[&str] = &["direct", "deep"];
/// `REASONING_EFFORTS` (`query_engine.py:160`).
pub const REASONING_EFFORTS: &[&str] =
    &["minimal", "low", "medium", "high", "xhigh", "max", "ultra"];
/// The values `execution_profile` accepts (`__post_init__`, `:873`).
pub const EXECUTION_PROFILES: &[&str] = &["default", "plan"];

/// One entry of `discovered_tools: tuple[str | Mapping[str, Any], ...]`.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum DiscoveredTool {
    /// A tool's name.
    Name(String),
    /// A tool's row (name, group, last use, ...).
    Entry(Map<String, Value>),
}

/// `QueryEngineConfig` (`query_engine.py:405`).
#[derive(Clone)]
#[non_exhaustive]
pub struct QueryEngineConfig {
    /// The run's id.
    pub run_id: String,
    /// The run's scope, as an opaque key.
    pub tenant_id: String,
    /// The session's id.
    pub session_id: String,
    /// The model the run calls.
    pub model_name: String,
    /// The key the run's skill bank is addressed by, as an opaque value.
    pub account_id: String,
    /// The subagent this run is, for a child run.
    pub subagent_id: Option<String>,
    /// The run that started it, for a child run.
    pub parent_run_id: Option<String>,
    /// Durable root of this run tree.
    pub root_run_id: String,
    /// How far below `root_run_id` this run sits.
    pub run_depth: i64,
    /// Reader visibility selected by an already-admitted verification profile.
    pub verification_delivery: Option<VerificationDelivery>,
    /// Sections the host adds to the system prompt.
    pub system_prompt_sections: Vec<String>,
    /// Which tools the run may see.
    pub tool_visibility_policy: ToolVisibilityPolicy,
    /// project-pinned skill names.
    pub pinned_skill_names: BTreeSet<String>,
    /// The run's constants.
    pub rc: SharedLoopConstants,
    /// Published tool profile: `default` | `plan`. Orthogonal to run_mode.
    pub execution_profile: String,
    /// Loop strategy axis: `direct` | `deep`.
    pub run_mode: String,
    /// Native chain-of-thought toggle (the second, orthogonal axis).
    pub thinking_enabled: bool,
    /// Native CoT effort throttle: `minimal` | `low` | `medium` | `high` | `xhigh` | `max` |
    /// `ultra`.
    pub reasoning_effort: String,
    /// Per-tenant terminal-tool name.
    pub expected_terminal_tool: Option<String>,
    /// Optional sink for per-LLM-call prompt-caching observations.
    pub cache_observer: Option<Arc<dyn CacheObserver>>,
    /// Optional sink for the record of every provider call this run makes.
    pub request_manifest_sink: Option<Arc<dyn RequestManifestSink>>,
    /// Optional chooser of each turn's reasoning effort.
    pub reasoning_effort_classifier: Option<Arc<dyn ReasoningEffortClassifier>>,
    /// Optional source of the volatile block appended to every request.
    pub turn_context_provider: Option<Arc<dyn TurnContextProvider>>,
    /// `Callable[[QueryEngine], str | None] | None`: the host's callable.
    pub pre_terminal_self_verify_trigger: Option<HostValue>,
    /// The trigger above as the turn calls it, made by the host's binding
    /// (which holds the engine object the trigger takes); `None` while the
    /// host gave no trigger or the binding has not made the call.
    pub pre_terminal_self_verify_call: Option<crate::runtime::query::terminal::SelfVerifyTrigger>,
    /// `Callable[[QueryEngine, ToolCall], str | None] | None`.
    pub pre_dispatch_terminal_verify_trigger: Option<HostValue>,
    /// `pre_dispatch_terminal_verify_trigger(engine, tool_call)` as the
    /// binding calls it (the trigger takes the engine object, which only the
    /// binding has); `None` with a trigger set is a loud `Unbuilt` where the
    /// verify would consult it.
    pub pre_dispatch_terminal_verify_call: Option<PreDispatchVerifyTrigger>,
    /// Who says what kind of failure a tool's error message describes.
    pub resilience_classifier: Option<Arc<dyn ResilienceClassifier>>,
    /// What this run's tools DO, declared by the host that registered them.
    pub tool_roles: ToolRoleMap,
    /// The pool scope this run's OWN background work lives under.
    pub work_session_id: String,
    /// Exact set of tool names this agent declared, or empty for "no declaration".
    pub subagent_tool_allowlist: BTreeSet<String>,
    /// Tools an earlier run of the same session loaded, to load again at the start.
    pub discovered_tools: Vec<DiscoveredTool>,
    /// Groups to load whole at the start, as `ToolSearch(group=...)` loads one.
    pub loaded_tool_groups: Vec<String>,
    /// A secret the run's rules mark is derived with; the same in every process.
    pub tool_rules_mark_key: String,
    /// The session the run's rules mark is scoped to, instead of the tenant.
    pub tool_rules_session_id: Option<String>,
    /// The key the provider routes this run's prompt cache by, instead of the session.
    pub cache_key: Option<String>,
    /// Tool results an earlier run of the same session cut to their head in its requests.
    pub trimmed_tool_result_ids: Vec<String>,
    /// A copy nobody else holds (`MappingProxyType(dict(...))`), in the
    /// host's insertion order.
    pub tool_group_loads: Vec<(String, String)>,
    /// Ordered tools this run MUST call before the agent is free to answer.
    pub tool_preconditions: Vec<ToolPrecondition>,
    /// Renders the named prompt templates the loop injects into the run.
    pub prompt_provider: Option<Arc<dyn PromptTemplateProvider>>,
    /// The host's own object for this config (the dataclass instance), when
    /// the config came from the host: handed back as itself.
    pub host: Option<HostValue>,
}

/// `ValueError` of `__post_init__`.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
#[non_exhaustive]
pub struct ConfigError(pub String);

impl QueryEngineConfig {
    /// The four required fields; every other field at its default. Not yet
    /// validated: call [`validate`](Self::validate).
    pub fn new(
        run_id: impl Into<String>,
        tenant_id: impl Into<String>,
        session_id: impl Into<String>,
        model_name: impl Into<String>,
    ) -> Self {
        Self {
            run_id: run_id.into(),
            tenant_id: tenant_id.into(),
            session_id: session_id.into(),
            model_name: model_name.into(),
            account_id: String::new(),
            subagent_id: None,
            parent_run_id: None,
            root_run_id: String::new(),
            run_depth: 0,
            verification_delivery: None,
            system_prompt_sections: Vec::new(),
            tool_visibility_policy: ToolVisibilityPolicy::default(),
            pinned_skill_names: BTreeSet::new(),
            rc: Arc::new(LoopConstants::default()),
            execution_profile: "default".into(),
            run_mode: "direct".into(),
            thinking_enabled: false,
            reasoning_effort: "low".into(),
            expected_terminal_tool: None,
            cache_observer: None,
            request_manifest_sink: None,
            reasoning_effort_classifier: None,
            turn_context_provider: None,
            pre_terminal_self_verify_trigger: None,
            pre_terminal_self_verify_call: None,
            pre_dispatch_terminal_verify_trigger: None,
            pre_dispatch_terminal_verify_call: None,
            resilience_classifier: None,
            tool_roles: ToolRoleMap::default(),
            work_session_id: String::new(),
            subagent_tool_allowlist: BTreeSet::new(),
            discovered_tools: Vec::new(),
            loaded_tool_groups: Vec::new(),
            tool_rules_mark_key: String::new(),
            tool_rules_session_id: None,
            cache_key: None,
            trimmed_tool_result_ids: Vec::new(),
            tool_group_loads: Vec::new(),
            tool_preconditions: Vec::new(),
            prompt_provider: None,
            host: None,
        }
    }

    /// [`new`](Self::new) followed by [`validate`](Self::validate).
    pub fn build(self) -> Result<Self, ConfigError> {
        let mut config = self;
        config.validate()?;
        Ok(config)
    }

    /// `tool_group_loads` as a map (for lookups).
    pub fn tool_group_load(&self, group: &str) -> Option<&str> {
        self.tool_group_loads
            .iter()
            .find(|(g, _)| g == group)
            .map(|(_, l)| l.as_str())
    }

    /// `__post_init__` (`query_engine.py:813-905`).
    pub fn validate(&mut self) -> Result<(), ConfigError> {
        let err = |m: &str| Err(ConfigError(m.to_string()));
        if self.run_id.is_empty() || self.run_id.trim() != self.run_id {
            return err("run_id must be a non-padded, non-empty identifier");
        }
        if let Some(key) = &self.cache_key
            && (key.is_empty() || key.trim() != key)
        {
            return err("cache_key must be None or a non-padded, non-empty identifier");
        }
        if self.root_run_id.is_empty() {
            if self.parent_run_id.is_some() || self.subagent_id.is_some() {
                return err("child run config requires root_run_id");
            }
            self.root_run_id = self.run_id.clone();
        } else if self.root_run_id.trim() != self.root_run_id {
            return err("root_run_id must be a non-padded, non-empty identifier");
        }
        let has_parent = self.parent_run_id.is_some();
        let has_subagent = self.subagent_id.is_some();
        if has_parent != has_subagent {
            return err("parent_run_id and subagent_id must either both be set or both be absent");
        }
        if self.root_run_id == self.run_id {
            if has_parent {
                return err("root run config must not declare parent_run_id or subagent_id");
            }
        } else if !has_parent {
            return err("child run config requires both parent_run_id and subagent_id");
        } else {
            let parent = self.parent_run_id.as_deref().unwrap_or_default();
            let subagent = self.subagent_id.as_deref().unwrap_or_default();
            if parent.is_empty()
                || parent.trim() != parent
                || subagent.is_empty()
                || subagent.trim() != subagent
            {
                return err(
                    "child run config requires non-padded, non-empty parent_run_id and subagent_id",
                );
            }
            if parent == self.run_id {
                return err("child run config must not declare itself as parent_run_id");
            }
        }
        if self.run_depth < 0 {
            return err("run_depth must not be negative");
        }
        if self.root_run_id == self.run_id {
            if self.run_depth != 0 {
                return err("root run config must declare run_depth 0");
            }
        } else if self.run_depth == 0 {
            return err("child run config must declare a run_depth below the root");
        }
        if !EXECUTION_PROFILES.contains(&self.execution_profile.as_str()) {
            return Err(ConfigError(format!(
                "execution_profile must be 'default' or 'plan', got {}",
                py_repr(&self.execution_profile)
            )));
        }
        if !RUN_MODES.contains(&self.run_mode.as_str()) {
            return Err(ConfigError(format!(
                "run_mode must be one of {}, got {}",
                py_tuple(RUN_MODES),
                py_repr(&self.run_mode)
            )));
        }
        if !REASONING_EFFORTS.contains(&self.reasoning_effort.as_str()) {
            return Err(ConfigError(format!(
                "reasoning_effort must be one of {}, got {}",
                py_tuple(REASONING_EFFORTS),
                py_repr(&self.reasoning_effort)
            )));
        }
        for (group, load) in &self.tool_group_loads {
            if !TOOL_GROUP_LOADS.contains(&load.as_str()) {
                return Err(ConfigError(format!(
                    "tool_group_loads[{}] must be one of {}, got {}",
                    py_repr(group),
                    py_tuple(&TOOL_GROUP_LOADS),
                    py_repr(load)
                )));
            }
        }
        let max_entries = self.rc.run_tool_precondition_max_entries;
        if self.tool_preconditions.len() as i64 > max_entries {
            return Err(ConfigError(format!(
                "tool_preconditions carries {} entries, which exceeds \
                 run_tool_precondition_max_entries ({max_entries})",
                self.tool_preconditions.len()
            )));
        }
        let max_calls = self.rc.run_tool_precondition_max_calls;
        for entry in &self.tool_preconditions {
            if entry.tool.is_empty() {
                return err("tool_preconditions entry has an empty tool name");
            }
            if entry.calls > max_calls {
                return Err(ConfigError(format!(
                    "tool_preconditions entry {} asks for {} calls, which exceeds \
                     run_tool_precondition_max_calls ({max_calls})",
                    py_repr(&entry.tool),
                    entry.calls
                )));
            }
        }
        Ok(())
    }

    /// `tool_group_loads` as an ordered map, for readers that want one.
    pub fn tool_group_loads_map(&self) -> BTreeMap<&str, &str> {
        self.tool_group_loads
            .iter()
            .map(|(g, l)| (g.as_str(), l.as_str()))
            .collect()
    }
}

/// `repr(str)` for the identifiers and vocabulary words the messages quote.
fn py_repr(s: &str) -> String {
    if s.contains('\'') && !s.contains('"') {
        format!("\"{s}\"")
    } else {
        format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'"))
    }
}

/// `repr(tuple[str, ...])`.
fn py_tuple(items: &[&str]) -> String {
    let inner: Vec<String> = items.iter().map(|s| py_repr(s)).collect();
    if inner.len() == 1 {
        format!("({},)", inner[0])
    } else {
        format!("({})", inner.join(", "))
    }
}

/// `config.pre_dispatch_terminal_verify_trigger(engine, tool_call)`
/// (`query.py:9536`) as the crate calls it: a synchronous call of the host's
/// callable with the engine and the un-submitted call, `Ok(None)` when it
/// declined, `Ok(Some(text))` with the corrective otherwise. An exception of
/// the trigger is the `Err`.
pub type PreDispatchVerifyTrigger = Arc<
    dyn Fn(
            &crate::ports::drive::CallCx,
            &crate::contracts::types::ToolCall,
        ) -> Result<Option<String>, crate::ports::PortError>
        + Send
        + Sync,
>;

impl std::fmt::Debug for QueryEngineConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QueryEngineConfig")
            .field("run_id", &self.run_id)
            .field("tenant_id", &self.tenant_id)
            .field("session_id", &self.session_id)
            .field("model_name", &self.model_name)
            .field("root_run_id", &self.root_run_id)
            .field("run_mode", &self.run_mode)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_run_id_defaults_to_run_id() {
        let c = QueryEngineConfig::new("r", "t", "s", "m").build().unwrap();
        assert_eq!(c.root_run_id, "r");
    }

    #[test]
    fn messages_match_the_reference() {
        let mut c = QueryEngineConfig::new(" r", "t", "s", "m");
        assert_eq!(
            c.validate().unwrap_err().0,
            "run_id must be a non-padded, non-empty identifier"
        );
        let mut c = QueryEngineConfig::new("r", "t", "s", "m");
        c.run_mode = "fast".into();
        assert_eq!(
            c.validate().unwrap_err().0,
            "run_mode must be one of ('direct', 'deep'), got 'fast'"
        );
        let mut c = QueryEngineConfig::new("r", "t", "s", "m");
        c.subagent_id = Some("x".into());
        assert_eq!(
            c.validate().unwrap_err().0,
            "child run config requires root_run_id"
        );
        let mut c = QueryEngineConfig::new("r", "t", "s", "m");
        c.root_run_id = "root".into();
        c.parent_run_id = Some("p".into());
        c.subagent_id = Some("a".into());
        assert_eq!(
            c.validate().unwrap_err().0,
            "child run config must declare a run_depth below the root"
        );
        c.run_depth = 1;
        c.validate().unwrap();
    }
}
