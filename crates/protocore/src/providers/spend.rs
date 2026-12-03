// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/providers/spend.py @ bd26cea.
//!
//! Prices per model ([`ModelPricing`]) and the values a host's spend
//! admission is asked with ([`SpendEstimate`], [`SpendSettlement`],
//! [`SpendEnd`], [`SpendRefused`]); [`budget_error`] is the failure a refusal
//! reaches the loop as. The admission itself is the host's (a port).

use serde_json::{Map, Value};

use crate::contracts::llm::{LLMObservabilityContext, ProviderFailure, ProviderFailureReason};

/// Prices are per one million tokens.
pub const PER_MILLION: f64 = 1_000_000.0;

/// A usage count as the reference reads one: a non-bool, finite `int` or
/// `float`, truncated toward zero and floored at zero; anything else is 0.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum Count {
    /// An `int`.
    Int(i128),
    /// A `float`.
    Float(f64),
    /// Anything else, which counts as 0.
    Other,
}

impl Count {
    /// `_count`.
    pub fn value(self) -> f64 {
        match self {
            Count::Int(n) => n.max(0) as f64,
            Count::Float(f) if f.is_finite() => f.trunc().max(0.0),
            _ => 0.0,
        }
    }

    /// A count of a JSON usage value.
    pub fn of_json(value: Option<&Value>) -> Self {
        match value {
            Some(Value::Number(n)) => match n.as_i64() {
                Some(i) => Count::Int(i128::from(i)),
                None => match n.as_u64() {
                    Some(u) => Count::Int(i128::from(u)),
                    None => n.as_f64().map_or(Count::Other, Count::Float),
                },
            },
            _ => Count::Other,
        }
    }
}

/// Why a price was refused.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
#[error("ModelPricing.{field} must be a finite non-negative number, got {shown}")]
pub struct PriceError {
    /// The price field that was refused.
    pub field: &'static str,
    /// The value as `repr` writes it.
    pub shown: String,
}

/// `ModelPricing` (`:39`): US dollars per one million tokens.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ModelPricing {
    /// Price of input tokens.
    pub input: f64,
    /// Price of output tokens.
    pub output: f64,
    /// Price of input tokens read from the cache; `None` is the input price.
    pub cached_input: Option<f64>,
    /// Price of input tokens written to the cache; `None` is the input price.
    pub cache_write: Option<f64>,
    /// Price of reasoning tokens; `None` is the output price.
    pub reasoning: Option<f64>,
}

/// The names of the prices, in field order.
pub const PRICE_FIELDS: [&str; 5] = [
    "input",
    "output",
    "cached_input",
    "cache_write",
    "reasoning",
];

impl ModelPricing {
    /// `__post_init__`'s check of one price already read as a number.
    pub fn check(
        field: &'static str,
        value: f64,
        shown: impl FnOnce() -> String,
    ) -> Result<(), PriceError> {
        if value.is_finite() && value >= 0.0 {
            Ok(())
        } else {
            Err(PriceError {
                field,
                shown: shown(),
            })
        }
    }

    /// The price of cached input, falling back to the input price.
    pub fn cached_input_rate(&self) -> f64 {
        self.cached_input.unwrap_or(self.input)
    }

    /// The price of cache writes, falling back to the input price.
    pub fn cache_write_rate(&self) -> f64 {
        self.cache_write.unwrap_or(self.input)
    }

    /// The price of reasoning, falling back to the output price.
    pub fn reasoning_rate(&self) -> f64 {
        self.reasoning.unwrap_or(self.output)
    }

    /// `cost(usage)`, the counts read by `count(key)`.
    pub fn cost(&self, count: impl Fn(&str) -> Count) -> f64 {
        let get = |key: &str| count(key).value();
        let prompt = get("input_tokens");
        let mut cache_read = get("cache_read_tokens");
        if cache_read == 0.0 {
            cache_read = get("cache_read_input_tokens");
        }
        let cache_write = get("cache_creation_input_tokens");
        let fresh = (prompt - cache_read - cache_write).max(0.0);
        let output = get("output_tokens");
        let reasoning = get("reasoning_tokens").min(output);
        let total = fresh * self.input
            + cache_read * self.cached_input_rate()
            + cache_write * self.cache_write_rate()
            + (output - reasoning) * self.output
            + reasoning * self.reasoning_rate();
        total / PER_MILLION
    }

    /// `cost` of a JSON usage mapping.
    pub fn cost_of(&self, usage: &Map<String, Value>) -> f64 {
        self.cost(|key| Count::of_json(usage.get(key)))
    }

    /// `estimate(prompt_tokens=, max_output_tokens=)`: the most a call of
    /// this size can cost.
    pub fn estimate(&self, prompt_tokens: f64, max_output_tokens: f64) -> f64 {
        let dearest_output = self.output.max(self.reasoning_rate());
        (prompt_tokens.max(0.0) * self.input.max(self.cache_write_rate())
            + max_output_tokens.max(0.0) * dearest_output)
            / PER_MILLION
    }
}

/// `SpendEstimate` (`:124`).
#[derive(Clone, Debug, PartialEq)]
pub struct SpendEstimate {
    /// The endpoint called.
    pub endpoint: String,
    /// The model called.
    pub model: String,
    /// What the call is for.
    pub purpose: String,
    /// The prompt's tokens.
    pub prompt_tokens: i64,
    /// The most output tokens the call may produce.
    pub max_output_tokens: i64,
    /// The most the call can cost, when the model is priced.
    pub cost_usd: Option<f64>,
    /// Correlation metadata of the call.
    pub observability: Option<LLMObservabilityContext>,
}

/// `SpendSettlement` (`:143`).
#[derive(Clone, Debug, PartialEq)]
pub struct SpendSettlement {
    /// The usage the provider reported, normalised.
    pub usage: Map<String, Value>,
    /// The usage as the provider reported it.
    pub raw: Map<String, Value>,
    /// What the call cost, when the model is priced.
    pub cost_usd: Option<f64>,
    /// Whether the usage covers the whole call (a stream cut short reports part of it). A stream
    /// the loop cut while the model was still writing is settled incomplete too.
    pub complete: bool,
    /// Set on a stream the loop cut before the server reported its usage: `raw` is then empty and
    /// `usage` the adapter's estimate of the prompt and of the output written so far, numbers only.
    pub estimated: bool,
    /// Set only on a stream the loop cut before the server sent its finish:
    /// how the loop finished the message (`StreamCutNotice.finish_reason`),
    /// `tool_use` for a cut past the calls that run and `length` for a
    /// message that had only reasoned.
    pub finish_reason: Option<String>,
}

/// `SpendEnd` (`:161`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SpendEnd {
    /// The server answered with a refusal (a 4xx or 5xx status). Such a call is usually not billed.
    Refused,
    /// The call was sent and never finished: the stream broke, no byte came back in time, or the
    /// caller stopped reading. Output may already have been generated, and billed.
    Interrupted,
}

impl SpendEnd {
    /// The way the call ended, as the hook's argument spells it.
    pub fn as_str(self) -> &'static str {
        match self {
            SpendEnd::Refused => "refused",
            SpendEnd::Interrupted => "interrupted",
        }
    }
}

/// `SpendRefused` (`:173`).
#[derive(Clone, Debug, PartialEq)]
pub struct SpendRefused {
    /// Why the spend was refused, for the model and the logs.
    pub message: String,
    /// When the call may be tried again, in seconds, if the refusal says.
    pub retry_after_seconds: Option<f64>,
}

impl SpendRefused {
    /// A refusal with `message` and an optional retry delay.
    pub fn new(message: impl Into<String>, retry_after_seconds: Option<f64>) -> Self {
        Self {
            message: message.into(),
            retry_after_seconds: retry_after_seconds.map(|s| s.max(0.0)),
        }
    }
}

/// `budget_error(endpoint, refused)` (`:217`): the message and the
/// classification of the `LLMProviderError` a refusal becomes.
pub fn budget_error(endpoint: &str, refused: &SpendRefused) -> (String, ProviderFailure) {
    let mut failure = ProviderFailure::new(
        ProviderFailureReason::Budget,
        false,
        refused.message.clone(),
    );
    failure.retry_after_seconds = refused.retry_after_seconds;
    (
        format!(
            "{endpoint}: refused by the spend budget: {}",
            refused.message
        ),
        failure,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn usage(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap()
    }

    #[test]
    fn each_kind_of_token_is_priced_at_its_rate() {
        let pricing = ModelPricing {
            input: 2.0,
            output: 8.0,
            cached_input: Some(0.5),
            cache_write: Some(2.5),
            reasoning: Some(10.0),
        };
        let cost = pricing.cost_of(&usage(json!({
            "input_tokens": 1_000_000, "cache_read_tokens": 400_000,
            "cache_creation_input_tokens": 100_000, "output_tokens": 300_000,
            "reasoning_tokens": 100_000,
        })));
        let expected = 0.5 * 2.0 + 0.4 * 0.5 + 0.1 * 2.5 + 0.2 * 8.0 + 0.1 * 10.0;
        assert!((cost - expected).abs() < 1e-12);
    }

    #[test]
    fn odd_counts_are_zero() {
        let pricing = ModelPricing {
            input: 1.0,
            output: 1.0,
            cached_input: None,
            cache_write: None,
            reasoning: None,
        };
        assert_eq!(
            pricing.cost_of(&usage(
                json!({"input_tokens": "x", "output_tokens": -5, "reasoning_tokens": true})
            )),
            0.0
        );
        assert_eq!(pricing.estimate(-1.0, 1_000_000.0), 1.0);
    }
}
