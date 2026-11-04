// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The registry of turn policies (`runtime/turn_policies/__init__.py` at the
//! pin): the order the core owns, substitution by name, and the accumulation
//! of grants over one consultation. Every test runs on a fake run.

#[path = "policies/fake_state.rs"]
pub mod fake_state;
#[path = "policies/support.rs"]
pub mod support;

use std::sync::Arc;

use futures::future::BoxFuture;
use protocore::contracts::turn_policy::{
    TurnContext, TurnCoordinate, TurnDirective, TurnFlagsCell, TurnPolicyOutcome,
};
use protocore::ports::CallCx;
use protocore::ports::contract::TurnEvent;
use protocore::runtime::events::types::EventType;
use protocore::runtime::turn_policies::{
    EventSink, NativeTurnPolicy, PolicyResult, TURN_POLICY_ORDER, TurnPolicyRegistry,
    UnknownTurnPolicyError, UnsupportedTurnDirectiveError, VecSink,
};
use serde_json::Map;
use support::{Shared, cx_with, memory_blobs};

use protocore::tests_support::adapters::InMemoryLLMProvider;

/// A policy that answers what it was told to, and remembers where it was asked.
struct Scripted {
    name: &'static str,
    coordinates: Vec<TurnCoordinate>,
    speak: Box<dyn Fn(&TurnContext) -> TurnPolicyOutcome + Send + Sync>,
    seen: Arc<Shared<Vec<(String, TurnCoordinate)>>>,
    /// The outcome the policy found in `turn.outcome` when it started.
    found: Arc<Shared<Vec<TurnPolicyOutcome>>>,
}

impl Scripted {
    fn policy(
        name: &'static str,
        coordinates: &[TurnCoordinate],
        seen: &Arc<Shared<Vec<(String, TurnCoordinate)>>>,
        speak: impl Fn(&TurnContext) -> TurnPolicyOutcome + Send + Sync + 'static,
    ) -> Arc<dyn NativeTurnPolicy> {
        Arc::new(Self {
            name,
            coordinates: coordinates.to_vec(),
            speak: Box::new(speak),
            seen: seen.clone(),
            found: Arc::default(),
        })
    }
}

impl NativeTurnPolicy for Scripted {
    fn name(&self) -> &str {
        self.name
    }

    fn coordinates(&self) -> &[TurnCoordinate] {
        &self.coordinates
    }

    fn apply<'a>(
        &'a self,
        _cx: &'a CallCx,
        turn: &'a TurnContext,
        out: &'a mut dyn EventSink,
    ) -> BoxFuture<'a, PolicyResult> {
        Box::pin(async move {
            self.seen
                .with(|v| v.push((self.name.to_owned(), turn.coordinate)));
            let found = turn.outcome.snapshot();
            self.found.with(|v| v.push(found));
            let spoken = (self.speak)(turn);
            turn.outcome.with(|outcome| *outcome = spoken);
            out.emit(TurnEvent::new(EventType::StateChanged, "run-1", Map::new()))
                .await?;
            Ok(())
        })
    }
}

fn proceed(_: &TurnContext) -> TurnPolicyOutcome {
    TurnPolicyOutcome::default()
}

fn turn_at(coordinate: TurnCoordinate) -> TurnContext {
    TurnContext::new(
        fake_state::FakeRun::new(),
        TurnFlagsCell::new(Default::default()),
        coordinate,
    )
}

fn names(registry: &TurnPolicyRegistry) -> Vec<String> {
    registry
        .policies()
        .iter()
        .map(|policy| policy.name().to_owned())
        .collect()
}

fn run<F: std::future::Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(f)
}

fn cx() -> (CallCx, Box<dyn std::any::Any>) {
    cx_with(Arc::new(InMemoryLLMProvider::new()), memory_blobs())
}

fn seen() -> Arc<Shared<Vec<(String, TurnCoordinate)>>> {
    Arc::default()
}

#[test]
fn the_order_is_the_cores_and_has_every_policy_once() {
    assert_eq!(
        TURN_POLICY_ORDER,
        [
            "longfile_convergence",
            "run_ceilings",
            "empty_model_turn",
            "truncated_tool_call_recovery",
            "output_cap_recovery",
            "terminal_nudge",
            "answer_floor",
            "empty_completion_guard",
            "terminal_tool_finish",
            "per_iteration_compaction",
            "stream_loop_guard",
            "provider_failure",
            "cancellation",
        ]
    );
    let mut sorted = TURN_POLICY_ORDER.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), TURN_POLICY_ORDER.len());
}

#[test]
fn the_core_owns_the_order_policies_are_consulted_in() {
    let log = seen();
    let all = [TurnCoordinate::TurnStart];
    // Built in the reverse of the core's order.
    let built = TURN_POLICY_ORDER
        .iter()
        .rev()
        .map(|name| Scripted::policy(name, &all, &log, proceed))
        .collect::<Vec<_>>();
    let registry = TurnPolicyRegistry::new(built).unwrap();
    assert_eq!(names(&registry), TURN_POLICY_ORDER.to_vec());

    let (cx, _guard) = cx();
    let mut turn = turn_at(TurnCoordinate::TurnStart);
    let mut sink = VecSink::default();
    run(registry.apply(&cx, &mut turn, &mut sink)).unwrap();
    let consulted: Vec<String> = log.with(|v| v.iter().map(|(n, _)| n.clone()).collect());
    assert_eq!(consulted, TURN_POLICY_ORDER.to_vec());
    assert_eq!(sink.events.len(), TURN_POLICY_ORDER.len());
}

#[test]
fn a_policy_the_core_does_not_know_is_refused_at_construction() {
    let log = seen();
    let error = TurnPolicyRegistry::new([Scripted::policy(
        "made_up_by_a_host",
        &[TurnCoordinate::TurnStart],
        &log,
        proceed,
    )])
    .err()
    .expect("an unknown name is refused");
    assert_eq!(
        error,
        UnknownTurnPolicyError {
            name: "made_up_by_a_host".to_owned()
        }
    );
    assert_eq!(
        error.to_string(),
        "unknown turn policy 'made_up_by_a_host': add it to TURN_POLICY_ORDER, which is what \
         fixes where it runs relative to the others"
    );
}

#[test]
fn the_unsupported_directive_error_names_the_seam_and_the_directive() {
    let error = UnsupportedTurnDirectiveError::new(
        TurnCoordinate::TerminalToolFinish,
        TurnDirective::RestartTurn,
    );
    assert_eq!(
        error.to_string(),
        "turn policy answered 'terminal_tool_finish' with 'restart_turn': this seam honours \
         'proceed' and 'end_turn' only"
    );
}

#[test]
fn a_policy_is_consulted_only_at_its_coordinates() {
    let log = seen();
    let registry = TurnPolicyRegistry::new([
        Scripted::policy(
            "answer_floor",
            &[TurnCoordinate::AnswerFloor],
            &log,
            proceed,
        ),
        Scripted::policy(
            "run_ceilings",
            &[TurnCoordinate::TurnStart, TurnCoordinate::AnswerFloor],
            &log,
            proceed,
        ),
    ])
    .unwrap();
    assert_eq!(registry.at(TurnCoordinate::TurnStart).len(), 1);
    assert_eq!(registry.at(TurnCoordinate::AnswerFloor).len(), 2);
    assert!(registry.at(TurnCoordinate::IterationEnd).is_empty());
}

#[test]
fn no_policy_at_the_coordinate_leaves_the_outcome_as_it_was() {
    let registry = TurnPolicyRegistry::new([]).unwrap();
    let (cx, _guard) = cx();
    let mut turn = turn_at(TurnCoordinate::TurnStart);
    turn.outcome.with(|o| o.reason = "kept".to_owned());
    let before = turn.outcome.clone();
    run(registry.apply(&cx, &mut turn, &mut VecSink::default())).unwrap();
    assert_eq!(turn.outcome.snapshot().reason, "kept");
    // The same cell, not a replaced one.
    before.with(|o| o.reason = "same".to_owned());
    assert_eq!(turn.outcome.snapshot().reason, "same");
}

#[test]
fn each_policy_starts_from_a_fresh_outcome() {
    let log = seen();
    let first = Arc::new(Scripted {
        name: "run_ceilings",
        coordinates: vec![TurnCoordinate::TurnStart],
        speak: Box::new(|_| TurnPolicyOutcome {
            extra_turn: true,
            reason: "first".to_owned(),
            ..Default::default()
        }),
        seen: log.clone(),
        found: Arc::default(),
    });
    let second = Arc::new(Scripted {
        name: "empty_model_turn",
        coordinates: vec![TurnCoordinate::TurnStart],
        speak: Box::new(proceed),
        seen: log,
        found: Arc::default(),
    });
    let registry = TurnPolicyRegistry::new([
        first.clone() as Arc<dyn NativeTurnPolicy>,
        second.clone() as Arc<dyn NativeTurnPolicy>,
    ])
    .unwrap();
    let (cx, _guard) = cx();
    let mut turn = turn_at(TurnCoordinate::TurnStart);
    turn.outcome
        .with(|o| o.reason = "left by the loop".to_owned());
    run(registry.apply(&cx, &mut turn, &mut VecSink::default())).unwrap();
    // The first policy found a fresh outcome, not the one the loop left, and
    // so did the second, not the grant of the first.
    assert_eq!(
        first.found.with(|v| v.clone()),
        [TurnPolicyOutcome::default()]
    );
    assert_eq!(
        second.found.with(|v| v.clone()),
        [TurnPolicyOutcome::default()]
    );
    let granted = turn.outcome.snapshot();
    assert!(granted.extra_turn);
    assert_eq!(granted.reason, "first");
}

#[test]
fn a_grant_survives_the_policy_that_speaks_after_it() {
    let log = seen();
    let registry = TurnPolicyRegistry::new([
        Scripted::policy("run_ceilings", &[TurnCoordinate::TurnBudget], &log, |_| {
            TurnPolicyOutcome {
                extra_turn: true,
                rebuild_context: true,
                turn_budget: Some(9),
                reason: "grant".to_owned(),
                ..Default::default()
            }
        }),
        Scripted::policy(
            "empty_model_turn",
            &[TurnCoordinate::TurnBudget],
            &log,
            proceed,
        ),
    ])
    .unwrap();
    let (cx, _guard) = cx();
    let mut turn = turn_at(TurnCoordinate::TurnBudget);
    run(registry.apply(&cx, &mut turn, &mut VecSink::default())).unwrap();
    let granted = turn.outcome.snapshot();
    assert_eq!(granted.directive, TurnDirective::Proceed);
    assert!(granted.extra_turn);
    assert!(granted.rebuild_context);
    assert_eq!(granted.turn_budget, Some(9));
    assert_eq!(granted.reason, "grant");
}

#[test]
fn the_directive_and_the_last_reason_and_budget_are_the_last_speakers() {
    let log = seen();
    let registry = TurnPolicyRegistry::new([
        Scripted::policy("run_ceilings", &[TurnCoordinate::TurnBudget], &log, |_| {
            TurnPolicyOutcome {
                turn_budget: Some(3),
                reason: "one".to_owned(),
                tool_calls: Some(Vec::new()),
                ..Default::default()
            }
        }),
        Scripted::policy(
            "empty_model_turn",
            &[TurnCoordinate::TurnBudget],
            &log,
            |_| TurnPolicyOutcome {
                turn_budget: Some(5),
                reason: "two".to_owned(),
                directive: TurnDirective::RestartTurn,
                ..Default::default()
            },
        ),
    ])
    .unwrap();
    let (cx, _guard) = cx();
    let mut turn = turn_at(TurnCoordinate::TurnBudget);
    run(registry.apply(&cx, &mut turn, &mut VecSink::default())).unwrap();
    let granted = turn.outcome.snapshot();
    assert_eq!(granted.directive, TurnDirective::RestartTurn);
    assert_eq!(granted.turn_budget, Some(5));
    assert_eq!(granted.reason, "two");
    // An empty list a policy set is kept: it differs from "nothing said".
    assert_eq!(granted.tool_calls, Some(Vec::new()));
}

#[test]
fn an_empty_reason_does_not_erase_the_one_before() {
    let log = seen();
    let registry = TurnPolicyRegistry::new([
        Scripted::policy("run_ceilings", &[TurnCoordinate::TurnBudget], &log, |_| {
            TurnPolicyOutcome {
                reason: "kept".to_owned(),
                ..Default::default()
            }
        }),
        Scripted::policy(
            "empty_model_turn",
            &[TurnCoordinate::TurnBudget],
            &log,
            proceed,
        ),
    ])
    .unwrap();
    let (cx, _guard) = cx();
    let mut turn = turn_at(TurnCoordinate::TurnBudget);
    run(registry.apply(&cx, &mut turn, &mut VecSink::default())).unwrap();
    assert_eq!(turn.outcome.snapshot().reason, "kept");
    assert_eq!(turn.outcome.snapshot().turn_budget, None);
    assert_eq!(turn.outcome.snapshot().tool_calls, None);
}

#[test]
fn a_policy_that_takes_the_turn_is_the_last_one_consulted() {
    let log = seen();
    let registry = TurnPolicyRegistry::new([
        Scripted::policy("run_ceilings", &[TurnCoordinate::AnswerFloor], &log, |_| {
            TurnPolicyOutcome {
                directive: TurnDirective::EndTurn,
                ..Default::default()
            }
        }),
        Scripted::policy(
            "answer_floor",
            &[TurnCoordinate::AnswerFloor],
            &log,
            proceed,
        ),
    ])
    .unwrap();
    let (cx, _guard) = cx();
    let mut turn = turn_at(TurnCoordinate::AnswerFloor);
    let mut sink = VecSink::default();
    run(registry.apply(&cx, &mut turn, &mut sink)).unwrap();
    assert_eq!(turn.outcome.snapshot().directive, TurnDirective::EndTurn);
    let consulted: Vec<String> = log.with(|v| v.iter().map(|(n, _)| n.clone()).collect());
    assert_eq!(consulted, ["run_ceilings"]);
    assert_eq!(sink.events.len(), 1);
}

#[test]
fn an_installed_set_replaces_a_decision_and_keeps_the_bounds() {
    let log = seen();
    let core = TurnPolicyRegistry::new([
        Scripted::policy("run_ceilings", &[TurnCoordinate::TurnBudget], &log, proceed),
        Scripted::policy(
            "answer_floor",
            &[TurnCoordinate::AnswerFloor],
            &log,
            proceed,
        ),
    ])
    .unwrap();
    let host_log = seen();
    let host = TurnPolicyRegistry::new([
        Scripted::policy(
            "answer_floor",
            &[TurnCoordinate::AnswerFloor],
            &host_log,
            proceed,
        ),
        Scripted::policy(
            "cancellation",
            &[TurnCoordinate::CancelCheckpoint],
            &host_log,
            proceed,
        ),
    ])
    .unwrap();
    let merged = core.merged_with(&host);
    assert_eq!(
        names(&merged),
        ["run_ceilings", "answer_floor", "cancellation"]
    );
    // The host's policy displaced the core's under the same name.
    let (cx, _guard) = cx();
    let mut turn = turn_at(TurnCoordinate::AnswerFloor);
    run(merged.apply(&cx, &mut turn, &mut VecSink::default())).unwrap();
    assert!(log.with(|v| v.is_empty()));
    assert_eq!(host_log.with(|v| v.len()), 1);
    // The sets themselves are untouched.
    assert_eq!(names(&core), ["run_ceilings", "answer_floor"]);
}

#[test]
fn a_closed_consumer_stops_the_consultation() {
    struct Closed;
    impl EventSink for Closed {
        fn emit(
            &mut self,
            _: TurnEvent,
        ) -> BoxFuture<'_, Result<(), protocore::exec::emitter::Closed>> {
            Box::pin(std::future::ready(Err(protocore::exec::emitter::Closed)))
        }
    }
    let log = seen();
    let registry = TurnPolicyRegistry::new([
        Scripted::policy("run_ceilings", &[TurnCoordinate::TurnStart], &log, proceed),
        Scripted::policy(
            "empty_model_turn",
            &[TurnCoordinate::TurnStart],
            &log,
            proceed,
        ),
    ])
    .unwrap();
    let (cx, _guard) = cx();
    let mut turn = turn_at(TurnCoordinate::TurnStart);
    let stopped = run(registry.apply(&cx, &mut turn, &mut Closed));
    assert!(matches!(
        stopped,
        Err(protocore::runtime::turn_policies::PolicyStop::Closed)
    ));
    assert_eq!(log.with(|v| v.len()), 1);
}

mod host {
    use super::*;
    use protocore::ports::PortError;
    use protocore::ports::drive::PortStream;
    use protocore::ports::policy::TurnPolicy;
    use protocore::ports::{PortFuture, ready};
    use protocore::runtime::turn_policies::HostTurnPolicy;

    /// An async iterator of the host over a list of events.
    struct Events {
        left: std::vec::IntoIter<TurnEvent>,
        closed: Arc<Shared<bool>>,
    }

    impl PortStream<TurnEvent> for Events {
        fn next<'a>(&'a mut self, _: &CallCx) -> PortFuture<'a, Option<TurnEvent>> {
            ready(Ok(self.left.next()))
        }

        fn aclose<'a>(&'a mut self, _: &CallCx) -> PortFuture<'a, ()> {
            self.closed.with(|closed| *closed = true);
            ready(Ok(()))
        }
    }

    struct Host {
        closed: Arc<Shared<bool>>,
        fail_name: bool,
    }

    impl TurnPolicy for Host {
        fn name(&self, _: &CallCx) -> Result<String, PortError> {
            if self.fail_name {
                return Err(PortError::exception(["builtins.RuntimeError"], "no name"));
            }
            Ok("answer_floor".to_owned())
        }

        fn coordinates(&self, _: &CallCx) -> Result<Vec<TurnCoordinate>, PortError> {
            Ok(vec![TurnCoordinate::AnswerFloor])
        }

        fn apply(
            &self,
            _: &CallCx,
            turn: TurnContext,
        ) -> Result<Box<dyn PortStream<TurnEvent>>, PortError> {
            turn.outcome.with(|o| o.directive = TurnDirective::EndTurn);
            let events = (0..2)
                .map(|_| TurnEvent::new(EventType::StateChanged, "run-1", Map::new()))
                .collect::<Vec<_>>();
            Ok(Box::new(Events {
                left: events.into_iter(),
                closed: self.closed.clone(),
            }))
        }
    }

    #[test]
    fn a_host_policy_is_pumped_into_the_sink_and_answers_through_the_outcome() {
        let (cx, _guard) = cx();
        let host = HostTurnPolicy::connect(
            &cx,
            Arc::new(Host {
                closed: Arc::default(),
                fail_name: false,
            }),
        )
        .unwrap();
        assert_eq!(host.name(), "answer_floor");
        assert_eq!(host.coordinates(), [TurnCoordinate::AnswerFloor]);
        let registry =
            TurnPolicyRegistry::new([Arc::new(host) as Arc<dyn NativeTurnPolicy>]).unwrap();
        let mut turn = turn_at(TurnCoordinate::AnswerFloor);
        let mut sink = VecSink::default();
        run(registry.apply(&cx, &mut turn, &mut sink)).unwrap();
        assert_eq!(sink.events.len(), 2);
        assert_eq!(turn.outcome.snapshot().directive, TurnDirective::EndTurn);
    }

    #[test]
    fn a_host_policy_whose_name_raises_is_not_connected() {
        let (cx, _guard) = cx();
        let failed = HostTurnPolicy::connect(
            &cx,
            Arc::new(Host {
                closed: Arc::default(),
                fail_name: true,
            }),
        );
        assert!(failed.is_err());
    }

    #[test]
    fn a_closed_consumer_closes_the_hosts_iterator() {
        struct Closed;
        impl EventSink for Closed {
            fn emit(
                &mut self,
                _: TurnEvent,
            ) -> BoxFuture<'_, Result<(), protocore::exec::emitter::Closed>> {
                Box::pin(std::future::ready(Err(protocore::exec::emitter::Closed)))
            }
        }
        let (cx, _guard) = cx();
        let closed: Arc<Shared<bool>> = Arc::default();
        let host = HostTurnPolicy::connect(
            &cx,
            Arc::new(Host {
                closed: closed.clone(),
                fail_name: false,
            }),
        )
        .unwrap();
        let turn = turn_at(TurnCoordinate::AnswerFloor);
        let stopped = run(host.apply(&cx, &turn, &mut Closed));
        assert!(matches!(
            stopped,
            Err(protocore::runtime::turn_policies::PolicyStop::Closed)
        ));
        assert!(closed.with(|closed| *closed));
    }
}
