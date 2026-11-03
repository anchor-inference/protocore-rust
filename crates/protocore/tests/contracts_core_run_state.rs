// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The run state's snapshot with a tree budget held.
//!
//! The shared tree budget takes a lock of its own at the same level as the
//! run state's. Asking it for its numbers while the run state's lock is held
//! is a lock-order panic, so `RunScopedState::to_snapshot` reads only the
//! handles under the lock.

use std::sync::Arc;

use protocore::contracts::recovery::RecoveryBudget;
use protocore::contracts::run_state::{
    RunAllowances, RunScopedData, RunScopedState, RunWorkLedgerState, SubagentTreeBudgetState,
};
use protocore::exec::lock::{Level, LevelLock};
use serde_json::{Map, Value, json};

struct Budget {
    capacity: i64,
    in_use: LevelLock<i64>,
}

impl std::fmt::Debug for Budget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Budget")
    }
}

impl std::fmt::Debug for Ledger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Ledger")
    }
}

impl SubagentTreeBudgetState for Budget {
    fn capacity(&self) -> i64 {
        self.capacity
    }
    fn in_use(&self) -> i64 {
        self.in_use.with(|held| *held)
    }
}

struct Ledger(LevelLock<i64>);

impl RunWorkLedgerState for Ledger {
    fn to_snapshot(&self) -> Map<String, Value> {
        let mut out = Map::new();
        out.insert("tokens_charged".into(), Value::from(self.0.with(|n| *n)));
        out
    }
}

struct Allowances;

impl RunAllowances for Allowances {
    fn mint_run_work_ledger(&self) -> Arc<dyn RunWorkLedgerState> {
        Arc::new(Ledger(LevelLock::new(Level::Cell, 0)))
    }
    fn run_work_ledger_from_snapshot(
        &self,
        payload: &Map<String, Value>,
    ) -> Arc<dyn RunWorkLedgerState> {
        let charged = payload
            .get("tokens_charged")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        Arc::new(Ledger(LevelLock::new(Level::Cell, charged)))
    }
    fn subagent_tree_budget(&self, capacity: i64) -> Arc<dyn SubagentTreeBudgetState> {
        Arc::new(Budget {
            capacity,
            in_use: LevelLock::new(Level::Cell, 0),
        })
    }
}

fn state_with_allowances() -> RunScopedState {
    let state = RunScopedState::default();
    state.with(|data| {
        data.subagent_tree_budget = Some(Arc::new(Budget {
            capacity: 4,
            in_use: LevelLock::new(Level::Cell, 3),
        }));
        data.run_work_ledger = Some(Arc::new(Ledger(LevelLock::new(Level::Cell, 7))));
        data.recovery_budget = Some(RecoveryBudget::new(Some(2), None));
    });
    state
}

#[test]
fn a_snapshot_with_a_tree_budget_does_not_ask_it_under_the_state_lock() {
    let snapshot = state_with_allowances().to_snapshot();
    assert_eq!(
        snapshot.get("subagent_tree_budget"),
        Some(&json!({"capacity": 4, "in_use": 3}))
    );
    assert_eq!(
        snapshot.get("run_work_ledger"),
        Some(&json!({"tokens_charged": 7}))
    );
    assert_eq!(
        snapshot
            .get("recovery_budget")
            .and_then(|r| r.get("max_attempts")),
        Some(&json!(2))
    );
}

#[test]
fn an_empty_state_snapshots_as_nulls() {
    let snapshot = RunScopedState::default().to_snapshot();
    assert_eq!(snapshot.get("run_work_ledger"), Some(&Value::Null));
    assert_eq!(snapshot.get("subagent_tree_budget"), Some(&Value::Null));
    assert_eq!(snapshot.get("recovery_budget"), Some(&Value::Null));
}

#[test]
fn a_snapshot_round_trips_through_apply_without_the_lock_order_panic() {
    let snapshot = Value::Object(state_with_allowances().to_snapshot());
    let restored = RunScopedState::default();
    restored.apply_snapshot(&snapshot, &Allowances);
    let again = restored.to_snapshot();
    assert_eq!(
        again.get("subagent_tree_budget"),
        Some(&json!({"capacity": 4, "in_use": 0}))
    );
    assert_eq!(
        again.get("run_work_ledger"),
        Some(&json!({"tokens_charged": 7}))
    );
}

#[test]
fn a_live_tree_budget_is_kept_on_apply() {
    let state = state_with_allowances();
    let before = state.with(|data| data.subagent_tree_budget.clone());
    state.apply_snapshot(
        &json!({"subagent_tree_budget": {"capacity": 9}}),
        &Allowances,
    );
    let after = state.with(|data: &mut RunScopedData| data.subagent_tree_budget.clone());
    assert!(Arc::ptr_eq(&before.unwrap(), &after.unwrap()));
}

#[test]
fn a_payload_that_is_not_an_object_changes_nothing() {
    let state = state_with_allowances();
    state.apply_snapshot(&json!([1, 2]), &Allowances);
    assert_eq!(
        state.to_snapshot().get("subagent_tree_budget"),
        Some(&json!({"capacity": 4, "in_use": 3}))
    );
}
