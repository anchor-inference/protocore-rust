// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The engine as the functions that take an `engine` argument outside the
//! turn see it.
//!
//! In the pin these functions (`runtime/soft_stop.py`,
//! `runtime/tool_deferral.py`, `runtime/context/session_compaction.py`,
//! `runtime/run_tool_preconditions.py`, `runtime/forced_terminal.py`,
//! `runtime/loop_strategies.py`) read public members of `QueryEngine` and
//! read and write private attributes that only they use. Written over
//! [`EngineView`] they do not depend on the engine's type, which breaks the
//! cycle between the engine and those modules.
//!
//! * Public members are methods of [`EngineView`].
//! * The private attributes a module keeps on the engine are that module's
//!   own state type in [`EngineSlots`]: the module defines the type, the
//!   engine keeps one value of it, and the binding maps each attribute name
//!   (`engine._soft_stop_cause`, …) to its field. The attributes, by module
//!   (`engine.<attr>` and `getattr(engine, "<attr>")` in the pin):
//!
//! | module | attributes |
//! |---|---|
//! | `soft_stop` | `_soft_stop_cause`, `_soft_stop_stage`, `_run_cause` |
//! | `tool_deferral` | `_advertised_tool_names`, `_catalogue_takes_loaded_rules`, `_discovered_when_advertised`, `_pending_seed_tool_groups`, `_restored_deferred_groups`, `_seeded_tool_names`, `_tool_deferral`, `_tool_deferral_key`, `_tool_group_rules_given`, `_tool_rules_mark` |
//! | `run_tool_preconditions` | `_tool_precondition_attempts`, `_tool_precondition_calls`, `_tool_precondition_index`, `_tool_precondition_last_error` |
//! | `forced_terminal` | `_terminal_call_forced`, `_terminal_call_forced_attempts`, `_terminal_call_forced_mode` |
//! | `loop_strategies` | `_outbound_system_normalized_warned` |
//! | `session_compaction` | `_current_turn_task` (read: [`EngineView::drive_active`]) |
//!
//! The engine's `context_manager` (read by `tool_deferral`) is the
//! context manager's native object and joins this view with it.

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::sync::Arc;

use serde_json::{Map, Value};

use super::contract::{
    LoopState, Message, QueryEngineConfig, RunScopedState, TokenUsage, ToolVisibilityPolicy,
    TurnEvent,
};
use super::drive::CallCx;
use super::{PortError, PortFuture};
use crate::exec::lock::{Level, LevelLock};

/// The engine's history as a port hands it out: a persistent list of shared
/// messages ([`super::history`]).
///
/// A read is three reference counts, not a copy of every message. A write
/// hands the engine a new version: `engine.history = …` replaces the list,
/// and an append (`TurnState::append_history`, or `push` on a read and
/// `set_history`) costs amortized constant time and copies no message. A
/// reader that holds a snapshot keeps the version it read: on the pin
/// `h = engine.history; engine.history.append(x)` lets `h` see `x`, here it
/// does not, so the turn takes a fresh read after each write and each
/// `await` rather than keep one across them.
pub use super::history::HistorySnapshot;

/// The public members of `QueryEngine` the modules above read.
pub trait EngineView: Send + Sync {
    /// `engine.config` — read where the pin reads it.
    fn config(&self) -> Arc<QueryEngineConfig>;
    /// `engine.history`, as it is now: shared, not copied.
    fn history(&self, cx: &CallCx) -> HistorySnapshot;
    /// `engine.state`.
    fn state(&self) -> LoopState;
    /// `engine.is_terminal()` (`runtime/query_engine.py:4469`).
    fn is_terminal(&self) -> bool;
    /// `engine.has_final_answer()` (`:2441`).
    fn has_final_answer(&self) -> bool;
    /// `engine.run_state`.
    fn run_state(&self) -> Arc<RunScopedState>;
    /// `engine.total_usage`.
    fn total_usage(&self) -> TokenUsage;
    /// `engine.turn_id()` (`:2713`).
    fn turn_id(&self) -> String;
    /// `engine.new_tool_call_id()` (`:4717`).
    fn new_tool_call_id(&self) -> String;
    /// `engine.prompt_text(name, /, **context)` (`:2383`).
    fn prompt_text(
        &self,
        cx: &CallCx,
        name: &str,
        context: Map<String, Value>,
    ) -> Result<String, PortError>;
    /// `engine.effective_model_name` (`:4327`).
    fn effective_model_name(&self) -> String;
    /// `engine.effective_reasoning_effort` (`:4339`).
    fn effective_reasoning_effort(&self) -> String;
    /// `engine.effective_tool_policy()` (`:2460`).
    fn effective_tool_policy(&self, cx: &CallCx) -> Result<ToolVisibilityPolicy, PortError>;
    /// `engine.effective_subagent_tool_allowlist()` (`:2555`).
    fn effective_subagent_tool_allowlist(&self) -> Option<Vec<String>>;
    /// `engine.latest_user_message()` (`:4320`).
    fn latest_user_message(&self) -> Option<Message>;
    /// `engine._current_turn_task is not None`: a drive is running
    /// (`runtime/context/session_compaction.py:941`).
    fn drive_active(&self) -> bool;
    /// `await engine.replace_history(messages, *, reason)` (`:4519`).
    fn replace_history<'a>(
        &'a self,
        cx: &CallCx,
        messages: HistorySnapshot,
        reason: &str,
    ) -> PortFuture<'a, TurnEvent>;
    /// The private state the modules keep on the engine.
    fn slots(&self) -> &EngineSlots;
}

/// The state one module keeps on the engine: created with `Default` the
/// first time it is reached.
pub trait EngineSlot: Any + Send + Default {}

impl<T: Any + Send + Default> EngineSlot for T {}

/// One value of each module's [`EngineSlot`] type, under the engine's lock
/// level.
pub struct EngineSlots {
    slots: LevelLock<HashMap<TypeId, Box<dyn Any + Send>>>,
}

impl Default for EngineSlots {
    fn default() -> Self {
        Self::new()
    }
}

impl EngineSlots {
    /// One default value of each slot.
    pub fn new() -> Self {
        Self {
            slots: LevelLock::new(Level::Engine, HashMap::new()),
        }
    }

    /// Run `f` on the module's state. `cx` is borrowed mutably for the
    /// call, so no port can be called inside `f`.
    pub fn with<S: EngineSlot, R>(&self, cx: &mut CallCx, f: impl FnOnce(&mut S) -> R) -> R {
        let _ = cx;
        self.with_unwitnessed(f)
    }

    /// [`with`](Self::with) for the host's side, which reads and writes an
    /// attribute and calls no port of the turn.
    pub fn with_unwitnessed<S: EngineSlot, R>(&self, f: impl FnOnce(&mut S) -> R) -> R {
        self.slots.with(|map| {
            let slot = map
                .entry(TypeId::of::<S>())
                .or_insert_with(|| Box::new(S::default()));
            f(slot
                .downcast_mut::<S>()
                .expect("a slot holds the type it is keyed by"))
        })
    }

    /// Forget every module's state (`rearm`).
    pub fn clear(&self) {
        self.slots.with(HashMap::clear);
    }
}
