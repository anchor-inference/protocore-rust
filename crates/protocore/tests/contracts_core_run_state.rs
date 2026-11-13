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
    NativeRecoveryBudget, RunAllowances, RunScopedData, RunScopedState, RunWorkLedgerState,
    SubagentTreeBudgetState,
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
        data.recovery_budget = Some(NativeRecoveryBudget::new(Some(RecoveryBudget::new(
            Some(2),
            None,
        ))));
    });
    state
}

#[test]
fn a_snapshot_with_a_tree_budget_does_not_ask_it_under_the_state_lock() {
    let snapshot = state_with_allowances().to_snapshot().unwrap();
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
    let snapshot = RunScopedState::default().to_snapshot().unwrap();
    assert_eq!(snapshot.get("run_work_ledger"), Some(&Value::Null));
    assert_eq!(snapshot.get("subagent_tree_budget"), Some(&Value::Null));
    assert_eq!(snapshot.get("recovery_budget"), Some(&Value::Null));
}

#[test]
fn a_snapshot_round_trips_through_apply_without_the_lock_order_panic() {
    let snapshot = Value::Object(state_with_allowances().to_snapshot().unwrap());
    let restored = RunScopedState::default();
    restored.apply_snapshot(&snapshot, &Allowances).unwrap();
    let again = restored.to_snapshot().unwrap();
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
    state
        .apply_snapshot(
            &json!({"subagent_tree_budget": {"capacity": 9}}),
            &Allowances,
        )
        .unwrap();
    let after = state.with(|data: &mut RunScopedData| data.subagent_tree_budget.clone());
    assert!(Arc::ptr_eq(&before.unwrap(), &after.unwrap()));
}

#[test]
fn a_payload_that_is_not_an_object_changes_nothing() {
    let state = state_with_allowances();
    state.apply_snapshot(&json!([1, 2]), &Allowances).unwrap();
    assert_eq!(
        state.to_snapshot().unwrap().get("subagent_tree_budget"),
        Some(&json!({"capacity": 4, "in_use": 3}))
    );
}

mod charging {
    use std::sync::Arc;

    use protocore::contracts::run_state::{RunScopedState, RunWorkLedgerState};
    use protocore::runtime::run_work_budget::{RcAllowances, SharedRunWorkLedger};
    use serde_json::json;

    fn minted(
        max_runs: Option<i64>,
        max_tokens: Option<i64>,
    ) -> (RunScopedState, Arc<dyn RunWorkLedgerState>) {
        let state = RunScopedState::default();
        let allowances = RcAllowances::new(max_runs, max_tokens);
        let ledger = state.with(|data| data.ensure_run_work_ledger(&allowances));
        (state, ledger)
    }

    #[test]
    fn a_minted_ledger_carries_the_caps_of_the_constants() {
        let (state, _ledger) = minted(Some(5), Some(900));
        let snapshot = state.to_snapshot().unwrap();
        let ledger = snapshot.get("run_work_ledger").unwrap();
        assert_eq!(ledger["max_child_runs"], json!(5));
        assert_eq!(ledger["max_tokens"], json!(900));
        assert_eq!(ledger["tokens_charged"], json!(0));
    }

    #[test]
    fn a_missing_cap_reads_as_unlimited() {
        let (state, _ledger) = minted(None, None);
        let snapshot = state.to_snapshot().unwrap();
        let ledger = snapshot.get("run_work_ledger").unwrap();
        assert_eq!(ledger["max_child_runs"], json!(0));
        assert_eq!(ledger["max_tokens"], json!(0));
    }

    #[test]
    fn charging_adds_input_and_output_and_ignores_a_negative_figure() {
        let (state, ledger) = minted(None, Some(100));
        ledger.charge_tokens(10, 5);
        ledger.charge_tokens(-7, 3);
        ledger.charge_tokens(2, -9);
        let snapshot = state.to_snapshot().unwrap();
        assert_eq!(snapshot["run_work_ledger"]["tokens_charged"], json!(20));
    }

    #[test]
    fn a_second_ensure_returns_the_ledger_the_first_minted() {
        let (state, ledger) = minted(None, None);
        ledger.charge_tokens(4, 4);
        let again =
            state.with(|data| data.ensure_run_work_ledger(&RcAllowances::new(Some(9), Some(9))));
        again.charge_tokens(1, 1);
        assert_eq!(
            state.to_snapshot().unwrap()["run_work_ledger"]["tokens_charged"],
            json!(10)
        );
        assert_eq!(
            state.to_snapshot().unwrap()["run_work_ledger"]["max_tokens"],
            json!(0)
        );
    }

    #[test]
    fn engines_of_one_tree_charge_the_same_ledger_from_many_threads() {
        let (state, ledger) = minted(None, None);
        let workers: Vec<_> = (0..8)
            .map(|_| {
                let ledger = Arc::clone(&ledger);
                std::thread::spawn(move || {
                    for _ in 0..250 {
                        ledger.charge_tokens(2, 1);
                    }
                })
            })
            .collect();
        for worker in workers {
            worker.join().unwrap();
        }
        assert_eq!(
            state.to_snapshot().unwrap()["run_work_ledger"]["tokens_charged"],
            json!(6000)
        );
    }

    #[test]
    fn a_snapshot_is_taken_while_another_thread_charges() {
        let (state, ledger) = minted(None, None);
        state.with(|data| {
            data.ensure_subagent_tree_budget(3, &RcAllowances::default());
        });
        let charger = {
            let ledger = Arc::clone(&ledger);
            std::thread::spawn(move || {
                for _ in 0..2000 {
                    ledger.charge_tokens(1, 1);
                }
            })
        };
        for _ in 0..200 {
            let snapshot = state.to_snapshot().unwrap();
            assert_eq!(
                snapshot["subagent_tree_budget"],
                json!({"capacity": 3, "in_use": 0})
            );
        }
        charger.join().unwrap();
        assert_eq!(
            state.to_snapshot().unwrap()["run_work_ledger"]["tokens_charged"],
            json!(4000)
        );
    }

    #[test]
    fn a_restored_ledger_keeps_charging_from_what_the_snapshot_stated() {
        let (state, ledger) = minted(Some(2), Some(50));
        ledger.charge_tokens(5, 5);
        let snapshot = serde_json::Value::Object(state.to_snapshot().unwrap());
        let restored = RunScopedState::default();
        restored
            .apply_snapshot(&snapshot, &RcAllowances::default())
            .unwrap();
        let handle = restored.with(|data| data.run_work_ledger.clone()).unwrap();
        handle.charge_tokens(1, 0);
        assert_eq!(
            restored.to_snapshot().unwrap()["run_work_ledger"]["tokens_charged"],
            json!(11)
        );
    }

    #[test]
    fn the_shared_ledger_reserves_child_runs_all_or_nothing() {
        let ledger = SharedRunWorkLedger::shared(3, 0);
        assert_eq!(ledger.reserve_child_runs(2, None).granted, 2);
        assert_eq!(ledger.reserve_child_runs(2, None).granted, 0);
        assert_eq!(ledger.child_runs_started(), 2);
    }

    #[test]
    #[should_panic(expected = "lock order")]
    fn charging_under_the_state_lock_is_a_lock_order_panic() {
        let (state, ledger) = minted(None, None);
        state.with(|_| ledger.charge_tokens(1, 1));
    }
}

/// Handing the crate's recovery budget over to where it lives next.
mod recovery_budget_hand_over {
    use std::sync::Arc;

    use protocore::contracts::recovery::{RecoveryBounds, RecoveryBudget};
    use protocore::contracts::run_state::{HandOver, NativeRecoveryBudget, RecoveryBudgetState};

    fn bounds() -> RecoveryBounds {
        RecoveryBounds {
            budget_max_attempts: Some(5),
            budget_max_seconds: None,
            overflow_redrive_max_attempts: 1,
            redrive_backoff_base_seconds: 0.0,
            redrive_backoff_max_seconds: 0.0,
        }
    }

    fn drawn_once() -> Arc<NativeRecoveryBudget> {
        let budget = NativeRecoveryBudget::new(None);
        assert!(
            budget
                .draw(None, &bounds(), "empty_response", Some(1.0))
                .unwrap()
        );
        budget
    }

    #[test]
    fn the_values_are_read_and_later_calls_go_to_the_new_place_in_one_step() {
        let old = drawn_once();
        let new = NativeRecoveryBudget::new(None);
        let HandOver::Handed(Some(values)) = old.hand_over(new.clone(), true) else {
            panic!("not handed over");
        };
        assert_eq!(values.attempts, 1);
        new.restore(None, values).unwrap();
        // A draw made through the old handle after the hand-over lands on
        // the new budget, not on a copy nobody reads any more.
        assert!(
            old.draw(None, &bounds(), "transient_retry", Some(2.0))
                .unwrap()
        );
        let now = new.values(None).unwrap().unwrap();
        assert_eq!(now.attempts, 2);
        assert_eq!(old.values(None).unwrap().unwrap().attempts, 2);
        old.settle(None, &bounds()).unwrap();
        assert_eq!(new.values(None).unwrap().unwrap().attempts, 0);
        // Handed over once only.
        assert!(matches!(old.hand_over(new.clone(), false), HandOver::Kept));
    }

    #[test]
    fn nothing_is_handed_over_before_a_budget_is_minted_when_asked_so() {
        let empty = NativeRecoveryBudget::new(None);
        let new = NativeRecoveryBudget::new(Some(RecoveryBudget::new(Some(5), None)));
        assert!(matches!(empty.hand_over(new.clone(), true), HandOver::Kept));
        assert!(empty.values(None).unwrap().is_none());
        assert!(matches!(
            empty.hand_over(new.clone(), false),
            HandOver::Handed(None)
        ));
        assert_eq!(empty.values(None).unwrap().unwrap().max_attempts, Some(5));
    }

    #[test]
    fn a_draw_racing_the_hand_over_is_never_lost() {
        for _ in 0..200 {
            let old = NativeRecoveryBudget::new(None);
            let new = NativeRecoveryBudget::new(None);
            let drawer = {
                let old = old.clone();
                std::thread::spawn(move || {
                    for _ in 0..4 {
                        assert!(
                            old.draw(None, &bounds(), "empty_response", Some(1.0))
                                .unwrap()
                        );
                    }
                })
            };
            let before = match old.hand_over(new.clone(), false) {
                HandOver::Handed(values) => values.map_or(0, |b| b.attempts),
                HandOver::Kept => panic!("a fresh budget is handed over"),
            };
            drawer.join().unwrap();
            // Every draw is either in the values handed over or made on the
            // new budget: none went to a copy nobody reads.
            let after = new.values(None).unwrap().map_or(0, |b| b.attempts);
            assert_eq!(before + after, 4);
        }
    }
}
