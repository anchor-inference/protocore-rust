// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! How much work one root run and everything it spawns may do in total.
//!
//! A run tree is bounded in two dimensions and neither of them bounds the
//! total. Width bounds how many child runs execute at once; depth bounds how
//! far delegation may nest. Both are instantaneous. A leader may dispatch a
//! legal-width group, wait for it, dispatch another, and repeat: every wave
//! passes both checks, and the cumulative number of child runs — with the
//! token spend behind them — is bounded only by the clock. This is the missing
//! third dimension: what the whole tree may do over its lifetime.
//!
//! Two cumulative quantities, both per root run and both counted across every
//! descendant at every depth and every wave: how many child runs the tree may
//! START, and the input plus output tokens summed over every call the root and
//! its descendants make.
//!
//! This is a sibling of the concurrency budget and not an extension of it. The
//! two answer different questions and have incompatible shapes. A permit is
//! borrowed and given back — the whole deadlock-free scheme turns on a holder
//! releasing while it awaits its descendants — so its counter must go down. A
//! cumulative total must never go down: nothing is returned when a child
//! finishes, because the run happened and the tokens were spent. Folding a
//! monotonic counter into the permit object would put a decrementing and a
//! non-decrementing quantity behind one release path, where every future edit
//! to the permit lifecycle is a chance to hand back work that was already
//! done.
//!
//! They also differ in when they must exist. A concurrency budget can be
//! minted lazily at the first parallel fan-out, which is sound for a bound on
//! simultaneity. A cumulative one cannot: a leader that emits one delegation
//! call per turn never fans out, so a lazily minted ledger would never exist
//! for exactly the serial wave-after-wave pattern this bound is for. The
//! ledger is minted for the root run when its helper bag is composed and
//! inherited by reference from there down.
//!
//! Exhaustion refuses DELEGATION, never the run. An exhausted ledger stops new
//! child runs from starting; it does not terminate the run, does not abort
//! children already in flight, and does not stand between the leader and its
//! answer. The unbounded quantity is the tree — each child is a fresh engine
//! with a fresh per-run budget, so the per-run bounds do not compose over
//! delegation — whereas a leader left to work alone is already bounded. So
//! refusing delegation removes the unbounded term and cannot wedge the run,
//! and the leader still gets to finalise with what it has. A bounded run that
//! cannot answer is worse than the unbounded one it replaced.

/// A cap of zero means unlimited for both budgets: the ledger still counts,
/// so its totals stay available, but it never refuses.
pub const UNLIMITED: i64 = 0;

/// The helper-bag key the root run's ledger lives under.
pub const RUN_WORK_LEDGER_HELPER_KEY: &str = "run_work_ledger";

/// Which budget bound a call. Short, stable, and echoed to the model in the
/// refusal text as well as carried in the structured error, so it doubles as
/// the handle to grep production logs by.
pub const SUBAGENT_RUN_BUDGET_EXHAUSTED: &str = "subagent_run_budget_exhausted";
pub const RUN_TREE_TOKEN_BUDGET_EXHAUSTED: &str = "run_tree_token_budget_exhausted";

/// The answer to "may this call start `requested` child runs?".
///
/// A partial grant is a real answer, not a failure: a batch of five with two
/// left in the budget runs two and reports three refused, which tells the
/// leader both that some work was done and that the door is now shut.
///
/// The reason is empty exactly when everything asked for was granted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChildRunGrant {
    pub requested: i64,
    pub granted: i64,
    pub reason: String,
}

impl ChildRunGrant {
    /// How many of the requested runs the ledger would not pay for.
    pub fn refused(&self) -> i64 {
        self.requested - self.granted
    }

    pub fn fully_granted(&self) -> bool {
        self.granted == self.requested
    }
}

/// The monotonic record of the total work done under one root run.
///
/// Shared by reference across the whole tree: one per root run, reached by
/// every descendant through the inherited helper bag. Counters only ever
/// increase — a completed child run is not refunded, and neither are its
/// tokens. Both caps are captured at construction, so a tree already in flight
/// does not resize to a mid-flight edit.
///
/// Every mutator is synchronous and suspends nowhere, which is what makes it
/// race-free without a lock: the whole tree runs on one event loop, so a
/// check-then-increment with no suspension point in between cannot interleave
/// with another child's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunWorkLedger {
    max_child_runs: i64,
    max_tokens: i64,
    child_runs_started: i64,
    tokens_charged: i64,
}

impl RunWorkLedger {
    /// A ledger with both caps captured.
    ///
    /// A negative cap is meaningless and the sentinel for "no bound" is zero,
    /// so any non-positive value reads as unlimited rather than as a budget
    /// that refuses everything.
    pub fn new(max_child_runs: i64, max_tokens: i64) -> Self {
        Self {
            max_child_runs: std::cmp::max(UNLIMITED, max_child_runs),
            max_tokens: std::cmp::max(UNLIMITED, max_tokens),
            child_runs_started: 0,
            tokens_charged: 0,
        }
    }

    pub fn max_child_runs(&self) -> i64 {
        self.max_child_runs
    }

    pub fn max_tokens(&self) -> i64 {
        self.max_tokens
    }

    pub fn child_runs_started(&self) -> i64 {
        self.child_runs_started
    }

    pub fn tokens_charged(&self) -> i64 {
        self.tokens_charged
    }

    /// True when neither budget can ever refuse a delegation.
    pub fn unlimited(&self) -> bool {
        self.max_child_runs == UNLIMITED && self.max_tokens == UNLIMITED
    }

    /// Add one call's input and output to the tree total.
    ///
    /// Called from every engine in the tree against the SAME ledger, which is
    /// what makes the total a tree total rather than a per-run one. A negative
    /// reading is ignored rather than subtracted: a provider reporting
    /// nonsense must not be able to buy the tree more budget.
    pub fn charge_tokens(&mut self, input_tokens: i64, output_tokens: i64) {
        // Saturating: the readings come from a provider, and a total past
        // i64::MAX is past every cap the ledger can hold.
        self.tokens_charged = self
            .tokens_charged
            .saturating_add(std::cmp::max(0, input_tokens))
            .saturating_add(std::cmp::max(0, output_tokens));
    }

    /// Reserve up to `requested` child-run slots, charging what is granted.
    ///
    /// Grants a prefix when only some fit. The token budget is all-or-nothing
    /// by contrast — it is a statement about the tree's total spend, and once
    /// it is gone no further delegation is worth starting, so it grants zero
    /// rather than a fraction.
    ///
    /// A reserved slot is charged immediately and never released: the ledger
    /// counts runs STARTED, and a child that fails still consumed the work.
    pub fn reserve_child_runs(&mut self, requested: i64) -> ChildRunGrant {
        let wanted = std::cmp::max(0, requested);
        if wanted == 0 {
            return ChildRunGrant {
                requested: 0,
                granted: 0,
                reason: String::new(),
            };
        }
        if self.max_tokens != UNLIMITED && self.tokens_charged >= self.max_tokens {
            return ChildRunGrant {
                requested: wanted,
                granted: 0,
                reason: RUN_TREE_TOKEN_BUDGET_EXHAUSTED.to_string(),
            };
        }
        if self.max_child_runs == UNLIMITED {
            self.child_runs_started = self.child_runs_started.saturating_add(wanted);
            return ChildRunGrant {
                requested: wanted,
                granted: wanted,
                reason: String::new(),
            };
        }
        let remaining = self.max_child_runs - self.child_runs_started;
        let granted = std::cmp::max(0, std::cmp::min(wanted, remaining));
        self.child_runs_started += granted;
        ChildRunGrant {
            requested: wanted,
            granted,
            reason: if granted == wanted {
                String::new()
            } else {
                SUBAGENT_RUN_BUDGET_EXHAUSTED.to_string()
            },
        }
    }

    /// Which budget, if any, is already spent — without reserving anything.
    ///
    /// Empty when at least one more child run could be started. The
    /// pre-dispatch gate reads this to refuse a delegation call before it
    /// reaches the tool, so an exhausted tree spends nothing to learn it is
    /// exhausted.
    pub fn delegation_refusal_reason(&self) -> String {
        if self.max_tokens != UNLIMITED && self.tokens_charged >= self.max_tokens {
            return RUN_TREE_TOKEN_BUDGET_EXHAUSTED.to_string();
        }
        if self.max_child_runs != UNLIMITED && self.child_runs_started >= self.max_child_runs {
            return SUBAGENT_RUN_BUDGET_EXHAUSTED.to_string();
        }
        String::new()
    }

    /// One line of spent-against-cap, for a log and for a model-facing refusal.
    ///
    /// Names both budgets whichever one tripped, because the leader's next
    /// decision depends on how much room is left in the other.
    pub fn spent_summary(&self) -> String {
        let runs_cap = if self.max_child_runs == UNLIMITED {
            "unlimited".to_string()
        } else {
            self.max_child_runs.to_string()
        };
        let tokens_cap = if self.max_tokens == UNLIMITED {
            "unlimited".to_string()
        } else {
            self.max_tokens.to_string()
        };
        format!(
            "subagent runs {}/{runs_cap}, tokens {}/{tokens_cap}",
            self.child_runs_started, self.tokens_charged
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_non_positive_cap_reads_as_no_bound() {
        let ledger = RunWorkLedger::new(-5, 0);
        assert!(ledger.unlimited());
        assert_eq!(ledger.max_child_runs(), 0);
    }

    #[test]
    fn an_unlimited_ledger_still_counts() {
        let mut ledger = RunWorkLedger::new(0, 0);
        ledger.charge_tokens(10, 5);
        let grant = ledger.reserve_child_runs(3);
        assert!(grant.fully_granted());
        assert_eq!(ledger.tokens_charged(), 15);
        assert_eq!(ledger.child_runs_started(), 3);
        assert_eq!(ledger.delegation_refusal_reason(), "");
    }

    #[test]
    fn counts_at_the_edge_of_the_range_saturate() {
        let mut ledger = RunWorkLedger::new(0, 0);
        ledger.charge_tokens(i64::MAX, i64::MAX);
        assert_eq!(ledger.tokens_charged(), i64::MAX);
        ledger.reserve_child_runs(i64::MAX);
        ledger.reserve_child_runs(i64::MAX);
        assert_eq!(ledger.child_runs_started(), i64::MAX);
    }

    #[test]
    fn a_nonsense_reading_cannot_buy_budget() {
        let mut ledger = RunWorkLedger::new(0, 100);
        ledger.charge_tokens(-1000, -1000);
        assert_eq!(ledger.tokens_charged(), 0);
    }

    #[test]
    fn the_run_budget_grants_a_prefix_and_names_itself() {
        let mut ledger = RunWorkLedger::new(2, 0);
        let grant = ledger.reserve_child_runs(5);
        assert_eq!(grant.granted, 2);
        assert_eq!(grant.refused(), 3);
        assert_eq!(grant.reason, SUBAGENT_RUN_BUDGET_EXHAUSTED);
        assert!(!grant.fully_granted());
    }

    #[test]
    fn the_token_budget_is_all_or_nothing() {
        let mut ledger = RunWorkLedger::new(0, 10);
        ledger.charge_tokens(10, 0);
        let grant = ledger.reserve_child_runs(5);
        assert_eq!(grant.granted, 0);
        assert_eq!(grant.reason, RUN_TREE_TOKEN_BUDGET_EXHAUSTED);
    }

    #[test]
    fn asking_for_nothing_is_granted_with_no_reason() {
        let mut ledger = RunWorkLedger::new(1, 1);
        let grant = ledger.reserve_child_runs(0);
        assert!(grant.fully_granted());
        assert_eq!(grant.reason, "");
        assert_eq!(ledger.child_runs_started(), 0);
    }

    #[test]
    fn the_token_budget_is_checked_before_the_run_budget() {
        let mut ledger = RunWorkLedger::new(1, 1);
        ledger.charge_tokens(1, 0);
        assert_eq!(
            ledger.delegation_refusal_reason(),
            RUN_TREE_TOKEN_BUDGET_EXHAUSTED
        );
    }

    #[test]
    fn a_spent_run_budget_refuses_without_reserving() {
        let mut ledger = RunWorkLedger::new(1, 0);
        ledger.reserve_child_runs(1);
        assert_eq!(
            ledger.delegation_refusal_reason(),
            SUBAGENT_RUN_BUDGET_EXHAUSTED
        );
        assert_eq!(ledger.child_runs_started(), 1);
    }

    #[test]
    fn the_summary_names_both_budgets() {
        let mut ledger = RunWorkLedger::new(4, 0);
        ledger.reserve_child_runs(1);
        ledger.charge_tokens(7, 3);
        assert_eq!(
            ledger.spent_summary(),
            "subagent runs 1/4, tokens 10/unlimited"
        );
    }

    #[test]
    fn a_counter_never_goes_back_down() {
        let mut ledger = RunWorkLedger::new(3, 100);
        ledger.reserve_child_runs(2);
        ledger.charge_tokens(5, 5);
        ledger.reserve_child_runs(1);
        assert_eq!(ledger.child_runs_started(), 3);
        assert_eq!(ledger.tokens_charged(), 10);
    }
}
