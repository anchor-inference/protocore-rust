// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `compact_session` and its pure parts (`session_compaction.py:94-943`) on
//! the cases of the reference's `test_session_compaction.py`.

#[path = "ctx/mod.rs"]
mod ctx;

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

use futures::future::BoxFuture;
use protocore::contracts::types::{
    COMPACTION_LEDGER_METADATA_KEY, COMPACTION_SUMMARY_METADATA_KEY, ContentBlock, Message,
    MessageOrigin, MessageRole, OPERATOR_WORDS_METADATA_KEY, StopReason, TextBlock,
    ToolResultBlock, ToolUseBlock,
};
use protocore::exec::cancel::Detach;
use protocore::exec::clock::TokioTimer;
use protocore::exec::lock::{Level, LevelLock};
use protocore::ports::contract::{LLMRequest, LLMResponse};
use protocore::ports::llm::{LlmProvider, ProviderStream, Summariser};
use protocore::ports::{CallCx, PortError, PortFuture, native};
use protocore::runtime::context::session_compaction::{
    CancelFlag, CompactArgs, CompactionHold, CompactionHoldPolicy, CompactionProgress,
    SessionCompactionError, SessionCompactionSettings, SummaryPrompts, clip_middle,
    compact_session, joined, leading_summaries, pack, render_for_summary, session_compaction_cut,
    split_transcript, validate_sections,
};
use serde_json::{Map, Value};

const GOOD: &str = "## Facts\n- the port is 8080\n## Open\n- nothing";

fn sections() -> Vec<String> {
    vec!["Facts".to_string(), "Open".to_string()]
}

fn prompts() -> SummaryPrompts {
    SummaryPrompts {
        sections: sections(),
        ..SummaryPrompts::default()
    }
}

struct Spawn;

impl Detach for Spawn {
    fn detach(&self, work: BoxFuture<'static, ()>) {
        tokio::spawn(work);
    }
}

type Reply = Box<dyn Fn(&LLMRequest) -> Result<String, PortError> + Send + Sync>;

/// A provider whose `complete_text` answers from a script and records what it
/// was asked.
struct Scripted {
    reply: Reply,
    requests: LevelLock<Vec<LLMRequest>>,
    in_flight: AtomicI64,
    max_in_flight: AtomicI64,
    delay: Option<std::time::Duration>,
    calls: AtomicUsize,
}

impl Scripted {
    fn new(
        reply: impl Fn(&LLMRequest) -> Result<String, PortError> + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            reply: Box::new(reply),
            requests: LevelLock::new(Level::Cell, Vec::new()),
            in_flight: AtomicI64::new(0),
            max_in_flight: AtomicI64::new(0),
            delay: None,
            calls: AtomicUsize::new(0),
        })
    }

    fn saying(text: &'static str) -> Arc<Self> {
        Self::new(move |_| Ok(text.to_string()))
    }

    fn slow(
        delay_ms: u64,
        reply: impl Fn(&LLMRequest) -> Result<String, PortError> + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            reply: Box::new(reply),
            requests: LevelLock::new(Level::Cell, Vec::new()),
            in_flight: AtomicI64::new(0),
            max_in_flight: AtomicI64::new(0),
            delay: Some(std::time::Duration::from_millis(delay_ms)),
            calls: AtomicUsize::new(0),
        })
    }

    fn requests(&self) -> Vec<LLMRequest> {
        self.requests.with(|r| r.clone())
    }

    fn body(request: &LLMRequest) -> String {
        request.messages.last().expect("a message").text()
    }
}

impl LlmProvider for Scripted {
    fn stream_with_tools<'a>(
        &'a self,
        _: &CallCx,
        _: LLMRequest,
    ) -> PortFuture<'a, ProviderStream> {
        unreachable!("not used")
    }

    fn complete_structured<'a>(
        &'a self,
        _: &CallCx,
        _: LLMRequest,
        _: Map<String, Value>,
    ) -> PortFuture<'a, LLMResponse> {
        unreachable!("not used")
    }

    fn complete_text<'a>(&'a self, _: &CallCx, request: LLMRequest) -> PortFuture<'a, LLMResponse> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.requests.with(|r| r.push(request.clone()));
        native(async move {
            let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_in_flight.fetch_max(now, Ordering::SeqCst);
            if let Some(delay) = self.delay {
                tokio::time::sleep(delay).await;
            }
            let answer = (self.reply)(&request);
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
            answer.map(|text| LLMResponse {
                message: Message::text_message(MessageRole::Assistant, text),
                stop_reason: StopReason::EndTurn,
                usage: Default::default(),
            })
        })
    }

    fn count_tokens(&self, _: &CallCx, text: &str, _: Option<&str>) -> Result<i64, PortError> {
        Ok((text.len() / 4).max(1) as i64)
    }
}

fn user(text: &str) -> Arc<Message> {
    Arc::new(Message::text_message(MessageRole::User, text))
}

fn with_metadata(message: Message, key: &str, value: Value) -> Arc<Message> {
    let mut message = message;
    message.metadata.insert(key.to_string(), value);
    Arc::new(message)
}

fn assistant(text: &str) -> Arc<Message> {
    Arc::new(Message::text_message(MessageRole::Assistant, text))
}

fn exchange(n: usize, size: usize) -> Vec<Arc<Message>> {
    let call = format!("call-{n}");
    vec![
        user(&format!("task {n} {}", "u".repeat(size))),
        Arc::new(Message::new(
            MessageRole::Assistant,
            vec![
                ContentBlock::Text(TextBlock::new(format!("looking {n}"))),
                ContentBlock::ToolUse(ToolUseBlock {
                    tool_call_id: call.clone(),
                    name: "Read".into(),
                    arguments_json: r#"{"path": "a.py"}"#.into(),
                }),
            ],
        )),
        Arc::new(Message::new(
            MessageRole::Tool,
            vec![ContentBlock::ToolResult(ToolResultBlock::new(
                call,
                format!("result {n} {}", "r".repeat(size)),
            ))],
        )),
        assistant(&format!("answer {n} {}", "a".repeat(size))),
    ]
}

fn history(turns: usize, size: usize) -> Vec<Arc<Message>> {
    (0..turns).flat_map(|n| exchange(n, size)).collect()
}

fn args(rungs: Vec<Summariser>) -> CompactArgs {
    let mut args = CompactArgs::new(rungs, Arc::new(TokioTimer::new()), Arc::new(Spawn));
    args.prompts = Some(prompts());
    args
}

fn rung(provider: &Arc<Scripted>, model: &str) -> Summariser {
    Summariser {
        provider: provider.clone(),
        model: model.to_string(),
        label: String::new(),
    }
}

fn cx_for(provider: &Arc<Scripted>) -> (CallCx, Box<dyn std::any::Any>) {
    ctx::harness::cx_with(provider.clone(), ctx::harness::memory_blobs())
}

fn llm_error(class: &'static str, message: &str, retryable: bool) -> PortError {
    // The family member the class chain names; the retry flag is the class
    // default of `LLMProviderError` (retryable) or `LLMError` (not).
    let _ = retryable;
    PortError::exception(
        [
            class,
            "protocore.contracts.llm.LLMError",
            "builtins.Exception",
            "builtins.BaseException",
        ],
        message.to_string(),
    )
}

const PROVIDER_ERROR: &str = "protocore.contracts.llm.LLMProviderError";
const RATE_LIMIT: &str = "protocore.contracts.llm.LLMRateLimitError";
const BASE_ERROR: &str = "protocore.contracts.llm.LLMError";

// ---- the summary itself ---------------------------------------------------------------

#[tokio::test]
async fn a_short_history_is_summarised_in_one_call() {
    let provider = Scripted::saying(GOOD);
    let (cx, _g) = cx_for(&provider);
    let hist = history(3, 40);
    let mut call = args(vec![rung(&provider, "small")]);
    call.keep_recent_messages = 4;

    let result = compact_session(&cx, &hist, call).await.unwrap();

    let requests = provider.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].model, "small");
    assert_eq!(result.summary.origin(), MessageOrigin::Compaction);
    assert!(result.summary.text().contains("the port is 8080"));
    let history_after = result.history();
    assert_eq!(history_after.len(), 5);
    for (a, b) in history_after[1..].iter().zip(&hist[hist.len() - 4..]) {
        assert!(Arc::ptr_eq(a, b), "the kept tail is the very same objects");
    }
    assert_eq!((result.replaced(), result.kept()), (8, 4));
    assert_eq!(result.summariser, "small");
    assert!(result.section_problem.is_empty());
    let body = Scripted::body(&requests[0]);
    assert!(body.contains("task 0"));
    assert!(!body.contains("task 2"), "the kept tail is not summarised");
    // The request is built the pin's way.
    assert_eq!(requests[0].temperature, Some(0.2));
    assert_eq!(requests[0].max_tokens, 6000);
}

#[tokio::test]
async fn the_previous_summary_is_the_base_to_update() {
    let provider = Scripted::saying(GOOD);
    let (cx, _g) = cx_for(&provider);
    let first = compact_session(&cx, &history(3, 40), args(vec![rung(&provider, "m")]))
        .await
        .unwrap();
    let mut grown = first.history();
    grown.extend(history(2, 40));

    compact_session(&cx, &grown, args(vec![rung(&provider, "m")]))
        .await
        .unwrap();

    let requests = provider.requests();
    let body = Scripted::body(requests.last().unwrap());
    assert!(body.contains("<previous-summary>"));
    let (base, transcript) = body.split_once("</previous-summary>").unwrap();
    assert!(base.contains("the port is 8080"));
    assert!(
        !transcript.contains("the port is 8080"),
        "the base is not summarised again as transcript"
    );
    assert!(body.contains(&prompts().base_rule[..40]));
}

#[tokio::test]
async fn a_long_history_is_summarised_in_parts_merged_in_rounds() {
    let provider = Scripted::slow(10, |request| {
        let text = Scripted::body(request);
        if text.split('\n').next().unwrap_or("").contains("PART") {
            Ok(format!("## Facts\n- {}\n## Open\n- x", "n".repeat(900)))
        } else {
            Ok(GOOD.to_string())
        }
    });
    let (cx, _g) = cx_for(&provider);
    let stages = Arc::new(LevelLock::new(Level::Cell, Vec::<String>::new()));
    let mut call = args(vec![rung(&provider, "m")]);
    call.prompts = Some(SummaryPrompts {
        sections: sections(),
        part: "PART {index} of {total}. {sections}".to_string(),
        ..SummaryPrompts::default()
    });
    call.settings = Some(SessionCompactionSettings {
        chunk_tokens: 300,
        parallel_calls: 3,
        ..SessionCompactionSettings::default()
    });
    let seen = stages.clone();
    call.progress = Some(Arc::new(move |_cx: &CallCx, update: CompactionProgress| {
        let seen = seen.clone();
        native(async move {
            seen.with(|s| s.push(update.stage));
            Ok(())
        })
    }));

    let result = compact_session(&cx, &history(30, 200), call).await.unwrap();

    assert!(result.parts > 3, "{}", result.parts);
    assert!(result.merge_rounds >= 1);
    assert!(provider.max_in_flight.load(Ordering::SeqCst) <= 3);
    let stages = stages.with(|s| s.clone());
    assert_eq!(stages.first().map(String::as_str), Some("summarising"));
    assert!(stages.iter().any(|s| s == "merging"));
    assert_eq!(stages.last().map(String::as_str), Some("writing"));
    assert!(result.summary_text.contains("the port is 8080"));
}

#[tokio::test]
async fn sections_are_checked_once_more_then_accepted_with_a_warning() {
    let provider = Scripted::saying("## Facts\n- only facts");
    let (cx, _g) = cx_for(&provider);

    let result = compact_session(&cx, &history(2, 40), args(vec![rung(&provider, "m")]))
        .await
        .unwrap();

    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    let second = Scripted::body(&requests[1]);
    assert!(second.contains("## Open") && second.contains("rejected"));
    assert!(!result.section_problem.is_empty());
    assert!(result.summary_text.contains("only facts"));
}

#[test]
fn validate_sections_names_what_is_wrong() {
    let s = sections();
    assert_eq!(validate_sections(GOOD, &s), "");
    assert!(validate_sections("## Facts\n", &s).contains("appears 0 times"));
    assert!(validate_sections("## Facts\n## Facts\n## Open\n", &s).contains("appears 2 times"));
    assert!(validate_sections("## Open\n## Facts\n", &s).contains("order"));
    assert_eq!(validate_sections("anything", &[]), "");
}

#[tokio::test]
async fn scaffolding_and_the_ledger_stay_out_of_the_transcript() {
    let ledger = with_metadata(
        Message::text_message(MessageRole::User, "LEDGER BODY"),
        COMPACTION_LEDGER_METADATA_KEY,
        serde_json::json!({"v": 1}),
    );
    let nudge = with_metadata(
        Message::text_message(MessageRole::User, "NUDGE BODY"),
        protocore::contracts::types::SYNTHETIC_RECOVERY_METADATA_KEY,
        Value::String("terminal_tool_nudge".into()),
    );
    let mut hist = exchange(0, 40);
    hist.push(ledger);
    hist.push(nudge);
    hist.extend(exchange(1, 40));

    let rendered = render_for_summary(&hist, &SessionCompactionSettings::default());

    assert!(!rendered.transcript.contains("LEDGER BODY"));
    assert!(!rendered.transcript.contains("NUDGE BODY"));
    assert!(rendered.transcript.contains("[tool call] Read"));
    assert!(rendered.transcript.contains("[tool result]"));
    assert_eq!(rendered.previous, "");
}

#[tokio::test]
async fn the_ledger_is_carried_past_the_summariser_verbatim() {
    let provider = Scripted::saying(GOOD);
    let (cx, _g) = cx_for(&provider);
    let ledger = with_metadata(
        Message::text_message(MessageRole::User, "LEDGER BODY"),
        COMPACTION_LEDGER_METADATA_KEY,
        serde_json::json!({"v": 1}),
    );
    let mut hist = exchange(0, 40);
    hist.push(ledger.clone());
    hist.extend(exchange(1, 40));
    hist.extend(exchange(2, 40));
    let mut call = args(vec![rung(&provider, "m")]);
    call.keep_recent_messages = 4;

    let result = compact_session(&cx, &hist, call).await.unwrap();

    let after = result.history();
    assert!(Arc::ptr_eq(&after[1], &ledger));
    assert_eq!(after.len(), 6);
}

#[tokio::test]
async fn the_operator_words_and_a_decoration_are_kept() {
    let provider = Scripted::saying(GOOD);
    let (cx, _g) = cx_for(&provider);
    let mut call = args(vec![rung(&provider, "m")]);
    call.decorate = Some(Arc::new(
        |_: &CallCx, text: &str, summarised: &[Arc<Message>]| {
            Ok(format!(
                "{text}\n\n## Quoted\n{} messages",
                summarised.len()
            ))
        },
    ));

    let result = compact_session(&cx, &history(2, 40), call).await.unwrap();

    assert!(result.summary_text.contains("8 messages"));
    let words = result
        .summary
        .metadata
        .get(OPERATOR_WORDS_METADATA_KEY)
        .and_then(Value::as_array)
        .unwrap();
    assert!(
        words
            .iter()
            .any(|w| w.as_str().unwrap().starts_with("task 0"))
    );
    assert_eq!(
        result.summary.metadata.get(COMPACTION_SUMMARY_METADATA_KEY),
        Some(&Value::Bool(true))
    );
}

// ---- the ladder and the retries ---------------------------------------------------------------

#[tokio::test]
async fn a_failed_rung_hands_over_and_is_reported() {
    let weak = Scripted::new(|_| Err(llm_error(BASE_ERROR, "refused", false)));
    let strong = Scripted::saying(GOOD);
    let (cx, _g) = cx_for(&strong);

    let result = compact_session(
        &cx,
        &history(2, 40),
        args(vec![rung(&weak, "weak"), rung(&strong, "strong")]),
    )
    .await
    .unwrap();

    assert_eq!(result.summariser, "strong");
    assert_eq!(result.failures, ["weak: refused"]);
}

#[tokio::test]
async fn every_rung_failing_raises_with_one_entry_per_rung() {
    let a = Scripted::new(|_| Err(llm_error(BASE_ERROR, "no", false)));
    let b = Scripted::saying("");
    let (cx, _g) = cx_for(&a);

    let error = compact_session(
        &cx,
        &history(2, 40),
        args(vec![rung(&a, "a"), rung(&b, "b")]),
    )
    .await
    .unwrap_err();

    match error {
        SessionCompactionError::Failed(failures) => {
            assert_eq!(failures, ["a: no", "b: b returned an empty summary"]);
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_transient_failure_is_asked_again_after_the_pause() {
    let tries = Arc::new(AtomicUsize::new(0));
    let counted = tries.clone();
    let provider = Scripted::new(move |_| {
        if counted.fetch_add(1, Ordering::SeqCst) < 2 {
            Err(llm_error(PROVIDER_ERROR, "502", true))
        } else {
            Ok(GOOD.to_string())
        }
    });
    let (cx, _g) = cx_for(&provider);
    let pauses = Arc::new(LevelLock::new(Level::Cell, Vec::<f64>::new()));
    let mut call = args(vec![rung(&provider, "m")]);
    let seen = pauses.clone();
    call.sleep = Some(Arc::new(move |_: &CallCx, seconds: f64| {
        let seen = seen.clone();
        native(async move {
            seen.with(|p| p.push(seconds));
            Ok(())
        })
    }));

    compact_session(&cx, &history(2, 40), call).await.unwrap();

    assert_eq!(tries.load(Ordering::SeqCst), 3);
    assert_eq!(pauses.with(|p| p.clone()), [5.0, 20.0]);
}

#[tokio::test]
async fn a_rate_limit_goes_back_to_the_ladder_without_a_retry() {
    let limited = Scripted::new(|_| Err(llm_error(RATE_LIMIT, "429", true)));
    let fine = Scripted::saying(GOOD);
    let (cx, _g) = cx_for(&fine);
    let mut call = args(vec![rung(&limited, "a"), rung(&fine, "b")]);
    call.sleep = Some(Arc::new(|_: &CallCx, _| {
        unreachable!("no pause for a quota")
    }));

    let result = compact_session(&cx, &history(2, 40), call).await.unwrap();

    assert_eq!(limited.calls.load(Ordering::SeqCst), 1);
    assert_eq!(result.summariser, "b");
}

// ---- nothing to do, cancel ----------------------------------------------------------------------

#[tokio::test]
async fn nothing_to_compact_is_said() {
    let provider = Scripted::saying(GOOD);
    let (cx, _g) = cx_for(&provider);
    let mut call = args(vec![rung(&provider, "m")]);
    call.keep_recent_messages = 100;

    let error = compact_session(&cx, &history(2, 40), call)
        .await
        .unwrap_err();
    assert!(
        matches!(error, SessionCompactionError::NothingToCompact(_)),
        "{error:?}"
    );
    let error = compact_session(&cx, &[], args(vec![rung(&provider, "m")]))
        .await
        .unwrap_err();
    assert!(matches!(error, SessionCompactionError::NothingToCompact(_)));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
}

struct Flag(std::sync::atomic::AtomicBool);

impl CancelFlag for Flag {
    fn is_set(&self, _: &CallCx) -> Result<bool, PortError> {
        Ok(self.0.load(Ordering::SeqCst))
    }

    fn wait<'a>(&'a self, _: &CallCx) -> PortFuture<'a, ()> {
        native(async move {
            while !self.0.load(Ordering::SeqCst) {
                tokio::time::sleep(std::time::Duration::from_millis(1)).await;
            }
            Ok(())
        })
    }
}

#[tokio::test]
async fn a_cancel_set_before_the_start_makes_no_call() {
    let provider = Scripted::saying(GOOD);
    let (cx, _g) = cx_for(&provider);
    let mut call = args(vec![rung(&provider, "m")]);
    call.cancel = Some(Arc::new(Flag(true.into())));

    let error = compact_session(&cx, &history(2, 40), call)
        .await
        .unwrap_err();

    assert!(
        matches!(error, SessionCompactionError::Cancelled(_)),
        "{error:?}"
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_cancel_during_a_call_stops_it() {
    let provider = Scripted::slow(500, |_| Ok(GOOD.to_string()));
    let (cx, _g) = cx_for(&provider);
    let flag = Arc::new(Flag(false.into()));
    let mut call = args(vec![rung(&provider, "m")]);
    call.cancel = Some(flag.clone());
    let setter = flag.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        setter.0.store(true, Ordering::SeqCst);
    });

    let error = compact_session(&cx, &history(2, 40), call)
        .await
        .unwrap_err();

    assert!(
        matches!(error, SessionCompactionError::Cancelled(_)),
        "{error:?}"
    );
}

// ---- the pure parts -------------------------------------------------------------------------------

#[test]
fn the_cut_moves_back_to_a_turn_boundary() {
    let hist = history(4, 40);
    // 16 messages; 5 asked kept -> index 11, back to the user turn at 8... 12 is a user turn.
    assert_eq!(session_compaction_cut(&hist, 0, 0, None), 16);
    assert_eq!(session_compaction_cut(&hist, 4, 0, None), 12);
    assert_eq!(session_compaction_cut(&hist, 5, 0, None), 8);
    assert_eq!(session_compaction_cut(&hist, 100, 0, None), 0);
}

#[test]
fn leading_summaries_counts_only_the_head() {
    let summary = with_metadata(
        Message::text_message(
            MessageRole::User,
            "<compacted-turn id='x'>\nS\n</compacted-turn>",
        ),
        COMPACTION_SUMMARY_METADATA_KEY,
        Value::Bool(true),
    );
    let mut hist = vec![summary.clone(), summary.clone()];
    hist.extend(exchange(0, 4));
    hist.push(summary);
    assert_eq!(leading_summaries(&hist), 2);
    let rendered = render_for_summary(&hist, &SessionCompactionSettings::default());
    assert_eq!(rendered.previous, "S\n\nS");
    assert!(rendered.transcript.contains("[summary of earlier turns] S"));
}

#[test]
fn text_is_split_on_line_ends_and_long_lines_inside() {
    assert_eq!(split_transcript("abc", 10), ["abc"]);
    assert_eq!(split_transcript("aa\nbb\ncc", 5), ["aa", "bb", "cc"]);
    assert_eq!(split_transcript("a\nb\nc\nd", 6), ["a\nb\nc", "d"]);
    assert_eq!(split_transcript(&"x".repeat(7), 3), ["xxx", "xxx", "x"]);
    assert_eq!(split_transcript("a\nb", 0), ["a", "b"]);
}

#[test]
fn notes_are_packed_two_at_least() {
    let notes: Vec<String> = ["aaaa", "bbbb", "cccc", "dd"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    assert_eq!(pack(&notes, 6), [vec!["aaaa", "bbbb"], vec!["cccc", "dd"]]);
    assert_eq!(
        joined(&["x".to_string(), String::new(), "z".to_string()]),
        "<part 1>\nx\n</part 1>\n\n<part 3>\nz\n</part 3>"
    );
}

#[test]
fn a_text_is_clipped_in_the_middle() {
    assert_eq!(clip_middle("abcdef", 6), "abcdef");
    assert_eq!(clip_middle("abcdefgh", 4), "ab … [4 chars left out] … gh");
}

#[test]
fn a_failure_holds_for_a_doubling_while_capped() {
    let policy = CompactionHoldPolicy {
        retry_seconds: 60.0,
        retry_max_seconds: 200.0,
        growth_ratio: 0.1,
        ..CompactionHoldPolicy::default()
    };
    let first = policy.after_failure(None, 1_000, 0.0);
    assert_eq!((first.failures, first.until), (1, Some(60.0)));
    assert_eq!(first.reason, "failed");
    let second = policy.after_failure(Some(&first), 1_000, 100.0);
    assert_eq!(second.until, Some(220.0));
    let third = policy.after_failure(Some(&second), 1_000, 300.0);
    assert_eq!(third.until, Some(500.0));
}

#[test]
fn a_hold_ends_when_the_prompt_has_grown_or_the_time_is_up() {
    let policy = CompactionHoldPolicy::default();
    let hold = CompactionHold {
        prompt_tokens: 1_000,
        failures: 1,
        until: Some(100.0),
        reason: "failed".into(),
    };
    assert!(policy.holds(Some(&hold), 1_050, 10_000, 50.0));
    assert!(!policy.holds(Some(&hold), 1_050, 10_000, 150.0));
    assert!(!policy.holds(Some(&hold), 2_000, 10_000, 50.0));
    assert!(!policy.holds(None, 1_050, 10_000, 50.0));
    let freed_little = policy
        .after_pass(None, 1_000, 950, 5_000)
        .expect("a hold for little freed");
    assert_eq!(
        (freed_little.reason.as_str(), freed_little.until),
        ("freed_little", None)
    );
    assert!(policy.after_pass(None, 1_000, 500, 5_000).is_none());
}

#[test]
fn the_summary_words_scale_with_the_window() {
    let settings = SessionCompactionSettings::default();
    assert_eq!(settings.words_for(0), 1200);
    assert_eq!(settings.words_for(400_000), 4000);
    assert_eq!(settings.words_for(10_000_000), 8000);
    assert_eq!(settings.output_tokens_for(1200), 6000);
    assert_eq!(settings.output_tokens_for(10_000), 31_000);
    assert_eq!(settings.output_tokens_for(1_000_000), 32_000);
}

#[test]
fn the_rules_name_the_headings() {
    let rules = prompts().rules().unwrap();
    assert!(rules.contains("## Facts · ## Open"), "{rules}");
}
