// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `ContextManager` — assembles the layered context bundle and drives
//! compaction.
//!
//! Pure-ish: every call rebuilds the budgets from the latest snapshot. Nothing
//! is cached at module level, because no per-pod state may affect a decision
//! that has to be the same on every pod.

use indexmap::IndexMap;

use crate::contracts::blob::IBlobStore;
use crate::contracts::llm::{ILLMProvider, LLMObservabilityContext};
use crate::contracts::runtime_constants::RuntimeConstants;
use crate::contracts::skills::SkillBundle;
use crate::contracts::types::{Message, ToolDefinition};
use crate::runtime::context::budgets::{TokenBudgets, derive_budgets};
use crate::runtime::context::compaction::{
    CompactionAttempt, CompactionExhaustedError, CompactionState, SkipReason, Tier1Result,
    Tier2Result, estimate_message_tokens, run_tier1_truncation, run_tier2_summarisation,
};
use crate::runtime::token_counting::{LanguageProfile, detect_profile};

/// Output of [`ContextManager::build_context`].
///
/// The bundle is what the loop forwards to the provider.
/// `system_prompt_sections` is the assembled prefix; `messages` is the
/// (possibly compacted) history.
#[derive(Debug, Clone, PartialEq)]
pub struct ContextBundle {
    pub system_prompt_sections: Vec<String>,
    pub tools: Vec<ToolDefinition>,
    pub messages: Vec<Message>,
    pub active_language: String,
    pub budgets: TokenBudgets,
}

/// Return `"ru"` or `"en"` from the Cyrillic-ratio heuristic.
///
/// Defaults to `"en"` for empty or undetectable content.
pub fn detect_active_language(latest_message: Option<&Message>) -> String {
    let Some(message) = latest_message else {
        return "en".to_string();
    };
    let text = message.text();
    if text.is_empty() {
        return "en".to_string();
    }
    match detect_profile(&text) {
        LanguageProfile::CyrillicProse | LanguageProfile::CyrillicInJsonEscape => "ru".to_string(),
        _ => "en".to_string(),
    }
}

/// Sum the estimated tokens across every message in `history`.
///
/// The cheap pre-flight counter used before asking the provider for the
/// authoritative count. Per-message accounting is delegated to
/// [`estimate_message_tokens`], the single exhaustive estimator that covers
/// every content block kind PLUS `reasoning_content`, so no block is ever
/// silently counted as zero.
pub fn estimate_history_tokens(history: &[Message], rc: &RuntimeConstants) -> i64 {
    history
        .iter()
        .map(|message| estimate_message_tokens(message, rc))
        .fold(0, i64::saturating_add)
}

/// Builds the per-turn [`ContextBundle`] and drives compaction.
///
/// The manager is stateless across calls with respect to context assembly: it
/// reads the snapshot fresh and operates on the history it is given.
///
/// Compaction state is persisted by the caller — the retry counter and the
/// summarised-turn ids — and passed in as [`CompactionState`].
///
/// Pin state IS persisted on the manager, so [`ContextManager::pin_tool`] can
/// cap the per-run pin list at `pinned_tool_max_count` and evict the
/// least-recently-pinned entry on overflow. It lives here because at most one
/// manager is built per run, which scopes the pin list to the run without extra
/// plumbing on the compaction state.
#[derive(Debug, Clone)]
pub struct ContextManager {
    rc: RuntimeConstants,
    // LRU pin tracking. An insertion-ordered map gives cheap promotion on a
    // re-pin and first-in eviction on overflow. Only the names and their
    // relative order matter here; the tool descriptors live in the registry.
    pinned_tools: IndexMap<String, ()>,
}

impl ContextManager {
    pub fn new(rc: RuntimeConstants) -> Self {
        Self {
            rc,
            pinned_tools: IndexMap::new(),
        }
    }

    pub fn rc(&self) -> &RuntimeConstants {
        &self.rc
    }

    // ------------------------------------------------------------------
    // pin LRU
    // ------------------------------------------------------------------

    /// Pin a tool by name, with LRU promotion and cap enforcement.
    ///
    /// A pinned set can grow unbounded without a cap — a latent cache-bloat
    /// risk, since every pinned tool stays in the prompt prefix regardless of
    /// retrieval scoring. The cap is read fresh from `pinned_tool_max_count`,
    /// so an operator tightening it takes effect on the next pin without a
    /// redeploy.
    ///
    /// Re-pinning an already-pinned name moves it to the most-recently-used
    /// position and evicts nothing. Pinning a new name at the cap evicts the
    /// oldest entry and returns its name, so the caller can update the
    /// visibility policy that consumes the list. Pinning with a cap at or below
    /// zero is a no-op — defensive, since the snapshot field is validated
    /// positive.
    pub fn pin_tool(&mut self, name: &str) -> Option<String> {
        if name.is_empty() {
            return None;
        }
        let cap = self.rc.pinned_tool_max_count.max(0);
        if cap <= 0 {
            return None;
        }
        if self.pinned_tools.contains_key(name) {
            self.pinned_tools.shift_remove(name);
            self.pinned_tools.insert(name.to_string(), ());
            return None;
        }
        let mut evicted: Option<String> = None;
        if self.pinned_tools.len() as i64 >= cap {
            // Removing at index 0 takes the OLDEST insertion — the LRU, because
            // every re-pin moves its entry to the end.
            if let Some((evicted_name, _)) = self.pinned_tools.shift_remove_index(0) {
                evicted = Some(evicted_name);
            }
        }
        self.pinned_tools.insert(name.to_string(), ());
        evicted
    }

    /// The current LRU-ordered pinned tool names, oldest first.
    ///
    /// Insertion order, with a re-pin promoting to the end. A caller building a
    /// visibility policy passes them as a set; the order is preserved here so
    /// the caller MAY render or log the recency.
    pub fn pinned_tool_names(&self) -> Vec<String> {
        self.pinned_tools.keys().cloned().collect()
    }

    /// Assemble the layered context bundle.
    ///
    /// Filtering and retrieval of tools is the caller's concern. The skill
    /// index block is the pre-rendered catalog, injected between the system
    /// prompt proper and the loaded skill bodies.
    pub fn build_context(
        &self,
        history: &[Message],
        tools: &[ToolDefinition],
        skills_loaded: &[SkillBundle],
        system_prompt_sections: &[String],
        skill_index_block: &str,
    ) -> ContextBundle {
        let budgets = derive_budgets(&self.rc);
        let latest = history.last();
        let language = detect_active_language(latest);

        // Render skill bodies as system-prompt prepends. Each body is capped at
        // the loaded-skills budget divided by the per-run skill cap, to keep the
        // prefix stable.
        let mut prepended_skills: Vec<String> = Vec::new();
        if !skills_loaded.is_empty() {
            let max_per_skill =
                (budgets.loaded_skills_budget_tokens / self.rc.max_skills_per_run.max(1)).max(1);
            let take = self.rc.max_skills_per_run.max(0) as usize;
            for bundle in skills_loaded.iter().take(take) {
                let mut body = bundle.body.clone();
                // Token-cap each loaded skill body — a soft truncation by
                // character count using the tunable chars-per-token heuristic.
                let budget_chars = max_per_skill
                    .saturating_mul(self.rc.skill_body_chars_per_token)
                    .max(0) as usize;
                let chars: Vec<char> = body.chars().collect();
                if chars.len() > budget_chars {
                    body = chars[..budget_chars].iter().collect::<String>() + "…";
                }
                prepended_skills.push(format!(
                    "<loaded-skill name=\"{}\">\n{}\n</loaded-skill>",
                    bundle.manifest.name, body
                ));
            }
        }

        let mut sections: Vec<String> = system_prompt_sections.to_vec();
        if !skill_index_block.is_empty() {
            sections.push(skill_index_block.to_string());
        }
        sections.extend(prepended_skills);

        ContextBundle {
            system_prompt_sections: sections,
            tools: tools.to_vec(),
            messages: history.to_vec(),
            active_language: language,
            budgets,
        }
    }

    /// Run Tier 1 truncation; fall through to Tier 2 if it did not free enough.
    ///
    /// Increments the retry counter on every failed attempt and reports
    /// exhaustion once `compaction_failed_max_retries` is breached.
    ///
    /// `protect_tail_from_index`, set only by the per-iteration gate, exempts
    /// the current just-executed tool-result batch from BOTH tiers on top of
    /// the keep window, so a batch wider than the keep window cannot have its
    /// fresh, unconsumed results compacted in the same iteration they were
    /// produced.
    #[allow(clippy::too_many_arguments)]
    pub async fn run_compaction(
        &self,
        blob_store: &dyn IBlobStore,
        compaction_llm: Option<&dyn ILLMProvider>,
        history: &mut Vec<Message>,
        compaction_state: &mut CompactionState,
        tenant_id: &str,
        model_name: &str,
        observability: Option<LLMObservabilityContext>,
        protect_tail_from_index: Option<usize>,
        mut on_skip: impl FnMut(usize, SkipReason),
    ) -> Result<CompactionAttempt, CompactionExhaustedError> {
        let budgets = derive_budgets(&self.rc);
        let tokens_before = estimate_history_tokens(history, &self.rc);

        let mut attempt = CompactionAttempt {
            tokens_before,
            ..Default::default()
        };

        let tier1 = match run_tier1_truncation(
            history,
            blob_store,
            tenant_id,
            &self.rc,
            budgets.tool_result_truncation_threshold,
            None,
            protect_tail_from_index,
        )
        .await
        {
            Ok(tier1) => tier1,
            Err(_) => {
                compaction_state.retry_count += 1;
                if compaction_state.retry_count > self.rc.compaction_failed_max_retries {
                    return Err(CompactionExhaustedError(
                        "tier1 truncation exhausted retries".into(),
                    ));
                }
                // A failed Tier-1 pass freed nothing, but `tokens_after`
                // defaults to zero. Stamp the real current estimate before
                // returning, so the caller's completion event does not report a
                // phantom full clear.
                attempt.tokens_after = estimate_history_tokens(history, &self.rc);
                return Ok(attempt);
            }
        };

        compaction_state
            .blob_refs_created
            .extend(tier1.blob_refs_created.iter().cloned());
        let tier1_tokens_freed = tier1.tokens_freed;
        attempt.tier1 = Some(tier1);

        // Only fire Tier 2 if Tier 1 did not clear enough. The bar is the
        // trigger threshold scaled by the routine minimum-clear ratio.
        let min_clear_target = (budgets.compaction_trigger_tokens as f64
            * self.rc.compaction_routine_min_clear_ratio) as i64;
        if tier1_tokens_freed < min_clear_target
            && let Some(compaction_llm) = compaction_llm
        {
            let tier2 = run_tier2_summarisation(
                history,
                compaction_llm,
                compaction_state,
                &self.rc,
                model_name,
                observability,
                protect_tail_from_index,
                // Tier 2 only needs to make up the shortfall Tier 1 left
                // against the minimum-clear target; bounding its per-pass call
                // count to that budget beats summarising every eligible turn
                // serially.
                Some(min_clear_target - tier1_tokens_freed),
                &mut on_skip,
            )
            .await;
            attempt.tier2 = Some(tier2);
        }

        let tokens_after = estimate_history_tokens(history, &self.rc);
        attempt.tokens_after = tokens_after;

        // Success resets the retry counter for the next compaction.
        if attempt.tokens_after < tokens_before {
            compaction_state.reset_retries();
        } else {
            compaction_state.retry_count += 1;
            if compaction_state.retry_count > self.rc.compaction_failed_max_retries {
                return Err(CompactionExhaustedError(
                    "compaction made no progress over retry budget".into(),
                ));
            }
        }

        Ok(attempt)
    }

    /// Run BOTH tiers unconditionally, for recovery after a provider rejects an
    /// over-window request.
    ///
    /// Unlike [`ContextManager::run_compaction`], which gates Tier 2 behind a
    /// "Tier 1 did not free enough" check, this always runs both: the provider
    /// has already signalled that the request exceeds the window, so as much as
    /// possible must be freed before re-streaming.
    ///
    /// `protect_tail_from_index`, set only by the per-iteration emergency-cliff
    /// gate, exempts the current just-executed tool-result batch from BOTH
    /// tiers on top of the keep window. The reactive caller passes `None`: the
    /// provider already rejected the request, so the whole history is fair game
    /// and the most recent batch was never accepted on the wire.
    #[allow(clippy::too_many_arguments)]
    pub async fn force_compaction(
        &self,
        blob_store: &dyn IBlobStore,
        compaction_llm: Option<&dyn ILLMProvider>,
        history: &mut Vec<Message>,
        compaction_state: &mut CompactionState,
        tenant_id: &str,
        model_name: &str,
        observability: Option<LLMObservabilityContext>,
        protect_tail_from_index: Option<usize>,
        mut on_skip: impl FnMut(usize, SkipReason),
    ) -> Result<CompactionAttempt, CompactionExhaustedError> {
        let budgets = derive_budgets(&self.rc);
        let tokens_before = estimate_history_tokens(history, &self.rc);

        let mut attempt = CompactionAttempt {
            tokens_before,
            ..Default::default()
        };

        // Tier 1 always runs.
        let tier1 = match run_tier1_truncation(
            history,
            blob_store,
            tenant_id,
            &self.rc,
            budgets.tool_result_truncation_threshold,
            None,
            protect_tail_from_index,
        )
        .await
        {
            Ok(tier1) => tier1,
            Err(_) => {
                compaction_state.retry_count += 1;
                if compaction_state.retry_count > self.rc.compaction_failed_max_retries {
                    return Err(CompactionExhaustedError(
                        "force_compaction tier1 truncation exhausted retries".into(),
                    ));
                }
                Tier1Result {
                    tokens_freed: 0,
                    blob_refs_created: Vec::new(),
                    messages_modified: 0,
                }
            }
        };

        compaction_state
            .blob_refs_created
            .extend(tier1.blob_refs_created.iter().cloned());
        attempt.tier1 = Some(tier1);

        // Tier 2 ALWAYS runs in force mode: the provider already signalled the
        // window was exceeded.
        if let Some(compaction_llm) = compaction_llm {
            // Free aggressively but bounded — enough to bring the post-Tier-1
            // history back under the trigger threshold so the request can
            // re-stream, without summarising every eligible turn serially.
            let tokens_after_tier1 = estimate_history_tokens(history, &self.rc);
            let free_target = tokens_after_tier1 - budgets.compaction_trigger_tokens;
            let tier2 = run_tier2_summarisation(
                history,
                compaction_llm,
                compaction_state,
                &self.rc,
                model_name,
                observability,
                protect_tail_from_index,
                if free_target > 0 {
                    Some(free_target)
                } else {
                    None
                },
                &mut on_skip,
            )
            .await;
            attempt.tier2 = Some(tier2);
        }

        let tokens_after = estimate_history_tokens(history, &self.rc);
        attempt.tokens_after = tokens_after;

        // ANY progress — tokens freed, a Tier-1 message modified, or a Tier-2
        // turn summarised — resets the retry counter. A no-progress force pass
        // increments it the same way a routine one does.
        let progress_made = tokens_after < tokens_before
            || attempt
                .tier1
                .as_ref()
                .is_some_and(|t| t.messages_modified > 0)
            || attempt
                .tier2
                .as_ref()
                .is_some_and(|t: &Tier2Result| t.turns_summarised > 0);
        if progress_made {
            compaction_state.reset_retries();
        } else {
            compaction_state.retry_count += 1;
            if compaction_state.retry_count > self.rc.compaction_failed_max_retries {
                return Err(CompactionExhaustedError(
                    "force_compaction made no progress over retry budget".into(),
                ));
            }
        }

        Ok(attempt)
    }

    /// Best estimate of the current prompt size in tokens.
    ///
    /// The character-based heuristic is only a cold-start proxy: it
    /// systematically under-counts adversarial content — digit-dense tables,
    /// multilingual prose — by a factor of two or three against the real
    /// provider tokenizer, so a history that already occupies more than twice
    /// the context window can still read below the compaction trigger. Once the
    /// provider has reported a real prompt token count for a prior call, that
    /// ground truth is the floor: history only grows between calls, so the last
    /// real prompt size is a valid lower bound on the current one. The
    /// heuristic still governs the cold start (turn one, no usage yet) and the
    /// post-compaction case, where the observed count is reset to zero so the
    /// freshly shrunk history is re-measured cheaply.
    pub fn current_prompt_tokens(&self, history: &[Message], observed_prompt_tokens: i64) -> i64 {
        let estimated = estimate_history_tokens(history, &self.rc);
        estimated.max(observed_prompt_tokens.max(0))
    }

    /// Whether the current prompt exceeds the trigger threshold.
    pub fn needs_compaction(&self, history: &[Message], observed_prompt_tokens: i64) -> bool {
        let budgets = derive_budgets(&self.rc);
        self.current_prompt_tokens(history, observed_prompt_tokens)
            > budgets.compaction_trigger_tokens
    }

    /// Whether the current prompt exceeds the emergency cliff.
    ///
    /// When this is true the runtime should force both tiers proactively rather
    /// than waiting for the provider to reject the request. The emergency
    /// budget is strictly above the trigger, because validation keeps the
    /// trigger ratio below the emergency one.
    pub fn needs_emergency_compaction(
        &self,
        history: &[Message],
        observed_prompt_tokens: i64,
    ) -> bool {
        let budgets = derive_budgets(&self.rc);
        self.current_prompt_tokens(history, observed_prompt_tokens)
            > budgets.compaction_emergency_tokens
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::types::{ContentBlock, MessageRole};
    use std::collections::HashMap;

    fn user(text: &str) -> Message {
        Message {
            role: MessageRole::User,
            content_blocks: vec![ContentBlock::text_block(text)],
            reasoning_content: None,
            created_at: crate::contracts::types::utc_now(),
            metadata: IndexMap::new(),
        }
    }

    fn manager(rc: RuntimeConstants) -> ContextManager {
        ContextManager::new(rc)
    }

    #[test]
    fn the_active_language_follows_the_cyrillic_ratio() {
        assert_eq!(detect_active_language(None), "en");
        assert_eq!(detect_active_language(Some(&user(""))), "en");
        assert_eq!(detect_active_language(Some(&user("hello world"))), "en");
        assert_eq!(detect_active_language(Some(&user("Привет мир"))), "ru");
        assert_eq!(
            detect_active_language(Some(&user(r#"{"q": "Привет"}"#))),
            "ru"
        );
    }

    #[test]
    fn the_history_estimate_grows_with_the_content() {
        let rc = RuntimeConstants::default();
        assert_eq!(estimate_history_tokens(&[], &rc), 0);
        let short = [user("hi")];
        let long = [user(&"x".repeat(1000))];
        assert!(estimate_history_tokens(&long, &rc) > estimate_history_tokens(&short, &rc));
    }

    #[test]
    fn the_bundle_reports_the_window_and_the_detected_language() {
        let rc = RuntimeConstants {
            model_context_window: 4_096,
            ..Default::default()
        };
        let manager = manager(rc);
        let bundle = manager.build_context(&[user("hello")], &[], &[], &[], "");
        assert_eq!(bundle.active_language, "en");
        assert_eq!(bundle.budgets.max_context, 4_096);
        assert_eq!(bundle.messages.len(), 1);
    }

    #[test]
    fn a_pin_promotes_on_repeat_and_evicts_the_oldest_at_the_cap() {
        let rc = RuntimeConstants {
            pinned_tool_max_count: 3,
            ..Default::default()
        };
        let mut manager = manager(rc);
        assert_eq!(manager.pin_tool("A"), None);
        assert_eq!(manager.pin_tool("B"), None);
        assert_eq!(manager.pin_tool("C"), None);
        assert_eq!(manager.pin_tool("A"), None);
        assert_eq!(manager.pinned_tool_names(), vec!["B", "C", "A"]);
        assert_eq!(manager.pin_tool("D"), Some("B".to_string()));
        assert_eq!(manager.pinned_tool_names(), vec!["C", "A", "D"]);
        assert_eq!(manager.pin_tool(""), None);
    }

    #[test]
    fn the_observed_prompt_size_is_a_floor_and_never_an_override() {
        let rc = RuntimeConstants {
            model_context_window: 65_536,
            ..Default::default()
        };
        let manager = manager(rc);
        let tiny = [user("hi")];
        assert!(!manager.needs_compaction(&tiny, 0));
        assert!(manager.needs_compaction(&tiny, 147_892));
        assert!(manager.needs_emergency_compaction(&tiny, 147_892));
        assert!(!manager.needs_compaction(&tiny, 10_000));
        assert!(!manager.needs_emergency_compaction(&tiny, 10_000));
    }

    #[test]
    fn a_large_history_trips_the_gate_without_any_observation() {
        let rc = RuntimeConstants {
            model_context_window: 512,
            ..Default::default()
        };
        let manager = manager(rc);
        assert!(manager.needs_compaction(&[user(&"x".repeat(8000))], 0));
    }
}
