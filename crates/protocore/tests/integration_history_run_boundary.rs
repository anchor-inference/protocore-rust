// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Every reader of the engine's transcript declares the scope it asks about.
//!
//! The properties the reference's guard asserts over the text of its
//! package (`tests/unit/runtime/test_history_run_boundary.py`), asserted
//! over the text of this crate. The history is a SESSION transcript: turns
//! seeded from earlier runs of the session sit in it, told apart only by
//! `SESSION_HISTORY_SEED_METADATA_KEY`, so a function that asks a question
//! about ONE run of the raw sequence gets an answer about the whole session.
//! The rule: a run-scoped question draws from
//! `runtime/query_engine/history.rs::this_run_messages` (or
//! `this_run_model_turns`, built on it), and every function that reaches the
//! transcript is declared in [`REGISTRY`] with the scope of its question.
//!
//! **What reaches the transcript.** The `history` attribute or accessor on
//! any receiver (`engine.history()`, `s.history`, `engine.history(cx)?`),
//! `history_snapshot`, and a parameter of the transcript's type
//! (`&HistorySnapshot`). Changing the transcript asks nothing of it: a read
//! followed at once by a mutating method (`.push(..)`, `.pushed(..)`,
//! `.insert(..)`, ...), an assignment to it, and a read bound to a local
//! that is only mutated and set back are not findings.
//!
//! **Claims** ([`Claim`]): `Whole` - the question is about the session by
//! definition (what goes on the wire, what must fit the window, what is
//! persisted or snapshotted, pairing calls with results); `Boundary` - the
//! function draws from `this_run_messages` / `this_run_model_turns` (or a
//! declared function that does), checked here; `RunScoped` - the function
//! reaches the raw sequence and yet answers about one run, by where it looks
//! (the tail) or what it keys on (an id the run minted), which is a claim
//! about behaviour and so names the tests that pin it; those tests name the
//! entries back in their file's `PINNED_ENTRIES`, and the two sides must
//! agree; `Accessor` - the transcript's own type or the engine's accessor,
//! which hands the transcript out and asks nothing.
//!
//! **What gets past it.** A transcript held as a plain slice or vector of
//! messages (`&[Message]`, `Vec<Arc<Message>>`) is invisible here, as an
//! unannotated parameter is to the reference's guard, and so is an engine
//! reached through a value the scan cannot follow back to `history`.
//!
//! The sweep reads what git tracks under `src/`, not the directory, and
//! refuses a scope too small to be this crate.

#[path = "integration/harness.rs"]
pub mod harness;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use protocore::contracts::types::{
    ContentBlock, Message, MessageRole, SESSION_HISTORY_SEED_METADATA_KEY, ToolResultBlock,
    ToolUseBlock,
};
use protocore::ports::history::HistorySnapshot;
use protocore::runtime::query::dispatch::history_tool_result_is_terminal;
use protocore::runtime::query::resume::history_has_tool_result;
use protocore::runtime::query_engine::history::latest_user_message;
use protocore::runtime::run_tool_preconditions::tool_name_in_history;
use protocore::runtime::soft_stop::{has_notice, notice_message};
use protocore::runtime::stale_result_trim::calls_of_the_latest_round;
use regex::Regex;
use serde_json::Value;

/// The one source of the run boundary.
const RUN_BOUNDARY_SOURCE: &str = "runtime/query_engine/history.rs::this_run_messages";

/// Below this many tracked source files, or tracked test files, a clean
/// sweep proves nothing: the scope collapsed.
const MIN_SOURCE_FILES: usize = 200;
const MIN_TEST_FILES: usize = 100;

/// What an entry's reason asserts, and so what verifies it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Claim {
    /// About the whole session by definition; nothing to pin.
    Whole,
    /// Draws from the run boundary; checked against the function's text.
    Boundary,
    /// Reaches the raw sequence and answers about one run; names its pins.
    RunScoped,
    /// The transcript's own type or the engine's accessor of it.
    Accessor,
}

struct Declaration {
    key: &'static str,
    claim: Claim,
    reason: &'static str,
    pinned_by: &'static [&'static str],
}

const fn entry(
    key: &'static str,
    claim: Claim,
    reason: &'static str,
    pinned_by: &'static [&'static str],
) -> Declaration {
    Declaration {
        key,
        claim,
        reason,
        pinned_by,
    }
}

/// Every function under `src/` this scan sees reaching the transcript, keyed
/// `<path under src/>::<fn>`, with the scope of its question.
const REGISTRY: &[Declaration] = &[
    entry(
        "ports/history.rs::next",
        Claim::Accessor,
        "the history type's own iterator: it hands the messages out and asks nothing of them",
        &[],
    ),
    entry(
        "ports/history.rs::next_shared",
        Claim::Accessor,
        "the history type's own iterator over the shared messages: it hands them out and asks nothing",
        &[],
    ),
    entry(
        "ports/history.rs::size_hint",
        Claim::Accessor,
        "the history type's own iterator, telling how many messages remain",
        &[],
    ),
    entry(
        "ports/snapshot.rs::dump",
        Claim::Accessor,
        "writes the history a snapshot carries as JSON: a snapshot is the whole session",
        &[],
    ),
    entry(
        "ports/snapshot.rs::fmt",
        Claim::Accessor,
        "the debug form of a snapshot, its history included",
        &[],
    ),
    entry(
        "ports/snapshot.rs::into_map",
        Claim::Accessor,
        "the snapshot payload as JSON, its whole history included",
        &[],
    ),
    entry(
        "ports/snapshot.rs::is_deferred",
        Claim::Accessor,
        "whether the snapshot's history is still waiting to be dumped",
        &[],
    ),
    entry(
        "ports/snapshot.rs::materialize",
        Claim::Accessor,
        "the snapshot payload as JSON, its whole history included",
        &[],
    ),
    entry(
        "ports/snapshot.rs::parts",
        Claim::Accessor,
        "the snapshot payload and the history it carries, unread",
        &[],
    ),
    entry(
        "runtime/compact_checkpoint.rs::apply_checkpoint",
        Claim::Whole,
        "replaces the summarised head of the outbound copy with the checkpoint and keeps the tail: an offset into what goes on the wire",
        &[],
    ),
    entry(
        "runtime/compact_checkpoint.rs::build_checkpoint",
        Claim::Whole,
        "cuts the transcript at the retained tail: compaction reads the whole sequence it rewrites",
        &[],
    ),
    entry(
        "runtime/context/session_compaction/run.rs::commit_session_compaction",
        Claim::Whole,
        "checks, by identity, that the history still starts with the messages the compaction summarised before it replaces them",
        &[],
    ),
    entry(
        "runtime/history_persist.rs::history_delta",
        Claim::Whole,
        "what the session store has not been handed yet: persistence is of the whole session",
        &[],
    ),
    entry(
        "runtime/history_persist.rs::history_rewrite",
        Claim::Whole,
        "compares the whole transcript before and after a compaction pass, by identity",
        &[],
    ),
    entry(
        "runtime/history_persist.rs::lost",
        Claim::Whole,
        "re-reads the transcript after a lost write so the repair hands over all of it",
        &[],
    ),
    entry(
        "runtime/history_persist.rs::marker_of",
        Claim::Whole,
        "the persisted marker is one weak pointer per message of the whole transcript",
        &[],
    ),
    entry(
        "runtime/history_persist.rs::note_history_persisted",
        Claim::Whole,
        "records which messages the session store now holds, over the sequence it is handed",
        &[],
    ),
    entry(
        "runtime/history_persist.rs::persist_history",
        Claim::Whole,
        "hands the store what changed: what is persisted is the whole of what the session has said",
        &[],
    ),
    entry(
        "runtime/history_persist.rs::persist_session_history",
        Claim::Whole,
        "persists the session transcript as a whole",
        &[],
    ),
    entry(
        "runtime/history_persist.rs::run",
        Claim::Whole,
        "the ordered write of a delta of the session transcript",
        &[],
    ),
    entry(
        "runtime/history_persist.rs::start",
        Claim::Whole,
        "writes the delta, or the whole live transcript when the store is behind",
        &[],
    ),
    entry(
        "runtime/longfile_convergence.rs::active_file_tail",
        Claim::RunScoped,
        "the tail of the file this run is writing, keyed on the write calls of the convergence state this run built",
        &[
            "integration_history_run_boundary.rs::a_seeded_turn_does_not_answer_a_question_keyed_on_this_runs_call",
        ],
    ),
    entry(
        "runtime/longfile_convergence.rs::build_continue_message",
        Claim::Whole,
        "renders the continue message from the convergence state; the history is read for prompt assembly",
        &[],
    ),
    entry(
        "runtime/prompt_caching.rs::apply_system_and_3",
        Claim::Whole,
        "places cache breakpoints on the request: prompt assembly over what goes on the wire",
        &[],
    ),
    entry(
        "runtime/query/compaction_round.rs::calibrate_near_compaction_trigger",
        Claim::Whole,
        "the size of the whole transcript as the provider counts it: what must fit the window",
        &[],
    ),
    entry(
        "runtime/query/compaction_round.rs::current_prompt_tokens",
        Claim::Whole,
        "the calibrated size of the whole prompt, which is what must fit the window",
        &[],
    ),
    entry(
        "runtime/query/compaction_round.rs::handle_context_window_exceeded",
        Claim::Whole,
        "reactive compaction of the whole transcript that overflowed the window",
        &[],
    ),
    entry(
        "runtime/query/compaction_round.rs::history_vec",
        Claim::Whole,
        "the transcript as the list a compaction pass rewrites",
        &[],
    ),
    entry(
        "runtime/query/compaction_round.rs::proactive_llm_tiers_allowed",
        Claim::Whole,
        "token accounting of the whole transcript against the compaction trigger",
        &[],
    ),
    entry(
        "runtime/query/compaction_round.rs::proactive_pass_is_idle_by",
        Claim::Whole,
        "whether a proactive pass has anything to compact in the transcript",
        &[],
    ),
    entry(
        "runtime/query/compaction_round.rs::run_compaction_into",
        Claim::Whole,
        "the compaction pass over the whole transcript",
        &[],
    ),
    entry(
        "runtime/query/compaction_round.rs::suspend_proactive_compaction",
        Claim::Whole,
        "sizes the whole transcript to decide how long the summariser stands down",
        &[],
    ),
    entry(
        "runtime/query/compaction_round.rs::write_back",
        Claim::Whole,
        "writes the rewritten transcript back when the pass changed it",
        &[],
    ),
    entry(
        "runtime/query/dispatch.rs::discard_answered_tool_outcomes",
        Claim::Whole,
        "forgets the store's records of calls the transcript answers; an answer anywhere in the sequence is an answer",
        &[],
    ),
    entry(
        "runtime/query/dispatch.rs::place_in_history",
        Claim::Whole,
        "places a result directly after the call it answers, anywhere in the transcript: a pairing concern",
        &[],
    ),
    entry(
        "runtime/query/dispatch.rs::prose_gate_just_injected",
        Claim::RunScoped,
        "reads the last message only, which a run has appended itself by the time the gate looks",
        &["integration_history_run_boundary.rs::the_tail_is_this_runs_own"],
    ),
    entry(
        "runtime/query/dispatch.rs::replay_recorded_tool_outcomes",
        Claim::Whole,
        "places a recorded outcome after the call it answers, which may sit anywhere in the seeded transcript",
        &[],
    ),
    entry(
        "runtime/query/dispatch.rs::unanswered_of",
        Claim::Whole,
        "pairs calls with results across the whole transcript",
        &[],
    ),
    entry(
        "runtime/query/dispatch/serial.rs::history_tool_result_is_terminal",
        Claim::RunScoped,
        "keyed on the tool call id, which the run minted for its own call",
        &[
            "integration_history_run_boundary.rs::a_seeded_turn_does_not_answer_a_question_keyed_on_this_runs_call",
        ],
    ),
    entry(
        "runtime/query/dispatch/serial.rs::rehydrate_satisfied_from_history",
        Claim::Boundary,
        "draws this run's results from this_run_messages",
        &[],
    ),
    entry(
        "runtime/query/dispatch/serial.rs::settle_interrupted_tool_intents",
        Claim::Whole,
        "looks for a result anywhere in the transcript before deciding an outcome was never recorded",
        &[],
    ),
    entry(
        "runtime/query/helpers.rs::has_dangling_tool_use",
        Claim::Whole,
        "whether any call of the transcript lacks a result: the wire-pairing repair's question",
        &[],
    ),
    entry(
        "runtime/query/helpers.rs::insert_tool_result_after_use",
        Claim::Whole,
        "places a result after the call it answers, anywhere in the transcript",
        &[],
    ),
    entry(
        "runtime/query/helpers.rs::synthesize_missing_tool_results",
        Claim::Whole,
        "pairs orphan tool_use blocks so the transcript is wire-valid",
        &[],
    ),
    entry(
        "runtime/query/mod.rs::drive_turn",
        Claim::Whole,
        "wire-pairing repair before a terminal snapshot, plus prompt assembly",
        &[],
    ),
    entry(
        "runtime/query/mod.rs::has_terminal_tool_result",
        Claim::RunScoped,
        "hands the transcript to history_has_terminal_tool_result, whose kept activity counts only this run's turns",
        &[
            "terminal_run_activity.rs::the_kept_activity_answers_what_a_pass_over_the_history_answers",
        ],
    ),
    entry(
        "runtime/query/mod.rs::history_messages",
        Claim::Whole,
        "the shared messages of the transcript, for prompt assembly",
        &[],
    ),
    entry(
        "runtime/query/mod.rs::per_iteration_compaction",
        Claim::Whole,
        "the tool-batch protect index is an offset into the whole transcript, because that is what compaction reads",
        &[],
    ),
    entry(
        "runtime/query/mod.rs::pointer_evidence",
        Claim::RunScoped,
        "hands the transcript to pointer_answer_evidence, which reads this run's writes and answer",
        &[
            "terminal_run_activity.rs::the_kept_activity_answers_what_a_pass_over_the_history_answers",
        ],
    ),
    entry(
        "runtime/query/mod.rs::preserve_completed_answer_on_stream_error",
        Claim::RunScoped,
        "reads the messages after the last genuine user message, which is this run's own round",
        &["integration_history_run_boundary.rs::the_tail_is_this_runs_own"],
    ),
    entry(
        "runtime/query/mod.rs::run_ceilings",
        Claim::RunScoped,
        "hands the transcript to history_has_terminal_tool_result, whose kept activity counts only this run's turns",
        &[
            "terminal_run_activity.rs::the_kept_activity_answers_what_a_pass_over_the_history_answers",
        ],
    ),
    entry(
        "runtime/query/mod.rs::run_produced_output",
        Claim::RunScoped,
        "reads the messages after the last genuine user message, which is this run's own round",
        &["integration_history_run_boundary.rs::the_tail_is_this_runs_own"],
    ),
    entry(
        "runtime/query/mod.rs::end_message_with_results",
        Claim::Whole,
        "the compaction gate, the turn-end policies and the next context's history view, over the whole transcript",
        &[],
    ),
    entry(
        "runtime/query/mod.rs::stream_one_assistant_message",
        Claim::Whole,
        "wire-pairing repair, prompt assembly and the tool-batch protect index",
        &[],
    ),
    entry(
        "runtime/query/mod.rs::take_changes_in_place",
        Claim::Whole,
        "puts the host's in-place changes into the request's copy of the transcript",
        &[],
    ),
    entry(
        "runtime/query/mod.rs::this_round_messages",
        Claim::RunScoped,
        "the messages after the last genuine user message, which is this run's own round",
        &["integration_history_run_boundary.rs::the_tail_is_this_runs_own"],
    ),
    entry(
        "runtime/query/request.rs::llm_history",
        Claim::Whole,
        "prompt assembly: builds the view of the transcript the provider is sent",
        &[],
    ),
    entry(
        "runtime/query/request.rs::shared_messages",
        Claim::Whole,
        "the transcript as its shared messages, for the request",
        &[],
    ),
    entry(
        "runtime/query/resume.rs::apply_updated_input",
        Claim::RunScoped,
        "keyed on the parked call's id, which the run minted for its own call",
        &[
            "resume_reapproval.rs::a_second_approval_on_the_resumed_call_completes_and_parks_nothing",
        ],
    ),
    entry(
        "runtime/query/resume.rs::assert_history_has_matching_pending_tool_use",
        Claim::RunScoped,
        "keyed on the approved call's id, which the run minted for its own call",
        &[
            "resume_reapproval.rs::a_second_approval_on_the_resumed_call_completes_and_parks_nothing",
        ],
    ),
    entry(
        "runtime/query/resume.rs::history_has_tool_result",
        Claim::RunScoped,
        "keyed on the tool call id, which the run minted for its own call",
        &[
            "integration_history_run_boundary.rs::a_seeded_turn_does_not_answer_a_question_keyed_on_this_runs_call",
        ],
    ),
    entry(
        "runtime/query/resume.rs::tool_call_from_history",
        Claim::RunScoped,
        "keyed on the parked call's id, which the run minted for its own call",
        &[
            "resume_reapproval.rs::a_second_approval_on_the_resumed_call_completes_and_parks_nothing",
        ],
    ),
    entry(
        "runtime/query/strategy.rs::prepare_deep_turn",
        Claim::Whole,
        "whether the planning step grew the transcript: a length, not a question about its turns",
        &[],
    ),
    entry(
        "runtime/query/stream.rs::tool_call_ids_in_use",
        Claim::Whole,
        "every tool call id the conversation still shows, whichever run made it: a new call must not reuse one, and the results pair by id across the whole transcript",
        &[],
    ),
    entry(
        "runtime/query/stream.rs::drive_one_stream",
        Claim::Whole,
        "prompt assembly and the output budget, sized against the whole transcript that goes on the wire",
        &[],
    ),
    entry(
        "runtime/query/terminal.rs::finalize_prose_gate_applies",
        Claim::RunScoped,
        "hands the transcript to prose_after_work, whose kept activity counts only this run's turns",
        &[
            "terminal_run_activity.rs::the_kept_activity_answers_what_a_pass_over_the_history_answers",
        ],
    ),
    entry(
        "runtime/query/terminal.rs::forced_terminal_question_pending",
        Claim::Boundary,
        "draws the terminal tool's last call from this_run_messages",
        &[],
    ),
    entry(
        "runtime/query/terminal.rs::forced_terminal_work_requested",
        Claim::Boundary,
        "draws the terminal tool's last call from this_run_messages",
        &[],
    ),
    entry(
        "runtime/query/terminal.rs::forced_terminal_working_again",
        Claim::RunScoped,
        "hands the transcript to the kept run activity, which counts only this run's turns",
        &[
            "terminal_run_activity.rs::the_kept_activity_answers_what_a_pass_over_the_history_answers",
        ],
    ),
    entry(
        "runtime/query/terminal.rs::has_visible_assistant_prose_after_work",
        Claim::RunScoped,
        "hands the transcript to prose_after_work, whose kept activity counts only this run's turns",
        &[
            "terminal_run_activity.rs::the_kept_activity_answers_what_a_pass_over_the_history_answers",
        ],
    ),
    entry(
        "runtime/query/terminal.rs::history_has_file_write_result",
        Claim::Boundary,
        "draws this run's results from this_run_messages",
        &[],
    ),
    entry(
        "runtime/query/terminal.rs::history_has_terminal_tool_result",
        Claim::RunScoped,
        "the kept run activity of the transcript, which counts only this run's turns",
        &[
            "terminal_run_activity.rs::the_kept_activity_answers_what_a_pass_over_the_history_answers",
        ],
    ),
    entry(
        "runtime/query/terminal.rs::history_has_terminal_tool_result_by_pass",
        Claim::Boundary,
        "the pass the kept activity is checked against draws from this_run_messages",
        &[],
    ),
    entry(
        "runtime/query/terminal.rs::maybe_drive_longfile_convergence",
        Claim::RunScoped,
        "hands the transcript to the convergence state, keyed on this run's own write calls",
        &[
            "integration_history_run_boundary.rs::a_seeded_turn_does_not_answer_a_question_keyed_on_this_runs_call",
        ],
    ),
    entry(
        "runtime/query/terminal.rs::plain_stop_answer_floor_applies",
        Claim::RunScoped,
        "hands the transcript to the kept run activity, which counts only this run's turns",
        &[
            "terminal_run_activity.rs::the_kept_activity_answers_what_a_pass_over_the_history_answers",
        ],
    ),
    entry(
        "runtime/query/terminal.rs::pointer_answer_evidence",
        Claim::RunScoped,
        "the kept run activity of the transcript, which counts only this run's writes and answer",
        &[
            "terminal_run_activity.rs::the_kept_activity_answers_what_a_pass_over_the_history_answers",
        ],
    ),
    entry(
        "runtime/query/terminal.rs::prose_after_work",
        Claim::RunScoped,
        "the kept run activity of the transcript, which counts only this run's turns",
        &[
            "terminal_run_activity.rs::the_kept_activity_answers_what_a_pass_over_the_history_answers",
        ],
    ),
    entry(
        "runtime/query/terminal.rs::prose_after_work_by_pass",
        Claim::Boundary,
        "the pass the kept activity is checked against draws from this_run_messages",
        &[],
    ),
    entry(
        "runtime/query/terminal.rs::release_pointer_answer_repair",
        Claim::RunScoped,
        "hands the transcript to pointer_answer_evidence, which reads this run's writes and answer",
        &[
            "terminal_run_activity.rs::the_kept_activity_answers_what_a_pass_over_the_history_answers",
        ],
    ),
    entry(
        "runtime/query/terminal.rs::run_did_non_terminal_work",
        Claim::RunScoped,
        "the kept run activity of the transcript, which counts only this run's turns",
        &[
            "terminal_run_activity.rs::the_kept_activity_answers_what_a_pass_over_the_history_answers",
        ],
    ),
    entry(
        "runtime/query/terminal.rs::run_did_non_terminal_work_by_pass",
        Claim::Boundary,
        "the pass the kept activity is checked against draws from this_run_messages",
        &[],
    ),
    entry(
        "runtime/query/terminal.rs::run_written_content_by_path",
        Claim::Boundary,
        "draws this run's landed writes from this_run_messages",
        &[],
    ),
    entry(
        "runtime/query/terminal.rs::suppress_terminal_only_meta_text",
        Claim::RunScoped,
        "hands the transcript to prose_after_work, whose kept activity counts only this run's turns",
        &[
            "terminal_run_activity.rs::the_kept_activity_answers_what_a_pass_over_the_history_answers",
        ],
    ),
    entry(
        "runtime/query/terminal.rs::terminal_answer_delivered",
        Claim::RunScoped,
        "hands the transcript to prose_after_work, whose kept activity counts only this run's turns",
        &[
            "terminal_run_activity.rs::the_kept_activity_answers_what_a_pass_over_the_history_answers",
        ],
    ),
    entry(
        "runtime/query/terminal.rs::terminal_call_gate",
        Claim::RunScoped,
        "hands the transcript to pointer_answer_evidence, which reads this run's writes and answer",
        &[
            "terminal_run_activity.rs::the_kept_activity_answers_what_a_pass_over_the_history_answers",
        ],
    ),
    entry(
        "runtime/query/terminal.rs::terminal_only_blocks",
        Claim::RunScoped,
        "hands the transcript to history_has_terminal_tool_result, whose kept activity counts only this run's turns",
        &[
            "terminal_run_activity.rs::the_kept_activity_answers_what_a_pass_over_the_history_answers",
        ],
    ),
    entry(
        "runtime/query/terminal.rs::terminal_tool_nudge_required",
        Claim::RunScoped,
        "hands the transcript to history_has_terminal_tool_result, whose kept activity counts only this run's turns",
        &[
            "terminal_run_activity.rs::the_kept_activity_answers_what_a_pass_over_the_history_answers",
        ],
    ),
    entry(
        "runtime/query/terminal.rs::trailing_tool_results",
        Claim::RunScoped,
        "the results after the latest assistant turn, which this run appended itself",
        &["integration_history_run_boundary.rs::the_tail_is_this_runs_own"],
    ),
    entry(
        "runtime/query/terminal.rs::visible_answer_after_work",
        Claim::RunScoped,
        "the kept run activity of the transcript, which counts only this run's turns",
        &[
            "terminal_run_activity.rs::the_kept_activity_answers_what_a_pass_over_the_history_answers",
        ],
    ),
    entry(
        "runtime/query_engine/history.rs::check_continuation",
        Claim::Whole,
        "whether the transcript can be continued at all: its last message decides, whichever run wrote it",
        &[],
    ),
    entry(
        "runtime/query_engine/history.rs::history_can_be_continued",
        Claim::Whole,
        "whether the transcript ends where a continuation may start, whichever run wrote it",
        &[],
    ),
    entry(
        "runtime/query_engine/history.rs::latest_user_message",
        Claim::RunScoped,
        "the tail-most user turn, so it is this run's task once the run has appended it",
        &[
            "integration_history_run_boundary.rs::the_latest_user_message_is_this_runs_task_not_a_seeded_one",
        ],
    ),
    entry(
        "runtime/query_engine/history.rs::run_has_final_answer",
        Claim::Boundary,
        "draws the model's turns from this_run_model_turns",
        &[],
    ),
    entry(
        "runtime/query_engine/history.rs::this_run_model_turns",
        Claim::Boundary,
        "narrows this_run_messages to the model's own words",
        &[],
    ),
    entry(
        "runtime/query_engine/mod.rs::admit_shared",
        Claim::Whole,
        "appends the admitted message: the check of a continuation reads the transcript's end",
        &[],
    ),
    entry(
        "runtime/query_engine/mod.rs::changed_in_place",
        Claim::Whole,
        "which messages of the transcript the host changed in place: identity, not a question about runs",
        &[],
    ),
    entry(
        "runtime/query_engine/mod.rs::estimate_history",
        Claim::Whole,
        "token accounting of the whole transcript",
        &[],
    ),
    entry(
        "runtime/query_engine/mod.rs::has_final_answer",
        Claim::Boundary,
        "answers through run_has_final_answer, which draws from this_run_model_turns",
        &[],
    ),
    entry(
        "runtime/query_engine/mod.rs::history",
        Claim::Accessor,
        "the engine's accessor of the transcript: it hands it out",
        &[],
    ),
    entry(
        "runtime/query_engine/mod.rs::history_kept",
        Claim::Accessor,
        "the engine's accessor of the transcript with its replacement count",
        &[],
    ),
    entry(
        "runtime/query_engine/mod.rs::history_dropped",
        Claim::Accessor,
        "which replacement of the transcript last left a message out: no message is read",
        &[],
    ),
    entry(
        "runtime/query_engine/mod.rs::history_len",
        Claim::Accessor,
        "the length of the transcript",
        &[],
    ),
    entry(
        "runtime/query_engine/mod.rs::latest_user_message",
        Claim::RunScoped,
        "the tail-most user turn, through history::latest_user_message",
        &[
            "integration_history_run_boundary.rs::the_latest_user_message_is_this_runs_task_not_a_seeded_one",
        ],
    ),
    entry(
        "runtime/query_engine/mod.rs::live_prompt_anchor",
        Claim::Whole,
        "the anchor holds while the transcript still starts with what the provider counted: identity of the whole sequence",
        &[],
    ),
    entry(
        "runtime/query_engine/mod.rs::needs_compaction_estimate",
        Claim::Whole,
        "the estimate of the whole transcript against the compaction trigger",
        &[],
    ),
    entry(
        "runtime/query_engine/mod.rs::prompt_tokens_now",
        Claim::Whole,
        "the tokens of the whole prompt that goes on the wire",
        &[],
    ),
    entry(
        "runtime/query_engine/mod.rs::replace_history",
        Claim::Whole,
        "replaces the whole transcript, comparing it with the old one by identity",
        &[],
    ),
    entry(
        "runtime/query_engine/mod.rs::set_history",
        Claim::Accessor,
        "sets the transcript and sizes it",
        &[],
    ),
    entry(
        "runtime/query_engine/resume.rs::resume_pulled",
        Claim::Whole,
        "restores the whole transcript a snapshot carries",
        &[],
    ),
    entry(
        "runtime/query_engine/snapshot.rs::assemble",
        Claim::Whole,
        "the snapshot carries the whole session transcript",
        &[],
    ),
    entry(
        "runtime/query_engine/snapshot.rs::dump",
        Claim::Whole,
        "the snapshot carries the whole session transcript",
        &[],
    ),
    entry(
        "runtime/query_engine/snapshot.rs::prompt_anchor_record",
        Claim::Whole,
        "the prompt anchor is valid while the whole transcript still starts with what was counted",
        &[],
    ),
    entry(
        "runtime/query_engine/snapshot.rs::snapshot",
        Claim::Whole,
        "the snapshot carries the whole session transcript",
        &[],
    ),
    entry(
        "runtime/query_engine/snapshot.rs::snapshot_host_reads",
        Claim::Whole,
        "the snapshot carries the whole session transcript",
        &[],
    ),
    entry(
        "runtime/query_engine/snapshot.rs::snapshot_outside_a_drive",
        Claim::Whole,
        "the snapshot carries the whole session transcript",
        &[],
    ),
    entry(
        "runtime/query_engine/snapshot.rs::snapshot_shared",
        Claim::Whole,
        "the snapshot carries the whole session transcript",
        &[],
    ),
    entry(
        "runtime/query_engine/snapshot.rs::snapshot_with",
        Claim::Whole,
        "the snapshot carries the whole session transcript",
        &[],
    ),
    entry(
        "runtime/query_engine/state.rs::history",
        Claim::Accessor,
        "the state's accessor of the transcript",
        &[],
    ),
    entry(
        "runtime/query_engine/state.rs::latest_user_message",
        Claim::RunScoped,
        "the tail-most user turn, through history::latest_user_message",
        &[
            "integration_history_run_boundary.rs::the_latest_user_message_is_this_runs_task_not_a_seeded_one",
        ],
    ),
    entry(
        "runtime/result_eviction.rs::evict_history_for_llm",
        Claim::Whole,
        "rewrites the outbound copy of the transcript: prompt assembly",
        &[],
    ),
    entry(
        "runtime/result_eviction.rs::evict_history_with_names",
        Claim::Whole,
        "rewrites the outbound copy of the transcript: prompt assembly",
        &[],
    ),
    entry(
        "runtime/result_eviction.rs::evicted_history",
        Claim::Whole,
        "rewrites the outbound copy of the transcript: prompt assembly",
        &[],
    ),
    entry(
        "runtime/result_eviction.rs::pins_invalidated_by_writes",
        Claim::Whole,
        "a later write invalidates a pinned result wherever both sit in the outbound transcript",
        &[],
    ),
    entry(
        "runtime/run_tool_preconditions.rs::observe_injected_result_message",
        Claim::RunScoped,
        "names each result's call through tool_name_in_history, which draws from this_run_messages",
        &[
            "integration_history_run_boundary.rs::a_seeded_turn_does_not_answer_a_question_keyed_on_this_runs_call",
        ],
    ),
    entry(
        "runtime/run_tool_preconditions.rs::observe_injected",
        Claim::RunScoped,
        "names each result's call through tool_name_in_history over the history it is given (with \
         the message appended before an admission), which draws from this_run_messages",
        &[
            "integration_history_run_boundary.rs::a_seeded_turn_does_not_answer_a_question_keyed_on_this_runs_call",
        ],
    ),
    entry(
        "runtime/run_tool_preconditions.rs::tool_name_in_history",
        Claim::Boundary,
        "draws the call's name from this_run_messages",
        &[],
    ),
    entry(
        "runtime/soft_stop.rs::has_notice",
        Claim::RunScoped,
        "the kept count of this run's notices, which a seeded notice does not raise",
        &["integration_history_run_boundary.rs::a_seeded_notice_is_not_this_runs"],
    ),
    entry(
        "runtime/soft_stop.rs::has_notice_by_pass",
        Claim::Boundary,
        "the pass the kept count is checked against draws from this_run_messages",
        &[],
    ),
    entry(
        "runtime/soft_stop.rs::leave",
        Claim::Whole,
        "removes the wind-down notice wherever it sits in the session transcript, however it got there",
        &[],
    ),
    entry(
        "runtime/soft_stop.rs::restore",
        Claim::Whole,
        "puts the notice back in front of a resumed run that is still wound down",
        &[],
    ),
    entry(
        "runtime/soft_stop.rs::without_notices",
        Claim::Whole,
        "the transcript without any notice, wherever it sits",
        &[],
    ),
    entry(
        "runtime/stale_result_trim.rs::apply_trim_plan",
        Claim::Whole,
        "rewrites the outbound copy of the transcript: prompt assembly",
        &[],
    ),
    entry(
        "runtime/stale_result_trim.rs::calls_of_the_latest_round",
        Claim::RunScoped,
        "the calls of the last message that made calls, which this run appended itself",
        &["integration_history_run_boundary.rs::the_tail_is_this_runs_own"],
    ),
    entry(
        "runtime/stale_result_trim.rs::plan_stale_trim",
        Claim::Whole,
        "plans the trim of the outbound transcript: prompt assembly",
        &[],
    ),
    entry(
        "runtime/stale_result_trim.rs::trim_stale_results",
        Claim::Whole,
        "trims the outbound copy of the transcript: prompt assembly",
        &[],
    ),
    entry(
        "runtime/turn_policies/sibling_walk.rs::prose_gate_just_injected",
        Claim::RunScoped,
        "reads the last message only, which a run has appended itself by the time the gate looks",
        &["integration_history_run_boundary.rs::the_tail_is_this_runs_own"],
    ),
];

/// The places other than [`RUN_BOUNDARY_SOURCE`] that name the seed key,
/// with the reason a filtered sequence cannot serve them.
const SEED_KEY_DERIVED_ELSEWHERE: &[(&str, &str)] = &[
    (
        "contracts/types.rs::<module>",
        "the definition itself: where the key's name and value come from",
    ),
    (
        "runtime/context/compaction/units.rs::<module>",
        "compaction needs the boundary as indices into the list it is handed, which a filtered copy cannot express",
    ),
    (
        "runtime/context/compaction/fold.rs::<module>",
        "a fold keeps the seed tag on what it folds of the seeded turns, and so writes the key",
    ),
    (
        "runtime/context/compaction/floor.rs::<module>",
        "the floor groups the turns by their seed tag, as indices into the list it is handed",
    ),
    (
        "runtime/context/compaction/tier2.rs::<module>",
        "the summary of seeded turns is itself tagged as seeded, and so writes the key",
    ),
    (
        "runtime/context/ledger.rs::<module>",
        "the ledger tells a message a session seed carried in from this run's own, one message at a time, so what an earlier run recorded stays apart from this run's values",
    ),
    (
        "runtime/soft_stop.rs::<module>",
        "the kept notice count tells a seeded notice from this run's while the history grows, a fact a filtered copy is not kept as",
    ),
];

/// The tests of this file that pin a run-scoped entry, and the entries each
/// was written to hold (the other side of [`Declaration::pinned_by`]).
#[allow(
    dead_code,
    reason = "read as text by every_pinning_test_still_pins_what_it_claims"
)]
const PINNED_ENTRIES: &[(&str, &[&str])] = &[
    (
        "a_seeded_turn_does_not_answer_a_question_keyed_on_this_runs_call",
        &[
            "runtime/longfile_convergence.rs::active_file_tail",
            "runtime/query/dispatch/serial.rs::history_tool_result_is_terminal",
            "runtime/query/resume.rs::history_has_tool_result",
            "runtime/query/terminal.rs::maybe_drive_longfile_convergence",
            "runtime/run_tool_preconditions.rs::observe_injected",
            "runtime/run_tool_preconditions.rs::observe_injected_result_message",
        ],
    ),
    (
        "the_tail_is_this_runs_own",
        &[
            "runtime/query/dispatch.rs::prose_gate_just_injected",
            "runtime/query/mod.rs::preserve_completed_answer_on_stream_error",
            "runtime/query/mod.rs::run_produced_output",
            "runtime/query/mod.rs::this_round_messages",
            "runtime/query/terminal.rs::trailing_tool_results",
            "runtime/stale_result_trim.rs::calls_of_the_latest_round",
            "runtime/turn_policies/sibling_walk.rs::prose_gate_just_injected",
        ],
    ),
    (
        "the_latest_user_message_is_this_runs_task_not_a_seeded_one",
        &[
            "runtime/query_engine/history.rs::latest_user_message",
            "runtime/query_engine/mod.rs::latest_user_message",
            "runtime/query_engine/state.rs::latest_user_message",
        ],
    ),
    (
        "a_seeded_notice_is_not_this_runs",
        &["runtime/soft_stop.rs::has_notice"],
    ),
];

// --- the sweep -------------------------------------------------------------------

fn crate_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// The files under `dir` (relative to the crate) that git tracks, matching
/// `pattern` (`*.rs` below `dir`), or `None` where there is no index.
fn tracked_files(dir: &str) -> Option<Vec<PathBuf>> {
    let root = crate_root();
    let out = Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["ls-files", "-z", "--cached", "--deduplicate", "--"])
        .arg(format!("{dir}/*.rs"))
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(
        String::from_utf8_lossy(&out.stdout)
            .split('\0')
            .filter(|name| !name.is_empty())
            .map(|name| root.join(name))
            .collect(),
    )
}

/// The tracked `*.rs` files under `dir` that exist, or an error when fewer
/// than `floor`: a collapsed scope is otherwise reported as compliance.
fn swept_files(dir: &str, floor: usize) -> Vec<PathBuf> {
    let files: Vec<PathBuf> = tracked_files(dir)
        .expect("the tests run in a checkout; git must answer")
        .into_iter()
        .filter(|path| path.is_file())
        .collect();
    assert!(
        files.len() >= floor,
        "the sweep of {dir} found {} file(s), fewer than the {floor} this crate must have: \
         every 'nothing violates this' result here is void until the sweep is whole again",
        files.len()
    );
    files
}

/// `(path under src/, code)`: tests cut off and line comments blanked.
fn sources() -> Vec<(String, String)> {
    let src = crate_root().join("src");
    let comment = Regex::new(r"//[^\n]*").expect("pattern");
    swept_files("src", MIN_SOURCE_FILES)
        .into_iter()
        .map(|path| {
            let shown = path
                .strip_prefix(&src)
                .expect("under src")
                .to_string_lossy()
                .replace('\\', "/");
            let text = fs::read_to_string(&path).expect("readable source");
            let code = text.split("#[cfg(test)]").next().unwrap_or_default();
            let code = comment
                .replace_all(code, |m: &regex::Captures<'_>| " ".repeat(m[0].len()))
                .into_owned();
            (shown, code)
        })
        .collect()
}

const MUTATING: &str = "push|pushed|insert|extend|clear|pop|remove|retain|truncate|drain|splice|sort|sort_by|reverse|append|resize|swap_remove|dedup";

/// The function (by name) of every function start in `code`, in order.
fn functions(code: &str) -> Vec<(usize, String)> {
    let function = Regex::new(r"\bfn\s+(\w+)").expect("pattern");
    function
        .captures_iter(code)
        .map(|c| (c.get(0).expect("match").start(), c[1].to_owned()))
        .collect()
}

fn enclosing(starts: &[(usize, String)], at: usize) -> (usize, usize, String) {
    match starts.iter().rposition(|(start, _)| *start <= at) {
        Some(i) => (
            starts[i].0,
            starts.get(i + 1).map_or(usize::MAX, |(next, _)| *next),
            starts[i].1.clone(),
        ),
        None => (0, usize::MAX, "<module>".to_owned()),
    }
}

/// Every function that reaches the transcript and asks something of it, as
/// `<path under src/>::<fn>` -> the lines.
fn history_readers(sources: &[(String, String)]) -> BTreeMap<String, Vec<usize>> {
    let reach = Regex::new(
        r"\.history\b(\s*\((?:\s*cx\s*)?\)\??)?|\bhistory_snapshot\b|:\s*&(?:mut\s+)?(?:[\w:]+::)?HistorySnapshot\b",
    )
    .expect("pattern");
    let mutated = Regex::new(&format!(r"^\s*\.\s*({MUTATING})\b")).expect("pattern");
    let assigned = Regex::new(r"^\s*=[^=]").expect("pattern");
    let bound = Regex::new(r"let\s+(?:mut\s+)?(\w+)\s*=\s*[\w.]*$").expect("pattern");
    let set_back = Regex::new(r"set_history\(\s*(?:cx\s*,\s*)?&?$").expect("pattern");
    let mut found: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (shown, code) in sources {
        let starts = functions(code);
        for m in reach.captures_iter(code) {
            let whole = m.get(0).expect("match");
            let after = &code[whole.end()..(whole.end() + 40).min(code.len())];
            if mutated.is_match(after) {
                continue;
            }
            if m.get(1).is_none()
                && whole.as_str().starts_with(".history")
                && assigned.is_match(after)
            {
                continue;
            }
            let (_, end, name) = enclosing(&starts, whole.start());
            let line_start = code[..whole.start()].rfind('\n').map_or(0, |at| at + 1);
            if let Some(local) = bound.captures(&code[line_start..whole.start()]) {
                let body = &code[whole.end()..end.min(code.len())];
                let uses = Regex::new(&format!(r"\b{}\b", &local[1])).expect("pattern");
                let only_changed = uses.find_iter(body).all(|u| {
                    mutated.is_match(&body[u.end()..])
                        || set_back.is_match(&body[u.start().saturating_sub(24)..u.start()])
                });
                if uses.is_match(body) && only_changed {
                    continue;
                }
            }
            let line = code[..whole.start()].matches('\n').count() + 1;
            found
                .entry(format!("{shown}::{name}"))
                .or_default()
                .push(line);
        }
    }
    found
}

/// Every function (or `<module>` for an item outside one) that names the
/// seed key, as `<path under src/>::<fn>`.
fn seed_key_derivations(sources: &[(String, String)]) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for (shown, code) in sources {
        let starts = functions(code);
        for (at, _) in code.match_indices("SESSION_HISTORY_SEED_METADATA_KEY") {
            // An import names the key without deriving anything from it.
            let statement = code[..at].rfind([';', '}']).map_or(0, |end| end + 1);
            let statement = code[statement..at].trim_start();
            if statement.starts_with("use ") || statement.starts_with("pub use ") {
                continue;
            }
            let (_, _, name) = enclosing(&starts, at);
            let key = format!("{shown}::{name}");
            if key == RUN_BOUNDARY_SOURCE {
                continue;
            }
            // A module that derives the boundary in more than one function
            // is declared once, as the module.
            found.insert(format!("{shown}::<module>"));
        }
    }
    found
}

fn registry() -> BTreeMap<&'static str, &'static Declaration> {
    let mut by_key = BTreeMap::new();
    for declaration in REGISTRY {
        assert!(
            by_key.insert(declaration.key, declaration).is_none(),
            "{} is declared twice",
            declaration.key
        );
    }
    by_key
}

// --- the tests of the reference's nodes ------------------------------------------

#[test]
fn the_real_sweeps_clear_their_floors() {
    let sources = swept_files("src", MIN_SOURCE_FILES);
    let tests = swept_files("tests", MIN_TEST_FILES);
    assert!(sources.len() >= MIN_SOURCE_FILES && tests.len() >= MIN_TEST_FILES);
    const { assert!(MIN_SOURCE_FILES > 0 && MIN_TEST_FILES > 0) };
}

#[test]
fn the_sweep_is_the_index_and_not_the_directory() {
    for (dir, floor) in [("src", MIN_SOURCE_FILES), ("tests", MIN_TEST_FILES)] {
        let tracked: BTreeSet<PathBuf> = tracked_files(dir)
            .expect("the tests run in a checkout; git must answer")
            .into_iter()
            .collect();
        let swept = swept_files(dir, floor);
        let unique: BTreeSet<&PathBuf> = swept.iter().collect();
        assert_eq!(
            unique.len(),
            swept.len(),
            "a file of {dir} was swept twice, which is what a walk into a nested checkout looks like"
        );
        for path in &swept {
            assert!(
                tracked.contains(path),
                "{} is swept but not tracked",
                path.display()
            );
        }
    }
}

#[test]
fn every_direct_history_reader_is_declared() {
    let declared = registry();
    let undeclared: Vec<String> = history_readers(&sources())
        .into_iter()
        .filter(|(key, _)| key != RUN_BOUNDARY_SOURCE && !declared.contains_key(key.as_str()))
        .map(|(key, lines)| format!("{key} (lines {lines:?})"))
        .collect();
    assert!(
        undeclared.is_empty(),
        "these functions ask a question of the session transcript without declaring their \
         scope; a run-scoped one takes its messages from this_run_messages, a whole-transcript \
         one is declared in REGISTRY with its reason: {undeclared:?}"
    );
}

#[test]
fn the_registry_has_no_stale_entries() {
    let live = history_readers(&sources());
    let stale: Vec<&str> = REGISTRY
        .iter()
        .map(|d| d.key)
        .chain([RUN_BOUNDARY_SOURCE])
        .filter(|key| !live.contains_key(*key))
        .collect();
    assert!(
        stale.is_empty(),
        "these registry entries no longer reach the transcript and must be removed: {stale:?}"
    );
    // A boundary claim is checked against the function's text: it calls the
    // boundary, or a declared function that does.
    let sources = sources();
    let boundary: BTreeSet<&str> = REGISTRY
        .iter()
        .filter(|d| d.claim == Claim::Boundary)
        .map(|d| d.key.rsplit("::").next().expect("a name"))
        .chain(["this_run_messages", "this_run_model_turns"])
        .collect();
    let mut unbacked = Vec::new();
    for declaration in REGISTRY.iter().filter(|d| d.claim == Claim::Boundary) {
        let (file, name) = declaration.key.rsplit_once("::").expect("a key");
        let (_, code) = sources
            .iter()
            .find(|(shown, _)| shown == file)
            .expect("a swept file");
        let starts = functions(code);
        let draws = starts
            .iter()
            .enumerate()
            .filter(|(_, (_, n))| n == name)
            .any(|(i, (start, _))| {
                let end = starts.get(i + 1).map_or(code.len(), |(next, _)| *next);
                let body = &code[*start..end];
                boundary
                    .iter()
                    .any(|callee| *callee != name && body.contains(&format!("{callee}(")))
            });
        if !draws {
            unbacked.push(declaration.key);
        }
    }
    assert!(
        unbacked.is_empty(),
        "these entries claim to draw from the run boundary and do not: {unbacked:?}"
    );
    assert!(
        REGISTRY.iter().all(|d| !d.reason.is_empty()),
        "every entry gives its reason"
    );
}

#[test]
fn the_run_boundary_is_derived_only_where_declared() {
    let derivations = seed_key_derivations(&sources());
    let declared: BTreeSet<String> = SEED_KEY_DERIVED_ELSEWHERE
        .iter()
        .map(|(key, _)| (*key).to_owned())
        .collect();
    let undeclared: Vec<&String> = derivations.difference(&declared).collect();
    assert!(
        undeclared.is_empty(),
        "the run boundary must be derived only in this_run_messages, or in a place declared in \
         SEED_KEY_DERIVED_ELSEWHERE with the reason a filtered sequence cannot serve it; these \
         re-derive it: {undeclared:?}"
    );
    let stale: Vec<&String> = declared.difference(&derivations).collect();
    assert!(
        stale.is_empty(),
        "these declared re-derivations no longer name the seed key and must be removed: {stale:?}"
    );
}

/// `<test file>::<test fn>` of every test under `tests/`.
fn tests_in_crate() -> BTreeSet<String> {
    let test_fn =
        Regex::new(r"#\[(?:tokio::)?test[^\]]*\]\s*(?:#\[[^\]]*\]\s*)*(?:async\s+)?fn\s+(\w+)")
            .expect("pattern");
    let tests = crate_root().join("tests");
    let mut names = BTreeSet::new();
    for path in swept_files("tests", MIN_TEST_FILES) {
        let shown = path
            .strip_prefix(&tests)
            .expect("under tests")
            .to_string_lossy()
            .replace('\\', "/");
        let text = fs::read_to_string(&path).expect("readable test");
        for c in test_fn.captures_iter(&text) {
            names.insert(format!("{shown}::{}", &c[1]));
        }
    }
    names
}

#[test]
fn every_run_scoped_claim_names_a_test_that_pins_it() {
    let missing: Vec<&str> = REGISTRY
        .iter()
        .filter(|d| d.claim == Claim::RunScoped && d.pinned_by.is_empty())
        .map(|d| d.key)
        .collect();
    assert!(
        missing.is_empty(),
        "these entries claim their answer is about ONE run but name no test that pins it: \
         {missing:?}. Write the test, or restate the claim as Whole"
    );
    let pinned_elsewhere: Vec<&str> = REGISTRY
        .iter()
        .filter(|d| d.claim != Claim::RunScoped && !d.pinned_by.is_empty())
        .map(|d| d.key)
        .collect();
    assert!(
        pinned_elsewhere.is_empty(),
        "only a run-scoped claim names pins: {pinned_elsewhere:?}"
    );
    let available = tests_in_crate();
    let dangling: Vec<String> = REGISTRY
        .iter()
        .flat_map(|d| d.pinned_by.iter().map(move |pin| (d.key, *pin)))
        .filter(|(_, pin)| !available.contains(*pin))
        .map(|(key, pin)| format!("{key} -> {pin}"))
        .collect();
    assert!(
        dangling.is_empty(),
        "these entries name a pinning test that does not exist: {dangling:?}"
    );
}

/// `<test file>::<test fn>` -> the entries it declares it pins, read from
/// the `PINNED_ENTRIES` constant of every test file.
fn declared_pins() -> BTreeMap<String, BTreeSet<String>> {
    let block = Regex::new(r"(?s)const PINNED_ENTRIES: [^=]+=(.*?)\];\s*\n").expect("pattern");
    let pair = Regex::new(r#"(?s)\(\s*"(\w+)",\s*&\[(.*?)\]"#).expect("pattern");
    let string = Regex::new(r#""([^"]+)""#).expect("pattern");
    let tests = crate_root().join("tests");
    let mut declared = BTreeMap::new();
    for path in swept_files("tests", MIN_TEST_FILES) {
        let shown = path
            .strip_prefix(&tests)
            .expect("under tests")
            .to_string_lossy()
            .replace('\\', "/");
        let text = fs::read_to_string(&path).expect("readable test");
        for b in block.captures_iter(&text) {
            for p in pair.captures_iter(&b[1]) {
                declared.insert(
                    format!("{shown}::{}", &p[1]),
                    string
                        .captures_iter(&p[2])
                        .map(|s| s[1].to_owned())
                        .collect(),
                );
            }
        }
    }
    declared
}

#[test]
fn every_pinning_test_still_pins_what_it_claims() {
    let mut from_registry: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for declaration in REGISTRY.iter().filter(|d| d.claim == Claim::RunScoped) {
        for pin in declaration.pinned_by {
            from_registry
                .entry((*pin).to_owned())
                .or_default()
                .insert(declaration.key.to_owned());
        }
    }
    let from_tests = declared_pins();
    let pairs = |side: &BTreeMap<String, BTreeSet<String>>| -> BTreeSet<String> {
        side.iter()
            .flat_map(|(test, keys)| keys.iter().map(move |key| format!("{test} pins {key}")))
            .collect()
    };
    let (registry_side, test_side) = (pairs(&from_registry), pairs(&from_tests));
    let only_registry: Vec<&String> = registry_side.difference(&test_side).collect();
    let only_tests: Vec<&String> = test_side.difference(&registry_side).collect();
    assert!(
        only_registry.is_empty() && only_tests.is_empty(),
        "the registry's pins and the PINNED_ENTRIES of the pinning tests disagree (an entry \
         downgraded, or a pinning test edited, on one side only): named by the registry only \
         {only_registry:?}; declared by the tests only {only_tests:?}"
    );
}

// --- the pinning tests ---------------------------------------------------------------

fn text(role: MessageRole, text: &str) -> Message {
    Message::text_message(role, text)
}

fn seeded(mut message: Message) -> Message {
    message
        .metadata
        .insert(SESSION_HISTORY_SEED_METADATA_KEY.into(), Value::Bool(true));
    message
}

fn call(id: &str, name: &str) -> Message {
    Message::new(
        MessageRole::Assistant,
        vec![ContentBlock::ToolUse(ToolUseBlock {
            tool_call_id: id.into(),
            name: name.into(),
            arguments_json: "{}".into(),
        })],
    )
}

fn result(id: &str) -> Message {
    Message::new(
        MessageRole::Tool,
        vec![ContentBlock::ToolResult(ToolResultBlock::new(id, "done"))],
    )
}

/// An earlier run of the session, seeded in front of this run's turns.
fn earlier_run() -> Vec<Message> {
    vec![
        seeded(text(MessageRole::User, "the earlier task")),
        seeded(call("earlier-call", "Lookup")),
        seeded(result("earlier-call")),
        seeded(text(MessageRole::Assistant, "the earlier answer")),
    ]
}

#[test]
fn the_latest_user_message_is_this_runs_task_not_a_seeded_one() {
    let mut messages = earlier_run();
    messages.push(text(MessageRole::User, "this run's task"));
    messages.push(call("this-call", "Lookup"));
    let history = HistorySnapshot::from(messages.clone());
    let latest = latest_user_message(&history).expect("a user message");
    assert_eq!(latest.text(), "this run's task");
    let rig = harness::rig();
    rig.engine.set_history(HistorySnapshot::from(messages));
    assert_eq!(
        rig.engine
            .latest_user_message()
            .expect("a user message")
            .text(),
        "this run's task"
    );
}

#[test]
fn a_seeded_turn_does_not_answer_a_question_keyed_on_this_runs_call() {
    let mut messages = earlier_run();
    messages.push(text(MessageRole::User, "this run's task"));
    messages.push(call("this-call", "Write"));
    let history = HistorySnapshot::from(messages.clone());
    // The seeded call is the earlier run's: its name is not this run's.
    assert_eq!(tool_name_in_history(&history, "earlier-call"), "");
    assert_eq!(tool_name_in_history(&history, "this-call"), "Write");
    let rig = harness::rig();
    rig.engine.set_history(history);
    // The earlier run's result answers the earlier run's call, not this one.
    assert!(history_has_tool_result(&rig.engine, "earlier-call"));
    assert!(!history_has_tool_result(&rig.engine, "this-call"));
    assert!(!history_tool_result_is_terminal(&rig.engine, "this-call"));
}

#[test]
fn the_tail_is_this_runs_own() {
    let mut messages = earlier_run();
    messages.push(text(MessageRole::User, "this run's task"));
    messages.push(call("this-call", "Lookup"));
    let history = HistorySnapshot::from(messages);
    let latest: BTreeSet<&str> = calls_of_the_latest_round(&history).into_iter().collect();
    assert_eq!(latest, BTreeSet::from(["this-call"]));
}

#[test]
fn a_seeded_notice_is_not_this_runs() {
    let rc = protocore::contracts::runtime_constants::LoopConstants::default();
    let notice = notice_message(&rc, "provider_error").expect("the notice renders");
    let mut messages = earlier_run();
    messages.push(seeded(notice.clone()));
    messages.push(text(MessageRole::User, "this run's task"));
    assert!(!has_notice(&HistorySnapshot::from(messages.clone())));
    messages.push(notice);
    assert!(has_notice(&HistorySnapshot::from(messages)));
}
