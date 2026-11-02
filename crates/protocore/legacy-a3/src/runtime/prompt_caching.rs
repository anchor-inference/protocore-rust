// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Where the provider should be asked to cache the prompt.
//!
//! The output is placement hints, not wire format: an adapter turns each
//! breakpoint into whatever the provider it talks to expects, so nothing here
//! knows a vendor schema. The strategy is the widely used one — the system
//! prefix plus the last three non-system messages — because the caps that
//! matter allow four explicit markers per request and invalidation runs
//! tools, then system, then messages, so locking the heaviest prefix first is
//! what keeps a long run's cache warm.
//!
//! A caller must place these ONCE per turn, after the system prompt is
//! rendered and before the tool loop starts. Recomputing them inside the loop
//! moves the trailing window on every iteration and busts the very cache the
//! placement exists to hold.

use crate::contracts::llm::CacheBreakpoint;
use crate::contracts::types::{Message, MessageRole};

/// The cap on explicit cache markers per request.
///
/// Going over it is a refusal from the providers that enforce it, and the
/// runtime honours the same number regardless of the adapter downstream: one
/// that ignores the hint is unharmed by a placement that respects the limit.
pub const MAX_BREAKPOINTS: i64 = 4;

/// Compute the cache breakpoints for `messages`.
///
/// Pure, idempotent and order-preserving: at most [`MAX_BREAKPOINTS`] entries,
/// ascending by index, no duplicates, and an empty history yields none. A
/// system prompt at index zero takes exactly one marker labelled for the
/// prefix; the rest go to the trailing non-system messages.
pub fn apply_system_and_3(messages: &[Message], cache_ttl: &str) -> Vec<CacheBreakpoint> {
    if messages.is_empty() {
        return Vec::new();
    }
    let mut breakpoints: Vec<CacheBreakpoint> = Vec::new();
    let mut quota_used = 0_i64;

    if messages[0].role == MessageRole::System {
        breakpoints.push(CacheBreakpoint {
            message_index: 0,
            cache_control_type: cache_ttl.to_string(),
            rationale: "system_prefix".to_string(),
        });
        quota_used += 1;
    }

    let remaining = MAX_BREAKPOINTS - quota_used;
    if remaining <= 0 {
        return breakpoints;
    }

    let non_system: Vec<i64> = messages
        .iter()
        .enumerate()
        .filter(|(_, message)| message.role != MessageRole::System)
        .map(|(index, _)| index as i64)
        .collect();
    let start = non_system.len().saturating_sub(remaining as usize);
    for index in &non_system[start..] {
        breakpoints.push(CacheBreakpoint {
            message_index: *index,
            cache_control_type: cache_ttl.to_string(),
            rationale: "trailing_message".to_string(),
        });
    }
    breakpoints
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::types::{ContentBlock, utc_now};
    use indexmap::IndexMap;

    fn message(role: MessageRole) -> Message {
        Message {
            role,
            content_blocks: vec![ContentBlock::text_block("x")],
            reasoning_content: None,
            created_at: utc_now(),
            metadata: IndexMap::new(),
        }
    }

    #[test]
    fn an_empty_history_places_nothing() {
        assert!(apply_system_and_3(&[], "5m").is_empty());
    }

    #[test]
    fn the_system_prefix_takes_the_first_marker() {
        let messages = vec![
            message(MessageRole::System),
            message(MessageRole::User),
            message(MessageRole::Assistant),
            message(MessageRole::User),
        ];
        let places = apply_system_and_3(&messages, "5m");
        let indices: Vec<i64> = places.iter().map(|b| b.message_index).collect();
        assert_eq!(indices, vec![0, 1, 2, 3]);
        assert_eq!(places[0].rationale, "system_prefix");
        assert_eq!(places[1].rationale, "trailing_message");
    }

    #[test]
    fn without_a_system_prompt_the_whole_quota_goes_to_the_tail() {
        let messages: Vec<Message> = (0..6).map(|_| message(MessageRole::User)).collect();
        let places = apply_system_and_3(&messages, "1h");
        let indices: Vec<i64> = places.iter().map(|b| b.message_index).collect();
        assert_eq!(indices, vec![2, 3, 4, 5]);
        assert!(places.iter().all(|b| b.cache_control_type == "1h"));
    }

    #[test]
    fn a_history_shorter_than_the_cap_gets_one_marker_each() {
        let messages = vec![message(MessageRole::System), message(MessageRole::User)];
        let places = apply_system_and_3(&messages, "5m");
        assert_eq!(places.len(), 2);
    }

    #[test]
    fn the_placement_never_exceeds_the_cap() {
        let mut messages = vec![message(MessageRole::System)];
        messages.extend((0..20).map(|_| message(MessageRole::User)));
        let places = apply_system_and_3(&messages, "ephemeral");
        assert_eq!(places.len() as i64, MAX_BREAKPOINTS);
        let indices: Vec<i64> = places.iter().map(|b| b.message_index).collect();
        let mut sorted = indices.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(indices, sorted);
    }
}
