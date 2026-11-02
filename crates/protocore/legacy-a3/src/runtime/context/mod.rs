// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Context assembly: token-budget derivation, the layered bundle, two-tier
//! compaction, and cross-run session memory.

pub mod budgets;
pub mod compaction;
pub mod manager;
pub mod session_memory;

pub use budgets::{TokenBudgets, derive_budgets};
pub use compaction::{
    CompactionAttempt, CompactionExhaustedError, CompactionState, Tier1Result, Tier2Result,
};
pub use manager::{ContextBundle, ContextManager};
pub use session_memory::{
    ArtifactLedger, END_OF_SUMMARY_MARKER, FoldResult, SUMMARY_SYSTEM, SessionMemory, build_seed,
    build_summary_user_message, estimate_messages_tokens, extract_artifacts, fold_run,
    render_ledger, running_summary_needed, summary_fold_threshold_tokens,
};
