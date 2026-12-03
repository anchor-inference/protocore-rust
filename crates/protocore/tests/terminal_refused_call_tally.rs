// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The calls a wind-down turns away are tallied apart from tool errors: once
//! per call id, reported to the host's counter only after the snapshot that
//! holds the id, attributed to the root run, never raising into the run, kept
//! in the snapshot and read back on resume. A call is refused exactly when its
//! tool is not on the surface the wind-down kept, whether or not the per-turn
//! latch is up.

#[path = "integration/harness.rs"]
pub mod harness;

use std::sync::Arc;

use harness::rig;
use protocore::contracts::run_state::{RunScopedData, RunScopedState, RunStateHostSync};
use protocore::contracts::types::ToolCall;
use protocore::exec::lock::{Level, LevelLock};
use protocore::ports::drive::{DriveId, NativeDrive};
use protocore::ports::stores::RunRefusedCallCounter;
use protocore::ports::{CallCx, PortError, PortFuture, ready};
use protocore::runtime::query::terminal::terminal_only_blocks;
use protocore::runtime::query_engine::QueryEngine;
use protocore::runtime::query_engine::resume::resume_from_snapshot;
use protocore::runtime::query_engine::snapshot::snapshot_with;
use protocore::runtime::soft_stop::{self, CAUSE_TOOL_CALL_BUDGET};
use serde_json::{Map, Value, json};

/// A counter that keeps what it is told, or raises.
struct Tally {
    calls: LevelLock<Vec<(String, i64)>>,
    fail: bool,
}

impl Tally {
    fn new(fail: bool) -> Arc<Self> {
        Arc::new(Self {
            calls: LevelLock::new(Level::Cell, Vec::new()),
            fail,
        })
    }

    fn calls(&self) -> Vec<(String, i64)> {
        self.calls.with(|calls| calls.clone())
    }
}

impl RunRefusedCallCounter for Tally {
    fn increment_refused_tool_calls_count<'a>(
        &'a self,
        _cx: &CallCx,
        run_id: &str,
        by: i64,
    ) -> PortFuture<'a, ()> {
        self.calls.with(|calls| calls.push((run_id.to_owned(), by)));
        if self.fail {
            return ready(Err(PortError::exception(
                ["builtins.RuntimeError", "builtins.Exception"],
                "the counter is down",
            )));
        }
        ready(Ok(()))
    }
}

fn call(id: &str, name: &str) -> ToolCall {
    let mut call = ToolCall::new(name, Map::new());
    call.id = id.to_owned();
    call
}

fn cx_of(engine: &QueryEngine) -> CallCx {
    let (drive, _pull) = NativeDrive::open();
    engine.call_cx(drive, DriveId::next())
}

fn wired(engine: &QueryEngine, counter: Arc<Tally>, root: Option<&str>) {
    engine.set_run_state(RunScopedState::new(RunScopedData {
        refused_call_counter: Some(counter),
        root_run_id: root.map(str::to_owned),
        ..RunScopedData::default()
    }));
}

fn terminal_engine(terminal: Option<&str>) -> QueryEngine {
    let rig = rig();
    let mut config = (*rig.engine.config()).clone();
    config.expected_terminal_tool = terminal.map(str::to_owned);
    rig.engine.set_config(config);
    rig.engine
}

#[test]
fn a_call_is_counted_once_per_call_id() {
    let engine = terminal_engine(Some("Done"));
    assert_eq!(engine.refused_tool_calls_count(), 0);
    soft_stop::record_refusal(&engine, "c1");
    soft_stop::record_refusal(&engine, "c1");
    soft_stop::record_refusal(&engine, "c2");
    assert_eq!(engine.refused_tool_calls_count(), 2);
    assert_eq!(
        engine.with_state_host(|s| s.refused_calls_unreported),
        2,
        "a call re-driven under the id it had adds nothing to what is owed"
    );
}

#[tokio::test]
async fn the_report_goes_to_the_root_run_once() {
    let engine = terminal_engine(Some("Done"));
    let tally = Tally::new(false);
    wired(&engine, tally.clone(), Some("root-run"));
    soft_stop::record_refusal(&engine, "c1");
    soft_stop::record_refusal(&engine, "c2");
    let cx = cx_of(&engine);
    soft_stop::report_refusals(&engine, &cx).await.unwrap();
    soft_stop::report_refusals(&engine, &cx).await.unwrap();
    assert_eq!(tally.calls(), vec![("root-run".to_owned(), 2)]);
    assert_eq!(engine.refused_tool_calls_count(), 2);
}

#[tokio::test]
async fn a_run_with_no_root_reports_under_its_own_id() {
    let engine = terminal_engine(Some("Done"));
    let tally = Tally::new(false);
    wired(&engine, tally.clone(), None);
    soft_stop::record_refusal(&engine, "c1");
    soft_stop::report_refusals(&engine, &cx_of(&engine))
        .await
        .unwrap();
    assert_eq!(tally.calls(), vec![("r".to_owned(), 1)]);
}

#[tokio::test]
async fn a_counter_that_raises_does_not_reach_the_run() {
    let engine = terminal_engine(Some("Done"));
    let tally = Tally::new(true);
    wired(&engine, tally.clone(), Some("root-run"));
    soft_stop::record_refusal(&engine, "c1");
    soft_stop::report_refusals(&engine, &cx_of(&engine))
        .await
        .unwrap();
    assert_eq!(tally.calls().len(), 1);
    assert_eq!(engine.with_state_host(|s| s.refused_calls_unreported), 0);
}

#[tokio::test]
async fn nothing_owed_calls_no_counter() {
    let engine = terminal_engine(Some("Done"));
    let tally = Tally::new(false);
    wired(&engine, tally.clone(), Some("root-run"));
    soft_stop::report_refusals(&engine, &cx_of(&engine))
        .await
        .unwrap();
    assert!(tally.calls().is_empty());
}

#[test]
fn the_wind_down_refuses_what_it_withdrew_with_the_latch_down() {
    let engine = terminal_engine(Some("Done"));
    assert!(!terminal_only_blocks(&engine, &call("a", "Read")));
    soft_stop::enter(&engine, CAUSE_TOOL_CALL_BUDGET, "", None).unwrap();
    // `terminal_only_active` is the per-turn latch; a run continued after its
    // wind-down began has it down.
    engine.with_state_host(|s| s.terminal_only_active = false);
    assert!(soft_stop::tools_withdrawn(&engine));
    assert!(terminal_only_blocks(&engine, &call("a", "Read")));
    assert!(!terminal_only_blocks(&engine, &call("b", "Done")));
}

#[test]
fn a_run_with_no_terminal_tool_refuses_every_call() {
    let engine = terminal_engine(None);
    soft_stop::enter(&engine, CAUSE_TOOL_CALL_BUDGET, "", None).unwrap();
    assert!(terminal_only_blocks(&engine, &call("a", "Read")));
    assert!(terminal_only_blocks(&engine, &call("b", "Done")));
}

fn snapshot_of(engine: &QueryEngine) -> Map<String, Value> {
    snapshot_with(&cx_of(engine), engine).unwrap()
}

#[tokio::test]
async fn the_tally_rides_in_the_snapshot_and_comes_back_without_what_is_owed() {
    let source = terminal_engine(Some("Done"));
    soft_stop::record_refusal(&source, "c2");
    soft_stop::record_refusal(&source, "c1");
    let taken = snapshot_of(&source);
    assert_eq!(taken["refused_tool_call_ids"], json!(["c1", "c2"]));

    let picked_up = terminal_engine(Some("Done"));
    resume_from_snapshot(&picked_up, &cx_of(&picked_up), &taken)
        .await
        .unwrap();
    assert_eq!(picked_up.refused_tool_calls_count(), 2);
    assert_eq!(picked_up.with_state_host(|s| s.refused_calls_unreported), 0);

    // A snapshot written before the key existed restores an empty tally; one
    // with a value that is not a list does too, and ids that are not text are
    // dropped.
    for stored in [None, Some(json!("c1")), Some(json!(["c1", 7, null]))] {
        let mut older = taken.clone();
        older.remove("refused_tool_call_ids");
        if let Some(value) = &stored {
            older.insert("refused_tool_call_ids".into(), value.clone());
        }
        let again = terminal_engine(Some("Done"));
        resume_from_snapshot(&again, &cx_of(&again), &older)
            .await
            .unwrap();
        let expected = usize::from(matches!(stored, Some(Value::Array(_))));
        assert_eq!(again.refused_tool_calls_count(), expected);
    }
}

/// A host object of the state that cannot be read.
struct Unreadable;

impl RunStateHostSync for Unreadable {
    fn pull(&self, _cx: &CallCx) -> Result<(), PortError> {
        Err(PortError::exception(
            ["builtins.RuntimeError", "builtins.Exception"],
            "the host's state cannot be read",
        ))
    }

    fn push(&self, _cx: &CallCx) -> Result<(), PortError> {
        Ok(())
    }
}

#[tokio::test]
async fn a_host_state_that_cannot_be_read_neither_raises_nor_spends_what_is_owed() {
    let engine = terminal_engine(Some("Done"));
    let tally = Tally::new(false);
    engine.set_run_state(RunScopedState::new(RunScopedData {
        refused_call_counter: Some(tally.clone()),
        host_sync: Some(Arc::new(Unreadable)),
        ..RunScopedData::default()
    }));
    soft_stop::record_refusal(&engine, "c1");
    soft_stop::record_refusal(&engine, "c2");
    soft_stop::report_refusals(&engine, &cx_of(&engine))
        .await
        .unwrap();
    assert!(tally.calls().is_empty());
    assert_eq!(
        engine.with_state_host(|s| s.refused_calls_unreported),
        2,
        "the refusals stay owed until a read of the state goes through"
    );
}

#[tokio::test]
async fn a_trip_length_past_what_a_counter_holds_is_refused_loudly_on_resume() {
    let source = terminal_engine(Some("Done"));
    let mut taken = snapshot_of(&source);
    taken.insert(
        "circuit_breaker_trip_caps".into(),
        json!({"Read": 1u64 << 60}),
    );
    let picked_up = terminal_engine(Some("Done"));
    let refused = resume_from_snapshot(&picked_up, &cx_of(&picked_up), &taken)
        .await
        .unwrap_err();
    let shown = format!("{refused:?}");
    assert!(shown.contains("circuit_breaker_trip_caps"), "{shown}");
}

/// A host whose changed core policies cannot be read.
struct BrokenSet;

impl protocore::runtime::query_engine::EngineHost for BrokenSet {
    fn modified_core_policies(
        &self,
    ) -> Result<Vec<Arc<dyn protocore::ports::policy::TurnPolicy>>, PortError> {
        Err(PortError::exception(
            ["builtins.RuntimeError", "builtins.Exception"],
            "a core policy's attribute raised",
        ))
    }
}

#[test]
fn a_core_policy_the_host_changed_and_cannot_be_read_ends_the_turn_with_the_error() {
    let engine = terminal_engine(Some("Done"));
    engine.set_host(Box::new(BrokenSet));
    let Err(refused) =
        protocore::runtime::query::policies::effective_policies(&engine, &cx_of(&engine))
    else {
        panic!("the set was built over a host that could not be read");
    };
    assert!(
        refused
            .to_string()
            .contains("a core policy's attribute raised"),
        "{refused}"
    );
}
