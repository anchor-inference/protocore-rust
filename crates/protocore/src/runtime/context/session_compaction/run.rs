// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `_guard`, `_Run`, `compact_session` and `commit_session_compaction`
//! (`session_compaction.py:647-943`).
//!
//! The calls to the host a compaction makes - the summariser, the progress
//! report, the cancel event, the pause between tries - are awaited through
//! cancellable awaits of the drive, so the drive's cancellation reaches the
//! host's call. The parts of a long history are the branches of one
//! fail-fast `gather`, each a call of its own, at most `parallel_calls`
//! past the gate.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use serde_json::{Map, Value};
use tokio::sync::Semaphore;

use super::cancellable::{Cancellable, await_call};
use super::format::{FormatError, FormatValue, format_missing};
use super::{
    CHARS_PER_TOKEN, CompactionProgress, LOGGER, SESSION_COMPACTION_METADATA_KEY,
    SessionCompaction, SessionCompactionSettings, Summariser, SummaryInput, SummaryPrompts, joined,
    operator_passages, pack, render_for_summary, session_compaction_cut, split_transcript,
    validate_sections, with_base,
};
use crate::contracts::llm::{
    LLMObservabilityContext, LLMRequest, LLMResponse, LlmErrorKind, ProviderFailureReason,
    provider_failure_of,
};
use crate::contracts::runtime_constants::LoopConstants;
use crate::contracts::types::{
    COMPACTION_SUMMARY_METADATA_KEY, ContentBlock, Message, MessageRole,
    OPERATOR_WORDS_METADATA_KEY, TextBlock,
};
use crate::exec::cancel::{
    CancelSignal, Cancelled, Detach, Interruptible, IsCancelled, cancellable,
};
use crate::exec::clock::Timer;
use crate::exec::join::{GatherError, gather_fail_fast};
use crate::exec::lock::{Level, LevelLock};
use crate::exec::timeout::{Timed, TimeoutTask, timeout_task};
use crate::ports::drive::CallCx;
use crate::ports::engine_view::EngineView;
use crate::ports::history::HistorySnapshot;
use crate::ports::{PortError, PortFuture};
use crate::runtime::context::compaction::units::wrap_compaction_summary;
use crate::runtime::context::ledger::is_ledger;
use crate::runtime::events::TurnEvent;
use crate::runtime::loop_strategies::llm_error_of;
use crate::runtime::query::request::{RequestArgs, build_llm_request};
use crate::runtime::skill_index::py_strip;

const LLM_ERROR: &str = "protocore.contracts.llm.LLMError";
const LLM_RATE_LIMIT_ERROR: &str = "protocore.contracts.llm.LLMRateLimitError";
const TIMEOUT_ERROR: &str = "builtins.TimeoutError";
const TIMEOUT_CHAIN: [&str; 4] = [
    "builtins.TimeoutError",
    "builtins.OSError",
    "builtins.Exception",
    "builtins.BaseException",
];

// ---- what a compaction raises ------------------------------------------------------------

/// What [`compact_session`] raises.
#[derive(Debug, thiserror::Error)]
pub enum SessionCompactionError {
    /// `NothingToCompact`, a `ValueError`.
    #[error("{0}")]
    NothingToCompact(String),
    /// `SessionCompactionCancelled`.
    #[error("{0}")]
    Cancelled(String),
    /// `SessionCompactionFailed`: no summariser of the ladder produced a
    /// summary; one entry per rung.
    #[error("no summariser could summarise the history: {}", .0.join("; "))]
    Failed(Vec<String>),
    /// `SummaryEmptyError`: a summariser answered with no text.
    #[error("{0}")]
    Empty(String),
    /// A `ValueError` of the call itself (`compact_session needs at least one
    /// summariser`).
    #[error("{0}")]
    Value(String),
    /// A prompt that does not format.
    #[error("{0}")]
    Format(FormatError),
    /// An exception of a call into the host, or the drive's cancellation.
    #[error(transparent)]
    Port(PortError),
}

impl From<PortError> for SessionCompactionError {
    fn from(error: PortError) -> Self {
        SessionCompactionError::Port(error)
    }
}

impl From<FormatError> for SessionCompactionError {
    fn from(error: FormatError) -> Self {
        SessionCompactionError::Format(error)
    }
}

impl From<Cancelled> for SessionCompactionError {
    fn from(_: Cancelled) -> Self {
        SessionCompactionError::Port(PortError::cancelled())
    }
}

impl IsCancelled for SessionCompactionError {
    fn is_cancelled(&self) -> bool {
        matches!(self, SessionCompactionError::Port(PortError::Cancelled(_)))
    }
}

type Outcome<T> = Result<T, SessionCompactionError>;

// ---- the host's side of a call ---------------------------------------------------------------

/// `asyncio.Event` as the compaction reads it: set to cancel.
pub trait CancelFlag: Send + Sync {
    /// `cancel.is_set()`.
    fn is_set(&self, cx: &CallCx) -> Result<bool, PortError>;
    /// `await cancel.wait()`.
    fn wait<'a>(&'a self, cx: &CallCx) -> PortFuture<'a, ()>;
}

/// `progress(update)`.
pub type ProgressFn =
    Arc<dyn Fn(&CallCx, CompactionProgress) -> PortFuture<'static, ()> + Send + Sync>;

/// `render(messages) -> SummaryInput`.
pub type RenderFn =
    Arc<dyn Fn(&CallCx, &[Arc<Message>]) -> Result<SummaryInput, PortError> + Send + Sync>;

/// `decorate(text, messages) -> str`.
pub type DecorateFn =
    Arc<dyn Fn(&CallCx, &str, &[Arc<Message>]) -> Result<String, PortError> + Send + Sync>;

/// `sleep(seconds)`.
pub type SleepFn = Arc<dyn Fn(&CallCx, f64) -> PortFuture<'static, ()> + Send + Sync>;

/// The arguments of [`compact_session`] beside the history.
#[derive(Clone)]
#[non_exhaustive]
pub struct CompactArgs {
    /// The summariser ladder, tried in order.
    pub summarisers: Vec<Summariser>,
    /// How many recent messages stay outside the summary.
    pub keep_recent_messages: i64,
    /// How many recent tokens stay outside the summary.
    pub keep_recent_tokens: i64,
    /// The caller's instructions for the summary.
    pub instructions: String,
    /// The language it is written in.
    pub language: String,
    /// The context window the summary must fit.
    pub window: i64,
    /// The request texts; `None` is the bundled ones.
    pub prompts: Option<SummaryPrompts>,
    /// The tunables; `None` is the defaults.
    pub settings: Option<SessionCompactionSettings>,
    /// How a message is rendered into the transcript; `None` is the default.
    pub render: Option<RenderFn>,
    /// What decorates the summary message; `None` is nothing.
    pub decorate: Option<DecorateFn>,
    /// Correlation metadata of the calls.
    pub observability: Option<LLMObservabilityContext>,
    /// What hears each step, for a host that shows it.
    pub progress: Option<ProgressFn>,
    /// What stops the compaction early.
    pub cancel: Option<Arc<dyn CancelFlag>>,
    /// Why it runs.
    pub reason: String,
    /// The run's constants, when the summary obeys them.
    pub rc: Option<Arc<LoopConstants>>,
    /// `None` is `asyncio.sleep` on `timer`.
    pub sleep: Option<SleepFn>,
    /// The loop's clock: the call deadlines, and the default pause.
    pub timer: Arc<dyn Timer>,
    /// Where the parts of a batch go when one of them raised.
    pub detach: Arc<dyn Detach>,
}

impl CompactArgs {
    /// `compact_session(history, summarisers=...)` with every default.
    pub fn new(
        summarisers: Vec<Summariser>,
        timer: Arc<dyn Timer>,
        detach: Arc<dyn Detach>,
    ) -> Self {
        Self {
            summarisers,
            keep_recent_messages: 0,
            keep_recent_tokens: 0,
            instructions: String::new(),
            language: "the language of the conversation".to_string(),
            window: 0,
            prompts: None,
            settings: None,
            render: None,
            decorate: None,
            observability: None,
            progress: None,
            cancel: None,
            reason: "session".to_string(),
            rc: None,
            sleep: None,
            timer,
            detach,
        }
    }
}

// ---- _guard -------------------------------------------------------------------------------------

/// A call raced against the cancel event (`_guard`, `:647`).
struct Guard<'a, T> {
    task: PortFuture<'a, T>,
    waiter: PortFuture<'a, ()>,
    outcome: Option<Result<T, PortError>>,
    waiter_ended: bool,
    /// The event was set while the call ran.
    cancel_set: bool,
    /// The drive's cancellation reached the race.
    interrupted: bool,
}

impl<T> Unpin for Guard<'_, T> {}

impl<T> Future for Guard<'_, T> {
    type Output = Outcome<T>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = &mut *self;
        loop {
            let mut again = false;
            if this.outcome.is_none()
                && let Poll::Ready(out) = this.task.as_mut().poll(cx)
            {
                this.outcome = Some(out);
                if !this.waiter_ended && !this.interrupted {
                    // `waiter.cancel()` when the call finished first.
                    this.waiter.as_mut().interrupt();
                    again = true;
                }
            }
            if !this.waiter_ended
                && let Poll::Ready(ended) = this.waiter.as_mut().poll(cx)
            {
                this.waiter_ended = true;
                if this.outcome.is_none() && !this.interrupted && ended.is_ok() {
                    // The event was set: `task.cancel()`, awaited, whatever
                    // it ends with.
                    this.cancel_set = true;
                    this.task.as_mut().interrupt();
                    again = true;
                }
            }
            if this.outcome.is_some() && this.waiter_ended {
                let outcome = this.outcome.take().expect("checked above");
                if this.interrupted {
                    return Poll::Ready(Err(PortError::cancelled().into()));
                }
                if this.cancel_set {
                    return Poll::Ready(Err(SessionCompactionError::Cancelled(
                        "cancelled during a summariser call".to_string(),
                    )));
                }
                return Poll::Ready(outcome.map_err(Into::into));
            }
            if !again {
                return Poll::Pending;
            }
        }
    }
}

impl<T> Interruptible for Guard<'_, T> {
    fn interrupt(mut self: Pin<&mut Self>) {
        let this = &mut *self;
        this.interrupted = true;
        if this.outcome.is_none() {
            this.task.as_mut().interrupt();
        }
        if !this.waiter_ended {
            this.waiter.as_mut().interrupt();
        }
    }
}

/// `_guard(make, cancel)`: await what `make` starts unless the cancel event
/// is set first; then it is cancelled and nothing is returned.
async fn guard<'a, T>(
    cx: &'a CallCx,
    sig: &CancelSignal,
    cancel: Option<&'a Arc<dyn CancelFlag>>,
    make: impl FnOnce() -> PortFuture<'a, T>,
) -> Outcome<T> {
    let Some(flag) = cancel else {
        return await_call(sig, make()).await?.map_err(Into::into);
    };
    if flag.is_set(cx)? {
        return Err(SessionCompactionError::Cancelled(
            "cancelled before the call".to_string(),
        ));
    }
    await_call(
        sig,
        Guard {
            task: make(),
            waiter: flag.wait(cx),
            outcome: None,
            waiter_ended: false,
            cancel_set: false,
            interrupted: false,
        },
    )
    .await?
}

/// `_guard(make, cancel)` as a call of its own: the call `make` starts runs
/// to its end unless the event is set first. A cancellation of the caller
/// drops the future, and the call with it.
pub async fn guard_call<T: Send + 'static>(
    cx: &CallCx,
    cancel: Option<Arc<dyn CancelFlag>>,
    make: impl FnOnce() -> PortFuture<'static, T> + Send,
) -> Result<T, SessionCompactionError> {
    let sig = CancelSignal::new();
    let started = move || -> PortFuture<'_, T> { make() };
    guard(cx, &sig, cancel.as_ref(), started).await
}

/// `asyncio.wait_for(call, timeout)`.
struct TimedCall<'a, T> {
    inner: Pin<Box<TimeoutTask<PortFuture<'a, T>>>>,
}

impl<T> Future for TimedCall<'_, T> {
    type Output = Result<T, PortError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        match self.inner.as_mut().poll(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Timed::Done(result)) => Poll::Ready(result),
            Poll::Ready(Timed::Elapsed) => {
                Poll::Ready(Err(PortError::exception(TIMEOUT_CHAIN, "")))
            }
        }
    }
}

impl<T> Interruptible for TimedCall<'_, T> {
    fn interrupt(mut self: Pin<&mut Self>) {
        self.inner.as_mut().interrupt();
    }
}

/// A seconds count as a wait: `None` for no deadline (a value no clock can
/// reach), a zero wait for a NaN or a negative number.
fn wait_of(seconds: f64) -> Option<Duration> {
    if seconds.is_nan() {
        return Some(Duration::ZERO);
    }
    Duration::try_from_secs_f64(seconds.max(0.0)).ok()
}

fn timed<'a, T: 'a>(timer: &dyn Timer, seconds: f64, call: PortFuture<'a, T>) -> PortFuture<'a, T> {
    match wait_of(seconds) {
        None => call,
        Some(delay) => Box::pin(TimedCall {
            inner: Box::pin(timeout_task(timer, delay, call)),
        }),
    }
}

// ---- _Run ----------------------------------------------------------------------------------------

/// One compaction's fixed inputs, shared by every call it makes.
struct Run {
    settings: SessionCompactionSettings,
    prompts: SummaryPrompts,
    language: String,
    focus: String,
    observability: Option<LLMObservabilityContext>,
    progress: Option<ProgressFn>,
    cancel: Option<Arc<dyn CancelFlag>>,
    sleep: SleepFn,
    timer: Arc<dyn Timer>,
    detach: Arc<dyn Detach>,
    parts: AtomicI64,
    merge_rounds: AtomicI64,
    section_problem: LevelLock<String>,
    done: AtomicI64,
}

/// What one `call` asks: the instruction, the material, the word budget and
/// whether the sections are held to.
#[derive(Clone, Copy)]
struct Ask<'a> {
    prompt: &'a str,
    body: &'a str,
    words: i64,
    strict: bool,
}

fn log_seconds(seconds: f64) -> String {
    format!("{seconds:.0}")
}

impl Run {
    /// `report(update)`.
    async fn report(
        &self,
        cx: &CallCx,
        sig: &CancelSignal,
        update: CompactionProgress,
    ) -> Outcome<()> {
        if let Some(progress) = &self.progress {
            await_call(sig, progress(cx, update)).await??;
        }
        Ok(())
    }

    /// `text(template, **fields)`: `str(value)` of every field, the language
    /// and the sections beside them.
    fn text(&self, template: &str, fields: &[(&str, String)]) -> Outcome<String> {
        let mut values: Vec<(&str, FormatValue<'_>)> = fields
            .iter()
            .map(|(key, value)| (*key, FormatValue::Str(value.as_str())))
            .collect();
        if !fields.iter().any(|(key, _)| *key == "language") {
            values.push(("language", FormatValue::Str(&self.language)));
        }
        let rules;
        if !fields.iter().any(|(key, _)| *key == "sections") {
            rules = self.prompts.rules()?;
            values.push(("sections", FormatValue::Str(&rules)));
        }
        Ok(format_missing(template, &values)?)
    }

    /// `request(summariser, request)`: one summariser call, asked again when
    /// it failed in a way that passes.
    async fn request(
        &self,
        cx: &CallCx,
        sig: &CancelSignal,
        summariser: &Summariser,
        request: &LLMRequest,
    ) -> Outcome<LLMResponse> {
        let timeout = self.settings.call_timeout_seconds;
        let mut pauses: Vec<Option<f64>> = self
            .settings
            .retry_pauses
            .iter()
            .map(|p| Some(*p))
            .collect();
        pauses.push(None);
        for pause in pauses {
            let ask = |seconds: f64| {
                guard(cx, sig, self.cancel.as_ref(), move || {
                    timed(
                        self.timer.as_ref(),
                        seconds,
                        summariser.provider.complete_text(cx, request.clone()),
                    )
                })
            };
            let outcome = match ask(timeout).await {
                Err(SessionCompactionError::Port(error @ PortError::Exception(_)))
                    if error.is_instance(TIMEOUT_ERROR) =>
                {
                    tracing::warn!(
                        target: LOGGER,
                        "session summariser {} gave no answer within {}s; one more try with {}s",
                        summariser.name(),
                        log_seconds(timeout),
                        log_seconds(2.0 * timeout)
                    );
                    ask(2.0 * timeout).await
                }
                other => other,
            };
            let error = match outcome {
                Ok(response) => return Ok(response),
                Err(SessionCompactionError::Port(error))
                    if matches!(error, PortError::Exception(_)) && error.is_instance(LLM_ERROR) =>
                {
                    error
                }
                Err(other) => return Err(other),
            };
            let llm = llm_error_of(&error);
            let verdict = llm.as_ref().and_then(provider_failure_of);
            let rate_limited = error.is_instance(LLM_RATE_LIMIT_ERROR)
                || matches!(&verdict, Some(v) if v.reason == ProviderFailureReason::RateLimit)
                || matches!(llm.as_ref().map(|e| e.kind), Some(LlmErrorKind::RateLimit));
            let retryable = match &verdict {
                Some(v) => v.retryable,
                None => llm.as_ref().is_some_and(|e| e.retryable),
            };
            let Some(pause) = pause else {
                return Err(error.into());
            };
            if rate_limited || !retryable {
                return Err(error.into());
            }
            tracing::warn!(
                target: LOGGER,
                "session summariser {} failed ({}); asking again in {}s",
                summariser.name(),
                error.raised().message(),
                log_seconds(pause)
            );
            await_call(sig, (self.sleep)(cx, pause)).await??;
        }
        unreachable!("the last pause is None")
    }

    /// `call(summariser, prompt, body, words=, strict=)`.
    async fn call(
        &self,
        cx: &CallCx,
        sig: &CancelSignal,
        summariser: &Summariser,
        ask: Ask<'_>,
    ) -> Outcome<String> {
        let Ask {
            prompt,
            body,
            words,
            strict,
        } = ask;
        let mut candidate = String::new();
        let mut problem = String::new();
        let attempts = if strict && !self.prompts.sections.is_empty() {
            2
        } else {
            1
        };
        for _attempt in 0..attempts {
            let reminder = if problem.is_empty() {
                String::new()
            } else {
                self.text(&self.prompts.retry, &[("problem", problem.clone())])?
            };
            let request = build_llm_request(RequestArgs {
                model: summariser.model.clone(),
                messages: vec![Arc::new(Message::new(
                    MessageRole::User,
                    vec![ContentBlock::Text(TextBlock::new(format!(
                        "{prompt}{reminder}\n\n{body}"
                    )))],
                ))],
                max_tokens: self.settings.output_tokens_for(words),
                temperature: Some(self.settings.temperature),
                // A summary is written, not reasoned towards.
                thinking_enabled: Some(false),
                reasoning_effort: Some("low".to_string()),
                observability: self.observability.clone(),
                ..RequestArgs::default()
            })
            .expect("thinking and effort are given together");
            let response = self.request(cx, sig, summariser, &request).await?;
            candidate = py_strip(&response.message.text()).to_string();
            if candidate.is_empty() {
                return Err(SessionCompactionError::Empty(format!(
                    "{} returned an empty summary",
                    summariser.name()
                )));
            }
            problem = if strict {
                validate_sections(&candidate, &self.prompts.sections)
            } else {
                String::new()
            };
            if problem.is_empty() {
                return Ok(candidate);
            }
            tracing::warn!(
                target: LOGGER,
                "session summary from {} rejected: {}",
                summariser.name(),
                problem
            );
        }
        self.section_problem.with(|slot| *slot = problem);
        Ok(candidate)
    }
}

/// `_Run` as a host builds one by hand: one compaction's fixed inputs, and
/// the counters a call leaves behind.
pub struct RunParts {
    /// The tunables.
    pub settings: SessionCompactionSettings,
    /// The request texts.
    pub prompts: SummaryPrompts,
    /// The language the summary is written in.
    pub language: String,
    /// The caller's instructions for the summary.
    pub focus: String,
    /// Correlation metadata of the calls.
    pub observability: Option<LLMObservabilityContext>,
    /// What hears each step, for a host that shows it.
    pub progress: Option<ProgressFn>,
    /// What stops the compaction early.
    pub cancel: Option<Arc<dyn CancelFlag>>,
    /// How the run waits between retries.
    pub sleep: SleepFn,
    /// The clock of its timeouts.
    pub timer: Arc<dyn Timer>,
    /// Where work that outlives a call is spawned.
    pub detach: Arc<dyn Detach>,
    /// How many parts the transcript was cut into.
    pub parts: i64,
    /// How many merge rounds ran.
    pub merge_rounds: i64,
    /// What was wrong with the last summary's sections, or empty.
    pub section_problem: String,
    /// How many parts are summarised.
    pub done: i64,
}

/// The counters of a [`HostRun`]: `parts`, `merge_rounds`,
/// `section_problem`, `done`.
pub type RunCounters = (i64, i64, String, i64);

/// A `_Run` of the host's: the compaction's own methods over inputs the host
/// gave, each on the call's cancel signal.
pub struct HostRun(Arc<Run>);

impl HostRun {
    /// A run over `parts`.
    pub fn new(parts: RunParts) -> Self {
        Self(Arc::new(Run {
            settings: parts.settings,
            prompts: parts.prompts,
            language: parts.language,
            focus: parts.focus,
            observability: parts.observability,
            progress: parts.progress,
            cancel: parts.cancel,
            sleep: parts.sleep,
            timer: parts.timer,
            detach: parts.detach,
            parts: AtomicI64::new(parts.parts),
            merge_rounds: AtomicI64::new(parts.merge_rounds),
            section_problem: LevelLock::new(Level::Cell, parts.section_problem),
            done: AtomicI64::new(parts.done),
        }))
    }

    /// The counters now.
    pub fn counters(&self) -> RunCounters {
        (
            self.0.parts.load(Ordering::SeqCst),
            self.0.merge_rounds.load(Ordering::SeqCst),
            self.0.section_problem.with(|p| p.clone()),
            self.0.done.load(Ordering::SeqCst),
        )
    }

    /// `report(update)`.
    pub async fn report(&self, cx: &CallCx, update: CompactionProgress) -> Outcome<()> {
        self.0.report(cx, cx.cancel(), update).await
    }

    /// `text(template, **fields)`.
    pub fn text(&self, template: &str, fields: &[(&str, String)]) -> Outcome<String> {
        self.0.text(template, fields)
    }

    /// `request(summariser, request)`.
    pub async fn request(
        &self,
        cx: &CallCx,
        summariser: &Summariser,
        request: &LLMRequest,
    ) -> Outcome<LLMResponse> {
        self.0.request(cx, cx.cancel(), summariser, request).await
    }

    /// `call(summariser, prompt, body, *, words, strict)`.
    pub async fn call(
        &self,
        cx: &CallCx,
        summariser: &Summariser,
        prompt: &str,
        body: &str,
        words: i64,
        strict: bool,
    ) -> Outcome<String> {
        let ask = Ask {
            prompt,
            body,
            words,
            strict,
        };
        self.0.call(cx, cx.cancel(), summariser, ask).await
    }

    /// `summarise(summariser, rendered, words)`.
    pub async fn summarise_input(
        &self,
        cx: &CallCx,
        summariser: &Summariser,
        rendered: &SummaryInput,
        words: i64,
    ) -> Outcome<String> {
        summarise(&self.0, cx, cx.cancel(), summariser, rendered, words).await
    }
}

/// `summarise(summariser, rendered, words)`.
async fn summarise(
    run: &Arc<Run>,
    cx: &CallCx,
    sig: &CancelSignal,
    summariser: &Summariser,
    rendered: &SummaryInput,
    words: i64,
) -> Outcome<String> {
    let settings = &run.settings;
    let base = &rendered.previous;
    let has_base = !base.is_empty();
    let base_rule = if has_base {
        format!("{}\n", run.prompts.base_rule)
    } else {
        String::new()
    };
    let limit = settings.chunk_tokens.saturating_mul(CHARS_PER_TOKEN);
    let parts = split_transcript(&rendered.transcript, limit);
    let total = parts.len() as i64;
    run.parts.store(total, Ordering::SeqCst);
    run.merge_rounds.store(0, Ordering::SeqCst);
    run.section_problem.with(String::clear);
    run.report(
        cx,
        sig,
        CompactionProgress::new("summarising", total, 0, summariser.name()),
    )
    .await?;
    if parts.len() == 1 {
        let prompt = format!(
            "{}{}",
            run.text(
                &run.prompts.single,
                &[
                    ("max_words", words.to_string()),
                    ("base_rule", base_rule.clone())
                ]
            )?,
            run.focus
        );
        return run
            .call(
                cx,
                sig,
                summariser,
                Ask {
                    prompt: &prompt,
                    body: &with_base(base, &rendered.transcript),
                    words,
                    strict: true,
                },
            )
            .await;
    }
    let part_words = 400.max(words.div_euclid(2));
    let gate = Arc::new(Semaphore::new(
        usize::try_from(settings.parallel_calls.max(1)).unwrap_or(usize::MAX >> 4),
    ));
    run.done.store(0, Ordering::SeqCst);

    let mut branches = Vec::with_capacity(parts.len());
    for (index, part) in parts.iter().enumerate() {
        let prompt = run.text(
            &run.prompts.part,
            &[
                ("index", (index + 1).to_string()),
                ("total", total.to_string()),
                ("max_words", part_words.to_string()),
            ],
        )?;
        branches.push(note_branch(
            run,
            cx,
            summariser,
            &gate,
            prompt,
            part.clone(),
            part_words,
            Some(total),
        ));
    }
    let mut notes: Vec<String> = gather(run, sig, branches)
        .await?
        .into_iter()
        .filter(|text| !text.is_empty())
        .collect();
    for _ in 0..settings.merge_rounds_max {
        // Notes that alone exceed one call are merged in groups first, so the
        // last merge reads all of them rather than the newest.
        if joined(&notes).chars().count() as i64 <= limit || notes.len() < 2 {
            break;
        }
        let groups = pack(&notes, limit);
        run.merge_rounds.fetch_add(1, Ordering::SeqCst);
        run.report(
            cx,
            sig,
            CompactionProgress::new("merging", total, total, summariser.name()),
        )
        .await?;
        let prompt = run.text(
            &run.prompts.merge_notes,
            &[("max_words", part_words.to_string())],
        )?;
        let branches: Vec<_> = groups
            .into_iter()
            .map(|group| {
                if group.len() > 1 {
                    note_branch(
                        run,
                        cx,
                        summariser,
                        &gate,
                        prompt.clone(),
                        joined(&group),
                        part_words,
                        None,
                    )
                } else {
                    let only = group.into_iter().next().expect("a group holds a note");
                    Cancellable::new(move |_| async move { Ok(only) })
                }
            })
            .collect();
        notes = gather(run, sig, branches).await?;
    }
    run.report(
        cx,
        sig,
        CompactionProgress::new("merging", total, total, summariser.name()),
    )
    .await?;
    let prompt = format!(
        "{}{}",
        run.text(
            &run.prompts.merge,
            &[("max_words", words.to_string()), ("base_rule", base_rule)]
        )?,
        run.focus
    );
    run.call(
        cx,
        sig,
        summariser,
        Ask {
            prompt: &prompt,
            body: &with_base(base, &joined(&notes)),
            words,
            strict: true,
        },
    )
    .await
}

type Branch = Cancellable<'static, String, SessionCompactionError>;

/// `note(prompt, body)` as a branch of a gather; with `report_total` it is a
/// `part_note`, which reports the part done.
#[allow(
    clippy::too_many_arguments,
    reason = "the branch carries what the reference's note() and part_note() closures capture"
)]
fn note_branch(
    run: &Arc<Run>,
    cx: &CallCx,
    summariser: &Summariser,
    gate: &Arc<Semaphore>,
    prompt: String,
    body: String,
    words: i64,
    report_total: Option<i64>,
) -> Branch {
    let run = run.clone();
    let summariser = summariser.clone();
    let gate = gate.clone();
    let cx = cx.fork();
    Cancellable::new(move |sig| async move {
        let permit = match cancellable(&sig, gate.acquire()).await {
            Ok(Ok(permit)) => permit,
            Ok(Err(_)) => unreachable!("the gate is never closed"),
            Err(_) => return Err(PortError::cancelled().into()),
        };
        let prompt = format!("{prompt}{}", run.focus);
        // The branch's calls stand on its own signal.
        let result = run
            .call(
                &cx,
                &sig,
                &summariser,
                Ask {
                    prompt: &prompt,
                    body: &body,
                    words,
                    strict: false,
                },
            )
            .await;
        drop(permit);
        let text = result?;
        if let Some(total) = report_total {
            let done = run.done.fetch_add(1, Ordering::SeqCst) + 1;
            run.report(
                &cx,
                &sig,
                CompactionProgress::new("summarising", total, done, summariser.name()),
            )
            .await?;
        }
        Ok(text)
    })
}

/// `await asyncio.gather(*branches)`.
async fn gather(run: &Arc<Run>, sig: &CancelSignal, branches: Vec<Branch>) -> Outcome<Vec<String>> {
    match gather_fail_fast(sig, run.detach.as_ref(), branches).await {
        Ok(outcomes) => outcomes.into_iter().collect(),
        Err(GatherError::Cancelled) => Err(PortError::cancelled().into()),
        Err(GatherError::Failed { output, .. }) => output.map(|_| Vec::new()),
    }
}

// ---- compact_session -----------------------------------------------------------------------------

fn truncate_chars(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

/// `compact_session(history, ...)`: summarise `history` (all but its kept
/// tail) and return what should replace it.
///
/// Pure with respect to storage and to `history`: nothing is written and no
/// lock is taken.
pub async fn compact_session(
    cx: &CallCx,
    history: &[Arc<Message>],
    args: CompactArgs,
) -> Outcome<SessionCompaction> {
    if args.summarisers.is_empty() {
        return Err(SessionCompactionError::Value(
            "compact_session needs at least one summariser".to_string(),
        ));
    }
    let settings = args.settings.clone().unwrap_or_default();
    let prompts = args.prompts.clone().unwrap_or_default();
    let cut = session_compaction_cut(
        history,
        args.keep_recent_messages,
        args.keep_recent_tokens,
        args.rc.as_deref(),
    );
    let prefix: Vec<Arc<Message>> = history[..cut].to_vec();
    let tail: Vec<Arc<Message>> = history[cut..].to_vec();
    if prefix.is_empty() {
        return Err(SessionCompactionError::NothingToCompact(
            "nothing to compact: the history is empty or entirely inside the kept tail".to_string(),
        ));
    }
    let rendered = match &args.render {
        Some(render) => render(cx, &prefix)?,
        None => render_for_summary(&prefix, &settings),
    };
    if py_strip(&rendered.transcript).is_empty() {
        return Err(SessionCompactionError::NothingToCompact(
            "nothing to compact: the summarised part holds no turns besides earlier summaries"
                .to_string(),
        ));
    }
    let instructions = py_strip(&args.instructions).to_string();
    let focus = if instructions.is_empty() {
        String::new()
    } else {
        format_missing(
            &prompts.focus,
            &[("instructions", FormatValue::Str(&instructions))],
        )?
    };
    let timer = args.timer.clone();
    let sleep: SleepFn = match args.sleep.clone() {
        Some(sleep) => sleep,
        None => {
            let timer = timer.clone();
            Arc::new(move |_, seconds| {
                let delay = wait_of(seconds).unwrap_or(Duration::MAX);
                let timer = timer.clone();
                crate::ports::native(async move {
                    crate::exec::clock::sleep(timer.as_ref(), delay).await;
                    Ok(())
                })
            })
        }
    };
    let run = Arc::new(Run {
        settings: settings.clone(),
        prompts: prompts.clone(),
        language: args.language.clone(),
        focus,
        observability: args.observability.clone(),
        progress: args.progress.clone(),
        cancel: args.cancel.clone(),
        sleep,
        timer,
        detach: args.detach.clone(),
        parts: AtomicI64::new(0),
        merge_rounds: AtomicI64::new(0),
        section_problem: LevelLock::new(Level::Cell, String::new()),
        done: AtomicI64::new(0),
    });
    let words = settings.words_for(args.window);
    let mut failures: Vec<String> = Vec::new();
    let mut text = String::new();
    let mut used: Option<&Summariser> = None;
    for summariser in &args.summarisers {
        if let Some(flag) = &args.cancel
            && flag.is_set(cx)?
        {
            return Err(SessionCompactionError::Cancelled(
                "cancelled before the summary".to_string(),
            ));
        }
        match summarise(&run, cx, cx.cancel(), summariser, &rendered, words).await {
            Ok(summary) => {
                text = summary;
                used = Some(summariser);
                break;
            }
            Err(error) => {
                let detail = match &error {
                    SessionCompactionError::Empty(message) => message.clone(),
                    SessionCompactionError::Port(PortError::Exception(raised))
                        if raised.is_instance(LLM_ERROR) || raised.is_instance(TIMEOUT_ERROR) =>
                    {
                        if raised.message().is_empty() {
                            raised
                                .class()
                                .rsplit('.')
                                .next()
                                .unwrap_or_default()
                                .to_string()
                        } else {
                            raised.message().to_string()
                        }
                    }
                    _ => return Err(error),
                };
                failures.push(truncate_chars(
                    &format!("{}: {detail}", summariser.name()),
                    400,
                ));
                tracing::warn!(
                    target: LOGGER,
                    "session compaction with {} failed ({})",
                    summariser.name(),
                    detail
                );
            }
        }
    }
    let Some(used) = used else {
        return Err(SessionCompactionError::Failed(failures));
    };
    let parts = run.parts.load(Ordering::SeqCst);
    run.report(
        cx,
        cx.cancel(),
        CompactionProgress::new("writing", parts, parts, used.name()),
    )
    .await?;
    if let Some(decorate) = &args.decorate {
        text = decorate(cx, &text, &prefix)?;
    }
    if let Some(flag) = &args.cancel
        && flag.is_set(cx)?
    {
        return Err(SessionCompactionError::Cancelled(
            "cancelled before the summary was written".to_string(),
        ));
    }
    let reason = args.reason.clone();
    let passages = operator_passages(&prefix, settings.operator_passages_kept);
    let mut summary = Message::new(
        MessageRole::User,
        vec![ContentBlock::Text(TextBlock::new(wrap_compaction_summary(
            &reason,
            &text,
            &format!("messages='{}' kind='session'", prefix.len()),
        )))],
    );
    summary
        .metadata
        .insert(COMPACTION_SUMMARY_METADATA_KEY.into(), Value::Bool(true));
    summary.metadata.insert(
        OPERATOR_WORDS_METADATA_KEY.into(),
        if passages.is_empty() {
            Value::Bool(false)
        } else {
            Value::Array(passages.into_iter().map(Value::String).collect())
        },
    );
    let mut record = Map::new();
    record.insert("reason".into(), Value::String(reason.clone()));
    record.insert("messages".into(), Value::from(prefix.len()));
    record.insert("kept".into(), Value::from(tail.len()));
    record.insert("summariser".into(), Value::String(used.name().to_string()));
    summary.metadata.insert(
        SESSION_COMPACTION_METADATA_KEY.into(),
        Value::Object(record),
    );
    let ledgers: Vec<Arc<Message>> = prefix.iter().filter(|m| is_ledger(m)).cloned().collect();
    let carried: Vec<Arc<Message>> = ledgers.last().cloned().into_iter().collect();
    let section_problem = run.section_problem.with(|slot| slot.clone());
    Ok(SessionCompaction {
        summary: Arc::new(summary),
        summary_text: text,
        source: prefix,
        carried,
        tail,
        summariser: used.name().to_string(),
        failures,
        parts,
        merge_rounds: run.merge_rounds.load(Ordering::SeqCst),
        section_problem,
        reason,
    })
}

/// `commit_session_compaction(engine, compaction)`: put `compaction` into
/// `engine`'s history if it still applies; `None` when it does not.
///
/// It applies while no turn is driving and the history still starts with the
/// messages it summarised, by identity. Turns appended since are kept after
/// the summary. The check and the replacement happen without an await between
/// them.
pub async fn commit_session_compaction(
    cx: &CallCx,
    engine: &dyn EngineView,
    compaction: &SessionCompaction,
) -> Result<Option<TurnEvent>, PortError> {
    if engine.drive_active() {
        return Ok(None);
    }
    let history: Vec<Arc<Message>> = {
        let snapshot = engine.history(cx);
        (0..snapshot.len())
            .filter_map(|i| snapshot.get_shared(i).cloned())
            .collect()
    };
    let Some(replaced) = compaction.apply(&history) else {
        return Ok(None);
    };
    let snapshot: HistorySnapshot = replaced.into_iter().collect();
    let reason = format!("session_compaction:{}", compaction.reason);
    engine
        .replace_history(cx, snapshot, &reason)
        .await
        .map(Some)
}
