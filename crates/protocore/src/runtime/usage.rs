// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Per-engine token usage accumulator.
//!
//! A simple monotonic counter. The cumulative totals answer "what has this run
//! spent", the `this_turn_*` counters answer "what did the turn now closing
//! spend", and the cache pair is what lets a `message_stop` carry a real-time
//! hit rate next to the input and output totals.

use indexmap::IndexMap;
use serde_json::Value;

/// Cumulative and this-turn usage breakdown.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TokenUsage {
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_creation_tokens: i64,
    pub this_turn_input: i64,
    pub this_turn_output: i64,
    pub this_turn_cache_read: i64,
    pub this_turn_cache_creation: i64,
}

impl TokenUsage {
    pub fn add(
        &mut self,
        input_tokens: i64,
        output_tokens: i64,
        cache_read_tokens: i64,
        cache_creation_tokens: i64,
    ) {
        self.input_tokens += input_tokens;
        self.output_tokens += output_tokens;
        self.cache_read_tokens += cache_read_tokens;
        self.cache_creation_tokens += cache_creation_tokens;
        self.this_turn_input += input_tokens;
        self.this_turn_output += output_tokens;
        self.this_turn_cache_read += cache_read_tokens;
        self.this_turn_cache_creation += cache_creation_tokens;
    }

    pub fn reset_turn(&mut self) {
        self.this_turn_input = 0;
        self.this_turn_output = 0;
        self.this_turn_cache_read = 0;
        self.this_turn_cache_creation = 0;
    }

    pub fn this_turn_total(&self) -> i64 {
        self.this_turn_input + self.this_turn_output
    }

    /// Cache hit rate in `[0, 1]` for this turn.
    ///
    /// `cache_read / (cache_read + new_input_tokens)`, and `0.0` when no input
    /// tokens were observed at all.
    pub fn this_turn_cache_hit_rate(&self) -> f64 {
        let total_input = self.this_turn_input + self.this_turn_cache_read;
        if total_input <= 0 {
            return 0.0;
        }
        self.this_turn_cache_read as f64 / total_input as f64
    }

    /// The fields in declaration order, which is the order a dump prints them.
    pub fn to_map(&self) -> IndexMap<String, i64> {
        let mut out = IndexMap::new();
        out.insert("input_tokens".to_string(), self.input_tokens);
        out.insert("output_tokens".to_string(), self.output_tokens);
        out.insert("cache_read_tokens".to_string(), self.cache_read_tokens);
        out.insert(
            "cache_creation_tokens".to_string(),
            self.cache_creation_tokens,
        );
        out.insert("this_turn_input".to_string(), self.this_turn_input);
        out.insert("this_turn_output".to_string(), self.this_turn_output);
        out.insert("this_turn_cache_read".to_string(), self.this_turn_cache_read);
        out.insert(
            "this_turn_cache_creation".to_string(),
            self.this_turn_cache_creation,
        );
        out
    }

    /// Read a persisted usage map back, defaulting every absent field to zero.
    pub fn from_value(data: &Value) -> Self {
        let read = |name: &str| -> i64 {
            data.get(name)
                .and_then(|v| {
                    v.as_i64()
                        .or_else(|| v.as_f64().map(|f| f as i64))
                })
                .unwrap_or(0)
        };
        Self {
            input_tokens: read("input_tokens"),
            output_tokens: read("output_tokens"),
            cache_read_tokens: read("cache_read_tokens"),
            cache_creation_tokens: read("cache_creation_tokens"),
            this_turn_input: read("this_turn_input"),
            this_turn_output: read("this_turn_output"),
            this_turn_cache_read: read("this_turn_cache_read"),
            this_turn_cache_creation: read("this_turn_cache_creation"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reset_turn_leaves_the_cumulative_totals_alone() {
        let mut usage = TokenUsage::default();
        usage.add(10, 5, 0, 0);
        usage.reset_turn();
        assert_eq!(usage.input_tokens, 10);
        assert_eq!(usage.output_tokens, 5);
        assert_eq!(usage.this_turn_input, 0);
        assert_eq!(usage.this_turn_total(), 0);
    }

    #[test]
    fn the_hit_rate_is_zero_when_nothing_was_read() {
        let usage = TokenUsage::default();
        assert_eq!(usage.this_turn_cache_hit_rate(), 0.0);
        let mut usage = TokenUsage::default();
        usage.add(3, 0, 1, 0);
        assert_eq!(usage.this_turn_cache_hit_rate(), 0.25);
    }

    #[test]
    fn a_dump_round_trips_through_a_map() {
        let mut usage = TokenUsage::default();
        usage.add(7, 3, 2, 1);
        let dumped = serde_json::to_value(usage.to_map()).expect("dump");
        assert_eq!(TokenUsage::from_value(&dumped), usage);
        let dumped_keys = usage.to_map();
        let keys: Vec<&String> = dumped_keys.keys().collect();
        assert_eq!(keys[0], "input_tokens");
        assert_eq!(keys[7], "this_turn_cache_creation");
    }
}
