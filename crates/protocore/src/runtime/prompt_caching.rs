// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/prompt_caching.py @ 5e0f073.
//!
//! Prompt-caching breakpoint placement, `system_and_3`: the system prompt at
//! index 0 (when the history starts with one) and the last non-system
//! messages, at most [`MAX_BREAKPOINTS`] in all. Placement hints only; the
//! provider adapter turns them into its wire format. The history is read,
//! never copied: the placement walks the roles from the end and stops once
//! the quota is filled.

use crate::contracts::llm::{CacheBreakpoint, CacheControlType};
use crate::contracts::types::MessageRole;
use crate::ports::engine_view::HistorySnapshot;

/// Anthropic's ceiling on explicit `cache_control` blocks per request
/// (`prompt_caching.py:70`).
pub const MAX_BREAKPOINTS: usize = 4;

/// The default TTL bucket of [`apply_system_and_3`] (`cache_ttl="5m"`).
pub const DEFAULT_CACHE_TTL: CacheControlType = CacheControlType::FiveMinutes;

/// Why a breakpoint stands where it does (`CacheBreakpoint.rationale`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Placement {
    /// The system prompt at index 0.
    SystemPrefix,
    /// One of the trailing non-system messages.
    TrailingMessage,
}

impl Placement {
    /// The rationale label the reference writes.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SystemPrefix => "system_prefix",
            Self::TrailingMessage => "trailing_message",
        }
    }
}

/// The placements `system_and_3` makes over `len` messages whose roles
/// `is_system(index)` reports, ascending by index (`prompt_caching.py:139-180`).
///
/// The reference lists every non-system index and keeps the last
/// `remaining`; walking back from the end and stopping at the quota gives
/// the same indices without reading the rest of the history.
pub fn placements(len: usize, mut is_system: impl FnMut(usize) -> bool) -> Vec<(usize, Placement)> {
    if len == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(MAX_BREAKPOINTS);
    let mut quota_used = 0;
    let first_is_system = is_system(0);
    if first_is_system {
        out.push((0, Placement::SystemPrefix));
        quota_used += 1;
    }
    let remaining = MAX_BREAKPOINTS - quota_used;
    if remaining == 0 {
        return out;
    }
    let mut trailing = Vec::with_capacity(remaining);
    for index in (0..len).rev() {
        if trailing.len() == remaining {
            break;
        }
        let system = if index == 0 {
            first_is_system
        } else {
            is_system(index)
        };
        if !system {
            trailing.push(index);
        }
    }
    out.extend(
        trailing
            .into_iter()
            .rev()
            .map(|index| (index, Placement::TrailingMessage)),
    );
    out
}

/// `apply_system_and_3(messages, *, cache_ttl="5m")`: the cache breakpoints
/// of `history`, each carrying `cache_ttl` (`prompt_caching.py:81`).
pub fn apply_system_and_3(
    history: &HistorySnapshot,
    cache_ttl: CacheControlType,
) -> Vec<CacheBreakpoint> {
    placements(history.len(), |index| {
        history
            .get(index)
            .is_some_and(|message| message.role == MessageRole::System)
    })
    .into_iter()
    .map(|(index, placement)| CacheBreakpoint {
        message_index: i64::try_from(index).unwrap_or(i64::MAX),
        cache_control_type: cache_ttl,
        rationale: placement.as_str().to_string(),
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::types::Message;

    fn history(roles: &[MessageRole]) -> HistorySnapshot {
        roles
            .iter()
            .map(|role| Message::text_message(*role, "x"))
            .collect()
    }

    fn indices(roles: &[MessageRole]) -> Vec<(i64, String)> {
        apply_system_and_3(&history(roles), DEFAULT_CACHE_TTL)
            .into_iter()
            .map(|bp| (bp.message_index, bp.rationale))
            .collect()
    }

    /// The reference's own two passes, for comparison.
    fn reference(roles: &[MessageRole]) -> Vec<(i64, String)> {
        let mut out = Vec::new();
        if roles.is_empty() {
            return out;
        }
        let mut used = 0;
        if roles[0] == MessageRole::System {
            out.push((0, "system_prefix".to_string()));
            used = 1;
        }
        let remaining = MAX_BREAKPOINTS - used;
        let non_sys: Vec<usize> = roles
            .iter()
            .enumerate()
            .filter(|(_, r)| **r != MessageRole::System)
            .map(|(i, _)| i)
            .collect();
        let start = non_sys.len().saturating_sub(remaining);
        for i in &non_sys[start..] {
            out.push((*i as i64, "trailing_message".to_string()));
        }
        out
    }

    #[test]
    fn every_short_role_sequence_places_as_the_reference_does() {
        let all = [
            MessageRole::System,
            MessageRole::User,
            MessageRole::Assistant,
            MessageRole::Tool,
        ];
        for len in 0..7usize {
            let combos = all.len().pow(len as u32);
            for mut code in 0..combos {
                let mut roles = Vec::with_capacity(len);
                for _ in 0..len {
                    roles.push(all[code % all.len()]);
                    code /= all.len();
                }
                assert_eq!(indices(&roles), reference(&roles), "{roles:?}");
            }
        }
    }

    #[test]
    fn ttl_is_carried_by_every_breakpoint() {
        let h = history(&[
            MessageRole::System,
            MessageRole::User,
            MessageRole::Assistant,
        ]);
        for ttl in [
            CacheControlType::Ephemeral,
            CacheControlType::FiveMinutes,
            CacheControlType::OneHour,
        ] {
            assert!(
                apply_system_and_3(&h, ttl)
                    .iter()
                    .all(|bp| bp.cache_control_type == ttl)
            );
        }
    }
}
