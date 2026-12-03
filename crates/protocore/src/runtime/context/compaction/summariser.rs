// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! One summariser exchange, shared by tier 2 and the fold
//! (`compaction.py:1420-1860` @ 0e80b0c): the originals read back from and
//! kept in the blob store, the request, the deadline, the reply read as a
//! carrier and held to the net-gain rule.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{Map, Value};
use tokio::sync::Notify;

use super::strip_injection_patterns;
use super::units::{render_span_for_summary, summariser_input_cap, wrap_compaction_summary};
use crate::contracts::llm::{LLMObservabilityContext, LLMRequest};
use crate::contracts::runtime_constants::LoopConstants;
use crate::contracts::types::{
    COMPACTION_SUMMARY_METADATA_KEY, ContentBlock, Message, MessageRole, StopReason,
};
use crate::exec::cancel::Detach;
use crate::exec::clock::Timer;
use crate::exec::timeout::{Timed, timeout_task};
use crate::ports::drive::CallCx;
use crate::ports::llm::LlmProvider;
use crate::ports::prompts::PromptTemplateProvider;
use crate::ports::stores::BlobStore;
use crate::ports::{PortError, PortFuture};
use crate::prompts::{BundledPromptProvider, str_repr};
use crate::runtime::context::carrier::{carrier_header, read_carrier, request_max_tokens};
use crate::runtime::query::request::{RequestArgs, build_llm_request};
use crate::runtime::request_budget::{
    BudgetError, fit_request_to_context, message_json_without_created_at,
};
use crate::runtime::token_counting::estimate_tokens;
use crate::runtime::wire_format::is_compacted_placeholder;

/// The Python logger compaction writes to.
pub const LOGGER: &str = "protocore.runtime.context.compaction";

/// The line after the fenced material of a span summary (`_SPAN_REQUEST_LINE`).
pub const SPAN_REQUEST_LINE: &str =
    "Write the summary of the transcript above under the five headings.";
/// The line after the fenced material of a fold (`_FOLD_REQUEST_LINE`).
pub const FOLD_REQUEST_LINE: &str =
    "Merge the material above into one summary under the five headings.";
/// The content type of the replaced messages a summary keeps.
const ORIGINALS_CONTENT_TYPE: &str = "application/x-ndjson";
/// The fewest words a summary is asked for (`_budget_words`).
const MIN_BUDGET_WORDS: i64 = 40;
/// Tokens a word is reckoned at (`_budget_words`).
const TOKENS_PER_WORD: i64 = 2;
/// The reasoning effort a summary request carries.
const SUMMARY_REASONING_EFFORT: &str = "low";
/// How much of an unusable reply the warning quotes.
const EMPTY_REPLY_QUOTE_CHARS: usize = 200;
/// How much of the anchor key labels the stored originals of a summary.
const SUMMARY_LABEL_KEY_CHARS: usize = 16;

const CONTEXT_WINDOW_EXCEEDED: &str = "protocore.contracts.llm.LLMContextWindowExceeded";
const TIMEOUT_ERROR: &str = "builtins.TimeoutError";

/// Called with every summariser request before it is made (`RequestRecorder`).
pub type RequestRecorder =
    Arc<dyn Fn(&CallCx, LLMRequest) -> PortFuture<'static, ()> + Send + Sync>;

/// `compaction_llm.deadline_for(seconds)` of a summariser ladder: the whole
/// exchange's deadline from the per-call one.
pub type DeadlineFor = Arc<dyn Fn(f64) -> Result<f64, PortError> + Send + Sync>;

/// The compaction model and what each of its calls carries (the keyword
/// arguments of `run_tier2_summarisation` / `run_tier3_fold`).
#[derive(Clone)]
pub struct CompactionModel {
    /// The provider the summaries are asked of.
    pub llm: Arc<dyn LlmProvider>,
    /// Present when the provider has a callable `deadline_for`.
    pub deadline_for: Option<DeadlineFor>,
    /// The model asked.
    pub model_name: String,
    /// Correlation metadata of the calls.
    pub observability: Option<LLMObservabilityContext>,
    /// What records each call's request for observability, when the host does.
    pub record_request: Option<RequestRecorder>,
    /// `None` renders with the bundled templates.
    pub prompts: Option<Arc<dyn PromptTemplateProvider>>,
    /// The loop's timer the summariser deadline runs on.
    pub timer: Arc<dyn Timer>,
    /// Where the calls of a batch go when one of them raised (a fail-fast
    /// `gather` leaves the others running).
    pub detach: Arc<dyn Detach>,
}

impl CompactionModel {
    pub(crate) fn prompts(&self) -> Arc<dyn PromptTemplateProvider> {
        self.prompts
            .clone()
            .unwrap_or_else(|| Arc::new(BundledPromptProvider))
    }
}

/// The blob store a pass keeps originals in, and the tenant.
#[derive(Clone, Default)]
pub struct CompactionStore {
    /// Where originals are stored before they are replaced; `None` keeps none.
    pub blob_store: Option<Arc<dyn BlobStore>>,
    /// The tenant the blobs belong to.
    pub tenant_id: String,
}

/// What one summariser call produced (`_SummaryOutcome`).
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct SummaryOutcome {
    /// The key of the unit the summary replaces.
    pub anchor_key: String,
    /// The summary message; `None` when the call produced none.
    pub replacement: Option<Message>,
    /// Tokens the replacement frees.
    pub tokens_freed: i64,
    /// The call failed for a reason that belongs to THIS UNIT, so repeating it produces the same
    /// failure: the request does not fit the summariser's own window, or the reply carried no
    /// usable text at all.
    pub repeatable_failure: bool,
    /// `transport`, `timeout`, `empty`, `too_large`, `not_smaller`, or empty.
    pub failure: String,
    /// On success, how the text was recovered when the reply was not plain headed text (see
    /// `protocore.runtime.context.carrier.Carrier`).
    pub recovered: String,
    /// On success, where the replaced messages were kept (`blob <ref>`), or empty when no copy
    /// could be made. The ledger points a cut quote here.
    pub pointer: String,
}

impl SummaryOutcome {
    pub(crate) fn failed(anchor_key: &str, failure: &str, repeatable: bool) -> Self {
        Self {
            anchor_key: anchor_key.to_string(),
            replacement: None,
            tokens_freed: 0,
            repeatable_failure: repeatable,
            failure: failure.to_string(),
            recovered: String::new(),
            pointer: String::new(),
        }
    }
}

/// An `Exception` `except Exception` takes: not a cancellation, not another
/// `BaseException`, and not an `UnbuiltError` (a part not built is not a
/// store or a summariser that failed).
fn as_exception(error: &PortError) -> bool {
    matches!(error, PortError::Exception(_)) && !error.is_unbuilt()
}

/// The stored originals of the masked outputs in `messages`, by call id
/// (`_originals_for`).
pub async fn originals_for(
    cx: &CallCx,
    messages: &[Arc<Message>],
    store: &CompactionStore,
) -> Result<HashMap<String, String>, PortError> {
    let mut found = HashMap::new();
    let Some(blob_store) = store.blob_store.as_ref() else {
        return Ok(found);
    };
    for message in messages {
        for block in &message.content_blocks {
            let ContentBlock::ToolResult(block) = block else {
                continue;
            };
            if !is_compacted_placeholder(&block.content) {
                continue;
            }
            let reference = match block.canonical_ref.as_deref().filter(|r| !r.is_empty()) {
                Some(r) => r.to_string(),
                None => match block.metadata.get("blob_ref") {
                    Some(Value::String(r)) if !r.is_empty() => r.clone(),
                    _ => continue,
                },
            };
            match blob_store.get(cx, &store.tenant_id, &reference).await {
                Ok(bytes) => {
                    found.insert(
                        block.tool_call_id.clone(),
                        String::from_utf8_lossy(&bytes).into_owned(),
                    );
                }
                Err(error) if as_exception(&error) => {
                    tracing::warn!(
                        target: LOGGER,
                        "compaction could not read back {reference}: {}",
                        error.raised().message()
                    );
                }
                Err(error) => return Err(error),
            }
        }
    }
    Ok(found)
}

/// Keep the messages a summary replaces; `"blob <ref>"`, or empty when they
/// could not be kept (`_store_originals`).
pub async fn store_originals(
    cx: &CallCx,
    messages: &[Arc<Message>],
    store: &CompactionStore,
    label: &str,
) -> Result<String, PortError> {
    let Some(blob_store) = store.blob_store.as_ref() else {
        return Ok(String::new());
    };
    if messages.is_empty() {
        return Ok(String::new());
    }
    let payload = messages
        .iter()
        .map(|m| message_json_without_created_at(m))
        .collect::<Vec<_>>()
        .join("\n")
        .into_bytes();
    let mut metadata = Map::new();
    metadata.insert("label".into(), Value::String(label.to_string()));
    metadata.insert("messages".into(), Value::from(messages.len()));
    match blob_store
        .put(
            cx,
            &store.tenant_id,
            payload,
            ORIGINALS_CONTENT_TYPE,
            Some(metadata),
        )
        .await
    {
        Ok(stored) => Ok(format!("blob {}", stored.reference)),
        Err(error) if as_exception(&error) => {
            tracing::warn!(
                target: LOGGER,
                "compaction could not store the originals of {label}: {}",
                error.raised().message()
            );
            Ok(String::new())
        }
        Err(error) => Err(error),
    }
}

/// The word budget a summary is asked for (`_budget_words`).
pub fn budget_words(budget_tokens: i64) -> i64 {
    MIN_BUDGET_WORDS.max(budget_tokens.div_euclid(TOKENS_PER_WORD))
}

/// One summariser exchange's inputs (`_run_summariser`'s arguments).
pub struct Exchange<'a> {
    /// The summariser's system prompt.
    pub system_prompt: String,
    /// The text to summarise.
    pub material: String,
    /// The line that asks for the summary.
    pub request_line: &'a str,
    /// The key of the unit summarised.
    pub anchor_key: String,
    /// The unit's label, for logs and events.
    pub unit_label: String,
    /// The unit's tokens before the summary.
    pub before_tokens: i64,
    /// The tokens the summary may have.
    pub budget_tokens: i64,
    /// Which tier asks (`summary` or `fold`).
    pub kind: &'a str,
    /// How many messages the unit holds.
    pub messages_count: usize,
    /// Where the originals are stored, for the summary to point at.
    pub pointer: String,
}

/// The deadline as a duration, or `None` for no deadline at all.
fn deadline(seconds: f64) -> Option<Duration> {
    if seconds.is_nan() {
        return Some(Duration::ZERO);
    }
    Duration::try_from_secs_f64(seconds.max(0.0)).ok()
}

/// Where the calls of one batch meet before the first goes out.
///
/// The pin starts a batch's calls from tasks that never suspend before the
/// call, so they go out together whatever the host's stores cost. Through the
/// bridge a read of an original (or the write of the originals) takes turns of
/// the host's loop, and a call whose unit needs none would go out, and be
/// answered, before the others have read theirs: one batch becomes several
/// rounds of calls, each a request a real host pays for. Every call of a batch
/// therefore waits here until each of its units has built its request, or has
/// left without one (a unit that fails before the call, or is cancelled).
pub(crate) struct Rendezvous {
    pending: AtomicUsize,
    changed: Notify,
}

impl Rendezvous {
    /// A meeting of `members` units.
    pub(crate) fn new(members: usize) -> Arc<Self> {
        Arc::new(Self {
            pending: AtomicUsize::new(members),
            changed: Notify::new(),
        })
    }

    /// One unit's place at the meeting.
    pub(crate) fn member(self: &Arc<Self>) -> Member {
        Member {
            meeting: self.clone(),
            arrived: false,
        }
    }

    /// One unit less to wait for; whether it was the last.
    fn settle(&self) -> bool {
        let before = self.pending.fetch_sub(1, Ordering::AcqRel);
        self.changed.notify_waiters();
        before == 1
    }
}

/// A future that is pending once and wakes itself: the task resumes on the
/// next turn of its executor, behind whatever was woken before it.
struct Turn(bool);

impl std::future::Future for Turn {
    type Output = ();

    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<()> {
        if self.0 {
            return std::task::Poll::Ready(());
        }
        self.0 = true;
        cx.waker().wake_by_ref();
        std::task::Poll::Pending
    }
}

/// A unit's place at a [`Rendezvous`]; leaving it without arriving counts as
/// arriving, so a unit that ends early never holds the others back.
pub(crate) struct Member {
    meeting: Arc<Rendezvous>,
    arrived: bool,
}

impl Member {
    /// Wait until every unit of the batch is ready to call.
    pub(crate) async fn ready(&mut self) {
        if !self.arrived {
            self.arrived = true;
            if self.meeting.settle() {
                // The others were woken for the next turn: this one goes
                // behind them, so the whole batch starts in the same turn.
                Turn(false).await;
            }
        }
        loop {
            let changed = self.meeting.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if self.meeting.pending.load(Ordering::Acquire) == 0 {
                return;
            }
            changed.await;
        }
    }
}

impl Drop for Member {
    fn drop(&mut self) {
        if !self.arrived {
            self.meeting.settle();
        }
    }
}

/// One summariser exchange, from built instructions to a committable
/// replacement (`_run_summariser`).
pub async fn run_summariser(
    cx: &CallCx,
    model: &CompactionModel,
    rc: &LoopConstants,
    ex: Exchange<'_>,
) -> Result<SummaryOutcome, PortError> {
    run_summariser_met(cx, model, rc, ex, None).await
}

/// [`run_summariser`] of one unit of a batch: the call goes out once every
/// unit of the batch has built its request.
pub(crate) async fn run_summariser_met(
    cx: &CallCx,
    model: &CompactionModel,
    rc: &LoopConstants,
    ex: Exchange<'_>,
    mut member: Option<Member>,
) -> Result<SummaryOutcome, PortError> {
    let key = ex.anchor_key.as_str();
    let label = ex.unit_label.as_str();
    let user_text = format!(
        "<transcript>\n{}\n</transcript>\n\n{}",
        ex.material, ex.request_line
    );
    let request = build_llm_request(RequestArgs {
        model: model.model_name.clone(),
        messages: vec![
            Arc::new(Message::text_message(
                MessageRole::System,
                ex.system_prompt.clone(),
            )),
            Arc::new(Message::text_message(MessageRole::User, user_text)),
        ],
        max_tokens: request_max_tokens(ex.budget_tokens),
        temperature: Some(rc.compaction_summary_temperature),
        thinking_enabled: Some(false),
        reasoning_effort: Some(SUMMARY_REASONING_EFFORT.to_string()),
        observability: model.observability.clone(),
        ..RequestArgs::default()
    })
    .expect("thinking and effort are given together");
    let request = match fit_request_to_context(request, rc) {
        Ok(request) => request,
        Err(BudgetError::ContextWindowExceeded(error)) => {
            tracing::warn!(
                target: LOGGER,
                "summariser request exceeds the context window for {label}; skipping (err={error})"
            );
            return Ok(SummaryOutcome::failed(key, "too_large", true));
        }
        Err(BudgetError::Port(error)) => return Err(error),
    };
    if let Some(record) = model.record_request.as_ref() {
        record(cx, request.clone()).await?;
    }
    if let Some(member) = member.as_mut() {
        member.ready().await;
    }
    let answer = async {
        let mut seconds = rc.compaction_summary_timeout_seconds;
        if let Some(deadline_for) = model.deadline_for.as_ref() {
            seconds = deadline_for(seconds)?;
        }
        let call = model.llm.complete_text(cx, request);
        match deadline(seconds) {
            None => call.await.map(Some),
            Some(delay) => match timeout_task(model.timer.as_ref(), delay, call).await {
                Timed::Done(result) => result.map(Some),
                Timed::Elapsed => Ok(None),
            },
        }
    }
    .await;
    let response = match answer {
        Ok(Some(response)) => response,
        Ok(None) => {
            tracing::warn!(
                target: LOGGER,
                "summariser gave no answer for {label} within {}s; skipping",
                crate::prompts::float_repr(rc.compaction_summary_timeout_seconds)
            );
            return Ok(SummaryOutcome::failed(key, "timeout", false));
        }
        Err(error) if as_exception(&error) && error.is_instance(CONTEXT_WINDOW_EXCEEDED) => {
            tracing::warn!(
                target: LOGGER,
                "summariser rejected {label} as too large; skipping (err={})",
                error.raised().message()
            );
            return Ok(SummaryOutcome::failed(key, "too_large", true));
        }
        Err(error) if as_exception(&error) && error.is_instance(TIMEOUT_ERROR) => {
            tracing::warn!(
                target: LOGGER,
                "summariser gave no answer for {label} within {}s; skipping",
                crate::prompts::float_repr(rc.compaction_summary_timeout_seconds)
            );
            return Ok(SummaryOutcome::failed(key, "timeout", false));
        }
        Err(error) if as_exception(&error) => {
            tracing::warn!(
                target: LOGGER,
                "summariser failed for {label}; skipping (err={})",
                error.raised().message()
            );
            return Ok(SummaryOutcome::failed(key, "transport", false));
        }
        Err(error) => return Err(error),
    };
    let reply = response.message.text();
    let carrier = read_carrier(
        &reply,
        ex.budget_tokens,
        rc,
        response.stop_reason == StopReason::MaxTokens,
        &format!("{}\n{}", ex.system_prompt, ex.request_line),
    );
    if carrier.text.is_empty() {
        let quoted: String = reply.chars().take(EMPTY_REPLY_QUOTE_CHARS).collect();
        tracing::warn!(
            target: LOGGER,
            "summariser reply for {label} carried no usable text (stop={}): {}",
            response.stop_reason.as_str(),
            str_repr(&quoted)
        );
        return Ok(SummaryOutcome::failed(key, "empty", true));
    }
    let count = ex.messages_count as i64;
    let body = format!(
        "{}\n{}",
        carrier_header(count, ex.kind, &ex.pointer),
        carrier.text
    );
    let wrapped = wrap_compaction_summary(
        key,
        &body,
        &format!("messages='{count}' kind='{}'", ex.kind),
    );
    let after_tokens = estimate_tokens(&wrapped, rc);
    if after_tokens >= ex.before_tokens {
        tracing::warn!(
            target: LOGGER,
            "summary for {label} is not smaller than the original ({after_tokens} >= {} tokens); kept the original",
            ex.before_tokens
        );
        return Ok(SummaryOutcome::failed(key, "not_smaller", false));
    }
    let mut replacement = Message::text_message(MessageRole::User, wrapped);
    replacement
        .metadata
        .insert(COMPACTION_SUMMARY_METADATA_KEY.into(), Value::Bool(true));
    let recovered = if !carrier.recovered.is_empty() {
        carrier.recovered.clone()
    } else if carrier.headed {
        String::new()
    } else {
        "unheaded".to_string()
    };
    Ok(SummaryOutcome {
        anchor_key: ex.anchor_key.clone(),
        replacement: Some(replacement),
        tokens_freed: ex.before_tokens - after_tokens,
        repeatable_failure: false,
        failure: String::new(),
        recovered,
        pointer: ex.pointer,
    })
}

pub(crate) fn prompt_context(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_string(), v.clone()))
        .collect()
}

/// Summarise one span (`_summarise_unit`).
#[allow(clippy::too_many_arguments)]
pub async fn summarise_unit(
    cx: &CallCx,
    model: &CompactionModel,
    store: &CompactionStore,
    rc: &LoopConstants,
    unit_messages: &[Arc<Message>],
    anchor_key: &str,
    unit_label: String,
    before_tokens: i64,
    tool_names: &HashMap<String, String>,
) -> Result<SummaryOutcome, PortError> {
    summarise_unit_met(
        cx,
        model,
        store,
        rc,
        unit_messages,
        anchor_key,
        unit_label,
        before_tokens,
        tool_names,
        None,
    )
    .await
}

/// [`summarise_unit`] as one unit of a batch.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn summarise_unit_met(
    cx: &CallCx,
    model: &CompactionModel,
    store: &CompactionStore,
    rc: &LoopConstants,
    unit_messages: &[Arc<Message>],
    anchor_key: &str,
    unit_label: String,
    before_tokens: i64,
    tool_names: &HashMap<String, String>,
    member: Option<Member>,
) -> Result<SummaryOutcome, PortError> {
    let originals = originals_for(cx, unit_messages, store).await?;
    let rendered = render_span_for_summary(
        unit_messages.iter().map(|m| m.as_ref()),
        rc,
        tool_names,
        &originals,
        summariser_input_cap(rc),
    );
    let material = crate::runtime::wire_format::py_strip(&rendered).to_string();
    if material.is_empty() {
        return Ok(SummaryOutcome::failed(anchor_key, "empty", false));
    }
    let budget = crate::runtime::context::carrier::summary_output_budget(
        before_tokens,
        rc,
        rc.compaction_summary_max_output_tokens,
    );
    let system_prompt = model.prompts().render(
        cx,
        "compaction_turn_summary",
        Some(&prompt_context(&[(
            "budget_words",
            Value::from(budget_words(budget)),
        )])),
    )?;
    let short: String = anchor_key.chars().take(SUMMARY_LABEL_KEY_CHARS).collect();
    let pointer = store_originals(cx, unit_messages, store, &format!("summary {short}")).await?;
    run_summariser_met(
        cx,
        model,
        rc,
        Exchange {
            system_prompt,
            material: strip_injection_patterns(&material),
            request_line: SPAN_REQUEST_LINE,
            anchor_key: anchor_key.to_string(),
            unit_label,
            before_tokens,
            budget_tokens: budget,
            kind: "summary",
            messages_count: unit_messages.len(),
            pointer,
        },
        member,
    )
    .await
}

/// One tier-2 call as a future that owns everything it reads, for a batch.
#[allow(clippy::too_many_arguments)]
pub(crate) fn unit_branch(
    cx: CallCx,
    model: Arc<CompactionModel>,
    store: Arc<CompactionStore>,
    rc: Arc<LoopConstants>,
    tool_names: Arc<HashMap<String, String>>,
    messages: Vec<Arc<Message>>,
    anchor_key: String,
    unit_label: String,
    before_tokens: i64,
    member: Member,
) -> futures::future::BoxFuture<'static, Result<SummaryOutcome, PortError>> {
    Box::pin(async move {
        summarise_unit_met(
            &cx,
            &model,
            &store,
            &rc,
            &messages,
            &anchor_key,
            unit_label,
            before_tokens,
            &tool_names,
            Some(member),
        )
        .await
    })
}

#[cfg(test)]
mod meeting_tests {
    use super::Rendezvous;
    use std::time::Duration;

    #[tokio::test]
    async fn the_last_unit_to_arrive_lets_the_others_go() {
        let meeting = Rendezvous::new(3);
        let (mut a, mut b, mut c) = (meeting.member(), meeting.member(), meeting.member());
        let first = tokio::spawn(async move { a.ready().await });
        let second = tokio::spawn(async move { b.ready().await });
        tokio::task::yield_now().await;
        assert!(!first.is_finished() && !second.is_finished());
        c.ready().await;
        tokio::time::timeout(Duration::from_secs(5), async {
            first.await.unwrap();
            second.await.unwrap();
        })
        .await
        .expect("both leave once the third has arrived");
    }

    #[tokio::test]
    async fn a_unit_that_leaves_without_a_call_does_not_hold_the_others_back() {
        let meeting = Rendezvous::new(3);
        let (mut a, mut b, gone) = (meeting.member(), meeting.member(), meeting.member());
        let first = tokio::spawn(async move { a.ready().await });
        tokio::task::yield_now().await;
        assert!(!first.is_finished());
        drop(gone);
        b.ready().await;
        tokio::time::timeout(Duration::from_secs(5), first)
            .await
            .expect("the first leaves once the third is gone and the second has arrived")
            .unwrap();
    }
}
