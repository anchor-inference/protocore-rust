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
    pub turn_id: String,
    #[serde(default = "first_attempt", deserialize_with = "lax::int")]
    pub attempt: i64,
    pub model: String,
    #[serde(default)]
    pub provider_model: Option<String>,
    #[serde(default, deserialize_with = "lax::int")]
    pub provider_rung: i64,
    #[serde(default, deserialize_with = "lax::opt_boolean")]
    pub thinking_enabled: Option<bool>,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub forced_tool: Option<String>,
    #[serde(default)]
    pub tool_surface_digest: String,
    #[serde(default, deserialize_with = "lax::int")]
    pub tool_count: i64,
    #[serde(default)]
    pub tool_policy_digest: String,
    #[serde(default)]
    pub rules_mark: String,
    #[serde(default)]
    pub execution_profile: String,
    #[serde(default)]
    pub run_mode: String,
    #[serde(default, deserialize_with = "lax::opt_int")]
    pub max_output_tokens: Option<i64>,
    #[serde(default, deserialize_with = "lax::int")]
    pub context_window: i64,
    #[serde(default, deserialize_with = "lax::int")]
    pub max_turns_per_run: i64,
    #[serde(default, deserialize_with = "lax::float")]
    pub tool_timeout_seconds: f64,
    #[serde(default)]
    pub request_manifest_id: Option<String>,
    #[serde(default)]
    pub digest: String,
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
