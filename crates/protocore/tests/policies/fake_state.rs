// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A fake `ITurnState` for the tests of the turn policies: an in-memory run
//! that keeps what a policy changes and records what it called.

#![allow(dead_code)]

use std::sync::Arc;

use protocore::exec::lock::{Level, LevelLock};

use protocore::ports::contract::{
    LoopConstants, LoopState, Message, PendingInterrupt, SharedLoopConstants, TokenUsage,
};
use protocore::ports::engine_view::HistorySnapshot;
use protocore::ports::policy::TurnState;
use protocore::ports::{CallCx, PortError, PortFuture, ready};
use serde_json::{Map, Value};

/// What the fake run holds and what was asked of it.
pub struct Run {
    pub history: HistorySnapshot,
    pub state: LoopState,
    pub backoff_left: i64,
    pub backoff_prompt_tokens: i64,
    pub rc: SharedLoopConstants,
    pub stop_requested: bool,
    pub terminal: bool,
    pub usage: TokenUsage,
    pub turn_id: String,
    pub needs_compaction: bool,
    pub needs_emergency_compaction: bool,
    /// The names of the calls made, in order (`"transition_to:running"`, ...).
    pub calls: Vec<String>,
    /// The prompt templates asked for: name and context.
    pub prompts: Vec<(String, Map<String, Value>)>,
    /// What `prompt_text` answers, by name; a name not in it is an error.
    pub prompt_texts: Vec<(String, String)>,
    pub snapshots_persisted: usize,
    pub pending: Vec<PendingInterrupt>,
}

/// The fake run, shared between the test and the policy it drives.
pub struct FakeRun(pub LevelLock<Run>);

impl FakeRun {
    pub fn new() -> Arc<Self> {
        Self::with_constants(LoopConstants::default())
    }

    pub fn with_constants(rc: LoopConstants) -> Arc<Self> {
        Arc::new(Self(LevelLock::new(
            Level::Engine,
            Run {
                history: HistorySnapshot::new(),
                state: LoopState::Running,
                backoff_left: 0,
                backoff_prompt_tokens: 0,
                rc: Arc::new(rc),
                stop_requested: false,
                terminal: false,
                usage: TokenUsage::default(),
                turn_id: "turn-1".to_owned(),
                needs_compaction: false,
                needs_emergency_compaction: false,
                calls: Vec::new(),
                prompts: Vec::new(),
                prompt_texts: Vec::new(),
                snapshots_persisted: 0,
                pending: Vec::new(),
            },
        )))
    }

    pub fn with<R>(&self, f: impl FnOnce(&mut Run) -> R) -> R {
        self.0.with(f)
    }

    pub fn calls(&self) -> Vec<String> {
        self.with(|run| run.calls.clone())
    }
}

fn record(run: &LevelLock<Run>, call: impl Into<String>) {
    run.with(|run| run.calls.push(call.into()));
}

impl TurnState for FakeRun {
    fn history(&self, _: &CallCx) -> Result<HistorySnapshot, PortError> {
        Ok(self.with(|run| run.history.clone()))
    }

    fn set_history(&self, _: &CallCx, history: HistorySnapshot) -> Result<(), PortError> {
        self.with(|run| run.history = history);
        Ok(())
    }

    fn state(&self, _: &CallCx) -> Result<LoopState, PortError> {
        Ok(self.with(|run| run.state))
    }

    fn set_state(&self, _: &CallCx, state: LoopState) -> Result<(), PortError> {
        self.with(|run| run.state = state);
        Ok(())
    }

    fn compaction_backoff_left(&self, _: &CallCx) -> Result<i64, PortError> {
        Ok(self.with(|run| run.backoff_left))
    }

    fn set_compaction_backoff_left(&self, _: &CallCx, value: i64) -> Result<(), PortError> {
        self.with(|run| run.backoff_left = value);
        Ok(())
    }

    fn compaction_backoff_prompt_tokens(&self, _: &CallCx) -> Result<i64, PortError> {
        Ok(self.with(|run| run.backoff_prompt_tokens))
    }

    fn set_compaction_backoff_prompt_tokens(
        &self,
        _: &CallCx,
        value: i64,
    ) -> Result<(), PortError> {
        self.with(|run| run.backoff_prompt_tokens = value);
        Ok(())
    }

    fn rc(&self, _: &CallCx) -> Result<SharedLoopConstants, PortError> {
        Ok(self.with(|run| run.rc.clone()))
    }

    fn stop_requested(&self, _: &CallCx) -> Result<bool, PortError> {
        Ok(self.with(|run| run.stop_requested))
    }

    fn is_terminal(&self, _: &CallCx) -> Result<bool, PortError> {
        Ok(self.with(|run| run.terminal))
    }

    fn total_usage(&self, _: &CallCx) -> Result<TokenUsage, PortError> {
        Ok(self.with(|run| run.usage.clone()))
    }

    fn transition_to(&self, _: &CallCx, new_state: LoopState) -> Result<(), PortError> {
        record(&self.0, format!("transition_to:{}", new_state.as_str()));
        self.with(|run| run.state = new_state);
        Ok(())
    }

    fn turn_id(&self, _: &CallCx) -> Result<String, PortError> {
        Ok(self.with(|run| run.turn_id.clone()))
    }

    fn prompt_text(
        &self,
        _: &CallCx,
        name: &str,
        context: Map<String, Value>,
    ) -> Result<String, PortError> {
        self.with(|run| {
            run.prompts.push((name.to_owned(), context));
            run.prompt_texts
                .iter()
                .find(|(known, _)| known == name)
                .map(|(_, text)| text.clone())
        })
        .ok_or_else(|| {
            PortError::exception(["builtins.KeyError"], format!("no prompt named {name}"))
        })
    }

    fn persist_snapshot<'a>(&'a self, _: &CallCx) -> PortFuture<'a, ()> {
        self.with(|run| run.snapshots_persisted += 1);
        record(&self.0, "persist_snapshot");
        ready(Ok(()))
    }

    fn mark_pending_approval(
        &self,
        _: &CallCx,
        tool_call_id: &str,
        tool_name: &str,
        payload: Option<Map<String, Value>>,
    ) -> Result<PendingInterrupt, PortError> {
        record(&self.0, format!("mark_pending_approval:{tool_call_id}"));
        let interrupt = PendingInterrupt {
            interrupt_id: format!("int-{tool_call_id}"),
            kind: protocore::contracts::interrupt::InterruptKind::Approval,
            tool_call_id: tool_call_id.to_owned(),
            tool_name: tool_name.to_owned(),
            payload: payload.unwrap_or_default(),
            created_at_ms: 0,
            expires_at_ms: None,
        };
        self.with(|run| run.pending.push(interrupt.clone()));
        Ok(interrupt)
    }

    fn needs_compaction(&self, _: &CallCx) -> Result<bool, PortError> {
        Ok(self.with(|run| run.needs_compaction))
    }

    fn needs_emergency_compaction(&self, _: &CallCx) -> Result<bool, PortError> {
        Ok(self.with(|run| run.needs_emergency_compaction))
    }

    fn forget_tool_name(&self, _: &CallCx, tool_call_id: &str) -> Result<(), PortError> {
        record(&self.0, format!("forget_tool_name:{tool_call_id}"));
        Ok(())
    }

    fn release_interrupt(&self, _: &CallCx, interrupt_id: &str) -> Result<(), PortError> {
        record(&self.0, format!("release_interrupt:{interrupt_id}"));
        self.with(|run| run.pending.retain(|p| p.interrupt_id != interrupt_id));
        Ok(())
    }
}

/// A history message the fake run can start with.
pub fn user(text: &str) -> Message {
    Message::text_message(protocore::contracts::types::MessageRole::User, text)
}
