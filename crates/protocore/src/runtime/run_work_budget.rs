// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Cumulative total-work budget for one root run and everything it spawns.
//!
//! Translation of protocore/runtime/run_work_budget.py @ 0e80b0c.
//!
//! Width and depth caps are instantaneous; a leader can dispatch legal waves
//! forever. [`RunWorkLedger`] is the third dimension: how many child runs the
//! whole tree may start and how many tokens it may spend over its lifetime.
//! Counters only grow (a finished child is not refunded), the caps are
//! captured when the ledger is minted, and exhaustion refuses delegation,
//! never the run. One ledger per root run, shared by reference down the tree.

use std::collections::BTreeSet;

use std::sync::Arc;

use serde_json::{Map, Value, json};

use crate::contracts::run_state::{RunAllowances, RunWorkLedgerState, SubagentTreeBudgetState};
use crate::exec::lock::{Level, LevelLock};
use crate::runtime::subagent_budget::SubagentTreeBudget;

/// A cap of zero means unlimited for both budgets: the ledger still counts
/// but never refuses.
pub const UNLIMITED: i64 = 0;

/// The tree may start no more child runs.
pub const SUBAGENT_RUN_BUDGET_EXHAUSTED: &str = "subagent_run_budget_exhausted";
/// The tree can still start child runs, just fewer than this call asked for.
pub const SUBAGENT_RUN_BUDGET_SHORT: &str = "subagent_run_budget_short";
/// The tree spent its token budget.
pub const RUN_TREE_TOKEN_BUDGET_EXHAUSTED: &str = "run_tree_token_budget_exhausted";

/// The answer to "may this call start `requested` child runs?". All or
/// nothing: `granted` is `requested` or zero, and `reason` is empty exactly
/// when it is `requested`. `remaining` is how many more the tree may start
/// (`-1` for unlimited).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct ChildRunGrant {
    /// How many child runs were asked for.
    pub requested: i64,
    /// How many were granted (all or none).
    pub granted: i64,
    /// Why they were refused; empty when granted.
    pub reason: String,
    /// How many child runs remain in the budget.
    pub remaining: i64,
}

impl ChildRunGrant {
    /// How many of the requested runs the ledger would not pay for.
    pub fn refused(&self) -> i64 {
        self.requested - self.granted
    }

    /// Whether every child run asked for was granted.
    pub fn fully_granted(&self) -> bool {
        self.granted == self.requested
    }
}

/// Monotonic record of the total work done under one root run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunWorkLedger {
    max_child_runs: i64,
    max_tokens: i64,
    child_runs_started: i64,
    tokens_charged: i64,
    /// Ids of the calls already charged, so a call dispatched again after a
    /// pause is not charged twice.
    charged_call_ids: BTreeSet<String>,
}

impl RunWorkLedger {
    /// A ledger with both caps captured; a non-positive cap reads as
    /// unlimited.
    pub fn new(max_child_runs: i64, max_tokens: i64) -> Self {
        Self {
            max_child_runs: max_child_runs.max(UNLIMITED),
            max_tokens: max_tokens.max(UNLIMITED),
            child_runs_started: 0,
            tokens_charged: 0,
            charged_call_ids: BTreeSet::new(),
        }
    }

    /// The most child runs the tree may start.
    pub fn max_child_runs(&self) -> i64 {
        self.max_child_runs
    }

    /// The most tokens the tree may charge.
    pub fn max_tokens(&self) -> i64 {
        self.max_tokens
    }

    /// How many child runs it started.
    pub fn child_runs_started(&self) -> i64 {
        self.child_runs_started
    }

    /// How many tokens it charged.
    pub fn tokens_charged(&self) -> i64 {
        self.tokens_charged
    }

    /// How many more child runs the tree may start, or `-1` for unlimited.
    pub fn remaining_child_runs(&self) -> i64 {
        if self.max_child_runs == UNLIMITED {
            return -1;
        }
        self.max_child_runs
            .saturating_sub(self.child_runs_started)
            .max(0)
    }

    /// Whether `call_id` has already been charged against this ledger.
    pub fn has_charged(&self, call_id: &str) -> bool {
        self.charged_call_ids.contains(call_id)
    }

    /// True when neither budget can ever refuse a delegation.
    pub fn unlimited(&self) -> bool {
        self.max_child_runs == UNLIMITED && self.max_tokens == UNLIMITED
    }

    /// Add one LLM call's input and output to the tree total; negative
    /// values count as zero.
    pub fn charge_tokens(&mut self, input_tokens: i64, output_tokens: i64) {
        self.tokens_charged = self
            .tokens_charged
            .saturating_add(input_tokens.max(0))
            .saturating_add(output_tokens.max(0));
    }

    /// Reserve `requested` child-run slots, all of them or none. A call id
    /// already charged is granted again for free.
    pub fn reserve_child_runs(&mut self, requested: i64, call_id: Option<&str>) -> ChildRunGrant {
        let wanted = requested.max(0);
        let grant = |ledger: &Self, granted: i64, reason: &str| ChildRunGrant {
            requested: wanted,
            granted,
            reason: reason.to_string(),
            remaining: ledger.remaining_child_runs(),
        };
        if wanted == 0 {
            return ChildRunGrant {
                requested: 0,
                granted: 0,
                reason: String::new(),
                remaining: self.remaining_child_runs(),
            };
        }
        if let Some(id) = call_id
            && self.charged_call_ids.contains(id)
        {
            return grant(self, wanted, "");
        }
        let reason = self.delegation_refusal_reason(wanted);
        if !reason.is_empty() {
            return grant(self, 0, reason);
        }
        self.child_runs_started = self.child_runs_started.saturating_add(wanted);
        if let Some(id) = call_id {
            self.charged_call_ids.insert(id.to_string());
        }
        grant(self, wanted, "")
    }

    /// Which budget, if any, refuses `requested` child runs (reserving
    /// nothing); empty when the tree can pay for all of them. A request
    /// below one is asked as one.
    pub fn delegation_refusal_reason(&self, requested: i64) -> &'static str {
        let wanted = requested.max(1);
        if self.max_tokens != UNLIMITED && self.tokens_charged >= self.max_tokens {
            return RUN_TREE_TOKEN_BUDGET_EXHAUSTED;
        }
        if self.max_child_runs == UNLIMITED {
            return "";
        }
        let remaining = self.max_child_runs.saturating_sub(self.child_runs_started);
        if remaining <= 0 {
            return SUBAGENT_RUN_BUDGET_EXHAUSTED;
        }
        if wanted > remaining {
            return SUBAGENT_RUN_BUDGET_SHORT;
        }
        ""
    }

    /// The charged call ids, sorted.
    pub fn charged_call_ids(&self) -> impl Iterator<Item = &str> {
        self.charged_call_ids.iter().map(String::as_str)
    }

    /// The ledger for the run's durable state: caps, totals and the charged
    /// ids (sorted), in the reference's key order.
    pub fn to_snapshot(&self) -> Value {
        json!({
            "max_child_runs": self.max_child_runs,
            "max_tokens": self.max_tokens,
            "child_runs_started": self.child_runs_started,
            "tokens_charged": self.tokens_charged,
            "charged_call_ids": self.charged_call_ids.iter().collect::<Vec<_>>(),
        })
    }

    /// A ledger from its parts as a snapshot gives them, already coerced to
    /// counts.
    pub fn restore(
        max_child_runs: i64,
        max_tokens: i64,
        child_runs_started: i64,
        tokens_charged: i64,
        charged_call_ids: Option<impl IntoIterator<Item = String>>,
    ) -> Self {
        let mut ledger = Self::new(max_child_runs, max_tokens);
        ledger.child_runs_started = child_runs_started;
        ledger.tokens_charged = tokens_charged;
        if let Some(ids) = charged_call_ids {
            ledger.charged_call_ids = ids.into_iter().collect();
        }
        ledger
    }

    /// Rebuild a ledger from [`Self::to_snapshot`]. Counters come back as
    /// non-negative integers (anything else as zero); the ids only from a
    /// list, strings only.
    pub fn from_snapshot(data: &Map<String, Value>) -> Self {
        let ids = match data.get("charged_call_ids") {
            Some(Value::Array(items)) => Some(
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_string))
                    .collect::<Vec<_>>(),
            ),
            _ => None,
        };
        Self::restore(
            as_count(data.get("max_child_runs")),
            as_count(data.get("max_tokens")),
            as_count(data.get("child_runs_started")),
            as_count(data.get("tokens_charged")),
            ids,
        )
    }

    /// One-line `spent/cap` rendering of both budgets.
    pub fn spent_summary(&self) -> String {
        let cap = |value: i64| {
            if value == UNLIMITED {
                "unlimited".to_string()
            } else {
                value.to_string()
            }
        };
        format!(
            "subagent runs {}/{}, tokens {}/{}",
            self.child_runs_started,
            cap(self.max_child_runs),
            self.tokens_charged,
            cap(self.max_tokens)
        )
    }
}

/// A persisted counter as a non-negative integer, or zero: a boolean or a
/// non-integer is not a count.
pub fn as_count(value: Option<&Value>) -> i64 {
    match value {
        Some(Value::Number(number)) => match number.as_i64() {
            Some(n) => n.max(0),
            // An integer past i64 is a count all the same.
            None if number.is_u64() => i64::MAX,
            None => 0,
        },
        _ => 0,
    }
}

/// A ledger from a constants snapshot's two caps; `None` (the snapshot does
/// not have the field) reads as unlimited.
pub fn mint_run_work_ledger(
    max_subagent_runs_per_tree: Option<i64>,
    max_total_tokens_per_tree: Option<i64>,
) -> RunWorkLedger {
    RunWorkLedger::new(
        max_subagent_runs_per_tree.unwrap_or(UNLIMITED),
        max_total_tokens_per_tree.unwrap_or(UNLIMITED),
    )
}

/// A [`RunWorkLedger`] shared by reference down a run tree, behind a lock of
/// its own (level `Cell`): every engine of the tree charges the same one.
///
/// The run state holds it as a [`RunWorkLedgerState`]. Its lock is at the
/// run state's own level, so the run state's lock is never held while this
/// one is taken (`RunScopedState::to_snapshot` reads the handle under its
/// lock and the figures after).
pub struct SharedRunWorkLedger {
    inner: LevelLock<RunWorkLedger>,
}

impl SharedRunWorkLedger {
    /// A shared ledger of `ledger`.
    pub fn new(ledger: RunWorkLedger) -> Self {
        Self {
            inner: LevelLock::new(Level::Cell, ledger),
        }
    }

    /// A shared handle on a fresh ledger with both caps captured.
    pub fn shared(max_child_runs: i64, max_tokens: i64) -> Arc<Self> {
        Arc::new(Self::new(RunWorkLedger::new(max_child_runs, max_tokens)))
    }

    /// Read or change the ledger, synchronously, under its lock.
    pub fn with<R>(&self, f: impl FnOnce(&mut RunWorkLedger) -> R) -> R {
        self.inner.with(f)
    }

    /// How many tokens the tree charged.
    pub fn tokens_charged(&self) -> i64 {
        self.with(|ledger| ledger.tokens_charged())
    }

    /// How many child runs it started.
    pub fn child_runs_started(&self) -> i64 {
        self.with(|ledger| ledger.child_runs_started())
    }

    /// `reserve_child_runs`, under the ledger's lock.
    pub fn reserve_child_runs(&self, requested: i64, call_id: Option<&str>) -> ChildRunGrant {
        self.with(|ledger| ledger.reserve_child_runs(requested, call_id))
    }
}

impl std::fmt::Debug for SharedRunWorkLedger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedRunWorkLedger")
            .finish_non_exhaustive()
    }
}

impl RunWorkLedgerState for SharedRunWorkLedger {
    fn to_snapshot(&self) -> Map<String, Value> {
        match self.with(|ledger| ledger.to_snapshot()) {
            Value::Object(map) => map,
            _ => Map::new(),
        }
    }

    fn as_any_arc(self: Arc<Self>) -> Option<Arc<dyn std::any::Any + Send + Sync>> {
        Some(self)
    }

    fn charge_tokens(&self, input_tokens: i64, output_tokens: i64) {
        self.with(|ledger| ledger.charge_tokens(input_tokens, output_tokens));
    }
}

/// What mints and restores the tree-wide allowances of one run, from the two
/// caps its constants state (`mint_run_work_ledger(rc)`); a cap the constants
/// do not have reads as unlimited.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RcAllowances {
    max_subagent_runs_per_tree: Option<i64>,
    max_total_tokens_per_tree: Option<i64>,
}

impl RcAllowances {
    /// The allowances of a run whose constants state these two caps.
    pub fn new(
        max_subagent_runs_per_tree: Option<i64>,
        max_total_tokens_per_tree: Option<i64>,
    ) -> Self {
        Self {
            max_subagent_runs_per_tree,
            max_total_tokens_per_tree,
        }
    }
}

impl RunAllowances for RcAllowances {
    fn mint_run_work_ledger(&self) -> Arc<dyn RunWorkLedgerState> {
        Arc::new(SharedRunWorkLedger::new(mint_run_work_ledger(
            self.max_subagent_runs_per_tree,
            self.max_total_tokens_per_tree,
        )))
    }

    fn run_work_ledger_from_snapshot(
        &self,
        payload: &Map<String, Value>,
    ) -> Arc<dyn RunWorkLedgerState> {
        Arc::new(SharedRunWorkLedger::new(RunWorkLedger::from_snapshot(
            payload,
        )))
    }

    fn subagent_tree_budget(&self, capacity: i64) -> Arc<dyn SubagentTreeBudgetState> {
        SubagentTreeBudget::shared(capacity, 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grants_are_all_or_nothing() {
        let mut ledger = RunWorkLedger::new(3, 0);
        let grant = ledger.reserve_child_runs(2, None);
        assert_eq!(
            (grant.granted, grant.remaining, grant.reason.as_str()),
            (2, 1, "")
        );
        let short = ledger.reserve_child_runs(2, None);
        assert_eq!(short.granted, 0);
        assert_eq!(short.reason, SUBAGENT_RUN_BUDGET_SHORT);
        assert_eq!(short.refused(), 2);
        assert!(!short.fully_granted());
        assert_eq!(ledger.reserve_child_runs(1, None).granted, 1);
        let out = ledger.reserve_child_runs(1, None);
        assert_eq!(out.reason, SUBAGENT_RUN_BUDGET_EXHAUSTED);
        assert_eq!(out.remaining, 0);
        let none = ledger.reserve_child_runs(-4, None);
        assert_eq!((none.requested, none.granted, none.remaining), (0, 0, 0));
    }

    #[test]
    fn a_call_is_charged_once() {
        let mut ledger = RunWorkLedger::new(1, 0);
        assert!(ledger.reserve_child_runs(1, Some("c1")).fully_granted());
        assert!(ledger.has_charged("c1"));
        let again = ledger.reserve_child_runs(1, Some("c1"));
        assert!(again.fully_granted());
        assert_eq!(again.remaining, 0);
        assert_eq!(ledger.child_runs_started(), 1);
        assert_eq!(
            ledger.reserve_child_runs(1, Some("c2")).reason,
            SUBAGENT_RUN_BUDGET_EXHAUSTED
        );
    }

    #[test]
    fn tokens_refuse_delegation_once_spent() {
        let mut ledger = RunWorkLedger::new(0, 100);
        ledger.charge_tokens(60, -5);
        assert_eq!(ledger.tokens_charged(), 60);
        assert_eq!(ledger.delegation_refusal_reason(1), "");
        ledger.charge_tokens(20, 20);
        assert_eq!(
            ledger.delegation_refusal_reason(0),
            RUN_TREE_TOKEN_BUDGET_EXHAUSTED
        );
        assert_eq!(ledger.remaining_child_runs(), -1);
        assert_eq!(
            ledger.spent_summary(),
            "subagent runs 0/unlimited, tokens 100/100"
        );
    }

    #[test]
    fn the_snapshot_round_trips_and_coerces() {
        let mut ledger = RunWorkLedger::new(5, -3);
        ledger.reserve_child_runs(2, Some("b"));
        ledger.reserve_child_runs(1, Some("a"));
        ledger.charge_tokens(7, 3);
        let snapshot = ledger.to_snapshot();
        assert_eq!(
            crate::json_utils::marker::to_string(&snapshot).unwrap(),
            r#"{"max_child_runs":5,"max_tokens":0,"child_runs_started":3,"tokens_charged":10,"charged_call_ids":["a","b"]}"#
        );
        let back = RunWorkLedger::from_snapshot(snapshot.as_object().unwrap());
        assert_eq!(back, ledger);
        let odd = json!({"max_child_runs": true, "child_runs_started": -4, "tokens_charged": 2.5,
                         "charged_call_ids": ["x", 3]});
        let odd = RunWorkLedger::from_snapshot(odd.as_object().unwrap());
        assert_eq!(odd.max_child_runs(), 0);
        assert_eq!(odd.child_runs_started(), 0);
        assert_eq!(odd.tokens_charged(), 0);
        assert_eq!(odd.charged_call_ids().collect::<Vec<_>>(), ["x"]);
        assert!(mint_run_work_ledger(None, Some(9)).max_tokens() == 9);
    }

    #[test]
    fn the_remaining_runs_of_a_cap_at_the_end_of_i64_do_not_overflow() {
        // A cap of `i64::MAX` with a restored count below zero: the pin's
        // difference is past `i64` and the tree may still start runs.
        let ledger = RunWorkLedger::restore(i64::MAX, 0, -5, 0, None::<Vec<String>>);
        assert_eq!(ledger.remaining_child_runs(), i64::MAX);
        assert_eq!(ledger.delegation_refusal_reason(1), "");
    }
}
