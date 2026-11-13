// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The outbound request pipeline: one walk over the history, each stage
//! seeing the previous stage's message as a `Cow`, untouched messages shared
//! with the history, and the request built from the shared messages.
//!
//! `cargo test --release -p protocore --test ctx_outbound -- --ignored
//! --nocapture` prints the cost of building a request at 0, 1k and 3k
//! messages (and at 5k and 8k, past the estimate memo's 4096 entries), and
//! of the compaction tiers' planning at the same lengths.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Instant;

use protocore::contracts::runtime_constants::LoopConstants;
use protocore::contracts::tool_roles::{ToolArgumentSlot, ToolRole, ToolRoleMap};
use protocore::contracts::types::{
    ContentBlock, Message, MessageRole, TextBlock, ToolResultBlock, ToolResultImage, ToolUseBlock,
};
use protocore::ports::PortError;
use protocore::ports::history::HistorySnapshot;
use protocore::runtime::context::compaction::{
    estimate_history_tokens, estimate_history_tokens_both,
};
use protocore::runtime::query::request::{
    EvictionStage, ImageRetentionStage, OutboundPipeline, RequestArgs, ViewCache,
    build_llm_request, shared_messages,
};
use protocore::runtime::request_budget::{
    estimate_request_prompt_tokens_from, fit_request_to_context, fit_request_to_prompt_tokens,
};
use protocore::runtime::result_eviction::evict_history_for_llm;
use protocore::runtime::tool_image_retention::retain_recent_tool_images;
use serde_json::{Map, Value};

fn render(name: &str, context: &Map<String, Value>) -> Result<String, PortError> {
    Ok(format!("[{name} {}]", Value::Object(context.clone())))
}

fn roles() -> ToolRoleMap {
    ToolRoleMap::declare(
        vec![
            ("Read".to_string(), vec![ToolRole::ReadsPath]),
            ("Write".to_string(), vec![ToolRole::WritesPath]),
            ("Shot".to_string(), vec![]),
        ],
        Vec::<(ToolArgumentSlot, Vec<String>)>::new(),
    )
}

fn image() -> ToolResultImage {
    ToolResultImage {
        blob_ref: Some("blob://shot".into()),
        data: None,
        mime_type: "image/png".into(),
        width: Some(10),
        height: Some(10),
        metadata: Map::new(),
    }
}

/// A transcript of `n` messages: a user turn, then rounds of a tool call and
/// its result - reads, writes of the same files, screenshots.
fn transcript(n: usize) -> HistorySnapshot {
    let mut history = HistorySnapshot::new();
    let mut i = 0usize;
    while history.len() < n {
        if history.len().is_multiple_of(20) {
            history.push(Message::text_message(
                MessageRole::User,
                format!(
                    "Please look at module {i} and fix the failing test near line {}",
                    i * 7
                ),
            ));
            i += 1;
            continue;
        }
        let id = format!("call_{i}");
        let (name, args) = match i % 4 {
            0 => (
                "Write",
                format!(r#"{{"path": "src/m{}.rs", "content": "x"}}"#, i % 13),
            ),
            1 => ("Shot", r#"{"url": "http://localhost:8080/"}"#.to_string()),
            _ => ("Read", format!(r#"{{"path": "./src/m{}.rs"}}"#, i % 13)),
        };
        history.push(Message::new(
            MessageRole::Assistant,
            vec![
                ContentBlock::Text(TextBlock::new(format!("Step {i}: checking the next file."))),
                ContentBlock::ToolUse(ToolUseBlock {
                    tool_call_id: id.clone(),
                    name: name.into(),
                    arguments_json: args,
                }),
            ],
        ));
        let mut result = ToolResultBlock::new(id, "fn main() { println!(\"hi\"); }\n".repeat(30));
        if name == "Shot" {
            result.images = vec![image()];
        }
        history.push(Message::new(
            MessageRole::Tool,
            vec![ContentBlock::ToolResult(result)],
        ));
        i += 1;
    }
    history
}

fn rc() -> LoopConstants {
    LoopConstants {
        result_eviction_enabled: true,
        tool_result_image_keep: Some(3),
        tool_result_image_evict_batch: 2,
        model_context_window: 10_000_000,
        ..LoopConstants::default()
    }
}

/// Everything a request build does on the context side, from the history to
/// the fitted request.
fn build_request(
    history: &HistorySnapshot,
    rc: &LoopConstants,
    cache: &mut ViewCache,
) -> (protocore::contracts::llm::LLMRequest, usize) {
    let roles = roles();
    let pinned = HashSet::new();
    let mut eviction = EvictionStage::new(history, rc, &pinned, &roles);
    let mut images = ImageRetentionStage::new(rc);
    let mut render = render;
    let (view, stats) = OutboundPipeline::new()
        .stage(&mut eviction)
        .stage(&mut images)
        .run(shared_messages(history), &mut render, cache)
        .expect("renders");
    // The history is sized once: the calibrated number for the caller, the
    // uncalibrated one for the fit.
    let (_, raw) = estimate_history_tokens_both(view.iter(), rc);
    let request = build_llm_request(RequestArgs {
        model: "m".into(),
        messages: view,
        max_tokens: 1024,
        ..RequestArgs::default()
    })
    .expect("paired");
    let prompt = estimate_request_prompt_tokens_from(&request, rc, raw);
    let fitted = fit_request_to_prompt_tokens(request, rc, prompt).expect("fits");
    (fitted, stats.rewritten)
}

#[test]
fn one_walk_matches_the_passes_one_after_another() {
    let rc = rc();
    let history = transcript(300);
    let roles = roles();
    let pinned = HashSet::new();
    let mut render_a = render;
    let (evicted_view, evicted_ids) =
        evict_history_for_llm(&history, &rc, &mut render_a, &pinned, &roles).unwrap();
    let sequential = retain_recent_tool_images(&evicted_view, &rc, &mut render_a).unwrap();

    let mut eviction = EvictionStage::new(&history, &rc, &pinned, &roles);
    let mut images = ImageRetentionStage::new(&rc);
    let mut render_b = render;
    let (view, stats) = OutboundPipeline::new()
        .stage(&mut eviction)
        .stage(&mut images)
        .run(
            shared_messages(&history),
            &mut render_b,
            &mut ViewCache::new(),
        )
        .unwrap();
    assert_eq!(eviction.evicted, evicted_ids);
    assert_eq!(view.len(), sequential.len());
    for (a, b) in view.iter().zip(&sequential) {
        assert_eq!(a.as_ref(), b.as_ref());
    }
    // Untouched messages are the history's own allocations.
    let mut shared = 0;
    for (i, message) in view.iter().enumerate() {
        if Arc::ptr_eq(message, history.get_shared(i).unwrap()) {
            shared += 1;
        }
    }
    assert_eq!(shared + stats.rewritten, view.len());
    assert!(stats.rewritten > 0 && shared > 0);
    // A message both stages rewrite is still one copy.
    assert!(stats.rewrites >= stats.rewritten);
}

#[test]
fn the_evicted_history_is_the_evicted_view_and_the_list_itself_when_nothing_goes() {
    let roles = roles();
    let pinned = HashSet::new();
    let history = transcript(300);
    // With results to evict: the same messages as the view, rewritten ones
    // equal, the others the history's own.
    let rc = rc();
    let mut render_a = render;
    let (view, ids) = evict_history_for_llm(&history, &rc, &mut render_a, &pinned, &roles).unwrap();
    let mut render_b = render;
    let (as_history, same_ids) = protocore::runtime::result_eviction::evicted_history(
        &history,
        &rc,
        &mut render_b,
        &pinned,
        &roles,
    )
    .unwrap();
    assert!(!ids.is_empty());
    assert_eq!(same_ids, ids);
    assert_eq!(as_history.len(), view.len());
    for (index, wanted) in view.iter().enumerate() {
        let got = as_history.get_shared(index).unwrap();
        assert_eq!(got.as_ref(), wanted.as_ref(), "message {index}");
        assert_eq!(
            Arc::ptr_eq(got, history.get_shared(index).unwrap()),
            Arc::ptr_eq(wanted, history.get_shared(index).unwrap()),
            "message {index} is shared in one and copied in the other"
        );
    }
    // With nothing to evict (eviction off, or no result that qualifies):
    // the list itself, not a copy of it.
    for quiet in [
        LoopConstants::default(),
        LoopConstants {
            result_eviction_enabled: true,
            ..LoopConstants::default()
        },
    ] {
        let plain: HistorySnapshot = (0..200)
            .map(|i| Message::text_message(MessageRole::User, format!("m{i}")))
            .collect();
        let mut render_c = render;
        let (view, ids) =
            evict_history_for_llm(&plain, &quiet, &mut render_c, &pinned, &roles).unwrap();
        let mut render_d = render;
        let (as_history, same_ids) = protocore::runtime::result_eviction::evicted_history(
            &plain,
            &quiet,
            &mut render_d,
            &pinned,
            &roles,
        )
        .unwrap();
        assert!(ids.is_empty() && same_ids.is_empty());
        assert!(as_history.ptr_eq(&plain));
        assert_eq!(view.len(), plain.len());
        assert!(
            view.iter()
                .zip(plain.iter_shared())
                .all(|(a, b)| Arc::ptr_eq(a, b))
        );
    }
}

/// The image pass over a view its caller hands over: a view it leaves
/// alone is that list, and one it changes holds what the copying pass
/// writes, the messages left alone still the list's own.
#[test]
fn the_image_pass_copies_no_view_it_leaves_alone() {
    use protocore::runtime::tool_image_retention::retain_recent_tool_images_in;
    let mut keep_all = rc();
    keep_all.tool_result_image_keep = Some(10_000);
    let mut keep_few = rc();
    keep_few.tool_result_image_keep = Some(1);
    keep_few.tool_result_image_evict_batch = 1;
    let view = shared_messages(&transcript(200));
    let mut render_fn = render;

    let owned = view.clone();
    let owned_buffer = owned.as_ptr();
    let left = retain_recent_tool_images_in(owned, &keep_all, &mut render_fn).unwrap();
    assert_eq!(
        left.as_ptr(),
        owned_buffer,
        "nothing to take out: the list itself"
    );
    assert!(left.iter().zip(&view).all(|(a, b)| Arc::ptr_eq(a, b)));

    let copied = retain_recent_tool_images(&view, &keep_few, &mut render_fn).unwrap();
    let in_place = retain_recent_tool_images_in(view.clone(), &keep_few, &mut render_fn).unwrap();
    assert_eq!(in_place, copied);
    let rewritten = in_place
        .iter()
        .zip(&view)
        .filter(|(a, b)| !Arc::ptr_eq(a, b))
        .count();
    assert!(rewritten > 0, "the transcript's screenshots leave the view");
    for ((a, b), source) in in_place.iter().zip(&copied).zip(&view) {
        assert_eq!(Arc::ptr_eq(a, source), Arc::ptr_eq(b, source));
    }
}

#[test]
fn the_request_holds_the_view_without_copies() {
    let rc = rc();
    let history = transcript(200);
    let mut cache = ViewCache::new();
    let (first, _) = build_request(&history, &rc, &mut cache);
    let (request, rewritten) = build_request(&history, &rc, &mut cache);
    assert_eq!(first, request);
    for (a, b) in first.messages.iter().zip(&request.messages) {
        assert!(Arc::ptr_eq(a, b), "a rewrite is reused, not made again");
    }
    let shared = request
        .messages
        .iter()
        .enumerate()
        .filter(|(i, m)| Arc::ptr_eq(m, history.get_shared(*i).unwrap()))
        .count();
    assert_eq!(shared + rewritten, request.messages.len());
}

#[test]
fn one_sizing_of_the_history_fits_the_request_as_the_fit_s_own_does() {
    let rc = LoopConstants {
        token_estimate_calibration: 1.37,
        ..rc()
    };
    for n in [0usize, 50, 5000] {
        let history = transcript(n);
        let view = shared_messages(&history);
        let (calibrated, raw) = estimate_history_tokens_both(view.iter(), &rc);
        assert_eq!(calibrated, estimate_history_tokens(view.iter(), &rc));
        let request = build_llm_request(RequestArgs {
            model: "m".into(),
            messages: view,
            max_tokens: 1024,
            ..RequestArgs::default()
        })
        .expect("paired");
        let prompt = estimate_request_prompt_tokens_from(&request, &rc, raw);
        assert_eq!(
            fit_request_to_prompt_tokens(request.clone(), &rc, prompt).expect("fits"),
            fit_request_to_context(request, &rc).expect("fits")
        );
    }
}

fn median(mut samples: Vec<f64>) -> f64 {
    samples.sort_by(f64::total_cmp);
    samples[samples.len() / 2]
}

#[test]
#[ignore = "timing; run in release with --ignored --nocapture"]
fn request_build_cost_by_history_length() {
    let rc = rc();
    println!("history  cold_ms  warm_ms  append_ms  p_max_ms  rewritten");
    for n in [0usize, 1000, 3000, 5000, 8000] {
        let mut history = transcript(n);
        let mut cache = ViewCache::new();
        let start = Instant::now();
        let (_, rewritten) = build_request(&history, &rc, &mut cache);
        let cold = start.elapsed().as_secs_f64() * 1e3;
        let mut warm = Vec::new();
        for _ in 0..20 {
            let start = Instant::now();
            let _ = build_request(&history, &rc, &mut cache);
            warm.push(start.elapsed().as_secs_f64() * 1e3);
        }
        let mut append = Vec::new();
        for k in 0..20 {
            history.push(Message::text_message(
                MessageRole::User,
                format!("next {k}"),
            ));
            let start = Instant::now();
            let _ = build_request(&history, &rc, &mut cache);
            append.push(start.elapsed().as_secs_f64() * 1e3);
        }
        let worst = warm.iter().chain(&append).copied().fold(0.0, f64::max);
        println!(
            "{n:>7}  {cold:>7.3}  {:>7.3}  {:>9.3}  {worst:>8.3}  {rewritten}",
            median(warm),
            median(append)
        );
    }
}

#[test]
#[ignore = "timing; run in release with --ignored --nocapture"]
fn request_build_cost_breakdown() {
    use protocore::runtime::result_eviction::{
        EvictionPlan, pins_invalidated_by_writes, tool_names_by_call_id,
    };
    let rc = rc();
    for n in [3000usize, 8000] {
        println!("history {n}");
        let history = transcript(n);
        let roles = roles();
        let pinned = HashSet::new();
        let mut cache = ViewCache::new();
        let _ = build_request(&history, &rc, &mut cache);
        let time = |label: &str, f: &mut dyn FnMut()| {
            let mut samples = Vec::new();
            for _ in 0..30 {
                let start = Instant::now();
                f();
                samples.push(start.elapsed().as_secs_f64() * 1e3);
            }
            println!("{label:<28} {:>8.3} ms", median(samples));
        };
        time("shared_messages", &mut || {
            let _ = shared_messages(&history);
        });
        time("tool_names_by_call_id", &mut || {
            let _ = tool_names_by_call_id(history.iter());
        });
        time("pins_invalidated_by_writes", &mut || {
            let _ = pins_invalidated_by_writes(&history, &roles);
        });
        time("EvictionPlan::new", &mut || {
            let _ = EvictionPlan::new(&history, &rc, &pinned, &roles);
        });
        let view = shared_messages(&history);
        time("estimate_history_tokens", &mut || {
            let _ = estimate_history_tokens(view.iter(), &rc);
        });
        let mut eviction_only = || {
            let mut eviction = EvictionStage::new(&history, &rc, &pinned, &roles);
            let mut images = ImageRetentionStage::new(&rc);
            let mut render = render;
            let _ = OutboundPipeline::new()
                .stage(&mut eviction)
                .stage(&mut images)
                .run(shared_messages(&history), &mut render, &mut cache)
                .expect("renders");
        };
        time("pipeline run", &mut eviction_only);
        time("build_request", &mut || {
            let _ = build_request(&history, &rc, &mut cache);
        });
    }
}

#[test]
#[ignore = "timing; run in release with --ignored --nocapture"]
fn build_llm_request_alone_by_history_length() {
    println!("history  build_llm_request_us");
    for n in [0usize, 1000, 3000] {
        let history = transcript(n);
        let mut samples = Vec::new();
        for _ in 0..200 {
            let view = shared_messages(&history);
            let start = Instant::now();
            let request = build_llm_request(RequestArgs {
                model: "m".into(),
                messages: view,
                max_tokens: 1024,
                thinking_enabled: Some(true),
                reasoning_effort: Some("low".into()),
                volatile_suffix_messages: 1,
                ..RequestArgs::default()
            })
            .expect("paired");
            samples.push(start.elapsed().as_secs_f64() * 1e6);
            std::hint::black_box(request);
        }
        println!("{n:>7}  {:>8.2}", median(samples));
    }
}

#[test]
#[ignore = "timing; run in release with --ignored --nocapture"]
fn compaction_planning_cost_by_history_length() {
    use protocore::runtime::context::compaction::{
        CompactionState, FloorOptions, FoldOptions, Tier2Options, floor_has_work,
        removable_indices, tier2_has_work, tier3_has_work,
    };
    let rc = LoopConstants {
        model_context_window: 200_000,
        ..LoopConstants::default()
    };
    let state = CompactionState::default();
    println!("history  estimate_warm_ms  tier2_plan_ms  fold_plan_ms  floor_plan_ms  removable_ms");
    for n in [1000usize, 3000, 5000, 8000] {
        let history = transcript(n);
        let shared = shared_messages(&history);
        let _ = estimate_history_tokens(shared.iter(), &rc);
        let time = |f: &dyn Fn()| {
            let mut samples = Vec::new();
            for _ in 0..11 {
                let start = Instant::now();
                f();
                samples.push(start.elapsed().as_secs_f64() * 1e3);
            }
            median(samples)
        };
        let estimate = time(&|| {
            let _ = estimate_history_tokens(shared.iter(), &rc);
        });
        let tier2 = time(&|| {
            let _ = tier2_has_work(&shared, &state, &rc, &Tier2Options::default());
        });
        let fold = time(&|| {
            let _ = tier3_has_work(&shared, &rc, &FoldOptions::default());
        });
        let floor = time(&|| {
            let _ = floor_has_work(&shared, &rc, &FloorOptions::default());
        });
        let removable = time(&|| {
            let _ = removable_indices(&shared, &rc, &FloorOptions::default());
        });
        println!(
            "{n:>7}  {estimate:>16.3}  {tier2:>13.3}  {fold:>12.3}  {floor:>13.3}  {removable:>12.3}"
        );
    }
}
