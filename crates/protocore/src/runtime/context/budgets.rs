// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Formula-derived token budgets for one turn.
//!
//! Pure: the same [`RuntimeConstants`] snapshot yields the same
//! [`TokenBudgets`] on every pod. Every budget is derived from one canonical
//! input — `model_context_window` — and the per-section ratios beside it, so
//! nothing here caches and nothing here reads global state.

use serde::{Deserialize, Serialize};

use crate::contracts::RuntimeConstants;

/// Per-layer derived token budgets for one turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenBudgets {
    /// Hard upper bound: the provider's context window.
    pub max_context: i64,
    /// Above this many current tokens, compaction runs before the LLM call.
    pub compaction_trigger_tokens: i64,
    /// Emergency cliff: above this many current tokens a forced compaction
    /// runs before the LLM call rather than waiting for the provider to raise
    /// a context-window error. Strictly above `compaction_trigger_tokens`,
    /// because validation keeps the trigger ratio below the emergency one.
    pub compaction_emergency_tokens: i64,
    /// Tool results larger than this are stored as a blob.
    pub tool_result_truncation_threshold: i64,
    pub system_prompt_max_tokens: i64,
    pub skill_index_budget_tokens: i64,
    pub loaded_skills_budget_tokens: i64,
    pub tool_definitions_budget_tokens: i64,
    pub user_context_budget_tokens: i64,
    /// What is left for conversation history after the fixed overhead.
    pub history_budget_tokens: i64,
}

impl TokenBudgets {
    /// Sum of every fixed-overhead layer: system, skills, tools, user context.
    pub fn fixed_overhead_tokens(&self) -> i64 {
        self.system_prompt_max_tokens
            .saturating_add(self.skill_index_budget_tokens)
            .saturating_add(self.loaded_skills_budget_tokens)
            .saturating_add(self.tool_definitions_budget_tokens)
            .saturating_add(self.user_context_budget_tokens)
    }
}

/// Take the whole-number part of a fraction of the window, as the ratios are
/// declared against the window and a budget is counted in whole tokens.
fn scale(max_context: i64, ratio: f64) -> i64 {
    (max_context as f64 * ratio) as i64
}

/// What is left of the window after the fixed-overhead layers.
///
/// Each layer is a fraction of the window and the ratios sum below one, but
/// near i64::MAX the float products can round past the window. Summed in i128
/// the difference is exact, as the reference's ints are, and a value outside
/// i64 is held at the end of the range on its own side.
///
/// At that edge `history + fixed_overhead_tokens()` need not equal the window:
/// this difference is taken from the exact sum, while
/// [`TokenBudgets::fixed_overhead_tokens`] saturates its own.
fn history_budget(max_context: i64, layers: &[i64]) -> i64 {
    let fixed_overhead: i128 = layers.iter().copied().map(i128::from).sum();
    (i128::from(max_context) - fixed_overhead).clamp(i128::from(i64::MIN), i128::from(i64::MAX))
        as i64
}

/// Compute [`TokenBudgets`] from a snapshot.
///
/// The single source of truth for every derived value: the dashboard edits
/// the ratios, this turns them into token counts.
pub fn derive_budgets(rc: &RuntimeConstants) -> TokenBudgets {
    let max_context = rc.model_context_window;

    let system_prompt_max_tokens = scale(max_context, rc.system_prompt_max_ratio);
    let skill_index_budget_tokens = scale(max_context, rc.skill_index_budget_ratio);
    let loaded_skills_budget_tokens = scale(max_context, rc.loaded_skills_ratio);
    let tool_definitions_budget_tokens = scale(max_context, rc.tool_definitions_ratio);
    let user_context_budget_tokens = scale(max_context, rc.user_context_ratio);

    let history_budget_tokens = history_budget(
        max_context,
        &[
            system_prompt_max_tokens,
            skill_index_budget_tokens,
            loaded_skills_budget_tokens,
            tool_definitions_budget_tokens,
            user_context_budget_tokens,
        ],
    );

    TokenBudgets {
        max_context,
        compaction_trigger_tokens: scale(max_context, rc.compaction_trigger_ratio),
        compaction_emergency_tokens: scale(max_context, rc.compaction_emergency_ratio),
        tool_result_truncation_threshold: scale(max_context, rc.tool_result_truncation_ratio),
        system_prompt_max_tokens,
        skill_index_budget_tokens,
        loaded_skills_budget_tokens,
        tool_definitions_budget_tokens,
        user_context_budget_tokens,
        history_budget_tokens,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trigger_scales_with_the_window() {
        let small = derive_budgets(&RuntimeConstants {
            model_context_window: 32_768,
            ..RuntimeConstants::default()
        });
        let large = derive_budgets(&RuntimeConstants {
            model_context_window: 200_000,
            ..RuntimeConstants::default()
        });
        assert_eq!(small.compaction_trigger_tokens, (32_768.0 * 0.8) as i64);
        assert!(large.compaction_trigger_tokens > small.compaction_trigger_tokens);
    }

    #[test]
    fn history_is_the_window_minus_the_fixed_overhead() {
        let budgets = derive_budgets(&RuntimeConstants::default());
        assert_eq!(
            budgets.history_budget_tokens,
            budgets.max_context - budgets.fixed_overhead_tokens()
        );
        assert!(budgets.compaction_emergency_tokens > budgets.compaction_trigger_tokens);
    }

    #[test]
    fn the_largest_window_derives_without_overflow() {
        let budgets = derive_budgets(&RuntimeConstants {
            model_context_window: i64::MAX,
            ..RuntimeConstants::default()
        });
        assert!(budgets.history_budget_tokens >= 0);
        assert!(budgets.fixed_overhead_tokens() > 0);
        assert!(budgets.fixed_overhead_tokens() < budgets.max_context);
    }

    #[test]
    fn a_history_budget_outside_i64_keeps_its_sign() {
        assert_eq!(history_budget(i64::MAX, &[-1, -1]), i64::MAX);
        assert_eq!(history_budget(i64::MIN, &[1]), i64::MIN);
        assert_eq!(history_budget(0, &[i64::MAX; 5]), i64::MIN);
        assert_eq!(history_budget(100, &[10, 20]), 70);
    }
}
