// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A compaction pass of the context manager, with a tier made to fail.
//!
//! The reference's tests patch `protocore.runtime.context.manager.run_*` to
//! make a tier raise; the native manager calls the crate's tiers directly,
//! so these tests put a failing tier in through `ContextManager::with_tiers`
//! and assert what the reference's tests assert (`test_compaction_retry_budget.py`,
//! `test_context_manager.py`, the manager's half of
//! `test_query_hardening.py`'s exhaustion tests). Then the summariser of a
//! pass: its deadline comes from `LoopConstants` and a batch of units is
//! summarised side by side, at most `compaction_summariser_parallelism` at a
//! time.

#[path = "ctx/mod.rs"]
mod ctx;

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::time::Duration;

use futures::future::BoxFuture;
use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::types::{
    COMPACTION_SUMMARY_METADATA_KEY, Message, MessageRole, SESSION_HISTORY_SEED_METADATA_KEY,
    StopReason,
};
use protocore::exec::cancel::Detach;
use protocore::exec::clock::TokioTimer;
use protocore::ports::contract::{LLMRequest, LLMResponse};
use protocore::ports::llm::{LlmProvider, ProviderStream};
use protocore::ports::{CallCx, PortError, PortFuture, native};
use protocore::runtime::context::compaction::{
    CompactionError, CompactionHistory, CompactionModel, CompactionState, FloorOptions,
    FloorResult, FoldOptions, Tier1Options, Tier1Result, Tier2Options, Tier2Result, Tier3Result,
};
use protocore::runtime::context::ledger::Ledger;
use protocore::runtime::context::manager::{
    ContextManager, NativeTiers, PassError, PassRequest, PassTiers, TierArgs, TierFailure,
};
use protocore::tests_support::adapters::{InMemoryBlobStore, InMemoryLLMProvider};
use serde_json::{Value, json};

// ---- the providers ------------------------------------------------------------

struct Spawn;

impl Detach for Spawn {
    fn detach(&self, work: BoxFuture<'static, ()>) {
        tokio::spawn(work);
    }
}

fn runtime_error(message: &str) -> PortError {
    PortError::exception(
        [
            "builtins.RuntimeError",
            "builtins.Exception",
            "builtins.BaseException",
        ],
        message,
    )
}

/// A summariser that fails every call while `failing`, answers otherwise;
/// each call takes `delay` and the most calls in flight at once is kept.
struct Summariser {
    inner: InMemoryLLMProvider,
    failing: std::sync::atomic::AtomicBool,
    silent: bool,
    delay: Duration,
    calls: AtomicUsize,
    in_flight: AtomicI64,
    most: AtomicI64,
}

impl Summariser {
    fn new() -> Self {
        Self {
            inner: InMemoryLLMProvider::new(),
            failing: false.into(),
            silent: false,
            delay: Duration::ZERO,
            calls: AtomicUsize::new(0),
            in_flight: AtomicI64::new(0),
            most: AtomicI64::new(0),
        }
    }

    fn failing() -> Self {
        let s = Self::new();
        s.failing.store(true, Ordering::SeqCst);
        s
    }
}

impl LlmProvider for Summariser {
    fn stream_with_tools<'a>(
        &'a self,
        _: &CallCx,
        _: LLMRequest,
    ) -> PortFuture<'a, ProviderStream> {
        unreachable!()
    }

    fn complete_structured<'a>(
        &'a self,
        _: &CallCx,
        _: LLMRequest,
        _: serde_json::Map<String, Value>,
    ) -> PortFuture<'a, LLMResponse> {
        unreachable!()
    }

    fn complete_text<'a>(
        &'a self,
        cx: &CallCx,
        request: LLMRequest,
    ) -> PortFuture<'a, LLMResponse> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let failing = self.failing.load(Ordering::SeqCst);
        // The in-memory provider answers at once; its reply is taken now.
        let reply = (!failing).then(|| {
            self.inner
                .queue_response("## Progress\ncondensed", StopReason::EndTurn, 0, 0);
            LlmProvider::complete_text(&self.inner, cx, request)
        });
        native(async move {
            if self.silent {
                futures::future::pending::<()>().await;
            }
            let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            self.most.fetch_max(now, Ordering::SeqCst);
            if !self.delay.is_zero() {
                tokio::time::sleep(self.delay).await;
            }
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
            match reply {
                Some(reply) => reply.await,
                None => Err(runtime_error("summariser unavailable")),
            }
        })
    }

    fn count_tokens(&self, _: &CallCx, _: &str, _: Option<&str>) -> Result<i64, PortError> {
        unreachable!()
    }
}

// ---- tiers made to fail -------------------------------------------------------

#[derive(Clone, Copy, Default)]
struct Raising {
    tier1: bool,
    tier2: bool,
    fold: bool,
    floor: bool,
}

/// The crate's tiers, with the ones named in `raising` replaced by a tier
/// that raises.
struct Failing(Raising);

fn raised<T: Send + 'static>(
    message: &'static str,
) -> BoxFuture<'static, Result<T, CompactionError>> {
    Box::pin(async move { Err(CompactionError::Port(runtime_error(message))) })
}

impl PassTiers for Failing {
    fn tier1<'a>(
        &'a self,
        args: &'a TierArgs<'a>,
        history: &'a mut CompactionHistory,
        threshold: i64,
        options: &'a Tier1Options,
        ledger: Option<&'a mut Ledger>,
    ) -> BoxFuture<'a, Result<Tier1Result, CompactionError>> {
        if self.0.tier1 {
            return raised("blob store unavailable");
        }
        NativeTiers.tier1(args, history, threshold, options, ledger)
    }

    fn tier2<'a>(
        &'a self,
        args: &'a TierArgs<'a>,
        history: &'a mut CompactionHistory,
        model: &'a CompactionModel,
        state: &'a mut CompactionState,
        options: &'a Tier2Options,
        ledger: Option<&'a mut Ledger>,
    ) -> BoxFuture<'a, Result<Tier2Result, CompactionError>> {
        if self.0.tier2 {
            return raised("summariser pool gone");
        }
        NativeTiers.tier2(args, history, model, state, options, ledger)
    }

    fn fold<'a>(
        &'a self,
        args: &'a TierArgs<'a>,
        history: &'a mut CompactionHistory,
        model: &'a CompactionModel,
        state: &'a mut CompactionState,
        options: &'a FoldOptions,
        ledger: Option<&'a mut Ledger>,
    ) -> BoxFuture<'a, Result<Tier3Result, CompactionError>> {
        if self.0.fold {
            return raised("the fold could not be built");
        }
        NativeTiers.fold(args, history, model, state, options, ledger)
    }

    fn floor<'a>(
        &'a self,
        args: &'a TierArgs<'a>,
        history: &'a mut CompactionHistory,
        free_target_tokens: i64,
        options: &'a FloorOptions,
        ledger: Option<&'a mut Ledger>,
    ) -> BoxFuture<'a, Result<FloorResult, CompactionError>> {
        if self.0.floor {
            return raised("floor unavailable");
        }
        NativeTiers.floor(args, history, free_target_tokens, options, ledger)
    }
}

// ---- fixtures -----------------------------------------------------------------

fn rc(overrides: Value) -> Arc<LoopConstants> {
    let mut base = serde_json::to_value(LoopConstants::default()).unwrap();
    for (k, v) in overrides.as_object().unwrap() {
        base[k] = v.clone();
    }
    Arc::new(serde_json::from_value(base).unwrap())
}

fn text(role: MessageRole, body: impl Into<String>) -> Message {
    Message::text_message(role, body)
}

fn seeded(mut message: Message) -> Message {
    message
        .metadata
        .insert(SESSION_HISTORY_SEED_METADATA_KEY.into(), Value::Bool(true));
    message
}

/// Turns seeded from earlier runs, then the current task
/// (`_seeded_history`); `seed = false` leaves the tags off
/// (`_current_run_history`).
fn session_history(seed: bool) -> CompactionHistory {
    let tag = |m: Message| if seed { seeded(m) } else { m };
    vec![
        tag(text(MessageRole::User, "prior task ".repeat(1_200))),
        tag(text(MessageRole::Assistant, "prior answer ".repeat(1_200))),
        tag(text(MessageRole::Assistant, "ok")),
        tag(text(MessageRole::User, "another prior task ".repeat(1_200))),
        tag(text(
            MessageRole::Assistant,
            "prior answer two ".repeat(1_200),
        )),
        text(MessageRole::User, "CURRENT TASK VERBATIM"),
    ]
    .into_iter()
    .map(Arc::new)
    .collect()
}

/// Nothing any tier may remove (`_at_floor`).
fn at_floor() -> CompactionHistory {
    vec![
        Arc::new(text(MessageRole::User, "THE TASK ".repeat(50))),
        Arc::new(text(MessageRole::Assistant, "working on it")),
    ]
}

/// Old summaries and operator turns (`_foldable_history`).
fn foldable_history() -> CompactionHistory {
    let mut out = vec![text(MessageRole::User, "the task")];
    for index in 0..10 {
        let mut summary = text(
            MessageRole::User,
            format!(
                "<compacted-turn id='k{index}'>summary {index} {}</compacted-turn>",
                "w ".repeat(60)
            ),
        );
        summary
            .metadata
            .insert(COMPACTION_SUMMARY_METADATA_KEY.into(), Value::Bool(true));
        out.push(summary);
    }
    out.push(text(MessageRole::Assistant, "tail"));
    out.push(text(MessageRole::User, "recent"));
    out.into_iter().map(Arc::new).collect()
}

fn manager(rc: Arc<LoopConstants>, llm: Arc<Summariser>, raising: Raising) -> ContextManager {
    ContextManager::new(
        rc,
        Arc::new(InMemoryBlobStore::new()),
        Some(llm),
        None,
        Default::default(),
    )
    .with_tiers(Arc::new(Failing(raising)))
}

fn model(llm: Arc<Summariser>) -> CompactionModel {
    CompactionModel {
        llm,
        deadline_for: None,
        model_name: "model".into(),
        observability: None,
        record_request: None,
        prompts: None,
        timer: Arc::new(TokioTimer::new()),
        detach: Arc::new(Spawn),
    }
}

struct Run {
    cx: CallCx,
    _drive: Box<dyn std::any::Any>,
    model: CompactionModel,
}

fn run(llm: Arc<Summariser>) -> Run {
    let (cx, drive) = ctx::harness::cx_with(llm.clone(), Arc::new(InMemoryBlobStore::new()));
    Run {
        cx,
        _drive: drive,
        model: model(llm),
    }
}

async fn force(
    mgr: &ContextManager,
    run: &Run,
    history: &mut CompactionHistory,
    state: &mut CompactionState,
    reactive: bool,
) -> Result<protocore::runtime::context::compaction::CompactionAttempt, PassError> {
    let request = PassRequest {
        reactive,
        ..PassRequest::new("tenant")
    };
    mgr.force_compaction(&run.cx, history, state, Some(&run.model), &request)
        .await
}

// ---- the reference's patched tests --------------------------------------------

/// `test_compaction_retry_budget.py::test_a_reactive_pass_at_its_floor_that_keeps_failing_still_exhausts_after_the_bound`.
#[tokio::test]
async fn a_reactive_pass_at_its_floor_that_keeps_failing_still_exhausts_after_the_bound() {
    let constants = rc(json!({"model_context_window": 65_536, "compaction_failed_max_retries": 2}));
    let llm = Arc::new(Summariser::new());
    let mgr = manager(
        constants,
        llm.clone(),
        Raising {
            tier1: true,
            ..Raising::default()
        },
    );
    let run = run(llm);
    let mut history = at_floor();
    let mut state = CompactionState::default();
    for expected in [1, 2] {
        force(&mgr, &run, &mut history, &mut state, true)
            .await
            .unwrap();
        assert_eq!(state.reactive_retry_count, expected);
    }
    match force(&mgr, &run, &mut history, &mut state, true).await {
        Err(PassError::Exhausted { message, cause }) => {
            assert!(message.contains("reactive"), "{message}");
            assert!(matches!(cause, Some(TierFailure::Port(_))));
        }
        other => panic!("expected exhaustion, got {other:?}"),
    }
}

/// `test_compaction_retry_budget.py::test_proactive_failures_do_not_spend_the_reactive_budget`.
#[tokio::test]
async fn proactive_failures_do_not_spend_the_reactive_budget() {
    let constants = rc(json!({"model_context_window": 65_536, "compaction_failed_max_retries": 2}));
    let llm = Arc::new(Summariser::new());
    let mgr = manager(
        constants.clone(),
        llm.clone(),
        Raising {
            tier1: true,
            ..Raising::default()
        },
    );
    let run = run(llm.clone());
    let mut history = at_floor();
    let mut state = CompactionState::default();
    for expected in [1, 2] {
        force(&mgr, &run, &mut history, &mut state, false)
            .await
            .unwrap();
        assert_eq!(state.retry_count, expected);
    }
    assert_eq!(state.reactive_retry_count, 0);
    force(&mgr, &run, &mut history, &mut state, true)
        .await
        .unwrap();
    assert_eq!(state.reactive_retry_count, 1);
    assert_eq!(state.retry_count, 2);

    // The patch undone: the crate's own tiers.
    let healthy = manager(constants, llm, Raising::default());
    let mut current = session_history(false);
    let attempt = force(&healthy, &run, &mut current, &mut state, true)
        .await
        .unwrap();
    assert!(attempt.tokens_after < attempt.tokens_before);
    assert_eq!((state.retry_count, state.reactive_retry_count), (0, 0));
}

/// `test_compaction_retry_budget.py::test_a_pass_whose_tiers_all_fail_is_charged_once`.
#[tokio::test]
async fn a_pass_whose_tiers_all_fail_is_charged_once() {
    let constants = rc(json!({"model_context_window": 65_536}));
    let llm = Arc::new(Summariser::failing());
    let mgr = manager(
        constants,
        llm.clone(),
        Raising {
            tier1: true,
            floor: true,
            ..Raising::default()
        },
    );
    let run = run(llm.clone());
    let mut state = CompactionState::default();
    force(&mgr, &run, &mut session_history(false), &mut state, false)
        .await
        .unwrap();
    assert!(llm.calls.load(Ordering::SeqCst) > 0);
    assert_eq!(state.retry_count, 1);
}

/// `test_compaction_retry_budget.py::test_a_routine_pass_whose_summariser_raises_is_charged_once`.
#[tokio::test]
async fn a_routine_pass_whose_summariser_raises_is_charged_once() {
    let constants = rc(json!({"model_context_window": 65_536}));
    let llm = Arc::new(Summariser::new());
    let mgr = manager(
        constants,
        llm.clone(),
        Raising {
            tier2: true,
            floor: true,
            ..Raising::default()
        },
    );
    let run = run(llm);
    let mut state = CompactionState::default();
    mgr.run_compaction(
        &run.cx,
        &mut session_history(false),
        &mut state,
        Some(&run.model),
        &PassRequest::new("tenant"),
    )
    .await
    .unwrap();
    assert_eq!(state.retry_count, 1);
}

/// `test_context_manager.py::test_a_fold_that_raises_does_not_abort_the_pass`.
#[tokio::test]
async fn a_fold_that_raises_does_not_abort_the_pass() {
    let constants = rc(json!({
        "model_context_window": 1_024,
        "request_context_safety_tokens": 0,
        "compaction_keep_recent_turns": 2,
        "compaction_fold_min_messages": 4,
        "compaction_fold_min_tokens": 0,
        "compaction_fold_keep_operator_turns": 0,
    }));
    let llm = Arc::new(Summariser::new());
    let mgr = manager(
        constants,
        llm.clone(),
        Raising {
            fold: true,
            ..Raising::default()
        },
    );
    let run = run(llm);
    let mut state = CompactionState::default();
    let attempt = mgr
        .run_compaction(
            &run.cx,
            &mut foldable_history(),
            &mut state,
            Some(&run.model),
            &PassRequest::new("t1"),
        )
        .await
        .unwrap();
    let fold = attempt.tier3.expect("the fold ran");
    assert_eq!(fold.spans_folded, 0);
    assert_eq!(fold.spans_attempted, 1);
    assert_eq!(state.retry_count, 1);
}

/// The manager's half of `test_query_hardening.py`'s exhaustion tests
/// (`test_force_compaction_exhaustion_raises`,
/// `test_an_exhausted_compaction_budget_hands_the_turn_back_to_the_cap_ladder`,
/// `test_proactive_exhaustion_suspends_proactive_compaction_instead_of_failing`):
/// with the floor out of the cascade and the summariser dead, a pass over
/// seeded history fails, is charged, and past the bound raises
/// `CompactionExhaustedError` chained to the floor's exception, for the
/// reactive and the proactive profile alike. What the engine does with the
/// error is the turn's.
#[tokio::test]
async fn with_the_floor_gone_and_the_summariser_dead_both_budgets_exhaust() {
    for reactive in [true, false] {
        let constants = rc(json!({
            "model_context_window": 65_536,
            "compaction_keep_recent_turns": 1,
            "compaction_failed_max_retries": 1,
        }));
        let llm = Arc::new(Summariser::failing());
        let mgr = manager(
            constants,
            llm.clone(),
            Raising {
                floor: true,
                ..Raising::default()
            },
        );
        let run = run(llm.clone());
        let mut history = if reactive {
            session_history(true)
        } else {
            session_history(false)
        };
        let mut state = CompactionState::default();
        force(&mgr, &run, &mut history, &mut state, reactive)
            .await
            .unwrap();
        let spent = if reactive {
            state.reactive_retry_count
        } else {
            state.retry_count
        };
        assert_eq!(spent, 1, "reactive={reactive}");
        match force(&mgr, &run, &mut history, &mut state, reactive).await {
            Err(PassError::Exhausted { cause, .. }) => match cause {
                Some(TierFailure::Port(e)) => {
                    assert_eq!(e.raised().message(), "floor unavailable")
                }
                other => panic!("cause {other:?}"),
            },
            other => panic!("expected exhaustion, got {other:?}"),
        }
        assert!(llm.calls.load(Ordering::SeqCst) > 0);
    }
}

// ---- the summariser of a pass -------------------------------------------------

/// A summariser that never answers is cut off by
/// `compaction_summary_timeout_seconds` on the pass's timer: the pass ends,
/// the floor takes over, and nothing is charged.
#[tokio::test(start_paused = true)]
async fn a_silent_summariser_times_out_on_the_constants_deadline() {
    let constants = rc(json!({
        "model_context_window": 16_384,
        "compaction_keep_recent_turns": 1,
        "compaction_summary_timeout_seconds": 7.0,
    }));
    let mut silent = Summariser::new();
    silent.silent = true;
    let llm = Arc::new(silent);
    let mgr = manager(constants, llm.clone(), Raising::default());
    let run = run(llm.clone());
    let mut state = CompactionState::default();
    let started = tokio::time::Instant::now();
    let attempt = mgr
        .run_compaction(
            &run.cx,
            &mut session_history(false),
            &mut state,
            Some(&run.model),
            &PassRequest::new("tenant"),
        )
        .await
        .unwrap();
    let tier2 = attempt.tier2.expect("the summariser was asked");
    assert!(tier2.units_attempted > 0);
    assert_eq!(tier2.failures.get("timeout"), Some(&tier2.units_attempted));
    assert!(attempt.floor.is_some_and(|f| f.messages_dropped > 0));
    assert_eq!(state.retry_count, 0);
    // One batch: every unit waited side by side for the one deadline.
    assert_eq!(started.elapsed(), Duration::from_secs(7));
}

/// The units of a batch are summarised side by side, at most
/// `compaction_summariser_parallelism` at once, as the reference's `gather`
/// of one batch runs them.
#[tokio::test(start_paused = true)]
async fn a_batch_of_units_is_summarised_in_parallel_up_to_the_bound() {
    for parallelism in [1i64, 2, 3] {
        let constants = rc(json!({
            "model_context_window": 65_536,
            "compaction_keep_recent_turns": 1,
            "compaction_summariser_parallelism": parallelism,
            "compaction_summary_min_unit_tokens": 10,
            "compaction_summary_group_max_tokens": 0,
        }));
        let mut slow = Summariser::new();
        slow.delay = Duration::from_secs(1);
        let llm = Arc::new(slow);
        let mgr = manager(constants, llm.clone(), Raising::default());
        let run = run(llm.clone());
        let mut history: CompactionHistory = vec![Arc::new(text(MessageRole::User, "the task"))];
        for i in 0..6 {
            history.push(Arc::new(text(
                MessageRole::Assistant,
                format!("step {i} ").repeat(2_000),
            )));
            history.push(Arc::new(text(MessageRole::User, format!("go on {i}"))));
        }
        let mut state = CompactionState::default();
        let started = tokio::time::Instant::now();
        let attempt = force(&mgr, &run, &mut history, &mut state, false)
            .await
            .unwrap();
        let attempted = attempt.tier2.expect("tier 2 ran").units_attempted;
        assert!(attempted >= 3, "units attempted: {attempted}");
        let most = llm.most.load(Ordering::SeqCst);
        assert_eq!(
            most,
            parallelism.min(attempted),
            "parallelism {parallelism}"
        );
        let batches = (attempted + parallelism - 1) / parallelism;
        assert_eq!(
            started.elapsed(),
            Duration::from_secs(batches as u64),
            "parallelism {parallelism}"
        );
    }
}

/// The crate's tiers, with a fold whose part the wheel has not built.
struct UnbuiltFold;

impl PassTiers for UnbuiltFold {
    fn tier1<'a>(
        &'a self,
        args: &'a TierArgs<'a>,
        history: &'a mut CompactionHistory,
        threshold: i64,
        options: &'a Tier1Options,
        ledger: Option<&'a mut Ledger>,
    ) -> BoxFuture<'a, Result<Tier1Result, CompactionError>> {
        NativeTiers.tier1(args, history, threshold, options, ledger)
    }

    fn tier2<'a>(
        &'a self,
        args: &'a TierArgs<'a>,
        history: &'a mut CompactionHistory,
        model: &'a CompactionModel,
        state: &'a mut CompactionState,
        options: &'a Tier2Options,
        ledger: Option<&'a mut Ledger>,
    ) -> BoxFuture<'a, Result<Tier2Result, CompactionError>> {
        NativeTiers.tier2(args, history, model, state, options, ledger)
    }

    fn fold<'a>(
        &'a self,
        _: &'a TierArgs<'a>,
        _: &'a mut CompactionHistory,
        _: &'a CompactionModel,
        _: &'a mut CompactionState,
        _: &'a FoldOptions,
        _: Option<&'a mut Ledger>,
    ) -> BoxFuture<'a, Result<Tier3Result, CompactionError>> {
        Box::pin(async {
            Err(CompactionError::Port(
                protocore::runtime::query_engine::unbuilt_port_error("context-manager", "a fold"),
            ))
        })
    }

    fn floor<'a>(
        &'a self,
        args: &'a TierArgs<'a>,
        history: &'a mut CompactionHistory,
        free_target_tokens: i64,
        options: &'a FloorOptions,
        ledger: Option<&'a mut Ledger>,
    ) -> BoxFuture<'a, Result<FloorResult, CompactionError>> {
        NativeTiers.floor(args, history, free_target_tokens, options, ledger)
    }
}

/// A tier part not built is not a tier that failed: `except Exception`
/// does not take its `UnbuiltError`, so the pass ends with it and charges
/// nothing.
#[tokio::test]
async fn a_fold_part_not_built_ends_the_pass_with_unbuilt() {
    let constants = rc(json!({
        "model_context_window": 1_024,
        "request_context_safety_tokens": 0,
        "compaction_keep_recent_turns": 2,
        "compaction_fold_min_messages": 4,
        "compaction_fold_min_tokens": 0,
        "compaction_fold_keep_operator_turns": 0,
    }));
    let llm = Arc::new(Summariser::new());
    let mgr = ContextManager::new(
        constants,
        Arc::new(InMemoryBlobStore::new()),
        Some(llm.clone()),
        None,
        Default::default(),
    )
    .with_tiers(Arc::new(UnbuiltFold));
    let run = run(llm);
    let mut state = CompactionState::default();
    let ended = mgr
        .run_compaction(
            &run.cx,
            &mut foldable_history(),
            &mut state,
            Some(&run.model),
            &PassRequest::new("t1"),
        )
        .await;
    match ended {
        Err(PassError::Port(error)) => assert!(error.is_unbuilt(), "{error:?}"),
        other => panic!("expected the UnbuiltError, got {other:?}"),
    }
    assert_eq!(state.retry_count, 0);
}

/// `context_frame` is `build_context` without the lists it was handed: the
/// sections, the language and the budgets are the bundle's.
#[test]
fn the_frame_of_a_context_is_the_bundle_without_its_lists() {
    use protocore::contracts::types::{ContentBlock, Message, MessageRole, TextBlock};
    let mgr = ContextManager::new(
        rc(json!({"model_context_window": 4_096})),
        Arc::new(InMemoryBlobStore::new()),
        None,
        None,
        Default::default(),
    );
    let said = |role, text: &str| {
        Arc::new(Message::new(
            role,
            vec![ContentBlock::Text(TextBlock::new(text))],
        ))
    };
    let sections = vec!["You are an agent.".to_string(), "Be brief.".to_string()];
    for (history, index) in [
        (vec![], ""),
        (
            vec![said(MessageRole::User, "hello there")],
            "## Skills\n- one",
        ),
        (
            vec![
                said(MessageRole::User, "hello"),
                said(MessageRole::User, "привет, расскажи про проект подробнее"),
            ],
            "",
        ),
    ] {
        let bundle = mgr.build_context(&history, &[], &[], &sections, index);
        let frame = mgr.context_frame(history.last().map(|m| m.as_ref()), &[], &sections, index);
        assert_eq!(frame.system_prompt_sections, bundle.system_prompt_sections);
        assert_eq!(frame.active_language, bundle.active_language);
        assert_eq!(
            serde_json::to_value(&frame.budgets).unwrap(),
            serde_json::to_value(&bundle.budgets).unwrap()
        );
        assert_eq!(bundle.messages.len(), history.len());
    }
}
