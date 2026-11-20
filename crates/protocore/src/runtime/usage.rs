// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/usage.py @ 5e0f073.
//!
//! Per-engine token usage accumulator: a simple monotonic counter;
//! `add_from_delta` consumes the `ProviderDelta(kind=usage)` envelope's
//! payload. Includes the cache-stat fields - `cache_creation_tokens` and the
//! per-turn cache counters - so `message_stop.tokens_used` can surface a
//! real-time hit rate alongside the input/output totals.

use serde_json::{Map, Number, Value};

/// The largest count one usage report may state, from a provider or from a
/// host: the I-JSON range `2**53 - 1` (RFC 7493), as for a resumed counter.
/// The reference reads any Python integer; a count past it is refused
/// loudly (the provider's error, or `OverflowError` for a host's delta)
/// rather than counted in an `i64` that a later sum would overflow.
pub const USAGE_COUNT_LIMIT: i64 = (1 << 53) - 1;

/// The largest magnitude a run's usage counter may reach: the range a
/// snapshot carries a counter in and a resume takes it back
/// (`query_engine::resume::SNAPSHOT_NUMBER_LIMIT`, `2**53 - 1`), so a run
/// never counts to a total its own snapshot cannot be resumed from, and any
/// sum of two counters is exact in an `i64`.
pub const USAGE_TOTAL_LIMIT: i64 = (1 << 53) - 1;

/// An addition to a run's usage that would take a counter past
/// [`USAGE_TOTAL_LIMIT`]: nothing was added.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error(
    "the run's usage {field} is {current}; adding {added} passes {limit}, the most a native engine counts",
    limit = USAGE_TOTAL_LIMIT
)]
#[non_exhaustive]
pub struct UsageOverflow {
    /// The counter.
    pub field: &'static str,
    /// Its value before the addition.
    pub current: i64,
    /// What was to be added.
    pub added: i64,
}

/// Cumulative + this-turn usage breakdown (`TokenUsage`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TokenUsage {
    /// Input tokens of the run.
    pub input_tokens: i64,
    /// Output tokens of the run.
    pub output_tokens: i64,
    /// Input tokens read from the cache.
    pub cache_read_tokens: i64,
    /// Input tokens written to the cache.
    pub cache_creation_tokens: i64,
    /// Input tokens of this turn.
    pub this_turn_input: i64,
    /// Output tokens of this turn.
    pub this_turn_output: i64,
    /// Cache reads of this turn.
    pub this_turn_cache_read: i64,
    /// Cache writes of this turn.
    pub this_turn_cache_creation: i64,
}

/// What `TokenUsage.from_dict` raises: `int(...)` of a value that is not a
/// number or a numeric string.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum UsageDictError {
    /// `ValueError`, with its message.
    #[error("{0}")]
    ValueError(String),
    /// `TypeError`, with its message.
    #[error("{0}")]
    TypeError(String),
}

impl TokenUsage {
    /// `add(*, input_tokens=0, output_tokens=0, cache_read_tokens=0,
    /// cache_creation_tokens=0)`: the four counts, in that order.
    ///
    /// The reference adds Python integers and never overflows; a counter
    /// here is an `i64`, held to [`USAGE_TOTAL_LIMIT`] so that any sum of two
    /// of them (a turn's total, the cache hit rate's denominator) stays an
    /// `i64`. An addition that would take a counter past it, or below
    /// `-USAGE_TOTAL_LIMIT`, changes nothing and is [`UsageOverflow`]; the
    /// counts a provider reports are held to [`USAGE_COUNT_LIMIT`], so a run
    /// reaches it only after billions of calls of the largest such report.
    pub fn add(
        &mut self,
        input_tokens: i64,
        output_tokens: i64,
        cache_read_tokens: i64,
        cache_creation_tokens: i64,
    ) -> Result<(), UsageOverflow> {
        let sum = |field: &'static str, current: i64, added: i64| -> Result<i64, UsageOverflow> {
            current
                .checked_add(added)
                .filter(|total| total.unsigned_abs() <= USAGE_TOTAL_LIMIT.unsigned_abs())
                .ok_or(UsageOverflow {
                    field,
                    current,
                    added,
                })
        };
        let next = Self {
            input_tokens: sum("input_tokens", self.input_tokens, input_tokens)?,
            output_tokens: sum("output_tokens", self.output_tokens, output_tokens)?,
            cache_read_tokens: sum(
                "cache_read_tokens",
                self.cache_read_tokens,
                cache_read_tokens,
            )?,
            cache_creation_tokens: sum(
                "cache_creation_tokens",
                self.cache_creation_tokens,
                cache_creation_tokens,
            )?,
            this_turn_input: sum("this_turn_input", self.this_turn_input, input_tokens)?,
            this_turn_output: sum("this_turn_output", self.this_turn_output, output_tokens)?,
            this_turn_cache_read: sum(
                "this_turn_cache_read",
                self.this_turn_cache_read,
                cache_read_tokens,
            )?,
            this_turn_cache_creation: sum(
                "this_turn_cache_creation",
                self.this_turn_cache_creation,
                cache_creation_tokens,
            )?,
        };
        *self = next;
        Ok(())
    }

    /// Zero the four this-turn counters; the cumulative ones stay.
    pub fn reset_turn(&mut self) {
        self.this_turn_input = 0;
        self.this_turn_output = 0;
        self.this_turn_cache_read = 0;
        self.this_turn_cache_creation = 0;
    }

    /// This turn's input and output tokens together.
    pub fn this_turn_total(&self) -> i64 {
        // Within `USAGE_TOTAL_LIMIT` each (`add`), so the sum is exact; a
        // counter a host wrote past it saturates rather than panics.
        self.this_turn_input.saturating_add(self.this_turn_output)
    }

    /// Cache hit rate in [0, 1] for this turn: `cache_read / input`.
    ///
    /// `input_tokens` is the whole prompt with its cached part inside it,
    /// which is what every adapter normalises to; adding the cache reads on
    /// top once more counted them twice. Clamped to 1 in case a provider
    /// reports more cached tokens than prompt tokens; 0 when no input was
    /// observed.
    pub fn this_turn_cache_hit_rate(&self) -> f64 {
        if self.this_turn_input <= 0 {
            return 0.0;
        }
        let rate = self.this_turn_cache_read as f64 / self.this_turn_input as f64;
        // `min(rate, 1.0)`: the first unless the second is smaller.
        if 1.0 < rate { 1.0 } else { rate }
    }

    /// The eight counters, in field order.
    pub fn to_dict(&self) -> Map<String, Value> {
        let mut out = Map::new();
        for (key, value) in [
            ("input_tokens", self.input_tokens),
            ("output_tokens", self.output_tokens),
            ("cache_read_tokens", self.cache_read_tokens),
            ("cache_creation_tokens", self.cache_creation_tokens),
            ("this_turn_input", self.this_turn_input),
            ("this_turn_output", self.this_turn_output),
            ("this_turn_cache_read", self.this_turn_cache_read),
            ("this_turn_cache_creation", self.this_turn_cache_creation),
        ] {
            out.insert(key.to_owned(), Value::Number(Number::from(value)));
        }
        out
    }

    /// Every key is optional and defaults to 0; each present value goes
    /// through `int(...)`.
    pub fn from_dict(data: &Map<String, Value>) -> Result<Self, UsageDictError> {
        let get = |key: &str| -> Result<i64, UsageDictError> {
            match data.get(key) {
                None => Ok(0),
                Some(value) => py_int(value),
            }
        };
        Ok(Self {
            input_tokens: get("input_tokens")?,
            output_tokens: get("output_tokens")?,
            cache_read_tokens: get("cache_read_tokens")?,
            cache_creation_tokens: get("cache_creation_tokens")?,
            this_turn_input: get("this_turn_input")?,
            this_turn_output: get("this_turn_output")?,
            this_turn_cache_read: get("this_turn_cache_read")?,
            this_turn_cache_creation: get("this_turn_cache_creation")?,
        })
    }
}

/// `int(value)` for a JSON value: a bool is 0 or 1, a float is truncated, a
/// string is read as a decimal integer (surrounding white space and
/// underscores between digits allowed), anything else is a `TypeError`.
pub fn py_int(value: &Value) -> Result<i64, UsageDictError> {
    match value {
        Value::Bool(flag) => Ok(i64::from(*flag)),
        Value::Number(number) => {
            if let Some(int) = number.as_i64() {
                return Ok(int);
            }
            match number.as_f64() {
                Some(float) if float.is_nan() => Err(UsageDictError::ValueError(
                    "cannot convert float NaN to integer".to_owned(),
                )),
                Some(float) if float.is_infinite() => Err(UsageDictError::ValueError(
                    "cannot convert float infinity to integer".to_owned(),
                )),
                Some(float) => Ok(float.trunc() as i64),
                None => Err(UsageDictError::ValueError(format!(
                    "integer {number} does not fit"
                ))),
            }
        }
        Value::String(text) => parse_int_text(text),
        other => Err(UsageDictError::TypeError(format!(
            "int() argument must be a string, a bytes-like object or a real number, not '{}'",
            match other {
                Value::Null => "NoneType",
                Value::Array(_) => "list",
                _ => "dict",
            }
        ))),
    }
}

fn parse_int_text(text: &str) -> Result<i64, UsageDictError> {
    let invalid = || {
        UsageDictError::ValueError(format!(
            "invalid literal for int() with base 10: {}",
            crate::prompts::str_repr(text)
        ))
    };
    let trimmed = text.trim_matches(|c: char| crate::json_utils::pystr::is_py_space(u32::from(c)));
    let (negative, digits) = match trimmed.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, trimmed.strip_prefix('+').unwrap_or(trimmed)),
    };
    if digits.is_empty()
        || digits.starts_with('_')
        || digits.ends_with('_')
        || digits.contains("__")
        || !digits.chars().all(|c| c.is_ascii_digit() || c == '_')
    {
        return Err(invalid());
    }
    let clean: String = digits.chars().filter(|c| *c != '_').collect();
    let magnitude: i64 = clean.parse().map_err(|_| invalid())?;
    Ok(if negative { -magnitude } else { magnitude })
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_cache_hit_rate_is_the_cached_share_of_the_whole_prompt() {
        let usage = TokenUsage {
            this_turn_input: 2_970_000,
            this_turn_cache_read: 2_680_000,
            ..TokenUsage::default()
        };
        assert_eq!(
            usage.this_turn_cache_hit_rate(),
            2_680_000_f64 / 2_970_000_f64
        );
        assert_eq!(TokenUsage::default().this_turn_cache_hit_rate(), 0.0);
        let odd = TokenUsage {
            this_turn_input: 10,
            this_turn_cache_read: 12,
            ..TokenUsage::default()
        };
        assert_eq!(odd.this_turn_cache_hit_rate(), 1.0);
    }

    use super::*;
    use serde_json::json;

    fn map(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    #[test]
    fn add_grows_the_totals_and_this_turn_alike() {
        let mut usage = TokenUsage::default();
        usage.add(10, 4, 3, 2).unwrap();
        usage.add(1, 1, 1, 1).unwrap();
        assert_eq!(
            usage,
            TokenUsage {
                input_tokens: 11,
                output_tokens: 5,
                cache_read_tokens: 4,
                cache_creation_tokens: 3,
                this_turn_input: 11,
                this_turn_output: 5,
                this_turn_cache_read: 4,
                this_turn_cache_creation: 3,
            }
        );
    }

    #[test]
    fn reset_turn_zeroes_this_turn_only() {
        let mut usage = TokenUsage::default();
        usage.add(10, 4, 3, 2).unwrap();
        usage.reset_turn();
        assert_eq!(usage.input_tokens, 10);
        assert_eq!(usage.cache_creation_tokens, 2);
        assert_eq!(usage.this_turn_input, 0);
        assert_eq!(usage.this_turn_output, 0);
        assert_eq!(usage.this_turn_cache_read, 0);
        assert_eq!(usage.this_turn_cache_creation, 0);
    }

    #[test]
    fn this_turn_total_leaves_the_cache_out() {
        let mut usage = TokenUsage::default();
        usage.add(10, 4, 3, 2).unwrap();
        assert_eq!(usage.this_turn_total(), 14);
    }

    #[test]
    fn the_hit_rate_is_zero_without_input() {
        assert_eq!(TokenUsage::default().this_turn_cache_hit_rate(), 0.0);
    }

    #[test]
    fn the_hit_rate_is_read_over_the_whole_input() {
        let mut usage = TokenUsage::default();
        usage.add(100, 0, 75, 0).unwrap();
        assert_eq!(usage.this_turn_cache_hit_rate(), 0.75);
        // Cache reads without input are no rate at all.
        let mut no_input = TokenUsage::default();
        no_input.add(0, 0, 5, 0).unwrap();
        assert_eq!(no_input.this_turn_cache_hit_rate(), 0.0);
    }

    #[test]
    fn a_negative_total_input_reads_as_zero() {
        let mut usage = TokenUsage::default();
        usage.add(-3, 0, 0, 0).unwrap();
        assert_eq!(usage.this_turn_cache_hit_rate(), 0.0);
    }

    #[test]
    fn to_dict_keeps_the_field_order() {
        let mut usage = TokenUsage::default();
        usage.add(1, 2, 3, 4).unwrap();
        let dict = usage.to_dict();
        assert_eq!(
            dict.keys().map(String::as_str).collect::<Vec<_>>(),
            [
                "input_tokens",
                "output_tokens",
                "cache_read_tokens",
                "cache_creation_tokens",
                "this_turn_input",
                "this_turn_output",
                "this_turn_cache_read",
                "this_turn_cache_creation",
            ]
        );
        assert_eq!(dict["cache_creation_tokens"], json!(4));
    }

    #[test]
    fn from_dict_defaults_the_missing_keys_to_zero() {
        let usage = TokenUsage::from_dict(&map(json!({"output_tokens": 7}))).unwrap();
        assert_eq!(usage.output_tokens, 7);
        assert_eq!(usage.input_tokens, 0);
        assert_eq!(
            TokenUsage::from_dict(&Map::new()).unwrap(),
            TokenUsage::default()
        );
    }

    #[test]
    fn from_dict_round_trips_to_dict() {
        let mut usage = TokenUsage::default();
        usage.add(1, 2, 3, 4).unwrap();
        assert_eq!(TokenUsage::from_dict(&usage.to_dict()).unwrap(), usage);
    }

    #[test]
    fn from_dict_reads_values_through_int() {
        let usage = TokenUsage::from_dict(&map(json!({
            "input_tokens": 3.9,
            "output_tokens": "12",
            "cache_read_tokens": true,
            "cache_creation_tokens": " 1_000 ",
            "this_turn_input": -2.5,
        })))
        .unwrap();
        assert_eq!(usage.input_tokens, 3);
        assert_eq!(usage.output_tokens, 12);
        assert_eq!(usage.cache_read_tokens, 1);
        assert_eq!(usage.cache_creation_tokens, 1000);
        assert_eq!(usage.this_turn_input, -2);
    }

    #[test]
    fn from_dict_refuses_what_int_refuses() {
        assert_eq!(
            TokenUsage::from_dict(&map(json!({"input_tokens": "x"}))),
            Err(UsageDictError::ValueError(
                "invalid literal for int() with base 10: 'x'".to_owned()
            ))
        );
        assert_eq!(
            TokenUsage::from_dict(&map(json!({"input_tokens": null}))),
            Err(UsageDictError::TypeError(
                "int() argument must be a string, a bytes-like object or a real number, not \
                 'NoneType'"
                    .to_owned()
            ))
        );
        assert!(TokenUsage::from_dict(&map(json!({"input_tokens": "1__0"}))).is_err());
        assert!(TokenUsage::from_dict(&map(json!({"input_tokens": ""}))).is_err());
        assert!(TokenUsage::from_dict(&map(json!({"input_tokens": "1.5"}))).is_err());
    }

    #[test]
    fn a_run_total_is_held_to_the_range_a_snapshot_resumes() {
        assert_eq!(
            USAGE_TOTAL_LIMIT,
            crate::runtime::query_engine::resume::SNAPSHOT_NUMBER_LIMIT
        );
        let mut usage = TokenUsage::default();
        usage.add(USAGE_COUNT_LIMIT, 0, 0, 0).unwrap();
        let error = usage.add(1, 0, 0, 0).unwrap_err();
        assert_eq!(error.current, USAGE_COUNT_LIMIT);
        assert_eq!(usage.input_tokens, USAGE_COUNT_LIMIT);
    }

    #[test]
    fn an_addition_past_the_range_changes_nothing() {
        let mut usage = TokenUsage::default();
        usage.add(USAGE_TOTAL_LIMIT, 1, 0, 0).unwrap();
        let before = usage;
        for (i, o, r, c) in [
            (1, 0, 0, 0),
            (0, i64::MAX, 0, 0),
            (0, 0, i64::MIN, 0),
            (0, 0, 0, USAGE_TOTAL_LIMIT + 1),
        ] {
            let error = usage.add(i, o, r, c).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("the most a native engine counts"),
                "{error}"
            );
            assert_eq!(usage, before);
        }
        // Any two counters still add up exactly.
        usage.this_turn_output = USAGE_TOTAL_LIMIT;
        usage.this_turn_cache_read = USAGE_TOTAL_LIMIT;
        assert_eq!(usage.this_turn_total(), USAGE_TOTAL_LIMIT * 2);
        assert!(usage.this_turn_cache_hit_rate() > 0.0);
        let mut written = TokenUsage {
            this_turn_input: i64::MAX,
            this_turn_output: i64::MAX,
            this_turn_cache_read: i64::MAX,
            ..TokenUsage::default()
        };
        assert_eq!(written.this_turn_total(), i64::MAX);
        assert_eq!(written.this_turn_cache_hit_rate(), 1.0);
        written.reset_turn();
    }
}
