// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A rig for one policy: a fake run, a drive's witness, a call log, and
//! builders for the callables a policy is handed. Every callable records what
//! it was asked into the log, so a test reads the order of the seams off it.


use std::sync::Arc;

use futures::future::BoxFuture;
use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::turn_policy::{
    TurnContext, TurnCoordinate, TurnDirective, TurnFlagsCell, TurnPolicyOutcome,
};
use protocore::ports::contract::TurnEvent;
use protocore::ports::policy::TurnState;
use protocore::ports::{CallCx, PortError};
use protocore::runtime::events::types::EventType;
use protocore::runtime::turn_policies::{
    EventSink, EventSource, HistoryAppender, NativeTurnPolicy, PolicyResult, RunCounter,
    RunPredicate, StateChangeEmitter, VecSink, event_source,
};
use protocore::tests_support::adapters::InMemoryLLMProvider;
use serde_json::{Map, Value};

use super::fake_state::FakeRun;
use super::support::{Shared, cx_with, memory_blobs};

pub type Log = Arc<Shared<Vec<String>>>;
pub type Cell<T> = Arc<Shared<T>>;

pub struct Rig {
    pub run: Arc<FakeRun>,
    pub log: Log,
    pub cx: CallCx,
    _guard: Box<dyn std::any::Any>,
}

impl Default for Rig {
    fn default() -> Self {
        Self::new()
    }
}

impl Rig {
    pub fn new() -> Self {
        Self::with_rc(LoopConstants::default())
    }

    pub fn with_rc(rc: LoopConstants) -> Self {
        let (cx, guard) = cx_with(Arc::new(InMemoryLLMProvider::new()), memory_blobs());
        Self {
            run: FakeRun::with_constants(rc),
            log: Arc::default(),
            cx,
            _guard: guard,
        }
    }

    pub fn turn(&self, coordinate: TurnCoordinate) -> TurnContext {
        let engine: Arc<dyn TurnState> = self.run.clone();
        TurnContext::new(engine, TurnFlagsCell::new(Default::default()), coordinate)
    }

    /// The calls the seams recorded, in order.
    pub fn calls(&self) -> Vec<String> {
        self.log.with(|log| log.clone())
    }

    /// Consult `policy` at `turn`, returning what went to the sink.
    pub fn consult(
        &self,
        policy: &dyn NativeTurnPolicy,
        turn: &TurnContext,
    ) -> (PolicyResult, Vec<TurnEvent>) {
        let mut sink = VecSink::default();
        let result = block_on(policy.apply(&self.cx, turn, &mut sink));
        (result, sink.events)
    }

    /// Consult and require the policy to have finished cleanly.
    pub fn apply(&self, policy: &dyn NativeTurnPolicy, turn: &TurnContext) -> Vec<TurnEvent> {
        let (result, events) = self.consult(policy, turn);
        assert!(result.is_ok(), "the policy stopped: {:?}", result.err());
        events
    }
}

pub fn block_on<F: std::future::Future>(f: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(f)
}

pub fn tag_event(tag: &str) -> TurnEvent {
    let mut payload = Map::new();
    payload.insert("tag".to_owned(), Value::from(tag));
    TurnEvent::new(EventType::StateChanged, "run-1", payload)
}

pub fn tags(events: &[TurnEvent]) -> Vec<String> {
    events
        .iter()
        .map(|event| match event.payload.get("tag") {
            Some(Value::String(tag)) => tag.clone(),
            _ => format!("{:?}", event.kind),
        })
        .collect()
}

pub fn outcome(turn: &TurnContext) -> TurnPolicyOutcome {
    turn.outcome.snapshot()
}

pub fn directive(turn: &TurnContext) -> TurnDirective {
    turn.outcome.snapshot().directive
}

pub fn cell<T: Send + 'static>(value: T) -> Cell<T> {
    Shared::new(value)
}

pub fn note(log: &Log, text: impl Into<String>) {
    let text = text.into();
    log.with(|log| log.push(text));
}

/// A predicate reading `flag`; every call is logged as `name`.
pub fn pred(log: &Log, name: &str, flag: &Cell<bool>) -> RunPredicate {
    let (log, name, flag) = (log.clone(), name.to_owned(), flag.clone());
    Arc::new(move |_, _| {
        note(&log, name.clone());
        Ok(flag.with(|flag| *flag))
    })
}

/// A counter over `value`: `charge` adds one and answers the new count.
pub fn counter(log: &Log, name: &str, value: &Cell<i64>) -> RunCounter {
    let read = {
        let (log, name, value) = (log.clone(), name.to_owned(), value.clone());
        Arc::new(move |_: &CallCx, _: &dyn TurnState| {
            note(&log, format!("{name}.read"));
            Ok(value.with(|value| *value))
        })
    };
    let charge = {
        let (log, name, value) = (log.clone(), name.to_owned(), value.clone());
        Arc::new(move |_: &CallCx, _: &dyn TurnState| {
            note(&log, format!("{name}.charge"));
            Ok(value.with(|value| {
                *value += 1;
                *value
            }))
        })
    };
    let reset = {
        let (log, name, value) = (log.clone(), name.to_owned(), value.clone());
        Arc::new(move |_: &CallCx, _: &dyn TurnState| {
            note(&log, format!("{name}.reset"));
            value.with(|value| *value = 0);
            Ok(())
        })
    };
    RunCounter {
        read,
        charge,
        reset,
    }
}

/// A `HistoryAppender` (or any `RunFn<()>`) that logs `name`.
pub fn effect(log: &Log, name: &str) -> HistoryAppender {
    let (log, name) = (log.clone(), name.to_owned());
    Arc::new(move |_, _| {
        note(&log, name.clone());
        Ok(())
    })
}

/// A state-change emitter: logs `state_change:<reason>` and tags its event with
/// the reason.
pub fn state_change(log: &Log) -> StateChangeEmitter {
    let log = log.clone();
    Arc::new(move |_, _, reason| {
        note(&log, format!("state_change:{reason}"));
        Ok(tag_event(&format!("state_change:{reason}")))
    })
}

/// An event source that logs `name` and emits one event tagged `name`.
pub fn source(log: &Log, name: &str) -> EventSource {
    let (log, name) = (log.clone(), name.to_owned());
    event_source(move |_, _, out| {
        let (log, name) = (log.clone(), name.clone());
        Box::pin(async move {
            note(&log, name.clone());
            out.emit(tag_event(&name)).await?;
            Ok(())
        })
    })
}

/// A sink that has closed.
pub struct ClosedSink;

impl EventSink for ClosedSink {
    fn emit(
        &mut self,
        _: TurnEvent,
    ) -> BoxFuture<'_, Result<(), protocore::exec::emitter::Closed>> {
        Box::pin(std::future::ready(Err(protocore::exec::emitter::Closed)))
    }
}

pub fn port_error(class: &str, message: &str) -> PortError {
    PortError::exception(
        [class, "builtins.Exception", "builtins.BaseException"],
        message,
    )
}

/// A wind-down entry: logs `wind_down:<cause>:<detail>:<failure reason>` and
/// answers the events `events` holds (tags), refusing while it is empty.
pub fn wind_down(
    log: &Log,
    events: &Cell<Vec<String>>,
) -> protocore::runtime::turn_policies::run_ceilings::WindDownEntry {
    let (log, events) = (log.clone(), events.clone());
    Arc::new(move |_, _, cause, detail, failure| {
        note(
            &log,
            format!(
                "wind_down:{cause}:{}:{}",
                detail.unwrap_or("-"),
                failure.map_or("-".to_owned(), |f| format!("{:?}", f.reason))
            ),
        );
        Ok(events.with(|e| e.iter().map(|t| tag_event(t)).collect()))
    })
}

/// The wind-down's turn budget: logs and answers `budget`.
pub fn wind_down_budget(
    log: &Log,
    budget: i64,
) -> protocore::runtime::turn_policies::run_ceilings::WindDownBudget {
    let log = log.clone();
    Arc::new(move |_, _, idx| {
        note(&log, format!("wind_down_budget:{idx}"));
        Ok(budget)
    })
}

/// A provider-failure terminal: logs `llm_terminal:<kind>:<message>` and emits
/// one event tagged `llm_terminal:<kind>`.
pub fn llm_terminal(log: &Log) -> protocore::runtime::turn_policies::LlmTerminal {
    let log = log.clone();
    protocore::runtime::turn_policies::llm_terminal(move |_, _, error, kind, out| {
        let (log, kind, message) = (
            log.clone(),
            kind.to_owned(),
            error.raised().message().to_owned(),
        );
        Box::pin(async move {
            note(&log, format!("llm_terminal:{kind}:{message}"));
            out.emit(tag_event(&format!("llm_terminal:{kind}"))).await?;
            Ok(())
        })
    })
}

use protocore::contracts::interrupt::{InterruptKind, PendingInterrupt};
use protocore::runtime::turn_policies::sibling_walk::{
    CallParker, ToolDispatcher, tool_dispatcher,
};

pub fn pending(id: &str) -> TurnEvent {
    let mut payload = Map::new();
    payload.insert("tool_call_id".to_owned(), Value::from(id));
    TurnEvent::new(EventType::ToolCallPending, "run-1", payload)
}

pub fn wait(call_id: &str) -> PendingInterrupt {
    PendingInterrupt {
        interrupt_id: format!("int-{call_id}"),
        kind: InterruptKind::Approval,
        tool_call_id: call_id.to_owned(),
        tool_name: String::new(),
        payload: Map::new(),
        created_at_ms: 0,
        expires_at_ms: None,
    }
}

pub fn parker(log: &Log) -> CallParker {
    let log = log.clone();
    Arc::new(move |_, _, call_id, event| {
        note(&log, format!("park:{call_id}:{}", event.is_some()));
        Ok(wait(call_id))
    })
}

/// A dispatcher answering per call id: `hold:<id>` is a gate that holds the
/// call (after one progress event), anything else just produces a result event.
pub fn dispatcher(log: &Log) -> ToolDispatcher {
    let log = log.clone();
    tool_dispatcher(move |_, _, call, out| {
        let (log, id) = (log.clone(), call.id.clone());
        Box::pin(async move {
            note(&log, format!("dispatch:{id}"));
            out.emit(tag_event(&format!("progress:{id}"))).await?;
            if id.starts_with("hold") {
                out.emit(pending(&id)).await?;
                note(&log, format!("dispatch-continued:{id}"));
                out.emit(tag_event(&format!("after-pending:{id}"))).await?;
            }
            out.emit(tag_event(&format!("result:{id}"))).await?;
            Ok(())
        })
    })
}
