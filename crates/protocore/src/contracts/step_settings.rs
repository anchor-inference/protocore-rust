// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/contracts/step_settings.py @ 5e0f073: the
//! settings one model step actually ran with.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::contracts::types::{ContractModel, lax};
use crate::json_utils::{DumpOptions, dumps_serde};

/// The fields a step's digest is taken over and its changes are named by, in order.
pub const SETTINGS_FIELDS: [&str; 16] = [
    "model",
    "provider_model",
    "provider_rung",
    "thinking_enabled",
    "reasoning_effort",
    "forced_tool",
    "tool_surface_digest",
    "tool_count",
    "tool_policy_digest",
    "rules_mark",
    "execution_profile",
    "run_mode",
    "max_output_tokens",
    "context_window",
    "max_turns_per_run",
    "tool_timeout_seconds",
];

fn first_attempt() -> i64 {
    1
}

/// What one request of one model step was built with.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct StepSettings {
    /// The wire round the request belongs to, as every frame of it is stamped.
    pub turn_id: String,
    /// Which request of the step this is. A second request in the same round — a reactive retry, a
    /// fallback rung — is a second attempt, and its record says what changed for it.
    #[serde(default = "first_attempt", deserialize_with = "lax::int")]
    pub attempt: i64,
    /// The model the request named.
    pub model: String,
    /// The model of the provider chain's current rung, when a chain is wired.
    #[serde(default)]
    pub provider_model: Option<String>,
    /// How many times the provider chain has advanced in this run.
    #[serde(default, deserialize_with = "lax::int")]
    pub provider_rung: i64,
    /// Whether extended thinking was on; `None` when the model has no such switch.
    #[serde(default, deserialize_with = "lax::opt_boolean")]
    pub thinking_enabled: Option<bool>,
    /// The reasoning effort asked for, when one was.
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    /// The tool the request forced, when it forced one.
    #[serde(default)]
    pub forced_tool: Option<String>,
    /// The digest of the tool definitions the request advertised.
    #[serde(default)]
    pub tool_surface_digest: String,
    /// How many tools were advertised.
    #[serde(default, deserialize_with = "lax::int")]
    pub tool_count: i64,
    /// The digest of the visibility policy the step's calls are checked against.
    #[serde(default)]
    pub tool_policy_digest: String,
    /// The run's mark for the tool-group rules it has given so far.
    #[serde(default)]
    pub rules_mark: String,
    /// The execution profile of the run.
    #[serde(default)]
    pub execution_profile: String,
    /// The run mode (`direct`, `deep`).
    #[serde(default)]
    pub run_mode: String,
    /// The output token limit, when the step set one.
    #[serde(default, deserialize_with = "lax::opt_int")]
    pub max_output_tokens: Option<i64>,
    /// The model's context window.
    #[serde(default, deserialize_with = "lax::int")]
    pub context_window: i64,
    /// The run's turn cap.
    #[serde(default, deserialize_with = "lax::int")]
    pub max_turns_per_run: i64,
    /// The tool timeout, in seconds.
    #[serde(default, deserialize_with = "lax::float")]
    pub tool_timeout_seconds: f64,
    /// The manifest of the request, when the host keeps manifests.
    #[serde(default)]
    pub request_manifest_id: Option<String>,
    /// SHA-256 over `SETTINGS_FIELDS`, so two steps compare by one value.
    #[serde(default)]
    pub digest: String,
    /// The settings fields that differ from the step before, in `SETTINGS_FIELDS` order. Empty for
    /// a run's first step, and for one resumed from a snapshot that recorded no step.
    #[serde(default)]
    pub changed: Vec<String>,
}

impl ContractModel for StepSettings {}

impl StepSettings {
    /// The [`SETTINGS_FIELDS`] of this record, in order, as JSON values.
    fn settings_values(&self) -> Vec<Value> {
        let dumped = self.to_json();
        SETTINGS_FIELDS
            .iter()
            .map(|name| dumped.get(*name).cloned().unwrap_or(Value::Null))
            .collect()
    }
}

/// SHA-256 of the compact, UTF-8 JSON list of the settings values.
fn settings_digest(values: &[Value]) -> String {
    let payload = dumps_serde(
        &Value::Array(values.to_vec()),
        DumpOptions::compact().utf8(),
    );
    Sha256::digest(payload.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Build a step's record from its values and the record before it: the
/// digest over the settings, the settings that changed since `previous`, and
/// the attempt number within the same turn. `digest`, `changed` and
/// `attempt` among `values` are ignored.
pub fn settle_step_settings(
    values: &Map<String, Value>,
    previous: Option<&StepSettings>,
) -> Result<StepSettings, String> {
    let fields: Map<String, Value> = values
        .iter()
        .filter(|(key, _)| !matches!(key.as_str(), "digest" | "changed" | "attempt"))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    let mut draft = StepSettings::from_json(Value::Object(fields))?;
    let current = draft.settings_values();
    let mut changed = Vec::new();
    let mut attempt = 1;
    if let Some(previous) = previous {
        let before = previous.settings_values();
        changed = SETTINGS_FIELDS
            .iter()
            .zip(before.iter().zip(current.iter()))
            .filter(|(_, (before, now))| before != now)
            .map(|(name, _)| (*name).to_owned())
            .collect();
        if previous.turn_id == draft.turn_id {
            attempt = previous.attempt + 1;
        }
    }
    draft.digest = settings_digest(&current);
    draft.changed = changed;
    draft.attempt = attempt;
    Ok(draft)
}
