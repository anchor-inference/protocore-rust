// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/context/budgets.py @ 5e0f073.
//!
//! Formula-derived token budgets per turn. A pure function: the same
//! [`LoopConstants`] snapshot yields the same [`TokenBudgets`] on every pod.
//! Every budget is derived from the canonical input
//! (`model_context_window`) and per-section ratios.

use serde::{Deserialize, Serialize};

use crate::contracts::runtime_constants::LoopConstants;

/// Why the effective trigger is below the configured one: the ratio leaves no
/// room for a usable answer, the safety margin and one turn's headroom.
pub const TRIGGER_LIMITED_BY_ACCEPT_CEILING: &str = "accept_ceiling";

/// Per-layer derived token budgets for one turn.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TokenBudgets {
    /// Hard upper bound (the provider's context window).
    pub max_context: i64,
    /// When the prompt exceeds this, compaction runs before the LLM call: the
    /// effective trigger, the lower of the configured ratio and the largest
    /// prompt the provider still accepts (window less output reserve, safety
    /// margin and one turn's headroom).
    pub compaction_trigger_tokens: i64,
    /// `model_context_window * compaction_trigger_ratio`: the trigger as configured.
    pub configured_trigger_tokens: i64,
    /// [`TRIGGER_LIMITED_BY_ACCEPT_CEILING`] when the effective trigger is
    /// below the configured one; empty otherwise.
    pub trigger_limited_by: String,
    /// The emergency cliff, held strictly above the effective trigger.
    pub compaction_emergency_tokens: i64,
    /// Tool results larger than this are blobbed.
    pub tool_result_truncation_threshold: i64,
    /// The system prompt's budget.
    pub system_prompt_max_tokens: i64,
    /// The skill catalogue's budget.
    pub skill_index_budget_tokens: i64,
    /// The loaded skills' budget.
    pub loaded_skills_budget_tokens: i64,
    /// The tool definitions' budget.
    pub tool_definitions_budget_tokens: i64,
    /// The user context's budget.
    pub user_context_budget_tokens: i64,
    /// What is left for conversation history after the fixed overhead.
    pub history_budget_tokens: i64,
}

impl TokenBudgets {
    /// The sum of the fixed-overhead layers (system, skills, tools, user context).
    pub fn fixed_overhead_tokens(&self) -> i64 {
        self.system_prompt_max_tokens
            + self.skill_index_budget_tokens
            + self.loaded_skills_budget_tokens
            + self.tool_definitions_budget_tokens
            + self.user_context_budget_tokens
    }
}

/// `int(window * ratio)`: the product truncated toward zero, as Python's
/// `int()` truncates a float.
#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
fn share(window: i64, ratio: f64) -> i64 {
    (window as f64 * ratio) as i64
}

/// Compute the budgets of one snapshot.
pub fn derive_budgets(rc: &LoopConstants) -> TokenBudgets {
    let max_context = rc.model_context_window;
    // The trigger has to be a prompt size the provider still accepts: below
    // the window less the output reserve (where the serving stack counts the
    // requested output against the window), less the margin a fitted request
    // keeps for provider framing, less one turn's headroom - or the very turn
    // the trigger was meant to precede is the one that overflows.
    let output_reserve = if rc.provider_reserves_output_in_context_window {
        share(max_context, rc.llm_output_max_tokens_ratio).min(rc.llm_output_min_tokens)
    } else {
        0
    };
    let accept_ceiling = max_context
        - output_reserve
        - rc.request_context_safety_tokens
        - share(max_context, rc.compaction_trigger_turn_headroom_ratio);
    let configured_trigger = share(max_context, rc.compaction_trigger_ratio);
    let compaction_trigger = configured_trigger.min(accept_ceiling).max(1);
    let trigger_limited_by = if compaction_trigger < configured_trigger {
        TRIGGER_LIMITED_BY_ACCEPT_CEILING
    } else {
        ""
    };
    let compaction_emergency =
        share(max_context, rc.compaction_emergency_ratio).max(compaction_trigger + 1);
    let system_prompt_max = share(max_context, rc.system_prompt_max_ratio);
    let skill_index = share(max_context, rc.skill_index_budget_ratio);
    let loaded_skills = share(max_context, rc.loaded_skills_ratio);
    let tool_definitions = share(max_context, rc.tool_definitions_ratio);
    let user_context = share(max_context, rc.user_context_ratio);
    let fixed_overhead =
        system_prompt_max + skill_index + loaded_skills + tool_definitions + user_context;
    TokenBudgets {
        max_context,
        compaction_trigger_tokens: compaction_trigger,
        configured_trigger_tokens: configured_trigger,
        trigger_limited_by: trigger_limited_by.to_string(),
        compaction_emergency_tokens: compaction_emergency,
        tool_result_truncation_threshold: share(max_context, rc.tool_result_truncation_ratio),
        system_prompt_max_tokens: system_prompt_max,
        skill_index_budget_tokens: skill_index,
        loaded_skills_budget_tokens: loaded_skills,
        tool_definitions_budget_tokens: tool_definitions,
        user_context_budget_tokens: user_context,
        history_budget_tokens: max_context - fixed_overhead,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_trigger_sits_below_the_emergency_cliff_and_the_window() {
        let budgets = derive_budgets(&LoopConstants::default());
        assert!(budgets.compaction_trigger_tokens < budgets.compaction_emergency_tokens);
        assert!(budgets.compaction_trigger_tokens < budgets.max_context);
        assert_eq!(
            budgets.history_budget_tokens + budgets.fixed_overhead_tokens(),
            budgets.max_context
        );
    }
}
