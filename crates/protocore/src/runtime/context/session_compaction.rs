// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/context/session_compaction.py @ 5e0f073.
//!
//! The ladder of summarisers the in-run tiers use (`SummariserLadder`,
//! `:951-998`) comes first; the pure part of the module and
//! `compact_session` follow it.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use serde_json::{Map, Value};

use crate::contracts::llm::{LLMRequest, LLMResponse};
use crate::exec::cancel::{CancelSignal, Interruptible, cancellable_task};
use crate::exec::clock::{Timer, TokioTimer};
use crate::exec::timeout::{Timed, timeout_task};
use crate::ports::drive::CallCx;
pub use crate::ports::llm::Summariser;
use crate::ports::llm::{LlmProvider, ProviderStream, RequestTokenCounter, VisionCapability};
use crate::ports::{HostValue, PortError, PortFuture};

/// The Python logger of the module (`_logger`, `:92`).
pub const LOGGER: &str = "protocore.runtime.context.session_compaction";

const LLM_ERROR: &str = "protocore.contracts.llm.LLMError";
const TIMEOUT_ERROR: &str = "builtins.TimeoutError";

/// The class chain of `TimeoutError`, which `asyncio.wait_for` raises.
const TIMEOUT_CHAIN: [&str; 4] = [
    "builtins.TimeoutError",
    "builtins.OSError",
    "builtins.Exception",
    "builtins.BaseException",
];

// ---- the ladder ------------------------------------------------------------------

/// `Callable[[], ILLMProvider]` (`SummariserLadder.__init__`'s `fallback`):
/// the run's own provider, read at the point of each use. It may raise
/// (`_weak_fallback` does when the engine is gone).
pub type Fallback = Arc<dyn Fn(&CallCx) -> Result<Arc<dyn LlmProvider>, PortError> + Send + Sync>;

/// The `fallback` of a ladder over a provider that never changes.
pub fn fixed_fallback(provider: Arc<dyn LlmProvider>) -> Fallback {
    Arc::new(move |_| Ok(provider.clone()))
}

/// `SummariserLadder` (`:951`): a provider that summarises with the first rung
/// that answers, then with the run's own provider.
///
/// Each rung is asked for its own model; the fallback gets the request as
/// built, with the run's model. Only [`complete_text`](LlmProvider::complete_text)
/// is a summariser call; the other methods go to the fallback.
#[derive(Clone)]
pub struct SummariserLadder {
    rungs: Arc<[Summariser]>,
    fallback: Fallback,
    per_call_timeout_seconds: Option<f64>,
    timer: Arc<dyn Timer>,
}

impl SummariserLadder {
    /// `SummariserLadder(rungs, fallback=..., per_call_timeout_seconds=...)`;
    /// the per-call deadline runs on `timer`, the loop's clock.
    pub fn new(
        rungs: impl Into<Arc<[Summariser]>>,
        fallback: Fallback,
        per_call_timeout_seconds: Option<f64>,
        timer: Arc<dyn Timer>,
    ) -> Self {
        Self {
            rungs: rungs.into(),
            fallback,
            per_call_timeout_seconds,
            timer,
        }
    }

    /// The same, on tokio's clock.
    pub fn on_tokio(
        rungs: impl Into<Arc<[Summariser]>>,
        fallback: Fallback,
        per_call_timeout_seconds: Option<f64>,
    ) -> Self {
        Self::new(
            rungs,
            fallback,
            per_call_timeout_seconds,
            Arc::new(TokioTimer::new()),
        )
    }

    /// `self.rungs` (`:970`).
    pub fn rungs(&self) -> &[Summariser] {
        &self.rungs
    }

    /// `self.per_call_timeout_seconds` (`:972`).
    pub fn per_call_timeout_seconds(&self) -> Option<f64> {
        self.per_call_timeout_seconds
    }

    /// `deadline_for(per_call_seconds)` (`:974`): the deadline for the whole
    /// ladder when each call has `per_call_seconds`.
    pub fn deadline_for(&self, per_call_seconds: f64) -> f64 {
        per_call_seconds * (self.rungs.len() + 1) as f64
    }

    /// `deadline_for` as the compaction model takes it.
    pub fn deadline_fn(&self) -> crate::runtime::context::compaction::DeadlineFor {
        let rungs = self.rungs.len();
        Arc::new(move |per_call| Ok(per_call * (rungs + 1) as f64))
    }
}

/// `str(exc)` for the log line of a failed rung.
fn exception_text(error: &PortError) -> &str {
    error.raised().message()
}

/// `except (LLMError, TimeoutError)` (`:987`): `Exception`s only, a
/// cancellation or another `BaseException` passes through.
fn is_rung_failure(error: &PortError) -> bool {
    matches!(error, PortError::Exception(raised)
        if raised.is_instance(LLM_ERROR) || raised.is_instance(TIMEOUT_ERROR))
}

/// A seconds count as a wait: `None` for no deadline (a value no clock can
/// reach), a zero wait for a NaN or a negative number.
fn wait_of(seconds: f64) -> Option<Duration> {
    if seconds.is_nan() {
        return Some(Duration::ZERO);
    }
    Duration::try_from_secs_f64(seconds.max(0.0)).ok()
}

/// `_ask` (`:978`): one `complete_text`, under the per-call deadline when
/// there is one. The wait is cancellable like any await of the turn: a cancel
/// request interrupts the host's call and waits for it to end.
async fn ask(
    sig: &CancelSignal,
    timer: &dyn Timer,
    per_call: Option<f64>,
    cx: &CallCx,
    provider: &dyn LlmProvider,
    request: LLMRequest,
) -> Result<LLMResponse, PortError> {
    let call = provider.complete_text(cx, request);
    let outcome = match per_call.and_then(wait_of) {
        None => cancellable_task(sig, call).await,
        Some(delay) => match cancellable_task(sig, timeout_task(timer, delay, call)).await {
            Ok(Timed::Done(result)) => Ok(result),
            Ok(Timed::Elapsed) => Ok(Err(PortError::exception(TIMEOUT_CHAIN, ""))),
            Err(cancelled) => Err(cancelled),
        },
    };
    match outcome {
        Ok(result) => result,
        Err(_) => Err(PortError::cancelled()),
    }
}

/// An async port call whose body awaits calls of the host. A cancel request
/// (`interrupt`) is delivered to the body's own cancellable awaits through
/// its signal, which interrupt the host's call and wait for it to end;
/// dropping the body instead would drop a live call of the host.
struct Cancellable<'a, T> {
    sig: Arc<CancelSignal>,
    work: Pin<Box<dyn Future<Output = Result<T, PortError>> + Send + 'a>>,
}

impl<T> Future for Cancellable<'_, T> {
    type Output = Result<T, PortError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        self.work.as_mut().poll(cx)
    }
}

impl<T> Interruptible for Cancellable<'_, T> {
    fn interrupt(self: Pin<&mut Self>) {
        self.sig.request();
    }
}

impl LlmProvider for SummariserLadder {
    /// `complete_text` (`:983`): every rung in order, each for its own model;
    /// one that fails with an `LLMError` or a `TimeoutError` hands over to the
    /// next, and when none answers the fallback gets the request as built.
    fn complete_text<'a>(
        &'a self,
        cx: &CallCx,
        request: LLMRequest,
    ) -> PortFuture<'a, LLMResponse> {
        let sig = Arc::new(CancelSignal::new());
        let body_sig = sig.clone();
        let cx = cx.fork();
        let ladder = self.clone();
        Box::pin(Cancellable {
            sig,
            work: Box::pin(async move {
                for rung in ladder.rungs.iter() {
                    let mut asked = request.clone();
                    asked.model = rung.model.clone();
                    match ask(
                        &body_sig,
                        ladder.timer.as_ref(),
                        ladder.per_call_timeout_seconds,
                        &cx,
                        rung.provider.as_ref(),
                        asked,
                    )
                    .await
                    {
                        Ok(response) => return Ok(response),
                        Err(error) if is_rung_failure(&error) => {
                            tracing::warn!(
                                target: LOGGER,
                                "summariser {} failed ({}); trying the next",
                                rung.name(),
                                exception_text(&error)
                            );
                        }
                        Err(error) => return Err(error),
                    }
                }
                let fallback = (ladder.fallback)(&cx)?;
                ask(
                    &body_sig,
                    ladder.timer.as_ref(),
                    ladder.per_call_timeout_seconds,
                    &cx,
                    fallback.as_ref(),
                    request,
                )
                .await
            }),
        })
    }

    /// `stream_with_tools` (`:991`): the fallback's. The fallback is read at
    /// the call; the stream is asked of it when the call is first polled.
    fn stream_with_tools<'a>(
        &'a self,
        cx: &CallCx,
        request: LLMRequest,
    ) -> PortFuture<'a, ProviderStream> {
        let fallback = match (self.fallback)(cx) {
            Ok(fallback) => fallback,
            Err(error) => return crate::ports::ready(Err(error)),
        };
        let sig = Arc::new(CancelSignal::new());
        let body_sig = sig.clone();
        let cx = cx.fork();
        Box::pin(Cancellable {
            sig,
            work: Box::pin(async move {
                let call = fallback.stream_with_tools(&cx, request);
                cancellable_task(&body_sig, call)
                    .await
                    .unwrap_or_else(|_| Err(PortError::cancelled()))
            }),
        })
    }

    /// `complete_structured` (`:994`): the fallback's, read at the call.
    fn complete_structured<'a>(
        &'a self,
        cx: &CallCx,
        request: LLMRequest,
        response_schema: Map<String, Value>,
    ) -> PortFuture<'a, LLMResponse> {
        let fallback = match (self.fallback)(cx) {
            Ok(fallback) => fallback,
            Err(error) => return crate::ports::ready(Err(error)),
        };
        let sig = Arc::new(CancelSignal::new());
        let body_sig = sig.clone();
        let cx = cx.fork();
        Box::pin(Cancellable {
            sig,
            work: Box::pin(async move {
                let call = fallback.complete_structured(&cx, request, response_schema);
                cancellable_task(&body_sig, call)
                    .await
                    .unwrap_or_else(|_| Err(PortError::cancelled()))
            }),
        })
    }

    /// `count_tokens` (`:997`): the fallback's.
    fn count_tokens(&self, cx: &CallCx, text: &str, model: Option<&str>) -> Result<i64, PortError> {
        (self.fallback)(cx)?.count_tokens(cx, text, model)
    }

    /// The ladder defines `complete_text`, `stream_with_tools`,
    /// `complete_structured` and `count_tokens` only: it is neither an
    /// `IRequestTokenCounter` nor an `IVisionCapability`.
    fn request_token_counter(&self) -> Option<&dyn RequestTokenCounter> {
        None
    }

    fn vision(&self) -> Option<&dyn VisionCapability> {
        None
    }

    fn host_object(&self) -> Option<HostValue> {
        None
    }
}
