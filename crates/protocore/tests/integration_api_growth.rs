// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The public API can grow without breaking a Rust host.
//!
//! Every public enum, and every public struct with a public field, of
//! `protocore` and `protocore-openai` is `#[non_exhaustive]` (a new variant
//! or field is then a minor change, see the crate's README), except the
//! types listed in [`EXHAUSTIVE`]: the ones the workspace's own code builds
//! field by field or matches without a wildcard (the binding, the tests,
//! the fuzz targets), where the attribute would not build. A new type is
//! held to the rule; a type that leaves the list must not come back to it
//! unnoticed, and a listed type that no longer exists must leave the list.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// The public types left exhaustive, as `<crate>/src/<file>::<name>`.
const EXHAUSTIVE: &[&str] = &[
    "protocore/src/contracts/agent_dispatch.rs::SubagentNotFoundError",
    "protocore/src/contracts/background.rs::AgentRef",
    "protocore/src/contracts/background.rs::WorkSpec",
    "protocore/src/contracts/background.rs::TaskRecord",
    "protocore/src/contracts/config.rs::Accepted",
    "protocore/src/contracts/evidence.rs::VerificationLifecycle",
    "protocore/src/contracts/hooks.rs::HookResult",
    "protocore/src/contracts/interrupt.rs::PendingInterrupt",
    "protocore/src/contracts/interrupt.rs::InterruptResolution",
    "protocore/src/contracts/llm.rs::ProviderFailure",
    "protocore/src/contracts/llm.rs::ClassifiedFields",
    "protocore/src/contracts/llm.rs::WindowSizes",
    "protocore/src/contracts/llm.rs::LLMRequest",
    "protocore/src/contracts/llm.rs::LLMResponseUsage",
    "protocore/src/contracts/llm.rs::LLMStreamEvent",
    "protocore/src/contracts/llm.rs::LLMResponse",
    "protocore/src/contracts/llm.rs::VisionSupport",
    "protocore/src/contracts/middleware.rs::LifecycleScope",
    "protocore/src/contracts/middleware.rs::LifecycleDecision",
    "protocore/src/contracts/middleware.rs::LifecycleFailure",
    "protocore/src/contracts/middleware.rs::LifecycleOutcome",
    "protocore/src/contracts/middleware.rs::LifecycleRegistration",
    "protocore/src/contracts/observability.rs::ManifestScope",
    "protocore/src/contracts/outcome.rs::RunCause",
    "protocore/src/contracts/prompts.rs::PromptTemplateError",
    "protocore/src/contracts/reasoning_effort.rs::EffortRequest",
    "protocore/src/contracts/recovery.rs::RecoveryBounds",
    "protocore/src/contracts/resilience.rs::ResilienceDecision",
    "protocore/src/contracts/run_state.rs::ConsecutiveErrorStreak",
    "protocore/src/contracts/run_state.rs::SignatureStreak",
    "protocore/src/contracts/run_state.rs::ToolStreak",
    "protocore/src/contracts/run_state.rs::HandOver",
    "protocore/src/contracts/run_state.rs::RunScopedData",
    "protocore/src/contracts/run_state.rs::AllowancesOnHost",
    "protocore/src/contracts/runtime_constants/fields.rs::LoopConstants",
    "protocore/src/contracts/search.rs::SearchError",
    "protocore/src/contracts/skills.rs::SkillIndexEntry",
    "protocore/src/contracts/snapshot.rs::UpcasterInputError",
    "protocore/src/contracts/todo.rs::TodoStorageError",
    "protocore/src/contracts/tool_outcome.rs::ToolInvocationRecord",
    "protocore/src/contracts/tool_registry.rs::ToolVisibilityPolicy",
    "protocore/src/contracts/tool_retrieval.rs::ToolDocument",
    "protocore/src/contracts/tool_retrieval.rs::RetrievalSettings",
    "protocore/src/contracts/tools.rs::MetaValue",
    "protocore/src/contracts/tools.rs::ToolContext",
    "protocore/src/contracts/turn_context.rs::TurnContextRequest",
    "protocore/src/contracts/turn_policy.rs::TurnFlags",
    "protocore/src/contracts/turn_policy.rs::TurnPolicyOutcome",
    "protocore/src/contracts/types/blocks.rs::ThinkingBlock",
    "protocore/src/contracts/types/blocks.rs::ImageRefBlock",
    "protocore/src/contracts/types/blocks.rs::ToolResultImage",
    "protocore/src/contracts/types/blocks.rs::ToolUseBlock",
    "protocore/src/contracts/types/blocks.rs::Message",
    "protocore/src/contracts/types/records.rs::ToolCall",
    "protocore/src/contracts/types/records.rs::ToolPrecondition",
    "protocore/src/contracts/types/records.rs::Event",
    "protocore/src/contracts/types/records.rs::BlobMetadata",
    "protocore/src/contracts/types/records.rs::ToolDefinition",
    "protocore/src/contracts/workspace.rs::WorkspaceLifecycle",
    "protocore/src/exec/cancel.rs::Settled",
    "protocore/src/exec/join.rs::GatherError",
    "protocore/src/exec/timeout.rs::Timed",
    "protocore/src/json_utils/decode.rs::LoadsError",
    "protocore/src/json_utils/encode.rs::DumpOptions",
    "protocore/src/json_utils/literal.rs::LiteralErrorKind",
    "protocore/src/json_utils/parse.rs::Cause",
    "protocore/src/json_utils/parse.rs::ParseError",
    "protocore/src/json_utils/value.rs::Value",
    "protocore/src/json_utils/value.rs::Key",
    "protocore/src/json_utils/view.rs::Slot",
    "protocore/src/json_utils/view.rs::Snapshot",
    "protocore/src/json_utils/view.rs::RobustError",
    "protocore/src/ports/hooks.rs::RegisterArgs",
    "protocore/src/ports/llm.rs::StreamItem",
    "protocore/src/ports/llm.rs::Summariser",
    "protocore/src/prompts/jinja_provider.rs::PromptTemplateError",
    "protocore/src/prompts/jinja_provider.rs::ProviderOptions",
    "protocore/src/providers/chain.rs::RungSpec",
    "protocore/src/providers/context_window.rs::FoundWindow",
    "protocore/src/providers/spend.rs::PriceError",
    "protocore/src/providers/spend.rs::ModelPricing",
    "protocore/src/providers/spend.rs::SpendEstimate",
    "protocore/src/providers/spend.rs::SpendSettlement",
    "protocore/src/providers/spend.rs::SpendRefused",
    "protocore/src/providers/text_tool_calls.rs::ParsedText",
    "protocore/src/providers/text_tool_calls.rs::DsmlError",
    "protocore/src/runtime/candidate_delivery.rs::CandidateDeliveryGate",
    "protocore/src/runtime/child_capabilities.rs::ParentCapabilities",
    "protocore/src/runtime/compact_checkpoint.rs::CompactCheckpoint",
    "protocore/src/runtime/context/budgets.rs::TokenBudgets",
    "protocore/src/runtime/context/compaction/floor.rs::FloorOptions",
    "protocore/src/runtime/context/compaction/fold.rs::FoldOptions",
    "protocore/src/runtime/context/compaction/summariser.rs::CompactionModel",
    "protocore/src/runtime/context/compaction/summariser.rs::CompactionStore",
    "protocore/src/runtime/context/compaction/summariser.rs::Exchange",
    "protocore/src/runtime/context/compaction/tier2.rs::Tier2Job",
    "protocore/src/runtime/context/compaction/tier2.rs::Tier2Options",
    "protocore/src/runtime/context/compaction/units.rs::SummarisationUnit",
    "protocore/src/runtime/context/compaction.rs::CompactionError",
    "protocore/src/runtime/context/compaction.rs::Tier1Result",
    "protocore/src/runtime/context/compaction.rs::Tier2Result",
    "protocore/src/runtime/context/compaction.rs::Tier3Result",
    "protocore/src/runtime/context/compaction.rs::FloorResult",
    "protocore/src/runtime/context/compaction.rs::CompactionAttempt",
    "protocore/src/runtime/context/compaction.rs::CompactionState",
    "protocore/src/runtime/context/compaction.rs::Tier1Options",
    "protocore/src/runtime/context/ledger.rs::IdentifierEntry",
    "protocore/src/runtime/context/manager.rs::ContextBundle",
    "protocore/src/runtime/context/manager.rs::PassTarget",
    "protocore/src/runtime/context/manager.rs::PassRequest",
    "protocore/src/runtime/context/manager.rs::PassError",
    "protocore/src/runtime/context/manager.rs::TierFailure",
    "protocore/src/runtime/context/session_compaction/run.rs::SessionCompactionError",
    "protocore/src/runtime/context/session_compaction/run.rs::RunParts",
    "protocore/src/runtime/context/session_compaction.rs::SummaryPrompts",
    "protocore/src/runtime/context/session_compaction.rs::SessionCompactionSettings",
    "protocore/src/runtime/context/session_compaction.rs::SummaryInput",
    "protocore/src/runtime/context/session_compaction.rs::CompactionHold",
    "protocore/src/runtime/context/session_compaction.rs::CompactionHoldPolicy",
    "protocore/src/runtime/context/session_memory.rs::SessionMemory",
    "protocore/src/runtime/correctness_bind.rs::CommitUsage",
    "protocore/src/runtime/correctness_bind.rs::LifecycleIdentity",
    "protocore/src/runtime/correctness_bind.rs::IntentView",
    "protocore/src/runtime/history_persist.rs::StartPlan",
    "protocore/src/runtime/intent.rs::IntentRecord",
    "protocore/src/runtime/lanes.rs::Lane",
    "protocore/src/runtime/live_control.rs::QueuedPrompt",
    "protocore/src/runtime/live_control.rs::QueueEntry",
    "protocore/src/runtime/live_control.rs::QueueSync",
    "protocore/src/runtime/live_control.rs::LiveQueues",
    "protocore/src/runtime/live_control.rs::MergedEntry",
    "protocore/src/runtime/longfile_convergence.rs::ForceHint",
    "protocore/src/runtime/longfile_convergence.rs::LongfileState",
    "protocore/src/runtime/loop_state.rs::InvalidStateTransition",
    "protocore/src/runtime/loop_strategies.rs::PlanUsage",
    "protocore/src/runtime/manifest_diff.rs::ManifestDiff",
    "protocore/src/runtime/query/dispatch/serial.rs::DispatchToolOptions",
    "protocore/src/runtime/query/mod.rs::EngineCorrectness",
    "protocore/src/runtime/query/mod.rs::RoundContext",
    "protocore/src/runtime/query/recovery.rs::ReasoningRecovery",
    "protocore/src/runtime/query/recovery.rs::RunCount",
    "protocore/src/runtime/query/request.rs::RequestArgs",
    "protocore/src/runtime/query/stream.rs::StreamAttemptResult",
    "protocore/src/runtime/query/stream.rs::AttemptEnd",
    "protocore/src/runtime/query/terminal.rs::SelfVerifyState",
    "protocore/src/runtime/query/terminal.rs::ProseGateLatches",
    "protocore/src/runtime/query_engine/mod.rs::TurnError",
    "protocore/src/runtime/query_engine/mod.rs::EngineSeams",
    "protocore/src/runtime/query_engine/rearm.rs::PerTurnState",
    "protocore/src/runtime/query_engine/resume.rs::ValidationRefusal",
    "protocore/src/runtime/query_engine/resume.rs::ResumeError",
    "protocore/src/runtime/query_engine/state.rs::EngineState",
    "protocore/src/runtime/query_engine/state.rs::IdleCompactionProbe",
    "protocore/src/runtime/query_engine/state.rs::HistoryEstimateMemo",
    "protocore/src/runtime/query_engine/state.rs::PromptAnchor",
    "protocore/src/runtime/resilience.rs::PolicyParams",
    "protocore/src/runtime/resilience.rs::DecideArgs",
    "protocore/src/runtime/resilience.rs::AfterDecision",
    "protocore/src/runtime/rules_activation.rs::RuleFile",
    "protocore/src/runtime/run_tool_preconditions.rs::RunPreconditionState",
    "protocore/src/runtime/skill_index.rs::NonFiniteBudget",
    "protocore/src/runtime/stale_result_trim.rs::BatchCharsError",
    "protocore/src/runtime/subagent_budget.rs::Attempt",
    "protocore/src/runtime/telemetry.rs::Span",
    "protocore/src/runtime/token_counting.rs::TokenRatios",
    "protocore/src/runtime/token_counting.rs::EstimateError",
    "protocore/src/runtime/tool_deferral.rs::ToolDeferral",
    "protocore/src/runtime/tool_deferral.rs::DeferralTool",
    "protocore/src/runtime/tool_deferral.rs::PlanArgs",
    "protocore/src/runtime/tool_deferral.rs::HeldCall",
    "protocore/src/runtime/tool_deferral.rs::DeferralState",
    "protocore/src/runtime/tool_dispatch/dispatcher.rs::RawDispatchConstants",
    "protocore/src/runtime/tool_dispatch/dispatcher.rs::DispatchArgs",
    "protocore/src/runtime/tool_dispatch/dispatcher.rs::ToolDispatcher",
    "protocore/src/runtime/tool_dispatch/host.rs::HostDispatched",
    "protocore/src/runtime/tool_permission.rs::ToolPermissionOutcome",
    "protocore/src/runtime/tool_permission.rs::PermissionStage",
    "protocore/src/runtime/tool_permission.rs::ToolPermissionDecision",
    "protocore/src/runtime/tool_permission.rs::HttpDnsAllowlistPolicy",
    "protocore/src/runtime/tool_permission.rs::HookFacts",
    "protocore/src/runtime/tool_registry.rs::Snapshot",
    "protocore/src/runtime/tool_registry.rs::Builders",
    "protocore/src/runtime/tool_retrieval.rs::CacheInfo",
    "protocore/src/runtime/tool_surface.rs::ToolSurface",
    "protocore/src/runtime/tool_surface.rs::SurfaceItem",
    "protocore/src/runtime/turn_policies/answer_floor.rs::AnswerFloorArgs",
    "protocore/src/runtime/turn_policies/empty_completion.rs::EmptyCompletionGuardArgs",
    "protocore/src/runtime/turn_policies/empty_model_turn.rs::EmptyModelTurnArgs",
    "protocore/src/runtime/turn_policies/mod.rs::UnknownTurnPolicyError",
    "protocore/src/runtime/turn_policies/mod.rs::PolicyStop",
    "protocore/src/runtime/turn_policies/mod.rs::RunCounter",
    "protocore/src/runtime/turn_policies/output_cap.rs::TruncationSalvage",
    "protocore/src/runtime/turn_policies/output_cap.rs::OutputCapArgs",
    "protocore/src/runtime/turn_policies/provider_failure.rs::ProviderFailureArgs",
    "protocore/src/runtime/turn_policies/run_ceilings.rs::RunCeilingsArgs",
    "protocore/src/runtime/turn_policies/terminal_nudge.rs::ForcedTerminalCall",
    "protocore/src/runtime/turn_policies/truncated_tool_call.rs::TruncatedToolCallArgs",
    "protocore/src/runtime/usage.rs::TokenUsage",
    "protocore/src/runtime/usage.rs::UsageDictError",
    "protocore/src/runtime/usage_ledger.rs::UsageRow",
    "protocore/src/runtime/usage_ledger.rs::UsageEntry",
    "protocore/src/runtime/wire_format.rs::WireFormatError",
    "protocore/src/safety/shell.rs::ShellPolicyVerdict",
    "protocore-openai/src/provider.rs::ProviderOptions",
    "protocore-openai/src/provider.rs::ProviderError",
    "protocore-openai/src/spec.rs::ImageLimits",
    "protocore-openai/src/stream.rs::AssemblerOptions",
    "protocore-openai/src/transport.rs::Posted",
    // Matched whole by the binding: a delta is kept or renamed, nothing else.
    "protocore/src/runtime/tool_call_ids.rs::Assigned",
];

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("readable source directory") {
        let path = entry.expect("directory entry").path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// Whether the item starting at `lines[at]` (a `pub struct`) has a public
/// field: a `pub` after its name, before the end of its body.
fn has_public_field(lines: &[&str], at: usize, name: &str) -> bool {
    let mut text = String::new();
    let mut depth = 0i32;
    let mut started = false;
    for line in &lines[at..] {
        let code = line.split("//").next().unwrap_or_default();
        text.push_str(code);
        text.push('\n');
        for ch in code.chars() {
            match ch {
                '{' | '(' => {
                    depth += 1;
                    started = true;
                }
                '}' | ')' => depth -= 1,
                _ => {}
            }
        }
        if (started && depth <= 0) || (!started && code.trim_end().ends_with(';')) {
            break;
        }
    }
    let rest = &text[text.find(name).expect("the name") + name.len()..];
    rest.match_indices("pub").any(|(at, _)| {
        let before = rest[..at].chars().next_back();
        let after = rest[at + 3..].chars().next();
        matches!(before, Some(c) if c.is_whitespace() || c == '(' || c == ',' || c == '{')
            && matches!(after, Some(c) if c.is_whitespace())
    })
}

/// `(key, non_exhaustive)` for every public enum and every public struct
/// with a public field outside `tests_support` and `#[cfg(test)]` code.
fn public_types() -> Vec<(String, bool)> {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates/");
    let mut found = Vec::new();
    for krate in ["protocore", "protocore-openai"] {
        let mut files = Vec::new();
        rust_files(&crates.join(krate).join("src"), &mut files);
        files.sort();
        for file in files {
            let shown = file
                .strip_prefix(crates)
                .expect("under crates/")
                .to_string_lossy()
                .replace('\\', "/");
            if shown.contains("/tests_support/") {
                continue;
            }
            let text = fs::read_to_string(&file).expect("readable source");
            let lines: Vec<&str> = text.lines().collect();
            for (at, line) in lines.iter().enumerate() {
                if line.starts_with("#[cfg(test)]") {
                    break;
                }
                let trimmed = line.trim_start();
                let (kind, rest) = if let Some(rest) = trimmed.strip_prefix("pub enum ") {
                    ("enum", rest)
                } else if let Some(rest) = trimmed.strip_prefix("pub struct ") {
                    ("struct", rest)
                } else {
                    continue;
                };
                let name: String = rest
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect();
                // A `macro_rules!` template (`pub enum $name`) is not a type.
                if name.is_empty() {
                    continue;
                }
                if kind == "struct" && !has_public_field(&lines, at, &name) {
                    continue;
                }
                let marked = lines[..at]
                    .iter()
                    .rev()
                    .take_while(|l| {
                        let l = l.trim_start();
                        l.starts_with("#[")
                            || l.starts_with("///")
                            || l.starts_with("//")
                            || l.ends_with(")]")
                    })
                    .any(|l| l.trim() == "#[non_exhaustive]");
                found.push((format!("{shown}::{name}"), marked));
            }
        }
    }
    found
}

#[test]
fn every_public_type_that_can_grow_is_non_exhaustive() {
    let listed: BTreeSet<&str> = EXHAUSTIVE.iter().copied().collect();
    let types = public_types();
    let unmarked: Vec<&str> = types
        .iter()
        .filter(|(key, marked)| !marked && !listed.contains(key.as_str()))
        .map(|(key, _)| key.as_str())
        .collect();
    assert!(
        unmarked.is_empty(),
        "public types without #[non_exhaustive] (mark them, or list them in EXHAUSTIVE with the \
         reason the workspace builds them literally): {unmarked:?}"
    );
    let marked_and_listed: Vec<&str> = types
        .iter()
        .filter(|(key, marked)| *marked && listed.contains(key.as_str()))
        .map(|(key, _)| key.as_str())
        .collect();
    assert!(
        marked_and_listed.is_empty(),
        "listed as exhaustive but marked: {marked_and_listed:?}"
    );
    let live: BTreeSet<&str> = types.iter().map(|(key, _)| key.as_str()).collect();
    let stale: Vec<&&str> = listed.iter().filter(|key| !live.contains(**key)).collect();
    assert!(
        stale.is_empty(),
        "listed types that no longer exist: {stale:?}"
    );
    let marked = types.iter().filter(|(_, marked)| *marked).count();
    assert!(marked > 300, "the scan found only {marked} marked types");
}
