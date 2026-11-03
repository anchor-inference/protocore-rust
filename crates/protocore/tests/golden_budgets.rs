// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The delegation budgets against the reference's answers.
//!
//! `export/gate/golden/budgets.jsonl` is recorded on the pinned package by
//! `export/gate/golden_cases/budgets.py`: scripts of operations on a
//! `RunWorkLedger` and on a `SubagentTreeBudget` driven by an event loop,
//! with what the reference answered after each one. This test replays every
//! script on the crate and compares every answer.

use std::collections::BTreeMap;

use protocore::runtime::run_work_budget::{ChildRunGrant, RunWorkLedger, as_count};
use protocore::runtime::subagent_budget::{Attempt, SubagentTreeBudget};
use serde_json::{Value, json};

const GOLDEN: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../export/gate/golden/budgets.jsonl"
));

fn int(value: &Value) -> i64 {
    value.as_i64().expect("an integer argument")
}

fn grant(grant: &ChildRunGrant) -> Value {
    json!({
        "requested": grant.requested,
        "granted": grant.granted,
        "reason": grant.reason,
        "remaining": grant.remaining,
        "refused": grant.refused(),
        "fully_granted": grant.fully_granted(),
    })
}

fn ledger_case(args: &Value, ops: &[Value]) -> Vec<Value> {
    let mut ledger = RunWorkLedger::new(int(&args["max_child_runs"]), int(&args["max_tokens"]));
    let mut observed = Vec::new();
    for op in ops {
        let op = op.as_array().expect("an operation");
        let answer = match op[0].as_str().expect("an operation name") {
            "reserve" => grant(&ledger.reserve_child_runs(int(&op[1]), op[2].as_str())),
            "charge" => {
                ledger.charge_tokens(int(&op[1]), int(&op[2]));
                json!(ledger.tokens_charged())
            }
            "refusal" => json!(ledger.delegation_refusal_reason(int(&op[1]))),
            "snapshot" => ledger.to_snapshot(),
            "restore" => {
                ledger = RunWorkLedger::from_snapshot(op[1].as_object().expect("a mapping"));
                ledger.to_snapshot()
            }
            "summary" => json!(ledger.spent_summary()),
            "has_charged" => json!(ledger.has_charged(op[1].as_str().expect("an id"))),
            "as_count" => json!(as_count(Some(&op[1]))),
            other => panic!("unknown ledger operation {other}"),
        };
        observed.push(answer);
    }
    observed
}

/// One task of the reference's script: waiting under a queue id, or done.
enum Task {
    Waiting(u64),
    Done,
}

fn tree_case(args: &Value, ops: &[Value]) -> Vec<Value> {
    let budget = SubagentTreeBudget::shared(int(&args["cap"]), int(&args["in_use"]));
    let mut tasks: BTreeMap<String, (usize, Task)> = BTreeMap::new();
    let mut holders: Vec<String> = Vec::new();
    let mut observed = Vec::new();
    for op in ops {
        let op = op.as_array().expect("an operation");
        let tag = op.get(1).and_then(Value::as_str).map(str::to_owned);
        match op[0].as_str().expect("an operation name") {
            "acquire" => {
                let tag = tag.expect("a tag");
                let order = tasks.len();
                let task = match budget.try_acquire(None) {
                    Attempt::Acquired => {
                        holders.push(tag.clone());
                        Task::Done
                    }
                    Attempt::Queued(id) => Task::Waiting(id),
                };
                tasks.insert(tag, (order, task));
            }
            "release" => budget.release_slot(),
            "cancel" | "release_cancel" => {
                if op[0] == "release_cancel" {
                    budget.release_slot();
                }
                let entry = tasks.get_mut(&tag.expect("a tag")).expect("a task");
                if let Task::Waiting(id) = entry.1 {
                    budget.cancel_wait(id);
                    entry.1 = Task::Done;
                }
            }
            other => panic!("unknown tree operation {other}"),
        }
        // The loop runs until nothing is ready: every granted waiter takes
        // its slot, in the order the tasks were made.
        let mut waiting: Vec<(usize, String, u64)> = tasks
            .iter()
            .filter_map(|(tag, (order, task))| match task {
                Task::Waiting(id) => Some((*order, tag.clone(), *id)),
                Task::Done => None,
            })
            .collect();
        waiting.sort();
        loop {
            let mut moved = false;
            for (_, tag, id) in &waiting {
                if let Some((_, task @ Task::Waiting(_))) = tasks.get_mut(tag)
                    && budget.poll_wait(*id, None)
                {
                    *task = Task::Done;
                    holders.push(tag.clone());
                    moved = true;
                }
            }
            if !moved {
                break;
            }
        }
        observed.push(json!({
            "holders": holders,
            "in_use": budget.in_use(),
            "value": budget.semaphore_value(),
            "locked": budget.semaphore_locked(),
        }));
    }
    observed
}

#[test]
fn the_budgets_answer_as_the_reference_does() {
    let mut cases = 0;
    for line in GOLDEN.lines().filter(|l| !l.trim().is_empty()) {
        let case: Value = serde_json::from_str(line).expect("a golden case");
        let ops = case["ops"].as_array().expect("operations");
        let observed = match case["kind"].as_str() {
            Some("ledger") => ledger_case(&case["args"], ops),
            Some("tree") => tree_case(&case["args"], ops),
            other => panic!("unknown case kind {other:?}"),
        };
        let expected = case["observed"].as_array().expect("observations");
        assert_eq!(expected.len(), observed.len(), "{}", case["case"]);
        for (step, (want, got)) in expected.iter().zip(&observed).enumerate() {
            assert_eq!(
                want, got,
                "case {} step {step} ({})",
                case["case"], ops[step]
            );
        }
        cases += 1;
    }
    assert_eq!(cases, 12);
}
